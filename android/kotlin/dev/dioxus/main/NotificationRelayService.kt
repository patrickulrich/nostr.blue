package dev.dioxus.main

import android.app.ActivityManager
import android.app.AlarmManager
import android.app.ForegroundServiceStartNotAllowedException
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput

/**
 * Opt-in foreground service (`specialUse`) that keeps Nostr background relay
 * delivery alive on Android while the app is backgrounded, paired with:
 * - Granular `NotificationChannel`s (background relays, DMs, Marmot, calls,
 *   replies, zaps, social, system)
 * - Notification-shade inline quick-reply (`RemoteInput`) and "Mark Read"
 *   actions that honor [BiometricLockHelper.isLockedForNotificationRedaction]
 * - Periodic WorkManager catch-up ([NotificationCatchUpWorker])
 * - Non-wakeup `AlarmManager.ELAPSED_REALTIME` watchdog
 * - `ConnectivityManager.NetworkCallback` reconnect trigger
 *
 * Pure AOSP / AndroidX — zero Google Play Services dependencies.
 */
class NotificationRelayService : Service() {
    private var startupWakeLock: PowerManager.WakeLock? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var seenInitialNetwork: Boolean = false

    companion object {
        private const val TAG = "NotificationRelayService"

        const val CHANNEL_ID = "nostr_blue_background_relays"
        const val ALERT_CHANNEL_ID = "nostr_blue_alerts"
        const val CHANNEL_DMS = "nostr_blue_dms"
        const val CHANNEL_MARMOT = "nostr_blue_marmot"
        const val CHANNEL_CALLS = "nostr_blue_calls"
        const val CHANNEL_REPLIES = "nostr_blue_replies"
        const val CHANNEL_ZAPS = "nostr_blue_zaps"
        const val CHANNEL_SOCIAL = "nostr_blue_social"
        const val CHANNEL_SYSTEM = "nostr_blue_system"

        const val ACTION_STOP = "dev.dioxus.main.ACTION_STOP_NOTIFICATION_RELAY"

        private const val PREFS_NAME = "nostr_blue_bg_notifications"
        private const val KEY_BG_RELAY_ENABLED = "bg_relay_enabled"
        private const val FGS_NOTIFICATION_ID = 4401
        private const val WATCHDOG_REQUEST_CODE = 4402
        private const val STARTUP_WAKE_LOCK_TIMEOUT_MS = 5_000L
        private const val WATCHDOG_INTERVAL_MS = 20L * 60L * 1000L
        private const val REDACTED_DM_PREVIEW = "New encrypted message"

        @Volatile
        private var isForeground: Boolean = false

        @JvmStatic
        fun isRunningForeground(): Boolean = isForeground

        /**
         * Safely start [NotificationRelayService], guarding repeated
         * `startForegroundService()` calls with [isForeground], taking the
         * `startService()` fast path when the app process is already in
         * `IMPORTANCE_FOREGROUND`, and catching API 31+
         * [ForegroundServiceStartNotAllowedException] with a WorkManager fallback.
         */
        @JvmStatic
        fun startServiceSafe(context: Context): Boolean {
            if (isForeground) {
                return true
            }
            val appCtx = context.applicationContext
            val intent = Intent(appCtx, NotificationRelayService::class.java)
            val inForeground = try {
                val procInfo = ActivityManager.RunningAppProcessInfo()
                ActivityManager.getMyMemoryState(procInfo)
                procInfo.importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
            } catch (_: Throwable) {
                false
            }
            if (inForeground || Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
                try {
                    appCtx.startService(intent)
                    return true
                } catch (e: IllegalStateException) {
                    Log.d(TAG, "Foreground startService fast path fell back to FGS: ${e.message}")
                } catch (e: Exception) {
                    Log.w(TAG, "startService failed: ${e.message}")
                    return false
                }
            }
            return try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    appCtx.startForegroundService(intent)
                } else {
                    appCtx.startService(intent)
                }
                true
            } catch (e: Exception) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                    e is ForegroundServiceStartNotAllowedException
                ) {
                    Log.w(
                        TAG,
                        "ForegroundServiceStartNotAllowedException; falling back to WorkManager catch-up: ${e.message}",
                    )
                    NotificationCatchUpWorker.enqueueImmediate(appCtx, "fgs_not_allowed")
                } else {
                    Log.w(TAG, "startForegroundService failed: ${e.message}")
                }
                false
            }
        }

        @JvmStatic
        fun isBackgroundSyncEnabled(context: Context): Boolean {
            return try {
                context.applicationContext
                    .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .getBoolean(KEY_BG_RELAY_ENABLED, false)
            } catch (_: Throwable) {
                false
            }
        }

        @JvmStatic
        fun setBackgroundSyncEnabled(context: Context, enabled: Boolean) {
            try {
                context.applicationContext
                    .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .putBoolean(KEY_BG_RELAY_ENABLED, enabled)
                    .apply()
            } catch (e: Throwable) {
                Log.w(TAG, "Failed persisting background sync flag: ${e.message}")
            }
            if (enabled) {
                NotificationCatchUpWorker.schedulePeriodic(context)
                scheduleNonWakeupWatchdog(context)
            } else {
                NotificationCatchUpWorker.cancelPeriodic(context)
                NotificationCatchUpWorker.cancelImmediate(context)
                cancelWatchdog(context)
            }
        }

        /**
         * Ensure all granular Android 8+ notification channels exist.
         * Retains [ALERT_CHANNEL_ID] alongside the split category channels for
         * backward compatibility with existing notification dispatchers.
         */
        @JvmStatic
        fun ensureChannels(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                ?: return

            fun createIfMissing(
                id: String,
                name: String,
                importance: Int,
                desc: String,
                showBadge: Boolean = true,
            ) {
                if (nm.getNotificationChannel(id) == null) {
                    val ch = NotificationChannel(id, name, importance).apply {
                        description = desc
                        setShowBadge(showBadge)
                    }
                    nm.createNotificationChannel(ch)
                }
            }

            createIfMissing(
                CHANNEL_ID,
                "Background Relay Sync",
                NotificationManager.IMPORTANCE_MIN,
                "Keeps encrypted Nostr notifications connected in the background",
                showBadge = false,
            )
            createIfMissing(
                ALERT_CHANNEL_ID,
                "Mentions, Messages & Zaps",
                NotificationManager.IMPORTANCE_DEFAULT,
                "General alerts for mentions, replies, direct messages, and zaps",
            )
            createIfMissing(
                CHANNEL_DMS,
                "Direct Messages",
                NotificationManager.IMPORTANCE_HIGH,
                "NIP-17 and NIP-04 encrypted direct messages",
            )
            createIfMissing(
                CHANNEL_MARMOT,
                "Marmot Encrypted Groups",
                NotificationManager.IMPORTANCE_HIGH,
                "Post-quantum MLS encrypted group chats and invitations",
            )
            createIfMissing(
                CHANNEL_CALLS,
                "Live Audio & Calls",
                NotificationManager.IMPORTANCE_HIGH,
                "Incoming calls and live audio room invites",
            )
            createIfMissing(
                CHANNEL_REPLIES,
                "Replies & Mentions",
                NotificationManager.IMPORTANCE_DEFAULT,
                "Replies, comments, and direct mentions",
            )
            createIfMissing(
                CHANNEL_ZAPS,
                "Zaps & Nutzaps",
                NotificationManager.IMPORTANCE_DEFAULT,
                "Lightning zaps and Cashu nutzap receipts",
            )
            createIfMissing(
                CHANNEL_SOCIAL,
                "Social Activity",
                NotificationManager.IMPORTANCE_LOW,
                "Reactions, reposts, and new followers",
            )
            createIfMissing(
                CHANNEL_SYSTEM,
                "Sync & System Status",
                NotificationManager.IMPORTANCE_LOW,
                "Background sync notices and device status updates",
                showBadge = false,
            )
        }

        /**
         * Post a DM or Marmot group notification with inline quick-reply
         * (`RemoteInput`) and "Mark Read" actions.
         *
         * Privacy lock invariant: when [BiometricLockHelper.isLockedForNotificationRedaction]
         * returns `true`, the sender/preview text is redacted to `"New encrypted message"`
         * and the `RemoteInput` quick-reply action is omitted.
         */
        @JvmStatic
        fun postConversationNotification(
            context: Context,
            notificationId: Int,
            isMarmotGroup: Boolean,
            conversationId: String,
            eventId: String?,
            senderName: String,
            previewText: String,
            deepLinkRoute: String?,
        ) {
            ensureChannels(context)
            val appCtx = context.applicationContext
            val locked = try {
                BiometricLockHelper.isLockedForNotificationRedaction(appCtx)
            } catch (_: Throwable) {
                false
            }

            val channelId = if (isMarmotGroup) CHANNEL_MARMOT else CHANNEL_DMS
            val channelType = if (isMarmotGroup) "marmot" else "dm"
            val genericTitle = if (isMarmotGroup) "Marmot Group" else "Direct Message"
            val displayedTitle = if (locked) {
                genericTitle
            } else {
                senderName.ifBlank { genericTitle }
            }
            val displayedBody = if (locked) REDACTED_DM_PREVIEW else previewText

            val targetRoute = deepLinkRoute?.takeIf { it.isNotBlank() } ?: "/dms"
            val openIntent = MainActivity.createInternalRouteIntent(appCtx, targetRoute)
            val contentPi = PendingIntent.getActivity(
                appCtx,
                notificationId,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )

            // Redacted lockscreen public version — never exposes sender or body.
            val publicVersion = NotificationCompat.Builder(appCtx, channelId)
                .setSmallIcon(android.R.drawable.ic_dialog_email)
                .setContentTitle(genericTitle)
                .setContentText(REDACTED_DM_PREVIEW)
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setAutoCancel(true)
                .build()

            val builder = NotificationCompat.Builder(appCtx, channelId)
                .setSmallIcon(android.R.drawable.ic_dialog_email)
                .setContentTitle(displayedTitle)
                .setContentText(displayedBody)
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setAutoCancel(true)
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(publicVersion)
                .setContentIntent(contentPi)

            // Mark Read action (safe even when locked — never leaks message contents).
            val markReadIntent = Intent(appCtx, NotificationActionReceiver::class.java).apply {
                action = NotificationActionReceiver.ACTION_MARK_READ
                putExtra(NotificationActionReceiver.EXTRA_NOTIFICATION_ID, notificationId)
                putExtra(NotificationActionReceiver.EXTRA_CONVERSATION_ID, conversationId)
                putExtra(NotificationActionReceiver.EXTRA_CHANNEL_TYPE, channelType)
                if (!eventId.isNullOrBlank()) {
                    putExtra(NotificationActionReceiver.EXTRA_EVENT_ID, eventId)
                }
            }
            val markReadPi = PendingIntent.getBroadcast(
                appCtx,
                notificationId * 10 + 1,
                markReadIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(0, "Mark Read", markReadPi)

            // Inline RemoteInput quick-reply ONLY when Privacy Lock is unlocked.
            if (!locked && conversationId.isNotBlank()) {
                val remoteInput = RemoteInput.Builder(NotificationActionReceiver.KEY_REPLY_TEXT)
                    .setLabel(if (isMarmotGroup) "Reply to group" else "Reply")
                    .build()
                // Explicit component Intent satisfies Android 14's FLAG_MUTABLE security rule.
                val replyIntent = Intent(appCtx, NotificationActionReceiver::class.java).apply {
                    action = NotificationActionReceiver.ACTION_INLINE_REPLY
                    putExtra(NotificationActionReceiver.EXTRA_NOTIFICATION_ID, notificationId)
                    putExtra(NotificationActionReceiver.EXTRA_CONVERSATION_ID, conversationId)
                    putExtra(NotificationActionReceiver.EXTRA_CHANNEL_TYPE, channelType)
                    putExtra(NotificationActionReceiver.EXTRA_SENDER_NAME, displayedTitle)
                    putExtra(NotificationActionReceiver.EXTRA_DEEP_LINK_ROUTE, targetRoute)
                    if (!eventId.isNullOrBlank()) {
                        putExtra(NotificationActionReceiver.EXTRA_EVENT_ID, eventId)
                    }
                }
                val replyFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
                } else {
                    PendingIntent.FLAG_UPDATE_CURRENT
                }
                val replyPi = PendingIntent.getBroadcast(
                    appCtx,
                    notificationId * 10 + 2,
                    replyIntent,
                    replyFlags,
                )
                val replyAction = NotificationCompat.Action.Builder(
                    android.R.drawable.ic_menu_send,
                    "Reply",
                    replyPi,
                )
                    .addRemoteInput(remoteInput)
                    .setAllowGeneratedReplies(false)
                    .build()
                builder.addAction(replyAction)
            }

            try {
                NotificationManagerCompat.from(appCtx).notify(notificationId, builder.build())
            } catch (e: SecurityException) {
                Log.w(TAG, "Missing POST_NOTIFICATIONS permission: ${e.message}")
            }
        }

        /**
         * Arm a non-wakeup (`AlarmManager.ELAPSED_REALTIME`) watchdog that triggers
         * [NotificationActionReceiver.ACTION_WATCHDOG_TICK] when the device is awake.
         */
        @JvmStatic
        fun scheduleNonWakeupWatchdog(context: Context) {
            try {
                val appCtx = context.applicationContext
                val am = appCtx.getSystemService(Context.ALARM_SERVICE) as? AlarmManager ?: return
                val intent = Intent(appCtx, NotificationActionReceiver::class.java).apply {
                    action = NotificationActionReceiver.ACTION_WATCHDOG_TICK
                }
                val pi = PendingIntent.getBroadcast(
                    appCtx,
                    WATCHDOG_REQUEST_CODE,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
                val triggerAt = SystemClock.elapsedRealtime() + WATCHDOG_INTERVAL_MS
                am.setInexactRepeating(
                    AlarmManager.ELAPSED_REALTIME,
                    triggerAt,
                    WATCHDOG_INTERVAL_MS,
                    pi,
                )
            } catch (e: Throwable) {
                Log.w(TAG, "Failed scheduling non-wakeup watchdog: ${e.message}")
            }
        }

        @JvmStatic
        fun cancelWatchdog(context: Context) {
            try {
                val appCtx = context.applicationContext
                val am = appCtx.getSystemService(Context.ALARM_SERVICE) as? AlarmManager ?: return
                val intent = Intent(appCtx, NotificationActionReceiver::class.java).apply {
                    action = NotificationActionReceiver.ACTION_WATCHDOG_TICK
                }
                val pi = PendingIntent.getBroadcast(
                    appCtx,
                    WATCHDOG_REQUEST_CODE,
                    intent,
                    PendingIntent.FLAG_NO_CREATE or PendingIntent.FLAG_IMMUTABLE,
                )
                if (pi != null) {
                    am.cancel(pi)
                    pi.cancel()
                }
            } catch (_: Throwable) {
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

    private fun registerNetworkTrigger() {
        if (networkCallback != null) return
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        seenInitialNetwork = false
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                if (!seenInitialNetwork) {
                    seenInitialNetwork = true
                    return
                }
                Log.i(TAG, "Network connectivity changed/restored; enqueueing catch-up worker")
                NotificationCatchUpWorker.enqueueImmediate(applicationContext, "network_restored")
            }
        }
        try {
            val req = NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            cm.registerNetworkCallback(req, cb)
            networkCallback = cb
        } catch (e: Throwable) {
            Log.w(TAG, "Unable to register ConnectivityManager callback: ${e.message}")
        }
    }

    private fun unregisterNetworkTrigger() {
        val cb = networkCallback ?: return
        networkCallback = null
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            cm?.unregisterNetworkCallback(cb)
        } catch (_: Throwable) {
        }
    }

    private fun startMinimalForeground(): Boolean {
        ensureChannels(this)
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            this.flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("nostr.blue")
            .setContentText("Connected to Nostr relays for notifications")
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setOngoing(true)
            .setSilent(true)
            .setContentIntent(pi)
            .build()

        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(
                    FGS_NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
                )
            } else {
                startForeground(FGS_NOTIFICATION_ID, notification)
            }
            isForeground = true
            true
        } catch (e: Exception) {
            isForeground = false
            Log.w(TAG, "Unable to start foreground service: ${e.message}")
            false
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            isForeground = false
            setBackgroundSyncEnabled(this, false)
            stopSelf()
            return START_NOT_STICKY
        }

        // Acquire a short timed PARTIAL_WAKE_LOCK around foreground promotion so
        // Doze transitions do not starve service startup.
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
            if (pm != null) {
                releaseStartupWakeLock()
                startupWakeLock = pm.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK,
                    "nostrblue:NotificationRelayServiceStart",
                ).apply {
                    setReferenceCounted(false)
                    acquire(STARTUP_WAKE_LOCK_TIMEOUT_MS)
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "WakeLock acquire skipped: ${e.message}")
        }

        try {
            if (!startMinimalForeground()) {
                isForeground = false
                stopSelf()
                return START_NOT_STICKY
            }

            if (intent == null && !isBackgroundSyncEnabled(this)) {
                isForeground = false
                stopSelf()
                return START_NOT_STICKY
            }

            if (intent != null) {
                setBackgroundSyncEnabled(this, true)
            } else {
                NotificationCatchUpWorker.schedulePeriodic(this)
                scheduleNonWakeupWatchdog(this)
            }
            registerNetworkTrigger()
            return START_STICKY
        } finally {
            releaseStartupWakeLock()
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        Log.d(TAG, "Task removed while opt-in relay service active")
        if (isBackgroundSyncEnabled(this)) {
            NotificationCatchUpWorker.schedulePeriodic(this)
            scheduleNonWakeupWatchdog(this)
        }
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        isForeground = false
        unregisterNetworkTrigger()
        releaseStartupWakeLock()
        super.onDestroy()
    }
}
