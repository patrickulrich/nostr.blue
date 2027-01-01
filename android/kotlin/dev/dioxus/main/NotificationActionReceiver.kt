package dev.dioxus.main

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import org.json.JSONArray
import org.json.JSONObject

/**
 * Handles notification-shade actions (`RemoteInput` inline quick-reply and
 * "Mark Read") for Direct Messages and Marmot groups, plus the non-wakeup
 * `AlarmManager.ELAPSED_REALTIME` catch-up watchdog tick.
 *
 * Security & privacy lock invariant: inline quick-reply refuses and drops
 * replies whenever [BiometricLockHelper.isLockedForNotificationRedaction]
 * reports the app as locked.
 */
class NotificationActionReceiver : BroadcastReceiver() {
    companion object {
        private const val TAG = "NotificationActionRcv"

        const val ACTION_INLINE_REPLY = "dev.dioxus.main.ACTION_NOTIF_INLINE_REPLY"
        const val ACTION_MARK_READ = "dev.dioxus.main.ACTION_NOTIF_MARK_READ"
        const val ACTION_WATCHDOG_TICK = "dev.dioxus.main.ACTION_NOTIF_WATCHDOG_TICK"

        const val KEY_REPLY_TEXT = "nostr_blue_remote_input_reply"
        const val EXTRA_NOTIFICATION_ID = "notification_id"
        const val EXTRA_CONVERSATION_ID = "conversation_id"
        const val EXTRA_CHANNEL_TYPE = "channel_type"
        const val EXTRA_EVENT_ID = "event_id"

        private const val PENDING_ACTIONS_PREFS = "nostr_blue_pending_notif_actions"
        private const val KEY_PENDING_QUEUE = "pending_actions_json"
        private const val MAX_QUEUED_ACTIONS = 64

        @JvmStatic
        fun drainPendingActionsJson(context: Context): String {
            return try {
                val prefs = context.applicationContext
                    .getSharedPreferences(PENDING_ACTIONS_PREFS, Context.MODE_PRIVATE)
                val raw = prefs.getString(KEY_PENDING_QUEUE, "[]") ?: "[]"
                prefs.edit().remove(KEY_PENDING_QUEUE).apply()
                raw
            } catch (e: Throwable) {
                Log.w(TAG, "Failed draining pending notification actions: ${e.message}")
                "[]"
            }
        }

        private fun appendPendingAction(context: Context, entry: JSONObject) {
            try {
                val prefs = context.applicationContext
                    .getSharedPreferences(PENDING_ACTIONS_PREFS, Context.MODE_PRIVATE)
                val existing = try {
                    JSONArray(prefs.getString(KEY_PENDING_QUEUE, "[]") ?: "[]")
                } catch (_: Throwable) {
                    JSONArray()
                }
                val bounded = JSONArray()
                val startIdx = (existing.length() - (MAX_QUEUED_ACTIONS - 1)).coerceAtLeast(0)
                for (i in startIdx until existing.length()) {
                    bounded.put(existing.get(i))
                }
                bounded.put(entry)
                prefs.edit().putString(KEY_PENDING_QUEUE, bounded.toString()).apply()
            } catch (e: Throwable) {
                Log.w(TAG, "Failed persisting pending notification action: ${e.message}")
            }
        }
    }

    override fun onReceive(context: Context, intent: Intent?) {
        val action = intent?.action ?: return
        val appCtx = context.applicationContext

        when (action) {
            ACTION_INLINE_REPLY -> handleInlineReply(appCtx, intent)
            ACTION_MARK_READ -> handleMarkRead(appCtx, intent)
            ACTION_WATCHDOG_TICK -> handleWatchdogTick(appCtx)
        }
    }

    private fun handleInlineReply(context: Context, intent: Intent) {
        val notificationId = intent.getIntExtra(EXTRA_NOTIFICATION_ID, -1)
        val conversationId = intent.getStringExtra(EXTRA_CONVERSATION_ID)?.trim().orEmpty()
        val channelType = intent.getStringExtra(EXTRA_CHANNEL_TYPE)?.trim().orEmpty().ifEmpty { "dm" }
        val eventId = intent.getStringExtra(EXTRA_EVENT_ID)?.trim()

        val locked = try {
            BiometricLockHelper.isLockedForNotificationRedaction(context)
        } catch (_: Throwable) {
            false
        }
        if (locked) {
            Log.w(TAG, "Rejected inline quick-reply while Privacy Lock is active")
            if (notificationId >= 0) {
                NotificationManagerCompat.from(context).cancel(notificationId)
            }
            return
        }

        val replyText = RemoteInput.getResultsFromIntent(intent)
            ?.getCharSequence(KEY_REPLY_TEXT)
            ?.toString()
            ?.trim()
            .orEmpty()
        if (replyText.isEmpty() || conversationId.isEmpty()) {
            return
        }

        val record = JSONObject().apply {
            put("type", "quick_reply")
            put("channel_type", channelType)
            put("conversation_id", conversationId)
            if (!eventId.isNullOrEmpty()) {
                put("event_id", eventId)
            }
            put("reply_text", replyText)
            put("queued_at_ms", System.currentTimeMillis())
        }
        appendPendingAction(context, record)

        // Update notification to stop the Android shade inline spinner immediately.
        if (notificationId >= 0) {
            try {
                val channelId = if (channelType == "marmot") {
                    NotificationRelayService.CHANNEL_MARMOT
                } else {
                    NotificationRelayService.CHANNEL_DMS
                }
                val sentNote = NotificationCompat.Builder(context, channelId)
                    .setSmallIcon(android.R.drawable.ic_menu_send)
                    .setContentTitle(if (channelType == "marmot") "Marmot Group" else "Direct Message")
                    .setContentText("Reply queued")
                    .setSilent(true)
                    .setAutoCancel(true)
                    .setTimeoutAfter(2_500L)
                    .build()
                NotificationManagerCompat.from(context).notify(notificationId, sentNote)
            } catch (_: SecurityException) {
            }
        }

        NotificationCatchUpWorker.enqueueImmediate(context, "quick_reply")
    }

    private fun handleMarkRead(context: Context, intent: Intent) {
        val notificationId = intent.getIntExtra(EXTRA_NOTIFICATION_ID, -1)
        val conversationId = intent.getStringExtra(EXTRA_CONVERSATION_ID)?.trim().orEmpty()
        val channelType = intent.getStringExtra(EXTRA_CHANNEL_TYPE)?.trim().orEmpty().ifEmpty { "dm" }
        val eventId = intent.getStringExtra(EXTRA_EVENT_ID)?.trim()

        if (conversationId.isNotEmpty() || !eventId.isNullOrEmpty()) {
            val record = JSONObject().apply {
                put("type", "mark_read")
                put("channel_type", channelType)
                if (conversationId.isNotEmpty()) {
                    put("conversation_id", conversationId)
                }
                if (!eventId.isNullOrEmpty()) {
                    put("event_id", eventId)
                }
                put("queued_at_ms", System.currentTimeMillis())
            }
            appendPendingAction(context, record)
        }

        if (notificationId >= 0) {
            NotificationManagerCompat.from(context).cancel(notificationId)
        }
        NotificationCatchUpWorker.enqueueImmediate(context, "mark_read")
    }

    private fun handleWatchdogTick(context: Context) {
        if (!NotificationRelayService.isBackgroundSyncEnabled(context)) {
            NotificationRelayService.cancelWatchdog(context)
            return
        }
        Log.d(TAG, "Non-wakeup watchdog tick; enqueueing periodic catch-up")
        NotificationCatchUpWorker.enqueueImmediate(context, "watchdog")
    }
}
