package com.lilac.anime.android

import android.util.Log

object LlamaNative {
    private const val TAG = "LilacLlama"

    @Volatile
    private var loaded = false

    private fun ensureLoaded(): Boolean {
        if (loaded) return true
        return synchronized(this) {
            if (loaded) return true
            try {
                System.loadLibrary("lilacllama")
                loaded = true
                true
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to load liblilacllama.so", t)
                false
            }
        }
    }

    fun isArm64(): Boolean = ensureLoaded() && nativeIsArm64()
    fun hasOpenCL(): Boolean = ensureLoaded() && nativeHasOpenCL()
    fun hasVulkan(): Boolean = ensureLoaded() && nativeHasVulkan()
    fun hasHexagon(): Boolean = ensureLoaded() && nativeHasHexagon()
    /** Samsung's ENN NPU driver (libenn_public_api_*.so), which LiteRT's Samsung dispatch drives. */
    fun hasExynosEnn(): Boolean = ensureLoaded() && nativeHasExynosEnn()
    /** Whether any of these (system) libraries loads in this app. */
    fun canLoadAny(vararg names: String): Boolean = ensureLoaded() && nativeCanLoadAny(arrayOf(*names))

    fun runServer(
        args: Array<String>,
        envKeys: Array<String>,
        envVals: Array<String>,
        logPath: String
    ): Int {
        if (!ensureLoaded()) return -100
        return nativeRunServer(args, envKeys, envVals, logPath)
    }

    fun terminateServer() {
        if (!loaded) return
        try {
            nativeTerminateServer()
        } catch (t: Throwable) {
            Log.w(TAG, "terminateServer error: ${t.message}")
        }
    }

    @JvmStatic
    private external fun nativeIsArm64(): Boolean

    @JvmStatic
    private external fun nativeHasOpenCL(): Boolean

    @JvmStatic
    private external fun nativeHasVulkan(): Boolean

    @JvmStatic
    private external fun nativeHasHexagon(): Boolean

    @JvmStatic
    private external fun nativeHasExynosEnn(): Boolean

    @JvmStatic
    private external fun nativeCanLoadAny(names: Array<String>): Boolean

    @JvmStatic
    private external fun nativeRunServer(
        args: Array<String>,
        envKeys: Array<String>,
        envVals: Array<String>,
        logPath: String
    ): Int

    @JvmStatic
    private external fun nativeTerminateServer()
}
