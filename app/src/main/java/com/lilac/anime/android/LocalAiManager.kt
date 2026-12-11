package com.lilac.anime.android

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Build
import android.os.IBinder
import android.os.Process
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.RandomAccessFile
import java.util.UUID

class LocalAiManager(private val appContext: Context) {
    companion object {
        private const val TAG = "LilacLocalAi"
        private val MEDIATEK_SOC = Regex("""(?i)mt\d{4}.*""")
        private val QUALCOMM_CODE = Regex("""(?i)\b((?:SM|QCS|SDM)\d{3,4})""")
        private val EXYNOS_CODE = Regex("""(?i)(?:s5e|exynos|\be)(\d{4})""")
        private val MEDIATEK_CODE = Regex("""(?i)\b(MT\d{4})""")
        private val TENSOR_CODE = Regex("""(?i)\b(G\d)\b""")
        // Google Tensor (Pixel): SOC_MANUFACTURER "Google", SOC_MODEL "Tensor G5"; the older ones by their codenames.
        private val TENSOR_CODENAMES = mapOf("gs101" to "G1", "gs201" to "G2", "zuma" to "G3", "zumapro" to "G4", "laguna" to "G5")
    }

    private val lock = Any()
    private val workDir = File(appContext.cacheDir, "localai").apply { mkdirs() }
    @Volatile
    private var currentRunId: String = ""
    private var currentLogFile: File? = null
    private var currentStatusFile: File? = null
    private var boundConnection: ServiceConnection? = null
    @Volatile
    private var remoteBinder: IBinder? = null
    @Volatile
    private var serviceConnected = false
    @Volatile
    private var serviceDied = false
    @Volatile
    private var lastKnownPid = 0

    @Volatile
    var hexagonDirPath: String = ""
    @Volatile
    var openclCacheDirPath: String = ""
    @Volatile
    var litertCacheDirPath: String = ""

    fun probe(): JSONObject {
        val arm64 = LlamaNative.isArm64()
        val libDir = appContext.applicationInfo.nativeLibraryDir ?: ""
        val serverLibExists = libDir.isNotEmpty() && File(libDir, "libllama-server-impl.so").exists()
        val vulkanLibExists = libDir.isNotEmpty() && File(libDir, "libggml-vulkan.so").exists()
        val hasHexagonLib = arm64 && LlamaNative.hasHexagon()
        val hasOpenClLib = arm64 && LlamaNative.hasOpenCL()
        val hasVulkanFeature = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
            appContext.packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_LEVEL)
        val hasVulkan = arm64 && vulkanLibExists && hasVulkanFeature && LlamaNative.hasVulkan()
        val socManufacturer = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MANUFACTURER else Build.HARDWARE
        val socModel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MODEL else Build.BOARD
        val socTokens = listOf(socManufacturer, socModel, Build.HARDWARE, Build.BOARD)
        val isSnapdragon = socTokens.any {
            it.contains("qcom", ignoreCase = true) ||
                it.contains("qualcomm", ignoreCase = true) ||
                it.contains("snapdragon", ignoreCase = true) ||
                it.startsWith("SM", ignoreCase = true)
        }
        val tensorCodenames = TENSOR_CODENAMES
        val isTensor = !isSnapdragon && (socManufacturer.equals("Google", ignoreCase = true) ||
            socTokens.any { it.contains("tensor", ignoreCase = true) || tensorCodenames.containsKey(it.lowercase()) })
        val isMediatek = !isSnapdragon && !isTensor && socTokens.any {
            it.contains("mediatek", ignoreCase = true) || it.matches(MEDIATEK_SOC)
        }
        val isExynos = !isSnapdragon && !hasHexagonLib && !isTensor && !isMediatek && socTokens.any {
            it.contains("exynos", ignoreCase = true) ||
                it.contains("samsung", ignoreCase = true) ||
                it.startsWith("s5e", ignoreCase = true) ||
                it.startsWith("erd", ignoreCase = true) ||
                it.startsWith("universal", ignoreCase = true)
        }
        val htpFiles = if (hexagonDirPath.isNotEmpty()) {
            File(hexagonDirPath).listFiles()?.filter { it.name.startsWith("libggml-htp-") }?.size ?: 0
        } else 0
        val adrenoOpenCl = hasOpenClLib && (isSnapdragon || hasHexagonLib)
        // LiteRT-LM: the engine's classes are in the APK (loaded without running them: the engine only ever runs in
        // :localai), and each vendor's NPU dispatch where the app carries one.
        val litert = arm64 && try {
            Class.forName("com.google.ai.edge.litertlm.Engine", false, javaClass.classLoader); true
        } catch (_: Throwable) { false }
        val qualcommDispatch = libDir.isNotEmpty() && File(libDir, "libLiteRtDispatch_Qualcomm.so").exists()
        val samsungDispatch = libDir.isNotEmpty() && File(libDir, "libLiteRtDispatch_Samsung.so").exists()
        val exynosEnn = arm64 && isExynos && LlamaNative.hasExynosEnn()
        // Build.SOC_MODEL: "SM8750" on Snapdragon, "s5e9955" on Exynos (Build.HARDWARE / BOARD on older Android).
        val socCode = { pattern: Regex -> socTokens.firstNotNullOfOrNull { pattern.find(it)?.groupValues?.last()?.uppercase() } ?: "" }
        val qualcommSoc = if (isSnapdragon || hasHexagonLib) socCode(QUALCOMM_CODE) else ""
        val exynosSoc = if (isExynos) socCode(EXYNOS_CODE).let { if (it.isEmpty()) "" else "E$it" } else ""
        // MediaTek Dimensity (NeuroPilot) and Google Tensor (Edge TPU): LiteRT's dispatch in the APK, the NPU driver in
        // the phone's system (allowed by the <uses-native-library> the dispatch AARs declare).
        val mediatekSoc = if (isMediatek) socCode(MEDIATEK_CODE) else ""
        val mediatekDispatch = libDir.isNotEmpty() && File(libDir, "libLiteRtDispatch_MediaTek.so").exists()
        val mediatekNeuron = arm64 && isMediatek && LlamaNative.canLoadAny(
            "libneuronusdk_adapter.mtk.so", "libneuronusdk_adapter.9.mtk.so", "libneuron_adapter_mgvi.so")
        val tensorSoc = if (isTensor) {
            socCode(TENSOR_CODE).ifEmpty { socTokens.firstNotNullOfOrNull { tensorCodenames[it.lowercase()] } ?: "" }
        } else ""
        val googleTensorDispatch = libDir.isNotEmpty() && File(libDir, "libLiteRtDispatch_GoogleTensor.so").exists()
        val googleTensorEdgeTpu = arm64 && isTensor && LlamaNative.canLoadAny("libedgetpu_litert.so")

        return JSONObject()
            .put("supported", arm64 && serverLibExists)
            .put("arm64", arm64)
            .put("serverLib", serverLibExists)
            .put("snapdragon", isSnapdragon || hasHexagonLib)
            .put("exynos", isExynos)
            .put("hexagon", hasHexagonLib && htpFiles > 0)
            .put("opencl", adrenoOpenCl)
            .put("vulkan", hasVulkan)
            .put("socManufacturer", socManufacturer)
            .put("socModel", socModel)
            .put("hardware", Build.HARDWARE)
            .put("sdkInt", Build.VERSION.SDK_INT)
            .put("nativeLibDir", libDir)
            .put("hexagonDir", hexagonDirPath)
            .put("openclCacheDir", openclCacheDirPath)
            .put("litert", litert)
            .put("qualcommDispatch", qualcommDispatch)
            .put("qualcommSoc", qualcommSoc)
            .put("samsungDispatch", samsungDispatch)
            .put("exynosEnn", exynosEnn)
            .put("exynosNpu", litert && isExynos && samsungDispatch && exynosEnn)
            .put("exynosSoc", exynosSoc)
            .put("mediatek", isMediatek)
            .put("mediatekSoc", mediatekSoc)
            .put("mediatekDispatch", mediatekDispatch)
            .put("mediatekNeuron", mediatekNeuron)
            .put("mediatekNpu", litert && isMediatek && mediatekDispatch && mediatekNeuron)
            .put("tensor", isTensor)
            .put("tensorSoc", tensorSoc)
            .put("googleTensorDispatch", googleTensorDispatch)
            .put("googleTensorEdgeTpu", googleTensorEdgeTpu)
            .put("googleTensorNpu", litert && isTensor && googleTensorDispatch && googleTensorEdgeTpu)
            .put("litertCacheDir", litertCacheDirPath)
    }

    fun start(body: JSONObject): JSONObject {
        stop()

        val argsArr = body.optJSONArray("args") ?: JSONArray()
        val argsList = ArrayList<String>(argsArr.length() + 1)
        argsList.add("llama-server")
        for (i in 0 until argsArr.length()) {
            argsList.add(argsArr.optString(i, ""))
        }

        val envObj = body.optJSONObject("env") ?: JSONObject()
        val envKeys = ArrayList<String>()
        val envVals = ArrayList<String>()
        val keys = envObj.keys()
        while (keys.hasNext()) {
            val k = keys.next()
            envKeys.add(k)
            envVals.add(envObj.optString(k, ""))
        }

        val engine = body.optString("engine", "llama").ifBlank { "llama" }
        val litertConfig = (body.optJSONObject("litert") ?: JSONObject()).apply {
            if (optString("cacheDir").isBlank() && litertCacheDirPath.isNotBlank()) put("cacheDir", litertCacheDirPath)
            if (optString("nativeLibDir").isBlank()) put("nativeLibDir", appContext.applicationInfo.nativeLibraryDir ?: "")
        }

        val runId = UUID.randomUUID().toString().replace("-", "").take(12)
        workDir.mkdirs()
        // Clean old run logs
        workDir.listFiles()?.forEach { f ->
            if (f.name.startsWith("run_") && System.currentTimeMillis() - f.lastModified() > 60_000) {
                f.delete()
            }
        }
        val logFile = File(workDir, "run_$runId.log").apply { writeText("") }
        val statusFile = File(workDir, "run_$runId.status.json")
        if (statusFile.exists()) statusFile.delete()

        DebugLog.i(TAG) { if (engine == "litert") "start run $runId: litert $litertConfig" else "start run $runId: ${argsList.joinToString(" ")} env=$envKeys" }
        synchronized(lock) {
            currentRunId = runId
            currentLogFile = logFile
            currentStatusFile = statusFile
            remoteBinder = null
            serviceConnected = false
            serviceDied = false
            lastKnownPid = 0
        }

        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
                if (currentRunId == runId) {
                    remoteBinder = service
                    serviceConnected = true
                }
            }

            override fun onServiceDisconnected(name: ComponentName?) {
                if (currentRunId == runId) {
                    Log.w(TAG, "LocalAiService disconnected unexpectedly (runId=$runId)")
                    remoteBinder = null
                    serviceDied = true
                }
            }

            override fun onBindingDied(name: ComponentName?) {
                if (currentRunId == runId) {
                    Log.w(TAG, "LocalAiService binding died (runId=$runId)")
                    remoteBinder = null
                    serviceDied = true
                }
            }
        }

        val startIntent = Intent(appContext, LocalAiService::class.java).apply {
            action = LocalAiService.ACTION_START
            putExtra(LocalAiService.EXTRA_RUN_ID, runId)
            putStringArrayListExtra(LocalAiService.EXTRA_ARGS, argsList)
            putStringArrayListExtra(LocalAiService.EXTRA_ENV_KEYS, envKeys)
            putStringArrayListExtra(LocalAiService.EXTRA_ENV_VALS, envVals)
            putExtra(LocalAiService.EXTRA_LOG_PATH, logFile.absolutePath)
            putExtra(LocalAiService.EXTRA_STATUS_PATH, statusFile.absolutePath)
            putExtra(LocalAiService.EXTRA_ENGINE, engine)
            putExtra(LocalAiService.EXTRA_LITERT_CONFIG, litertConfig.toString())
        }

        synchronized(lock) {
            boundConnection = conn
        }

        try {
            appContext.bindService(Intent(appContext, LocalAiService::class.java), conn, Context.BIND_AUTO_CREATE)
            appContext.startService(startIntent)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to start LocalAiService", e)
            stop()
            return JSONObject().put("ok", false).put("error", e.message ?: "Failed to start LocalAiService")
        }

        return JSONObject().put("ok", true).put("runId", runId)
    }

    /**
     * Why the :localai process [pid] went away, from Android's own record (Android 11+): "low_memory" (lmkd or the
     * system reclaimed it), "killed" (SIGKILL with no reason given, often memory as well), "crash" (a native abort or
     * signal such as SIGABRT from GGML_ABORT or SIGSEGV in a GPU driver) or "" when unknown.
     */
    private fun exitReasonOf(pid: Int): String {
        if (pid <= 0 || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return ""
        return try {
            val am = appContext.getSystemService(ActivityManager::class.java) ?: return ""
            val info = am.getHistoricalProcessExitReasons(appContext.packageName, pid, 1).firstOrNull() ?: return ""
            when (info.reason) {
                ApplicationExitInfo.REASON_LOW_MEMORY -> "low_memory"
                ApplicationExitInfo.REASON_CRASH, ApplicationExitInfo.REASON_CRASH_NATIVE -> "crash"
                ApplicationExitInfo.REASON_SIGNALED -> if (info.status == 9) "killed" else "crash"
                else -> ""
            }
        } catch (_: Exception) {
            ""
        }
    }

    fun status(body: JSONObject): JSONObject {
        val reqRunId = body.optString("runId", "")
        // logTail > 0: the last logTail bytes of the log instead of the chunk at logOffset (for a crash's last lines).
        val logTail = body.optLong("logTail", 0L).coerceAtLeast(0L)
        val reqOffset = body.optLong("logOffset", 0L).coerceAtLeast(0L)

        val logFile: File?
        val statusFile: File?
        val activeId: String
        synchronized(lock) {
            activeId = currentRunId
            logFile = currentLogFile
            statusFile = currentStatusFile
        }

        if (reqRunId.isNotEmpty() && reqRunId != activeId) {
            return JSONObject()
                .put("ok", true)
                .put("running", false)
                .put("exited", true)
                .put("exitCode", -1)
                .put("logChunk", "")
                .put("logOffset", reqOffset)
        }

        var logChunk = ""
        var nextOffset = reqOffset
        if (logFile != null && logFile.exists()) {
            try {
                val len = logFile.length()
                val from = if (logTail > 0) (len - logTail.coerceAtMost(65536L)).coerceAtLeast(0L) else reqOffset
                if (len > from) {
                    val toRead = (len - from).coerceAtMost(65536L).toInt()
                    val buf = ByteArray(toRead)
                    RandomAccessFile(logFile, "r").use { raf ->
                        raf.seek(from)
                        val r = raf.read(buf)
                        if (r > 0) {
                            logChunk = String(buf, 0, r, Charsets.UTF_8)
                            nextOffset = from + r
                        }
                    }
                }
            } catch (_: Exception) {}
        }

        var running = true
        var exited = false
        var exitCode = 0
        var error = ""
        var pid = lastKnownPid

        if (statusFile != null && statusFile.exists()) {
            try {
                val st = JSONObject(statusFile.readText(Charsets.UTF_8))
                pid = st.optInt("pid", pid)
                if (pid > 0) lastKnownPid = pid
                running = st.optBoolean("running", true)
                exited = st.optBoolean("exited", false)
                exitCode = st.optInt("exitCode", 0)
                error = st.optString("error", "")
            } catch (_: Exception) {}
        }

        val binderDead = serviceConnected && (remoteBinder?.isBinderAlive == false)
        val died = !exited && (serviceDied || binderDead)
        // A process that died without writing its status either crashed (GGML_ABORT, a GPU driver fault) or was
        // killed for memory: only the second is killedBySystem, so a crash is not reported as "out of memory".
        val exitReason = if (died) exitReasonOf(pid) else ""
        val crashed = died && exitReason == "crash"
        val killedBySystem = died && !crashed
        if (died) {
            running = false
            exited = true
            exitCode = if (crashed) -6 else -9
            if (error.isEmpty()) {
                error = when (exitReason) {
                    "crash" -> "native crash"
                    "low_memory" -> "killed by Android for low memory"
                    else -> "Process terminated by Android system (possible OOM or crash)"
                }
            }
        }

        return JSONObject()
            .put("ok", true)
            .put("runId", activeId)
            .put("pid", pid)
            .put("running", running)
            .put("exited", exited)
            .put("exitCode", exitCode)
            .put("killedBySystem", killedBySystem)
            .put("crashed", crashed)
            .put("exitReason", exitReason)
            .put("error", error)
            .put("logChunk", logChunk)
            .put("logOffset", nextOffset)
    }

    private fun findLocalAiPids(): List<Int> {
        val targetName = "${appContext.packageName}:localai"
        val myPid = Process.myPid()
        return try {
            val am = appContext.getSystemService(ActivityManager::class.java) ?: return emptyList()
            am.runningAppProcesses
                ?.filter { it.processName == targetName && it.pid > 0 && it.pid != myPid }
                ?.map { it.pid }
                ?: emptyList()
        } catch (_: Exception) {
            emptyList()
        }
    }

    fun stop(): JSONObject {
        DebugLog.d(TAG) { "stop (run=$currentRunId)" }
        val conn: ServiceConnection?
        val binder: IBinder?
        val statusFile: File?
        var pid: Int
        val wasAlive: Boolean
        synchronized(lock) {
            conn = boundConnection
            boundConnection = null
            binder = remoteBinder
            remoteBinder = null
            statusFile = currentStatusFile
            pid = lastKnownPid
            wasAlive = (binder?.isBinderAlive == true) || (currentRunId.isNotEmpty() && !serviceDied)
            currentRunId = ""
            serviceConnected = false
            serviceDied = false
            lastKnownPid = 0
        }

        if (pid <= 0 && statusFile != null && statusFile.exists()) {
            try {
                pid = JSONObject(statusFile.readText(Charsets.UTF_8)).optInt("pid", 0)
            } catch (_: Exception) {}
        }

        val livePids = LinkedHashSet<Int>()
        if (pid > 0 && pid != Process.myPid()) livePids.add(pid)
        livePids.addAll(findLocalAiPids())

        val stillRunning = (wasAlive && (binder == null || binder.isBinderAlive)) || livePids.isNotEmpty()
        if (stillRunning) {
            try {
                val stopIntent = Intent(appContext, LocalAiService::class.java).apply {
                    action = LocalAiService.ACTION_STOP
                }
                appContext.startService(stopIntent)
            } catch (_: Exception) {}

            // Wait briefly for graceful shutdown, then force-kill every same-UID :localai process.
            val deadline = System.currentTimeMillis() + 450
            while (System.currentTimeMillis() < deadline && ((binder?.isBinderAlive == true) || findLocalAiPids().isNotEmpty())) {
                try { Thread.sleep(40) } catch (_: InterruptedException) { break }
            }
            livePids.addAll(findLocalAiPids())
            for (targetPid in livePids) {
                if (targetPid > 0 && targetPid != Process.myPid()) {
                    try {
                        Process.killProcess(targetPid)
                    } catch (_: Exception) {}
                }
            }
            val killWait = System.currentTimeMillis() + 350
            while (System.currentTimeMillis() < killWait && ((binder?.isBinderAlive == true) || findLocalAiPids().isNotEmpty())) {
                try { Thread.sleep(30) } catch (_: InterruptedException) { break }
            }
        }

        if (conn != null) {
            try {
                appContext.unbindService(conn)
            } catch (_: Exception) {}
        }

        try {
            appContext.stopService(Intent(appContext, LocalAiService::class.java))
        } catch (_: Exception) {}

        return JSONObject().put("ok", true)
    }
}
