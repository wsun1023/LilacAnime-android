package com.lilac.anime.android.player

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.os.SystemClock
import android.view.ViewGroup
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import org.json.JSONObject

/** Only this WebView renders media. The foreground app owns the controls. */
class MoeniPlayer(
    private val container: ViewGroup,
    private val send: (JSONObject) -> Unit,
    private val onFrame: () -> Unit,
    private val onError: () -> Unit,
) {
    private var browser: WebView? = null
    private var status = ""
    private var deadline = 0L
    private var paused = false

    @SuppressLint("SetJavaScriptEnabled")
    fun load(options: JSONObject) {
        val uri = Uri.parse(options.optString("url"))
        val hash = uri.encodedFragment
        if (uri.scheme != "https" || uri.encodedAuthority != "moeni.net" ||
            uri.encodedPath?.matches(Regex("/[0-9]+")) != true || uri.query != null || hash.isNullOrEmpty()) {
            onError()
            return
        }
        val base = uri.buildUpon().fragment(null).build().toString()
        val script = container.context.assets.open("moeni-player.js").bufferedReader().use { it.readText() }
        val target = JSONObject.quote("#$hash")
        // Pass only playback preferences, never app headers or credentials.
        val initial = JSONObject()
            .put("startSec", options.optDouble("startSec", 0.0))
            .put("volume", options.optDouble("volume", 1.0).coerceIn(0.0, 1.0))
            .put("muted", options.optBoolean("muted"))
            .put("rate", options.optDouble("rate", 1.0).coerceIn(0.25, 4.0))
        val web = WebView(container.context).apply {
            setBackgroundColor(Color.BLACK)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.mediaPlaybackRequiresUserGesture = false
            settings.setSupportMultipleWindows(true)
            isFocusable = false
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
                    request.isForMainFrame && request.url.toString().substringBefore('#') != base

                override fun onPageFinished(view: WebView, url: String) {
                    if (view !== browser || url.substringBefore('#') != base) return
                    view.evaluateJavascript("($script)($target, $initial)", null)
                    if (paused) command(JSONObject().put("type", "pause"))
                }
            }
        }
        browser = web
        container.addView(web, ViewGroup.LayoutParams(-1, -1))
        deadline = SystemClock.elapsedRealtime() + 30000
        web.loadUrl(base)
        web.postDelayed(tick, 300)
    }

    private val tick = object : Runnable {
        override fun run() {
            val web = browser ?: return
            web.evaluateJavascript("window.lilacMedia?.()") { raw ->
                if (browser !== web) return@evaluateJavascript
                val data = runCatching { JSONObject(raw) }.getOrNull()
                if (data != null && data.optDouble("duration") > 0) {
                    deadline = SystemClock.elapsedRealtime() + 30000
                    update(data)
                } else if (SystemClock.elapsedRealtime() > deadline) {
                    onError()
                }
                if (browser === web) web.postDelayed(this, 250)
            }
        }
    }

    private fun update(data: JSONObject) {
        val next = data.optString("status")
        if (next == "error") return onError()
        if (status.isEmpty()) {
            onFrame()
            send(JSONObject().put("type", "firstFrame"))
            send(JSONObject().put("type", "ready").put("duration", data.optDouble("duration"))
                .put("videoWidth", data.optInt("videoWidth")).put("videoHeight", data.optInt("videoHeight")))
        }
        val time = JSONObject().put("type", "time")
        for (key in listOf("duration", "currentTime", "rate", "bufferedEnd")) {
            time.put(key, data.optDouble(key, 0.0))
        }
        send(time)
        if (next != status) {
            status = next
            send(JSONObject().put("type", "state").put("status", next))
        }
    }

    fun command(msg: JSONObject) {
        when (msg.optString("type")) {
            "pause" -> paused = true
            "play" -> paused = false
            "volume", "rate", "seek" -> Unit
            else -> return
        }
        browser?.evaluateJavascript("window.lilacMedia?.($msg)", null)
    }

    fun release() {
        val web = browser ?: return
        browser = null
        web.removeCallbacks(tick)
        container.removeView(web)
        web.destroy()
    }
}
