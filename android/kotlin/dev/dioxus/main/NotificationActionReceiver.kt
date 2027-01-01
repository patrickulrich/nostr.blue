package dev.dioxus.main

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Handles notification-shade actions (`RemoteInput` inline quick-reply, quick-reply
 * retry, and "Mark Read") for Direct Messages and Marmot groups, plus the non-wakeup
 * `AlarmManager.ELAPSED_REALTIME` catch-up watchdog tick.
 *
 * Inline quick-reply uses `goAsync()` paired with an 8-second watchdog (strictly below
 * Android's 10-second BroadcastReceiver ceiling) transitioning the notification through
 * `Sending...` -> `Sent` / `Unconfirmed` / `Failed` (with a Retry action preserving
 * the reply text when unlocked).
 *
 * Security & privacy lock invariant: inline quick-reply refuses and drops replies
 * whenever [BiometricLockHelper.isLockedForNotificationRedaction] reports the app
 * as locked.
 */
class NotificationActionReceiver : BroadcastReceiver() {
    companion object {
        private const val TAG = "NotificationActionRcv"

        const val ACTION_INLINE_REPLY = "dev.dioxus.main.ACTION_NOTIF_INLINE_REPLY"
        const val ACTION_RETRY_INLINE_REPLY = "dev.dioxus.main.ACTION_NOTIF_RETRY_INLINE_REPLY"
        const val ACTION_MARK_READ = "dev.dioxus.main.ACTION_NOTIF_MARK_READ"
        const val ACTION_WATCHDOG_TICK = "dev.dioxus.main.ACTION_NOTIF_WATCHDOG_TICK"

        const val KEY_REPLY_TEXT = "nostr_blue_remote_input_reply"
        const val EXTRA_NOTIFICATION_ID = "notification_id"
        const val EXTRA_CONVERSATION_ID = "conversation_id"
        const val EXTRA_CHANNEL_TYPE = "channel_type"
        const val EXTRA_EVENT_ID = "event_id"
        const val EXTRA_ACTION_ID = "action_id"
        const val EXTRA_RETRY_TEXT = "retry_text"
        const val EXTRA_SENDER_NAME = "sender_name"
        const val EXTRA_DEEP_LINK_ROUTE = "deep_link_route"

        private const val PENDING_ACTIONS_PREFS = "nostr_blue_pending_notif_actions"
        private const val KEY_PENDING_QUEUE = "pending_actions_json"
        private const val MAX_QUEUED_ACTIONS = 64
        private const val WATCHDOG_TIMEOUT_MS = 8_000L
        private const val MAX_TRACKED_CONTEXTS = 32
        private const val REDACTED_LOCKSCREEN_BODY = "New encrypted message"

        private val queueLock = Any()

        private data class ReplyContext(
            val actionId: String,
            val notificationId: Int,
            val conversationId: String,
            val channelType: String,
            val eventId: String?,
            val senderName: String,
            val replyText: String,
            val deepLinkRoute: String,
        )

        private data class PendingReplyHandle(
            val ctx: ReplyContext,
            val pendingResult: PendingResult,
            val completed: AtomicBoolean = AtomicBoolean(false),
            @Volatile var timeoutFuture: ScheduledFuture<*>? = null,
        )

        private val inFlightReplies = ConcurrentHashMap<String, PendingReplyHandle>()
        private val replyContexts = ConcurrentHashMap<String, ReplyContext>()

        private val watchdogExecutor = Executors.newSingleThreadScheduledExecutor { runnable ->
            Thread(runnable, "nb-notif-reply-watchdog").apply { isDaemon = true }
        }

        @JvmStatic
        fun drainPendingActionsJson(context: Context): String {
            synchronized(queueLock) {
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
        }

        private fun appendPendingAction(context: Context, entry: JSONObject) {
            synchronized(queueLock) {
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

        private fun resolveChannelId(channelType: String): String =
            if (channelType == "marmot") {
                NotificationRelayService.CHANNEL_MARMOT
            } else {
                NotificationRelayService.CHANNEL_DMS
            }

        private fun defaultTitle(channelType: String): String =
            if (channelType == "marmot") "Marmot Group" else "Direct Message"

        private fun defaultRoute(channelType: String, conversationId: String): String =
            if (channelType == "marmot" && conversationId.isNotBlank()) {
                "/marmot/$conversationId"
            } else {
                "/dms"
            }

        private fun buildRetryPendingIntent(
            context: Context,
            replyCtx: ReplyContext,
        ): PendingIntent {
            val retryIntent = Intent(context, NotificationActionReceiver::class.java).apply {
                action = ACTION_RETRY_INLINE_REPLY
                putExtra(EXTRA_ACTION_ID, UUID.randomUUID().toString())
                putExtra(EXTRA_NOTIFICATION_ID, replyCtx.notificationId)
                putExtra(EXTRA_CONVERSATION_ID, replyCtx.conversationId)
                putExtra(EXTRA_CHANNEL_TYPE, replyCtx.channelType)
                putExtra(EXTRA_SENDER_NAME, replyCtx.senderName)
                putExtra(EXTRA_DEEP_LINK_ROUTE, replyCtx.deepLinkRoute)
                putExtra(EXTRA_RETRY_TEXT, replyCtx.replyText)
                if (!replyCtx.eventId.isNullOrBlank()) {
                    putExtra(EXTRA_EVENT_ID, replyCtx.eventId)
                }
            }
            return PendingIntent.getBroadcast(
                context,
                replyCtx.notificationId * 10 + 3,
                retryIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }

        private fun postReplyStatusNotification(
            context: Context,
            notificationId: Int,
            channelType: String,
            title: String,
            statusBody: String,
            deepLinkRoute: String,
            ongoing: Boolean,
            timeoutMs: Long?,
            retryContext: ReplyContext?,
        ) {
            if (notificationId < 0) return
            val appCtx = context.applicationContext
            val locked = try {
                BiometricLockHelper.isLockedForNotificationRedaction(appCtx)
            } catch (_: Throwable) {
                false
            }
            val channelId = resolveChannelId(channelType)
            val genericTitle = defaultTitle(channelType)
            val displayedTitle = if (locked) genericTitle else title.ifBlank { genericTitle }
            val displayedBody = if (locked) REDACTED_LOCKSCREEN_BODY else statusBody

            val openIntent = MainActivity.createInternalRouteIntent(appCtx, deepLinkRoute)
            val contentPi = PendingIntent.getActivity(
                appCtx,
                notificationId,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )

            val publicVersion = NotificationCompat.Builder(appCtx, channelId)
                .setSmallIcon(android.R.drawable.ic_menu_send)
                .setContentTitle(genericTitle)
                .setContentText(REDACTED_LOCKSCREEN_BODY)
                .setAutoCancel(!ongoing)
                .build()

            val builder = NotificationCompat.Builder(appCtx, channelId)
                .setSmallIcon(android.R.drawable.ic_menu_send)
                .setContentTitle(displayedTitle)
                .setContentText(displayedBody)
                .setSilent(true)
                .setOngoing(ongoing)
                .setAutoCancel(!ongoing)
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(publicVersion)
                .setContentIntent(contentPi)

            if (ongoing) {
                builder.setProgress(0, 0, true)
            }
            if (timeoutMs != null && timeoutMs > 0L) {
                builder.setTimeoutAfter(timeoutMs)
            }
            if (!locked && retryContext != null && retryContext.replyText.isNotBlank()) {
                builder.addAction(
                    android.R.drawable.ic_menu_revert,
                    "Retry",
                    buildRetryPendingIntent(appCtx, retryContext),
                )
            }

            try {
                NotificationManagerCompat.from(appCtx).notify(notificationId, builder.build())
            } catch (_: SecurityException) {
            }
        }

        /**
         * Called by Rust (via `MainActivity.notifyQuickReplyResult`) once publishing
         * an inline quick-reply finishes or fails. Updates the notification state
         * (`Sent` or `Failed` with Retry action) and releases any active `goAsync()`
         * broadcast handle immediately.
         */
        @JvmStatic
        fun updateQuickReplyStatus(
            context: Context,
            actionId: String,
            conversationKey: String,
            success: Boolean,
            errorMessage: String?,
        ) {
            val appCtx = context.applicationContext
            val handle = if (actionId.isNotBlank()) inFlightReplies.remove(actionId) else null
            handle?.timeoutFuture?.cancel(false)

            val tracked = handle?.ctx ?: if (actionId.isNotBlank()) replyContexts[actionId] else null
            val channelType = tracked?.channelType ?: "dm"
            val notificationId = tracked?.notificationId
                ?: ((conversationKey.hashCode() and 0x00FF_FFFF) + 20_000)
            val title = tracked?.senderName ?: defaultTitle(channelType)
            val deepLinkRoute = tracked?.deepLinkRoute ?: defaultRoute(channelType, conversationKey)

            if (success) {
                if (actionId.isNotBlank()) {
                    replyContexts.remove(actionId)
                }
                postReplyStatusNotification(
                    context = appCtx,
                    notificationId = notificationId,
                    channelType = channelType,
                    title = title,
                    statusBody = "Sent",
                    deepLinkRoute = deepLinkRoute,
                    ongoing = false,
                    timeoutMs = 2_500L,
                    retryContext = null,
                )
            } else {
                val cleanErr = errorMessage?.trim()?.take(120).orEmpty()
                val body = if (cleanErr.isNotEmpty()) {
                    "Failed to send: $cleanErr"
                } else {
                    "Failed to send reply"
                }
                postReplyStatusNotification(
                    context = appCtx,
                    notificationId = notificationId,
                    channelType = channelType,
                    title = title,
                    statusBody = body,
                    deepLinkRoute = deepLinkRoute,
                    ongoing = false,
                    timeoutMs = null,
                    retryContext = tracked,
                )
            }

            if (handle != null && handle.completed.compareAndSet(false, true)) {
                try {
                    handle.pendingResult.finish()
                } catch (_: Throwable) {
                }
            }
        }
    }

    override fun onReceive(context: Context, intent: Intent?) {
        val action = intent?.action ?: return
        val appCtx = context.applicationContext

        when (action) {
            ACTION_INLINE_REPLY -> handleInlineReply(appCtx, intent, isRetry = false)
            ACTION_RETRY_INLINE_REPLY -> handleInlineReply(appCtx, intent, isRetry = true)
            ACTION_MARK_READ -> handleMarkRead(appCtx, intent)
            ACTION_WATCHDOG_TICK -> handleWatchdogTick(appCtx)
        }
    }

    private fun handleInlineReply(context: Context, intent: Intent, isRetry: Boolean) {
        val notificationId = intent.getIntExtra(EXTRA_NOTIFICATION_ID, -1)
        val conversationId = intent.getStringExtra(EXTRA_CONVERSATION_ID)?.trim().orEmpty()
        val channelType = intent.getStringExtra(EXTRA_CHANNEL_TYPE)?.trim().orEmpty().ifEmpty { "dm" }
        val eventId = intent.getStringExtra(EXTRA_EVENT_ID)?.trim()
        val senderName = intent.getStringExtra(EXTRA_SENDER_NAME)?.trim().orEmpty()
            .ifEmpty { defaultTitle(channelType) }
        val deepLinkRoute = intent.getStringExtra(EXTRA_DEEP_LINK_ROUTE)?.trim().orEmpty()
            .ifEmpty { defaultRoute(channelType, conversationId) }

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

        val replyText = if (isRetry) {
            intent.getStringExtra(EXTRA_RETRY_TEXT)?.trim().orEmpty()
        } else {
            RemoteInput.getResultsFromIntent(intent)
                ?.getCharSequence(KEY_REPLY_TEXT)
                ?.toString()
                ?.trim()
                .orEmpty()
        }
        if (replyText.isEmpty() || conversationId.isEmpty()) {
            return
        }

        val actionId = intent.getStringExtra(EXTRA_ACTION_ID)?.trim().orEmpty()
            .ifEmpty { UUID.randomUUID().toString() }
        val resolvedNotifId = if (notificationId >= 0) {
            notificationId
        } else {
            (conversationId.hashCode() and 0x00FF_FFFF) + 20_000
        }

        val replyCtx = ReplyContext(
            actionId = actionId,
            notificationId = resolvedNotifId,
            conversationId = conversationId,
            channelType = channelType,
            eventId = eventId,
            senderName = senderName,
            replyText = replyText,
            deepLinkRoute = deepLinkRoute,
        )

        if (replyContexts.size >= MAX_TRACKED_CONTEXTS) {
            replyContexts.clear()
        }
        replyContexts[actionId] = replyCtx

        val record = JSONObject().apply {
            put("id", actionId)
            put("type", "quick_reply")
            put("channel_type", channelType)
            put("conversation_id", conversationId)
            put("notification_id", resolvedNotifId)
            if (!eventId.isNullOrEmpty()) {
                put("event_id", eventId)
            }
            put("reply_text", replyText)
            put("queued_at_ms", System.currentTimeMillis())
        }
        appendPendingAction(context, record)

        // Transition shade notification immediately to "Sending..." to stop Android's
        // inline RemoteInput spinner and inform the user delivery is in progress.
        postReplyStatusNotification(
            context = context,
            notificationId = resolvedNotifId,
            channelType = channelType,
            title = senderName,
            statusBody = "Sending…",
            deepLinkRoute = deepLinkRoute,
            ongoing = true,
            timeoutMs = null,
            retryContext = null,
        )

        // Keep broadcast alive with goAsync() under an 8-second watchdog (strictly below
        // Android's 10s BroadcastReceiver ANR ceiling) so live in-process Rust publishing
        // can confirm delivery right away or degrade cleanly to "Unconfirmed" + Retry.
        val pendingResult = goAsync()
        val handle = PendingReplyHandle(ctx = replyCtx, pendingResult = pendingResult)
        inFlightReplies[actionId] = handle
        handle.timeoutFuture = watchdogExecutor.schedule(
            {
                inFlightReplies.remove(actionId, handle)
                if (handle.completed.compareAndSet(false, true)) {
                    postReplyStatusNotification(
                        context = context,
                        notificationId = resolvedNotifId,
                        channelType = channelType,
                        title = senderName,
                        statusBody = "Unconfirmed — tap to open or retry",
                        deepLinkRoute = deepLinkRoute,
                        ongoing = false,
                        timeoutMs = null,
                        retryContext = replyCtx,
                    )
                    try {
                        handle.pendingResult.finish()
                    } catch (_: Throwable) {
                    }
                }
            },
            WATCHDOG_TIMEOUT_MS,
            TimeUnit.MILLISECONDS,
        )

        // Signal live MainActivity / Rust session immediately if running, and enqueue
        // WorkManager catch-up as fallback.
        MainActivity.notifyPendingNotificationAction()
        NotificationCatchUpWorker.enqueueImmediate(context, "quick_reply")
    }

    private fun handleMarkRead(context: Context, intent: Intent) {
        val notificationId = intent.getIntExtra(EXTRA_NOTIFICATION_ID, -1)
        val conversationId = intent.getStringExtra(EXTRA_CONVERSATION_ID)?.trim().orEmpty()
        val channelType = intent.getStringExtra(EXTRA_CHANNEL_TYPE)?.trim().orEmpty().ifEmpty { "dm" }
        val eventId = intent.getStringExtra(EXTRA_EVENT_ID)?.trim()

        if (conversationId.isNotEmpty() || !eventId.isNullOrEmpty()) {
            val record = JSONObject().apply {
                put("id", UUID.randomUUID().toString())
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
            MainActivity.notifyPendingNotificationAction()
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
