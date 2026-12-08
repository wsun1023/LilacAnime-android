package com.lilac.anime.android

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.util.Log
import org.json.JSONObject

/**
 * Opens the GitHub release / APK download URL in the system browser so the user can download and
 * install updates without requiring the REQUEST_INSTALL_PACKAGES permission.
 */
class AppUpdater(private val context: Context) {
    companion object {
        private const val TAG = "LilacUpdater"
        private const val FALLBACK_URL = "https://github.com/wsun1023/LilacAnime-android/releases"
    }

    fun install(body: JSONObject): JSONObject {
        val rawUrl = body.optString("url", "").trim()
        val targetUrl = if (isAllowedReleaseUrl(rawUrl)) rawUrl else FALLBACK_URL
        DebugLog.d(TAG) { "open release page $targetUrl (asked: $rawUrl)" }
        return try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(targetUrl))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(intent)
            JSONObject().put("ok", true)
        } catch (e: Exception) {
            Log.w(TAG, "open release url", e)
            JSONObject().put("error", "브라우저를 열지 못했습니다: ${e.message ?: e.javaClass.simpleName}")
        }
    }

    private fun isAllowedReleaseUrl(url: String): Boolean {
        if (!url.startsWith("https://")) return false
        val host = Uri.parse(url).host?.lowercase() ?: return false
        return host == "github.com" || host == "objects.githubusercontent.com"
    }
}
