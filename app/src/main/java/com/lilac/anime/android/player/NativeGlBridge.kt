package com.lilac.anime.android.player

import android.util.Log
import android.view.Surface

object NativeGlBridge {
    private const val TAG = "LilacGlBridge"

    @Volatile
    private var loadAttempted = false

    @Volatile
    var loaded: Boolean = false
        private set

    fun ensureLoaded(): Boolean {
        if (loadAttempted) return loaded
        synchronized(this) {
            if (loadAttempted) return loaded
            loadAttempted = true
            loaded = try {
                System.loadLibrary("lilacglplayer")
                true
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to load liblilacglplayer.so", t)
                false
            }
            return loaded
        }
    }

    @JvmStatic external fun nativeCreate(): Long
    @JvmStatic external fun nativeGetOesTextureId(handle: Long): Int
    @JvmStatic external fun nativeProbeJson(handle: Long): String
    @JvmStatic external fun nativeSetSurface(handle: Long, surface: Surface?, width: Int, height: Int): Boolean
    @JvmStatic external fun nativeResize(handle: Long, width: Int, height: Int)
    @JvmStatic external fun nativeSetVideoInfo(handle: Long, videoWidth: Int, videoHeight: Int, aspectMode: Int)
    @JvmStatic external fun nativeSetOptions(handle: Long, targetFps: Int, dedup: Boolean, upscaleMode: Int, maskLevel: Int, useVulkan: Boolean)
    @JvmStatic external fun nativeSetAiOptions(handle: Long, mode: Int, inW: Int, inH: Int, gsr: Boolean)
    @JvmStatic external fun nativeAiPollJob(handle: Long, inBuf: java.nio.ByteBuffer): Long
    @JvmStatic external fun nativeAiSubmitResult(handle: Long, jobId: Long, outBuf: java.nio.ByteBuffer?)
    @JvmStatic external fun nativeSetCleanupConfig(
        handle: Long,
        wmMode: Int,
        eraseEnabled: Boolean,
        preview: Boolean,
        wmRects: FloatArray,
        wmRectCount: Int,
        eraseRects: FloatArray,
        eraseRectCount: Int
    )
    @JvmStatic external fun nativeSetCleanupMask(
        handle: Long,
        width: Int,
        height: Int,
        originX: Float,
        originY: Float,
        extentX: Float,
        extentY: Float,
        rgba: ByteArray?
    )
    @JvmStatic external fun nativeResetPipeline(handle: Long)
    @JvmStatic external fun nativeOnVideoFrame(
        handle: Long, stMatrix: FloatArray, mediaTimeSec: Double, nowNs: Long, playbackRate: Float
    ): Boolean
    @JvmStatic external fun nativeOnVsync(
        handle: Long, frameTimeNs: Long, playbackRate: Float, playing: Boolean, forceDraw: Boolean
    ): Boolean
    @JvmStatic external fun nativeRenderPassthrough(handle: Long, stMatrix: FloatArray, presentationTimeNs: Long): Boolean
    @JvmStatic external fun nativeConsumeStatsJson(handle: Long): String
    @JvmStatic external fun nativeDestroy(handle: Long)
    @JvmStatic external fun nativeNcnnRifeCreate(paramPath: String, binPath: String): Long
    @JvmStatic external fun nativeNcnnRifeRun(
        rifeHandle: Long, inBuf: java.nio.ByteBuffer, outBuf: java.nio.ByteBuffer, width: Int, height: Int
    ): Boolean
    @JvmStatic external fun nativeNcnnRifeDestroy(rifeHandle: Long)
}
