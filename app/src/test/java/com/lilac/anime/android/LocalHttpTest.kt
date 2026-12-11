package com.lilac.anime.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class LocalHttpTest {
    /** One HTTP request read off [server] (head and body), answered with [status]. */
    private fun serveOnce(server: ServerSocket, status: String): CompletableFuture<String> {
        val request = CompletableFuture<String>()
        Thread {
            server.accept().use { sock ->
                val input = sock.getInputStream()
                val head = ByteArrayOutputStream()
                while (!head.toString("UTF-8").endsWith("\r\n\r\n")) head.write(input.read())
                val text = head.toString("UTF-8")
                val length = Regex("(?i)content-length: *(\\d+)").find(text)!!.groupValues[1].toInt()
                val body = ByteArray(length).also { var read = 0; while (read < length) read += input.read(it, read, length - read) }
                sock.getOutputStream().write("HTTP/1.1 $status\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".toByteArray())
                request.complete(text + String(body, Charsets.UTF_8))
            }
        }.start()
        return request
    }

    @Test
    fun postsJsonWithTheLocalToken() {
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            val request = serveOnce(server, "200 OK")
            val code = LocalHttp.postJson(server.localPort, "/__lilac_wv_event", """{"id":7,"type":"request"}""", 5000)
            val seen = request.get(5, TimeUnit.SECONDS)
            assertEquals(200, code)
            assertTrue(seen.startsWith("POST /__lilac_wv_event HTTP/1.1"))
            assertTrue(seen.contains("${LocalAuth.HEADER}: ${LocalAuth.token}"))
            assertTrue(seen.endsWith("""{"id":7,"type":"request"}"""))
        }
    }

    @Test
    fun errorStatusIsReturnedNotThrown() {
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            serveOnce(server, "403 Forbidden")
            assertEquals(403, LocalHttp.postJson(server.localPort, "/x", "{}", 5000))
        }
    }

    @Test
    fun boundedExecutorRunsEverythingOnAtMostItsThreads() {
        val executor = LocalHttp.boundedExecutor(2, "test")
        val names = java.util.Collections.synchronizedSet(HashSet<String>())
        val done = CountDownLatch(20)
        repeat(20) { executor.execute { names.add(Thread.currentThread().name); Thread.sleep(5); done.countDown() } }
        assertTrue(done.await(5, TimeUnit.SECONDS))
        assertTrue("threads: $names", names.size <= 2)
        executor.shutdown()
    }
}
