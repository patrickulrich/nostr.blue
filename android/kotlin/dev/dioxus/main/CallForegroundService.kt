package dev.dioxus.main

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaPlayer
import android.media.RingtoneManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.Person
import androidx.core.content.ContextCompat
import java.util.Locale

/**
 * Pure-AOSP foreground service managing incoming and active 1:1 / group
 * WebRTC voice & video calls on Android (zero Google Play Services).
 *
 * Key invariants:
 * - Dedicated silenced high-importance `CATEGORY_CALL` channel (`setSound(null, null)`,
 *   `enableVibration(false)`) so [MediaPlayer] exclusively controls ringtone playback.
 * - Incoming ring state starts strictly with `FOREGROUND_SERVICE_TYPE_PHONE_CALL`
 *   (API 34+), plays looped ringtone via [MediaPlayer] with
 *   `AudioAttributes.USAGE_NOTIFICATION_RINGTONE`, posts `CallStyle.forIncomingCall`
 *   with `setFullScreenIntent(...)`, `setTimeoutAfter(60_000L)`, Activity Accept
 *   intent, and Service Decline intent.
 * - Connected state stops ringtone, upgrades FGS type to `PHONE_CALL | MICROPHONE`
 *   (plus `CAMERA` when `isVideo == true` and permission is granted), acquires
 *   `USAGE_VOICE_COMMUNICATION` + `AUDIOFOCUS_GAIN_TRANSIENT`, acquires timed
 *   `PARTIAL_WAKE_LOCK`, switches `AudioManager.MODE_IN_COMMUNICATION`, supports
 *   API 31+ `setCommunicationDevice` guarded by `BLUETOOTH_CONNECT`, and posts
 *   `CallStyle.forOngoingCall`.
 * - Manifest declares `android:stopWithTask="false"`; [onTaskRemoved] preserves
 *   live calls when `MainActivity` is backgrounded/dismissed during PiP.
 */
class CallForegroundService : Service() {

    enum class CallState {
        IDLE,
        RINGING,
        CONNECTED,
    }

    companion object {
        private const val TAG = "CallForegroundService"
        const val CHANNEL_ID = "nostr_blue_active_calls"
        const val NOTIFICATION_ID = 4201

        const val ACTION_RINGING = "dev.dioxus.main.CALL_ACTION_RINGING"
        const val ACTION_CONNECTED = "dev.dioxus.main.CALL_ACTION_CONNECTED"
        const val ACTION_END = "dev.dioxus.main.CALL_ACTION_END"
        const val ACTION_DECLINE = "dev.dioxus.main.CALL_ACTION_DECLINE"
        const val ACTION_ACCEPT_CALL = "dev.dioxus.main.CALL_ACTION_ACCEPT"
        const val ACTION_SET_AUDIO_ROUTE = "dev.dioxus.main.CALL_ACTION_SET_AUDIO_ROUTE"

        const val EXTRA_CALL_ID = "call_id"
        const val EXTRA_PEER_NAME = "peer_name"
        const val EXTRA_IS_VIDEO = "is_video"
        const val EXTRA_AUDIO_ROUTE = "audio_route"
        const val EXTRA_FROM_NOTIFICATION = "from_notification"

        private const val REQ_FULL_SCREEN = 4201
        private const val REQ_ACCEPT = 4202
        private const val REQ_DECLINE = 4203
        private const val REQ_HANGUP = 4204
        private const val REQ_OPEN_TO_UNLOCK = 4205

        private const val RING_TIMEOUT_MS = 60_000L
        private const val WAKE_LOCK_TIMEOUT_MS = 4L * 60L * 60L * 1000L

        @Volatile
        private var activeInstance: CallForegroundService? = null

        @Volatile
        private var currentState: CallState = CallState.IDLE

        fun isCallActive(): Boolean = currentState != CallState.IDLE

        fun isRinging(): Boolean = currentState == CallState.RINGING

        fun stopRingtoneOnly() {
            activeInstance?.stopRingtone()
        }

        fun ensureChannel(context: Context) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                    ?: return
                if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                    val channel = NotificationChannel(
                        CHANNEL_ID,
                        "Active & Incoming Calls",
                        NotificationManager.IMPORTANCE_HIGH,
                    ).apply {
                        description = "Incoming call alerts and active voice/video call controls"
                        setSound(null, null)
                        enableVibration(false)
                        setShowBadge(false)
                        lockscreenVisibility = Notification.VISIBILITY_PRIVATE
                    }
                    nm.createNotificationChannel(channel)
                }
            }
        }

        /**
         * Switch active voice-call audio route safely on API 31+ (`setCommunicationDevice`)
         * and legacy APIs (`isSpeakerphoneOn` / Bluetooth SCO).
         */
        fun applyAudioRoute(context: Context, route: String) {
            val normalized = route.trim().lowercase(Locale.ROOT)
            val am = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    val hasBluetoothPermission = ContextCompat.checkSelfPermission(
                        context,
                        Manifest.permission.BLUETOOTH_CONNECT,
                    ) == PackageManager.PERMISSION_GRANTED
                    val devices = am.availableCommunicationDevices
                    val targetDevice: AudioDeviceInfo? = when (normalized) {
                        "speaker" -> devices.firstOrNull {
                            it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER
                        }
                        "earpiece" -> devices.firstOrNull {
                            it.type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
                        }
                        "bluetooth" -> {
                            if (!hasBluetoothPermission) {
                                Log.w(TAG, "BLUETOOTH_CONNECT not granted; skipping Bluetooth audio route")
                                null
                            } else {
                                devices.firstOrNull {
                                    it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
                                        it.type == AudioDeviceInfo.TYPE_BLE_HEADSET
                                }
                            }
                        }
                        "wired", "headset" -> devices.firstOrNull {
                            it.type == AudioDeviceInfo.TYPE_WIRED_HEADSET ||
                                it.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
                                it.type == AudioDeviceInfo.TYPE_USB_HEADSET
                        }
                        "auto", "default" -> {
                            am.clearCommunicationDevice()
                            return
                        }
                        else -> null
                    }
                    if (targetDevice != null) {
                        val applied = am.setCommunicationDevice(targetDevice)
                        if (!applied) {
                            Log.w(TAG, "setCommunicationDevice returned false for route=$normalized")
                        }
                    } else if (normalized == "earpiece") {
                        am.clearCommunicationDevice()
                    }
                } else {
                    @Suppress("DEPRECATION")
                    when (normalized) {
                        "speaker" -> {
                            try {
                                am.stopBluetoothSco()
                                am.isBluetoothScoOn = false
                            } catch (_: Throwable) {}
                            am.isSpeakerphoneOn = true
                        }
                        "bluetooth" -> {
                            am.isSpeakerphoneOn = false
                            try {
                                am.startBluetoothSco()
                                am.isBluetoothScoOn = true
                            } catch (e: Throwable) {
                                Log.w(TAG, "Legacy Bluetooth SCO route failed: ${e.message}")
                            }
                        }
                        "earpiece", "wired", "headset", "auto", "default" -> {
                            try {
                                am.stopBluetoothSco()
                                am.isBluetoothScoOn = false
                            } catch (_: Throwable) {}
                            am.isSpeakerphoneOn = false
                        }
                    }
                }
            } catch (e: Throwable) {
                Log.w(TAG, "applyAudioRoute($normalized) failed: ${e.message}")
            }
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var ringtonePlayer: MediaPlayer? = null
    private var callWakeLock: PowerManager.WakeLock? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus: Boolean = false
    private var activeCallId: String = ""
    private var activePeerName: String = "Call"
    private var activeIsVideo: Boolean = false

    private val ringTimeoutRunnable = Runnable {
        if (currentState == CallState.RINGING) {
            Log.i(TAG, "Incoming call ring timed out after 60s; stopping service")
            cleanupCallResources()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
    }

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS,
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                hasAudioFocus = false
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasAudioFocus = true
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        activeInstance = this
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun startForegroundRinging(notification: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL,
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun startForegroundConnected(notification: Notification, isVideo: Boolean) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            var fgsType = ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL
            val hasRecordAudio = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.RECORD_AUDIO,
            ) == PackageManager.PERMISSION_GRANTED
            if (hasRecordAudio) {
                fgsType = fgsType or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            }
            if (isVideo) {
                val hasCamera = ContextCompat.checkSelfPermission(
                    this,
                    Manifest.permission.CAMERA,
                ) == PackageManager.PERMISSION_GRANTED
                if (hasCamera) {
                    fgsType = fgsType or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
                }
            }
            try {
                startForeground(NOTIFICATION_ID, notification, fgsType)
            } catch (e: SecurityException) {
                if (fgsType == ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL) {
                    throw e
                }
                Log.w(
                    TAG,
                    "startForeground failed with fgsType=$fgsType (${e.message}); falling back to PHONE_CALL",
                )
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL,
                )
            }
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)

        // OS-restarted orphan service bailout: satisfy Android's 5s startForeground
        // contract minimally first, then stop cleanly.
        if (intent == null) {
            Log.i(TAG, "Null intent on CallForegroundService restart; stopping cleanly")
            val minimal = NotificationCompat.Builder(this, CHANNEL_ID)
                .setContentTitle("Call")
                .setContentText("Ending inactive call session")
                .setSmallIcon(android.R.drawable.stat_sys_phone_call)
                .setSilent(true)
                .build()
            try {
                startForegroundRinging(minimal)
            } catch (e: Throwable) {
                Log.w(TAG, "Minimal startForeground failed during null-intent bailout: ${e.message}")
            }
            cleanupCallResources()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        when (intent.action) {
            ACTION_RINGING -> handleRinging(intent)
            ACTION_CONNECTED -> handleConnected(intent)
            ACTION_SET_AUDIO_ROUTE -> {
                val route = intent.getStringExtra(EXTRA_AUDIO_ROUTE)?.trim().orEmpty()
                if (route.isNotEmpty()) {
                    applyAudioRoute(this, route)
                }
            }
            ACTION_DECLINE -> {
                val callId = intent.getStringExtra(EXTRA_CALL_ID) ?: activeCallId
                cleanupCallResources()
                MainActivity.dispatchNativeCallAction("decline", callId)
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            ACTION_END -> {
                val callId = intent.getStringExtra(EXTRA_CALL_ID) ?: activeCallId
                val fromNotif = intent.getBooleanExtra(EXTRA_FROM_NOTIFICATION, false)
                cleanupCallResources()
                if (fromNotif) {
                    MainActivity.dispatchNativeCallAction("hangup", callId)
                }
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            else -> {
                Log.w(TAG, "Ignoring unknown CallForegroundService action: ${intent.action}")
                if (currentState == CallState.IDLE) {
                    stopSelf()
                }
            }
        }

        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        val rootComponent = rootIntent?.component?.className
        if (currentState == CallState.RINGING || currentState == CallState.CONNECTED) {
            // Preserve active call service when MainActivity is swiped or reclaimed
            // while backgrounded or in Picture-in-Picture mode.
            Log.i(
                TAG,
                "Preserving active call ($currentState) across onTaskRemoved(component=$rootComponent)",
            )
            return
        }
        Log.d(TAG, "No active call on onTaskRemoved(component=$rootComponent); stopping service")
        cleanupCallResources()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        cleanupCallResources()
        if (activeInstance === this) {
            activeInstance = null
        }
        super.onDestroy()
    }

    private fun isPrivacyLocked(): Boolean {
        return try {
            BiometricLockHelper.isLockedForNotificationRedaction(this)
        } catch (_: Throwable) {
            true
        }
    }

    private fun handleRinging(intent: Intent) {
        val callId = intent.getStringExtra(EXTRA_CALL_ID)?.trim().orEmpty()
        val rawCaller = intent.getStringExtra(EXTRA_PEER_NAME)?.trim().orEmpty()
        val isVideo = intent.getBooleanExtra(EXTRA_IS_VIDEO, false)

        activeCallId = callId
        activePeerName = rawCaller.ifEmpty { "Incoming call" }
        activeIsVideo = isVideo
        currentState = CallState.RINGING

        val locked = isPrivacyLocked()
        val fallbackTitle = if (isVideo) "Incoming video call" else "Incoming call"
        val displayName = if (locked) fallbackTitle else rawCaller.ifEmpty { fallbackTitle }
        val caller = Person.Builder()
            .setName(displayName)
            .setImportant(true)
            .build()

        val openAppIntent = MainActivity.createInternalRouteIntent(this, "/dms")
        val fullScreenPi = PendingIntent.getActivity(
            this,
            REQ_FULL_SCREEN,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val declineIntent = Intent(this, CallForegroundService::class.java).apply {
            action = ACTION_DECLINE
            putExtra(EXTRA_CALL_ID, callId)
        }
        val declinePi = PendingIntent.getService(
            this,
            REQ_DECLINE,
            declineIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        // P0-25: Redacted public version shown on the lockscreen even for previously
        // created NotificationChannels whose channel-level lockscreenVisibility is immutable.
        val publicVersion = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_phone_call)
            .setContentTitle(fallbackTitle)
            .setContentText("Unlock to answer")
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(true)
            .setSilent(true)
            .setTimeoutAfter(RING_TIMEOUT_MS)
            .setContentIntent(fullScreenPi)
            .build()

        val notificationBuilder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_phone_call)
            .setContentTitle(displayName)
            .setContentText(
                if (locked) {
                    "Unlock to answer"
                } else if (isVideo) {
                    "Incoming video call"
                } else {
                    "Incoming voice call"
                },
            )
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setVisibility(
                if (locked) {
                    NotificationCompat.VISIBILITY_PRIVATE
                } else {
                    NotificationCompat.VISIBILITY_PUBLIC
                },
            )
            .setPublicVersion(publicVersion)
            .setOngoing(true)
            .setSilent(true)
            .setTimeoutAfter(RING_TIMEOUT_MS)
            .setContentIntent(fullScreenPi)
            .setFullScreenIntent(fullScreenPi, true)

        if (locked) {
            // P0-25: Omit direct ACTION_ACCEPT_CALL acceptPi when Privacy Lock is
            // active; route tapping to open the locked app so user must unlock first.
            val openToUnlockPi = PendingIntent.getActivity(
                this,
                REQ_OPEN_TO_UNLOCK,
                MainActivity.createInternalRouteIntent(this, "/dms"),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            notificationBuilder
                .addAction(0, "Open to unlock", openToUnlockPi)
                .addAction(0, "Decline", declinePi)
        } else {
            val acceptIntent = MainActivity.createCallActionIntent(
                this,
                ACTION_ACCEPT_CALL,
                callId,
                isVideo,
            )
            val acceptPi = PendingIntent.getActivity(
                this,
                REQ_ACCEPT,
                acceptIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            notificationBuilder.setStyle(
                NotificationCompat.CallStyle.forIncomingCall(caller, declinePi, acceptPi)
                    .setIsVideo(isVideo),
            )
        }

        val notification = notificationBuilder.build()

        try {
            startForegroundRinging(notification)
        } catch (e: Throwable) {
            Log.w(TAG, "Unable to start incoming call foreground service: ${e.message}")
            cleanupCallResources()
            stopSelf()
            return
        }

        startRingtone()
        mainHandler.removeCallbacks(ringTimeoutRunnable)
        mainHandler.postDelayed(ringTimeoutRunnable, RING_TIMEOUT_MS)
    }

    private fun handleConnected(intent: Intent) {
        val callId = intent.getStringExtra(EXTRA_CALL_ID)?.trim().orEmpty()
        val rawPeer = intent.getStringExtra(EXTRA_PEER_NAME)?.trim().orEmpty()
        val isVideo = intent.getBooleanExtra(EXTRA_IS_VIDEO, false)

        mainHandler.removeCallbacks(ringTimeoutRunnable)
        stopRingtone()

        activeCallId = callId.ifEmpty { activeCallId }
        activePeerName = rawPeer.ifEmpty { activePeerName.ifEmpty { "Active call" } }
        activeIsVideo = isVideo
        currentState = CallState.CONNECTED

        val locked = isPrivacyLocked()
        val fallbackTitle = if (isVideo) "Active video call" else "Active call"
        val displayName = if (locked) fallbackTitle else activePeerName.ifEmpty { fallbackTitle }
        val peerPerson = Person.Builder()
            .setName(displayName)
            .setImportant(true)
            .build()

        val openAppIntent = MainActivity.createInternalRouteIntent(this, "/dms")
        val contentPi = PendingIntent.getActivity(
            this,
            REQ_FULL_SCREEN,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val hangupIntent = Intent(this, CallForegroundService::class.java).apply {
            action = ACTION_END
            putExtra(EXTRA_CALL_ID, activeCallId)
            putExtra(EXTRA_FROM_NOTIFICATION, true)
        }
        val hangupPi = PendingIntent.getService(
            this,
            REQ_HANGUP,
            hangupIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val publicVersion = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_phone_call)
            .setContentTitle(fallbackTitle)
            .setContentText(if (isVideo) "Video call in progress" else "Voice call in progress")
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(true)
            .setSilent(true)
            .setContentIntent(contentPi)
            .build()

        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_phone_call)
            .setContentTitle(displayName)
            .setContentText(if (isVideo) "Video call in progress" else "Voice call in progress")
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setVisibility(
                if (locked) {
                    NotificationCompat.VISIBILITY_PRIVATE
                } else {
                    NotificationCompat.VISIBILITY_PUBLIC
                },
            )
            .setPublicVersion(publicVersion)
            .setOngoing(true)
            .setSilent(true)
            .setUsesChronometer(true)
            .setContentIntent(contentPi)
            .setStyle(
                NotificationCompat.CallStyle.forOngoingCall(peerPerson, hangupPi)
                    .setIsVideo(isVideo),
            )
            .build()

        try {
            startForegroundConnected(notification, isVideo)
        } catch (e: Throwable) {
            Log.w(TAG, "Unable to upgrade call foreground service: ${e.message}")
            cleanupCallResources()
            stopSelf()
            return
        }

        acquireTimedWakeLock()
        requestVoiceCallAudioFocus()
        configureCommunicationAudioMode(isVideo)
    }

    private fun startRingtone() {
        stopRingtone()
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            if (am != null && am.ringerMode != AudioManager.RINGER_MODE_NORMAL) {
                return
            }
            val uri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
                ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION)
                ?: return
            val player = MediaPlayer().apply {
                setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build(),
                )
                setDataSource(this@CallForegroundService, uri)
                isLooping = true
                prepare()
                start()
            }
            ringtonePlayer = player
        } catch (e: Throwable) {
            Log.w(TAG, "Ringtone MediaPlayer startup failed: ${e.message}")
            stopRingtone()
        }
    }

    private fun stopRingtone() {
        val player = ringtonePlayer ?: return
        ringtonePlayer = null
        try {
            if (player.isPlaying) {
                player.stop()
            }
        } catch (_: Throwable) {}
        try {
            player.reset()
        } catch (_: Throwable) {}
        try {
            player.release()
        } catch (_: Throwable) {}
    }

    private fun acquireTimedWakeLock() {
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            val existing = callWakeLock
            if (existing != null && existing.isHeld) {
                return
            }
            callWakeLock = pm.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "nostrblue:CallForegroundSession",
            ).apply {
                setReferenceCounted(false)
                acquire(WAKE_LOCK_TIMEOUT_MS)
            }
        } catch (e: Throwable) {
            Log.w(TAG, "Timed WakeLock acquire failed: ${e.message}")
        }
    }

    private fun releaseTimedWakeLock() {
        try {
            callWakeLock?.let { wl ->
                if (wl.isHeld) {
                    wl.release()
                }
            }
        } catch (_: Throwable) {
        } finally {
            callWakeLock = null
        }
    }

    private fun requestVoiceCallAudioFocus() {
        if (hasAudioFocus) return
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            val result = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val attrs = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
                val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                    .setAudioAttributes(attrs)
                    .setAcceptsDelayedFocusGain(false)
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(audioFocusListener)
                    .build()
                audioFocusRequest = req
                am.requestAudioFocus(req)
            } else {
                @Suppress("DEPRECATION")
                am.requestAudioFocus(
                    audioFocusListener,
                    AudioManager.STREAM_VOICE_CALL,
                    AudioManager.AUDIOFOCUS_GAIN_TRANSIENT,
                )
            }
            hasAudioFocus = (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        } catch (e: Throwable) {
            Log.w(TAG, "Voice call audio focus request failed: ${e.message}")
        }
    }

    private fun abandonVoiceCallAudioFocus() {
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                audioFocusRequest?.let { req ->
                    am.abandonAudioFocusRequest(req)
                }
            } else {
                @Suppress("DEPRECATION")
                am.abandonAudioFocus(audioFocusListener)
            }
        } catch (_: Throwable) {
        } finally {
            audioFocusRequest = null
            hasAudioFocus = false
        }
    }

    private fun configureCommunicationAudioMode(isVideo: Boolean) {
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            am.mode = AudioManager.MODE_IN_COMMUNICATION
            if (isVideo) {
                applyAudioRoute(this, "speaker")
            }
        } catch (e: Throwable) {
            Log.w(TAG, "Failed setting MODE_IN_COMMUNICATION: ${e.message}")
        }
    }

    private fun restoreNormalAudioMode() {
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                try {
                    am.clearCommunicationDevice()
                } catch (_: Throwable) {}
            } else {
                @Suppress("DEPRECATION")
                try {
                    am.stopBluetoothSco()
                    am.isBluetoothScoOn = false
                    am.isSpeakerphoneOn = false
                } catch (_: Throwable) {}
            }
            am.mode = AudioManager.MODE_NORMAL
        } catch (e: Throwable) {
            Log.w(TAG, "Failed restoring MODE_NORMAL: ${e.message}")
        }
    }

    private fun cleanupCallResources() {
        mainHandler.removeCallbacks(ringTimeoutRunnable)
        stopRingtone()
        abandonVoiceCallAudioFocus()
        restoreNormalAudioMode()
        releaseTimedWakeLock()
        currentState = CallState.IDLE
        activeCallId = ""
        activePeerName = "Call"
        activeIsVideo = false
        MainActivity.onCallServiceStopped()
    }
}
