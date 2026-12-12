package com.lilac.anime.android.player

import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import java.io.File
import java.nio.ByteBuffer

class AiInterpEngine {
    companion object {
        private const val TAG = "LilacAiInterp"
    }

    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    private var rifeHandle: Long = 0L
    private var loadedBinPath: String = ""

    @Volatile var ready: Boolean = false
        private set
    @Volatile var loading: Boolean = false
        private set
    @Volatile var backend: String = "off" // "off" | "loading" | "vulkan" | "error"
        private set
    @Volatile var lastError: String = ""
        private set
    @Volatile var avgInferMs: Double = 0.0
        private set
    @Volatile var framesDone: Int = 0
        private set

    private fun ensureThread(): Handler {
        handler?.let { return it }
        val t = HandlerThread("LilacAiInterp").apply { start() }
        val h = Handler(t.looper)
        thread = t
        handler = h
        return h
    }

    fun post(task: () -> Unit) {
        ensureThread().post(task)
    }

    fun loadAsync(
        paramFile: File,
        binFile: File,
        onResult: (ok: Boolean, backendName: String, message: String) -> Unit
    ) {
        if (ready && loadedBinPath == binFile.absolutePath && rifeHandle != 0L) {
            onResult(true, backend, "")
            return
        }
        loading = true
        backend = "loading"
        lastError = ""
        post {
            closeInternal()
            if (!NativeGlBridge.ensureLoaded()) {
                backend = "error"
                lastError = "네이티브 라이브러리 로드 실패"
                ready = false
                loading = false
                onResult(false, "error", lastError)
                return@post
            }
            val handle = NativeGlBridge.nativeNcnnRifeCreate(paramFile.absolutePath, binFile.absolutePath)
            if (handle != 0L) {
                rifeHandle = handle
                loadedBinPath = binFile.absolutePath
                avgInferMs = 0.0
                framesDone = 0
                backend = "vulkan"
                ready = true
                loading = false
                onResult(true, "vulkan", "")
            } else {
                Log.e(TAG, "NCNN Vulkan RIFE init failed")
                backend = "error"
                lastError = "NCNN Vulkan 초기화 실패"
                ready = false
                loading = false
                onResult(false, "error", lastError)
            }
        }
    }

    /** Runs synchronously on the AI worker thread. */
    fun runOnWorker(inBuf: ByteBuffer, outBuf: ByteBuffer, width: Int, height: Int): Boolean {
        val h = rifeHandle
        if (!ready || h == 0L) return false
        val t0 = SystemClock.elapsedRealtimeNanos()
        val ok = NativeGlBridge.nativeNcnnRifeRun(h, inBuf, outBuf, width, height)
        if (ok) {
            val ms = (SystemClock.elapsedRealtimeNanos() - t0) * 1e-6
            avgInferMs = if (avgInferMs <= 0.0) ms else (avgInferMs * 0.8 + ms * 0.2)
            framesDone++
        }
        return ok
    }

    fun unloadAsync() {
        ready = false
        loading = false
        backend = "off"
        loadedBinPath = ""
        handler?.post { closeInternal() }
    }

    fun release() {
        ready = false
        loading = false
        backend = "off"
        loadedBinPath = ""
        val h = handler
        val t = thread
        handler = null
        thread = null
        if (h != null && t != null) {
            h.post {
                closeInternal()
                t.quitSafely()
            }
        }
    }

    private fun closeInternal() {
        if (rifeHandle != 0L) {
            NativeGlBridge.nativeNcnnRifeDestroy(rifeHandle)
            rifeHandle = 0L
        }
    }
}
