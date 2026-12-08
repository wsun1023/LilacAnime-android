package com.lilac.anime.android

import android.util.Log

/** whisper.cpp through libwhisperjni.so (arm64-v8a only; see whisper_jni.cpp). */
object WhisperNative {
    private const val TAG = "LilacWhisperNative"

    val available: Boolean by lazy {
        try {
            System.loadLibrary("whisperjni")
            true
        } catch (t: Throwable) {
            Log.w(TAG, "libwhisperjni.so not available", t)
            false
        }
    }

    @JvmStatic external fun init(model: String): Long
    /** UTF-8 JSON [[t0, t1, "text"], ...] in seconds of the samples, or null when it failed or was aborted. */
    @JvmStatic external fun transcribe(handle: Long, samples: FloatArray, threads: Int): ByteArray?
    @JvmStatic external fun abort(handle: Long)
    @JvmStatic external fun free(handle: Long)
}
