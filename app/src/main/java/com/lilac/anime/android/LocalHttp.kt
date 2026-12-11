package com.lilac.anime.android

import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.ExecutorService
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Calls into the app's own Rust server on 127.0.0.1 (events from the hidden WebViews and the Cast layer). */
object LocalHttp {
    /**
     * POSTs [json] to `http://127.0.0.1:[port][path]` with the local token and returns the status code. The answer is
     * read to its end, so the connection goes back to HttpURLConnection's keep-alive pool for the next event.
     */
    fun postJson(port: Int, path: String, json: String, timeoutMs: Int): Int {
        val body = json.toByteArray(Charsets.UTF_8)
        val conn = URL("http://127.0.0.1:$port$path").openConnection() as HttpURLConnection
        try {
            conn.requestMethod = "POST"
            conn.connectTimeout = timeoutMs
            conn.readTimeout = timeoutMs
            conn.doOutput = true
            conn.setFixedLengthStreamingMode(body.size)
            conn.setRequestProperty("Content-Type", "application/json; charset=utf-8")
            conn.setRequestProperty(LocalAuth.HEADER, LocalAuth.token)
            conn.outputStream.use { it.write(body) }
            val code = conn.responseCode
            (if (code >= 400) conn.errorStream else conn.inputStream)?.use { it.readBytes() }
            return code
        } catch (e: Exception) {
            conn.disconnect()
            throw e
        }
    }

    /**
     * At most [threads] threads (named [name]-N), the rest queued; idle threads end after 30 s, so an executor that is
     * no longer used (an Activity that was recreated) leaves no thread behind.
     */
    fun boundedExecutor(threads: Int, name: String): ExecutorService {
        val count = AtomicInteger()
        return ThreadPoolExecutor(threads, threads, 30, TimeUnit.SECONDS, LinkedBlockingQueue()) { task ->
            Thread(task, "$name-${count.incrementAndGet()}").apply { isDaemon = true }
        }.apply { allowCoreThreadTimeOut(true) }
    }
}
