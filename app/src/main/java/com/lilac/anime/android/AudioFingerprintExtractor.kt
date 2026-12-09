package com.lilac.anime.android

import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import org.json.JSONObject
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Arrays
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * Extracts a 100 ms, 32-band normalized log-mel audio fingerprint from a local media file using
 * Android MediaExtractor + MediaCodec (no FFmpeg required). The raw little-endian float32 frames
 * are written to the caller-supplied output file so Rust can run cross-episode OP/ED matching
 * without JSON overhead.
 */
class AudioFingerprintExtractor {
    companion object {
        private const val TAG = "LilacFingerprint"
        const val FINGERPRINT_BINS = 32
        const val FINGERPRINT_FRAME_SECONDS = 0.1
        const val FFT_SIZE = 512

        internal fun computeLogMel(samples: FloatArray, sampleRate: Int): FloatArray? {
            val est = max(16, (samples.size.toDouble() / max(1, sampleRate) / FINGERPRINT_FRAME_SECONDS).toInt() + 4)
            val fp = StreamingLogMelFingerprint(sampleRate, est)
            for (s in samples) fp.append(s)
            return fp.finish()
        }
    }

    private class Job(val id: Int) {
        @Volatile var progress = 0.0
        @Volatile var done = false
        @Volatile var canceled = false
        @Volatile var error: String? = null
        @Volatile var frames = 0
        @Volatile var duration = 0.0
    }

    private val jobs = ConcurrentHashMap<Int, Job>()
    private val ids = AtomicInteger(0)
    private val executor = Executors.newSingleThreadExecutor()

    fun start(body: JSONObject): JSONObject {
        val path = body.optString("path", "")
        val outPath = body.optString("outPath", "")
        if (path.isEmpty() || outPath.isEmpty()) {
            return JSONObject().put("error", "path and outPath required")
        }
        val job = Job(ids.incrementAndGet())
        jobs[job.id] = job
        val durationHint = body.optDouble("duration", 0.0)
        DebugLog.d(TAG) { "job ${job.id} start path=${path.take(160)} duration=$durationHint" }
        executor.execute {
            try {
                run(job, path, outPath, durationHint)
            } catch (e: Throwable) {
                Log.w(TAG, "fingerprint job ${job.id} failed", e)
                job.error = if (job.canceled) "canceled" else (e.message ?: e.javaClass.simpleName)
            } finally {
                DebugLog.d(TAG) { "job ${job.id} done frames=${job.frames} error=${job.error}" }
                job.done = true
            }
        }
        return JSONObject().put("ok", true).put("id", job.id)
    }

    fun status(body: JSONObject): JSONObject {
        val job = jobs[body.optInt("id")] ?: return JSONObject().put("error", "no such job")
        val out = JSONObject().put("ok", true).put("done", job.done).put("progress", job.progress)
        if (job.done) {
            jobs.remove(job.id)
            if (job.error != null) {
                out.put("error", job.error)
            } else {
                out.put("frames", job.frames)
                    .put("bins", FINGERPRINT_BINS)
                    .put("duration", job.duration)
            }
        }
        return out
    }

    fun cancel(body: JSONObject): JSONObject {
        if (body.has("id")) jobs[body.optInt("id")]?.canceled = true
        else jobs.values.forEach { it.canceled = true }
        return JSONObject().put("ok", true)
    }

    private fun run(job: Job, path: String, outPath: String, durationHint: Double) {
        val file = File(path)
        if (!file.isFile || file.length() == 0L) {
            throw IllegalStateException("오디오 파일을 찾을 수 없습니다.")
        }
        val extractor = MediaExtractor()
        var codec: MediaCodec? = null
        try {
            extractor.setDataSource(file.absolutePath)
            val track = (0 until extractor.trackCount).firstOrNull {
                extractor.getTrackFormat(it).getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true
            } ?: throw IllegalStateException("영상에 음성 트랙이 없습니다.")
            extractor.selectTrack(track)
            val format = extractor.getTrackFormat(track)
            val mime = format.getString(MediaFormat.KEY_MIME)
                ?: throw IllegalStateException("오디오 코덱 정보를 읽지 못했습니다.")
            var sampleRate = if (format.containsKey(MediaFormat.KEY_SAMPLE_RATE)) format.getInteger(MediaFormat.KEY_SAMPLE_RATE) else 44100
            var channels = (if (format.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) format.getInteger(MediaFormat.KEY_CHANNEL_COUNT) else 1).coerceAtLeast(1)
            var floatPcm = false
            val durationUs = if (format.containsKey(MediaFormat.KEY_DURATION)) format.getLong(MediaFormat.KEY_DURATION) else 0L
            val total = if (durationUs > 0L) durationUs / 1e6 else durationHint

            codec = MediaCodec.createDecoderByType(mime)
            codec.configure(format, null, null, 0)
            codec.start()

            val estimatedFrames = if (total > 0.0) (total / FINGERPRINT_FRAME_SECONDS).toInt() + 16 else 15000
            var fingerprint = StreamingLogMelFingerprint(sampleRate, estimatedFrames)
            var samplesSeen = false
            val info = MediaCodec.BufferInfo()
            var inputDone = false
            var outputDone = false

            while (!outputDone) {
                if (job.canceled) throw InterruptedException("canceled")
                if (!inputDone) {
                    val idx = codec.dequeueInputBuffer(10_000)
                    if (idx >= 0) {
                        val input = codec.getInputBuffer(idx)!!
                        val size = extractor.readSampleData(input, 0)
                        val sampleTime = extractor.sampleTime
                        if (size < 0 || sampleTime < 0) {
                            codec.queueInputBuffer(idx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                            inputDone = true
                        } else {
                            codec.queueInputBuffer(idx, 0, size, sampleTime, 0)
                            extractor.advance()
                        }
                    }
                }
                val idx = codec.dequeueOutputBuffer(info, 10_000)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    val outFormat = codec.outputFormat
                    val newRate = if (outFormat.containsKey(MediaFormat.KEY_SAMPLE_RATE)) outFormat.getInteger(MediaFormat.KEY_SAMPLE_RATE) else sampleRate
                    channels = (if (outFormat.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) outFormat.getInteger(MediaFormat.KEY_CHANNEL_COUNT) else channels).coerceAtLeast(1)
                    floatPcm = Build.VERSION.SDK_INT >= 24 &&
                        outFormat.containsKey(MediaFormat.KEY_PCM_ENCODING) &&
                        outFormat.getInteger(MediaFormat.KEY_PCM_ENCODING) == AudioFormat.ENCODING_PCM_FLOAT
                    if (newRate != sampleRate && !samplesSeen) {
                        sampleRate = newRate
                        fingerprint = StreamingLogMelFingerprint(sampleRate, estimatedFrames)
                    }
                } else if (idx >= 0) {
                    if (info.size > 0) {
                        samplesSeen = true
                        val out = codec.getOutputBuffer(idx)
                        if (out != null) {
                            appendPcmMonoStreaming(out, info, channels, floatPcm, fingerprint)
                        }
                        if (total > 0.0 && info.presentationTimeUs > 0L) {
                            job.progress = min(0.99, info.presentationTimeUs / 1e6 / total)
                        }
                    }
                    val eos = info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0
                    codec.releaseOutputBuffer(idx, false)
                    if (eos) outputDone = true
                }
            }

            val result = fingerprint.finish()
                ?: throw IllegalStateException("오디오 지문이 너무 짧습니다.")
            writeFloats(File(outPath), result)
            job.frames = result.size / FINGERPRINT_BINS
            job.duration = job.frames * FINGERPRINT_FRAME_SECONDS
            job.progress = 1.0
        } finally {
            try { codec?.stop() } catch (_: Exception) {}
            try { codec?.release() } catch (_: Exception) {}
            try { extractor.release() } catch (_: Exception) {}
        }
    }

    private fun appendPcmMonoStreaming(
        buffer: ByteBuffer,
        info: MediaCodec.BufferInfo,
        channels: Int,
        floatPcm: Boolean,
        fingerprint: StreamingLogMelFingerprint
    ) {
        val begin = info.offset.coerceAtLeast(0)
        val end = (info.offset + info.size).coerceAtMost(buffer.capacity())
        if (begin >= end) return
        val dup = buffer.duplicate().order(ByteOrder.nativeOrder())
        dup.position(begin)
        dup.limit(end)
        if (floatPcm) {
            val bytesPerSample = channels * 4
            while (dup.remaining() >= bytesPerSample) {
                var sum = 0.0
                repeat(channels) { sum += dup.float.toDouble() }
                fingerprint.append((sum / channels).toFloat())
            }
        } else {
            val bytesPerSample = channels * 2
            while (dup.remaining() >= bytesPerSample) {
                var sum = 0.0
                repeat(channels) { sum += dup.short.toInt() }
                fingerprint.append((sum / channels / 32768.0).toFloat())
            }
        }
    }

    private fun writeFloats(target: File, values: FloatArray) {
        target.parentFile?.mkdirs()
        val tmp = File(target.parentFile, "${target.name}.tmp")
        val chunk = ByteBuffer.allocate(min(values.size, 4096) * 4).order(ByteOrder.LITTLE_ENDIAN)
        BufferedOutputStream(FileOutputStream(tmp), 65536).use { out ->
            var offset = 0
            while (offset < values.size) {
                val count = min(values.size - offset, chunk.capacity() / 4)
                chunk.clear()
                for (i in 0 until count) chunk.putFloat(values[offset + i])
                out.write(chunk.array(), 0, count * 4)
                offset += count
            }
        }
        if (target.exists()) target.delete()
        if (!tmp.renameTo(target)) {
            tmp.copyTo(target, overwrite = true)
            tmp.delete()
        }
    }

    internal class StreamingLogMelFingerprint(
        sampleRate: Int,
        estimatedFrames: Int
    ) {
        private val hop = max(1, (sampleRate * FINGERPRINT_FRAME_SECONDS).toInt())
        private val frameSize = FFT_SIZE
        private val melBank = buildMelFilterBank(sampleRate, frameSize, FINGERPRINT_BINS)
        private val window = DoubleArray(frameSize) { i -> 0.5 - cos(2.0 * Math.PI * i / (frameSize - 1)) * 0.5 }
        private val real = DoubleArray(frameSize)
        private val imag = DoubleArray(frameSize)
        private val mel = DoubleArray(FINGERPRINT_BINS)
        private var pending = FloatArray(frameSize)
        private var pendingSize = 0
        private var skip = 0
        private var output = FloatArray(max(FINGERPRINT_BINS * 16, estimatedFrames * FINGERPRINT_BINS))
        private var outputSize = 0

        fun append(sample: Float) {
            if (skip > 0) {
                skip--
                return
            }
            if (pendingSize == pending.size) pending = pending.copyOf(pending.size * 2)
            pending[pendingSize++] = sample
            if (pendingSize >= frameSize) {
                appendFrame(pending)
                pendingSize = 0
                skip = max(0, hop - frameSize)
            }
        }

        private fun appendFrame(samples: FloatArray) {
            for (i in 0 until frameSize) {
                real[i] = samples[i].toDouble() * window[i]
                imag[i] = 0.0
            }
            fft(real, imag)
            Arrays.fill(mel, 0.0)
            val half = frameSize / 2
            for (bin in 0..half) {
                val power = real[bin] * real[bin] + imag[bin] * imag[bin]
                for (m in 0 until FINGERPRINT_BINS) {
                    val w = melBank[m][bin]
                    if (w != 0.0) mel[m] += power * w
                }
            }
            var mean = 0.0
            for (m in 0 until FINGERPRINT_BINS) {
                mel[m] = ln(mel[m] + 1e-10)
                mean += mel[m]
            }
            mean /= FINGERPRINT_BINS
            var variance = 0.0
            for (m in 0 until FINGERPRINT_BINS) {
                mel[m] -= mean
                variance += mel[m] * mel[m]
            }
            val scale = sqrt(variance / FINGERPRINT_BINS + 1e-8)
            ensureCapacity(outputSize + FINGERPRINT_BINS)
            for (m in 0 until FINGERPRINT_BINS) {
                output[outputSize++] = (mel[m] / scale).toFloat()
            }
        }

        private fun ensureCapacity(required: Int) {
            if (required <= output.size) return
            var capacity = output.size
            while (capacity < required) capacity *= 2
            output = output.copyOf(capacity)
        }

        fun finish(): FloatArray? = if (outputSize < FINGERPRINT_BINS * 10) null else output.copyOf(outputSize)
    }
}

private fun buildMelFilterBank(sampleRate: Int, fftSize: Int, bands: Int): Array<DoubleArray> {
    fun hzToMel(hz: Double) = 2595.0 * log10(1.0 + hz / 700.0)
    fun melToHz(mel: Double) = 700.0 * (exp(ln(10.0) * (mel / 2595.0)) - 1.0)
    val low = hzToMel(20.0)
    val high = hzToMel(sampleRate / 2.0)
    val points = IntArray(bands + 2) { i ->
        val hz = melToHz(low + (high - low) * i / (bands + 1))
        ((fftSize + 1) * hz / sampleRate).toInt().coerceIn(0, fftSize / 2)
    }
    return Array(bands) { m ->
        val row = DoubleArray(fftSize / 2 + 1)
        val left = points[m]
        val center = points[m + 1]
        val right = points[m + 2]
        for (k in left until center) if (center > left) row[k] = (k - left).toDouble() / (center - left)
        for (k in center..right) if (right > center && k < row.size) row[k] = (right - k).toDouble() / (right - center)
        row
    }
}

private fun fft(real: DoubleArray, imag: DoubleArray) {
    val n = real.size
    var j = 0
    for (i in 1 until n) {
        var bit = n shr 1
        while (j and bit != 0) {
            j = j xor bit
            bit = bit shr 1
        }
        j = j xor bit
        if (i < j) {
            val tr = real[i]; real[i] = real[j]; real[j] = tr
            val ti = imag[i]; imag[i] = imag[j]; imag[j] = ti
        }
    }
    var len = 2
    while (len <= n) {
        val angle = -2.0 * Math.PI / len
        val wLenR = cos(angle)
        val wLenI = sin(angle)
        var i = 0
        while (i < n) {
            var wr = 1.0
            var wi = 0.0
            for (k in 0 until len / 2) {
                val uR = real[i + k]
                val uI = imag[i + k]
                val vR = real[i + k + len / 2] * wr - imag[i + k + len / 2] * wi
                val vI = real[i + k + len / 2] * wi + imag[i + k + len / 2] * wr
                real[i + k] = uR + vR
                imag[i + k] = uI + vI
                real[i + k + len / 2] = uR - vR
                imag[i + k + len / 2] = uI - vI
                val nextWr = wr * wLenR - wi * wLenI
                wi = wr * wLenI + wi * wLenR
                wr = nextWr
            }
            i += len
        }
        len = len shl 1
    }
}
