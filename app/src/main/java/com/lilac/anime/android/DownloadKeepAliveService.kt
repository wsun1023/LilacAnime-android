package com.lilac.anime.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import org.json.JSONObject

/**
 * Keeps the app process and network awake while video downloads run in the background, and shows live download
 * progress in the notification shade.
 */
class DownloadKeepAliveService : Service() {
    companion object {
        private const val TAG = "LilacDownloadSvc"
        private const val CHANNEL_PROGRESS = "video_download"
        private const val CHANNEL_DONE = "video_download_done"
        private const val NOTIFICATION_ID = 7302
        private const val DONE_NOTIFICATION_ID = 7303
        const val ACTION_OPEN_DOWNLOADS = "com.lilac.anime.android.action.OPEN_DOWNLOADS"

        private val stateLock = Any()
        private var lastSeq: Long = -1L
        private var active: Boolean = false
        private var serviceRunning: Boolean = false
        private var title: String = "영상 다운로드 중"
        private var text: String = "다운로드 준비 중..."
        private var subText: String = ""
        private var progress: Int = 0
        private var indeterminate: Boolean = true

        fun update(context: Context, payload: JSONObject) {
            val appContext = context.applicationContext
            val seq = payload.optLong("seq", -1L)
            val nowActive = payload.optBoolean("active", false)
            val doneTitle = payload.optString("doneTitle", "")
            val doneText = payload.optString("doneText", "")

            val shouldStart: Boolean
            val shouldNotify: Boolean
            val shouldStop: Boolean
            val notification: Notification?

            DebugLog.d(TAG) { "update seq=$seq active=$nowActive progress=${payload.optInt("progress", -1)} title=${payload.optString("title")}" }
            synchronized(stateLock) {
                if (seq >= 0L && seq < lastSeq) return
                if (seq >= 0L) lastSeq = seq

                active = nowActive
                if (nowActive) {
                    title = payload.optString("title", "").ifBlank { "영상 다운로드 중" }
                    text = payload.optString("text", "").ifBlank { "다운로드 중..." }
                    subText = payload.optString("subText", "")
                    progress = payload.optInt("progress", 0).coerceIn(0, 100)
                    indeterminate = payload.optBoolean("indeterminate", false)
                    shouldStart = !serviceRunning
                    shouldNotify = serviceRunning
                    shouldStop = false
                    notification = if (shouldNotify) buildProgressNotificationLocked(appContext) else null
                } else {
                    shouldStart = false
                    shouldNotify = false
                    shouldStop = serviceRunning
                    notification = null
                }
            }

            val manager = appContext.getSystemService(NotificationManager::class.java)
            if (nowActive) {
                manager?.cancel(DONE_NOTIFICATION_ID)
                if (shouldStart) {
                    try {
                        appContext.startForegroundService(Intent(appContext, DownloadKeepAliveService::class.java))
                    } catch (e: Exception) {
                        Log.w(TAG, "startForegroundService failed: ${e.message}")
                    }
                } else if (shouldNotify && notification != null) {
                    try {
                        manager?.notify(NOTIFICATION_ID, notification)
                    } catch (e: Exception) {
                        Log.w(TAG, "notify failed: ${e.message}")
                    }
                }
            } else {
                if (shouldStop) {
                    try {
                        appContext.stopService(Intent(appContext, DownloadKeepAliveService::class.java))
                    } catch (e: Exception) {
                        Log.w(TAG, "stopService failed: ${e.message}")
                    }
                }
                if (doneTitle.isNotBlank()) {
                    try {
                        manager?.notify(DONE_NOTIFICATION_ID, buildDoneNotification(appContext, doneTitle, doneText))
                    } catch (e: Exception) {
                        Log.w(TAG, "done notify failed: ${e.message}")
                    }
                }
            }
        }

        private fun ensureChannels(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            if (manager.getNotificationChannel(CHANNEL_PROGRESS) == null) {
                manager.createNotificationChannel(
                    NotificationChannel(CHANNEL_PROGRESS, "영상 다운로드", NotificationManager.IMPORTANCE_LOW).apply {
                        setShowBadge(false)
                    }
                )
            }
            if (manager.getNotificationChannel(CHANNEL_DONE) == null) {
                manager.createNotificationChannel(
                    NotificationChannel(CHANNEL_DONE, "영상 다운로드 완료", NotificationManager.IMPORTANCE_DEFAULT).apply {
                        setShowBadge(true)
                    }
                )
            }
        }

        private fun openPendingIntent(context: Context): PendingIntent {
            val intent = Intent(context, MainActivity::class.java).apply {
                action = ACTION_OPEN_DOWNLOADS
                addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            }
            return PendingIntent.getActivity(
                context,
                7302,
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }

        private fun buildProgressNotificationLocked(context: Context): Notification {
            ensureChannels(context)
            val builder = NotificationCompat.Builder(context, CHANNEL_PROGRESS)
                .setSmallIcon(R.mipmap.ic_launcher)
                .setContentTitle(title)
                .setContentText(text)
                .setContentIntent(openPendingIntent(context))
                .setProgress(100, progress, indeterminate)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setSilent(true)
                .setPriority(NotificationCompat.PRIORITY_LOW)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
                .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            if (subText.isNotBlank()) {
                builder.setSubText(subText)
            }
            return builder.build()
        }

        private fun buildDoneNotification(context: Context, doneTitle: String, doneText: String): Notification {
            ensureChannels(context)
            return NotificationCompat.Builder(context, CHANNEL_DONE)
                .setSmallIcon(R.mipmap.ic_launcher)
                .setContentTitle(doneTitle)
                .setContentText(doneText.ifBlank { "다운로드 목록에서 확인할 수 있습니다." })
                .setContentIntent(openPendingIntent(context))
                .setAutoCancel(true)
                .setOngoing(false)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT)
                .build()
        }
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        DebugLog.d(TAG) { "onStartCommand startId=$startId" }
        val (stillActive, notification) = synchronized(stateLock) {
            serviceRunning = true
            active to buildProgressNotificationLocked(this)
        }
        try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                notification,
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0,
            )
        } catch (e: Exception) {
            Log.w(TAG, "startForeground failed: ${e.message}")
            synchronized(stateLock) { serviceRunning = false }
            stopSelf()
            return START_NOT_STICKY
        }
        if (!stillActive) {
            DebugLog.d(TAG) { "no download active any more: stopping" }
            stopSelf()
            return START_NOT_STICKY
        }
        if (wifiLock?.isHeld != true) {
            @Suppress("DEPRECATION")
            wifiLock = (applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager)
                ?.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "LilacDownloadService")
                ?.apply {
                    setReferenceCounted(false)
                    acquire()
                }
        }
        if (wakeLock?.isHeld != true) {
            wakeLock = (getSystemService(Context.POWER_SERVICE) as PowerManager)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LilacAnime:download")
                .apply {
                    setReferenceCounted(false)
                    acquire()
                }
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "Foreground service timeout reached (type=$fgsType); stopping cleanly")
        stopSelf()
    }

    override fun onDestroy() {
        DebugLog.d(TAG) { "onDestroy (wake lock held=${wakeLock?.isHeld}, wifi lock held=${wifiLock?.isHeld})" }
        synchronized(stateLock) {
            serviceRunning = false
        }
        wifiLock?.takeIf { it.isHeld }?.release()
        wifiLock = null
        wakeLock?.takeIf { it.isHeld }?.release()
        wakeLock = null
        super.onDestroy()
    }
}
