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
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import com.nostr.blue.R

/**
 * Pure-AOSP foreground service keeping NIP-53 Nests live audio rooms alive
 * while backgrounded on Android (zero Google Play Services dependencies).
 *
 * Audio & lifecycle invariants:
 * - **Never** mutates `AudioManager.mode` to `MODE_IN_COMMUNICATION` (prevents
 *   hijacking media output from speaker/Bluetooth to the handset earpiece).
 * - Requests audio focus using `AudioAttributes.USAGE_MEDIA` +
 *   `CONTENT_TYPE_SPEECH`, checking strict `== AUDIOFOCUS_REQUEST_GRANTED`.
 * - Holds a timed 4-hour `PARTIAL_WAKE_LOCK` (`4 * 60 * 60 * 1000L` ms).
 * - Monitors Bluetooth/headset route changes via `AudioDeviceCallback`.
 * - Tracks Wi-Fi↔cellular handovers via `ConnectivityManager.NetworkCallback`
 *   using a dedicated `seenInitialNetwork` flag (never `previous != null`) and
 *   emits [ACTION_NETWORK_HANDOVER] recycle broadcasts.
 * - Handles OS-restarted orphan `intent == null` starts safely: calls minimal
 *   `startForeground(...)` within the 5-second FGS contract, then immediately
 *   calls `stopSelf()` so Android 12–15 never throws
 *   `ForegroundServiceDidNotStartInTimeException`.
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
        const val EXTRA_HANDOVER_REASON = "handover_reason"

        const val ACTION_TOGGLE_MUTE = "dev.dioxus.main.PIP_TOGGLE_MUTE"
        const val ACTION_LEAVE = "dev.dioxus.main.PIP_LEAVE"
        const val ACTION_NETWORK_HANDOVER = "dev.dioxus.main.NEST_NETWORK_HANDOVER"

        private const val REQ_CONTENT = 4102
        private const val REQ_MUTE = 4103
        private const val REQ_LEAVE = 4104

        private const val WAKE_LOCK_TIMEOUT_MS = 4L * 60L * 60L * 1000L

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

    private var sessionWakeLock: PowerManager.WakeLock? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus: Boolean = false
    private var audioDeviceCallback: AudioDeviceCallback? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var seenInitialNetwork: Boolean = false
    private var lastTransportTag: String? = null

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                Log.i(TAG, "Audio focus lost permanently")
                hasAudioFocus = false
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                Log.i(TAG, "Audio focus lost transiently")
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                Log.d(TAG, "Audio focus transient duck requested")
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                Log.i(TAG, "Audio focus regained")
                hasAudioFocus = true
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun startForegroundCompat(notification: android.app.Notification, publishing: Boolean) {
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
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)

        // OS-restarted orphan service bailout: fulfill Android's 5s startForeground
        // contract minimally first, then stop immediately so the process never
        // crashes with ForegroundServiceDidNotStartInTimeException.
        if (intent == null) {
            Log.i(TAG, "Null intent on NestForegroundService restart; bailing out cleanly")
            val minimal = NotificationCompat.Builder(this, CHANNEL_ID)
                .setContentTitle("Live Nest Audio")
                .setContentText("Closing inactive audio session")
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setSilent(true)
                .build()
            try {
                startForegroundCompat(minimal, publishing = false)
            } catch (e: Exception) {
                Log.w(TAG, "Minimal startForeground failed during null-intent bailout: ${e.message}")
            }
            stopSelf()
            return START_NOT_STICKY
        }

        val title = intent.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "Live Nest Audio"
        val naddr = intent.getStringExtra(EXTRA_NADDR)?.takeIf { it.isNotBlank() }
        val publishing = intent.getBooleanExtra(EXTRA_PUBLISHING, false)
        val muted = intent.getBooleanExtra(EXTRA_MUTED, true)

        val targetRoute = if (naddr != null) "/$naddr" else "/nests"
        val launchIntent = MainActivity.createInternalRouteIntent(this, targetRoute)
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

        val notification = builder.build()
        try {
            startForegroundCompat(notification, publishing)
        } catch (e: Exception) {
            Log.w(TAG, "Unable to start Nest foreground service: ${e.message}")
            cleanupSessionResources()
            stopSelf()
            return START_NOT_STICKY
        }

        acquireTimedWakeLock()
        requestMediaSpeechAudioFocus()
        registerAudioDeviceMonitor()
        registerNetworkHandoverMonitor()

        return START_NOT_STICKY
    }

    override fun onDestroy() {
        cleanupSessionResources()
        super.onDestroy()
    }

    private fun cleanupSessionResources() {
        unregisterNetworkHandoverMonitor()
        unregisterAudioDeviceMonitor()
        abandonMediaSpeechAudioFocus()
        releaseTimedWakeLock()
    }

    private fun acquireTimedWakeLock() {
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            val existing = sessionWakeLock
            if (existing != null && existing.isHeld) {
                return
            }
            sessionWakeLock = pm.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "nostrblue:NestForegroundAudioSession",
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
            sessionWakeLock?.let { wl ->
                if (wl.isHeld) {
                    wl.release()
                }
            }
        } catch (_: Throwable) {
        } finally {
            sessionWakeLock = null
        }
    }

    private fun requestMediaSpeechAudioFocus() {
        if (hasAudioFocus) return
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            val result = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val attrs = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
                val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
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
                    AudioManager.STREAM_MUSIC,
                    AudioManager.AUDIOFOCUS_GAIN,
                )
            }
            hasAudioFocus = (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
            if (!hasAudioFocus) {
                Log.w(TAG, "Audio focus request not granted (result=$result)")
            }
        } catch (e: Throwable) {
            Log.w(TAG, "Audio focus request failed: ${e.message}")
        }
    }

    private fun abandonMediaSpeechAudioFocus() {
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

    private fun describeAudioDevice(device: AudioDeviceInfo): String {
        val kind = when {
            device.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> "bluetooth_a2dp"
            device.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "bluetooth_sco"
            device.type == AudioDeviceInfo.TYPE_WIRED_HEADSET -> "wired_headset"
            device.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES -> "wired_headphones"
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                device.type == AudioDeviceInfo.TYPE_USB_HEADSET -> "usb_headset"
            device.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "builtin_speaker"
            else -> "type_${device.type}"
        }
        return "$kind(sink=${device.isSink},src=${device.isSource})"
    }

    private fun registerAudioDeviceMonitor() {
        if (audioDeviceCallback != null) return
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            val cb = object : AudioDeviceCallback() {
                override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>) {
                    val summary = addedDevices.joinToString(", ") { describeAudioDevice(it) }
                    Log.i(TAG, "Audio route added: $summary")
                }

                override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>) {
                    val summary = removedDevices.joinToString(", ") { describeAudioDevice(it) }
                    Log.i(TAG, "Audio route removed: $summary")
                }
            }
            am.registerAudioDeviceCallback(cb, null)
            audioDeviceCallback = cb
        } catch (e: Throwable) {
            Log.w(TAG, "AudioDeviceCallback registration failed: ${e.message}")
        }
    }

    private fun unregisterAudioDeviceMonitor() {
        val cb = audioDeviceCallback ?: return
        audioDeviceCallback = null
        try {
            val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            am?.unregisterAudioDeviceCallback(cb)
        } catch (_: Throwable) {
        }
    }

    private fun classifyTransport(caps: NetworkCapabilities?): String {
        if (caps == null) return "unknown"
        return when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
            else -> "other"
        }
    }

    private fun emitNetworkHandover(reason: String) {
        Log.i(TAG, "Emitting Nest network handover recycle event: $reason")
        try {
            val broadcast = Intent(ACTION_NETWORK_HANDOVER)
                .setPackage(packageName)
                .putExtra(EXTRA_HANDOVER_REASON, reason)
            sendBroadcast(broadcast)
        } catch (e: Throwable) {
            Log.w(TAG, "Failed broadcasting network handover: ${e.message}")
        }
    }

    private fun registerNetworkHandoverMonitor() {
        if (networkCallback != null) return
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        seenInitialNetwork = false
        lastTransportTag = null
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                val transport = classifyTransport(cm.getNetworkCapabilities(network))
                if (!seenInitialNetwork) {
                    seenInitialNetwork = true
                    lastTransportTag = transport
                    Log.d(TAG, "Initial Nest network observed: $transport")
                    return
                }
                val prev = lastTransportTag
                lastTransportTag = transport
                emitNetworkHandover("network_available:${prev ?: "none"}->$transport")
            }

            override fun onCapabilitiesChanged(
                network: Network,
                networkCapabilities: NetworkCapabilities,
            ) {
                val transport = classifyTransport(networkCapabilities)
                if (!seenInitialNetwork) {
                    seenInitialNetwork = true
                    lastTransportTag = transport
                    return
                }
                val prev = lastTransportTag
                if (prev != null && prev != transport) {
                    lastTransportTag = transport
                    emitNetworkHandover("transport_switch:$prev->$transport")
                }
            }
        }
        try {
            val request = NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            cm.registerNetworkCallback(request, cb)
            networkCallback = cb
        } catch (e: Throwable) {
            Log.w(TAG, "ConnectivityManager handover callback failed: ${e.message}")
        }
    }

    private fun unregisterNetworkHandoverMonitor() {
        val cb = networkCallback ?: return
        networkCallback = null
        seenInitialNetwork = false
        lastTransportTag = null
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            cm?.unregisterNetworkCallback(cb)
        } catch (_: Throwable) {
        }
    }
}
