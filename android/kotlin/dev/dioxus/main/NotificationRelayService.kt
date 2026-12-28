package dev.dioxus.main

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat

/**
 * Opt-in foreground service (`specialUse`) that keeps Nostr background relay
 * delivery alive on Android while the app is backgrounded.
 */
class NotificationRelayService : Service() {
    private var startupWakeLock: PowerManager.WakeLock? = null

    companion object {
        const val CHANNEL_ID = "nostr_blue_background_relays"
        const val ALERT_CHANNEL_ID = "nostr_blue_alerts"
        private const val FGS_NOTIFICATION_ID = 4401
        private const val STARTUP_WAKE_LOCK_TIMEOUT_MS = 5_000L

        fun ensureChannels(context: Context) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                    val bgChannel = NotificationChannel(
                        CHANNEL_ID,
                        "Background Relay Sync",
                        NotificationManager.IMPORTANCE_MIN
                    ).apply {
                        description = "Keeps encrypted Nostr notifications connected in the background"
                        setShowBadge(false)
                    }
                    nm.createNotificationChannel(bgChannel)
                }
                if (nm.getNotificationChannel(ALERT_CHANNEL_ID) == null) {
                    val alertChannel = NotificationChannel(
                        ALERT_CHANNEL_ID,
                        "Mentions, Messages & Zaps",
                        NotificationManager.IMPORTANCE_DEFAULT
                    ).apply {
                        description = "Alerts for new mentions, replies, direct messages, and zaps"
                    }
                    nm.createNotificationChannel(alertChannel)
                }
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun releaseStartupWakeLock() {
        try {
            startupWakeLock?.let { wl ->
                if (wl.isHeld) {
                    wl.release()
                }
            }
        } catch (_: Exception) {
        } finally {
            startupWakeLock = null
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Acquire a short timed PARTIAL_WAKE_LOCK around foreground promotion so
        // Doze transitions do not starve service startup.
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
            if (pm != null) {
                releaseStartupWakeLock()
                startupWakeLock = pm.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK,
                    "nostrblue:NotificationRelayServiceStart"
                ).apply {
                    setReferenceCounted(false)
                    acquire(STARTUP_WAKE_LOCK_TIMEOUT_MS)
                }
            }
        } catch (e: Exception) {
            Log.w("NotificationRelayService", "WakeLock acquire skipped: ${e.message}")
        }

        try {
            ensureChannels(this)
            val launchIntent = Intent(this, MainActivity::class.java).apply {
                this.flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val pi = PendingIntent.getActivity(
                this,
                0,
                launchIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val notification = NotificationCompat.Builder(this, CHANNEL_ID)
                .setContentTitle("nostr.blue")
                .setContentText("Connected to Nostr relays for notifications")
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setOngoing(true)
                .setSilent(true)
                .setContentIntent(pi)
                .build()

            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    startForeground(
                        FGS_NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                    )
                } else {
                    startForeground(FGS_NOTIFICATION_ID, notification)
                }
            } catch (e: Exception) {
                // Android 12+ throws ForegroundServiceStartNotAllowedException when the OS
                // auto-restarts a sticky service while the app is in the background.
                Log.w("NotificationRelayService", "Unable to start foreground service: ${e.message}")
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        } finally {
            releaseStartupWakeLock()
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // User swiped the app from recents: keep the opt-in sticky service alive
        // if permitted, without scheduling unsolicited background alarms.
        Log.d("NotificationRelayService", "Task removed while opt-in relay service active")
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        releaseStartupWakeLock()
        super.onDestroy()
    }
}
