package com.lilac.anime.android

import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/**
 * Where people speak in an episode's audio, for 자막 자동 싱크 on Android (the PC runs ffsubsync's WebRTC VAD in Python).
 * The audio track is decoded with MediaCodec (hardware where the device has it), and every 10 ms frame is judged by
 * the speech band (250–3500 Hz) of the centre of the mix (where dialogue sits: (L+R)/2, or FC on 5.1) against the
 * floor around it, how much it rises and falls (syllables) and how much of it is centred rather than wide music.
 * A job runs in the background: start() gives its id, status() its progress and, when done, the speech intervals.
 */
class SpeechDetector {
    companion object {
        private const val TAG = "LilacSpeech"
        private const val FRAME_SEC = 0.01
    }

    private class Job(val id: Int) {
        @Volatile var progress = 0.0
        @Volatile var done = false
        @Volatile var canceled = false
        @Volatile var error: String? = null
        @Volatile var speech: JSONArray? = null
        @Volatile var duration = 0.0
    }

    private val jobs = ConcurrentHashMap<Int, Job>()
    private val ids = AtomicInteger(0)
    private val executor = Executors.newSingleThreadExecutor()

    fun start(body: JSONObject): JSONObject {
        val path = body.optString("path", "")
        val url = body.optString("url", "")
        if (path.isEmpty() && url.isEmpty()) return JSONObject().put("error", "path or url required")
        val headers = HashMap<String, String>()
        body.optJSONObject("headers")?.let { obj -> obj.keys().forEach { k -> obj.optString(k).takeIf { it.isNotEmpty() }?.let { headers[k] = it } } }
        val job = Job(ids.incrementAndGet())
        jobs[job.id] = job
        DebugLog.d(TAG) { "job ${job.id} start source=${path.ifEmpty { url }.take(160)} duration=${body.optDouble("duration", 0.0)}" }
        executor.execute {
            try {
                run(job, path, url, headers, body.optDouble("duration", 0.0))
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
            if (job.error != null) out.put("error", job.error) else out.put("speech", job.speech ?: JSONArray()).put("duration", job.duration)
        }
        return out
    }

    fun cancel(body: JSONObject): JSONObject {
        if (body.has("id")) jobs[body.optInt("id")]?.canceled = true else jobs.values.forEach { it.canceled = true }
        return JSONObject().put("ok", true)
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

    private fun run(job: Job, path: String, url: String, headers: Map<String, String>, durationHint: Double) {
        val extractor = MediaExtractor()
        var codec: MediaCodec? = null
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
                } else if (out >= 0) {
                    if (info.size > 0) {
                        // The first sample's time: a stream may start late (an HLS rendition's first PTS); the frames before it are silence.
                        if (startUs < 0) { startUs = info.presentationTimeUs; val pad = max(0L, startUs).toDouble() / 1e6 / FRAME_SEC; repeat(min(pad.toInt(), 360000)) { midEnergy.add(0f); sideEnergy.add(0f) } }
                        val buffer = codec.getOutputBuffer(out)!!.order(ByteOrder.nativeOrder())
                        buffer.position(info.offset); buffer.limit(info.offset + info.size)
                        val samples = if (floatPcm) info.size / 4 / channels else info.size / 2 / channels
                        val fb = if (floatPcm) buffer.asFloatBuffer() else null
                        val sb = if (floatPcm) null else buffer.asShortBuffer()
                        for (i in 0 until samples) {
                            fun ch(c: Int): Double = if (fb != null) fb.get(i * channels + c).toDouble() else sb!!.get(i * channels + c) / 32768.0
                            val l: Double; val r: Double; val center: Double
                            when {
                                channels >= 6 -> { l = ch(0); r = ch(1); center = ch(2) }
                                channels >= 2 -> { l = ch(0); r = ch(1); center = (l + r) / 2 }
                                else -> { l = ch(0); r = l; center = l }
                            }
                            val m = mid.step(center); val s = side.step((l - r) / 2)
                            accMid += m * m; accSide += s * s
                            if (++inFrame >= frameLen) {
                                midEnergy.add((accMid / inFrame).toFloat()); sideEnergy.add((accSide / inFrame).toFloat())
                                accMid = 0.0; accSide = 0.0; inFrame = 0
                            }
                        }
                        if (total > 0) job.progress = min(0.99, info.presentationTimeUs / 1e6 / total)
                    }
                    codec.releaseOutputBuffer(out, false)
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) outputDone = true
                }
            }
            job.duration = midEnergy.size * FRAME_SEC
            job.speech = detect(midEnergy.toArray(), sideEnergy.toArray())
            job.progress = 1.0
        } finally {
            try { codec?.stop() } catch (_: Exception) {}
            try { codec?.release() } catch (_: Exception) {}
            try { extractor.release() } catch (_: Exception) {}
        }
    }

    /**
     * Speech frames from the band energies: louder than the quiet around it (the 10th percentile within ±4 s, so music
     * under the dialogue raises the floor), rising and falling as syllables do (the spread of the level over 0.3 s), and
     * centred (the side of the mix not louder than its centre). Gaps under 0.25 s are filled and runs under 0.2 s dropped.
     */
    private fun detect(mid: FloatArray, side: FloatArray): JSONArray {
        val n = mid.size
        val out = JSONArray()
        if (n < 100) return out
        val db = FloatArray(n) { (10 * log10(mid[it] + 1e-10)).toFloat() }
        // Smoothed over 50 ms.
        val smooth = FloatArray(n)
        run { var sum = 0.0; val w = 5; for (i in 0 until n) { sum += db[i]; if (i >= w) sum -= db[i - w]; smooth[i] = (sum / min(i + 1, w)).toFloat() } }
        // The floor: the 10th percentile of the smoothed level in ±4 s, taken every 0.5 s and interpolated.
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
            // Modulation: the spread of the 10 ms levels within ±150 ms.
            var sum = 0.0; var sq = 0.0; var count = 0
            for (k in max(0, i - 15)..min(n - 1, i + 15)) { sum += db[k]; sq += db[k].toDouble() * db[k]; count++ }
            val mean = sum / count; val spread = sqrt(max(0.0, sq / count - mean * mean))
            val centred = mid[i] >= side[i] * 0.8f
            speech[i] = smooth[i] > floor + 7f && smooth[i] > silence && spread > 2.5 && centred
        }
        // Fill short gaps, drop short runs.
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
}

