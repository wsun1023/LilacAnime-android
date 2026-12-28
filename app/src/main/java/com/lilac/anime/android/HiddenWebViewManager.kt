package com.lilac.anime.android

import android.annotation.SuppressLint
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

class HiddenWebViewManager(
    private val container: FrameLayout
) {
    companion object {
        private const val TAG = "LilacHiddenWebView"

        // Injected at document_start into the top frame AND every cross-origin iframe
        // (e.g. flixcloud.cc, nested Animenosub/Linkkf players) via WebViewCompat.
        private val FRAME_AGENT_JS = """
            (function() {
              if (window.__lilacAgentInstalled) return;
              window.__lilacAgentInstalled = true;
              var fid = 'f_' + Math.random().toString(36).slice(2) + '_' + Date.now();
              var isMain = (window === window.top);
              function send(obj) {
                try {
                  if (window.__lilacFrameBridge && window.__lilacFrameBridge.postMessage) {
                    window.__lilacFrameBridge.postMessage(JSON.stringify(obj));
                  }
                } catch (e) {}
              }
              function register() {
                send({
                  type: 'frame-register',
                  frameId: fid,
                  url: String(location.href || ''),
                  isMain: isMain
                });
              }
              if (window.__lilacFrameBridge) {
                window.__lilacFrameBridge.onmessage = function(ev) {
                  var msg;
                  try { msg = JSON.parse(ev.data); } catch (e) { return; }
                  if (!msg || msg.type !== 'eval') return;
                  var callId = msg.callId;
                  var code = String(msg.code || '');
                  Promise.resolve().then(function() {
                    if (code === "window.__pk||''") {
                      return window.__pk || '';
                    }
                    if (code === "document.documentElement.innerHTML||''") {
                      return (document.documentElement && document.documentElement.innerHTML) || '';
                    }
                    try {
                      return (0, eval)(code);
                    } catch (evalErr) {
                      if (code.indexOf('you have been blocked') >= 0) {
                        var t = ((document.title || '') + ' ' + ((document.body && document.body.innerText) || '')).toLowerCase();
                        return {
                          ready: document.readyState === 'complete',
                          blocked: t.indexOf('you have been blocked') >= 0,
                          missing: /404|file could not be found|file not found/.test((document.title || '').toLowerCase()) || t.indexOf('this file could not be found') >= 0
                        };
                      }
                      if (code.indexOf('lilacClicked') >= 0) {
                        document.querySelectorAll('video').forEach(function(v) { v.muted = true; try { v.play().catch(function(){}); } catch(e) {} });
                        var els = Array.prototype.slice.call(document.querySelectorAll('button,[role=button],.play,.vjs-big-play-button,.jw-display-icon-container,.jw-icon-display,.jwplayer'));
                        var play = els.find(function(e) { return /play|재생|watch|jw-display|jw-icon-display/i.test(String(e.innerText || e.getAttribute('aria-label') || e.className || '')); });
                        if (play && !play.dataset.lilacClicked) { play.dataset.lilacClicked = '1'; try { play.click(); } catch(e) {} }
                        var jw = [];
                        try {
                          var api = window.jwplayer && window.jwplayer();
                          var item = api && api.getPlaylistItem && api.getPlaylistItem();
                          if (item && item.file) jw.push(item.file);
                          if (item && Array.isArray(item.sources)) item.sources.forEach(function(s) { if (s && s.file) jw.push(s.file); });
                          if (api && api.play) api.play();
                        } catch (e) {}
                        var resources = (performance.getEntriesByType ? performance.getEntriesByType('resource') : []).map(function(e) { return e.name; });
                        return {
                          urls: jw.concat(resources).filter(function(u) { return /\.(m3u8|mp4|webm)(\?|$)/i.test(u) && !/runative|magsrv|juneworewyjyna|pxltag/i.test(u); }),
                          pk: window.__pk || ''
                        };
                      }
                      throw evalErr;
                    }
                  }).then(function(res) {
                    send({
                      type: 'eval-result',
                      callId: callId,
                      result: res === undefined ? null : res
                    });
                  }).catch(function(err) {
                    send({
                      type: 'eval-result',
                      callId: callId,
                      error: String(err && err.message ? err.message : err)
                    });
                  });
                };
              }
              register();
              document.addEventListener('DOMContentLoaded', register);
              window.addEventListener('load', register);
              setTimeout(register, 300);
              setTimeout(register, 1200);
            })();
        """.trimIndent()
    }

    private data class FrameRecord(
        val frameId: String,
        @Volatile var url: String,
        val isMain: Boolean,
        @Volatile var replyProxy: JavaScriptReplyProxy?,
        /** The origin the frame's messages come from (WebMessageListener's sourceOrigin). */
        val origin: String
    )

    /**
     * An eval waiting for its result in hidden WebView [webViewId]: [origin] is the frame's for a frame eval, null for
     * the top frame's.
     */
    private class PendingEval(val webViewId: Int, val future: CompletableFuture<JSONObject>, val origin: String?)

    private data class ManagedWebView(
        val id: Int,
        val webView: WebView,
        val frames: ConcurrentHashMap<String, FrameRecord> = ConcurrentHashMap()
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    // Every subresource of a scraped page is an event: a few threads, not one per request (ad-heavy pages made hundreds).
    private val eventExecutor = LocalHttp.boundedExecutor(4, "LilacWvEvent")
    private val webViews = ConcurrentHashMap<Int, ManagedWebView>()
    // Keyed by random call ids (EvalSecurity.newCallId): a frame cannot guess another frame's pending eval.
    private val pendingEvals = ConcurrentHashMap<String, PendingEval>()

    @Volatile
    var appPort: Int = 0

    private inner class EvalBridge {
        @JavascriptInterface
        fun onResult(callId: String, jsonStr: String) {
            // Only top-frame evals answer here; a frame's answer comes through __lilacFrameBridge with its origin.
            val pending = pendingEvals[callId]?.takeIf { it.origin == null } ?: return
            pendingEvals.remove(callId)
            try {
                pending.future.complete(JSONObject(jsonStr))
            } catch (e: Exception) {
                pending.future.complete(JSONObject().put("error", e.message ?: "Invalid JSON"))
            }
        }
    }

    private fun postEventToApp(payload: JSONObject) {
        val port = appPort
        if (port <= 0) return
        eventExecutor.execute {
            try {
                LocalHttp.postJson(port, "/__lilac_wv_event", payload.toString(), 5000)
            } catch (e: Exception) {
                Log.w(TAG, "Event post failed: ${e.message}")
            }
        }
    }

    /** Ends at once every eval still waiting on hidden WebView [id] (destroyed, or its renderer gone). */
    private fun failPendingEvals(id: Int, reason: String) {
        pendingEvals.entries.removeIf { (_, pending) ->
            (pending.webViewId == id).also { if (it) pending.future.complete(JSONObject().put("error", reason)) }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    fun create(id: Int, width: Int, height: Int) {
        val done = CompletableFuture<Unit>()
        mainHandler.post {
            try {
                val wv = WebView(container.context).apply {
                    layoutParams = FrameLayout.LayoutParams(
                        width.coerceIn(320, 1280),
                        height.coerceIn(240, 900)
                    )
                    alpha = 0.01f
                    settings.apply {
                        javaScriptEnabled = true
                        domStorageEnabled = true
                        databaseEnabled = true
                        mediaPlaybackRequiresUserGesture = false
                        // Images and media over http still load; http scripts, XHR and frames on https pages do not.
                        mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
                        allowFileAccess = false
                        javaScriptCanOpenWindowsAutomatically = false
                        setSupportMultipleWindows(false)
                    }
                    CookieManager.getInstance().setAcceptCookie(true)
                    CookieManager.getInstance().setAcceptThirdPartyCookies(this, true)
                    addJavascriptInterface(EvalBridge(), "__lilacHiddenBridge")
                    webChromeClient = object : WebChromeClient() {
                        // Debug builds only: the scraped sites' console goes to logcat as LilacHiddenWeb.
                        override fun onConsoleMessage(cm: android.webkit.ConsoleMessage?): Boolean {
                            if (!BuildConfig.DEBUG || cm == null) return false // release: WebView's default handling, as before
                            Log.d("LilacHiddenWeb", "#$id [${cm.messageLevel()}] ${cm.message()} (${cm.sourceId()}:${cm.lineNumber()})")
                            return true
                        }
                        override fun onJsAlert(view: WebView?, url: String?, message: String?, result: android.webkit.JsResult?): Boolean {
                            result?.cancel(); return true
                        }
                        override fun onJsConfirm(view: WebView?, url: String?, message: String?, result: android.webkit.JsResult?): Boolean {
                            result?.cancel(); return true
                        }
                        override fun onJsPrompt(view: WebView?, url: String?, message: String?, defaultValue: String?, result: android.webkit.JsPromptResult?): Boolean {
                            result?.cancel(); return true
                        }
                    }
                    webViewClient = object : WebViewClient() {
                        // Unhandled, a killed renderer takes the whole app process with it (see MainActivity).
                        override fun onRenderProcessGone(view: WebView?, detail: android.webkit.RenderProcessGoneDetail?): Boolean {
                            Log.w(TAG, "hidden #$id render process gone (crash: ${detail?.didCrash()})")
                            // Out of the list too: an eval sent to a destroyed WebView would wait out its whole timeout.
                            if (webViews[id]?.webView === view) webViews.remove(id)
                            failPendingEvals(id, "WebView renderer gone")
                            view?.let {
                                (it.parent as? ViewGroup)?.removeView(it)
                                it.destroy()
                            }
                            return true
                        }

                        override fun shouldOverrideUrlLoading(
                            view: WebView?,
                            request: WebResourceRequest?
                        ): Boolean {
                            val u = request?.url?.toString() ?: return false
                            // Block non-HTTP(S) ad redirects (intent://, market://, etc.)
                            val blocked = !(u.startsWith("http://") || u.startsWith("https://") || u.startsWith("about:") || u.startsWith("data:"))
                            if (blocked) DebugLog.d(TAG) { "hidden #$id blocked navigation: $u" }
                            return blocked
                        }

                        override fun shouldInterceptRequest(
                            view: WebView?,
                            request: WebResourceRequest?
                        ): WebResourceResponse? {
                            if (request != null) {
                                val reqUrl = request.url.toString()
                                val hdrs = JSONObject()
                                request.requestHeaders?.forEach { (k, v) -> hdrs.put(k, v) }
                                val lower = reqUrl.lowercase()
                                val resType = when {
                                    lower.contains(".mp4") || lower.contains(".webm") -> "media"
                                    lower.contains(".m3u8") || lower.contains("master.txt") -> "xhr"
                                    else -> "other"
                                }
                                if (resType != "other") DebugLog.d(TAG) { "hidden #$id $resType request: $reqUrl" }
                                postEventToApp(
                                    JSONObject()
                                        .put("id", id)
                                        .put("type", "request")
                                        .put("url", reqUrl)
                                        .put("method", request.method ?: "GET")
                                        .put("resourceType", resType)
                                        .put("headers", hdrs)
                                )
                            }
                            return super.shouldInterceptRequest(view, request)
                        }

                        override fun onPageFinished(view: WebView?, url: String?) {
                            super.onPageFinished(view, url)
                            DebugLog.d(TAG) { "hidden #$id page finished: $url" }
                            postEventToApp(
                                JSONObject()
                                    .put("id", id)
                                    .put("type", "page-finished")
                                    .put("url", url ?: "")
                            )
                        }

                        override fun onReceivedError(
                            view: WebView?,
                            request: WebResourceRequest?,
                            error: WebResourceError?
                        ) {
                            super.onReceivedError(view, request, error)
                            DebugLog.w(TAG) { "hidden #$id load error ${error?.errorCode} ${error?.description} for ${request?.url} (main frame: ${request?.isForMainFrame})" }
                            if (request?.isForMainFrame == true) {
                                postEventToApp(
                                    JSONObject()
                                        .put("id", id)
                                        .put("type", "fail-load")
                                        .put("url", request.url.toString())
                                        .put("code", error?.errorCode ?: -1)
                                        .put("description", error?.description?.toString() ?: "Load error")
                                )
                            }
                        }
                    }
                }

                val managed = ManagedWebView(id, wv)

                // Register cross-origin iframe messaging & document-start frame agent
                if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
                    WebViewCompat.addWebMessageListener(
                        wv,
                        "__lilacFrameBridge",
                        setOf("*")
                    ) { _, message, sourceOrigin, isMainFrame, replyProxy ->
                        val raw = message.data ?: return@addWebMessageListener
                        val origin = sourceOrigin.toString()
                        try {
                            val obj = JSONObject(raw)
                            when (obj.optString("type")) {
                                "frame-register" -> {
                                    val fid = obj.optString("frameId")
                                    // A frame may only claim a page on its own origin.
                                    val url = EvalSecurity.registeredUrl(obj.optString("url"), origin)
                                    if (fid.isNotEmpty()) {
                                        val existing = managed.frames[fid]
                                        if (existing != null) {
                                            if (existing.origin != origin) {
                                                Log.w(TAG, "Frame $fid re-registered from another origin: ignored")
                                                return@addWebMessageListener
                                            }
                                            existing.url = url
                                            existing.replyProxy = replyProxy
                                        } else {
                                            DebugLog.d(TAG) { "hidden #$id frame $fid registered ($origin, main=$isMainFrame)" }
                                            managed.frames[fid] = FrameRecord(fid, url, isMainFrame, replyProxy, origin)
                                        }
                                        postEventToApp(
                                            JSONObject()
                                                .put("id", id)
                                                .put("type", "frame-update")
                                                .put("frameId", fid)
                                                .put("url", url)
                                                .put("isMain", isMainFrame)
                                        )
                                    }
                                }
                                "eval-result" -> {
                                    val callId = obj.optString("callId")
                                    val pending = pendingEvals[callId] ?: return@addWebMessageListener
                                    // The answer must come from the frame the eval was sent to.
                                    if (pending.origin == null || pending.origin != origin) {
                                        Log.w(TAG, "Eval result from an unexpected origin: ignored")
                                        return@addWebMessageListener
                                    }
                                    pendingEvals.remove(callId)
                                    val resObj = JSONObject()
                                    if (obj.has("error")) {
                                        resObj.put("error", obj.optString("error"))
                                    } else {
                                        resObj.put("result", obj.opt("result"))
                                    }
                                    pending.future.complete(resObj)
                                }
                            }
                        } catch (e: Exception) {
                            Log.w(TAG, "Frame bridge message error: ${e.message}")
                        }
                    }
                }

                if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
                    WebViewCompat.addDocumentStartJavaScript(wv, FRAME_AGENT_JS, setOf("*"))
                }

                container.addView(wv)
                webViews[id] = managed
                DebugLog.d(TAG) { "hidden #$id created (${width}x${height})" }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to create hidden WebView $id", e)
            } finally {
                done.complete(Unit)
            }
        }
        try { done.get(5, TimeUnit.SECONDS) } catch (_: Exception) {}
    }

    fun setUserAgent(id: Int, ua: String) {
        val done = CompletableFuture<Unit>()
        mainHandler.post {
            try {
                webViews[id]?.webView?.settings?.userAgentString = ua
            } finally {
                done.complete(Unit)
            }
        }
        try { done.get(3, TimeUnit.SECONDS) } catch (_: Exception) {}
    }

    fun load(
        id: Int,
        url: String,
        referer: String,
        userAgent: String,
        baseURLForDataURL: String,
        extraHeaders: Map<String, String> = emptyMap()
    ) {
        val done = CompletableFuture<Unit>()
        mainHandler.post {
            try {
                val managed = webViews[id] ?: run {
                    Log.w(TAG, "load: hidden #$id does not exist")
                    return@post
                }
                val wv = managed.webView
                managed.frames.clear()
                DebugLog.d(TAG) { "hidden #$id load ${url.take(200)} (referer=$referer)" }
                if (userAgent.isNotEmpty()) {
                    wv.settings.userAgentString = userAgent
                }
                if (url.startsWith("data:text/html")) {
                    val comma = url.indexOf(',')
                    val rawHtml = if (comma >= 0) Uri.decode(url.substring(comma + 1)) else ""
                    val base = baseURLForDataURL.ifEmpty { "https://reanime.cz/" }
                    wv.loadDataWithBaseURL(base, rawHtml, "text/html", "utf-8", null)
                } else {
                    val headers = mutableMapOf<String, String>()
                    for ((k, v) in extraHeaders) {
                        val lower = k.lowercase()
                        if (lower == "user-agent" || lower == "host" || lower == "content-length") continue
                        if (lower == "cookie") {
                            val cm = CookieManager.getInstance()
                            v.split(';').map { it.trim() }.filter { it.contains('=') }.forEach { cm.setCookie(url, it) }
                            cm.flush()
                            continue
                        }
                        headers[k] = v
                    }
                    if (referer.isNotEmpty() && headers.keys.none { it.equals("referer", ignoreCase = true) }) {
                        headers["Referer"] = referer
                    }
                    if (headers.isEmpty()) wv.loadUrl(url) else wv.loadUrl(url, headers)
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to load URL in hidden WebView $id", e)
            } finally {
                done.complete(Unit)
            }
        }
        try { done.get(5, TimeUnit.SECONDS) } catch (_: Exception) {}
    }

    fun eval(id: Int, code: String, frameId: String = ""): JSONObject {
        val managed = webViews[id] ?: return JSONObject().put("error", "WebView $id not found")
        val callId = EvalSecurity.newCallId()
        val future = CompletableFuture<JSONObject>()

        // If targeting a specific child/cross-origin frame, dispatch via its WebMessage replyProxy
        if (frameId.isNotEmpty()) {
            val frame = managed.frames[frameId]
            val proxy = frame?.replyProxy
            if (frame == null || proxy == null) {
                return JSONObject().put("error", "Frame $frameId not available")
            }
            // Only that frame's origin may answer (checked in the eval-result handler).
            pendingEvals[callId] = PendingEval(id, future, frame.origin)
            val msg = JSONObject()
                .put("type", "eval")
                .put("callId", callId)
                .put("code", code)
                .toString()
            mainHandler.post {
                try {
                    if (webViews[id] == null) {
                        pendingEvals.remove(callId)?.future?.complete(JSONObject().put("error", "WebView destroyed"))
                    } else {
                        proxy.postMessage(msg)
                    }
                } catch (e: Exception) {
                    pendingEvals.remove(callId)?.future?.complete(JSONObject().put("error", e.message ?: "Frame post failed"))
                }
            }
            return try {
                future.get(15, TimeUnit.SECONDS)
            } catch (_: Exception) {
                Log.w(TAG, "hidden #$id frame $frameId eval timed out: ${code.take(120)}")
                pendingEvals.remove(callId)
                JSONObject().put("error", "Frame JS eval timeout")
            }
        }

        // Top-frame eval via WebView.evaluateJavascript directly (NO eval(), so page CSP 'unsafe-eval' never blocks it).
        pendingEvals[callId] = PendingEval(id, future, null)
        val quotedId = JSONObject.quote(callId)
        val exprCode = code.trim().trimEnd(';').trim()
        val exprWrapped = """
            (() => {
              (async () => {
                try {
                  const __res = await (
            $exprCode
                  );
                  let __out;
                  try { __out = JSON.stringify({ result: __res === undefined ? null : __res }); }
                  catch (_) { __out = '{"result":null}'; }
                  __lilacHiddenBridge.onResult($quotedId, __out);
                } catch (__e) {
                  __lilacHiddenBridge.onResult($quotedId, JSON.stringify({ error: String(__e && __e.message ? __e.message : __e) }));
                }
              })();
              return 1;
            })();
        """.trimIndent()
        val blockWrapped = """
            (() => {
              (async () => {
                try {
                  const __res = await (async () => {
            $code
                  })();
                  let __out;
                  try { __out = JSON.stringify({ result: __res === undefined ? null : __res }); }
                  catch (_) { __out = '{"result":null}'; }
                  __lilacHiddenBridge.onResult($quotedId, __out);
                } catch (__e) {
                  __lilacHiddenBridge.onResult($quotedId, JSON.stringify({ error: String(__e && __e.message ? __e.message : __e) }));
                }
              })();
              return 1;
            })();
        """.trimIndent()

        mainHandler.post {
            val current = webViews[id]?.webView
            if (current == null) {
                pendingEvals.remove(callId)?.future?.complete(JSONObject().put("error", "WebView destroyed"))
            } else {
                val runBlock = {
                    val still = webViews[id]?.webView
                    if (still == null) {
                        pendingEvals.remove(callId)?.future?.complete(JSONObject().put("error", "WebView destroyed"))
                    } else {
                        still.evaluateJavascript(blockWrapped) { blockStatus ->
                            if (blockStatus != "1") {
                                pendingEvals.remove(callId)?.future?.complete(JSONObject().put("error", "JS syntax error"))
                            }
                        }
                    }
                }
                if (exprCode.isEmpty()) {
                    runBlock()
                } else {
                    current.evaluateJavascript(exprWrapped) { exprStatus ->
                        if (exprStatus != "1") runBlock()
                    }
                }
            }
        }

        return try {
            future.get(30, TimeUnit.SECONDS)
        } catch (_: Exception) {
            Log.w(TAG, "hidden #$id eval timed out: ${code.take(120)}")
            pendingEvals.remove(callId)
            JSONObject().put("error", "JS eval timeout")
        }
    }

    fun destroy(id: Int) {
        mainHandler.post {
            val managed = webViews.remove(id) ?: return@post
            DebugLog.d(TAG) { "hidden #$id destroyed" }
            failPendingEvals(id, "WebView destroyed")
            managed.frames.clear()
            val wv = managed.webView
            try {
                wv.stopLoading()
                (wv.parent as? ViewGroup)?.removeView(wv)
                wv.destroy()
            } catch (_: Exception) {}
        }
    }

    fun destroyAll() {
        for (id in webViews.keys.toList()) {
            destroy(id)
        }
    }
}
