package dev.dioxus.main

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioManager
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat

/**
 * Pure-AOSP foreground service keeping NIP-53 Nests live audio rooms alive
 * while backgrounded on Android (zero Google Play Services dependencies).
 *
 * Uses `FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK` when listening and upgrades to
 * `MEDIA_PLAYBACK | MICROPHONE` when actively publishing (guarded by runtime
 * `RECORD_AUDIO` permission check for Android 14+ compliance).
 */
class NestForegroundService : Service() {
    companion object {
        private const val TAG = "NestForegroundService"
        const val CHANNEL_ID = "nostr_blue_nests"
        private const val NOTIFICATION_ID = 4102

        const val EXTRA_TITLE = "nest_title"
        const val EXTRA_NADDR = "nest_naddr"
        const val EXTRA_PUBLISHING = "nest_publishing"
        const val EXTRA_MUTED = "nest_muted"

        const val ACTION_TOGGLE_MUTE = "dev.dioxus.main.PIP_TOGGLE_MUTE"
        const val ACTION_LEAVE = "dev.dioxus.main.PIP_LEAVE"

        private const val REQ_CONTENT = 4102
        private const val REQ_MUTE = 4103
        private const val REQ_LEAVE = 4104

        fun ensureChannel(context: Context) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                    ?: return
                if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                    val channel = NotificationChannel(
                        CHANNEL_ID,
                        "Live Audio Nests",
                        NotificationManager.IMPORTANCE_LOW,
                    ).apply {
                        description = "Active NIP-53 live audio room session"
                        setShowBadge(false)
                    }
                    nm.createNotificationChannel(channel)
                }
            }
        }
    }

    private var savedAudioMode: Int? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)

        val title = intent?.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "Live Nest Audio"
        val naddr = intent?.getStringExtra(EXTRA_NADDR)?.takeIf { it.isNotBlank() }
        val publishing = intent?.getBooleanExtra(EXTRA_PUBLISHING, false) ?: false
        val muted = intent?.getBooleanExtra(EXTRA_MUTED, true) ?: true

        val targetRoute = if (naddr != null) "/$naddr" else "/nests"
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            this.flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra("nostr_blue_route", targetRoute)
        }
        val contentPi = PendingIntent.getActivity(
            this,
            REQ_CONTENT,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val leavePi = PendingIntent.getBroadcast(
            this,
            REQ_LEAVE,
            Intent(ACTION_LEAVE).setPackage(packageName),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val statusText = when {
            publishing && muted -> "On stage (muted) · Tap to return"
            publishing -> "Speaking live · Tap to return"
            else -> "Listening live · Tap to return"
        }

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle(title)
            .setContentText(statusText)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setOngoing(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setContentIntent(contentPi)

        if (publishing) {
            val mutePi = PendingIntent.getBroadcast(
                this,
                REQ_MUTE,
                Intent(ACTION_TOGGLE_MUTE).setPackage(packageName),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(
                R.drawable.ic_mic_off,
                if (muted) "Unmute" else "Mute",
                mutePi,
            )
        }
        builder.addAction(R.drawable.ic_call_end, "Leave", leavePi)

        updateAudioMode(publishing)

        val notification = builder.build()
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                val hasRecordAudio = ContextCompat.checkSelfPermission(
                    this,
                    Manifest.permission.RECORD_AUDIO,
                ) == PackageManager.PERMISSION_GRANTED
                val fgsType = if (publishing && hasRecordAudio) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK or
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                } else {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                }
                startForeground(NOTIFICATION_ID, notification, fgsType)
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK,
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (e: Exception) {
            Log.w(TAG, "Unable to start Nest foreground service: ${e.message}")
            restoreAudioMode()
            stopSelf()
            return START_NOT_STICKY
        }

        return START_NOT_STICKY
    }

    override fun onDestroy() {
        restoreAudioMode()
        super.onDestroy()
    }

    private fun updateAudioMode(publishing: Boolean) {
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            if (publishing) {
                if (savedAudioMode == null) {
                    savedAudioMode = am.mode
                }
                if (am.mode != AudioManager.MODE_IN_COMMUNICATION) {
                    am.mode = AudioManager.MODE_IN_COMMUNICATION
                }
            } else {
                restoreAudioMode()
            }
        } catch (e: Exception) {
            Log.w(TAG, "AudioManager mode switch failed: ${e.message}")
        }
    }

    private fun restoreAudioMode() {
        try {
            val prev = savedAudioMode ?: return
            savedAudioMode = null
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            am.mode = prev
        } catch (e: Exception) {
            Log.w(TAG, "AudioManager mode restore failed: ${e.message}")
        }
    }
}
