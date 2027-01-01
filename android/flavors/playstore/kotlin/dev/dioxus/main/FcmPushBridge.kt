package dev.dioxus.main

import android.content.Context
import android.util.Log
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import org.json.JSONObject

/**
 * Google Play `playstore` flavor silent-wake-only FCM bridge
 * (`com.google.firebase:firebase-messaging:24.1.0`).
 *
 * Strictly isolated to the `playstore` flavor (zero UnifiedPush references).
 *
 * Security & lifecycle invariants:
 * - **Silent wake only**: any display `remoteMessage.notification` payload is
 *   explicitly ignored/dropped; plaintext message previews are never routed
 *   through FCM.
 * - **No Dioxus cold-start**: wakes enqueue [NotificationCatchUpWorker]
 *   directly without launching `MainActivity` or the full Dioxus runtime.
 * - **Race-safe disable / sign-out rollback**: setting the rollback flag
 *   prevents in-flight `onNewToken` callbacks from re-persisting a revoked
 *   token, and deletes the FCM token safely.
 * - **Missing `google-services.json` resilience**: every call to
 *   `FirebaseMessaging.getInstance()` is guarded in `try/catch (IllegalStateException)`
 *   so builds without Firebase project config compile and boot cleanly.
 */
class FcmPushBridge : FirebaseMessagingService() {
    companion object {
        private const val TAG = "FcmPushBridge"
        private const val KEY_FCM_TOKEN = "fcm_registration_token"
        private const val KEY_FCM_ROLLBACK_DISABLED = "fcm_rollback_disabled"
        private const val KEY_FCM_DISABLE_EPOCH = "fcm_disable_epoch"

        @JvmStatic
        fun getStoredToken(context: Context): String? {
            return try {
                val prefs = context.applicationContext.getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                if (prefs.getBoolean(KEY_FCM_ROLLBACK_DISABLED, false)) {
                    null
                } else {
                    prefs.getString(KEY_FCM_TOKEN, null)?.takeIf { it.isNotBlank() }
                }
            } catch (_: Throwable) {
                null
            }
        }

        @JvmStatic
        fun isRollbackDisabled(context: Context): Boolean {
            return try {
                context.applicationContext
                    .getSharedPreferences(
                        NotificationCatchUpWorker.PUSH_STATE_PREFS,
                        Context.MODE_PRIVATE,
                    )
                    .getBoolean(KEY_FCM_ROLLBACK_DISABLED, false)
            } catch (_: Throwable) {
                false
            }
        }

        /**
         * Safely request the current FCM registration token, guarding
         * `FirebaseMessaging.getInstance()` against `IllegalStateException` when
         * `google-services.json` is not bundled.
         */
        @JvmStatic
        fun fetchCurrentTokenSafe(context: Context, onResult: (String?) -> Unit = {}) {
            val appCtx = context.applicationContext
            val prefs = appCtx.getSharedPreferences(
                NotificationCatchUpWorker.PUSH_STATE_PREFS,
                Context.MODE_PRIVATE,
            )
            if (prefs.getBoolean(KEY_FCM_ROLLBACK_DISABLED, false)) {
                onResult(null)
                return
            }
            val capturedEpoch = prefs.getLong(KEY_FCM_DISABLE_EPOCH, 0L)
            try {
                val messaging = FirebaseMessaging.getInstance()
                messaging.token
                    .addOnSuccessListener { token ->
                        val currentDisabled = prefs.getBoolean(KEY_FCM_ROLLBACK_DISABLED, false)
                        val currentEpoch = prefs.getLong(KEY_FCM_DISABLE_EPOCH, 0L)
                        if (currentDisabled || currentEpoch != capturedEpoch || token.isNullOrBlank()) {
                            onResult(null)
                            return@addOnSuccessListener
                        }
                        prefs.edit()
                            .putString(KEY_FCM_TOKEN, token)
                            .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                            .apply()
                        onResult(token)
                    }
                    .addOnFailureListener { err ->
                        Log.w(TAG, "FCM token fetch failed: ${err.message}")
                        onResult(null)
                    }
            } catch (e: IllegalStateException) {
                Log.i(TAG, "Firebase not initialized (missing google-services.json): ${e.message}")
                onResult(null)
            } catch (t: Throwable) {
                Log.w(TAG, "FCM token fetch unavailable: ${t.message}")
                onResult(null)
            }
        }

        /**
         * Enable FCM registration after a prior disable/sign-out rollback.
         */
        @JvmStatic
        fun enableRegistration(context: Context) {
            val appCtx = context.applicationContext
            try {
                appCtx.getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                    .edit()
                    .putBoolean(KEY_FCM_ROLLBACK_DISABLED, false)
                    .apply()
            } catch (_: Throwable) {
            }
            fetchCurrentTokenSafe(appCtx)
        }

        /**
         * Race-safe disable / sign-out rollback: atomically marks FCM disabled,
         * bumps the disable epoch so in-flight callbacks cannot re-populate the
         * token, clears persisted token state, and deletes the FCM instance token.
         */
        @JvmStatic
        fun disableAndRollbackSafe(context: Context) {
            val appCtx = context.applicationContext
            try {
                val prefs = appCtx.getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                val nextEpoch = prefs.getLong(KEY_FCM_DISABLE_EPOCH, 0L) + 1L
                prefs.edit()
                    .putBoolean(KEY_FCM_ROLLBACK_DISABLED, true)
                    .putLong(KEY_FCM_DISABLE_EPOCH, nextEpoch)
                    .remove(KEY_FCM_TOKEN)
                    .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                    .apply()
            } catch (e: Throwable) {
                Log.w(TAG, "Failed persisting FCM rollback state: ${e.message}")
            }

            try {
                FirebaseMessaging.getInstance().deleteToken()
            } catch (e: IllegalStateException) {
                Log.i(TAG, "Firebase not initialized during token rollback: ${e.message}")
            } catch (t: Throwable) {
                Log.w(TAG, "FCM deleteToken skipped: ${t.message}")
            }
        }
    }

    override fun onNewToken(token: String) {
        val appCtx = applicationContext
        if (isRollbackDisabled(appCtx)) {
            Log.i(TAG, "Ignoring rotated FCM token while disable/sign-out rollback flag is active")
            try {
                FirebaseMessaging.getInstance().deleteToken()
            } catch (_: IllegalStateException) {
            } catch (_: Throwable) {
            }
            return
        }
        if (token.isBlank()) return
        try {
            appCtx.getSharedPreferences(
                NotificationCatchUpWorker.PUSH_STATE_PREFS,
                Context.MODE_PRIVATE,
            )
                .edit()
                .putString(KEY_FCM_TOKEN, token)
                .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                .apply()
        } catch (e: Throwable) {
            Log.w(TAG, "Failed persisting rotated FCM token: ${e.message}")
        }
        NotificationCatchUpWorker.enqueueImmediate(appCtx, "fcm_token_rotated")
    }

    override fun onMessageReceived(remoteMessage: RemoteMessage) {
        val appCtx = applicationContext
        if (isRollbackDisabled(appCtx)) {
            Log.d(TAG, "Dropping FCM message while disable/sign-out rollback flag is active")
            return
        }

        // Silent-wake-only policy: explicitly drop any display notification payload.
        if (remoteMessage.notification != null) {
            Log.w(TAG, "Dropped non-silent FCM display notification payload")
        }

        val data = remoteMessage.data
        val wakePayload = if (data.isNotEmpty()) {
            try {
                JSONObject(data as Map<*, *>).toString()
            } catch (_: Throwable) {
                null
            }
        } else {
            null
        }
        NotificationCatchUpWorker.enqueueImmediate(appCtx, "fcm_silent_wake", wakePayload)
    }

    override fun onDeletedMessages() {
        val appCtx = applicationContext
        if (isRollbackDisabled(appCtx)) return
        try {
            appCtx.getSharedPreferences(
                NotificationCatchUpWorker.PUSH_STATE_PREFS,
                Context.MODE_PRIVATE,
            )
                .edit()
                .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                .apply()
        } catch (_: Throwable) {
        }
        NotificationCatchUpWorker.enqueueImmediate(appCtx, "fcm_deleted_messages")
    }
}
