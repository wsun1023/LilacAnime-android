package com.lilac.anime.android

import android.content.Context
import android.util.Log
import android.webkit.CookieManager
import android.webkit.WebResourceResponse
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.URL
import java.net.URLEncoder
import java.util.concurrent.Executors

class NativeBridgeServer private constructor() {
    interface Delegate {
        val hiddenWebViews: HiddenWebViewManager
        fun onServerReady(port: Int, url: String, dpiProxyPort: Int)
        fun onStatus(msg: String)
        fun onError(err: String)
        fun onOpenDialog(opts: JSONObject): List<String>?
        fun onSaveFiles(body: JSONObject): JSONObject
        fun onShareFiles(body: JSONObject): JSONObject
        fun onOpenExternal(url: String)
        fun onOpenPath(path: String)
        fun onFullscreen(enabled: Boolean)
        /** 만화·소설 리더: 화면을 돌리지 않고 시스템 바만 숨긴다. */
        fun onReader(enabled: Boolean)
        /** 확장의 사이트를 화면에 띄워 사용자가 직접 인증하게 하고, 그 사이트의 쿠키를 준다. */
        fun onVerify(url: String, userAgent: String): JSONObject
        /** 보안 확인이 필요한 자막 페이지를 화면에 띄워 사용자가 직접 내려받은 파일을 받는다. */
        fun onDownloadWebView(url: String, title: String): JSONObject
        fun onTheme(light: Boolean)
        fun onBrightness(value: Float?): Float
        fun onVolume(value: Float?): Float
        fun onKeepScreenOn(enabled: Boolean)
        fun onCast(path: String, body: JSONObject): JSONObject
        fun onRequestNotificationPermission()
    }

    companion object {
        private const val TAG = "LilacBridgeServer"

        @Volatile
        private var instance: NativeBridgeServer? = null

        fun getOrStart(): NativeBridgeServer {
            return instance ?: synchronized(this) {
                instance ?: NativeBridgeServer().also {
                    it.start()
                    instance = it
                }
            }
        }
    }

    private val serverSocket = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))
    private val executor = Executors.newCachedThreadPool()
    private val stateLock = Any()

    @Volatile
    private var running = true

    @Volatile
    private var activeDelegate: Delegate? = null

    @Volatile
    var appContext: Context? = null
    @Volatile
    var localAiManager: LocalAiManager? = null
    var appUpdater: AppUpdater? = null

    private val speechDetector = SpeechDetector()
    private val audioFingerprintExtractor = AudioFingerprintExtractor()
    private val whisperService = WhisperService()

    private var readyPort: Int = 0
    private var readyUrl: String = ""
    private var readyDpiPort: Int = 0
    private var lastStatus: String = ""
    private var lastError: String = ""

    val port: Int get() = serverSocket.localPort

    fun attach(delegate: Delegate) {
        val snapPort: Int
        val snapUrl: String
        val snapDpiPort: Int
        val snapStatus: String
        val snapError: String
        DebugLog.d(TAG) { "delegate attached" }
        synchronized(stateLock) {
            activeDelegate = delegate
            snapPort = readyPort
            snapUrl = readyUrl
            snapDpiPort = readyDpiPort
            snapStatus = lastStatus
            snapError = lastError
        }
        if (snapPort > 0 && snapUrl.isNotEmpty()) {
            delegate.hiddenWebViews.appPort = snapPort
            delegate.onServerReady(snapPort, snapUrl, snapDpiPort)
        } else if (snapError.isNotEmpty()) {
            delegate.onError(snapError)
        } else if (snapStatus.isNotEmpty()) {
            delegate.onStatus(snapStatus)
        }
    }

    fun detach(delegate: Delegate) {
        synchronized(stateLock) {
            if (activeDelegate === delegate) {
                activeDelegate = null
                DebugLog.d(TAG) { "delegate detached" }
            }
        }
    }

    fun start() {
        DebugLog.i(TAG) { "native bridge listening on 127.0.0.1:$port" }
        executor.execute {
            while (running) {
                try {
                    val client = serverSocket.accept()
                    executor.execute { handleClient(client) }
                } catch (e: Exception) {
                    if (running) Log.w(TAG, "Accept error: ${e.message}")
                }
            }
        }
    }

    fun stop() {
        running = false
        try { serverSocket.close() } catch (_: Exception) {}
        executor.shutdownNow()
    }

    private fun handleClient(socket: Socket) {
        socket.use { sock ->
            sock.soTimeout = 65000
            val input = BufferedInputStream(sock.getInputStream())
            val headerBytes = ByteArrayOutputStream()
            var state = 0
            while (true) {
                val b = input.read()
                if (b == -1) return
                headerBytes.write(b)
                if (headerBytes.size() > 65536) return
                if (b == '\r'.code && (state == 0 || state == 2)) state++
                else if (b == '\n'.code && (state == 1 || state == 3)) state++
                else state = 0
                if (state == 4) break
            }
            val headerStr = headerBytes.toString("UTF-8")
            val lines = headerStr.split("\r\n")
            if (lines.isEmpty()) return
            val parts = lines[0].split(" ")
            if (parts.size < 2) return
            val path = parts[1].substringBefore("?")
            var contentLength = 0L
            var authToken: String? = null
            for (i in 1 until lines.size) {
                val idx = lines[i].indexOf(':')
                if (idx > 0) {
                    val hName = lines[i].substring(0, idx).trim()
                    val hVal = lines[i].substring(idx + 1).trim()
                    if (hName.equals("Content-Length", ignoreCase = true)) {
                        contentLength = hVal.toLongOrNull() ?: -1L
                    } else if (hName.equals(LocalAuth.HEADER, ignoreCase = true)) {
                        authToken = hVal
                    }
                }
            }
            if (!LocalAuth.matches(authToken)) {
                Log.w(TAG, "rejected $path: bad token")
                respond(sock, 403, "Forbidden", JSONObject().put("error", "forbidden"))
                return
            }
            if (contentLength < 0 || contentLength > 32L * 1024 * 1024) {
                respond(sock, 413, "Payload Too Large", JSONObject().put("error", "payload too large"))
                return
            }
            val len = contentLength.toInt()
            val bodyBuf = ByteArray(len)
            var readTotal = 0
            while (readTotal < len) {
                val r = input.read(bodyBuf, readTotal, len - readTotal)
                if (r <= 0) break
                readTotal += r
            }
            val bodyJson = try {
                if (readTotal > 0) JSONObject(String(bodyBuf, 0, readTotal, Charsets.UTF_8)) else JSONObject()
            } catch (_: Exception) {
                JSONObject()
            }

            val started = if (BuildConfig.DEBUG) System.nanoTime() else 0L
            val responseJson = dispatch(path, bodyJson)
            if (BuildConfig.DEBUG) {
                val ms = (System.nanoTime() - started) / 1_000_000
                val error = responseJson.optString("error", "")
                if (error.isEmpty()) Log.d("LilacBridge", "$path ${ms}ms")
                else Log.w("LilacBridge", "$path ${ms}ms error: $error")
            }
            respond(sock, 200, "OK", responseJson)
        }
    }

    private fun respond(sock: Socket, code: Int, reason: String, json: JSONObject) {
        val respBytes = json.toString().toByteArray(Charsets.UTF_8)
        val out = sock.getOutputStream()
        val respHead = "HTTP/1.1 $code $reason\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: ${respBytes.size}\r\nConnection: close\r\n\r\n"
        out.write(respHead.toByteArray(Charsets.UTF_8))
        out.write(respBytes)
        out.flush()
    }

    private fun dispatch(path: String, body: JSONObject): JSONObject {
        val delegate = activeDelegate
        return try {
            when (path) {
                "/ready" -> {
                    val appPort = body.optInt("port", 0)
                    val url = body.optString("url", "")
                    val dpiPort = body.optInt("dpiProxyPort", 0)
                    val current: Delegate?
                    synchronized(stateLock) {
                        if (appPort > 0 && url.isNotEmpty()) {
                            readyPort = appPort
                            readyUrl = url
                            readyDpiPort = dpiPort
                            lastError = ""
                        }
                        current = activeDelegate
                    }
                    if (appPort > 0 && current != null) {
                        current.hiddenWebViews.appPort = appPort
                        current.onServerReady(appPort, url, dpiPort)
                    }
                    JSONObject().put("ok", true)
                }
                "/status" -> {
                    val msg = body.optString("text", "")
                    val current: Delegate?
                    synchronized(stateLock) {
                        if (msg.isNotBlank()) lastStatus = msg
                        current = activeDelegate
                    }
                    current?.onStatus(msg)
                    JSONObject().put("ok", true)
                }
                "/error" -> {
                    val err = body.optString("message", "Unknown error")
                    val current: Delegate?
                    synchronized(stateLock) {
                        lastError = err
                        current = activeDelegate
                    }
                    current?.onError(err)
                    JSONObject().put("ok", true)
                }
                "/webview/create" -> {
                    delegate?.hiddenWebViews?.create(
                        body.optInt("id"),
                        body.optInt("width", 960),
                        body.optInt("height", 640)
                    )
                    JSONObject().put("ok", true)
                }
                "/webview/ua" -> {
                    delegate?.hiddenWebViews?.setUserAgent(body.optInt("id"), body.optString("userAgent"))
                    JSONObject().put("ok", true)
                }
                "/webview/load" -> {
                    val extraHeaders = mutableMapOf<String, String>()
                    body.optJSONObject("headers")?.let { h ->
                        val keys = h.keys()
                        while (keys.hasNext()) {
                            val k = keys.next()
                            extraHeaders[k] = h.optString(k)
                        }
                    }
                    delegate?.hiddenWebViews?.load(
                        body.optInt("id"),
                        body.optString("url"),
                        body.optString("referer"),
                        body.optString("userAgent"),
                        body.optString("baseURLForDataURL"),
                        extraHeaders
                    )
                    JSONObject().put("ok", true)
                }
                "/webview/eval" -> {
                    delegate?.hiddenWebViews?.eval(
                        body.optInt("id"),
                        body.optString("code"),
                        body.optString("frameId", "")
                    ) ?: JSONObject().put("error", "No active WebView host")
                }
                "/webview/destroy" -> {
                    delegate?.hiddenWebViews?.destroy(body.optInt("id"))
                    JSONObject().put("ok", true)
                }
                "/cookies" -> {
                    val u = body.optString("url")
                    val ck = try { CookieManager.getInstance().getCookie(u) ?: "" } catch (_: Exception) { "" }
                    JSONObject().put("cookie", ck)
                }
                "/dialog/open" -> {
                    val paths = delegate?.onOpenDialog(body)
                    if (paths == null || paths.isEmpty()) {
                        JSONObject().put("canceled", true).put("filePaths", JSONArray())
                    } else {
                        val arr = JSONArray()
                        paths.forEach { arr.put(it) }
                        JSONObject().put("canceled", false).put("filePaths", arr)
                    }
                }
                "/files/save" -> delegate?.onSaveFiles(body) ?: JSONObject().put("error", "앱이 준비되지 않았어요.")
                "/files/share" -> delegate?.onShareFiles(body) ?: JSONObject().put("error", "앱이 준비되지 않았어요.")
                "/shell/open" -> {
                    delegate?.onOpenExternal(body.optString("url"))
                    JSONObject().put("ok", true)
                }
                "/shell/open-path" -> {
                    delegate?.onOpenPath(body.optString("path"))
                    JSONObject().put("ok", true)
                }
                "/window/fullscreen" -> {
                    delegate?.onFullscreen(body.optBoolean("enabled", false))
                    JSONObject().put("ok", true)
                }
                "/window/reader" -> {
                    delegate?.onReader(body.optBoolean("enabled", false))
                    JSONObject().put("ok", true)
                }
                "/webview/verify" -> delegate?.onVerify(body.optString("url"), body.optString("userAgent"))
                    ?: JSONObject().put("error", "앱이 준비되지 않았어요.")
                "/webview/download" -> delegate?.onDownloadWebView(body.optString("url"), body.optString("title"))
                    ?: JSONObject().put("error", "앱이 준비되지 않았어요.")
                "/window/theme" -> {
                    delegate?.onTheme(body.optBoolean("light", false))
                    JSONObject().put("ok", true)
                }
                "/window/brightness" -> {
                    val value = if (body.has("value") && !body.isNull("value")) body.optDouble("value", -1.0).toFloat() else null
                    val current = delegate?.onBrightness(value) ?: 0.5f
                    JSONObject().put("ok", true).put("brightness", current.toDouble())
                }
                "/window/volume" -> {
                    val value = if (body.has("value") && !body.isNull("value")) body.optDouble("value", -1.0).toFloat() else null
                    val current = delegate?.onVolume(value) ?: 0.5f
                    JSONObject().put("ok", true).put("volume", current.toDouble())
                }
                "/window/keep-screen-on" -> {
                    delegate?.onKeepScreenOn(body.optBoolean("enabled", false))
                    JSONObject().put("ok", true)
                }
                "/cast/state", "/cast/choose", "/cast/load", "/cast/control" ->
                    delegate?.onCast(path, body) ?: JSONObject().put("error", "앱 화면이 준비되지 않았습니다.")
                "/downloads/state" -> {
                    if (body.optBoolean("active", false)) {
                        delegate?.onRequestNotificationPermission()
                    }
                    appContext?.let { DownloadKeepAliveService.update(it, body) }
                    JSONObject().put("ok", true)
                }
                "/media/speech/start" -> speechDetector.start(body, appContext)
                "/media/speech/status" -> speechDetector.status(body)
                "/media/speech/cancel" -> speechDetector.cancel(body)
                "/media/fingerprint/start" -> audioFingerprintExtractor.start(body)
                "/media/fingerprint/status" -> audioFingerprintExtractor.status(body)
                "/media/fingerprint/cancel" -> audioFingerprintExtractor.cancel(body)
                "/oped/state" -> {
                    appContext?.let { OpEdAnalysisForegroundService.update(it, body) }
                    JSONObject().put("ok", true)
                }
                "/whisper/start" -> whisperService.start(body)
                "/whisper/status" -> whisperService.status(body)
                "/whisper/cancel" -> whisperService.cancel(body)
                "/update/install" -> appUpdater?.install(body) ?: JSONObject().put("error", "AppUpdater not initialized")
                "/device/soc" -> {
                    val out = JSONObject()
                        .put("manufacturer", android.os.Build.MANUFACTURER ?: "")
                        .put("model", android.os.Build.MODEL ?: "")
                        .put("hardware", android.os.Build.HARDWARE ?: "")
                        .put("board", android.os.Build.BOARD ?: "")
                    if (android.os.Build.VERSION.SDK_INT >= 31) {
                        out.put("socManufacturer", android.os.Build.SOC_MANUFACTURER ?: "").put("socModel", android.os.Build.SOC_MODEL ?: "")
                    }
                    out
                }
                "/localai/probe" -> {
                    localAiManager?.probe() ?: JSONObject().put("supported", false).put("error", "LocalAiManager not initialized")
                }
                "/localai/start" -> {
                    localAiManager?.start(body) ?: JSONObject().put("ok", false).put("error", "LocalAiManager not initialized")
                }
                "/localai/status" -> {
                    localAiManager?.status(body) ?: JSONObject().put("ok", false).put("exited", true).put("exitCode", -1).put("error", "LocalAiManager not initialized")
                }
                "/localai/stop" -> {
                    localAiManager?.stop() ?: JSONObject().put("ok", true)
                }
                "/network/dpi-proxy" -> {
                    val enabled = body.optBoolean("enabled", false)
                    val dpiPort = body.optInt("port", 0)
                    synchronized(stateLock) {
                        readyDpiPort = if (enabled && dpiPort > 0) dpiPort else 0
                    }
                    val (supported, applied) = WebViewProxyManager.updateBlocking(enabled, dpiPort)
                    JSONObject()
                        .put("ok", true)
                        .put("webViewSupported", supported)
                        .put("webViewApplied", applied)
                }
                "/network/dpi-proxy/status" -> {
                    JSONObject()
                        .put("ok", true)
                        .put("webViewSupported", WebViewProxyManager.isSupported())
                        .put("webViewApplied", WebViewProxyManager.isApplied())
                        .put("port", WebViewProxyManager.appliedPort)
                }
                else -> JSONObject().put("error", "Unknown path: $path")
            }
        } catch (e: Exception) {
            Log.e(TAG, "Error handling $path", e)
            JSONObject().put("error", e.message ?: "Internal error")
        }
    }

    // Routes blocked-site WebView requests (posters/images on ohli24, linkani, reanime) through Rust's local
    // rustls ECH proxy (/__lilac_ech) instead of OkHttp.
    fun fetchForWebView(targetUrl: String, requestHeaders: Map<String, String>): WebResourceResponse? {
        if (!targetUrl.startsWith("http://") && !targetUrl.startsWith("https://")) return null
        val appPort = synchronized(stateLock) { readyPort }
        if (appPort <= 0) return null
        return try {
            val encoded = URLEncoder.encode(targetUrl, "UTF-8")
            val conn = (URL("http://127.0.0.1:$appPort/__lilac_ech?url=$encoded").openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 10000
                readTimeout = 20000
                for ((k, v) in requestHeaders) {
                    if (v.isNotEmpty() &&
                        !k.equals("accept-encoding", ignoreCase = true) &&
                        !k.equals("host", ignoreCase = true) &&
                        !k.equals("content-length", ignoreCase = true) &&
                        !k.equals(LocalAuth.HEADER, ignoreCase = true) &&
                        !k.equals("cookie", ignoreCase = true)
                    ) {
                        setRequestProperty(k, v)
                    }
                }
                setRequestProperty(LocalAuth.HEADER, LocalAuth.token)
            }
            val code = conn.responseCode
            val rawCt = conn.contentType ?: "application/octet-stream"
            val mime = rawCt.substringBefore(';').trim().ifEmpty { "application/octet-stream" }
            val charset = rawCt.split(';')
                .drop(1)
                .map { it.trim() }
                .firstOrNull { it.startsWith("charset=", ignoreCase = true) }
                ?.substringAfter('=')
                ?.trim()
                ?: "utf-8"
            val stream = if (code in 200..399) conn.inputStream else conn.errorStream
            val bytes = stream?.use { it.readBytes() } ?: ByteArray(0)
            conn.disconnect()
            DebugLog.d(TAG) { "webview fetch $code $mime ${bytes.size} B: $targetUrl" }
            WebResourceResponse(
                mime,
                charset,
                code,
                if (code in 200..299) "OK" else "Error",
                mapOf("Access-Control-Allow-Origin" to "*"),
                ByteArrayInputStream(bytes)
            )
        } catch (e: Exception) {
            Log.w(TAG, "fetchForWebView failed for $targetUrl: ${e.message}")
            null
        }
    }
}
