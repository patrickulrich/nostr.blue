package dev.dioxus.main

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.content.ContextCompat

/**
 * Restarts opt-in background notification sync after device reboot
 * (`BOOT_COMPLETED`) or app upgrade (`MY_PACKAGE_REPLACED`).
 *
 * Strictly honors the user's device-local opt-in preference
 * ([NotificationRelayService.isBackgroundSyncEnabled]) and degrades cleanly to
 * [NotificationCatchUpWorker] if Android 12+ background FGS restrictions block
 * direct foreground-service launch.
 */
class NotificationBootReceiver : BroadcastReceiver() {
    companion object {
        private const val TAG = "NotificationBootRcv"
    }

    override fun onReceive(context: Context, intent: Intent?) {
        val action = intent?.action ?: return
        if (action != Intent.ACTION_BOOT_COMPLETED &&
            action != Intent.ACTION_MY_PACKAGE_REPLACED
        ) {
            return
        }

        val appCtx = context.applicationContext
        if (!NotificationRelayService.isBackgroundSyncEnabled(appCtx)) {
            Log.d(TAG, "Ignoring $action: background notification sync is disabled")
            return
        }

        NotificationRelayService.ensureChannels(appCtx)
        NotificationCatchUpWorker.schedulePeriodic(appCtx)
        NotificationRelayService.scheduleNonWakeupWatchdog(appCtx)

        try {
            val svcIntent = Intent(appCtx, NotificationRelayService::class.java)
            ContextCompat.startForegroundService(appCtx, svcIntent)
            Log.i(TAG, "Restarted NotificationRelayService after $action")
        } catch (e: Exception) {
            // Android 12–15 may restrict FGS launch from background in certain profiles;
            // fall back cleanly to WorkManager catch-up without crashing.
            Log.w(
                TAG,
                "FGS launch skipped on $action (${e.message}); WorkManager catch-up remains active",
            )
            NotificationCatchUpWorker.enqueueImmediate(appCtx, "boot_fallback")
        }
    }
}
