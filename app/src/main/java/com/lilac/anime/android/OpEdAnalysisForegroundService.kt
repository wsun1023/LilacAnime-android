package com.lilac.anime.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import org.json.JSONObject

/**
 * Keeps offline OP/ED audio fingerprint analysis visible in the notification shade while running.
 */
class OpEdAnalysisForegroundService : Service() {
    companion object {
        private const val TAG = "LilacOpEdSvc"
        private const val CHANNEL_ID = "oped_analysis"
        private const val NOTIFICATION_ID = 7304

        private val stateLock = Any()
        private var active = false
        private var serviceRunning = false
        private var title = "OP/ED 오디오 분석 중"
        private var text = "오디오 지문을 준비하는 중..."

        fun update(context: Context, payload: JSONObject) {
            val appContext = context.applicationContext
            val nowActive = payload.optBoolean("active", false)

            val shouldStart: Boolean
            val shouldNotify: Boolean
            val shouldStop: Boolean
            val notification: Notification?

            synchronized(stateLock) {
                active = nowActive
                if (nowActive) {
                    title = payload.optString("title", "").ifBlank { "OP/ED 오디오 분석 중" }
                    text = payload.optString("text", "").ifBlank { "오디오 지문을 분석하는 중..." }
                    shouldStart = !serviceRunning
                    shouldNotify = serviceRunning
                    shouldStop = false
                    notification = if (shouldNotify) buildNotificationLocked(appContext) else null
                } else {
                    shouldStart = false
                    shouldNotify = false
                    shouldStop = serviceRunning
                    notification = null
                }
            }

            val manager = appContext.getSystemService(NotificationManager::class.java)
            if (nowActive) {
                if (shouldStart) {
                    try {
                        appContext.startForegroundService(Intent(appContext, OpEdAnalysisForegroundService::class.java))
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
            } else if (shouldStop) {
                try {
                    appContext.stopService(Intent(appContext, OpEdAnalysisForegroundService::class.java))
                } catch (e: Exception) {
                    Log.w(TAG, "stopService failed: ${e.message}")
                }
            }
        }

        private fun ensureChannel(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            if (manager.getNotificationChannel(CHANNEL_ID) == null) {
                manager.createNotificationChannel(
                    NotificationChannel(CHANNEL_ID, "OP/ED 오디오 분석", NotificationManager.IMPORTANCE_LOW).apply {
                        setShowBadge(false)
                    }
                )
            }
        }

        private fun buildNotificationLocked(context: Context): Notification {
            ensureChannel(context)
            val openIntent = Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val pending = PendingIntent.getActivity(
                context,
                0,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            return NotificationCompat.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.mipmap.ic_launcher)
                .setContentTitle(title)
                .setContentText(text)
                .setContentIntent(pending)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setSilent(true)
                .setProgress(0, 0, true)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
                .build()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val (stillActive, notification) = synchronized(stateLock) {
            if (!active) {
                serviceRunning = false
                false to null
            } else {
                serviceRunning = true
                true to buildNotificationLocked(applicationContext)
            }
        }
        if (!stillActive || notification == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceCompat.startForeground(
                    this,
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (e: Exception) {
            Log.w(TAG, "startForeground failed: ${e.message}")
            synchronized(stateLock) { serviceRunning = false }
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        synchronized(stateLock) { serviceRunning = false }
        try {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        } catch (_: Exception) {}
        super.onDestroy()
    }
}
