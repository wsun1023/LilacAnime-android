package com.lilac.anime.android

import android.content.Context
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.os.Build
import android.util.Base64
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/**
 * Where people speak in an episode's audio, for 자막 자동 싱크 on Android.
 * Decodes the audio track with MediaCodec and runs GGML Silero VAD v5 (via whisper.cpp in libwhisperimpl.so)
 * on the 16 kHz mono center mix to produce both continuous speech probabilities (31.25 Hz) and speech intervals.
 * Falls back transparently to the band-energy/modulation heuristic if Silero VAD is unavailable.
 */
class SpeechDetector {
    companion object {
        private const val TAG = "LilacSpeech"
        private const val FRAME_SEC = 0.01
        private const val VAD_ASSET_PATH = "vad/ggml-silero-v5.1.2.bin"
        private const val VAD_SAMPLE_RATE = 16000.0
        private const val VAD_FRAME_SAMPLES = 512
        private const val VAD_FRAME_SEC = VAD_FRAME_SAMPLES / VAD_SAMPLE_RATE // 0.032 s
        private const val VAD_FPS = VAD_SAMPLE_RATE / VAD_FRAME_SAMPLES // 31.25 Hz
        private const val VAD_CHUNK_SAMPLES = VAD_FRAME_SAMPLES * 937 // ~30 s per streaming chunk
    }

    private class Job(val id: Int) {
        @Volatile var progress = 0.0
        @Volatile var done = false
        @Volatile var canceled = false
        @Volatile var error: String? = null
        @Volatile var speech: JSONArray? = null
        @Volatile var probsB64: String? = null
        @Volatile var probsFps = 0.0
        @Volatile var startSec = 0.0
        @Volatile var duration = 0.0
    }

    private val jobs = ConcurrentHashMap<Int, Job>()
    private val ids = AtomicInteger(0)
    private val executor = Executors.newSingleThreadExecutor()
    @Volatile private var cachedVadModelPath: String? = null

    fun start(body: JSONObject, context: Context? = null): JSONObject {
        val path = body.optString("path", "")
        val url = body.optString("url", "")
        if (path.isEmpty() && url.isEmpty()) return JSONObject().put("error", "path or url required")
        val headers = HashMap<String, String>()
        body.optJSONObject("headers")?.let { obj -> obj.keys().forEach { k -> obj.optString(k).takeIf { it.isNotEmpty() }?.let { headers[k] = it } } }
        val job = Job(ids.incrementAndGet())
        jobs[job.id] = job
        val vadModel = context?.let { ensureVadModel(it) }
        DebugLog.d(TAG) { "job ${job.id} start source=${path.ifEmpty { url }.take(160)} duration=${body.optDouble("duration", 0.0)} vad=${vadModel != null}" }
        executor.execute {
            try {
                run(job, path, url, headers, body.optDouble("duration", 0.0), vadModel)
            } catch (e: Throwable) {
                Log.w(TAG, "speech job failed", e)
                job.error = if (job.canceled) "canceled" else (e.message ?: e.javaClass.simpleName)
            } finally {
                DebugLog.d(TAG) { "job ${job.id} done (error=${job.error})" }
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
                out.put("speech", job.speech ?: JSONArray())
                    .put("startSec", job.startSec)
                    .put("duration", job.duration)
                if (!job.probsB64.isNullOrEmpty() && job.probsFps > 0.0) {
                    out.put("probsB64", job.probsB64).put("probsFps", job.probsFps)
                }
            }
        }
        return out
    }

    fun cancel(body: JSONObject): JSONObject {
        if (body.has("id")) jobs[body.optInt("id")]?.canceled = true else jobs.values.forEach { it.canceled = true }
        return JSONObject().put("ok", true)
    }

    private fun ensureVadModel(context: Context): String? {
        cachedVadModelPath?.let { if (File(it).isFile) return it }
        return try {
            val outDir = File(context.applicationContext.filesDir, "vad").apply { mkdirs() }
            val outFile = File(outDir, "ggml-silero-v5.1.2.bin")
            if (!outFile.isFile || outFile.length() < 100_000L) {
                val tmp = File(outDir, "ggml-silero-v5.1.2.bin.tmp")
                context.applicationContext.assets.open(VAD_ASSET_PATH).use { input ->
                    tmp.outputStream().use { output -> input.copyTo(output) }
                }
                if (tmp.length() > 100_000L) {
                    tmp.renameTo(outFile)
                } else {
                    tmp.delete()
                }
            }
            if (outFile.isFile) outFile.absolutePath.also { cachedVadModelPath = it } else null
        } catch (t: Throwable) {
            DebugLog.w(TAG) { "Silero VAD asset unavailable: ${t.message}" }
            null
        }
    }

    /** A biquad (RBJ cookbook), run on one sample at a time. */
    private class Biquad(private val b0: Double, private val b1: Double, private val b2: Double, private val a1: Double, private val a2: Double) {
        private var x1 = 0.0; private var x2 = 0.0; private var y1 = 0.0; private var y2 = 0.0
        fun step(x: Double): Double {
            val y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2
            x2 = x1; x1 = x; y2 = y1; y1 = y
            return y
        }
        companion object {
            fun highPass(rate: Double, f: Double): Biquad {
                val w = 2 * Math.PI * f / rate; val alpha = Math.sin(w) / (2 * 0.7071); val c = Math.cos(w); val a0 = 1 + alpha
                return Biquad((1 + c) / 2 / a0, -(1 + c) / a0, (1 + c) / 2 / a0, -2 * c / a0, (1 - alpha) / a0)
            }
            fun lowPass(rate: Double, f: Double): Biquad {
                val w = 2 * Math.PI * f / rate; val alpha = Math.sin(w) / (2 * 0.7071); val c = Math.cos(w); val a0 = 1 + alpha
                return Biquad((1 - c) / 2 / a0, (1 - c) / a0, (1 - c) / 2 / a0, -2 * c / a0, (1 - alpha) / a0)
            }
        }
    }

    /** The speech band of one signal: high-pass 250 Hz, low-pass 3500 Hz (two of each). */
    private class Band(rate: Double) {
        private val filters = listOf(Biquad.highPass(rate, 250.0), Biquad.highPass(rate, 250.0), Biquad.lowPass(rate, 3500.0), Biquad.lowPass(rate, 3500.0))
        fun step(x: Double): Double { var y = x; for (f in filters) y = f.step(y); return y }
    }

    private fun run(job: Job, path: String, url: String, headers: Map<String, String>, durationHint: Double, vadModelPath: String?) {
        if (!runOnce(job, path, url, headers, durationHint, vadModelPath)) {
            if (job.canceled) throw InterruptedException("canceled")
            Log.w(TAG, "job ${job.id} Silero VAD failed mid-stream; retrying cleanly with heuristic VAD")
            runOnce(job, path, url, headers, durationHint, null)
        }
    }

    /** Returns false only when Silero VAD failed mid-stream and a clean heuristic retry is needed. */
    private fun runOnce(job: Job, path: String, url: String, headers: Map<String, String>, durationHint: Double, vadModelPath: String?): Boolean {
        val extractor = MediaExtractor()
        var codec: MediaCodec? = null
        var vadHandle = 0L
        var vadFailed = false
        if (vadModelPath != null && WhisperNative.available) {
            vadHandle = try {
                WhisperNative.vadInit(vadModelPath, min(4, max(2, Runtime.getRuntime().availableProcessors() / 2)))
            } catch (t: Throwable) {
                Log.w(TAG, "Silero VAD init failed, falling back to heuristic", t)
                0L
            }
        }
        try {
            if (path.isNotEmpty()) extractor.setDataSource(path) else extractor.setDataSource(url, headers)
            val track = (0 until extractor.trackCount).firstOrNull { extractor.getTrackFormat(it).getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
                ?: throw IllegalStateException("영상에 음성 트랙이 없습니다.")
            extractor.selectTrack(track)
            val format = extractor.getTrackFormat(track)
            val mime = format.getString(MediaFormat.KEY_MIME)!!
            val durationUs = if (format.containsKey(MediaFormat.KEY_DURATION)) format.getLong(MediaFormat.KEY_DURATION) else 0L
            val total = if (durationUs > 0) durationUs / 1e6 else durationHint
            codec = MediaCodec.createDecoderByType(mime)
            codec.configure(format, null, null, 0)
            codec.start()

            var rate = format.getInteger(MediaFormat.KEY_SAMPLE_RATE).toDouble()
            var channels = format.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
            var floatPcm = false
            var mid = Band(rate); var side = Band(rate)
            var frameLen = max(1, (rate * FRAME_SEC).toInt())
            val midEnergy = FloatArrayList(); val sideEnergy = FloatArrayList()
            var accMid = 0.0; var accSide = 0.0; var inFrame = 0

            // Streaming 16 kHz resampler + Silero VAD state
            val pcmChunk = if (vadHandle != 0L) FloatArray(VAD_CHUNK_SAMPLES) else null
            var pcmLen = 0
            var resampleStep = rate / VAD_SAMPLE_RATE
            var resamplePos = 0.0
            var prevCenter = 0.0
            val vadProbs = ByteArrayList()

            fun flushVad(padToFrame: Boolean) {
                val chunk = pcmChunk ?: return
                if (vadHandle == 0L || vadFailed || pcmLen <= 0) return
                var count = pcmLen
                if (padToFrame) {
                    val rem = count % VAD_FRAME_SAMPLES
                    if (rem != 0) {
                        val target = min(chunk.size, count + (VAD_FRAME_SAMPLES - rem))
                        for (k in count until target) chunk[k] = 0f
                        count = target
                    }
                }
                val probs = WhisperNative.vadProcess(vadHandle, chunk, count)
                pcmLen = 0
                if (probs == null) {
                    vadFailed = true
                    return
                }
                for (p in probs) {
                    val q = (p.coerceIn(0f, 1f) * 255f + 0.5f).toInt().coerceIn(0, 255)
                    vadProbs.add(q.toByte())
                }
            }

            var startUs = -1L
            val info = MediaCodec.BufferInfo()
            var inputDone = false; var outputDone = false
            while (!outputDone) {
                if (job.canceled) throw InterruptedException("canceled")
                if (!inputDone) {
                    val index = codec.dequeueInputBuffer(10000)
                    if (index >= 0) {
                        val buffer = codec.getInputBuffer(index)!!
                        val size = extractor.readSampleData(buffer, 0)
                        if (size < 0) {
                            codec.queueInputBuffer(index, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM); inputDone = true
                        } else {
                            codec.queueInputBuffer(index, 0, size, extractor.sampleTime, 0); extractor.advance()
                        }
                    }
                }
                val out = codec.dequeueOutputBuffer(info, 10000)
                if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    val f = codec.outputFormat
                    rate = f.getInteger(MediaFormat.KEY_SAMPLE_RATE).toDouble(); channels = f.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
                    floatPcm = Build.VERSION.SDK_INT >= 24 && f.containsKey(MediaFormat.KEY_PCM_ENCODING) && f.getInteger(MediaFormat.KEY_PCM_ENCODING) == AudioFormat.ENCODING_PCM_FLOAT
                    mid = Band(rate); side = Band(rate); frameLen = max(1, (rate * FRAME_SEC).toInt())
                    resampleStep = rate / VAD_SAMPLE_RATE
                } else if (out >= 0) {
                    if (info.size > 0) {
                        // The first sample's time: a stream may start late (an HLS rendition's first PTS); the frames before it are silence.
                        if (startUs < 0) {
                            startUs = info.presentationTimeUs
                            val padSec = max(0L, startUs).toDouble() / 1e6
                            job.startSec = round2(padSec)
                            repeat(min((padSec / FRAME_SEC).toInt(), 360000)) { midEnergy.add(0f); sideEnergy.add(0f) }
                            if (vadHandle != 0L) {
                                repeat(min((padSec / VAD_FRAME_SEC).toInt(), 120000)) { vadProbs.add(0) }
                            }
                        }
                        val buffer = codec.getOutputBuffer(out)!!.order(ByteOrder.nativeOrder())
                        buffer.position(info.offset); buffer.limit(info.offset + info.size)
                        val samples = if (floatPcm) info.size / 4 / channels else info.size / 2 / channels
                        val fb = if (floatPcm) buffer.asFloatBuffer() else null
                        val sb = if (floatPcm) null else buffer.asShortBuffer()
                        val useVad = vadHandle != 0L && !vadFailed && pcmChunk != null
                        for (i in 0 until samples) {
                            fun ch(c: Int): Double = if (fb != null) fb.get(i * channels + c).toDouble() else sb!!.get(i * channels + c) / 32768.0
                            val l: Double; val r: Double; val center: Double
                            when {
                                channels >= 6 -> { l = ch(0); r = ch(1); center = ch(2) }
                                channels >= 2 -> { l = ch(0); r = ch(1); center = (l + r) / 2 }
                                else -> { l = ch(0); r = l; center = l }
                            }
                            if (useVad) {
                                while (resamplePos < 1.0) {
                                    val sample16k = prevCenter + (center - prevCenter) * resamplePos
                                    pcmChunk!![pcmLen++] = sample16k.toFloat()
                                    if (pcmLen >= VAD_CHUNK_SAMPLES) flushVad(false)
                                    resamplePos += resampleStep
                                }
                                resamplePos -= 1.0
                                prevCenter = center
                            } else {
                                val m = mid.step(center); val s = side.step((l - r) / 2)
                                accMid += m * m; accSide += s * s
                                if (++inFrame >= frameLen) {
                                    midEnergy.add((accMid / inFrame).toFloat()); sideEnergy.add((accSide / inFrame).toFloat())
                                    accMid = 0.0; accSide = 0.0; inFrame = 0
                                }
                            }
                        }
                        if (total > 0) job.progress = min(0.99, info.presentationTimeUs / 1e6 / total)
                    }
                    codec.releaseOutputBuffer(out, false)
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) outputDone = true
                }
            }
            if (vadHandle != 0L && !vadFailed) {
                flushVad(true)
            }
            if (vadHandle != 0L && vadFailed) {
                return false
            }
            if (vadHandle != 0L && vadProbs.size >= 30) {
                val probBytes = vadProbs.toArray()
                job.duration = probBytes.size * VAD_FRAME_SEC
                job.probsB64 = Base64.encodeToString(probBytes, Base64.NO_WRAP)
                job.probsFps = VAD_FPS
                job.speech = intervalsFromProbs(probBytes)
                DebugLog.d(TAG) { "job ${job.id} Silero VAD: ${probBytes.size} frames (${round2(job.duration)}s), ${job.speech?.length() ?: 0} intervals" }
            } else {
                job.duration = midEnergy.size * FRAME_SEC
                job.speech = detect(midEnergy.toArray(), sideEnergy.toArray())
                DebugLog.d(TAG) { "job ${job.id} heuristic VAD: ${midEnergy.size} frames, ${job.speech?.length() ?: 0} intervals" }
            }
            job.progress = 1.0
            return true
        } finally {
            if (vadHandle != 0L) {
                try { WhisperNative.vadFree(vadHandle) } catch (_: Exception) {}
            }
            try { codec?.stop() } catch (_: Exception) {}
            try { codec?.release() } catch (_: Exception) {}
            try { extractor.release() } catch (_: Exception) {}
        }
    }

    /** Hysteresis thresholding over Silero VAD probabilities (uint8 0..255 at 31.25 Hz). */
    private fun intervalsFromProbs(probs: ByteArray): JSONArray {
        val n = probs.size
        val out = JSONArray()
        if (n < 10) return out
        val speech = BooleanArray(n)
        var inSpeech = false
        for (i in 0 until n) {
            val p = (probs[i].toInt() and 0xFF) / 255.0
            inSpeech = if (inSpeech) p >= 0.30 else p >= 0.48
            speech[i] = inSpeech
        }
        // Fill gaps under 0.25 s (~8 frames), drop runs under 0.19 s (~6 frames).
        val maxGap = (0.25 / VAD_FRAME_SEC).toInt()
        val minRun = (0.19 / VAD_FRAME_SEC).toInt()
        var i = 0
        while (i < n) {
            if (!speech[i]) {
                var j = i
                while (j < n && !speech[j]) j++
                if (i > 0 && j < n && j - i <= maxGap) for (k in i until j) speech[k] = true
                i = j
            } else i++
        }
        i = 0
        while (i < n) {
            if (speech[i]) {
                var j = i
                while (j < n && speech[j]) j++
                if (j - i >= minRun) out.put(JSONArray().put(round2(i * VAD_FRAME_SEC)).put(round2(j * VAD_FRAME_SEC)))
                i = j
            } else i++
        }
        return out
    }

    /**
     * Fallback heuristic VAD when Silero VAD is unavailable: louder than local 10th percentile floor (+7 dB),
     * syllabic modulation over 0.3 s, and centred mix.
     */
    private fun detect(mid: FloatArray, side: FloatArray): JSONArray {
        val n = mid.size
        val out = JSONArray()
        if (n < 100) return out
        val db = FloatArray(n) { (10 * log10(mid[it] + 1e-10)).toFloat() }
        val smooth = FloatArray(n)
        run { var sum = 0.0; val w = 5; for (i in 0 until n) { sum += db[i]; if (i >= w) sum -= db[i - w]; smooth[i] = (sum / min(i + 1, w)).toFloat() } }
        val step = 50; val reach = 400
        val anchors = (0 until n step step).map { c ->
            val from = max(0, c - reach); val to = min(n, c + reach)
            val window = smooth.copyOfRange(from, to); window.sort(); window[(window.size * 0.1).toInt()]
        }
        val sorted = smooth.copyOf(); sorted.sort()
        val silence = sorted[(n * 0.05).toInt()] + 6f
        val speech = BooleanArray(n)
        for (i in 0 until n) {
            val a = i / step; val b = min(anchors.size - 1, a + 1); val t = (i % step) / step.toFloat()
            val floor = anchors[a] * (1 - t) + anchors[b] * t
            var sum = 0.0; var sq = 0.0; var count = 0
            for (k in max(0, i - 15)..min(n - 1, i + 15)) { sum += db[k]; sq += db[k].toDouble() * db[k]; count++ }
            val mean = sum / count; val spread = sqrt(max(0.0, sq / count - mean * mean))
            val centred = mid[i] >= side[i] * 0.8f
            speech[i] = smooth[i] > floor + 7f && smooth[i] > silence && spread > 2.5 && centred
        }
        var i = 0
        while (i < n) {
            if (!speech[i]) { var j = i; while (j < n && !speech[j]) j++; if (i > 0 && j < n && j - i < 25) for (k in i until j) speech[k] = true; i = j } else i++
        }
        i = 0
        while (i < n) {
            if (speech[i]) {
                var j = i; while (j < n && speech[j]) j++
                if (j - i >= 20) out.put(JSONArray().put(round2(i * FRAME_SEC)).put(round2(j * FRAME_SEC)))
                i = j
            } else i++
        }
        return out
    }

    private fun round2(v: Double) = Math.round(v * 100) / 100.0

    private class FloatArrayList {
        private var data = FloatArray(1 shl 16); var size = 0; private set
        fun add(v: Float) { if (size == data.size) data = data.copyOf(size * 2); data[size++] = v }
        fun toArray(): FloatArray = data.copyOf(size)
    }

    private class ByteArrayList {
        private var data = ByteArray(1 shl 15); var size = 0; private set
        fun add(v: Byte) { if (size == data.size) data = data.copyOf(size * 2); data[size++] = v }
        fun toArray(): ByteArray = data.copyOf(size)
    }
}
