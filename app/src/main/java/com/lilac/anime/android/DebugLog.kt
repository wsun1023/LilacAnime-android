package com.lilac.anime.android

import android.util.Log

/**
 * Logcat output for debug builds only. The message is a lambda, so a release build neither builds the string nor
 * logs anything (BuildConfig.DEBUG is a constant and R8 drops the calls).
 *
 * Every tag starts with "Lilac", so `adb logcat -s` or a "Lilac" filter catches them all.
 */
object DebugLog {
    inline fun d(tag: String, message: () -> String) {
        if (BuildConfig.DEBUG) Log.d(tag, message())
    }

    inline fun i(tag: String, message: () -> String) {
        if (BuildConfig.DEBUG) Log.i(tag, message())
    }

    inline fun w(tag: String, error: Throwable? = null, message: () -> String) {
        if (BuildConfig.DEBUG) Log.w(tag, message(), error)
    }
}
