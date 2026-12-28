package com.lilac.anime.android

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.net.Uri
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.Collections
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 보안 확인(Turnstile 등)이 필요한 자막 사이트 글을 앱 내 WebView로 그대로 띄운다.
 * 사용자가 직접 다운로드 버튼 클릭 및 보안 확인을 완료하면 내려받는 파일을 가로채 임시 경로로 넘긴다.
 */
object SubtitleWebView {
    private const val TAG = "LilacSubWebView"
    private const val MAX_BYTES = 50 * 1024 * 1024
    private const val SCROLL_JS =
        "(() => { const el = document.querySelector('button.og-link-button[data-file-url], button[data-file-url]:not(.og-font-link)'); if (el) el.scrollIntoView({ behavior: 'smooth', block: 'center' }); })();"

    private val FILE_EXT_RE = Regex("\\.(?:ass|ssa|srt|vtt|smi|zip|rar|7z)$", RegexOption.IGNORE_CASE)
    private val DL_QUERY_KEYS = setOf("token", "signature", "x-amz-signature", "expires", "download", "response-content-disposition")

    fun run(activity: Activity, url: String, title: String): JSONObject {
        val parsed = Uri.parse(url)
        if ((parsed.scheme != "https" && parsed.scheme != "http") || VerifyWebView.isPrivateHost(parsed.host)) {
            return JSONObject().put("error", "올바른 자막 페이지 주소가 아니에요.")
        }
        val done = CompletableFuture<JSONObject>()
        activity.runOnUiThread {
            try {
                if (activity.isFinishing) {
                    done.complete(JSONObject().put("canceled", true))
                } else {
                    show(activity, url, title, done)
                }
            } catch (e: Exception) {
                Log.w(TAG, "subtitle webview", e)
                done.complete(JSONObject().put("error", "자막 다운로드 창을 열지 못했어요."))
            }
        }
        return try {
            done.get(9, TimeUnit.MINUTES)
        } catch (_: Exception) {
            JSONObject().put("error", "자막 다운로드 시간이 초과되었습니다.")
        }
    }

    private fun isGoogleDriveUrl(uri: Uri): Boolean {
        val host = uri.host?.lowercase() ?: return false
        return host == "drive.google.com" || host == "drive.usercontent.google.com" || host == "docs.google.com"
    }

    private fun looksLikeDownloadUrl(uri: Uri): Boolean {
        val host = uri.host?.lowercase() ?: return false
        if (host == "challenges.cloudflare.com" || host.endsWith(".cloudflare.com")) return false
        val path = uri.path?.lowercase() ?: ""
        if (path.contains("/file/") || path.contains("/download") || FILE_EXT_RE.containsMatchIn(path)) return true
        if (host == "cdn.erulabo.com" || host.endsWith(".r2.cloudflarestorage.com") || host.endsWith(".amazonaws.com") || host == "storage.googleapis.com") {
            return true
        }
        val names = try { uri.queryParameterNames } catch (_: Exception) { emptySet<String>() }
        return names.any { it.lowercase() in DL_QUERY_KEYS }
    }

    private fun looksLikePayload(bytes: ByteArray): Boolean {
        if (bytes.size < 16) return false
        if (bytes[0] == 'P'.code.toByte() && bytes[1] == 'K'.code.toByte()) return true
        if (bytes.size >= 6 && bytes[0] == 0x37.toByte() && bytes[1] == 0x7A.toByte() && bytes[2] == 0xBC.toByte() && bytes[3] == 0xAF.toByte()) return true
        if (bytes.size >= 4 && bytes[0] == 'R'.code.toByte() && bytes[1] == 'a'.code.toByte() && bytes[2] == 'r'.code.toByte() && bytes[3] == '!'.code.toByte()) return true
        val head = String(bytes, 0, minOf(bytes.size, 2048), Charsets.UTF_8).trimStart('\uFEFF')
        return head.startsWith("WEBVTT") || head.contains("[Script Info]", ignoreCase = true) || head.contains("<sami", ignoreCase = true) || head.contains("-->")
    }

    private fun fetchUrl(startUrl: String, referer: String, userAgent: String, cookies: CookieManager): FetchResult {
        var current = startUrl
        for (hop in 0 until 6) {
            val uri = Uri.parse(current)
            if ((uri.scheme != "https" && uri.scheme != "http") || VerifyWebView.isPrivateHost(uri.host)) {
                throw IllegalArgumentException("blocked host")
            }
            val conn = (URL(current).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = 15000
                readTimeout = 45000
                requestMethod = "GET"
                setRequestProperty("User-Agent", userAgent)
                if (referer.isNotEmpty()) setRequestProperty("Referer", referer)
                val ck = cookies.getCookie(current)
                if (!ck.isNullOrEmpty()) setRequestProperty("Cookie", ck)
            }
            try {
                val code = conn.responseCode
                if (code in 300..399) {
                    val loc = conn.getHeaderField("Location") ?: throw IllegalStateException("redirect without location")
                    current = URL(URL(current), loc).toString()
                    if (isGoogleDriveUrl(Uri.parse(current))) {
                        return FetchResult.DriveRedirect(current)
                    }
                    continue
                }
                if (code !in 200..299) {
                    throw IllegalStateException("HTTP $code")
                }
                val contentType = conn.contentType ?: ""
                val disposition = conn.getHeaderField("Content-Disposition") ?: ""
                val out = ByteArrayOutputStream()
                val buf = ByteArray(16384)
                conn.inputStream.use { input ->
                    var total = 0
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        total += n
                        if (total > MAX_BYTES) throw IllegalStateException("file too large")
                        out.write(buf, 0, n)
                    }
                }
                return FetchResult.File(current, contentType, disposition, out.toByteArray())
            } finally {
                conn.disconnect()
            }
        }
        throw IllegalStateException("too many redirects")
    }

    private sealed class FetchResult {
        data class DriveRedirect(val url: String) : FetchResult()
        data class File(
            val finalUrl: String,
            val contentType: String,
            val contentDisposition: String,
            val bytes: ByteArray,
        ) : FetchResult()
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun show(activity: Activity, url: String, postTitle: String, done: CompletableFuture<JSONObject>) {
        val cookies = CookieManager.getInstance()
        val dialog = Dialog(activity, android.R.style.Theme_Black_NoTitleBar)
        val density = activity.resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()

        val label = postTitle.trim().ifEmpty { Uri.parse(url).host ?: "자막 다운로드" }
        val promptText = "$label\n자막 다운로드 버튼을 눌러 보안 확인을 완료해 주세요"

        val header = TextView(activity).apply {
            text = promptText
            setTextColor(Color.WHITE)
            textSize = 13f
            maxLines = 2
            setPadding(dp(16), dp(10), dp(8), dp(10))
        }
        val close = Button(activity).apply { text = "닫기" }
        val bar = LinearLayout(activity).apply {
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.rgb(30, 30, 30))
            addView(header, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            addView(close)
        }

        val capturing = AtomicBoolean(false)
        val dismissed = AtomicBoolean(false)
        val bypassUrls = Collections.synchronizedSet(HashSet<String>())
        lateinit var web: WebView

        fun startCapture(downloadUrl: String, referer: String, userAgent: String, hintDisposition: String?, fromOverride: Boolean) {
            if (dismissed.get() || !capturing.compareAndSet(false, true)) return
            activity.runOnUiThread {
                if (!dismissed.get()) header.text = "$label\n자막을 불러오는 중..."
            }
            Thread({
                try {
                    when (val res = fetchUrl(downloadUrl, referer, userAgent, cookies)) {
                        is FetchResult.DriveRedirect -> {
                            done.complete(JSONObject().put("driveUrl", res.url))
                            activity.runOnUiThread {
                                if (dialog.isShowing) dialog.dismiss()
                            }
                            return@Thread
                        }
                        is FetchResult.File -> {
                            val disp = res.contentDisposition.ifEmpty { hintDisposition ?: "" }
                            val isHtml = res.contentType.contains("text/html", ignoreCase = true) ||
                                res.contentType.contains("application/xhtml", ignoreCase = true)
                            val hasAttachment = disp.contains("attachment", ignoreCase = true) || disp.contains("filename", ignoreCase = true)
                            if (fromOverride && isHtml && !hasAttachment && !looksLikePayload(res.bytes)) {
                                capturing.set(false)
                                bypassUrls.add(downloadUrl)
                                activity.runOnUiThread {
                                    if (!dismissed.get()) {
                                        header.text = promptText
                                        web.loadUrl(downloadUrl)
                                    }
                                }
                                return@Thread
                            }
                            val tmpDir = File(activity.cacheDir, "tmp").apply { mkdirs() }
                            val outFile = File(tmpDir, "subtitle_dl_${System.currentTimeMillis()}.bin")
                            outFile.writeBytes(res.bytes)
                            done.complete(
                                JSONObject()
                                    .put("path", outFile.absolutePath)
                                    .put("contentDisposition", disp)
                                    .put("url", res.finalUrl)
                            )
                            activity.runOnUiThread {
                                if (dialog.isShowing) dialog.dismiss()
                            }
                        }
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "capture failed for $downloadUrl", e)
                    capturing.set(false)
                    activity.runOnUiThread {
                        if (!dismissed.get()) {
                            header.text = "$label\n다운로드에 실패했어요. 버튼을 다시 눌러 주세요"
                        }
                    }
                }
            }, "lilac-sub-dl").apply { isDaemon = true }.start()
        }

        web = WebView(activity).apply {
            settings.apply {
                javaScriptEnabled = true
                domStorageEnabled = true
                allowFileAccess = false
                allowContentAccess = false
                javaScriptCanOpenWindowsAutomatically = false
                setSupportMultipleWindows(false)
                mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            }
            cookies.setAcceptCookie(true)
            cookies.setAcceptThirdPartyCookies(this, true)
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                    val to = request?.url ?: return true
                    if ((to.scheme != "https" && to.scheme != "http") || VerifyWebView.isPrivateHost(to.host)) {
                        return true
                    }
                    if (request.isForMainFrame) {
                        val toStr = to.toString()
                        if (isGoogleDriveUrl(to)) {
                            done.complete(JSONObject().put("driveUrl", toStr))
                            if (dialog.isShowing) dialog.dismiss()
                            return true
                        }
                        if (bypassUrls.remove(toStr)) return false
                        if (looksLikeDownloadUrl(to)) {
                            val ua = view?.settings?.userAgentString ?: ""
                            startCapture(toStr, view?.url ?: url, ua, null, fromOverride = true)
                            return true
                        }
                    }
                    return false
                }

                override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                    val to = request?.url ?: return null
                    val webScheme = to.scheme == "http" || to.scheme == "https" || to.scheme == "ws" || to.scheme == "wss"
                    return if (webScheme && VerifyWebView.isPrivateHost(to.host)) {
                        WebResourceResponse("text/plain", "utf-8", ByteArrayInputStream(ByteArray(0)))
                    } else {
                        null
                    }
                }

                override fun onPageFinished(view: WebView?, loadedUrl: String?) {
                    super.onPageFinished(view, loadedUrl)
                    view?.evaluateJavascript(SCROLL_JS, null)
                }

                override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                    dialog.dismiss()
                    return true
                }
            }
            setDownloadListener { dlUrl, ua, contentDisposition, _, _ ->
                val to = Uri.parse(dlUrl)
                if ((to.scheme == "https" || to.scheme == "http") && !VerifyWebView.isPrivateHost(to.host)) {
                    if (isGoogleDriveUrl(to)) {
                        done.complete(JSONObject().put("driveUrl", dlUrl))
                        if (dialog.isShowing) dialog.dismiss()
                        return@setDownloadListener
                    }
                    startCapture(dlUrl, web.url ?: url, ua.ifEmpty { settings.userAgentString }, contentDisposition, fromOverride = false)
                }
            }
        }

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.rgb(30, 30, 30))
            addView(bar)
            addView(web, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        }
        dialog.window?.let { WindowCompat.setDecorFitsSystemWindows(it, false) }
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            WindowInsetsCompat.CONSUMED
        }
        dialog.setOnDismissListener {
            dismissed.set(true)
            cookies.flush()
            if (!done.isDone) done.complete(JSONObject().put("canceled", true))
            root.removeView(web)
            web.destroy()
        }
        close.setOnClickListener { dialog.dismiss() }
        dialog.setContentView(root)
        dialog.show()
        dialog.window?.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        web.loadUrl(url)
    }
}
