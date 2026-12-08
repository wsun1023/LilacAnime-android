package com.lilac.anime.android

import android.util.Log
import org.json.JSONObject

// The Rust backend (rust/, built into liblilac_rust.so by Gradle): serves the app page and answers all IPC channels
// (see rust/src/lib.rs).
object RustNative {
    private const val TAG = "LilacRustNative"

    @Volatile
    private var loaded = false

    private fun ensureLoaded(): Boolean {
        if (loaded) return true
        return synchronized(this) {
            if (loaded) return true
            try {
                System.loadLibrary("lilac_rust")
                loaded = true
                DebugLog.d(TAG) { "liblilac_rust loaded: ${runCatching { nativeVersion() }.getOrNull()}" }
                true
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to load liblilac_rust.so", t)
                false
            }
        }
    }

    fun version(): String? = if (ensureLoaded()) nativeVersion() else null

    /** The server Rust started. */
    data class Server(val port: Int)

    /**
     * Starts the app server (once; later calls give the same one). It tells the bridge (/ready) when the page can be
     * loaded. Null when the library cannot be loaded or the server cannot start.
     */
    fun startServer(config: JSONObject): Server? {
        if (!ensureLoaded()) return null
        return try {
            val answer = JSONObject(nativeStartServer(config.toString()))
            val port = answer.optInt("port", 0)
            if (port > 0) {
                DebugLog.i(TAG) { "rust server on port $port" }
                Server(port)
            } else {
                Log.e(TAG, "Rust server failed: ${answer.optString("error")}")
                null
            }
        } catch (t: Throwable) {
            Log.e(TAG, "Rust server failed", t)
            null
        }
    }

    private external fun nativeVersion(): String
    private external fun nativeStartServer(config: String): String
}
