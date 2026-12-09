package com.lilac.anime.android

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import android.util.Log
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

class LocalAiService : Service() {
    companion object {
        private const val TAG = "LilacLocalAiSvc"
        const val ACTION_START = "com.lilac.anime.android.localai.START"
        const val ACTION_STOP = "com.lilac.anime.android.localai.STOP"
        const val EXTRA_RUN_ID = "run_id"
        const val EXTRA_ARGS = "args"
        const val EXTRA_ENV_KEYS = "env_keys"
        const val EXTRA_ENV_VALS = "env_vals"
        const val EXTRA_LOG_PATH = "log_path"
        const val EXTRA_STATUS_PATH = "status_path"
        /** "llama" (llama-server, .gguf) or "litert" (LiteRtLmServer, .litertlm) */
        const val EXTRA_ENGINE = "engine"
        /** LiteRtLmServer.Config as JSON */
        const val EXTRA_LITERT_CONFIG = "litert_config"
    }

    private val binder = Binder()
    private val started = AtomicBoolean(false)
    @Volatile
    private var activeStatusPath: String = ""
    @Volatile
    private var activeRunId: String = ""
    @Volatile
    private var activeEngine: String = "llama"

    private fun terminateEngine() {
        if (activeEngine == "litert") LiteRtLmServer.terminate() else LlamaNative.terminateServer()
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val action = intent?.action ?: return START_NOT_STICKY
        if (action == ACTION_STOP) {
            Log.i(TAG, "Received ACTION_STOP")
            Thread({
                terminateEngine()
                try { Thread.sleep(250) } catch (_: InterruptedException) {}
                stopSelf()
                Process.killProcess(Process.myPid())
            }, "LilacLlamaStop").start()
            return START_NOT_STICKY
        }

        if (action == ACTION_START) {
            val runId = intent.getStringExtra(EXTRA_RUN_ID) ?: ""
            val args = intent.getStringArrayListExtra(EXTRA_ARGS)?.toTypedArray() ?: arrayOf("llama-server")
            val envKeys = intent.getStringArrayListExtra(EXTRA_ENV_KEYS)?.toTypedArray() ?: emptyArray()
            val envVals = intent.getStringArrayListExtra(EXTRA_ENV_VALS)?.toTypedArray() ?: emptyArray()
            val logPath = intent.getStringExtra(EXTRA_LOG_PATH) ?: ""
            val statusPath = intent.getStringExtra(EXTRA_STATUS_PATH) ?: ""
            val engine = intent.getStringExtra(EXTRA_ENGINE) ?: "llama"
            val litertConfig = intent.getStringExtra(EXTRA_LITERT_CONFIG) ?: "{}"

            if (!started.compareAndSet(false, true)) {
                Log.w(TAG, "Service already started in this process; forcing recycle for clean backend init")
                writeStatus(statusPath, runId, running = false, exited = true, exitCode = -104, error = "Process recycle required")
                stopSelf()
                Process.killProcess(Process.myPid())
                return START_NOT_STICKY
            }

            activeRunId = runId
            activeEngine = engine
            activeStatusPath = statusPath
            writeStatus(statusPath, runId, running = true, exited = false, exitCode = 0, error = "")

            Thread(null, {
                var exitCode = -1
                var errMsg = ""
                try {
                    if (engine == "litert") {
                        // The engine's threads inherit this one's nice value: the screen and the video player go
                        // first (llama-server's get it from LILAC_THREAD_NICE in llama_jni.cpp). Below 10, so they
                        // stay out of the background group (the little cores only).
                        try { Process.setThreadPriority(4) } catch (_: Exception) {}
                        Log.i(TAG, "Starting LiteRT-LM runId=$runId pid=${Process.myPid()}")
                        exitCode = LiteRtLmServer.run(LiteRtLmServer.Config.fromJson(JSONObject(litertConfig)), logPath)
                    } else {
                        Log.i(TAG, "Starting llama-server runId=$runId pid=${Process.myPid()} args=${args.joinToString(" ")}")
                        exitCode = LlamaNative.runServer(args, envKeys, envVals, logPath)
                    }
                } catch (t: Throwable) {
                    Log.e(TAG, "$engine server crashed", t)
                    exitCode = -105
                    errMsg = t.message ?: t.javaClass.simpleName
                } finally {
                    Log.i(TAG, "$engine server exited runId=$runId code=$exitCode")
                    writeStatus(statusPath, runId, running = false, exited = true, exitCode = exitCode, error = errMsg)
                    stopSelf()
                    try { Thread.sleep(150) } catch (_: InterruptedException) {}
                    Process.killProcess(Process.myPid())
                }
            }, if (engine == "litert") "LilacLiteRtLm" else "LilacLlamaServer", 8L * 1024L * 1024L).start()
        }

        return START_NOT_STICKY
    }

    override fun onDestroy() {
        super.onDestroy()
        Thread({
            terminateEngine()
            try { Thread.sleep(200) } catch (_: InterruptedException) {}
            Process.killProcess(Process.myPid())
        }, "LilacLlamaDestroy").start()
    }

    private fun writeStatus(path: String, runId: String, running: Boolean, exited: Boolean, exitCode: Int, error: String) {
        if (path.isBlank()) return
        try {
            val file = File(path)
            file.parentFile?.mkdirs()
            val tmp = File(file.parentFile, "${file.name}.tmp")
            val json = JSONObject()
                .put("runId", runId)
                .put("pid", Process.myPid())
                .put("running", running)
                .put("exited", exited)
                .put("exitCode", exitCode)
                .put("error", error)
                .put("time", System.currentTimeMillis())
            tmp.writeText(json.toString(), Charsets.UTF_8)
            if (!tmp.renameTo(file)) {
                file.writeText(json.toString(), Charsets.UTF_8)
                tmp.delete()
            }
        } catch (e: Exception) {
            Log.w(TAG, "Failed writing status: ${e.message}")
        }
    }
}
