package com.lilac.anime.android

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.Uri
import android.net.wifi.WifiManager
import android.util.Log
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.mediarouter.app.MediaRouteChooserDialog
import androidx.mediarouter.app.MediaRouteControllerDialog
import com.google.android.gms.cast.CastMediaControlIntent
import com.google.android.gms.cast.MediaError
import com.google.android.gms.cast.MediaInfo
import com.google.android.gms.cast.MediaLoadRequestData
import com.google.android.gms.cast.MediaMetadata
import com.google.android.gms.cast.MediaSeekOptions
import com.google.android.gms.cast.MediaStatus
import com.google.android.gms.cast.MediaTrack
import com.google.android.gms.cast.TextTrackStyle
import com.google.android.gms.cast.framework.CastContext
import com.google.android.gms.cast.framework.CastOptions
import com.google.android.gms.cast.framework.CastSession
import com.google.android.gms.cast.framework.CastState
import com.google.android.gms.cast.framework.CastStateListener
import com.google.android.gms.cast.framework.OptionsProvider
import com.google.android.gms.cast.framework.SessionManagerListener
import com.google.android.gms.cast.framework.SessionProvider
import com.google.android.gms.cast.framework.media.CastMediaOptions
import com.google.android.gms.cast.framework.media.NotificationOptions
import com.google.android.gms.cast.framework.media.RemoteMediaClient
import com.google.android.gms.common.images.WebImage
import org.json.JSONObject
import java.io.OutputStreamWriter
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/** Chromecast 전송: the Default Media Receiver, with the SDK's notification and lock-screen controls. */
class CastOptionsProvider : OptionsProvider {
    override fun getCastOptions(context: Context): CastOptions {
        val notification = NotificationOptions.Builder()
            .setTargetActivityClassName(CastNotificationActivity::class.java.name)
            .build()
        val media = CastMediaOptions.Builder()
            .setNotificationOptions(notification)
            .build()
        return CastOptions.Builder()
            .setReceiverApplicationId(CastMediaControlIntent.DEFAULT_MEDIA_RECEIVER_APPLICATION_ID)
            .setCastMediaOptions(media)
            .build()
    }

    override fun getAdditionalSessionProviders(context: Context): List<SessionProvider>? = null
}

/**
 * The Cast layer the page drives through the bridge (/cast/state, /cast/choose, /cast/load, /cast/control). Its state,
 * the receiver's playback and its progress go to the app server as /__lilac_cast_event, which the page gets as
 * `cast:event`. The media URL is the LAN gateway's (rust/src/cast_gateway.rs).
 */
class CastManager(private val activity: AppCompatActivity, private val appPort: () -> Int) {
    companion object {
        private const val TAG = "LilacCast"
        private const val PROGRESS_MS = 1000L
        private const val SUBTITLE_TRACK = 1L
    }

    private var context: CastContext? = null
    private var pending: JSONObject? = null
    private var watched: RemoteMediaClient? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var castHost: String? = null
    private var networkWatch: ConnectivityManager.NetworkCallback? = null
    private val events = Executors.newSingleThreadExecutor()

    private val sessionListener = object : SessionManagerListener<CastSession> {
        override fun onSessionStarted(session: CastSession, sessionId: String) {
            Log.i(TAG, "session started on ${session.castDevice?.friendlyName} (${session.castDevice?.modelName})")
            connected(session)
        }
        override fun onSessionResumed(session: CastSession, wasSuspended: Boolean) {
            Log.i(TAG, "session resumed (suspended: $wasSuspended)")
            connected(session)
        }
        override fun onSessionStartFailed(session: CastSession, error: Int) {
            Log.w(TAG, "session start failed ($error)")
            pending = null
            toast("TV 연결 실패 (코드 $error)")
        }
        override fun onSessionEnded(session: CastSession, error: Int) {
            Log.i(TAG, "session ended ($error)")
            disconnected()
        }
        override fun onSessionStarting(session: CastSession) {
            DebugLog.d(TAG) { "session starting" }
        }
        override fun onSessionEnding(session: CastSession) {
            DebugLog.d(TAG) { "session ending" }
        }
        override fun onSessionResuming(session: CastSession, sessionId: String) {
            DebugLog.d(TAG) { "session resuming" }
        }
        override fun onSessionResumeFailed(session: CastSession, error: Int) {
            Log.w(TAG, "session resume failed ($error)")
        }
        override fun onSessionSuspended(session: CastSession, reason: Int) {
            Log.w(TAG, "session suspended ($reason)")
        }
    }

    private val stateListener = CastStateListener { state ->
        DebugLog.d(TAG) { "cast state $state" }
        post(stateJson())
    }

    private val mediaCallback = object : RemoteMediaClient.Callback() {
        override fun onStatusUpdated() {
            DebugLog.d(TAG) { "media status: player=${watched?.playerState} idle=${watched?.idleReason}" }
            post(mediaJson().put("type", "status"))
        }

        override fun onMediaError(error: MediaError) {
            Log.w(TAG, "receiver error: reason=${error.reason} detailed=${error.detailedErrorCode} type=${error.type}")
            post(JSONObject().put("type", "error").put("message", error.reason ?: error.type ?: "").put("code", error.detailedErrorCode ?: 0))
        }
    }

    private val progressListener = RemoteMediaClient.ProgressListener { position, duration ->
        post(JSONObject().put("type", "progress").put("position", position / 1000.0).put("duration", duration / 1000.0))
    }

    /** Main thread (Cast SDK). Null context: no Google Play services, or the SDK failed. */
    fun init() {
        if (context != null) return
        context = try {
            CastContext.getSharedInstance(activity).also {
                it.sessionManager.addSessionManagerListener(sessionListener, CastSession::class.java)
                it.addCastStateListener(stateListener)
                it.sessionManager.currentCastSession?.takeIf { s -> s.isConnected }?.let(::connected)
            }
        } catch (e: Exception) {
            Log.w(TAG, "Cast unavailable: ${e.message}")
            null
        }
    }

    fun release() {
        context?.sessionManager?.removeSessionManagerListener(sessionListener, CastSession::class.java)
        context?.removeCastStateListener(stateListener)
        unwatch()
        releaseWifi()
        unwatchNetwork()
        events.shutdown()
    }

    /** A bridge call, answered from the main thread. */
    fun handle(path: String, body: JSONObject): JSONObject = onMain {
        init()
        val cast = context
        when {
            path == "/cast/state" -> stateJson()
            cast == null -> JSONObject().put("error", "이 기기에서는 Chromecast를 쓸 수 없습니다 (Google Play 서비스 필요).")
            path == "/cast/choose" -> {
                choose(cast)
                JSONObject().put("ok", true)
            }
            path == "/cast/load" -> load(cast, body)
            path == "/cast/control" -> control(cast, body)
            else -> JSONObject().put("error", "unknown $path")
        }
    }

    private fun onMain(block: () -> JSONObject): JSONObject {
        val latch = CountDownLatch(1)
        var answer = JSONObject().put("error", "Cast 응답 시간 초과")
        activity.runOnUiThread {
            answer = try {
                block()
            } catch (e: Exception) {
                Log.w(TAG, "cast call failed", e)
                JSONObject().put("error", e.message ?: e.toString())
            }
            latch.countDown()
        }
        latch.await(10, TimeUnit.SECONDS)
        return answer
    }

    private fun session(): CastSession? = context?.sessionManager?.currentCastSession?.takeIf { it.isConnected }

    /** Phone volume keys while casting: step the TV's volume instead. False when not casting. Main thread. */
    fun adjustVolume(up: Boolean): Boolean {
        val session = session() ?: return false
        try {
            session.volume = (session.volume + if (up) 0.05 else -0.05).coerceIn(0.0, 1.0)
        } catch (e: Exception) {
            Log.w(TAG, "volume failed: ${e.message}")
        }
        return true
    }

    fun isCasting(): Boolean = session() != null

    /** A Cast notification was tapped: the page goes back to the episode playing on the TV. */
    fun openFromNotification() {
        if (session() != null) post(JSONObject().put("type", "open"))
    }

    /** The player's volume gesture while casting: read (null/negative) or set the TV's volume. Null when not casting. */
    fun gestureVolume(value: Float?): Float? {
        val answer = onMain {
            val session = session() ?: return@onMain JSONObject()
            if (value != null && value >= 0f) {
                try {
                    session.volume = value.coerceIn(0f, 1f).toDouble()
                } catch (e: Exception) {
                    Log.w(TAG, "volume failed: ${e.message}")
                }
                JSONObject().put("volume", value.coerceIn(0f, 1f).toDouble())
            } else {
                JSONObject().put("volume", session.volume)
            }
        }
        return if (answer.has("volume")) answer.optDouble("volume").toFloat() else null
    }

    private fun choose(cast: CastContext) {
        DebugLog.d(TAG) { "device dialog (connected=${session() != null})" }
        if (session() != null) MediaRouteControllerDialog(activity).show()
        else MediaRouteChooserDialog(activity).apply { routeSelector = cast.mergedSelector!! }.show()
    }

    private fun load(cast: CastContext, body: JSONObject): JSONObject {
        val session = session()
        DebugLog.d(TAG) { "load asked (connected=${session != null})" }
        if (session != null) {
            loadInto(session, body)
            return JSONObject().put("ok", true).put("state", "loading")
        }
        pending = body
        choose(cast)
        return JSONObject().put("ok", true).put("state", "choosing")
    }

    private fun control(cast: CastContext, body: JSONObject): JSONObject {
        val action = body.optString("action")
        DebugLog.d(TAG) { "control $action $body" }
        if (action == "disconnect") {
            cast.sessionManager.endCurrentSession(true)
            return JSONObject().put("ok", true)
        }
        val client = session()?.remoteMediaClient ?: return JSONObject().put("error", "TV에 연결돼 있지 않습니다.")
        when (action) {
            "play" -> client.play()
            "pause" -> client.pause()
            "toggle" -> client.togglePlayback()
            "seek" -> client.seek(MediaSeekOptions.Builder().setPosition((body.optDouble("position", 0.0) * 1000).toLong()).build())
            "rate" -> client.setPlaybackRate(body.optDouble("rate", 1.0).coerceIn(0.5, 2.0))
            "stop" -> client.stop()
            "subtitles" -> client.setActiveMediaTracks(if (body.optBoolean("enabled", true)) longArrayOf(SUBTITLE_TRACK) else longArrayOf())
            else -> return JSONObject().put("error", "unknown action $action")
        }
        return JSONObject().put("ok", true)
    }

    private fun connected(session: CastSession) {
        DebugLog.d(TAG) { "connected (pending load=${pending != null})" }
        CastKeepAliveService.start(activity.applicationContext)
        acquireWifi()
        watchNetwork()
        watch(session.remoteMediaClient)
        post(stateJson())
        val body = pending ?: return
        pending = null
        loadInto(session, body)
    }

    private fun disconnected() {
        DebugLog.d(TAG) { "disconnected" }
        pending = null
        unwatch()
        CastKeepAliveService.stop(activity.applicationContext)
        releaseWifi()
        unwatchNetwork()
        post(stateJson())
        post(JSONObject().put("type", "ended"))
    }

    private fun watch(client: RemoteMediaClient?) {
        if (client == null || watched === client) return
        unwatch()
        client.registerCallback(mediaCallback)
        client.addProgressListener(progressListener, PROGRESS_MS)
        watched = client
    }

    private fun unwatch() {
        watched?.unregisterCallback(mediaCallback)
        watched?.removeProgressListener(progressListener)
        watched = null
    }

    private fun loadInto(session: CastSession, body: JSONObject) {
        val client = session.remoteMediaClient ?: return toast("TV 미디어 채널이 없습니다")
        watch(client)
        val metadata = MediaMetadata(MediaMetadata.MEDIA_TYPE_MOVIE).apply {
            putString(MediaMetadata.KEY_TITLE, body.optString("title").ifBlank { "Lilac Anime" })
            body.optString("subtitle").takeIf { it.isNotBlank() }?.let { putString(MediaMetadata.KEY_SUBTITLE, it) }
            body.optString("poster").takeIf { it.startsWith("http") }?.let { addImage(WebImage(Uri.parse(it))) }
        }
        val subtitle = body.optJSONObject("subtitle")?.takeIf { it.optString("url").isNotEmpty() }
        val info = MediaInfo.Builder(body.optString("url"))
            .setStreamType(MediaInfo.STREAM_TYPE_BUFFERED)
            .setContentType(body.optString("contentType", "video/mp4"))
            .setMetadata(metadata)
            .apply {
                body.optString("hlsSegmentFormat").takeIf { it.isNotEmpty() }?.let { setHlsSegmentFormat(it) }
                body.optString("hlsVideoSegmentFormat").takeIf { it.isNotEmpty() }?.let { setHlsVideoSegmentFormat(it) }
                if (subtitle != null) {
                    setMediaTracks(listOf(subtitleTrack(subtitle)))
                    setTextTrackStyle(subtitleStyle(subtitle.optJSONObject("style") ?: JSONObject()))
                }
            }
            .build()
        val request = MediaLoadRequestData.Builder()
            .setMediaInfo(info)
            .setAutoplay(true)
            .setCurrentTime((body.optDouble("position", 0.0) * 1000).toLong())
            .setPlaybackRate(body.optDouble("rate", 1.0).coerceIn(0.5, 2.0))
            .apply { if (subtitle?.optBoolean("enabled", true) == true) setActiveTrackIds(longArrayOf(SUBTITLE_TRACK)) }
            .build()
        castHost = Uri.parse(body.optString("url")).host?.trim('[', ']')
        Log.i(TAG, "load ${body.optString("contentType")} ${body.optString("url")}")
        client.load(request).setResultCallback { result ->
            val ok = result.status.isSuccess
            if (ok && subtitle != null) client.setTextTrackStyle(subtitleStyle(subtitle.optJSONObject("style") ?: JSONObject()))
            Log.i(TAG, "load result: ${result.status.statusCode} ${result.mediaError?.detailedErrorCode ?: ""}")
            post(JSONObject().put("type", "loaded").put("ok", ok).put("src", body.optString("src")).put("url", body.optString("url")).put("code", result.status.statusCode).put("refresh", body.optBoolean("refresh")))
            if (!ok) toast("TV 전송 실패 (코드 ${result.status.statusCode})")
        }
    }

    /** The page's subtitle as the receiver's one text track (WebVTT from the gateway). */
    private fun subtitleTrack(subtitle: JSONObject): MediaTrack =
        MediaTrack.Builder(SUBTITLE_TRACK, MediaTrack.TYPE_TEXT)
            .setName(subtitle.optString("label", "자막"))
            .setSubtype(MediaTrack.SUBTYPE_SUBTITLES)
            .setContentId(subtitle.optString("url"))
            .setContentType("text/vtt")
            .setLanguage("ko")
            .build()

    /** The app's VTT settings (자막 크기, 굵게, 테두리) as the receiver draws them: white text, black outline, no box. */
    private fun subtitleStyle(style: JSONObject): TextTrackStyle = TextTrackStyle().apply {
        fontScale = (style.optDouble("size", 100.0) / 100.0).toFloat().coerceIn(0.5f, 3f)
        fontGenericFamily = TextTrackStyle.FONT_FAMILY_SANS_SERIF
        fontStyle = if (style.optBoolean("bold", true)) TextTrackStyle.FONT_STYLE_BOLD else TextTrackStyle.FONT_STYLE_NORMAL
        foregroundColor = 0xFFFFFFFF.toInt()
        // 0 means "not set" to the receiver (its default is a black box): a transparent color that is not 0.
        backgroundColor = 0x00FFFFFF
        windowColor = 0x00FFFFFF
        windowType = TextTrackStyle.WINDOW_TYPE_NONE
        edgeType = if (style.optDouble("outline", 2.0) > 0) TextTrackStyle.EDGE_TYPE_OUTLINE else TextTrackStyle.EDGE_TYPE_NONE
        edgeColor = 0xFF000000.toInt()
    }

    private fun stateJson(): JSONObject {
        val cast = context
        val state = when (cast?.castState) {
            null -> "unavailable"
            CastState.NO_DEVICES_AVAILABLE -> "no-devices"
            CastState.NOT_CONNECTED -> "idle"
            CastState.CONNECTING -> "connecting"
            CastState.CONNECTED -> "connected"
            else -> "idle"
        }
        val out = JSONObject().put("type", "state").put("available", cast != null).put("state", state)
        session()?.castDevice?.friendlyName?.let { out.put("device", it) }
        if (state == "connected") out.put("media", mediaJson())
        return out
    }

    private fun mediaJson(): JSONObject {
        val client = watched ?: return JSONObject()
        val status = client.mediaStatus ?: return JSONObject().put("playerState", "idle")
        val player = when (status.playerState) {
            MediaStatus.PLAYER_STATE_PLAYING -> "playing"
            MediaStatus.PLAYER_STATE_PAUSED -> "paused"
            MediaStatus.PLAYER_STATE_BUFFERING, MediaStatus.PLAYER_STATE_LOADING -> "buffering"
            else -> "idle"
        }
        val idle = when (status.idleReason) {
            MediaStatus.IDLE_REASON_FINISHED -> "finished"
            MediaStatus.IDLE_REASON_ERROR -> "error"
            MediaStatus.IDLE_REASON_INTERRUPTED -> "interrupted"
            MediaStatus.IDLE_REASON_CANCELED -> "canceled"
            else -> ""
        }
        return JSONObject()
            .put("playerState", player)
            .put("idleReason", idle)
            .put("position", client.approximateStreamPosition / 1000.0)
            .put("duration", client.streamDuration / 1000.0)
            .put("rate", status.playbackRate)
            .put("url", status.mediaInfo?.contentId ?: "")
    }

    /** Keeps Wi-Fi up while the screen is off: the TV reads every segment through this phone. */
    @Suppress("DEPRECATION")
    private fun acquireWifi() {
        if (wifiLock?.isHeld == true) return
        val wifi = activity.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
        DebugLog.d(TAG) { "wifi lock acquired" }
        wifiLock = wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "LilacCast").apply {
            setReferenceCounted(false)
            acquire()
        }
    }

    private fun releaseWifi() {
        if (wifiLock?.isHeld == true) DebugLog.d(TAG) { "wifi lock released" }
        wifiLock?.takeIf { it.isHeld }?.release()
        wifiLock = null
    }

    /** The TV reads from this phone's LAN address: once no network has it (Wi-Fi changed, a new address), the cast ends. */
    @Suppress("DEPRECATION")
    private fun watchNetwork() {
        if (networkWatch != null) return
        val connectivity = activity.applicationContext.getSystemService(ConnectivityManager::class.java) ?: return
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = check()
            override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = check()
            override fun onLost(network: Network) = check()
            private fun check() {
                val host = castHost ?: return
                val addresses = connectivity.allNetworks.flatMap { connectivity.getLinkProperties(it)?.linkAddresses.orEmpty() }
                if (addresses.any { it.address.hostAddress?.substringBefore('%') == host }) return
                Log.w(TAG, "LAN address $host is gone: ending the cast")
                castHost = null
                activity.runOnUiThread {
                    toast("Wi-Fi가 바뀌어 TV 전송을 끝냈습니다")
                    context?.sessionManager?.endCurrentSession(true)
                }
            }
        }
        runCatching { connectivity.registerDefaultNetworkCallback(callback) }.onSuccess { networkWatch = callback }
    }

    private fun unwatchNetwork() {
        val callback = networkWatch ?: return
        networkWatch = null
        castHost = null
        runCatching { activity.applicationContext.getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(callback) }
    }

    private fun post(payload: JSONObject) {
        val port = appPort()
        if (port <= 0 || events.isShutdown) return
        events.execute {
            try {
                val conn = (URL("http://127.0.0.1:$port/__lilac_cast_event").openConnection() as HttpURLConnection).apply {
                    requestMethod = "POST"
                    connectTimeout = 3000
                    readTimeout = 3000
                    doOutput = true
                    setRequestProperty("Content-Type", "application/json; charset=utf-8")
                    setRequestProperty(LocalAuth.HEADER, LocalAuth.token)
                }
                OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { it.write(payload.toString()) }
                conn.responseCode
                conn.disconnect()
            } catch (e: Exception) {
                Log.w(TAG, "event post failed: ${e.message}")
            }
        }
    }

    private fun toast(text: String) {
        activity.runOnUiThread { Toast.makeText(activity, text, Toast.LENGTH_LONG).show() }
    }
}
