package com.lilac.anime.android

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import org.json.JSONObject
import java.io.File

/**
 * 업데이트 설치 (the Rust backend's update:install): the APK it downloaded and checked is handed to the system
 * installer through a PackageInstaller session, which asks the person to confirm. Without the right to install apps,
 * the settings page for it opens first.
 */
class AppUpdater(private val context: Context) {
    companion object {
        private const val TAG = "AppUpdater"
    }

    fun install(body: JSONObject): JSONObject {
        val file = File(body.optString("path", ""))
        if (!file.isFile) return JSONObject().put("error", "다운로드된 설치 파일이 없습니다.")
        if (Build.VERSION.SDK_INT >= 26 && !context.packageManager.canRequestPackageInstalls()) {
            val settings = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            try { context.startActivity(settings) } catch (e: Exception) { Log.w(TAG, "install settings", e) }
            return JSONObject().put("error", "이 앱의 '알 수 없는 앱 설치'를 허용한 뒤 다시 '지금 설치'를 눌러 주세요.")
        }
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setSize(file.length())
        val id = installer.createSession(params)
        try {
            installer.openSession(id).use { session ->
                session.openWrite("base.apk", 0, file.length()).use { out ->
                    file.inputStream().use { it.copyTo(out) }
                    session.fsync(out)
                }
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
                val intent = Intent(context, UpdateInstallReceiver::class.java).setPackage(context.packageName)
                session.commit(PendingIntent.getBroadcast(context, id, intent, flags).intentSender)
            }
        } catch (e: Exception) {
            Log.w(TAG, "install session", e)
            try { installer.abandonSession(id) } catch (_: Exception) {}
            return JSONObject().put("error", "설치를 시작하지 못했습니다: ${e.message ?: e.javaClass.simpleName}")
        }
        return JSONObject().put("ok", true)
    }
}

/** The installer's answers: its confirm screen is shown; a failure is told in a toast. */
class UpdateInstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm = if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java) else intent.getParcelableExtra(Intent.EXTRA_INTENT)
                confirm?.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)?.let { context.startActivity(it) }
            }
            PackageInstaller.STATUS_SUCCESS -> {}
            PackageInstaller.STATUS_FAILURE_ABORTED -> {}
            else -> {
                val message = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "코드 $status"
                Log.w("AppUpdater", "install failed: $status $message")
                val hint = if (status == PackageInstaller.STATUS_FAILURE_CONFLICT) " (서명이 다른 앱이 설치되어 있습니다)" else ""
                Handler(Looper.getMainLooper()).post { Toast.makeText(context, "업데이트를 설치하지 못했습니다$hint: $message", Toast.LENGTH_LONG).show() }
            }
        }
    }
}
