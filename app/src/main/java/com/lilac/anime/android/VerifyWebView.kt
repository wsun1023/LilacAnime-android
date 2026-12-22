package com.lilac.anime.android

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.net.Uri
import android.os.Handler
import android.os.Looper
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
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

/**
 * 만화·소설 확장의 사이트가 사람인지 확인할 때(Cloudflare) 그 사이트를 화면에 그대로 띄운다. 확인은 사용자가 직접 하고,
 * 앱은 끝난 뒤 그 사이트의 쿠키만 읽는다 (rust/src/ext/webview.rs verify). 자동으로 통과하려 하지 않는다.
 */
object VerifyWebView {
    private const val TAG = "LilacVerify"
    private const val CLEARANCE = "cf_clearance="

    /** 이 기기와 그 안의 네트워크 주소: 사이트의 페이지가 앱의 서버나 공유기에 요청하지 못하게 한다. */
    fun isPrivateHost(host: String?): Boolean {
        val h = host?.trim('[', ']')?.trimEnd('.')?.lowercase() ?: return true
        if (h.isEmpty() || h == "localhost" || h.endsWith(".localhost") || h.endsWith(".local")) return true
        if (h.contains(':')) return h == "::1" || h == "::" || h.startsWith("fc") || h.startsWith("fd") || h.startsWith("fe80") || h.startsWith("::ffff:")
        // 마지막 마디가 수(8·10·16진수)면 IPv4 주소다. 평범한 네 마디 10진수가 아니면 숨기려는 주소로 본다.
        val labels = h.split('.')
        if (!Regex("[0-9]+|0x[0-9a-f]*").matches(labels.last())) return false
        val parts = labels.map { label -> label.toIntOrNull()?.takeIf { it in 0..255 && it.toString() == label } }
        if (parts.size != 4 || parts.any { it == null }) return true
        val (a, b) = parts.map { it!! }
        return a == 0 || a == 10 || a == 127 || a >= 224 || (a == 172 && b in 16..31) || (a == 192 && b == 168) || (a == 169 && b == 254) || (a == 100 && b in 64..127)
    }

    /** 창을 닫을 때까지 기다린다 (브리지의 작업 스레드에서). */
    fun run(activity: Activity, url: String, userAgent: String): JSONObject {
        val done = CompletableFuture<String>()
        activity.runOnUiThread {
            try {
                if (activity.isFinishing) done.complete("") else show(activity, url, userAgent, done)
            } catch (e: Exception) {
                Log.w(TAG, "verify window", e)
                done.completeExceptionally(e)
            }
        }
        return try {
            JSONObject().put("cookie", done.get(9, TimeUnit.MINUTES))
        } catch (e: Exception) {
            JSONObject().put("error", "인증 창을 열지 못했어요.")
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun show(activity: Activity, url: String, userAgent: String, done: CompletableFuture<String>) {
        val cookies = CookieManager.getInstance()
        val before = clearance(cookies.getCookie(url))
        val dialog = Dialog(activity, android.R.style.Theme_Black_NoTitleBar)
        val handler = Handler(Looper.getMainLooper())
        val density = activity.resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()

        val title = TextView(activity).apply {
            text = "${Uri.parse(url).host}\n확인이 끝나면 자동으로 닫혀요"
            setTextColor(Color.WHITE)
            textSize = 13f
            setPadding(dp(16), dp(10), dp(8), dp(10))
        }
        val close = Button(activity).apply { text = "완료" }
        val bar = LinearLayout(activity).apply {
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.rgb(30, 30, 30))
            addView(title, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            addView(close)
        }
        val web = WebView(activity).apply {
            settings.apply {
                javaScriptEnabled = true
                domStorageEnabled = true
                allowFileAccess = false
                allowContentAccess = false
                userAgentString = userAgent
                mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            }
            cookies.setAcceptCookie(true)
            cookies.setAcceptThirdPartyCookies(this, true)
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                    val to = request?.url ?: return true
                    return (to.scheme != "https" && to.scheme != "http") || isPrivateHost(to.host)
                }

                override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                    val to = request?.url ?: return null
                    val web = to.scheme == "http" || to.scheme == "https" || to.scheme == "ws" || to.scheme == "wss"
                    return if (web && isPrivateHost(to.host)) WebResourceResponse("text/plain", "utf-8", ByteArrayInputStream(ByteArray(0))) else null
                }

                override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                    dialog.dismiss()
                    return true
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
        // 새로 받은 확인 쿠키가 보이면 창을 닫는다. 전부터 있던 쿠키는 사이트가 받아 주지 않은 것이다.
        val watch = object : Runnable {
            override fun run() {
                val now = clearance(cookies.getCookie(url))
                if (now != null && now != before) dialog.dismiss() else handler.postDelayed(this, 700)
            }
        }
        dialog.setOnDismissListener {
            handler.removeCallbacks(watch)
            cookies.flush()
            done.complete(cookies.getCookie(url) ?: "")
            root.removeView(web)
            web.destroy()
        }
        close.setOnClickListener { dialog.dismiss() }
        dialog.setContentView(root)
        dialog.show()
        dialog.window?.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        web.loadUrl(url)
        handler.postDelayed(watch, 1500)
    }

    private fun clearance(cookie: String?): String? =
        cookie?.split(';')?.map { it.trim() }?.firstOrNull { it.startsWith(CLEARANCE) }
}
