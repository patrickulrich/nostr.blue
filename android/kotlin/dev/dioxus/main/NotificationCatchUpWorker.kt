package dev.dioxus.main

import android.app.ActivityManager
import android.app.PendingIntent
import android.content.Context
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.TimeUnit

/**
 * Lightweight background catch-up worker powered by AndroidX `WorkManager`.
 *
 * Handles periodic relay catch-up checks and silent push wakeups from
 * UnifiedPush (FOSS `mobile` flavor) or silent-wake-only FCM (`playstore`
 * flavor) WITHOUT cold-starting the full Dioxus WebView/UI runtime.
 */
class NotificationCatchUpWorker(
    appContext: Context,
    workerParams: WorkerParameters,
) : CoroutineWorker(appContext, workerParams) {

    companion object {
        private const val TAG = "NotificationCatchUp"
        private const val UNIQUE_PERIODIC_WORK = "nostr_blue_notification_periodic_catchup"
        private const val UNIQUE_IMMEDIATE_WORK = "nostr_blue_notification_immediate_catchup"
        private const val PERIODIC_INTERVAL_MINUTES = 15L

        const val PUSH_STATE_PREFS = "nostr_blue_push_state"
        const val KEY_LAST_CATCHUP_MS = "last_catchup_ms"
        const val KEY_LAST_WAKE_REASON = "last_wake_reason"
        const val KEY_LAST_SILENT_PAYLOAD = "last_silent_payload"
        const val KEY_PENDING_REGISTRATION_SYNC = "pending_registration_sync"
        const val KEY_PENDING_WAKES_JSON = "pending_wakes_json"
        const val KEY_BACKGROUND_RELAYS_JSON = "background_relays_json"
        const val KEY_ACTIVE_PROXY_SPEC = "active_proxy_spec"

        private const val INPUT_REASON = "reason"
        private const val INPUT_PAYLOAD = "payload"
        private const val MAX_WORK_DATA_PAYLOAD_CHARS = 7_168
        private const val MAX_PENDING_WAKES = 64
        private const val SILENT_WAKE_NOTIFICATION_ID = 4409

        private val wakeQueueLock = Any()

        @JvmStatic
        fun schedulePeriodic(context: Context) {
            try {
                val constraints = Constraints.Builder()
                    .setRequiredNetworkType(NetworkType.CONNECTED)
                    .build()
                val req = PeriodicWorkRequestBuilder<NotificationCatchUpWorker>(
                    PERIODIC_INTERVAL_MINUTES,
                    TimeUnit.MINUTES,
                )
                    .setConstraints(constraints)
                    .build()
                WorkManager.getInstance(context.applicationContext)
                    .enqueueUniquePeriodicWork(
                        UNIQUE_PERIODIC_WORK,
                        ExistingPeriodicWorkPolicy.KEEP,
                        req,
                    )
            } catch (e: Throwable) {
                Log.w(TAG, "Failed scheduling periodic catch-up work: ${e.message}")
            }
        }

        @JvmStatic
        fun cancelPeriodic(context: Context) {
            try {
                WorkManager.getInstance(context.applicationContext)
                    .cancelUniqueWork(UNIQUE_PERIODIC_WORK)
            } catch (_: Throwable) {
            }
        }

        @JvmStatic
        fun cancelImmediate(context: Context) {
            try {
                WorkManager.getInstance(context.applicationContext)
                    .cancelUniqueWork(UNIQUE_IMMEDIATE_WORK)
            } catch (_: Throwable) {
            }
        }

        @JvmStatic
        fun saveActiveProxySpec(context: Context, proxySpec: String?) {
            try {
                val prefs = context.applicationContext
                    .getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
                val cleaned = proxySpec?.trim().orEmpty()
                val editor = prefs.edit()
                if (cleaned.isEmpty()) {
                    editor.remove(KEY_ACTIVE_PROXY_SPEC)
                } else {
                    editor.putString(KEY_ACTIVE_PROXY_SPEC, cleaned)
                }
                editor.apply()
            } catch (e: Throwable) {
                Log.w(TAG, "Failed persisting active proxy spec: ${e.message}")
            }
        }

        @JvmStatic
        fun saveBackgroundRelaysJson(context: Context, relaysJson: String?) {
            try {
                val prefs = context.applicationContext
                    .getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
                val cleaned = relaysJson?.trim().orEmpty()
                val editor = prefs.edit()
                if (cleaned.isEmpty()) {
                    editor.remove(KEY_BACKGROUND_RELAYS_JSON)
                } else {
                    editor.putString(KEY_BACKGROUND_RELAYS_JSON, cleaned)
                }
                editor.apply()
            } catch (e: Throwable) {
                Log.w(TAG, "Failed persisting background relays list: ${e.message}")
            }
        }

        @JvmStatic
        fun drainPendingWakesJson(context: Context): String {
            synchronized(wakeQueueLock) {
                return try {
                    val prefs = context.applicationContext
                        .getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
                    val raw = prefs.getString(KEY_PENDING_WAKES_JSON, "[]") ?: "[]"
                    prefs.edit().remove(KEY_PENDING_WAKES_JSON).apply()
                    raw
                } catch (e: Throwable) {
                    Log.w(TAG, "Failed draining pending push wakes: ${e.message}")
                    "[]"
                }
            }
        }

        private fun appendPendingWake(context: Context, entry: JSONObject) {
            synchronized(wakeQueueLock) {
                try {
                    val prefs = context.applicationContext
                        .getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
                    val existing = try {
                        JSONArray(prefs.getString(KEY_PENDING_WAKES_JSON, "[]") ?: "[]")
                    } catch (_: Throwable) {
                        JSONArray()
                    }
                    val bounded = JSONArray()
                    val startIdx = (existing.length() - (MAX_PENDING_WAKES - 1)).coerceAtLeast(0)
                    for (i in startIdx until existing.length()) {
                        bounded.put(existing.get(i))
                    }
                    bounded.put(entry)
                    prefs.edit().putString(KEY_PENDING_WAKES_JSON, bounded.toString()).apply()
                } catch (e: Throwable) {
                    Log.w(TAG, "Failed persisting pending push wake: ${e.message}")
                }
            }
        }

        private fun isAppInForeground(): Boolean {
            return try {
                val procInfo = ActivityManager.RunningAppProcessInfo()
                ActivityManager.getMyMemoryState(procInfo)
                procInfo.importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
            } catch (_: Throwable) {
                false
            }
        }

        @JvmStatic
        fun enqueueImmediate(
            context: Context,
            reason: String,
            rawPayload: String? = null,
        ) {
            try {
                val dataBuilder = Data.Builder().putString(INPUT_REASON, reason)
                if (!rawPayload.isNullOrBlank()) {
                    // Respect WorkManager's 10 KiB Data serialization ceiling.
                    val bounded = if (rawPayload.length > MAX_WORK_DATA_PAYLOAD_CHARS) {
                        rawPayload.substring(0, MAX_WORK_DATA_PAYLOAD_CHARS)
                    } else {
                        rawPayload
                    }
                    dataBuilder.putString(INPUT_PAYLOAD, bounded)
                }
                val constraints = Constraints.Builder()
                    .setRequiredNetworkType(NetworkType.CONNECTED)
                    .build()
                val req = OneTimeWorkRequestBuilder<NotificationCatchUpWorker>()
                    .setInputData(dataBuilder.build())
                    .setConstraints(constraints)
                    .build()
                WorkManager.getInstance(context.applicationContext)
                    .enqueueUniqueWork(
                        UNIQUE_IMMEDIATE_WORK,
                        ExistingWorkPolicy.REPLACE,
                        req,
                    )
            } catch (e: Throwable) {
                Log.w(TAG, "Failed enqueueing immediate catch-up work ($reason): ${e.message}")
            }
        }
    }

    private fun countConfiguredRelays(rawJson: String?): Int {
        if (rawJson.isNullOrBlank()) return 0
        return try {
            val arr = JSONArray(rawJson)
            var count = 0
            for (i in 0 until arr.length()) {
                val url = arr.optString(i, "").trim()
                if (url.startsWith("wss://", ignoreCase = true)) {
                    count++
                }
            }
            count
        } catch (_: Throwable) {
            0
        }
    }

    private fun resolveSilentWakeRoute(payload: String?, locked: Boolean): String {
        if (locked || payload.isNullOrBlank()) {
            return "/notifications"
        }
        return try {
            val obj = JSONObject(payload)
            val kind = obj.optInt("kind", -1)
            val channel = obj.optString("channel", "").lowercase()
            when {
                kind == 445 || channel == "marmot" -> "/marmot"
                kind == 1059 || channel == "dm" -> "/dms"
                else -> "/notifications"
            }
        } catch (_: Throwable) {
            "/notifications"
        }
    }

    private fun postRedactedSilentWakeNotification(
        context: Context,
        reason: String,
        payload: String?,
        locked: Boolean,
    ) {
        if (!NotificationManagerCompat.from(context).areNotificationsEnabled()) {
            return
        }
        val targetRoute = resolveSilentWakeRoute(payload, locked)
        val openIntent = MainActivity.createInternalRouteIntent(context, targetRoute)
        val contentPi = PendingIntent.getActivity(
            context,
            SILENT_WAKE_NOTIFICATION_ID,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val redactedTitle = "nostr.blue"
        val redactedBody = "New activity — tap to open"

        val publicVersion = NotificationCompat.Builder(
            context,
            NotificationRelayService.ALERT_CHANNEL_ID,
        )
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle(redactedTitle)
            .setContentText(redactedBody)
            .setAutoCancel(true)
            .build()

        val notification = NotificationCompat.Builder(
            context,
            NotificationRelayService.ALERT_CHANNEL_ID,
        )
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle(redactedTitle)
            .setContentText(redactedBody)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            .setAutoCancel(true)
            .setContentIntent(contentPi)
            .build()

        try {
            NotificationManagerCompat.from(context).notify(
                "silent_wake",
                SILENT_WAKE_NOTIFICATION_ID,
                notification,
            )
            Log.d(TAG, "Posted redacted silent-wake catch-up notification (reason=$reason, locked=$locked)")
        } catch (e: SecurityException) {
            Log.w(TAG, "Missing POST_NOTIFICATIONS permission for silent wake: ${e.message}")
        }
    }

    override suspend fun doWork(): Result {
        val reason = inputData.getString(INPUT_REASON) ?: "periodic"
        val payload = inputData.getString(INPUT_PAYLOAD)
        val appCtx = applicationContext
        val nowMs = System.currentTimeMillis()

        NotificationRelayService.ensureChannels(appCtx)

        val locked = try {
            BiometricLockHelper.isLockedForNotificationRedaction(appCtx)
        } catch (_: Throwable) {
            false
        }

        var proxySpec: String? = MainActivity.getActiveProxySpec()
        var configuredRelayCount = 0
        try {
            val prefs = appCtx.getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
            if (proxySpec.isNullOrBlank()) {
                proxySpec = prefs.getString(KEY_ACTIVE_PROXY_SPEC, null)?.takeIf { it.isNotBlank() }
            }
            configuredRelayCount = countConfiguredRelays(prefs.getString(KEY_BACKGROUND_RELAYS_JSON, null))

            val editor = prefs.edit()
                .putLong(KEY_LAST_CATCHUP_MS, nowMs)
                .putString(KEY_LAST_WAKE_REASON, reason)
            if (!payload.isNullOrBlank()) {
                editor.putString(KEY_LAST_SILENT_PAYLOAD, payload)
            }
            editor.apply()
        } catch (e: Throwable) {
            Log.w(TAG, "Failed recording catch-up state: ${e.message}")
        }

        val isSilentPushWake = reason == "unifiedpush_wake" ||
            reason == "fcm_silent_wake" ||
            reason == "fcm_deleted_messages"
        val isTokenRotation = reason == "unifiedpush_endpoint" || reason == "fcm_token_rotated"

        if (isSilentPushWake || isTokenRotation || !payload.isNullOrBlank()) {
            val wakeRecord = JSONObject().apply {
                put("id", UUID.randomUUID().toString())
                put("reason", reason)
                put("received_at_ms", nowMs)
                put("proxy_active", !proxySpec.isNullOrBlank())
                put("relays_configured", configuredRelayCount)
                if (!payload.isNullOrBlank()) {
                    put("payload", payload)
                }
            }
            appendPendingWake(appCtx, wakeRecord)
            MainActivity.notifyPendingNotificationAction()
        }

        // Silent wake notifications never cold-start the full Dioxus WebView/UI runtime
        // and never bypass configured SOCKS5/Tor proxy settings with clearnet probes.
        // If the app is not foregrounded during a silent push wake, surface a generic
        // redacted prompt so the user can open the app to decrypt and sync safely.
        val foregrounded = isAppInForeground()
        if (isSilentPushWake && !foregrounded) {
            postRedactedSilentWakeNotification(appCtx, reason, payload, locked)
        } else {
            Log.d(
                TAG,
                "Background catch-up handled (reason=$reason, locked=$locked, fg=$foregrounded, " +
                    "proxy=${!proxySpec.isNullOrBlank()}, relays=$configuredRelayCount, " +
                    "hasPayload=${!payload.isNullOrBlank()})",
            )
        }

        return Result.success()
    }
}
