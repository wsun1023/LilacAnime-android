package com.lilac.anime.android.player

import android.app.Activity
import android.graphics.SurfaceTexture
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Choreographer
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.ResolvingDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.hls.HlsMediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.lilac.anime.android.DebugLog
import com.lilac.anime.android.LocalAuth
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

@OptIn(UnstableApi::class)
class NativePlayerController(
    private val activity: Activity,
    private val onOverlayActiveChanged: (Boolean) -> Unit
) {
    companion object {
        private const val TAG = "LilacNativePlayer"
        private const val JS_OBJECT_NAME = "__lilacNativePlayer"
        private const val TIME_POLL_MS = 50L
        private const val STATS_POLL_MS = 1000L
    }

    private data class QualityLevel(
        val index: Int,
        val groupIndex: Int,
        val trackIndex: Int,
        val height: Int,
        val bitrate: Int
    )

    val webSurface = android.widget.FrameLayout(activity)
    private var moeni: MoeniPlayer? = null

    val surfaceView: SurfaceView = SurfaceView(activity).apply {
        layoutParams = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        )
        visibility = View.GONE
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var glThread: HandlerThread? = null
    private var glHandler: Handler? = null
    private var glChoreographer: Choreographer? = null

    @Volatile private var glHandle: Long = 0L
    @Volatile private var surfaceTexture: SurfaceTexture? = null
    @Volatile private var decoderSurface: Surface? = null
    @Volatile private var hasFrame = false
    @Volatile private var firstFrameSignaled = false
    @Volatile private var glProbeCache: JSONObject? = null
    private val stMatrix = FloatArray(16)

    // GL-thread-only timing & pacing state
    private var basePtsNs: Long = Long.MIN_VALUE
    private var vsyncScheduled = false
    private var lastVsyncNs = 0L
    private var lastDrawNs = 0L
    private var budgetNs = 0L

    // Shared playback & option state (written on main thread, read on GL thread)
    @Volatile private var active = false
    @Volatile private var isPlayingState = false
    @Volatile private var currentRate: Float = 1.0f
    @Volatile private var targetFps: Int = 60
    @Volatile private var dedupEnabled: Boolean = false
    @Volatile private var upscaleMode: Int = 0 // 0=off, 1=gsr, 2=gsr-sharp
    @Volatile private var maskLevel: Int = 2 // 0=off, 1=weak, 2=normal, 3=strong
    @Volatile private var useVulkan: Boolean = true

    private val aiModelStore = AiInterpModelStore(activity.applicationContext)
    private val aiEngine = AiInterpEngine()
    @Volatile private var aiMode: Int = 0 // 0=off, 1=hybrid, 2=ai-only
    @Volatile private var aiRes: String = "320p"
    @Volatile private var aiInW: Int = 512
    @Volatile private var aiInH: Int = 288
    @Volatile private var aiGsr: Boolean = true
    @Volatile private var aiBusy: Boolean = false
    private var aiInBuf: java.nio.ByteBuffer? = null
    private var aiOutBuf: java.nio.ByteBuffer? = null
    private var aiBufPixels: Int = 0
    private var aiSlowSeconds: Int = 0

    private var lastStatsAtMs = 0L
    private var exoPlayer: ExoPlayer? = null
    private var replyProxy: JavaScriptReplyProxy? = null
    private var registeredWebView: WebView? = null
    private var registeredPort: Int = -1

    private var overlayVisible = false
    private var currentUrl = ""
    private var currentVideoWidth = 0
    private var currentVideoHeight = 0
    private var currentAspectMode = 0
    private var manualQualityIndex = -1
    private var qualityLevels: List<QualityLevel> = emptyList()
    private var pendingStartSec: Double = 0.0
    private var networkRetries = 0
    private var lastReportedState = "idle"
    private var pausedByLifecycle = false

    private val vsyncCallback = Choreographer.FrameCallback { frameTimeNanos ->
        vsyncScheduled = false
        onGlVsync(frameTimeNanos)
    }

    private val timeTicker = object : Runnable {
        override fun run() {
            if (!active) return
            pushTimeUpdate()
            val player = exoPlayer
            if (player != null && (player.isPlaying || player.playbackState == Player.STATE_BUFFERING)) {
                mainHandler.postDelayed(this, TIME_POLL_MS)
            }
        }
    }

    private val statsTicker = object : Runnable {
        override fun run() {
            if (!active) return
            requestStatsFromGl()
            mainHandler.postDelayed(this, STATS_POLL_MS)
        }
    }

    init {
        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                val surface = holder.surface
                val w = surfaceView.width
                val h = surfaceView.height
                applySurfaceFrameRate(surface, targetFps)
                postGl {
                    if (glHandle != 0L) {
                        NativeGlBridge.nativeSetSurface(glHandle, surface, w, h)
                        redrawCurrentFrameGl()
                    }
                }
            }

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                postGl {
                    if (glHandle != 0L) {
                        NativeGlBridge.nativeResize(glHandle, width, height)
                        redrawCurrentFrameGl()
                    }
                }
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                val latch = CountDownLatch(1)
                val posted = postGl {
                    try {
                        stopVsyncGl()
                        if (glHandle != 0L) {
                            NativeGlBridge.nativeSetSurface(glHandle, null, 0, 0)
                        }
                    } finally {
                        latch.countDown()
                    }
                }
                if (posted) {
                    try { latch.await(400, TimeUnit.MILLISECONDS) } catch (_: InterruptedException) {}
                }
            }
        })
    }

    fun attachWebView(webView: WebView, appPort: Int) {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
            Log.w(TAG, "WEB_MESSAGE_LISTENER unsupported on this WebView")
            return
        }
        if (registeredWebView === webView && registeredPort == appPort) return
        if (registeredWebView != null) {
            try { WebViewCompat.removeWebMessageListener(registeredWebView!!, JS_OBJECT_NAME) } catch (_: Exception) {}
        }
        val origin = "http://127.0.0.1:$appPort"
        val listener = WebViewCompat.WebMessageListener { _, message: WebMessageCompat, sourceOrigin, isMainFrame, proxy ->
            if (!isMainFrame || sourceOrigin.toString() != origin) return@WebMessageListener
            replyProxy = proxy
            val raw = message.data ?: return@WebMessageListener
            mainHandler.post { handleJsMessage(raw) }
        }
        WebViewCompat.addWebMessageListener(webView, JS_OBJECT_NAME, setOf(origin), listener)
        registeredWebView = webView
        registeredPort = appPort
        DebugLog.d(TAG) { "WebMessageListener attached for $origin" }
    }

    private fun postGl(task: () -> Unit): Boolean {
        val h = glHandler ?: return false
        return h.post(task)
    }

    private fun ensureGlReady(): Boolean {
        if (glHandle != 0L && decoderSurface != null) return true
        if (!NativeGlBridge.ensureLoaded()) return false

        if (glThread == null) {
            val t = HandlerThread("LilacNativeGl").apply { start() }
            glThread = t
            glHandler = Handler(t.looper)
        }

        val latch = CountDownLatch(1)
        var ok = false
        val posted = postGl {
            try {
                if (glChoreographer == null) {
                    glChoreographer = Choreographer.getInstance()
                }
                if (glHandle == 0L) {
                    glHandle = NativeGlBridge.nativeCreate()
                }
                if (glHandle != 0L) {
                    val probeStr = NativeGlBridge.nativeProbeJson(glHandle)
                    glProbeCache = try { JSONObject(probeStr) } catch (_: Exception) { JSONObject() }
                    NativeGlBridge.nativeSetOptions(glHandle, effectiveTargetFps(), dedupEnabled, upscaleMode, maskLevel, useVulkan)
                    val oesTex = NativeGlBridge.nativeGetOesTextureId(glHandle)
                    if (oesTex != 0 && surfaceTexture == null) {
                        val st = SurfaceTexture(oesTex)
                        st.setOnFrameAvailableListener({ onGlFrameAvailable(it) }, glHandler)
                        surfaceTexture = st
                        decoderSurface = Surface(st)
                    }
                    ok = decoderSurface != null
                }
            } catch (t: Throwable) {
                Log.e(TAG, "GL init failed", t)
                ok = false
            } finally {
                latch.countDown()
            }
        }
        if (!posted) return false
        try {
            if (!latch.await(2500, TimeUnit.MILLISECONDS)) {
                Log.e(TAG, "GL init timed out")
                return false
            }
        } catch (_: InterruptedException) {
            return false
        }
        return ok
    }

    private fun effectiveTargetFps(): Int {
        val req = targetFps
        if (req <= 0) return 0
        return req.coerceAtMost(maxDisplayRefreshRate())
    }

    private fun resetPacingGl() {
        lastVsyncNs = 0L
        lastDrawNs = 0L
        budgetNs = 0L
    }

    private fun ensureVsyncGl() {
        if (vsyncScheduled || !active || !isPlayingState || effectiveTargetFps() <= 0 || glHandle == 0L) return
        val ch = glChoreographer ?: return
        vsyncScheduled = true
        ch.postFrameCallback(vsyncCallback)
    }

    private fun stopVsyncGl() {
        if (vsyncScheduled) {
            glChoreographer?.removeFrameCallback(vsyncCallback)
            vsyncScheduled = false
        }
        resetPacingGl()
    }

    private fun redrawCurrentFrameGl() {
        if (!hasFrame || glHandle == 0L) return
        val drew = if (effectiveTargetFps() <= 0 && upscaleMode == 0) {
            NativeGlBridge.nativeRenderPassthrough(glHandle, stMatrix, 0L)
        } else {
            NativeGlBridge.nativeOnVsync(glHandle, System.nanoTime(), currentRate, isPlayingState, true)
        }
        if (drew) signalFirstFrameIfNeeded()
    }

    private fun signalFirstFrameIfNeeded() {
        if (firstFrameSignaled) return
        firstFrameSignaled = true
        mainHandler.post {
            if (active) {
                DebugLog.i(TAG) { "firstFrame rendered (${currentVideoWidth}x${currentVideoHeight})" }
                // Re-apply target refresh rate after MediaCodec starts so OEM display hints (e.g. 25fps) do not override it.
                applySurfaceFrameRate(surfaceView.holder.surface, targetFps)
                setOverlayActive(true)
                pushEvent(JSONObject().put("type", "firstFrame"))
            }
        }
    }

    private fun onGlFrameAvailable(st: SurfaceTexture) {
        if (glHandle == 0L) return
        try {
            st.updateTexImage()
            st.getTransformMatrix(stMatrix)
            hasFrame = true
            val tsNs = st.timestamp
            val nowNs = System.nanoTime()
            if (basePtsNs == Long.MIN_VALUE) basePtsNs = tsNs
            val mediaTimeSec = (tsNs - basePtsNs) * 1e-9

            val drew = NativeGlBridge.nativeOnVideoFrame(glHandle, stMatrix, mediaTimeSec, nowNs, currentRate)
            if (drew) {
                lastDrawNs = nowNs
                signalFirstFrameIfNeeded()
            }
            pollAiJobGl()
            if (aiMode > 0 && aiEngine.ready && !aiBusy) {
                glHandler?.postDelayed({ pollAiJobGl() }, 2L)
            }
            if (effectiveTargetFps() > 0 && isPlayingState) {
                ensureVsyncGl()
            }
        } catch (t: Throwable) {
            Log.w(TAG, "GL frame render error: ${t.message}")
        }
    }

    private fun onGlVsync(frameTimeNanos: Long) {
        val fps = effectiveTargetFps()
        if (!active || glHandle == 0L || fps <= 0 || !isPlayingState) {
            resetPacingGl()
            return
        }
        val frameNs = 1_000_000_000L / fps
        val dt = if (lastVsyncNs > 0L) (frameTimeNanos - lastVsyncNs).coerceIn(0L, 100_000_000L) else frameNs
        lastVsyncNs = frameTimeNanos
        budgetNs = min(budgetNs + dt, frameNs * 2L)

        val due = budgetNs >= frameNs - 2_000_000L && (frameTimeNanos - lastDrawNs) >= (frameNs * 6L) / 10L
        if (due && hasFrame) {
            pollAiJobGl()
            if (aiMode > 0 && aiEngine.ready && !aiBusy) {
                glHandler?.postDelayed({ pollAiJobGl() }, 2L)
            }
            val drew = NativeGlBridge.nativeOnVsync(glHandle, frameTimeNanos, currentRate, true, false)
            if (drew) {
                budgetNs = max(0L, budgetNs - frameNs)
                lastDrawNs = frameTimeNanos
                signalFirstFrameIfNeeded()
            }
        }
        ensureVsyncGl()
    }

    private fun maxDisplayRefreshRate(): Int {
        return try {
            val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                activity.display
            } else {
                @Suppress("DEPRECATION")
                activity.windowManager.defaultDisplay
            }
            val modes = display?.supportedModes
            val maxRate = modes?.maxOfOrNull { it.refreshRate } ?: display?.refreshRate ?: 60f
            maxRate.roundToInt().coerceAtLeast(60)
        } catch (_: Exception) {
            60
        }
    }

    private fun applySurfaceFrameRate(surface: Surface?, fps: Int) {
        val clamped = if (fps > 0) fps.coerceAtMost(maxDisplayRefreshRate()).toFloat() else 0f
        // Also hint WindowManager preferredDisplayModeId / preferredRefreshRate so HyperOS/LTPO
        // tablets don't drop to 50Hz idle mode while interpolating at 60/90/120fps.
        mainHandler.post {
            try {
                val win = activity.window ?: return@post
                val lp = win.attributes
                var bestModeId = 0
                if (clamped > 0f) {
                    val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        activity.display
                    } else {
                        @Suppress("DEPRECATION")
                        activity.windowManager.defaultDisplay
                    }
                    val curMode = display?.mode
                    val modes = display?.supportedModes
                    if (curMode != null && modes != null) {
                        val match = modes
                            .filter { it.physicalWidth == curMode.physicalWidth && it.physicalHeight == curMode.physicalHeight }
                            .minByOrNull { kotlin.math.abs(it.refreshRate - clamped) }
                        if (match != null && kotlin.math.abs(match.refreshRate - clamped) <= 2.0f) {
                            bestModeId = match.modeId
                        }
                    }
                }
                if (lp.preferredDisplayModeId != bestModeId || lp.preferredRefreshRate != clamped) {
                    lp.preferredDisplayModeId = bestModeId
                    lp.preferredRefreshRate = clamped
                    win.attributes = lp
                }
            } catch (e: Exception) {
                DebugLog.w(TAG) { "window refresh rate hint failed: ${e.message}" }
            }
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        if (surface == null || !surface.isValid) return
        try {
            val compat = if (clamped > 0f) Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE else Surface.FRAME_RATE_COMPATIBILITY_DEFAULT
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                surface.setFrameRate(clamped, compat, Surface.CHANGE_FRAME_RATE_ALWAYS)
            } else {
                surface.setFrameRate(clamped, compat)
            }
        } catch (e: Exception) {
            DebugLog.w(TAG) { "setFrameRate failed: ${e.message}" }
        }
    }

    private fun handleJsMessage(raw: String) {
        val msg = try { JSONObject(raw) } catch (_: Exception) { return }
        val type = msg.optString("type")
        if (type == "load" && msg.optBoolean("moeni")) {
            stopPlayback(clearSurface = true)
            val player = MoeniPlayer(webSurface, ::pushEvent, { setOverlayActive(true) }) {
                failWithFallback("moeni", "모에니 영상을 불러오지 못했습니다.")
            }
            moeni = player
            player.load(msg)
            return
        }
        if (moeni != null && type in setOf("play", "pause", "seek", "rate", "volume")) {
            moeni?.command(msg)
            return
        }
        when (type) {
            "probe" -> handleProbe()
            "load" -> handleLoad(msg)
            "play" -> {
                exoPlayer?.playWhenReady = true
                exoPlayer?.play()
                scheduleTimeTicker()
            }
            "pause" -> {
                exoPlayer?.pause()
                pushTimeUpdate()
            }
            "stop" -> stopPlayback(clearSurface = true)
            "seek" -> {
                val sec = msg.optDouble("sec", Double.NaN)
                if (sec.isFinite() && sec >= 0.0) {
                    val ms = (sec * 1000.0).toLong()
                    postGl {
                        basePtsNs = Long.MIN_VALUE
                        resetPacingGl()
                        if (glHandle != 0L) NativeGlBridge.nativeResetPipeline(glHandle)
                    }
                    exoPlayer?.seekTo(ms)
                    pushTimeUpdate()
                }
            }
            "rate" -> {
                val rate = msg.optDouble("rate", 1.0).toFloat().coerceIn(0.25f, 4.0f)
                currentRate = rate
                exoPlayer?.playbackParameters = PlaybackParameters(rate)
            }
            "volume" -> {
                val muted = msg.optBoolean("muted", false)
                val vol = msg.optDouble("volume", 1.0).toFloat().coerceIn(0f, 1f)
                exoPlayer?.volume = if (muted) 0f else vol
            }
            "quality" -> {
                val idx = msg.optInt("index", -1)
                applyQualityIndex(idx)
            }
            "aspect" -> {
                currentAspectMode = aspectStringToInt(msg.optString("aspect", "original"))
                postGl {
                    if (glHandle != 0L) {
                        NativeGlBridge.nativeSetVideoInfo(glHandle, currentVideoWidth, currentVideoHeight, currentAspectMode)
                        redrawCurrentFrameGl()
                    }
                }
            }
            "options" -> handleOptions(msg)
            "aiOptions" -> handleAiOptions(msg)
            "aiModelStatus" -> pushAiModelEvent(aiModelStore.status(), if (aiModelStore.isReady()) 100 else 0, "")
            "aiDownload" -> handleAiDownload()
            "aiDelete" -> {
                aiMode = 0
                aiEngine.unloadAsync()
                aiModelStore.delete()
                postGl { if (glHandle != 0L) NativeGlBridge.nativeSetAiOptions(glHandle, 0, aiInW, aiInH, aiGsr) }
                pushAiModelEvent("missing", 0, "AI 모델을 삭제했습니다")
            }
            "cleanup" -> handleCleanup(msg)
            "cleanupMask" -> handleCleanupMask(msg)
        }
    }

    private fun ensureAiBuffersGl() {
        val pixels = aiInW * aiInH
        if (aiInBuf != null && aiOutBuf != null && aiBufPixels == pixels) return
        aiInBuf = java.nio.ByteBuffer.allocateDirect(pixels * 4 * 2).order(java.nio.ByteOrder.nativeOrder())
        // RIFE UHD flow-only output: 16B RGBA32F normalized UV flow + 1B R8 mask per pixel
        aiOutBuf = java.nio.ByteBuffer.allocateDirect(pixels * 17).order(java.nio.ByteOrder.nativeOrder())
        aiBufPixels = pixels
    }

    private fun pollAiJobGl() {
        if (aiMode <= 0 || !aiEngine.ready || aiBusy || glHandle == 0L) return
        ensureAiBuffersGl()
        val inB = aiInBuf ?: return
        val outB = aiOutBuf ?: return
        val w = aiInW
        val h = aiInH
        val jobId = NativeGlBridge.nativeAiPollJob(glHandle, inB)
        if (jobId <= 0L) return
        aiBusy = true
        aiEngine.post {
            val ok = aiEngine.runOnWorker(inB, outB, w, h)
            postGl {
                if (glHandle != 0L && ok && aiMode > 0 && aiInW == w && aiInH == h) {
                    NativeGlBridge.nativeAiSubmitResult(glHandle, jobId, outB)
                } else if (glHandle != 0L) {
                    NativeGlBridge.nativeAiSubmitResult(glHandle, jobId, null)
                }
                aiBusy = false
                pollAiJobGl()
                if (aiMode > 0 && aiEngine.ready && !aiBusy) {
                    glHandler?.postDelayed({ pollAiJobGl() }, 2L)
                }
            }
        }
    }

    private fun pushAiModelEvent(status: String, progress: Int, message: String) {
        mainHandler.post {
            pushEvent(
                JSONObject()
                    .put("type", "aiModel")
                    .put("res", aiRes)
                    .put("status", status)
                    .put("progress", progress)
                    .put("message", message)
                    .put("backend", aiEngine.backend)
            )
        }
    }

    private fun handleAiDownload() {
        pushAiModelEvent("downloading", 0, "AI 모델 다운로드 준비 중...")
        aiModelStore.download(
            onProgress = { pct, msg -> pushAiModelEvent("downloading", pct, msg) },
            onComplete = { ok, msg ->
                pushAiModelEvent(if (ok) "ready" else "error", if (ok) 100 else 0, msg)
            }
        )
    }

    private fun handleAiOptions(msg: JSONObject) {
        val reqMode = msg.optInt("mode", 0).coerceIn(0, 2)
        val reqRes = msg.optString("res", "320p")
        val (w, h) = AiInterpModelStore.dimensionsFor(reqRes)
        aiRes = if (reqRes == "360p") "360p" else "320p"
        aiInW = w
        aiInH = h
        aiGsr = msg.optBoolean("gsr", true)
        aiSlowSeconds = 0
        if (reqMode == 0) {
            aiMode = 0
            postGl {
                if (glHandle != 0L) {
                    NativeGlBridge.nativeSetAiOptions(glHandle, 0, aiInW, aiInH, aiGsr)
                }
            }
            pushAiModelEvent(aiModelStore.status(), if (aiModelStore.isReady()) 100 else 0, "")
            return
        }
        if (!aiModelStore.isReady()) {
            aiMode = 0
            postGl {
                if (glHandle != 0L) {
                    NativeGlBridge.nativeSetAiOptions(glHandle, 0, aiInW, aiInH, aiGsr)
                }
            }
            pushAiModelEvent(aiModelStore.status(), 0, "먼저 AI 모델(11MB)을 다운로드해 주세요")
            return
        }
        aiMode = reqMode
        postGl {
            if (glHandle != 0L) {
                NativeGlBridge.nativeSetAiOptions(glHandle, aiMode, aiInW, aiInH, aiGsr)
            }
        }
        if (!aiEngine.ready && !aiEngine.loading) {
            pushAiModelEvent("ready", 100, "NCNN Vulkan AI 초기화 중...")
            aiEngine.loadAsync(
                paramFile = aiModelStore.paramFile(),
                binFile = aiModelStore.binFile()
            ) { ok, backendName, errMsg ->
                if (!ok) {
                    aiMode = 0
                    postGl {
                        if (glHandle != 0L) {
                            NativeGlBridge.nativeSetAiOptions(glHandle, 0, aiInW, aiInH, aiGsr)
                        }
                    }
                    pushAiModelEvent("ready", 100, "AI 로드 실패(기본 보간 유지): $errMsg")
                } else {
                    pushAiModelEvent("ready", 100, "AI 준비됨 (${backendName.uppercase()})")
                }
            }
        }
    }

    private fun parseRects(arr: org.json.JSONArray?): Pair<FloatArray, Int> {
        val out = FloatArray(16)
        if (arr == null) return out to 0
        val count = min(4, arr.length())
        var valid = 0
        for (i in 0 until count) {
            val r = arr.optJSONArray(i) ?: continue
            if (r.length() < 4) continue
            val x = r.optDouble(0, 0.0).toFloat()
            val y = r.optDouble(1, 0.0).toFloat()
            val w = r.optDouble(2, 0.0).toFloat()
            val h = r.optDouble(3, 0.0).toFloat()
            if (w > 0f && h > 0f) {
                val base = valid * 4
                out[base] = x
                out[base + 1] = y
                out[base + 2] = w
                out[base + 3] = h
                valid++
            }
        }
        return out to valid
    }

    private fun handleCleanup(msg: JSONObject) {
        val wmMode = msg.optInt("wmMode", 0).coerceIn(0, 2)
        val eraseEnabled = msg.optBoolean("eraseEnabled", false)
        val preview = msg.optBoolean("preview", false)
        val (wmRects, wmCount) = parseRects(msg.optJSONArray("wmRects"))
        val (eraseRects, eraseCount) = parseRects(msg.optJSONArray("eraseRects"))
        postGl {
            if (glHandle != 0L) {
                NativeGlBridge.nativeSetCleanupConfig(
                    glHandle, wmMode, eraseEnabled, preview, wmRects, wmCount, eraseRects, eraseCount
                )
                if (hasFrame && !isPlayingState) {
                    val nowNs = System.nanoTime()
                    NativeGlBridge.nativeOnVideoFrame(glHandle, stMatrix, 0.0, nowNs, currentRate)
                    NativeGlBridge.nativeOnVsync(glHandle, nowNs, currentRate, false, true)
                }
            }
        }
    }

    private fun handleCleanupMask(msg: JSONObject) {
        val w = msg.optInt("width", 0)
        val h = msg.optInt("height", 0)
        val ox = msg.optDouble("originX", 0.0).toFloat()
        val oy = msg.optDouble("originY", 0.0).toFloat()
        val ex = msg.optDouble("extentX", 1.0).toFloat()
        val ey = msg.optDouble("extentY", 1.0).toFloat()
        val b64 = msg.optString("rgbaBase64", "")
        val bytes = if (w > 0 && h > 0 && b64.isNotEmpty()) {
            try { android.util.Base64.decode(b64, android.util.Base64.DEFAULT) } catch (_: Exception) { null }
        } else null
        postGl {
            if (glHandle != 0L) {
                NativeGlBridge.nativeSetCleanupMask(glHandle, w, h, ox, oy, ex, ey, bytes)
                if (hasFrame && !isPlayingState) {
                    val nowNs = System.nanoTime()
                    NativeGlBridge.nativeOnVideoFrame(glHandle, stMatrix, 0.0, nowNs, currentRate)
                    NativeGlBridge.nativeOnVsync(glHandle, nowNs, currentRate, false, true)
                }
            }
        }
    }

    private fun handleOptions(msg: JSONObject) {
        val maxHz = maxDisplayRefreshRate()
        val reqFps = msg.optInt("maxFps", 60)
        targetFps = if (reqFps <= 0) 0 else reqFps.coerceAtMost(maxHz)
        dedupEnabled = msg.optBoolean("dedup", false)
        upscaleMode = when (msg.optString("upscale", "off")) {
            "gsr" -> 1
            "gsr-sharp" -> 2
            else -> 0
        }
        maskLevel = msg.optInt("maskLevel", 2).coerceIn(0, 3)
        useVulkan = msg.optBoolean("useVulkan", true)
        DebugLog.d(TAG) { "options: targetFps=$targetFps dedup=$dedupEnabled upscale=$upscaleMode maskLevel=$maskLevel useVulkan=$useVulkan" }
        applySurfaceFrameRate(surfaceView.holder.surface, targetFps)
        postGl {
            if (glHandle != 0L) {
                NativeGlBridge.nativeSetOptions(glHandle, targetFps, dedupEnabled, upscaleMode, maskLevel, useVulkan)
                resetPacingGl()
                if (targetFps > 0 && isPlayingState && active) {
                    ensureVsyncGl()
                } else {
                    stopVsyncGl()
                    redrawCurrentFrameGl()
                }
            }
        }
    }

    private fun handleProbe() {
        val glOk = ensureGlReady()
        val info = glProbeCache ?: JSONObject()
        val maxHz = maxDisplayRefreshRate()
        val payload = JSONObject()
            .put("type", "probe")
            .put("available", glOk)
            .put("glesMajor", info.optInt("glesMajor", 0))
            .put("glesMinor", info.optInt("glesMinor", 0))
            .put("computeSupported", info.optBoolean("computeSupported", false))
            .put("interpComputeReady", info.optBoolean("interpComputeReady", false))
            .put("vulkanComputeReady", info.optBoolean("vulkanComputeReady", false))
            .put("vulkanAsyncQueue", info.optBoolean("vulkanAsyncQueue", false))
            .put("vkDevice", info.optString("vkDevice", ""))
            .put("renderer", info.optString("renderer", ""))
            .put("maxRefreshRate", maxHz)
            .put("phase", 3)
        pushEvent(payload)
    }

    private fun handleLoad(msg: JSONObject) {
        val url = msg.optString("url", "").trim()
        if (url.isEmpty()) return

        if (!ensureGlReady()) {
            failWithFallback("gl-init", "네이티브 OpenGL ES 초기화에 실패했습니다.")
            return
        }

        stopPlayback(clearSurface = false)

        active = true
        isPlayingState = false
        currentUrl = url
        currentVideoWidth = 0
        currentVideoHeight = 0
        currentAspectMode = aspectStringToInt(msg.optString("aspect", "original"))
        manualQualityIndex = -1
        qualityLevels = emptyList()
        pendingStartSec = msg.optDouble("startSec", 0.0).takeIf { it.isFinite() && it > 0.0 } ?: 0.0
        networkRetries = 0
        hasFrame = false
        firstFrameSignaled = false
        lastReportedState = "buffering"
        lastStatsAtMs = SystemClock.elapsedRealtime()

        surfaceView.visibility = View.VISIBLE
        val holder = surfaceView.holder
        applySurfaceFrameRate(holder.surface, targetFps)
        val surface = if (holder.surface != null && holder.surface.isValid) holder.surface else null
        val w = surfaceView.width
        val h = surfaceView.height
        postGl {
            basePtsNs = Long.MIN_VALUE
            stopVsyncGl()
            if (glHandle != 0L) {
                if (surface != null) NativeGlBridge.nativeSetSurface(glHandle, surface, w, h)
                NativeGlBridge.nativeResetPipeline(glHandle)
                NativeGlBridge.nativeSetVideoInfo(glHandle, 0, 0, currentAspectMode)
                NativeGlBridge.nativeSetOptions(glHandle, effectiveTargetFps(), dedupEnabled, upscaleMode, maskLevel, useVulkan)
            }
        }

        try {
            val player = buildExoPlayer()
            exoPlayer = player

            val rate = msg.optDouble("rate", 1.0).toFloat().coerceIn(0.25f, 4.0f)
            currentRate = rate
            val muted = msg.optBoolean("muted", false)
            val vol = msg.optDouble("volume", 1.0).toFloat().coerceIn(0f, 1f)
            player.playbackParameters = PlaybackParameters(rate)
            player.volume = if (muted) 0f else vol

            val extraHeaders = mutableMapOf<String, String>()
            msg.optJSONObject("headers")?.let { hdr ->
                val keys = hdr.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    val v = hdr.optString(k, "")
                    if (v.isNotEmpty()) extraHeaders[k] = v
                }
            }

            val isHls = msg.optBoolean("isHls", false) ||
                url.contains(".m3u8", ignoreCase = true) ||
                url.contains("/__flix/", ignoreCase = true)

            val dataSourceFactory = buildDataSourceFactory(extraHeaders)
            val mediaItem = MediaItem.fromUri(Uri.parse(url))
            val mediaSource = if (isHls) {
                HlsMediaSource.Factory(dataSourceFactory)
                    .setAllowChunklessPreparation(true)
                    .createMediaSource(mediaItem)
            } else {
                ProgressiveMediaSource.Factory(dataSourceFactory)
                    .createMediaSource(mediaItem)
            }

            player.setVideoSurface(decoderSurface)
            player.setMediaSource(mediaSource)
            if (pendingStartSec > 0.0) {
                player.seekTo((pendingStartSec * 1000.0).toLong())
            }
            player.playWhenReady = msg.optBoolean("autoplay", true)
            player.prepare()

            pushEvent(JSONObject().put("type", "state").put("status", "buffering"))
            scheduleTimeTicker()
            mainHandler.removeCallbacks(statsTicker)
            mainHandler.postDelayed(statsTicker, STATS_POLL_MS)
        } catch (t: Throwable) {
            Log.e(TAG, "ExoPlayer load failed", t)
            failWithFallback("load", t.message ?: "네이티브 플레이어 로드 실패")
        }
    }

    private fun buildDataSourceFactory(extraHeaders: Map<String, String>): DataSource.Factory {
        val httpFactory = DefaultHttpDataSource.Factory()
            .setAllowCrossProtocolRedirects(true)
            .setConnectTimeoutMs(15_000)
            .setReadTimeoutMs(30_000)
        val baseFactory = DefaultDataSource.Factory(activity.applicationContext, httpFactory)
        return ResolvingDataSource.Factory(baseFactory) { dataSpec ->
            val uri = dataSpec.uri
            val uriStr = uri.toString()
            if (uriStr.startsWith("http://", ignoreCase = true) || uriStr.startsWith("https://", ignoreCase = true)) {
                val host = uri.host?.lowercase() ?: ""
                val isLoopback = host == "127.0.0.1" || host == "localhost"
                val headers = mutableMapOf<String, String>()
                if (isLoopback) {
                    headers[LocalAuth.HEADER] = LocalAuth.token
                } else {
                    headers.putAll(extraHeaders)
                }
                val cookie = try { CookieManager.getInstance().getCookie(uriStr) } catch (_: Exception) { null }
                if (!cookie.isNullOrEmpty() && !headers.keys.any { it.equals("Cookie", ignoreCase = true) }) {
                    headers["Cookie"] = cookie
                }
                if (headers.isNotEmpty()) dataSpec.withAdditionalHeaders(headers) else dataSpec
            } else {
                dataSpec
            }
        }
    }

    private fun buildExoPlayer(): ExoPlayer {
        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(15_000, 60_000, 2_000, 4_000)
            .setBackBuffer(10_000, false)
            .build()

        return ExoPlayer.Builder(activity.applicationContext)
            .setLoadControl(loadControl)
            .build()
            .apply { addListener(playerListener) }
    }

    private val playerListener = object : Player.Listener {
        override fun onPlaybackStateChanged(playbackState: Int) {
            if (!active) return
            val status = when (playbackState) {
                Player.STATE_BUFFERING -> "buffering"
                Player.STATE_READY -> {
                    networkRetries = 0
                    if (exoPlayer?.isPlaying == true) "playing" else "paused"
                }
                Player.STATE_ENDED -> "ended"
                else -> "idle"
            }
            if (playbackState == Player.STATE_READY) {
                pushReadyMetadata()
            }
            if (status != lastReportedState) {
                lastReportedState = status
                pushEvent(JSONObject().put("type", "state").put("status", status))
            }
            pushTimeUpdate()
            if (playbackState == Player.STATE_READY || playbackState == Player.STATE_BUFFERING) {
                scheduleTimeTicker()
            }
        }

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            if (!active) return
            isPlayingState = isPlaying
            postGl {
                if (isPlaying && effectiveTargetFps() > 0) {
                    resetPacingGl()
                    ensureVsyncGl()
                } else {
                    stopVsyncGl()
                    redrawCurrentFrameGl()
                }
            }
            val player = exoPlayer ?: return
            if (player.playbackState == Player.STATE_READY) {
                val status = if (isPlaying) "playing" else "paused"
                if (status != lastReportedState) {
                    lastReportedState = status
                    pushEvent(JSONObject().put("type", "state").put("status", status))
                }
            }
            pushTimeUpdate()
            if (isPlaying) scheduleTimeTicker()
        }

        override fun onVideoSizeChanged(videoSize: VideoSize) {
            if (!active) return
            if (videoSize.width > 0 && videoSize.height > 0) {
                currentVideoWidth = videoSize.width
                currentVideoHeight = videoSize.height
                postGl {
                    if (glHandle != 0L) {
                        NativeGlBridge.nativeSetVideoInfo(glHandle, currentVideoWidth, currentVideoHeight, currentAspectMode)
                    }
                }
                pushReadyMetadata()
            }
        }

        override fun onTracksChanged(tracks: Tracks) {
            if (!active) return
            val parsed = mutableListOf<QualityLevel>()
            var idx = 0
            tracks.groups.forEachIndexed { groupIdx, group ->
                if (group.type == C.TRACK_TYPE_VIDEO) {
                    for (trackIdx in 0 until group.length) {
                        if (group.isTrackSupported(trackIdx)) {
                            val fmt = group.getTrackFormat(trackIdx)
                            parsed.add(
                                QualityLevel(
                                    index = idx++,
                                    groupIndex = groupIdx,
                                    trackIndex = trackIdx,
                                    height = fmt.height.coerceAtLeast(0),
                                    bitrate = fmt.bitrate.coerceAtLeast(0)
                                )
                            )
                        }
                    }
                }
            }
            qualityLevels = parsed
            pushReadyMetadata()
        }

        override fun onPlayerError(error: PlaybackException) {
            if (!active) return
            Log.w(TAG, "ExoPlayer error (${error.errorCodeName}): ${error.message}", error)
            val isNetwork = error.errorCode in PlaybackException.ERROR_CODE_IO_UNSPECIFIED..PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE
            if (isNetwork && networkRetries < 2) {
                networkRetries++
                exoPlayer?.prepare()
                return
            }
            failWithFallback(error.errorCodeName, error.message ?: "재생 오류")
        }
    }

    private fun applyQualityIndex(index: Int) {
        val player = exoPlayer ?: return
        manualQualityIndex = index
        val builder = player.trackSelectionParameters.buildUpon()
        if (index < 0 || index >= qualityLevels.size) {
            builder.clearOverridesOfType(C.TRACK_TYPE_VIDEO)
        } else {
            val picked = qualityLevels[index]
            val group = player.currentTracks.groups.getOrNull(picked.groupIndex)
            if (group != null) {
                builder.setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, picked.trackIndex))
            }
        }
        player.trackSelectionParameters = builder.build()
        pushReadyMetadata()
    }

    private fun pushReadyMetadata() {
        val player = exoPlayer ?: return
        val durMs = player.duration
        val durationSec = if (durMs != C.TIME_UNSET && durMs > 0) durMs / 1000.0 else 0.0
        val levelsArr = JSONArray()
        for (lvl in qualityLevels) {
            levelsArr.put(
                JSONObject()
                    .put("index", lvl.index)
                    .put("height", lvl.height)
                    .put("bitrate", lvl.bitrate)
            )
        }
        pushEvent(
            JSONObject()
                .put("type", "ready")
                .put("duration", durationSec)
                .put("videoWidth", currentVideoWidth)
                .put("videoHeight", currentVideoHeight)
                .put("manualLevel", manualQualityIndex)
                .put("levels", levelsArr)
        )
    }

    private fun pushTimeUpdate() {
        val player = exoPlayer ?: return
        val posSec = (player.currentPosition.coerceAtLeast(0L)) / 1000.0
        val durMs = player.duration
        val durSec = if (durMs != C.TIME_UNSET && durMs > 0) durMs / 1000.0 else 0.0
        val bufSec = (player.bufferedPosition.coerceAtLeast(0L)) / 1000.0
        pushEvent(
            JSONObject()
                .put("type", "time")
                .put("currentTime", posSec)
                .put("duration", durSec)
                .put("bufferedEnd", bufSec)
                .put("playing", player.isPlaying)
                .put("rate", player.playbackParameters.speed.toDouble())
        )
    }

    private fun requestStatsFromGl() {
        val now = SystemClock.elapsedRealtime()
        val elapsedMs = (now - lastStatsAtMs).coerceAtLeast(1L)
        lastStatsAtMs = now
        postGl {
            if (glHandle == 0L || !active) return@postGl
            val rawJson = NativeGlBridge.nativeConsumeStatsJson(glHandle)
            mainHandler.post {
                if (!active) return@post
                val s = try { JSONObject(rawJson) } catch (_: Exception) { JSONObject() }
                val draws = s.optInt("draws", 0)
                val rawFrames = s.optInt("rawFrames", 0)
                val renderFps = ((draws * 1000.0 / elapsedMs) * 10.0).roundToInt() / 10.0
                val rawFps = ((rawFrames * 1000.0 / elapsedMs) * 10.0).roundToInt() / 10.0
                val meMs = s.optDouble("meMs", 0.0)
                val glTakeMs = s.optDouble("glTakeMs", 0.0)
                val drawMs = s.optDouble("drawMs", 0.0)
                val dedupPct = s.optInt("dedupPct", 0)
                val compute = s.optBoolean("compute", false)
                val vulkan = s.optBoolean("vulkan", false)
                val gather = s.optBoolean("gather", false)
                val aiJobs = s.optInt("aiJobs", 0)
                val aiDropped = s.optInt("aiDropped", 0)
                val aiFps = ((aiJobs * 1000.0 / elapsedMs) * 10.0).roundToInt() / 10.0
                val aiMs = (aiEngine.avgInferMs * 10.0).roundToInt() / 10.0
                if (aiMode > 0 && aiEngine.ready && isPlayingState && aiJobs > 0 && aiMs > 50.0 && aiDropped >= 4) {
                    aiSlowSeconds++
                    if (aiSlowSeconds >= 4) {
                        aiSlowSeconds = 0
                        val slowMs = aiMs
                        aiMode = 0
                        aiEngine.unloadAsync()
                        postGl { if (glHandle != 0L) NativeGlBridge.nativeSetAiOptions(glHandle, 0, aiInW, aiInH, aiGsr) }
                        Log.w(TAG, "Auto-disabled AI interp due to sustained slow inference (${slowMs}ms)")
                        pushEvent(JSONObject().put("type", "aiAutoDisabled").put("aiMs", slowMs))
                    }
                } else if (aiMode == 0 || !isPlayingState || (aiJobs > 0 && aiMs <= 50.0)) {
                    aiSlowSeconds = 0
                }
                val aiBackend = if (aiMode > 0) aiEngine.backend else "off"
                val info = glProbeCache
                val major = info?.optInt("glesMajor", 3) ?: 3
                val minor = info?.optInt("glesMinor", 0) ?: 0
                if (draws > 0 || rawFrames > 0) {
                    DebugLog.d(TAG) {
                        "stats: in=${rawFps}fps out=${renderFps}fps (target=${targetFps}) me=${"%.2f".format(meMs)}ms glTake=${"%.2f".format(glTakeMs)}ms draw=${"%.2f".format(drawMs)}ms vulkan=$vulkan ai=$aiBackend(${"%.1f".format(aiMs)}ms,${aiFps}fps,drop=$aiDropped) compute=$compute gather=$gather ${currentVideoWidth}x${currentVideoHeight}"
                    }
                }
                pushEvent(
                    JSONObject()
                        .put("type", "stats")
                        .put("rawFps", rawFps)
                        .put("renderFps", renderFps)
                        .put("targetFps", effectiveTargetFps())
                        .put("meMs", meMs)
                        .put("glTakeMs", glTakeMs)
                        .put("drawMs", drawMs)
                        .put("dedupPct", dedupPct)
                        .put("gles", "$major.$minor")
                        .put("compute", compute)
                        .put("vulkan", vulkan)
                        .put("gather", gather)
                        .put("upscale", upscaleMode)
                        .put("aiMode", aiMode)
                        .put("aiBackend", aiBackend)
                        .put("aiMs", aiMs)
                        .put("aiFps", aiFps)
                        .put("aiDropped", aiDropped)
                )
            }
        }
    }

    private fun scheduleTimeTicker() {
        mainHandler.removeCallbacks(timeTicker)
        if (active) mainHandler.postDelayed(timeTicker, TIME_POLL_MS)
    }

    private fun setOverlayActive(on: Boolean) {
        if (overlayVisible == on) return
        overlayVisible = on
        onOverlayActiveChanged(on)
    }

    private fun failWithFallback(code: String, message: String) {
        stopPlayback(clearSurface = true)
        pushEvent(
            JSONObject()
                .put("type", "error")
                .put("code", code)
                .put("message", message)
                .put("fallback", true)
        )
    }

    private fun stopPlayback(clearSurface: Boolean) {
        moeni?.release()
        moeni = null
        active = false
        isPlayingState = false
        mainHandler.removeCallbacks(timeTicker)
        mainHandler.removeCallbacks(statsTicker)
        postGl { stopVsyncGl() }
        val player = exoPlayer
        exoPlayer = null
        if (player != null) {
            try {
                player.removeListener(playerListener)
                player.setVideoSurface(null)
                player.stop()
                player.release()
            } catch (_: Exception) {}
        }
        hasFrame = false
        firstFrameSignaled = false
        lastReportedState = "idle"
        if (clearSurface) {
            setOverlayActive(false)
            surfaceView.visibility = View.GONE
        }
    }

    private fun pushEvent(json: JSONObject) {
        val proxy = replyProxy ?: return
        try {
            proxy.postMessage(json.toString())
        } catch (e: Exception) {
            DebugLog.w(TAG) { "postMessage failed: ${e.message}" }
        }
    }

    private fun aspectStringToInt(aspect: String): Int = when (aspect) {
        "fill" -> 1
        "16:9" -> 2
        "21:9" -> 3
        "4:3" -> 4
        else -> 0
    }

    fun onActivityPause() {
        moeni?.command(JSONObject().put("type", "pause"))
        val player = exoPlayer
        if (active && player != null && player.isPlaying) {
            pausedByLifecycle = true
            player.pause()
            pushTimeUpdate()
        }
    }

    fun onActivityResume() {
        if (pausedByLifecycle) {
            pausedByLifecycle = false
        }
    }

    fun release() {
        stopPlayback(clearSurface = true)
        aiEngine.release()
        aiInBuf = null
        aiOutBuf = null
        aiBufPixels = 0
        val latch = CountDownLatch(1)
        val posted = postGl {
            try {
                stopVsyncGl()
                decoderSurface?.release()
                decoderSurface = null
                surfaceTexture?.setOnFrameAvailableListener(null)
                surfaceTexture?.release()
                surfaceTexture = null
                if (glHandle != 0L) {
                    NativeGlBridge.nativeDestroy(glHandle)
                    glHandle = 0L
                }
            } finally {
                latch.countDown()
            }
        }
        if (posted) {
            try { latch.await(800, TimeUnit.MILLISECONDS) } catch (_: InterruptedException) {}
        }
        glThread?.quitSafely()
        glThread = null
        glHandler = null
        glChoreographer = null
        replyProxy = null
        registeredWebView = null
        registeredPort = -1
    }
}
