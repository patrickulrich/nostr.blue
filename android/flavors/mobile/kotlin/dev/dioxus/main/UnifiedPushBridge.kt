package dev.dioxus.main

import android.content.Context
import android.net.Uri
import android.util.Log
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * FOSS `mobile` flavor UnifiedPush bridge (`org.unifiedpush.android:connector:3.3.6`).
 *
 * Strictly zero Google Play Services / Firebase dependencies.
 * Strips `?up=1` / `&up=1` query parameters from assigned UnifiedPush endpoints
 * while preserving all other query parameters, persists the normalized endpoint
 * locally with `pending_registration_sync = true`, and schedules lightweight
 * [NotificationCatchUpWorker] runs on silent push wakes without cold-starting
 * the full Dioxus runtime.
 */
class UnifiedPushBridge : PushService() {
    companion object {
        private const val TAG = "UnifiedPushBridge"
        private const val KEY_UP_ENDPOINT = "unifiedpush_endpoint"
        private const val KEY_UP_LAST_ERROR = "unifiedpush_last_error"
        private const val MAX_WAKE_PAYLOAD_BYTES = 256 * 1024

        /**
         * Validate an `https://` UnifiedPush endpoint and strip `?up=1` / `&up=1`
         * cleanly while preserving all other query parameters.
         */
        @JvmStatic
        fun stripUpQueryParam(rawUrl: String): String? {
            val trimmed = rawUrl.trim()
            if (trimmed.isEmpty()) return null
            val uri = try {
                Uri.parse(trimmed)
            } catch (_: Throwable) {
                return null
            }
            if (!"https".equals(uri.scheme, ignoreCase = true) || uri.host.isNullOrBlank()) {
                return null
            }
            val names = uri.queryParameterNames
            if (names.isEmpty()) {
                return uri.buildUpon().fragment(null).build().toString()
            }
            val builder = uri.buildUpon().clearQuery().fragment(null)
            for (name in names) {
                val values = uri.getQueryParameters(name)
                for (value in values) {
                    if (name == "up" && value == "1") {
                        continue
                    }
                    builder.appendQueryParameter(name, value)
                }
            }
            return builder.build().toString()
        }

        @JvmStatic
        fun getStoredEndpoint(context: Context): String? {
            return try {
                context.applicationContext
                    .getSharedPreferences(
                        NotificationCatchUpWorker.PUSH_STATE_PREFS,
                        Context.MODE_PRIVATE,
                    )
                    .getString(KEY_UP_ENDPOINT, null)
                    ?.takeIf { it.isNotBlank() }
            } catch (_: Throwable) {
                null
            }
        }

        @JvmStatic
        fun registerDefaultDistributor(context: Context) {
            try {
                UnifiedPush.register(context.applicationContext)
            } catch (e: Throwable) {
                Log.w(TAG, "UnifiedPush.register failed: ${e.message}")
            }
        }

        @JvmStatic
        fun unregisterDistributor(context: Context) {
            try {
                UnifiedPush.unregister(context.applicationContext)
            } catch (e: Throwable) {
                Log.w(TAG, "UnifiedPush.unregister failed: ${e.message}")
            }
        }
    }

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val cleaned = stripUpQueryParam(endpoint.url)
        if (cleaned == null) {
            Log.w(TAG, "Rejected invalid UnifiedPush endpoint for instance=$instance")
            return
        }
        Log.i(TAG, "Received UnifiedPush endpoint for instance=$instance")
        try {
            applicationContext
                .getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                .edit()
                .putString(KEY_UP_ENDPOINT, cleaned)
                .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                .remove(KEY_UP_LAST_ERROR)
                .apply()
        } catch (e: Throwable) {
            Log.w(TAG, "Failed persisting UnifiedPush endpoint: ${e.message}")
        }
        NotificationCatchUpWorker.enqueueImmediate(applicationContext, "unifiedpush_endpoint")
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val bytes = message.content
        if (bytes.size > MAX_WAKE_PAYLOAD_BYTES) {
            Log.w(TAG, "Dropping oversized UnifiedPush payload (${bytes.size} bytes)")
            return
        }
        val payloadText = try {
            String(bytes, Charsets.UTF_8).trim()
        } catch (_: Throwable) {
            ""
        }
        Log.d(
            TAG,
            "UnifiedPush silent wake received (instance=$instance, decrypted=${message.decrypted}, bytes=${bytes.size})",
        )
        NotificationCatchUpWorker.enqueueImmediate(
            applicationContext,
            "unifiedpush_wake",
            payloadText.takeIf { it.isNotEmpty() },
        )
    }

    override fun onUnregistered(instance: String) {
        Log.i(TAG, "UnifiedPush unregistered for instance=$instance")
        try {
            applicationContext
                .getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                .edit()
                .remove(KEY_UP_ENDPOINT)
                .putBoolean(NotificationCatchUpWorker.KEY_PENDING_REGISTRATION_SYNC, true)
                .apply()
        } catch (e: Throwable) {
            Log.w(TAG, "Failed clearing UnifiedPush endpoint: ${e.message}")
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Log.w(TAG, "UnifiedPush registration failed (instance=$instance, reason=$reason)")
        try {
            applicationContext
                .getSharedPreferences(
                    NotificationCatchUpWorker.PUSH_STATE_PREFS,
                    Context.MODE_PRIVATE,
                )
                .edit()
                .putString(KEY_UP_LAST_ERROR, reason.name)
                .apply()
        } catch (_: Throwable) {
        }
    }
}
