package com.lilac.anime.android

import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToLong
import kotlin.math.sqrt

/**
 * Whisper AI 자막 on Android (the PC runs whisper-server fed by FFmpeg), driven by the Rust backend (ipc/whisper.rs).
 * One job reads a part of an episode's audio (a file, an address MediaExtractor can read, or a stretch of HLS segments
 * Rust fetched into a file), makes it 16 kHz mono, cuts it at quiet moments into pieces of at most `piece` s (30; Kotoba 15) and runs each
 * through whisper.cpp; status() hands over the lines found since the last call (seconds of the episode) and how far it
 * has got. `last`: false when more of the episode follows in another file: the tail under a piece is left to that one.
 * The model stays loaded for a minute after the last job.
 */
class WhisperService {
    companion object {
        private const val TAG = "LilacWhisper"
        private const val RATE = 16000
        /** A finished job nobody asked about for this long (Rust stopped asking) is dropped with its lines. */
        private const val STALE_JOB_MS = 10 * 60 * 1000L
    }

    private class Job(val id: Int) {
        @Volatile var done = false
        @Volatile var canceled = false
        @Volatile var error: String? = null
        @Volatile var reached = -1.0
        @Volatile var status: String? = null
        @Volatile var finishedAt = 0L
        /** Lines found since status() last took them; guarded by the job's own lock. */
        var lines = JSONArray()
    }

    private val jobs = ConcurrentHashMap<Int, Job>()
    private val ids = AtomicInteger(0)
    private val executor = Executors.newSingleThreadExecutor()
    private val timer = Executors.newSingleThreadScheduledExecutor()
    @Volatile private var handle = 0L
    private var loadedModel: String? = null
    private var loadedDevice: String? = null
    /** "<device>:<model file>" that failed to load or to run a piece: not tried again. Kept in whisper/accel.json. */
    private val failedDevices = HashSet<String>()
    /** Those that ran a piece: no "trying" mark needed. */
    private val goodDevices = HashSet<String>()
    private var accelFile: File? = null
    private var idle: ScheduledFuture<*>? = null

    fun start(body: JSONObject): JSONObject {
        if (!WhisperNative.available) return JSONObject().put("error", "이 기기에서는 Whisper를 쓸 수 없습니다 (64비트 ARM 전용).")
        val model = body.optString("model", "")
        val path = body.optString("path", "")
        val url = body.optString("url", "")
        if (model.isEmpty() || (path.isEmpty() && url.isEmpty())) return JSONObject().put("error", "model and path or url required")
        val headers = HashMap<String, String>()
        body.optJSONObject("headers")?.let { obj -> obj.keys().forEach { k -> obj.optString(k).takeIf { it.isNotEmpty() }?.let { headers[k] = it } } }
        val devices = body.optJSONArray("devices")?.let { list -> (0 until list.length()).map { list.optString(it) }.filter { it.isNotEmpty() } }.orEmpty().ifEmpty { listOf("cpu") }
        val env = HashMap<String, String>()
        body.optJSONObject("env")?.let { obj -> obj.keys().forEach { k -> env[k] = obj.optString(k) } }
        val now = System.currentTimeMillis()
        jobs.values.removeIf { it.done && now - it.finishedAt > STALE_JOB_MS }
        val job = Job(ids.incrementAndGet())
        jobs[job.id] = job
        synchronized(this) { idle?.cancel(false); idle = null }
        executor.execute {
            try {
                DebugLog.d(TAG) { "job ${job.id} start model=$model from=${body.optDouble("from", 0.0)} to=${body.optDouble("to", 0.0)} source=${path.ifEmpty { url }.take(160)}" }
                run(job, model, devices, env, path, url, headers, body.optDouble("from", 0.0), body.optDouble("to", 0.0),
                    if (body.has("offset")) body.optDouble("offset", 0.0) else null, body.optBoolean("last", true),
                    body.optInt("piece", 30).coerceIn(5, 30))
            } catch (e: Throwable) {
                if (!job.canceled) Log.w(TAG, "whisper job failed", e)
                job.error = if (job.canceled) "canceled" else (e.message ?: e.javaClass.simpleName)
            } finally {
                DebugLog.d(TAG) { "job ${job.id} done (error=${job.error}) device=$loadedDevice" }
                // Still here: whatever was being tried did not stop the app.
                saveAccel(null)
                job.finishedAt = System.currentTimeMillis()
                job.done = true
                scheduleRelease()
            }
        }
        return JSONObject().put("ok", true).put("id", job.id)
    }

    fun status(body: JSONObject): JSONObject {
        val job = jobs[body.optInt("id")] ?: return JSONObject().put("error", "no such job")
        val out = JSONObject().put("ok", true).put("done", job.done).put("reached", job.reached)
        job.status?.let { out.put("status", it) }
        loadedDevice?.let { out.put("device", it) }
        synchronized(job) {
            out.put("lines", job.lines)
            job.lines = JSONArray()
        }
        if (job.done) {
            jobs.remove(job.id)
            job.error?.let { out.put("error", it) }
        }
        return out
    }

    fun cancel(body: JSONObject): JSONObject {
        val targets = if (body.has("id")) listOfNotNull(jobs[body.optInt("id")]) else jobs.values.toList()
        targets.forEach { it.canceled = true }
        if (targets.isNotEmpty()) handle.takeIf { it != 0L }?.let { WhisperNative.abort(it) }
        return JSONObject().put("ok", true)
    }

    private fun scheduleRelease() {
        synchronized(this) {
            idle?.cancel(false)
            idle = timer.schedule({ executor.execute { if (jobs.values.none { !it.done }) release() } }, 60, TimeUnit.SECONDS)
        }
    }

    /** On the executor thread only. */
    private fun release() {
        if (handle != 0L) WhisperNative.free(handle)
        handle = 0L; loadedModel = null; loadedDevice = null
    }

    /** MemAvailable from /proc/meminfo in bytes, 0 when it cannot be read. */
    private fun memAvailable(): Long = try {
        File("/proc/meminfo").useLines { lines ->
            lines.firstOrNull { it.startsWith("MemAvailable:") }?.split(Regex("\\s+"))?.getOrNull(1)?.toLongOrNull()?.times(1024) ?: 0L
        }
    } catch (_: Exception) { 0L }

    /** VmRSS of this process in MB (debug logs only). */
    private fun rssMb(): Long = try {
        File("/proc/self/status").useLines { lines -> lines.firstOrNull { it.startsWith("VmRSS:") }?.split(Regex("\\s+"))?.getOrNull(1)?.toLongOrNull()?.div(1024) ?: 0L }
    } catch (_: Exception) { 0L }

    private fun deviceLabel(device: String) = when {
        device.startsWith("HTP") -> "Hexagon NPU"
        device == "GPUOpenCL" -> "Adreno GPU"
        device.startsWith("Vulkan") -> "GPU(Vulkan)"
        else -> "CPU"
    }

    private fun key(device: String, model: String) = "$device:${File(model).name}"

    /**
     * whisper/accel.json: {failed, good, trying}. A GPU or NPU backend can stop the whole app (a ggml assertion, a
     * driver crash) where no error can be caught: "trying" is written before a device is used for a model and
     * cleared once it has run a piece, so a start that finds it still there counts that device as failed.
     */
    private fun loadAccel(model: String) {
        if (accelFile != null) return
        val file = File(File(model).parentFile?.parentFile ?: return, "accel.json")
        accelFile = file
        val saved = try { JSONObject(file.readText()) } catch (_: Exception) { JSONObject() }
        saved.optJSONArray("failed")?.let { list -> for (i in 0 until list.length()) failedDevices.add(list.optString(i)) }
        saved.optJSONArray("good")?.let { list -> for (i in 0 until list.length()) goodDevices.add(list.optString(i)) }
        saved.optString("trying").takeIf { it.isNotEmpty() && it !in goodDevices }?.let {
            Log.w(TAG, "whisper stopped the app on $it last time: not trying it again")
            failedDevices.add(it)
        }
        saveAccel(null)
    }

    private fun saveAccel(trying: String?) {
        val file = accelFile ?: return
        try {
            val out = JSONObject().put("failed", JSONArray(failedDevices.toList())).put("good", JSONArray(goodDevices.toList()))
            trying?.let { out.put("trying", it) }
            file.writeText(out.toString())
        } catch (e: Exception) {
            Log.w(TAG, "could not write ${file.name}", e)
        }
    }

    private fun markFailed(device: String, model: String) {
        failedDevices.add(key(device, model)); saveAccel(null)
    }

    /** On the executor thread only. The first of `devices` (ggml device names, "cpu" last) that loads the model. */
    private fun contextFor(model: String, devices: List<String>, env: Map<String, String>, job: Job): Long {
        loadAccel(model)
        val wanted = devices.filter { it == "cpu" || key(it, model) !in failedDevices }.ifEmpty { listOf("cpu") }
        if (handle != 0L && loadedModel == model && loadedDevice == wanted.first()) return handle
        release()
        // whisper.cpp reads the whole model into memory, plus a few hundred MB to work in (Kotoba: large-v3's encoder):
        // asked of a phone without it, Android would close the app instead of whisper_init failing.
        val need = File(model).length() + 300L * 1024 * 1024
        val free = memAvailable()
        if (free in 1 until need) {
            throw IllegalStateException("메모리가 부족해 이 Whisper 모델을 쓸 수 없습니다 (필요 약 ${need shr 20}MB, 여유 ${free shr 20}MB). 다른 앱을 닫거나 더 작은 모델을 골라 주세요.")
        }
        val keys = env.keys.toTypedArray()
        val values = keys.map { env[it] ?: "" }.toTypedArray()
        for (device in wanted) {
            job.status = "Whisper 모델 불러오는 중 (${deviceLabel(device)})"
            val loadStart = System.nanoTime()
            if (device != "cpu" && key(device, model) !in goodDevices) saveAccel(key(device, model))
            val loaded = WhisperNative.init(model, device, keys, values)
            job.status = null
            DebugLog.d(TAG) { "load ${File(model).name} on $device ${if (loaded == 0L) "FAILED" else "ok"} ${(System.nanoTime() - loadStart) / 1_000_000} ms free=${free shr 20}MB rss=${rssMb()}MB" }
            if (loaded != 0L) {
                handle = loaded; loadedModel = model; loadedDevice = device
                return handle
            }
            if (device != "cpu") markFailed(device, model)
        }
        throw IllegalStateException("Whisper 모델을 불러오지 못했습니다. 메모리가 부족하거나 파일이 손상됐을 수 있으니 다시 받거나 더 작은 모델을 골라 주세요.")
    }

    /** 16 kHz mono samples, growing. */
    private class Samples {
        var data = FloatArray(RATE * 40); var size = 0
        fun add(v: Float) { if (size == data.size) data = data.copyOf(size * 2); data[size++] = v }
        fun drop(count: Int) { System.arraycopy(data, count, data, 0, size - count); size -= count }
    }

    /** The quietest 0.3 s between low and high seconds: where a piece ends (as on the PC). */
    private fun quietCut(samples: FloatArray, low: Int, high: Int): Int {
        val win = (0.3 * RATE).toInt(); val step = (0.1 * RATE).toInt()
        var best = Double.MAX_VALUE; var at = high * RATE
        var i = low * RATE
        while (i < high * RATE - win) {
            var energy = 0.0
            for (k in i until i + win) energy += samples[k] * samples[k]
            if (energy < best) { best = energy; at = i + (win shr 1) }
            i += step
        }
        return at
    }

    private fun run(job: Job, model: String, devices: List<String>, env: Map<String, String>, path: String, url: String, headers: Map<String, String>, from: Double, to: Double, offset: Double?, last: Boolean, maxPiece: Int) {
        var ctx = contextFor(model, devices, env, job)
        val threads = min(4, max(1, Runtime.getRuntime().availableProcessors()))
        val extractor = MediaExtractor()
        var codec: MediaCodec? = null
        try {
            if (path.isNotEmpty()) extractor.setDataSource(path) else extractor.setDataSource(url, headers)
            val track = (0 until extractor.trackCount).firstOrNull { extractor.getTrackFormat(it).getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
                ?: throw IllegalStateException("영상에 음성 트랙이 없습니다.")
            extractor.selectTrack(track)
            if (offset == null && from > 0) extractor.seekTo((from * 1e6).toLong(), MediaExtractor.SEEK_TO_PREVIOUS_SYNC)
            val format = extractor.getTrackFormat(track)
            val decoder = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME)!!)
            codec = decoder
            decoder.configure(format, null, null, 0)
            decoder.start()

            var rate = format.getInteger(MediaFormat.KEY_SAMPLE_RATE)
            var channels = format.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
            var floatPcm = false
            val buffer = Samples()
            // Where buffer[0] is in the episode (seconds); set by the first decoded sample.
            var base = Double.NaN
            // Resampling: the source samples averaged over each 1/16000 s.
            var position = 0.0; var acc = 0.0; var accCount = 0
            var decoded = 0L
            val info = MediaCodec.BufferInfo()
            var inputDone = false; var ended = false
            val recentEnd = if (to > 0) to else Double.POSITIVE_INFINITY

            fun decodeMore() {
                while (!ended && buffer.size < RATE * maxPiece) {
                    if (job.canceled) throw InterruptedException("canceled")
                    if (!inputDone) {
                        val index = decoder.dequeueInputBuffer(10000)
                        if (index >= 0) {
                            val input = decoder.getInputBuffer(index)!!
                            val size = extractor.readSampleData(input, 0)
                            if (size < 0) {
                                decoder.queueInputBuffer(index, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM); inputDone = true
                            } else {
                                decoder.queueInputBuffer(index, 0, size, extractor.sampleTime, 0); extractor.advance()
                            }
                        }
                    }
                    val out = decoder.dequeueOutputBuffer(info, 10000)
                    if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val f = decoder.outputFormat
                        rate = f.getInteger(MediaFormat.KEY_SAMPLE_RATE); channels = f.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
                        floatPcm = Build.VERSION.SDK_INT >= 24 && f.containsKey(MediaFormat.KEY_PCM_ENCODING) && f.getInteger(MediaFormat.KEY_PCM_ENCODING) == AudioFormat.ENCODING_PCM_FLOAT
                    } else if (out >= 0) {
                        if (info.size > 0) {
                            val pcm = decoder.getOutputBuffer(out)!!.order(ByteOrder.nativeOrder())
                            pcm.position(info.offset); pcm.limit(info.offset + info.size)
                            val count = if (floatPcm) info.size / 4 / channels else info.size / 2 / channels
                            val fb = if (floatPcm) pcm.asFloatBuffer() else null
                            val sb = if (floatPcm) null else pcm.asShortBuffer()
                            // The time of the first sample: the file's own (a seek lands before `from`), or, for the HLS
                            // stretch Rust fetched, `offset` plus what was decoded before.
                            val bufferStart = if (offset != null) offset + decoded.toDouble() / rate else info.presentationTimeUs / 1e6
                            val step = rate.toDouble() / RATE
                            for (i in 0 until count) {
                                val time = bufferStart + i.toDouble() / rate
                                if (time < from) continue
                                if (time >= recentEnd) { ended = true; break }
                                if (base.isNaN()) base = time
                                var sum = 0.0
                                for (c in 0 until channels) sum += if (fb != null) fb.get(i * channels + c).toDouble() else sb!!.get(i * channels + c) / 32768.0
                                acc += sum / channels; accCount++
                                position += 1.0
                                if (position >= step) { position -= step; buffer.add((acc / accCount).toFloat()); acc = 0.0; accCount = 0 }
                            }
                            decoded += count
                        }
                        decoder.releaseOutputBuffer(out, false)
                        if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) ended = true
                    }
                }
            }

            while (true) {
                decodeMore()
                if (job.canceled) throw InterruptedException("canceled")
                if (buffer.size == 0 || base.isNaN()) break
                // More of the episode follows in the next file: a tail under a piece waits for it (a cut there could split a word).
                if (ended && !last && buffer.size < RATE * maxPiece) break
                val cut = if (buffer.size <= RATE * maxPiece) buffer.size else quietCut(buffer.data, maxPiece * 3 / 5, maxPiece)
                val piece = buffer.data.copyOf(cut)
                var energy = 0.0
                for (v in piece) energy += v.toDouble() * v
                // A piece with next to no sound is left out: Whisper invents lines over silence.
                if (sqrt(energy / piece.size) >= 0.004) {
                    val pieceStart = System.nanoTime()
                    var answer = WhisperNative.transcribe(ctx, piece, threads)
                    // A GPU or NPU that fails on a piece is left for the next device (the CPU at the end), the piece run again.
                    while (answer == null && !job.canceled && loadedDevice != null && loadedDevice != "cpu") {
                        Log.w(TAG, "whisper piece failed on $loadedDevice: trying the next device")
                        markFailed(loadedDevice!!, model)
                        ctx = contextFor(model, devices, env, job)
                        answer = WhisperNative.transcribe(ctx, piece, threads)
                    }
                    if (job.canceled) throw InterruptedException("canceled")
                    answer ?: throw IllegalStateException("Whisper 음성 인식에 실패했습니다.")
                    loadedDevice?.takeIf { it != "cpu" && key(it, model) !in goodDevices }?.let { goodDevices.add(key(it, model)); saveAccel(null) }
                    val segments = JSONArray(String(answer, Charsets.UTF_8))
                    DebugLog.d(TAG) {
                        val ms = (System.nanoTime() - pieceStart) / 1_000_000
                        val seconds = cut.toDouble() / RATE
                        "piece at=${round2(base)} len=${round2(seconds)}s device=$loadedDevice took=${ms}ms speed=${round2(seconds * 1000 / ms.coerceAtLeast(1))}x threads=$threads rss=${rssMb()}MB lines=${segments.length()} " +
                            (0 until segments.length()).joinToString(" | ") { segments.getJSONArray(it).getString(2).trim() }
                    }
                    synchronized(job) {
                        for (i in 0 until segments.length()) {
                            val seg = segments.getJSONArray(i)
                            job.lines.put(JSONArray().put(round2(base + seg.getDouble(0))).put(round2(base + seg.getDouble(1))).put(seg.getString(2)))
                        }
                    }
                }
                buffer.drop(cut)
                base += cut.toDouble() / RATE
                job.reached = round2(base)
                if (ended && buffer.size == 0) break
            }
            if (job.reached < 0) job.reached = round2(if (base.isNaN()) from else base)
        } finally {
            try { codec?.stop() } catch (_: Exception) {}
            try { codec?.release() } catch (_: Exception) {}
            try { extractor.release() } catch (_: Exception) {}
        }
    }

    private fun round2(v: Double) = (v * 100).roundToLong() / 100.0
}
