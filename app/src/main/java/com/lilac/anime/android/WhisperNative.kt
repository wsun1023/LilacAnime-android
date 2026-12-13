package com.lilac.anime.android

import android.util.Log

/** whisper.cpp through libwhisperjni.so, which loads libwhisperimpl.so on llama's ggml (arm64-v8a only; see whisper_jni.cpp). */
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

    /** device: "cpu" or a ggml device name ("HTP0", "GPUOpenCL", "Vulkan0"); env: set before whisper.cpp is first loaded. 0 when it failed. */
    @JvmStatic external fun init(model: String, device: String, envKeys: Array<String>, envValues: Array<String>): Long
    /** UTF-8 JSON [[t0, t1, "text"], ...] in seconds of the samples, or null when it failed or was aborted. */
    @JvmStatic external fun transcribe(handle: Long, samples: FloatArray, threads: Int): ByteArray?
    @JvmStatic external fun abort(handle: Long)
    @JvmStatic external fun free(handle: Long)

    /** Silero VAD (GGML via whisper.cpp): 0 on failure. */
    @JvmStatic external fun vadInit(model: String, threads: Int): Long
    /** Runs streaming Silero VAD on 16 kHz mono PCM samples (multiple of 512), returning per-32ms speech probabilities. */
    @JvmStatic external fun vadProcess(handle: Long, samples: FloatArray, count: Int): FloatArray?
    @JvmStatic external fun vadFree(handle: Long)
}
