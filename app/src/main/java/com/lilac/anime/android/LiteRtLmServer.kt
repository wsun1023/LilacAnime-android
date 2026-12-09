package com.lilac.anime.android

import android.system.Os
import android.util.Log
import com.google.ai.edge.litertlm.Backend
import com.google.ai.edge.litertlm.Content
import com.google.ai.edge.litertlm.Contents
import com.google.ai.edge.litertlm.Conversation
import com.google.ai.edge.litertlm.ConversationConfig
import com.google.ai.edge.litertlm.Engine
import com.google.ai.edge.litertlm.EngineConfig
import com.google.ai.edge.litertlm.Message
import com.google.ai.edge.litertlm.SamplerConfig
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * LiteRT-LM (.litertlm) inside the :localai process, behind the same loopback OpenAI-style server llama-server gives
 * (GET /health, GET /props, POST /v1/chat/completions), so rust/src/ipc/translate/llama.rs talks to both alike.
 *
 * One line is one request: each gets its own Conversation, made and closed around it (subtitles carry their two
 * previous lines in the prompt, and one long Conversation would fill the KV cache). Requests run one at a time.
 */
object LiteRtLmServer {
    private const val TAG = "LilacLiteRtLm"

    data class Config(
        val modelPath: String,
        val port: Int,
        /** "npu" | "gpu" | "cpu" */
        val backend: String,
        /** "qualcomm" | "samsung" | "mediatek" | "google" | "" */
        val npuVendor: String,
        /** Where the vendor's runtime is (QNN HTP libraries for Qualcomm), as 설정 downloaded it. */
        val npuLibDir: String,
        val nativeLibDir: String,
        val maxNumTokens: Int,
        val cacheDir: String,
        val threads: Int,
        /** An NPU model compiled on the phone (NPU_Uncompiled), not one built ahead for this vendor's NPU. */
        val npuJit: Boolean,
    ) {
        companion object {
            fun fromJson(o: JSONObject) = Config(
                modelPath = o.optString("modelPath"),
                port = o.optInt("port"),
                backend = o.optString("backend", "cpu"),
                npuVendor = o.optString("npuVendor", ""),
                npuLibDir = o.optString("npuLibDir", ""),
                nativeLibDir = o.optString("nativeLibDir", ""),
                maxNumTokens = o.optInt("maxNumTokens", 2048),
                cacheDir = o.optString("cacheDir", ""),
                threads = o.optInt("threads", 4),
                npuJit = o.optBoolean("npuJit", false),
            )
        }
    }

    private val inference = ReentrantLock()
    private val stopSignal = CountDownLatch(1)
    @Volatile private var engine: Engine? = null
    @Volatile private var socket: ServerSocket? = null
    @Volatile private var active: Conversation? = null
    @Volatile private var ready = false
    @Volatile private var stopping = false
    @Volatile private var backendName = ""
    private var log: OutputStream? = null

    private fun log(line: String) {
        Log.i(TAG, line)
        synchronized(this) {
            try {
                log?.apply { write("$line\n".toByteArray(Charsets.UTF_8)); flush() }
            } catch (_: Exception) {}
        }
    }

    /** Runs until terminate() (0) or until the engine cannot load (negative). Blocks the calling thread. */
    fun run(config: Config, logPath: String): Int {
        if (logPath.isNotBlank()) {
            try { log = FileOutputStream(logPath, true) } catch (_: Exception) {}
        }
        backendName = config.backend
        log("I litert-lm: model=${File(config.modelPath).name} backend=${config.backend} vendor=${config.npuVendor.ifEmpty { "-" }} port=${config.port}")

        val server = try {
            ServerSocket(config.port, 16, InetAddress.getByName("127.0.0.1")).also { it.reuseAddress = true }
        } catch (e: Exception) {
            log("E litert-lm: cannot listen on ${config.port}: ${e.message}")
            return -111
        }
        socket = server
        val pool = Executors.newCachedThreadPool { r -> Thread(r, "LilacLiteRtHttp").apply { isDaemon = true } }
        val acceptor = Thread({
            while (!stopping) {
                val client = try { server.accept() } catch (_: Exception) { break }
                pool.execute { serve(client) }
            }
        }, "LilacLiteRtAccept").apply { isDaemon = true; start() }

        var watch: CompileWatch? = null
        val code = try {
            val backend = backendFor(config)
            if (config.backend == "npu" && config.npuJit) watch = CompileWatch.start()
            val started = System.currentTimeMillis()
            val made = Engine(
                EngineConfig(
                    modelPath = config.modelPath,
                    backend = backend,
                    maxNumTokens = config.maxNumTokens,
                    cacheDir = config.cacheDir.ifBlank { null },
                )
            )
            engine = made
            made.initialize()
            // A model the NPU compiler could not take still loads, its body on the CPU (XNNPACK): slower than the CPU
            // backend itself, so it is a failed NPU start, not a ready one.
            watch?.finish()?.let { why ->
                throw IllegalStateException("NPU 컴파일에 실패해 모델 본체가 CPU에서 돌게 되어 중단했습니다 ($why). GPU용 LiteRT-LM 모델을 써 주세요.")
            }
            ready = true
            log("I litert-lm: engine ready on ${config.backend} in ${System.currentTimeMillis() - started} ms")
            stopSignal.await()
            0
        } catch (t: Throwable) {
            log("E litert-lm: engine init failed on ${config.backend}: ${t.javaClass.simpleName}: ${t.message ?: ""}".take(600))
            -110
        } finally {
            watch?.stop()
            stopping = true
            ready = false
            try { server.close() } catch (_: Exception) {}
            acceptor.interrupt()
            pool.shutdownNow()
            inference.withLock {
                try { engine?.close() } catch (_: Throwable) {}
                engine = null
            }
            log("I litert-lm: stopped")
            synchronized(this) { try { log?.close() } catch (_: Exception) {}; log = null }
        }
        return code
    }

    fun terminate() {
        stopping = true
        try { active?.cancelProcess() } catch (_: Throwable) {}
        try { socket?.close() } catch (_: Exception) {}
        stopSignal.countDown()
    }

    /**
     * Reads this process's LiteRT log while an NPU engine loads. LiteRT-LM's Kotlin API does not say whether the NPU
     * compiler took the model; LiteRT logs "0 compiler plugins were applied successfully" (or "Failed to apply compiler
     * plugins") when it did not and runs that model on the CPU instead.
     */
    private class CompileWatch(private val process: Process) {
        @Volatile private var failure: String? = null
        private val reader = Thread({
            try {
                process.inputStream.bufferedReader().forEachLine { line ->
                    if (failure == null && FAILED.containsMatchIn(line)) failure = line.substringAfter("] ").trim().take(160)
                }
            } catch (_: Exception) {}
        }, "LilacLiteRtWatch").apply { isDaemon = true; start() }

        /** The failure line seen, if any; the reader gets a moment to catch up first. */
        fun finish(): String? {
            reader.join(300)
            return failure
        }

        fun stop() {
            try { process.destroy() } catch (_: Exception) {}
        }

        companion object {
            private val FAILED = Regex("""\b0 compiler plugins were applied successfully|Failed to apply compiler plugins""")

            fun start(): CompileWatch? = try {
                // -T 1: only what is logged from now on (plus one line); --pid: this process only (an app may read its own).
                CompileWatch(ProcessBuilder("logcat", "-v", "raw", "-T", "1", "--pid=${android.os.Process.myPid()}", "litert:I", "*:S").redirectErrorStream(true).start())
            } catch (e: Exception) {
                Log.w(TAG, "cannot watch the LiteRT log: ${e.message}")
                null
            }
        }
    }

    // --- backends --------------------------------------------------------------------------------------------------

    private fun backendFor(config: Config): Backend = when (config.backend) {
        "npu" -> Backend.NPU(nativeLibraryDir = dispatchDir(config))
        "gpu" -> Backend.GPU()
        else -> Backend.CPU(numOfThreads = config.threads)
    }

    /**
     * The folder LiteRT looks for the NPU dispatch in, holding only this phone's vendor's (an APK may carry more than
     * one, and LiteRT takes the first it finds). Qualcomm's is the downloaded QNN folder, its dispatch linked in beside
     * the QNN libraries it loads from there; others get a folder of their own under the cache.
     */
    private fun dispatchDir(config: Config): String {
        val (lib, dir) = when (config.npuVendor) {
            "qualcomm" -> listOf("libLiteRtDispatch_Qualcomm.so", "libLiteRtCompilerPlugin_Qualcomm.so") to File(config.npuLibDir)
            "samsung" -> listOf("libLiteRtDispatch_Samsung.so", "libLiteRtCompilerPlugin_Samsung.so") to File(config.cacheDir, "litert-dispatch/samsung")
            "mediatek" -> listOf("libLiteRtDispatch_MediaTek.so", "libLiteRtCompilerPlugin_MediaTek.so") to File(config.cacheDir, "litert-dispatch/mediatek")
            "google" -> listOf("libLiteRtDispatch_GoogleTensor.so", "libLiteRtCompilerPlugin_google_tensor.so") to File(config.cacheDir, "litert-dispatch/google_tensor")
            else -> throw IllegalStateException("no NPU vendor")
        }
        dir.mkdirs()
        for (name in lib) {
            val source = File(config.nativeLibDir, name)
            val link = File(dir, name)
            if (!source.exists()) {
                if (name == lib.first()) throw IllegalStateException("No usable Dispatch runtime found ($name)")
                continue
            }
            try {
                if (link.exists() || isLink(link)) link.delete()
                Os.symlink(source.absolutePath, link.absolutePath)
            } catch (e: Exception) {
                log("W litert-lm: symlink $name failed (${e.message}); copying")
                source.copyTo(link, overwrite = true)
            }
        }
        if (config.npuVendor == "qualcomm") {
            val dsp = "${dir.absolutePath};/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp"
            Os.setenv("ADSP_LIBRARY_PATH", dsp, true)
            Os.setenv("CDSP_LIBRARY_PATH", dsp, true)
        }
        log("I litert-lm: NPU dispatch dir ${dir.absolutePath}")
        return dir.absolutePath
    }

    private fun isLink(file: File) = try { Os.lstat(file.absolutePath); true } catch (_: Exception) { false }

    // --- HTTP ------------------------------------------------------------------------------------------------------

    private fun serve(client: Socket) {
        client.use { s ->
            try {
                s.soTimeout = 130_000
                val input = BufferedInputStream(s.getInputStream())
                val head = readHead(input) ?: return
                val lines = head.split("\r\n")
                val parts = lines.first().split(" ")
                if (parts.size < 2) return
                val method = parts[0]
                val path = parts[1].substringBefore('?')
                val length = lines.drop(1).firstOrNull { it.startsWith("content-length:", ignoreCase = true) }
                    ?.substringAfter(':')?.trim()?.toIntOrNull() ?: 0
                val body = if (length > 0) readBody(input, length) else ""
                val (status, json) = route(method, path, body)
                respond(s.getOutputStream(), status, json)
            } catch (_: SocketException) {
            } catch (e: Exception) {
                Log.w(TAG, "request failed: ${e.message}")
            }
        }
    }

    private fun route(method: String, path: String, body: String): Pair<Int, JSONObject> = when {
        method == "GET" && path == "/health" ->
            if (ready) 200 to JSONObject().put("status", "ok").put("engine", "litert-lm").put("backend", backendName)
            else 503 to JSONObject().put("status", "loading model").put("engine", "litert-lm")
        method == "GET" && path == "/props" ->
            200 to JSONObject().put("chat_template", "").put("engine", "litert-lm").put("backend", backendName)
        method == "POST" && path == "/v1/chat/completions" -> complete(body)
        else -> 404 to JSONObject().put("error", JSONObject().put("message", "not found"))
    }

    private fun complete(body: String): Pair<Int, JSONObject> {
        if (!ready) return 503 to error("model is loading")
        val request = try { JSONObject(body) } catch (_: Exception) { return 400 to error("bad JSON") }
        val messages = request.optJSONArray("messages") ?: JSONArray()
        val system = StringBuilder()
        val turns = ArrayList<Pair<String, String>>()
        for (i in 0 until messages.length()) {
            val m = messages.optJSONObject(i) ?: continue
            val text = contentText(m.opt("content"))
            when (m.optString("role")) {
                "system" -> { if (system.isNotEmpty()) system.append('\n'); system.append(text) }
                "assistant", "model" -> turns.add("model" to text)
                else -> turns.add("user" to text)
            }
        }
        val last = turns.indexOfLast { it.first == "user" }
        if (last < 0) return 400 to error("no user message")
        val history = turns.subList(0, last).map { (role, text) -> if (role == "model") Message.model(text) else Message.user(text) }
        val temperature = request.optDouble("temperature", 0.3).coerceAtLeast(0.0)
        val topK = request.optInt("top_k", 64).let { if (temperature == 0.0) 1 else if (it <= 0) 64 else it }
        val topP = request.optDouble("top_p", 0.95).let { if (it <= 0.0 || it > 1.0) 1.0 else it }
        val maxTokens = request.optInt("max_tokens", 512).coerceIn(16, 2048)
        val kwargs = request.optJSONObject("chat_template_kwargs")
        val extra = HashMap<String, Any>()
        if (kwargs != null) {
            val keys = kwargs.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                when (val v = kwargs.opt(k)) {
                    is Boolean, is String, is Number -> extra[k] = v
                }
            }
        }
        val engine = engine ?: return 503 to error("engine stopped")
        val started = System.currentTimeMillis()
        val reply = inference.withLock {
            if (stopping) return 503 to error("stopping")
            try {
                engine.createConversation(
                    ConversationConfig(
                        systemInstruction = if (system.isEmpty()) null else Contents.of(system.toString()),
                        initialMessages = history,
                        samplerConfig = SamplerConfig(topK = topK, topP = topP, temperature = temperature, seed = request.optInt("seed", 0)),
                        maxOutputToken = maxTokens,
                    )
                ).use { conversation ->
                    active = conversation
                    try {
                        conversation.sendMessage(turns[last].second, extra)
                    } finally {
                        active = null
                    }
                }
            } catch (t: Throwable) {
                log("E litert-lm: generate failed: ${t.javaClass.simpleName}: ${t.message ?: ""}".take(400))
                return 500 to error(t.message ?: t.javaClass.simpleName)
            }
        }
        val text = reply.contents.contents.filterIsInstance<Content.Text>().joinToString("") { it.text }
        DebugLog.d(TAG) { "answered in ${System.currentTimeMillis() - started} ms" }
        val choice = JSONObject()
            .put("index", 0)
            .put("finish_reason", "stop")
            .put("message", JSONObject().put("role", "assistant").put("content", text))
        return 200 to JSONObject()
            .put("object", "chat.completion")
            .put("created", System.currentTimeMillis() / 1000)
            .put("model", "litert-lm")
            .put("choices", JSONArray().put(choice))
    }

    private fun contentText(content: Any?): String = when (content) {
        is String -> content
        is JSONArray -> (0 until content.length()).mapNotNull { i ->
            content.optJSONObject(i)?.takeIf { it.optString("type", "text") == "text" }?.optString("text")
        }.joinToString("\n")
        else -> ""
    }

    private fun error(message: String) = JSONObject().put("error", JSONObject().put("message", message))

    private fun readHead(input: InputStream): String? {
        val out = ByteArrayOutputStream()
        var matched = 0
        val end = byteArrayOf('\r'.code.toByte(), '\n'.code.toByte(), '\r'.code.toByte(), '\n'.code.toByte())
        while (out.size() < 65536) {
            val b = input.read()
            if (b < 0) return null
            out.write(b)
            matched = if (b.toByte() == end[matched]) matched + 1 else if (b.toByte() == end[0]) 1 else 0
            if (matched == 4) return out.toString(Charsets.ISO_8859_1.name()).trimEnd()
        }
        return null
    }

    private fun readBody(input: InputStream, length: Int): String {
        val buf = ByteArray(length.coerceAtMost(4 * 1024 * 1024))
        var read = 0
        while (read < buf.size) {
            val n = input.read(buf, read, buf.size - read)
            if (n < 0) break
            read += n
        }
        return String(buf, 0, read, Charsets.UTF_8)
    }

    private fun respond(out: OutputStream, status: Int, json: JSONObject) {
        val body = json.toString().toByteArray(Charsets.UTF_8)
        val reason = when (status) { 200 -> "OK"; 400 -> "Bad Request"; 404 -> "Not Found"; 503 -> "Service Unavailable"; else -> "Error" }
        val head = "HTTP/1.1 $status $reason\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: ${body.size}\r\nConnection: close\r\n\r\n"
        out.write(head.toByteArray(Charsets.ISO_8859_1))
        out.write(body)
        out.flush()
    }
}
