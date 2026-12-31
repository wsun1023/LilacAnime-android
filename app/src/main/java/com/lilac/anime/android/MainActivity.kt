package com.lilac.anime.android

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Outline
import android.graphics.drawable.GradientDrawable
import android.media.AudioManager
import android.net.Uri
import android.os.Environment
import android.provider.DocumentsContract
import android.os.Build
import android.os.SystemClock
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Log
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.view.WindowManager
import android.view.animation.DecelerateInterpolator
import android.webkit.ConsoleMessage
import android.webkit.RenderProcessGoneDetail
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.lilac.anime.android.player.NativePlayerController
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

class MainActivity : AppCompatActivity() {
    companion object {
        private const val TAG = "LilacMain"
        private val DARK_BACKGROUND = Color.parseColor("#121212")
        private val LIGHT_BACKGROUND = Color.parseColor("#F5F4F8")
    }

    private lateinit var rootLayout: FrameLayout
    private lateinit var hiddenContainer: FrameLayout
    private lateinit var mainWebView: WebView
    private lateinit var splashView: FrameLayout
    private lateinit var splashStatus: TextView
    /** The system launch screen stays up while this is true: until the page has loaded, startup failed or 6 s passed. */
    @Volatile private var holdLaunchScreen = true
    private lateinit var hiddenWebViews: HiddenWebViewManager
    private lateinit var bridgeServer: NativeBridgeServer
    private lateinit var bridgeDelegate: NativeBridgeServer.Delegate
    private val castManagerLazy = lazy { CastManager(this, { themeBackground == LIGHT_BACKGROUND }) { hiddenWebViews.appPort } }
    private val castManager by castManagerLazy
    private lateinit var nativePlayer: NativePlayerController
    private var nativeOverlayActive = false

    private var customView: View? = null
    private var customViewCallback: WebChromeClient.CustomViewCallback? = null
    /** The file picker's answer, completed by its launcher (set on the bridge thread, taken on the main thread). */
    private val pendingPickerFuture = AtomicReference<CompletableFuture<List<String>?>?>(null)
    private var lastBackPress = 0L
    private var askedNotificationPermission = false
    private var pendingOpenDownloads = false
    /** An AniList login that came back before the page could take it (see deliverAniListToken). */
    private var pendingAniListToken: String? = null

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) {}

    private val openFolderLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocumentTree()
    ) { uri: Uri? ->
        val future = pendingPickerFuture.getAndSet(null)
        val path = uri?.let { treePath(it) }
        if (uri != null && path == null) {
            Toast.makeText(this, "이 폴더는 쓸 수 없습니다. 휴대폰 저장공간이나 SD카드의 폴더를 골라 주세요.", Toast.LENGTH_LONG).show()
        }
        future?.complete(path?.let { listOf(it) })
    }

    private val openDocumentLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocument()
    ) { uri: Uri? ->
        val future = pendingPickerFuture.getAndSet(null)
        if (uri == null) {
            future?.complete(null)
            return@registerForActivityResult
        }
        Thread {
            try {
                val copied = copyPickedUriToCache(uri)
                future?.complete(if (copied != null) listOf(copied.absolutePath) else null)
            } catch (e: Exception) {
                Log.e(TAG, "Failed to copy picked file", e)
                future?.complete(null)
            }
        }.start()
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        // One launch screen from the tap to the page: the system's (its colour is the page's background) stays up while
        // the server starts and the page loads, then fades into the page. Before, the system's icon screen gave way to the
        // logo overlay below, a second, different screen. The overlay is still there behind it, for a startup error's
        // message and for a slow start (the launch screen gives way to it after 6 s).
        val launchScreen = installSplashScreen()
        launchScreen.setKeepOnScreenCondition { holdLaunchScreen }
        launchScreen.setOnExitAnimationListener { screen ->
            screen.view.animate().alpha(0f).setDuration(200L).withEndAction { screen.remove() }.start()
        }
        super.onCreate(savedInstanceState)
        Handler(Looper.getMainLooper()).postDelayed({ releaseLaunchScreen() }, 6000L)

        // Edge to edge on every version (Android 15 forces it anyway): the bars, the cutout and the keyboard are kept clear by
        // the root's padding (the insets listener below), so in fullscreen the video can reach the camera cutout's side too.
        WindowCompat.setDecorFitsSystemWindows(window, false)
        createdAt = SystemClock.elapsedRealtime()
        if (BuildConfig.DEBUG) {
            // Debug builds: every WebView (main and hidden) shows up in chrome://inspect on a PC over adb.
            WebView.setWebContentsDebuggingEnabled(true)
            Log.i(TAG, "debug build ${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE}) on ${Build.MANUFACTURER} ${Build.MODEL}, Android ${Build.VERSION.RELEASE} (SDK ${Build.VERSION.SDK_INT})")
            Log.i(TAG, "onCreate restored=${savedInstanceState != null} action=${intent?.action} WebView=${WebView.getCurrentWebViewPackage()?.versionName}")
        }
        rootLayout = FrameLayout(this)
        // First paint follows the system's light/dark mode; the page's saved theme then calls applyTheme again.
        applyTheme((resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) != Configuration.UI_MODE_NIGHT_YES)

        // Hidden WebView host (full viewport behind opaque mainWebView so Chromium does not throttle iframes/autoplay)
        hiddenContainer = FrameLayout(this).apply {
            layoutParams = FrameLayout.LayoutParams(960, 640)
            alpha = 0.01f
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        rootLayout.addView(hiddenContainer)

        // Native ExoPlayer + GLES 3.2 SurfaceView (sits behind mainWebView; GONE unless opt-in toggle is active)
        nativePlayer = NativePlayerController(this) { overlayOn ->
            runOnUiThread { applyNativeOverlay(overlayOn) }
        }
        rootLayout.addView(nativePlayer.surfaceView)
        rootLayout.addView(nativePlayer.webSurface)

        // Main foreground WebView
        mainWebView = WebView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
            setBackgroundColor(themeBackground)
            settings.apply {
                javaScriptEnabled = true
                domStorageEnabled = true
                databaseEnabled = true
                mediaPlaybackRequiresUserGesture = false
                mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
                allowFileAccess = true
                allowContentAccess = true
                useWideViewPort = true
                loadWithOverviewMode = true
                setSupportZoom(false)
                builtInZoomControls = false
                displayZoomControls = false
            }
            CookieManager.getInstance().setAcceptCookie(true)
            CookieManager.getInstance().setAcceptThirdPartyCookies(this, true)

            webChromeClient = object : WebChromeClient() {
                override fun onConsoleMessage(cm: ConsoleMessage?): Boolean {
                    if (cm != null) {
                        val line = "[${cm.messageLevel()}] ${cm.message()} (${cm.sourceId()}:${cm.lineNumber()})"
                        // The page's errors and warnings at logcat's own levels, so `adb logcat *:W` shows them too.
                        when (cm.messageLevel()) {
                            ConsoleMessage.MessageLevel.ERROR -> Log.e("LilacWeb", line)
                            ConsoleMessage.MessageLevel.WARNING -> Log.w("LilacWeb", line)
                            else -> Log.d("LilacWeb", line)
                        }
                    }
                    return true
                }

                override fun onShowCustomView(view: View?, callback: CustomViewCallback?) {
                    DebugLog.d(TAG) { "custom view shown (already=${customView != null})" }
                    if (customView != null) {
                        callback?.onCustomViewHidden()
                        return
                    }
                    customView = view
                    customViewCallback = callback
                    rootLayout.addView(
                        view,
                        FrameLayout.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            ViewGroup.LayoutParams.MATCH_PARENT
                        )
                    )
                    applyFullscreen(true)
                }

                override fun onHideCustomView() {
                    DebugLog.d(TAG) { "custom view hidden" }
                    customView?.let { rootLayout.removeView(it) }
                    customView = null
                    customViewCallback?.onCustomViewHidden()
                    customViewCallback = null
                    applyFullscreen(false)
                }
            }

            webViewClient = object : WebViewClient() {
                override fun shouldInterceptRequest(view: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                    val uri = request?.url ?: return null
                    val host = uri.host?.lowercase() ?: return null
                    if (request.method.equals("GET", ignoreCase = true) &&
                        (host == "ohli24.com" || host.endsWith(".ohli24.com") ||
                         host == "linkani.tv" || host.endsWith(".linkani.tv") ||
                         host == "reanime.cz" || host.endsWith(".reanime.cz"))
                    ) {
                        DebugLog.d("LilacWeb") { "proxied: $uri" }
                        return bridgeServer.fetchForWebView(uri.toString(), request.requestHeaders ?: emptyMap())
                    }
                    return null
                }

                override fun onReceivedError(view: WebView?, request: WebResourceRequest?, error: WebResourceError?) {
                    super.onReceivedError(view, request, error)
                    DebugLog.w("LilacWeb") {
                        "load error ${error?.errorCode} ${error?.description} for ${request?.url} (main frame: ${request?.isForMainFrame})"
                    }
                }

                override fun onReceivedHttpError(view: WebView?, request: WebResourceRequest?, response: WebResourceResponse?) {
                    super.onReceivedHttpError(view, request, response)
                    DebugLog.w("LilacWeb") { "HTTP ${response?.statusCode} for ${request?.method} ${request?.url}" }
                }

                override fun onPageStarted(view: WebView?, url: String?, favicon: android.graphics.Bitmap?) {
                    super.onPageStarted(view, url, favicon)
                    DebugLog.d("LilacWeb") { "page started: $url" }
                }

                // HyperOS kills the WebView renderer when the app is swiped from recents; unhandled, WebView kills the whole
                // process with it (and the TV's stream, served from this process). A visible page starts over instead.
                override fun onRenderProcessGone(view: WebView?, detail: RenderProcessGoneDetail?): Boolean {
                    Log.w("LilacWeb", "render process gone (crash: ${detail?.didCrash()})")
                    if (!isFinishing && !isDestroyed) recreate()
                    return true
                }

                override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                    val u = request?.url?.toString() ?: return false
                    if (u.startsWith("http://127.0.0.1:")) return false
                    DebugLog.d("LilacWeb") { "navigation leaves the app: $u" }
                    if (u.startsWith("http://") || u.startsWith("https://")) {
                        openExternalUrl(u)
                        return true
                    }
                    return false
                }

                override fun onPageCommitVisible(view: WebView?, url: String?) {
                    super.onPageCommitVisible(view, url)
                    // As early as the new page can take it, so the first paint already clears the status bar.
                    pushStatusBarInset()
                }

                override fun onPageFinished(view: WebView?, url: String?) {
                    super.onPageFinished(view, url)
                    DebugLog.i("LilacWeb") { "page finished: $url (${SystemClock.elapsedRealtime() - createdAt} ms after onCreate)" }
                    if (url != null && url.startsWith("http://127.0.0.1:")) {
                        if (holdLaunchScreen) {
                            // The launch screen still covers it: the overlay goes at once, and the launch screen fades
                            // straight into the page.
                            splashView.visibility = View.GONE
                            releaseLaunchScreen()
                        } else if (splashView.visibility == View.VISIBLE) {
                            splashView.animate()
                                .alpha(0f)
                                .setDuration(220L)
                                .withEndAction { splashView.visibility = View.GONE }
                                .start()
                        }
                        pushStatusBarInset()
                        if (pendingOpenDownloads) {
                            pendingOpenDownloads = false
                            openDownloadsTab()
                        }
                        pendingAniListToken?.let { deliverAniListToken(it, 0) }
                    }
                }
            }
        }
        rootLayout.addView(mainWebView)

        // Clean logo-only splash overlay (no status text or spinner during normal launch)
        val dp = resources.displayMetrics.density
        splashView = FrameLayout(this).apply {
            background = GradientDrawable(
                GradientDrawable.Orientation.TOP_BOTTOM,
                if (themeBackground == DARK_BACKGROUND) intArrayOf(Color.parseColor("#181520"), themeBackground)
                else intArrayOf(Color.WHITE, themeBackground)
            )
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
            )
            val glowSize = (240 * dp).toInt()
            val glow = View(this@MainActivity).apply {
                background = GradientDrawable().apply {
                    gradientType = GradientDrawable.RADIAL_GRADIENT
                    gradientRadius = glowSize * 0.5f
                    colors = intArrayOf(Color.parseColor("#389B7DFF"), Color.TRANSPARENT)
                }
                layoutParams = FrameLayout.LayoutParams(glowSize, glowSize, Gravity.CENTER)
            }
            val logoSize = (112 * dp).toInt()
            val cornerRadius = 28 * dp
            val logo = ImageView(this@MainActivity).apply {
                setImageResource(R.mipmap.ic_launcher)
                scaleType = ImageView.ScaleType.CENTER_CROP
                outlineProvider = object : ViewOutlineProvider() {
                    override fun getOutline(view: View, outline: Outline) {
                        outline.setRoundRect(0, 0, view.width, view.height, cornerRadius)
                    }
                }
                clipToOutline = true
                elevation = 12 * dp
                layoutParams = FrameLayout.LayoutParams(logoSize, logoSize, Gravity.CENTER)
                alpha = 0f
                scaleX = 0.9f
                scaleY = 0.9f
                animate()
                    .alpha(1f)
                    .scaleX(1f)
                    .scaleY(1f)
                    .setDuration(320L)
                    .setInterpolator(DecelerateInterpolator())
                    .start()
            }
            // Only shown if startup fails with an error
            splashStatus = TextView(this@MainActivity).apply {
                visibility = View.GONE
                setTextColor(Color.parseColor(if (themeBackground == DARK_BACKGROUND) "#D0CDD6" else "#4A4652"))
                textSize = 13f
                gravity = Gravity.CENTER
                layoutParams = FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    Gravity.CENTER_HORIZONTAL or Gravity.BOTTOM
                ).apply {
                    bottomMargin = (56 * dp).toInt()
                    leftMargin = (24 * dp).toInt()
                    rightMargin = (24 * dp).toInt()
                }
            }
            addView(glow)
            addView(logo)
            addView(splashStatus)
        }
        rootLayout.addView(splashView)
        setContentView(rootLayout)
        // Android 15 (targetSdk 35) always draws the app edge to edge and ignores setDecorFitsSystemWindows(true), so
        // the page went under the status bar. The page is kept clear of the status and navigation bars, the camera cutout
        // and the keyboard by padding; the root's colour shows behind the bars. In the player's fullscreen there is no
        // padding at all, the camera cutout's neither: the video fills the screen (its own black bars sit there).
        ViewCompat.setOnApplyWindowInsetsListener(rootLayout) { view, insets ->
            if (isPlayerFullscreen) {
                view.setPadding(0, 0, 0, 0)
                statusBarTopPx = 0
            } else if (isReaderOpen) {
                // The pages fill the screen; the reader's own bars keep clear of the cutout (--lilac-status-top).
                view.setPadding(0, 0, 0, insets.getInsets(WindowInsetsCompat.Type.ime()).bottom)
                statusBarTopPx = insets.getInsets(WindowInsetsCompat.Type.displayCutout()).top
            } else {
                val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
                val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
                // The top is left to the page: the home hero runs up behind the status bar (edge to edge), and the
                // page keeps everything else clear of it with --lilac-status-top (pushStatusBarInset).
                view.setPadding(bars.left, 0, bars.right, maxOf(bars.bottom, ime.bottom))
                if (statusBarTopPx != bars.top) DebugLog.d(TAG) { "insets bars=$bars ime=${ime.bottom}" }
                statusBarTopPx = bars.top
            }
            pushStatusBarInset()
            WindowInsetsCompat.CONSUMED
        }

        setupBackHandler()

        if (intent?.action == DownloadKeepAliveService.ACTION_OPEN_DOWNLOADS) {
            pendingOpenDownloads = true
        }
        aniListTokenOf(intent)?.let {
            pendingAniListToken = it
            intent?.data = null
        }

        hiddenWebViews = HiddenWebViewManager(hiddenContainer)
        bridgeServer = NativeBridgeServer.getOrStart()
        bridgeServer.appContext = applicationContext
        if (bridgeServer.appUpdater == null) bridgeServer.appUpdater = AppUpdater(applicationContext)
        if (bridgeServer.localAiManager == null) {
            bridgeServer.localAiManager = LocalAiManager(applicationContext)
        }
        bridgeDelegate = object : NativeBridgeServer.Delegate {
            override val hiddenWebViews: HiddenWebViewManager
                get() = this@MainActivity.hiddenWebViews

            override fun onServerReady(port: Int, url: String, dpiProxyPort: Int) {
                DebugLog.i(TAG) { "app server ready on port $port (dpiPort=$dpiProxyPort), ${SystemClock.elapsedRealtime() - createdAt} ms after onCreate" }
                runOnUiThread {
                    val loadPage = {
                        val cm = CookieManager.getInstance()
                        cm.setCookie("http://127.0.0.1:$port", "${LocalAuth.COOKIE}=${LocalAuth.token}; Path=/; HttpOnly; SameSite=Strict") {
                            cm.flush()
                            nativePlayer.attachWebView(mainWebView, port)
                            mainWebView.loadUrl(url)
                            castManager.init()
                        }
                    }
                    if (dpiProxyPort > 0) {
                        WebViewProxyManager.updateAsync(true, dpiProxyPort) { _, _ -> loadPage() }
                    } else {
                        loadPage()
                    }
                }
            }

            override fun onStatus(msg: String) {
                // Keep splash logo-only during normal startup
                DebugLog.d(TAG) { "status: $msg" }
            }

            override fun onError(err: String) {
                Log.e(TAG, "backend error: $err")
                runOnUiThread {
                    splashStatus.text = "오류: $err"
                    splashStatus.visibility = View.VISIBLE
                    releaseLaunchScreen()
                }
            }

            override fun onOpenDialog(opts: JSONObject): List<String>? = launchFilePicker(opts)
            override fun onSaveFiles(body: JSONObject): JSONObject = SubtitleExport.save(this@MainActivity, body)
            override fun onShareFiles(body: JSONObject): JSONObject = SubtitleExport.share(this@MainActivity, body)
            override fun onOpenExternal(url: String) = openExternalUrl(url)
            override fun onOpenPath(path: String) {
                runOnUiThread {
                    Toast.makeText(this@MainActivity, "저장 경로: $path", Toast.LENGTH_LONG).show()
                }
            }
            override fun onFullscreen(enabled: Boolean) {
                runOnUiThread { applyFullscreen(enabled) }
            }
            override fun onReader(enabled: Boolean) {
                runOnUiThread { applyReader(enabled) }
            }
            override fun onVerify(url: String, userAgent: String): JSONObject = VerifyWebView.run(this@MainActivity, url, userAgent)
            override fun onDownloadWebView(url: String, title: String): JSONObject = SubtitleWebView.run(this@MainActivity, url, title)
            override fun onTheme(light: Boolean) {
                runOnUiThread { applyTheme(light) }
            }
            override fun onBrightness(value: Float?): Float = handleBrightness(value)
            override fun onVolume(value: Float?): Float = handleVolume(value)
            override fun onKeepScreenOn(enabled: Boolean) {
                runOnUiThread { applyKeepScreenOn(enabled) }
            }
            override fun onCast(path: String, body: JSONObject): JSONObject = castManager.handle(path, body)
            override fun onRequestNotificationPermission() = requestNotificationPermissionIfNeeded()
        }
        bridgeServer.attach(bridgeDelegate)

        bootBackend()
    }

    private fun bootBackend() {
        Thread({
            try {
                val pInfo = packageManager.getPackageInfo(packageName, 0)
                val stamp = "${pInfo.versionName}-${pInfo.longVersionCode}-${pInfo.lastUpdateTime}"
                val bootStart = SystemClock.elapsedRealtime()
                val projectDir = AssetExtractor.ensureExtracted(this, "nodejs-project", stamp) {}
                val hexagonDir = AssetExtractor.ensureExtracted(this, "hexagon", stamp) {}
                DebugLog.d(TAG) { "assets ready in ${SystemClock.elapsedRealtime() - bootStart} ms ($projectDir)" }
                val userDataDir = File(filesDir, "userdata").apply { mkdirs() }
                val downloadsDir = File(getExternalFilesDir(null) ?: filesDir, "Downloads").apply { mkdirs() }
                val tempDir = File(cacheDir, "tmp").apply { mkdirs() }
                val openclCacheDir = File(cacheDir, "opencl-cache").apply { mkdirs() }
                val litertCacheDir = File(cacheDir, "litert-cache").apply { mkdirs() }
                bridgeServer.localAiManager?.apply {
                    hexagonDirPath = hexagonDir.absolutePath
                    openclCacheDirPath = openclCacheDir.absolutePath
                    litertCacheDirPath = litertCacheDir.absolutePath
                }

                // The page and everything it asks are served by the Rust backend; it tells the bridge (/ready) when the
                // page can be loaded.
                val rustServer = RustNative.startServer(
                    JSONObject()
                        .put("root", projectDir.absolutePath)
                        .put("userData", userDataDir.absolutePath)
                        .put("downloads", downloadsDir.absolutePath)
                        .put("temp", tempDir.absolutePath)
                        .put("bridge", "http://127.0.0.1:${bridgeServer.port}")
                        .put("version", pInfo.versionName ?: "0.0.8")
                        .put("token", LocalAuth.token)
                        .put("secretKey", SecretStore.getOrCreateKeyBase64(applicationContext))
                        .put("debugLog", BuildConfig.DEBUG)
                )
                DebugLog.d(TAG) { "rust server start -> $rustServer (${SystemClock.elapsedRealtime() - bootStart} ms since boot)" }
                if (rustServer == null) {
                    Log.e(TAG, "rust server did not start")
                    runOnUiThread {
                        splashStatus.text = "시작 실패: 앱 서버를 열지 못했습니다."
                        splashStatus.visibility = View.VISIBLE
                        releaseLaunchScreen()
                    }
                }
            } catch (e: Exception) {
                Log.e(TAG, "Boot failed", e)
                runOnUiThread {
                    splashStatus.text = "시작 실패: ${e.message}"
                    splashStatus.visibility = View.VISIBLE
                    releaseLaunchScreen()
                }
            }
        }, "LilacBootThread").start()
    }

    /** Lets the system launch screen go (it is checked every frame): into the page, or onto the overlay with its message. */
    private fun releaseLaunchScreen() {
        holdLaunchScreen = false
    }

    private fun setupBackHandler() {
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (customView != null) {
                    DebugLog.d(TAG) { "back: leave custom view" }
                    mainWebView.webChromeClient?.onHideCustomView()
                    return
                }
                mainWebView.evaluateJavascript("window.__lilacAndroidBack ? window.__lilacAndroidBack() : false") { res ->
                    DebugLog.d(TAG) { "back: page handled=$res" }
                    if (res == "true") return@evaluateJavascript
                    val now = SystemClock.elapsedRealtime()
                    if (now - lastBackPress < 2000) {
                        finish()
                    } else {
                        lastBackPress = now
                        Toast.makeText(this@MainActivity, "뒤로 버튼을 한 번 더 누르면 종료합니다", Toast.LENGTH_SHORT).show()
                    }
                }
            }
        })
    }

    private fun launchFilePicker(opts: JSONObject): List<String>? {
        val directory = opts.optBoolean("directory", false)
        if (directory && !canWriteAnyFolder()) {
            runOnUiThread { askAllFilesAccess() }
            return null
        }
        val future = CompletableFuture<List<String>?>()
        // A picker asked for while another is open: the earlier ask ends (canceled) instead of waiting out its 5 minutes.
        pendingPickerFuture.getAndSet(future)?.complete(null)
        runOnUiThread {
            try {
                DebugLog.d(TAG) { "file picker open ($opts)" }
                if (directory) openFolderLauncher.launch(null) else openDocumentLauncher.launch(arrayOf("*/*"))
            } catch (e: Exception) {
                Log.w(TAG, "file picker failed to open", e)
                pendingPickerFuture.compareAndSet(future, null)
                future.complete(null)
            }
        }
        return try {
            future.get(300, TimeUnit.SECONDS).also { DebugLog.d(TAG) { "file picker -> $it" } }
        } catch (e: Exception) {
            DebugLog.w(TAG, e) { "file picker gave nothing" }
            pendingPickerFuture.compareAndSet(future, null)
            null
        }
    }

    /** Downloads are written by path, so a folder outside the app's own needs "all files" access. */
    private fun canWriteAnyFolder(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Environment.isExternalStorageManager()
        else ContextCompat.checkSelfPermission(this, Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED

    private fun askAllFilesAccess() {
        Toast.makeText(this, "다른 폴더에 저장하려면 '모든 파일 접근'을 허용한 뒤 다시 눌러 주세요.", Toast.LENGTH_LONG).show()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val intent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName"))
            try { startActivity(intent) } catch (_: Exception) { startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)) }
        } else {
            requestPermissions(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 0)
        }
    }

    /** content://…/tree/primary:Movies/Anime → /storage/emulated/0/Movies/Anime (an SD card: /storage/XXXX-XXXX/…). */
    private fun treePath(uri: Uri): String? {
        if (uri.authority != "com.android.externalstorage.documents") return null
        val id = try { DocumentsContract.getTreeDocumentId(uri) } catch (_: Exception) { return null }
        val volume = id.substringBefore(':')
        val rest = id.substringAfter(':', "")
        val base = if (volume.equals("primary", true)) Environment.getExternalStorageDirectory().absolutePath else "/storage/$volume"
        val dir = if (rest.isEmpty()) File(base) else File(base, rest)
        return dir.takeIf { it.isDirectory }?.absolutePath
    }

    private fun copyPickedUriToCache(uri: Uri): File? {
        var displayName = "picked_${System.currentTimeMillis()}"
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) {
                val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    val name = cursor.getString(idx)
                    if (!name.isNullOrBlank()) displayName = name.replace(Regex("[/\\\\:*?\"<>|]"), "_")
                }
            }
        }
        val dir = if (displayName.endsWith(".gguf", ignoreCase = true)) {
            File(filesDir, "userdata/local-ai/imported").apply { mkdirs() }
        } else {
            File(cacheDir, "picked").apply { mkdirs() }
        }
        val outFile = File(dir, displayName)
        contentResolver.openInputStream(uri)?.use { input ->
            FileOutputStream(outFile).use { output ->
                input.copyTo(output, 262144)
            }
        } ?: return null
        DebugLog.d(TAG) { "picked file copied: $outFile (${outFile.length()} B)" }
        return outFile
    }

    private fun openExternalUrl(url: String) {
        if (url.isBlank()) return
        DebugLog.d(TAG) { "open external: $url" }
        runOnUiThread {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
            } catch (e: Exception) {
                Log.w(TAG, "no app for $url", e)
                Toast.makeText(this, "링크를 열 수 없습니다: $url", Toast.LENGTH_SHORT).show()
            }
        }
    }

    /** elapsedRealtime at onCreate, for the debug log's startup timings. */
    private var createdAt = 0L
    private var isPlayerFullscreen = false
    /** The manga / novel reader is open: no system bars, the screen turns as the device does. */
    private var isReaderOpen = false
    /** The theme's background (applyTheme); in the player's fullscreen the window is black instead. */
    private var themeBackground = DARK_BACKGROUND
    private var isVideoKeepScreenOn = false
    @Volatile
    private var currentBrightnessOverride = WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE

    private fun syncKeepScreenOn() {
        if (isPlayerFullscreen || isVideoKeepScreenOn) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private fun applyKeepScreenOn(enabled: Boolean) {
        DebugLog.d(TAG) { "keep screen on: $enabled" }
        isVideoKeepScreenOn = enabled
        syncKeepScreenOn()
    }

    private fun handleBrightness(value: Float?): Float {
        if (value == null) {
            val current = currentBrightnessOverride
            if (current in 0f..1f) return current
            return try {
                val sys = Settings.System.getInt(contentResolver, Settings.System.SCREEN_BRIGHTNESS, 128)
                (sys / 255f).coerceIn(0.01f, 1f)
            } catch (_: Exception) {
                0.5f
            }
        }
        val target = if (value < 0f) WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE else value.coerceIn(0.01f, 1f)
        currentBrightnessOverride = target
        runOnUiThread {
            val lp = window.attributes
            lp.screenBrightness = target
            window.attributes = lp
        }
        return if (target < 0f) handleBrightness(null) else target
    }

    private fun handleVolume(value: Float?): Float {
        castManager.gestureVolume(value)?.let { return it }
        val audio = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return 0.5f
        val max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        if (value == null || value < 0f) {
            return (audio.getStreamVolume(AudioManager.STREAM_MUSIC).toFloat() / max.toFloat()).coerceIn(0f, 1f)
        }
        val clamped = value.coerceIn(0f, 1f)
        val step = Math.round(clamped * max).coerceIn(0, max)
        try {
            audio.setStreamVolume(AudioManager.STREAM_MUSIC, step, 0)
        } catch (_: Exception) {}
        return clamped
    }

    private fun applyFullscreen(enabled: Boolean) {
        DebugLog.d(TAG) { "fullscreen: $enabled" }
        isPlayerFullscreen = enabled
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        if (enabled) {
            controller.hide(WindowInsetsCompat.Type.systemBars())
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
            requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
        // In fullscreen whatever the video does not cover (the camera cutout's strip included) is black, not the theme's colour.
        paintBackground()
        // The padding follows the fullscreen state at once (the insets listener reads isPlayerFullscreen).
        if (::rootLayout.isInitialized) ViewCompat.requestApplyInsets(rootLayout)
        syncKeepScreenOn()
    }

    private fun applyReader(enabled: Boolean) {
        DebugLog.d(TAG) { "reader: $enabled" }
        isReaderOpen = enabled
        if (isPlayerFullscreen) return
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        if (enabled) {
            controller.hide(WindowInsetsCompat.Type.systemBars())
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
        if (::rootLayout.isInitialized) ViewCompat.requestApplyInsets(rootLayout)
    }

    private fun applyTheme(light: Boolean) {
        DebugLog.d(TAG) { "theme: ${if (light) "light" else "dark"}" }
        val bg = if (light) LIGHT_BACKGROUND else DARK_BACKGROUND
        themeBackground = bg
        window.statusBarColor = bg
        window.navigationBarColor = bg
        // On Android 15 the bar colours above are ignored: what shows behind the bars is the root's own colour.
        paintBackground()
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.isAppearanceLightStatusBars = light
        controller.isAppearanceLightNavigationBars = light
    }

    /** Status bar (and top cutout) height in device px, 0 in the player's fullscreen; the page gets it as CSS px. */
    private var statusBarTopPx = 0

    private fun pushStatusBarInset() {
        if (!::mainWebView.isInitialized) return
        val cssPx = statusBarTopPx / resources.displayMetrics.density
        mainWebView.evaluateJavascript(
            "document.documentElement.style.setProperty('--lilac-status-top','${"%.2f".format(java.util.Locale.US, cssPx)}px')",
            null
        )
    }

    private fun paintBackground() {
        // Only the root's colour: swapping the window's own background while playing redid its surface (flicker, black video).
        val bg = if (isPlayerFullscreen || nativeOverlayActive) Color.BLACK else themeBackground
        if (::rootLayout.isInitialized) rootLayout.setBackgroundColor(bg)
        if (::mainWebView.isInitialized && !nativeOverlayActive) {
            mainWebView.setBackgroundColor(themeBackground)
        }
    }

    private fun applyNativeOverlay(active: Boolean) {
        if (nativeOverlayActive == active) return
        nativeOverlayActive = active
        if (::mainWebView.isInitialized) {
            mainWebView.setBackgroundColor(if (active) Color.TRANSPARENT else themeBackground)
        }
        paintBackground()
    }

    // The Cast SDK's media notification (through CastNotificationActivity) and CastKeepAliveService's (no action) open
    // this activity; DownloadKeepAliveService sends ACTION_OPEN_DOWNLOADS; the launcher and recents send MAIN.
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        DebugLog.d(TAG) { "onNewIntent action=${intent.action}" }
        setIntent(intent)
        val aniListToken = aniListTokenOf(intent)
        if (aniListToken != null) {
            intent.data = null
            deliverAniListToken(aniListToken, 0)
        } else if (intent.action == DownloadKeepAliveService.ACTION_OPEN_DOWNLOADS) {
            openDownloadsTab()
        } else if (intent.action != Intent.ACTION_MAIN) {
            castManager.openFromNotification()
        }
    }

    // 설정 > 커뮤니티 > AniList 로그인: the access token in AniList's OAuth redirect
    // (lilacanime://anilist-callback#access_token=…&token_type=Bearer&expires_in=…), or null for any other intent.
    private fun aniListTokenOf(intent: Intent?): String? {
        val data = intent?.data ?: return null
        if (intent.action != Intent.ACTION_VIEW || data.scheme != "lilacanime" || data.host != "anilist-callback") return null
        val params = data.encodedFragment ?: data.encodedQuery ?: return null
        return params.split('&').firstOrNull { it.startsWith("access_token=") }
            ?.substringAfter('=')
            ?.let { Uri.decode(it) }
            ?.takeIf { it.isNotBlank() }
    }

    // The token to the page (community.js checks it with AniList and keeps it encrypted through main). Tried again each
    // second while the page is still loading, for 20 s.
    private fun deliverAniListToken(token: String, attempt: Int) {
        // A retry whose token was taken meanwhile (or replaced by a newer login) stops.
        if (attempt > 0 && pendingAniListToken != token) return
        pendingAniListToken = token
        runOnUiThread {
            if (!::mainWebView.isInitialized) return@runOnUiThread
            val script = "window.__lilacAniListCallback ? window.__lilacAniListCallback(${JSONObject.quote(token)}) : false"
            mainWebView.evaluateJavascript(script) { result ->
                if (result == "true") {
                    pendingAniListToken = null
                } else if (attempt < 20) {
                    Handler(Looper.getMainLooper()).postDelayed({ deliverAniListToken(token, attempt + 1) }, 1000L)
                }
            }
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        runOnUiThread {
            if (askedNotificationPermission) return@runOnUiThread
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return@runOnUiThread
            askedNotificationPermission = true
            DebugLog.d(TAG) { "asking POST_NOTIFICATIONS" }
            try {
                notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            } catch (e: Exception) {
                Log.w(TAG, "POST_NOTIFICATIONS request failed: ${e.message}")
            }
        }
    }

    private fun openDownloadsTab() {
        DebugLog.d(TAG) { "open downloads tab" }
        runOnUiThread {
            val script = """
                (function() {
                    try {
                        var go = function() {
                            var dlg = document.getElementById('detailDialog');
                            if (dlg && dlg.open) dlg.close();
                            if (typeof switchView === 'function') switchView('library');
                            var tab = document.querySelector('[data-library-tab="downloads"]');
                            if (tab) tab.click();
                        };
                        var pv = document.getElementById('playerView');
                        if (pv && pv.classList.contains('active')) {
                            var back = document.getElementById('playerBack');
                            if (back && back.onclick) Promise.resolve(back.onclick()).then(go, go);
                            else go();
                        } else {
                            go();
                        }
                    } catch (e) {}
                })();
            """.trimIndent()
            mainWebView.evaluateJavascript(script, null)
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val code = event.keyCode
        if (code == KeyEvent.KEYCODE_VOLUME_UP || code == KeyEvent.KEYCODE_VOLUME_DOWN) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                if (castManager.adjustVolume(code == KeyEvent.KEYCODE_VOLUME_UP)) return true
            } else if (castManager.isCasting()) {
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onStart() {
        super.onStart()
        DebugLog.d(TAG) { "onStart" }
    }

    override fun onResume() {
        super.onResume()
        DebugLog.d(TAG) { "onResume" }
        if (::nativePlayer.isInitialized) nativePlayer.onActivityResume()
    }

    override fun onPause() {
        DebugLog.d(TAG) { "onPause" }
        if (::nativePlayer.isInitialized) nativePlayer.onActivityPause()
        super.onPause()
    }

    override fun onStop() {
        DebugLog.d(TAG) { "onStop" }
        super.onStop()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        DebugLog.w(TAG) { "onTrimMemory level=$level" }
    }

    override fun onDestroy() {
        DebugLog.d(TAG) { "onDestroy finishing=$isFinishing changingConfig=$isChangingConfigurations" }
        super.onDestroy()
        // Not created just to be released (it is lazy: made when the page first asks for Cast).
        if (castManagerLazy.isInitialized()) castManager.release()
        if (::nativePlayer.isInitialized) nativePlayer.release()
        if (isFinishing) {
            try { bridgeServer.localAiManager?.stop() } catch (_: Exception) {}
        }
        bridgeServer.detach(bridgeDelegate)
        hiddenWebViews.destroyAll()
    }
}
