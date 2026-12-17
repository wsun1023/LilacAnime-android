package com.lilac.anime.android

import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Applies or clears the process-wide Android WebView HTTP proxy override for the in-app DPI bypass proxy.
 * Covers both MainActivity's WebView and every HiddenWebViewManager instance while bypassing loopback
 * (`127.0.0.1` / `localhost`) and private LAN address ranges.
 */
object WebViewProxyManager {
    private const val TAG = "LilacDpiProxy"
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mainExecutor = Executor { runnable ->
        if (Looper.myLooper() == Looper.getMainLooper()) runnable.run() else mainHandler.post(runnable)
    }

    @Volatile
    var appliedPort: Int = 0
        private set

    fun isSupported(): Boolean {
        return try {
            WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)
        } catch (_: Throwable) {
            false
        }
    }

    fun isApplied(): Boolean = appliedPort > 0

    fun updateAsync(enabled: Boolean, port: Int, onComplete: (supported: Boolean, applied: Boolean) -> Unit) {
        if (!isSupported()) {
            appliedPort = 0
            mainExecutor.execute { onComplete(false, false) }
            return
        }

        val targetPort = if (enabled && port > 0) port else 0
        val settled = AtomicBoolean(false)
        fun finish(ok: Boolean) {
            if (settled.compareAndSet(false, true)) {
                appliedPort = if (ok && targetPort > 0) targetPort else 0
                onComplete(true, appliedPort > 0)
            }
        }

        // Guard against a stalled WebView callback so startup or toggle requests never hang.
        mainHandler.postDelayed({ finish(false) }, 3000L)

        mainExecutor.execute {
            try {
                val controller = ProxyController.getInstance()
                if (targetPort > 0) {
                    val builder = ProxyConfig.Builder()
                        .addProxyRule("http://127.0.0.1:$targetPort")
                        .addBypassRule("127.0.0.1")
                        .addBypassRule("localhost")
                        .addBypassRule("[::1]")
                        .addBypassRule("<local>")
                        .addBypassRule("10.*")
                        .addBypassRule("192.168.*")
                        .addBypassRule("169.254.*")
                    for (second in 16..31) {
                        builder.addBypassRule("172.$second.*")
                    }
                    controller.setProxyOverride(builder.build(), mainExecutor) {
                        DebugLog.i(TAG) { "WebView proxy override applied: 127.0.0.1:$targetPort" }
                        finish(true)
                    }
                } else {
                    controller.clearProxyOverride(mainExecutor) {
                        DebugLog.i(TAG) { "WebView proxy override cleared" }
                        finish(true)
                    }
                }
            } catch (t: Throwable) {
                Log.w(TAG, "WebView proxy override failed: ${t.message}")
                finish(false)
            }
        }
    }

    fun updateBlocking(enabled: Boolean, port: Int): Pair<Boolean, Boolean> {
        val future = CompletableFuture<Pair<Boolean, Boolean>>()
        updateAsync(enabled, port) { supported, applied ->
            future.complete(supported to applied)
        }
        return try {
            future.get(3500L, TimeUnit.MILLISECONDS)
        } catch (_: Exception) {
            isSupported() to isApplied()
        }
    }
}
