package dev.dioxus.main

import android.content.Context
import android.util.Log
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

        private const val INPUT_REASON = "reason"
        private const val INPUT_PAYLOAD = "payload"
        private const val MAX_WORK_DATA_PAYLOAD_CHARS = 7_168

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

    override suspend fun doWork(): Result {
        val reason = inputData.getString(INPUT_REASON) ?: "periodic"
        val payload = inputData.getString(INPUT_PAYLOAD)
        val appCtx = applicationContext

        NotificationRelayService.ensureChannels(appCtx)

        try {
            val prefs = appCtx.getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
            val editor = prefs.edit()
                .putLong(KEY_LAST_CATCHUP_MS, System.currentTimeMillis())
                .putString(KEY_LAST_WAKE_REASON, reason)
            if (!payload.isNullOrBlank()) {
                editor.putString(KEY_LAST_SILENT_PAYLOAD, payload)
            }
            editor.apply()
        } catch (e: Throwable) {
            Log.w(TAG, "Failed recording catch-up state: ${e.message}")
        }

        // Silent wake notifications never cold-start the full Dioxus UI runtime.
        // If a silent push wake arrived while Privacy Lock is engaged, only a generic
        // redacted prompt may ever be surfaced until the user unlocks the app.
        if (reason == "unifiedpush_wake" || reason == "fcm_silent_wake") {
            val locked = try {
                BiometricLockHelper.isLockedForNotificationRedaction(appCtx)
            } catch (_: Throwable) {
                false
            }
            Log.d(
                TAG,
                "Processed silent push wake ($reason, locked=$locked, hasPayload=${!payload.isNullOrBlank()})",
            )
        } else {
            Log.d(TAG, "Background catch-up tick completed (reason=$reason)")
        }

        return Result.success()
    }
}
