package com.lilac.anime.android.player

import android.content.Context
import android.util.Log
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean

class AiInterpModelStore(context: Context) {
    companion object {
        private const val TAG = "LilacAiModelStore"
        private const val BASE_URL =
            "https://raw.githubusercontent.com/nihui/rife-ncnn-vulkan/master/models/rife-v4.6/"
        const val PARAM_NAME = "flownet.param"
        const val BIN_NAME = "flownet.bin"
        const val PARAM_SHA256 = "724569596bcd1e7b9fa50455c604777ebed99746d2ef40aa86e31b5725f1053c"
        const val BIN_SHA256 = "f334ed2260149ce0188a6dcf049844e8b0cdd912e01cbcfb63553157d2508958"
        const val EXPECTED_TOTAL_BYTES = 16_532L + 10_614_320L

        fun dimensionsFor(res: String): Pair<Int, Int> = when (res) {
            "360p" -> 576 to 320
            else -> 512 to 288
        }
    }

    private val dir = File(context.filesDir, "ai-interp/rife-v4.6")
    private val downloading = AtomicBoolean(false)
    @Volatile private var cancelRequested = false

    fun paramFile(): File = File(dir, PARAM_NAME)
    fun binFile(): File = File(dir, BIN_NAME)

    fun isReady(): Boolean {
        val p = paramFile()
        val b = binFile()
        return p.isFile && p.length() > 1_000L && b.isFile && b.length() > 1_000_000L
    }

    fun status(): String = when {
        downloading.get() -> "downloading"
        isReady() -> "ready"
        else -> "missing"
    }

    fun delete(): Boolean {
        cancelRequested = true
        return dir.deleteRecursively()
    }

    fun download(
        onProgress: (progressPct: Int, message: String) -> Unit,
        onComplete: (ok: Boolean, message: String) -> Unit
    ) {
        if (isReady()) {
            onComplete(true, "RIFE 4.6 UHD 준비됨 (10MB)")
            return
        }
        if (!downloading.compareAndSet(false, true)) return
        cancelRequested = false

        Thread({
            try {
                dir.mkdirs()
                downloadOne(BASE_URL + PARAM_NAME, paramFile(), PARAM_SHA256, 0L, EXPECTED_TOTAL_BYTES, onProgress)
                downloadOne(BASE_URL + BIN_NAME, binFile(), BIN_SHA256, 16_532L, EXPECTED_TOTAL_BYTES, onProgress)
                Log.i(TAG, "NCNN RIFE 4.6 UHD ready: ${dir.absolutePath}")
                onComplete(true, "RIFE 4.6 UHD 준비 완료 (10MB)")
            } catch (t: Throwable) {
                Log.w(TAG, "Model download failed: ${t.message}")
                onComplete(false, t.message ?: "다운로드 오류")
            } finally {
                downloading.set(false)
            }
        }, "LilacAiDownload").start()
    }

    private fun downloadOne(
        url: String,
        target: File,
        expectedSha: String,
        baseOffset: Long,
        totalBytes: Long,
        onProgress: (Int, String) -> Unit
    ) {
        if (target.isFile && sha256(target).equals(expectedSha, ignoreCase = true)) return
        val part = File(target.parentFile, "${target.name}.part")
        var existing = if (part.isFile) part.length() else 0L
        var conn = openFollowingRedirects(url, existing)
        var code = conn.responseCode
        if (code == 416) {
            conn.disconnect()
            part.delete()
            existing = 0L
            conn = openFollowingRedirects(url, 0L)
            code = conn.responseCode
        }
        if (code != 200 && code != 206) {
            conn.disconnect()
            throw IllegalStateException("모델 다운로드 실패 (HTTP $code)")
        }
        val append = (code == 206 && existing > 0L)
        if (!append && existing > 0L) {
            part.delete()
            existing = 0L
        }
        var written = existing
        var lastPct = -1
        conn.inputStream.use { input ->
            FileOutputStream(part, append).use { out ->
                val buf = ByteArray(64 * 1024)
                while (true) {
                    if (cancelRequested) throw IllegalStateException("다운로드가 취소되었습니다")
                    val n = input.read(buf)
                    if (n < 0) break
                    out.write(buf, 0, n)
                    written += n
                    val pct = (((baseOffset + written) * 100L) / totalBytes.coerceAtLeast(1L)).toInt().coerceIn(0, 99)
                    if (pct != lastPct) {
                        lastPct = pct
                        onProgress(pct, "AI 모델 다운로드 중 ($pct%)")
                    }
                }
                out.flush()
            }
        }
        conn.disconnect()
        onProgress(99, "모델 무결성 확인 중...")
        val sha = sha256(part)
        if (!sha.equals(expectedSha, ignoreCase = true)) {
            part.delete()
            throw IllegalStateException("${target.name} 검증(SHA-256)에 실패했습니다")
        }
        if (target.exists()) target.delete()
        if (!part.renameTo(target)) {
            part.copyTo(target, overwrite = true)
            part.delete()
        }
    }

    private fun openFollowingRedirects(startUrl: String, rangeStart: Long): HttpURLConnection {
        var current = startUrl
        for (hop in 0 until 8) {
            val conn = (URL(current).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = 15_000
                readTimeout = 30_000
                setRequestProperty("User-Agent", "LilacAnime-Android")
                if (rangeStart > 0L) setRequestProperty("Range", "bytes=$rangeStart-")
            }
            val code = conn.responseCode
            if (code in 301..308 && code != 304) {
                val loc = conn.getHeaderField("Location")
                conn.disconnect()
                if (loc.isNullOrBlank()) throw IllegalStateException("리다이렉트 주소가 비어 있습니다")
                current = URL(URL(current), loc).toString()
                continue
            }
            return conn
        }
        throw IllegalStateException("리다이렉트가 너무 많습니다")
    }

    private fun sha256(file: File): String {
        val md = MessageDigest.getInstance("SHA-256")
        FileInputStream(file).use { fis ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = fis.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
        }
        return md.digest().joinToString("") { "%02x".format(it) }
    }
}
