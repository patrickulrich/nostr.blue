package dev.dioxus.main

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.media.audiofx.LoudnessEnhancer
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Metadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.database.StandaloneDatabaseProvider
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSourceBitmapLoader
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.cache.CacheDataSource
import androidx.media3.datasource.cache.LeastRecentlyUsedCacheEvictor
import androidx.media3.datasource.cache.SimpleCache
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.SeekParameters
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.extractor.DefaultExtractorsFactory
import androidx.media3.extractor.metadata.icy.IcyInfo
import androidx.media3.session.CommandButton
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import com.google.common.collect.ImmutableList
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelChildren
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.lang.ref.WeakReference
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicReference

private const val AUDIO_TAG = "NativeAudio"

data class NativeQueueItem(
    val id: String,
    val title: String,
    val artist: String,
    val album: String?,
    val mediaUrl: String,
    val albumArtUrl: String?,
    val durationSeconds: Double?,
    val isLiveStream: Boolean,
    val isPodcast: Boolean,
    val startPositionMs: Long = 0L,
    val isHls: Boolean = false,
    val contentTypeSpeech: Boolean = isPodcast
)

object NativeAudioBridge {
    const val ACTION_PLAY = "com.nostr.blue.media.PLAY"
    const val ACTION_PAUSE = "com.nostr.blue.media.PAUSE"
    const val ACTION_NEXT = "com.nostr.blue.media.NEXT"
    const val ACTION_PREVIOUS = "com.nostr.blue.media.PREVIOUS"
    const val ACTION_STOP = "com.nostr.blue.media.STOP"

    const val CMD_REWIND_15 = "com.nostr.blue.cmd.REWIND_15"
    const val CMD_FORWARD_30 = "com.nostr.blue.cmd.FORWARD_30"
    const val CMD_CYCLE_SPEED = "com.nostr.blue.cmd.CYCLE_SPEED"

    private val speedCycleSteps = floatArrayOf(1.0f, 1.25f, 1.5f, 1.75f, 2.0f)

    private val scopeJob = SupervisorJob()
    private val scope = CoroutineScope(scopeJob + Dispatchers.IO)

    private val queue = mutableListOf<NativeQueueItem>()
    private var player: ExoPlayer? = null
    @Volatile
    var mediaLibrarySession: MediaLibraryService.MediaLibrarySession? = null
        private set
    private var mediaCache: SimpleCache? = null
    private var loudnessEnhancer: LoudnessEnhancer? = null
    private var currentIndex: Int = 0
    private var playWhenReady: Boolean = false
    private var desiredPlaybackSpeed: Float = 1.0f
    private var desiredRepeatMode: Int = Player.REPEAT_MODE_OFF
    private var desiredShuffleEnabled: Boolean = false
    private var skipSilenceEnabled: Boolean = false
    private var voiceBoostEnabled: Boolean = false
    private var currentAudioContentType: Int = C.AUDIO_CONTENT_TYPE_MUSIC

    // Live ICY / ID3 stream track metadata mirrored into `getSnapshot()`.
    private val liveNowPlayingTitle = AtomicReference<String?>(null)
    private val liveNowPlayingArtist = AtomicReference<String?>(null)

    @Volatile
    private var pendingPrepare: Boolean = false
    private val lastError = AtomicReference<String?>(null)
    private var appContext: Context? = null
    private var serviceRef: WeakReference<MediaPlaybackService>? = null
    private val mainHandler = Handler(Looper.getMainLooper())

    private fun <T> runOnMainThread(block: () -> T): T {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            return block()
        }
        var result: T? = null
        var exception: Exception? = null
        val latch = CountDownLatch(1)
        mainHandler.post {
            try {
                result = block()
            } catch (e: Exception) {
                exception = e
            } finally {
                latch.countDown()
            }
        }
        latch.await()
        exception?.let { throw it }
        @Suppress("UNCHECKED_CAST")
        return result as T
    }

    private data class ParsedQueueResult(
        val items: List<NativeQueueItem>,
        val adjustedStartIndex: Int
    )

    @Synchronized
    fun attachService(service: MediaPlaybackService) {
        serviceRef = WeakReference(service)
        ensureInitialized(service.applicationContext)
        val player = ensurePlayer()
        if (mediaLibrarySession == null) {
            mediaLibrarySession = buildSession(service, player)
        }
        service.addSession(mediaLibrarySession!!)
        if (pendingPrepare) {
            pendingPrepare = false
            if (queue.isNotEmpty()) {
                prepareCurrent(playWhenReady)
            }
        }
    }

    @Synchronized
    fun detachService(service: MediaPlaybackService) {
        if (serviceRef?.get() === service) {
            serviceRef = null
            // Cancel only child coroutines (e.g. in-flight searches) without
            // permanently cancelling `scopeJob` so subsequent MediaPlaybackService
            // lifetimes keep `scope` and Android Auto `onSearch` functional.
            scopeJob.cancelChildren()
        }
    }

    /** True while MediaPlaybackService is attached with active or pending playback. */
    @Synchronized
    fun isForegroundServiceActive(): Boolean {
        if (serviceRef?.get() == null) return false
        if (playWhenReady || pendingPrepare) return true
        return Looper.myLooper() == Looper.getMainLooper() && (player?.isPlaying == true)
    }

    @Synchronized
    fun ensureInitialized(context: Context) {
        if (appContext == null) {
            appContext = context.applicationContext
        }
    }

    private fun ensureServiceStarted(context: Context) {
        ensureInitialized(context)
        try {
            val intent = Intent(context, MediaPlaybackService::class.java)
            ContextCompat.startForegroundService(context, intent)
        } catch (_: Exception) {}
    }

    /** Notify any connected MediaLibrarySession browsers that a parent node updated. */
    @Suppress("UnstableApiUsage")
    fun notifyBrowseChildrenChanged(parentId: String, itemCount: Int = Int.MAX_VALUE) {
        mainHandler.post {
            try {
                mediaLibrarySession?.notifyChildrenChanged(parentId, itemCount, null)
            } catch (_: Exception) {}
        }
    }

    fun handleCustomCommand(action: String): Boolean {
        return when (action) {
            CMD_REWIND_15 -> {
                val p = player ?: return false
                p.seekTo((p.currentPosition - 15_000L).coerceAtLeast(0L))
                true
            }
            CMD_FORWARD_30 -> {
                val p = player ?: return false
                val dur = p.duration
                val target = if (dur > 0L) (p.currentPosition + 30_000L).coerceAtMost(dur) else p.currentPosition + 30_000L
                p.seekTo(target)
                true
            }
            CMD_CYCLE_SPEED -> {
                val current = queue.getOrNull(currentIndex)
                if (current != null && current.contentTypeSpeech && !current.isLiveStream) {
                    val idx = speedCycleSteps.indexOfFirst { kotlin.math.abs(it - desiredPlaybackSpeed) < 0.05f }
                    val next = speedCycleSteps[(idx + 1) % speedCycleSteps.size]
                    desiredPlaybackSpeed = next
                    player?.setPlaybackSpeed(next)
                }
                true
            }
            else -> false
        }
    }

    fun setQueue(context: Context, queueJson: String, startIndex: Int, playWhenReady: Boolean): String {
        return runOnMainThread {
            try {
                val parsed = parseQueue(queueJson, startIndex)
                val newItems = parsed.items
                val newIndex = parsed.adjustedStartIndex.coerceIn(0, (newItems.size - 1).coerceAtLeast(0))
                val prevPlayer = player
                val prevQueue = queue.toList()
                val prevIndex = prevPlayer?.currentMediaItemIndex ?: currentIndex
                val prevActive = prevQueue.getOrNull(prevIndex)
                val newActive = newItems.getOrNull(newIndex)

                val canDiffInPlace = prevPlayer != null &&
                    prevPlayer.playbackState != Player.STATE_IDLE &&
                    prevPlayer.mediaItemCount == prevQueue.size &&
                    serviceRef?.get() != null &&
                    !pendingPrepare &&
                    prevActive != null &&
                    newActive != null &&
                    newActive.id == prevActive.id &&
                    newActive.mediaUrl == prevActive.mediaUrl &&
                    newActive.startPositionMs == 0L

                if (canDiffInPlace) {
                    queue.clear()
                    queue.addAll(newItems)
                    currentIndex = newIndex
                    this.playWhenReady = playWhenReady
                    lastError.set(null)

                    // Mutate surrounding queue items in-place around the active item without
                    // calling setMediaItems() or prepare(), preserving currentPosition seamlessly.
                    val oldCount = prevPlayer!!.mediaItemCount
                    if (prevIndex + 1 < oldCount) {
                        prevPlayer.removeMediaItems(prevIndex + 1, oldCount)
                    }
                    if (prevIndex > 0) {
                        prevPlayer.removeMediaItems(0, prevIndex)
                    }
                    if (newIndex > 0) {
                        val prefix = newItems.subList(0, newIndex).map(::buildMediaItem)
                        prevPlayer.addMediaItems(0, prefix)
                    }
                    if (newIndex + 1 < newItems.size) {
                        val suffix = newItems.subList(newIndex + 1, newItems.size).map(::buildMediaItem)
                        prevPlayer.addMediaItems(newIndex + 1, suffix)
                    }
                    prevPlayer.playWhenReady = playWhenReady
                    applyTrackAttributesAndLayout(newActive)
                    Log.d(AUDIO_TAG, "setQueue in-place diff: active=${newActive!!.id} prevIdx=$prevIndex newIdx=$newIndex size=${newItems.size} posMs=${prevPlayer.currentPosition}")
                    return@runOnMainThread "ok"
                }

                queue.clear()
                queue.addAll(newItems)
                currentIndex = newIndex
                this.playWhenReady = playWhenReady
                lastError.set(null)
                clearLiveMetadata()
                if (queue.isEmpty()) {
                    resetSnapshotState()
                    pendingPrepare = false
                    releasePlayer()
                } else {
                    ensureInitialized(context)
                    ensureServiceStarted(context)
                    if (serviceRef?.get() != null) {
                        pendingPrepare = false
                        prepareCurrent(this.playWhenReady)
                    } else {
                        pendingPrepare = true
                    }
                }
                "ok"
            } catch (e: Exception) {
                Log.e(AUDIO_TAG, "setQueue failed", e)
                "error:${e.message}"
            }
        }
    }

    fun play(context: Context): String = runOnMainThread {
        try {
            if (queue.isEmpty()) return@runOnMainThread "ok"
            ensureInitialized(context)
            ensureServiceStarted(context)
            val p = player
            if (p == null) {
                if (serviceRef?.get() != null) {
                    pendingPrepare = false
                    prepareCurrent(true)
                } else {
                    playWhenReady = true
                    pendingPrepare = true
                }
                return@runOnMainThread "ok"
            }
            if (!p.isPlaying) {
                p.play()
            }
            playWhenReady = true
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "play failed", e)
            "error:${e.message}"
        }
    }

    fun pause(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            playWhenReady = false
            player?.takeIf { it.isPlaying }?.pause()
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "pause failed", e)
            "error:${e.message}"
        }
    }

    fun stop(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            playWhenReady = false
            pendingPrepare = false
            clearLiveMetadata()
            releasePlayer()
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "stop failed", e)
            "error:${e.message}"
        }
    }

    fun skipNext(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            if (queue.isEmpty()) return@runOnMainThread "ok"
            player?.seekToNext()
            currentIndex = player?.currentMediaItemIndex ?: currentIndex
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "skipNext failed", e)
            "error:${e.message}"
        }
    }

    fun skipPrevious(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            if (queue.isEmpty()) return@runOnMainThread "ok"
            val currentPosition = player?.currentPosition ?: 0
            if (currentPosition > 3_000) {
                player?.seekTo(0)
            } else {
                player?.seekToPrevious()
            }
            currentIndex = player?.currentMediaItemIndex ?: currentIndex
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "skipPrevious failed", e)
            "error:${e.message}"
        }
    }

    fun seekTo(context: Context, positionMs: Long): String = runOnMainThread {
        try {
            ensureInitialized(context)
            val targetMs = positionMs.coerceAtLeast(0L)
            player?.seekTo(targetMs)
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "seekTo failed", e)
            "error:${e.message}"
        }
    }

    private fun effectiveSpeedFor(item: NativeQueueItem?): Float {
        return if (item != null && item.contentTypeSpeech && !item.isLiveStream) {
            desiredPlaybackSpeed
        } else {
            1.0f
        }
    }

    fun setPlaybackSpeed(context: Context, speed: Float): String = runOnMainThread {
        try {
            ensureInitialized(context)
            desiredPlaybackSpeed = speed.coerceIn(0.5f, 3.0f)
            val current = queue.getOrNull(currentIndex)
            player?.setPlaybackSpeed(effectiveSpeedFor(current))
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setPlaybackSpeed failed", e)
            "error:${e.message}"
        }
    }

    fun setSkipSilence(context: Context, enabled: Boolean): String = runOnMainThread {
        try {
            ensureInitialized(context)
            skipSilenceEnabled = enabled
            applySpeechDsp(queue.getOrNull(currentIndex))
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setSkipSilence failed", e)
            "error:${e.message}"
        }
    }

    fun setVoiceBoost(context: Context, enabled: Boolean): String = runOnMainThread {
        try {
            ensureInitialized(context)
            voiceBoostEnabled = enabled
            applySpeechDsp(queue.getOrNull(currentIndex))
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setVoiceBoost failed", e)
            "error:${e.message}"
        }
    }

    fun setVolume(context: Context, volume: Float): String = runOnMainThread {
        try {
            ensureInitialized(context)
            player?.setVolume(volume.coerceIn(0f, 1f))
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setVolume failed", e)
            "error:${e.message}"
        }
    }

    @JvmStatic
    fun setRepeatMode(context: Context, mode: Int): String = runOnMainThread {
        try {
            ensureInitialized(context)
            val clamped = when (mode) {
                Player.REPEAT_MODE_ONE -> Player.REPEAT_MODE_ONE
                Player.REPEAT_MODE_ALL -> Player.REPEAT_MODE_ALL
                else -> Player.REPEAT_MODE_OFF
            }
            desiredRepeatMode = clamped
            val isPodcast = queue.getOrNull(currentIndex)?.isPodcast == true
            player?.repeatMode = if (isPodcast) Player.REPEAT_MODE_OFF else clamped
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setRepeatMode failed", e)
            "error:${e.message}"
        }
    }

    @JvmStatic
    fun setShuffleEnabled(context: Context, enabled: Boolean): String = runOnMainThread {
        try {
            ensureInitialized(context)
            desiredShuffleEnabled = enabled
            val isPodcast = queue.getOrNull(currentIndex)?.isPodcast == true
            player?.shuffleModeEnabled = if (isPodcast) false else enabled
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "setShuffleEnabled failed", e)
            "error:${e.message}"
        }
    }

    fun clearQueue(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            queue.clear()
            resetSnapshotState()
            clearLiveMetadata()
            pendingPrepare = false
            releasePlayer()
            "ok"
        } catch (e: Exception) {
            Log.e(AUDIO_TAG, "clearQueue failed", e)
            "error:${e.message}"
        }
    }

    fun getSnapshot(context: Context): String = runOnMainThread {
        try {
            ensureInitialized(context)
            val p = player
            val snapshotIsPlaying = p?.isPlaying == true || (p?.playbackState == Player.STATE_BUFFERING && playWhenReady)
            val snapshotIsBuffering = p?.playbackState == Player.STATE_BUFFERING
            val snapshotCurrentTime = (p?.currentPosition ?: 0) / 1000.0
            val snapshotDuration = (p?.duration?.takeIf { it > 0 } ?: 0) / 1000.0
            JSONObject().apply {
                put("queue_len", queue.size)
                put("current_index", p?.currentMediaItemIndex ?: currentIndex)
                put("is_playing", snapshotIsPlaying)
                put("is_buffering", snapshotIsBuffering)
                put("current_time", snapshotCurrentTime)
                put("duration", snapshotDuration)
                put("playback_error", lastError.get())
                lastDspError.get()?.let { put("dsp_error", it) }
                liveNowPlayingTitle.get()?.let { put("now_playing_title", it) }
                liveNowPlayingArtist.get()?.let { put("now_playing_artist", it) }
            }.toString()
        } catch (e: Exception) {
            JSONObject().put("playback_error", e.message ?: "snapshot_failed").toString()
        }
    }

    @Suppress("UnstableApiUsage")
    private fun ensureMediaCache(context: Context): SimpleCache? {
        mediaCache?.let { return it }
        return try {
            val cacheDir = File(context.cacheDir, "nostr_blue_media_lru")
            val evictor = LeastRecentlyUsedCacheEvictor(100L * 1024L * 1024L)
            val dbProvider = StandaloneDatabaseProvider(context)
            SimpleCache(cacheDir, evictor, dbProvider).also { mediaCache = it }
        } catch (e: Exception) {
            Log.w(AUDIO_TAG, "Streaming SimpleCache init failed; continuing uncached", e)
            null
        }
    }

    @Suppress("UnstableApiUsage")
    private fun ensurePlayer(): ExoPlayer {
        player?.let { return it }
        val context = appContext ?: throw IllegalStateException("Not initialized")
        val audioAttributes = AudioAttributes.Builder()
            .setContentType(currentAudioContentType)
            .setUsage(C.USAGE_MEDIA)
            .build()
        val okHttpDataSourceFactory = OkHttpDataSource.Factory(
            okhttp3.Call.Factory { request -> MainActivity.getMediaHttpClient().newCall(request) }
        )
        val upstreamFactory = DefaultDataSource.Factory(context, okHttpDataSourceFactory)
        val dataSourceFactory: DataSource.Factory = ensureMediaCache(context)?.let { cache ->
            CacheDataSource.Factory()
                .setCache(cache)
                .setUpstreamDataSourceFactory(upstreamFactory)
                .setFlags(CacheDataSource.FLAG_IGNORE_CACHE_ON_ERROR)
        } ?: upstreamFactory

        val extractorsFactory = DefaultExtractorsFactory()
            .setConstantBitrateSeekingEnabled(true)

        val mediaSourceFactory = DefaultMediaSourceFactory(dataSourceFactory, extractorsFactory)
        val loadControl = DefaultLoadControl.Builder()
            .setBackBuffer(300_000, true)
            .build()

        val p = ExoPlayer.Builder(context)
            .setMediaSourceFactory(mediaSourceFactory)
            .setLoadControl(loadControl)
            .setAudioAttributes(audioAttributes, true)
            .setHandleAudioBecomingNoisy(true)
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .setSeekBackIncrementMs(15_000L)
            .setSeekForwardIncrementMs(30_000L)
            .build()
        p.setSeekParameters(SeekParameters.EXACT)
        val isPodcast = queue.getOrNull(currentIndex)?.isPodcast == true
        p.repeatMode = if (isPodcast) Player.REPEAT_MODE_OFF else desiredRepeatMode
        p.shuffleModeEnabled = if (isPodcast) false else desiredShuffleEnabled
        p.addListener(playerListener)
        player = p
        return p
    }

    @Suppress("UnstableApiUsage")
    private fun applyTrackAttributesAndLayout(item: NativeQueueItem?) {
        val p = player ?: return
        val desiredType = if (item?.contentTypeSpeech == true) {
            C.AUDIO_CONTENT_TYPE_SPEECH
        } else {
            C.AUDIO_CONTENT_TYPE_MUSIC
        }
        if (desiredType != currentAudioContentType) {
            currentAudioContentType = desiredType
            val attrs = AudioAttributes.Builder()
                .setContentType(desiredType)
                .setUsage(C.USAGE_MEDIA)
                .build()
            p.setAudioAttributes(attrs, true)
        }
        val isPodcast = item?.isPodcast == true
        p.repeatMode = if (isPodcast) Player.REPEAT_MODE_OFF else desiredRepeatMode
        p.shuffleModeEnabled = if (isPodcast) false else desiredShuffleEnabled
        p.setPlaybackSpeed(effectiveSpeedFor(item))
        applySpeechDsp(item)
        updateCustomSessionLayout(item)
    }

    private val lastDspError = java.util.concurrent.atomic.AtomicReference<String?>(null)

    @Suppress("UnstableApiUsage")
    private fun applySpeechDsp(item: NativeQueueItem?) {
        val p = player ?: return
        val isSpeechVod = item != null && item.contentTypeSpeech && !item.isLiveStream
        p.skipSilenceEnabled = skipSilenceEnabled && isSpeechVod

        val wantBoost = voiceBoostEnabled && (item?.contentTypeSpeech == true)
        if (!wantBoost) {
            lastDspError.set(null)
            try {
                loudnessEnhancer?.enabled = false
            } catch (_: Exception) {}
            return
        }
        val sessionId = p.audioSessionId
        if (sessionId == C.AUDIO_SESSION_ID_UNSET || sessionId <= 0) return
        try {
            if (loudnessEnhancer == null) {
                loudnessEnhancer = LoudnessEnhancer(sessionId)
            }
            loudnessEnhancer?.setTargetGain(600)
            loudnessEnhancer?.enabled = true
            lastDspError.set(null)
        } catch (e: Exception) {
            loudnessEnhancer = null
            val msg = "Voice boost unavailable on this device: ${e.message ?: "LoudnessEnhancer init failed"}"
            lastDspError.set(msg)
            Log.e(AUDIO_TAG, "Voice boost LoudnessEnhancer failed on session=$sessionId: ${e.message}")
        }
    }

    @Suppress("UnstableApiUsage")
    private fun updateCustomSessionLayout(item: NativeQueueItem?) {
        val session = mediaLibrarySession ?: return
        val buttons = if (item != null && item.contentTypeSpeech && !item.isLiveStream) {
            ImmutableList.of(
                CommandButton.Builder(CommandButton.ICON_SKIP_BACK_15)
                    .setDisplayName("-15s")
                    .setSessionCommand(SessionCommand(CMD_REWIND_15, android.os.Bundle.EMPTY))
                    .build(),
                CommandButton.Builder(CommandButton.ICON_SKIP_FORWARD_30)
                    .setDisplayName("+30s")
                    .setSessionCommand(SessionCommand(CMD_FORWARD_30, android.os.Bundle.EMPTY))
                    .build(),
                CommandButton.Builder(CommandButton.ICON_PLAYBACK_SPEED)
                    .setDisplayName("Speed")
                    .setSessionCommand(SessionCommand(CMD_CYCLE_SPEED, android.os.Bundle.EMPTY))
                    .build(),
            )
        } else {
            ImmutableList.of()
        }
        try {
            session.setCustomLayout(buttons)
        } catch (_: Exception) {}
    }

    private fun clearLiveMetadata() {
        liveNowPlayingTitle.set(null)
        liveNowPlayingArtist.set(null)
    }

    private fun updateLiveMetadataFromStreamTitle(streamTitle: String) {
        val cleaned = streamTitle.trim()
        if (cleaned.isEmpty()) return
        val sepIdx = cleaned.indexOf(" - ")
        if (sepIdx > 0 && sepIdx + 3 < cleaned.length) {
            liveNowPlayingArtist.set(cleaned.substring(0, sepIdx).trim())
            liveNowPlayingTitle.set(cleaned.substring(sepIdx + 3).trim())
        } else {
            liveNowPlayingTitle.set(cleaned)
        }
    }

    /**
     * Wraps ExoPlayer for MediaLibrarySession so external Bluetooth / car-stereo
     * controllers cannot toggle repeat or shuffle while playing a podcast episode,
     * while app-initiated repeat/shuffle calls still apply to music playback.
     */
    @Suppress("UnstableApiUsage")
    private class SessionGuardPlayer(exoPlayer: ExoPlayer) : ForwardingPlayer(exoPlayer) {
        private fun isCurrentItemPodcast(): Boolean {
            return queue.getOrNull(currentIndex)?.isPodcast == true
        }

        override fun getAvailableCommands(): Player.Commands {
            val base = super.getAvailableCommands()
            return if (isCurrentItemPodcast()) {
                base.buildUpon()
                    .remove(Player.COMMAND_SET_REPEAT_MODE)
                    .remove(Player.COMMAND_SET_SHUFFLE_MODE)
                    .build()
            } else {
                base
            }
        }

        override fun setRepeatMode(repeatMode: Int) {
            if (isCurrentItemPodcast()) {
                Log.d(AUDIO_TAG, "Ignored external setRepeatMode($repeatMode) during podcast playback")
                return
            }
            desiredRepeatMode = repeatMode
            super.setRepeatMode(repeatMode)
        }

        override fun setShuffleModeEnabled(shuffleModeEnabled: Boolean) {
            if (isCurrentItemPodcast()) {
                Log.d(AUDIO_TAG, "Ignored external setShuffleModeEnabled($shuffleModeEnabled) during podcast playback")
                return
            }
            desiredShuffleEnabled = shuffleModeEnabled
            super.setShuffleModeEnabled(shuffleModeEnabled)
        }
    }

    @Suppress("UnstableApiUsage")
    private fun buildSession(
        service: MediaPlaybackService,
        player: ExoPlayer
    ): MediaLibraryService.MediaLibrarySession {
        val context = appContext ?: service.applicationContext
        val okHttpDataSourceFactory = OkHttpDataSource.Factory(
            okhttp3.Call.Factory { request -> MainActivity.getMediaHttpClient().newCall(request) }
        )
        val bitmapLoader = DataSourceBitmapLoader.Builder(context)
            .setDataSourceFactory(DefaultDataSource.Factory(context, okHttpDataSourceFactory))
            .build()
        return MediaLibraryService.MediaLibrarySession.Builder(
            service, SessionGuardPlayer(player), createLibraryCallback()
        )
            .setBitmapLoader(bitmapLoader)
            .setSessionActivity(
                PendingIntent.getActivity(
                    context, 0,
                    Intent(context, Class.forName("dev.dioxus.main.MainActivity")),
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
            )
            .build()
    }

    private val playerListener = object : Player.Listener {
        override fun onPlaybackStateChanged(playbackState: Int) {
            if (playbackState == Player.STATE_ENDED) {
                playWhenReady = false
            }
        }

        override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
            clearLiveMetadata()
            player?.currentMediaItemIndex?.let { idx ->
                if (idx != currentIndex && idx in queue.indices) {
                    currentIndex = idx
                }
                applyTrackAttributesAndLayout(queue.getOrNull(currentIndex))
            }
        }

        override fun onAudioSessionIdChanged(audioSessionId: Int) {
            try {
                loudnessEnhancer?.release()
            } catch (_: Exception) {}
            loudnessEnhancer = null
            applySpeechDsp(queue.getOrNull(currentIndex))
        }

        override fun onMediaMetadataChanged(mediaMetadata: MediaMetadata) {
            val current = queue.getOrNull(currentIndex)
            if (current?.isLiveStream != true) return
            val title = mediaMetadata.title?.toString()?.trim().takeUnless { it.isNullOrEmpty() }
            val artist = mediaMetadata.artist?.toString()?.trim().takeUnless { it.isNullOrEmpty() }
            if (title != null && title != current.title) {
                if (artist != null) {
                    liveNowPlayingTitle.set(title)
                    liveNowPlayingArtist.set(artist)
                } else {
                    updateLiveMetadataFromStreamTitle(title)
                }
            }
        }

        @Suppress("UnstableApiUsage")
        override fun onMetadata(metadata: Metadata) {
            val current = queue.getOrNull(currentIndex)
            if (current?.isLiveStream != true) return
            for (i in 0 until metadata.length()) {
                val entry = metadata.get(i)
                if (entry is IcyInfo) {
                    entry.title?.let { updateLiveMetadataFromStreamTitle(it) }
                }
            }
        }

        override fun onPlayerError(error: PlaybackException) {
            Log.e(AUDIO_TAG, "Player error: ${error.message}", error)
            lastError.set("Playback failed: ${error.message}")
            playWhenReady = false
        }
    }

    private val trustedSystemMediaPackages: Set<String> =
        setOf(
            "com.android.systemui",
            "com.android.bluetooth",
        ) + AutoMediaBridge.extraTrustedMediaPackages

    private fun isTrustedMediaController(
        ctx: Context,
        session: MediaSession,
        controller: MediaSession.ControllerInfo
    ): Boolean {
        val pkg = controller.packageName
        if (controller.uid == Process.myUid() && pkg == ctx.packageName) return true
        if (controller.uid == Process.SYSTEM_UID || controller.uid == Process.BLUETOOTH_UID) {
            return true
        }
        if (session.isMediaNotificationController(controller) ||
            AutoMediaBridge.isAutoOrCompanionController(session, controller)
        ) {
            return true
        }
        if (pkg in trustedSystemMediaPackages) {
            return try {
                val appInfo = ctx.packageManager.getApplicationInfo(pkg, 0)
                val mask = ApplicationInfo.FLAG_SYSTEM or ApplicationInfo.FLAG_UPDATED_SYSTEM_APP
                appInfo.uid == controller.uid && (appInfo.flags and mask) != 0
            } catch (_: Exception) {
                false
            }
        }
        return false
    }

    private fun isPrivateOrSpecialIpv4(host: String): Boolean {
        val parts = host.split('.')
        if (parts.size != 4) return false
        val octets = parts.map { it.toIntOrNull() ?: return false }
        if (octets.any { it !in 0..255 }) return false
        val a = octets[0]
        val b = octets[1]
        return a == 0 ||
            a == 10 ||
            a == 127 ||
            (a == 100 && b in 64..127) ||
            (a == 169 && b == 254) ||
            (a == 172 && b in 16..31) ||
            (a == 192 && b == 168) ||
            (a == 192 && b == 0 && (octets[2] == 0 || octets[2] == 2)) ||
            (a == 198 && b in 18..19) ||
            a >= 224
    }

    private fun isPrivateOrSpecialIpv6(host: String): Boolean {
        if (!host.contains(':')) return false
        val lower = host.lowercase(Locale.ROOT).substringBefore('%')
        if (lower == "::" || lower == "::1" || lower == "0:0:0:0:0:0:0:0" || lower == "0:0:0:0:0:0:0:1") {
            return true
        }
        if (lower.startsWith("::ffff:")) {
            val v4 = lower.removePrefix("::ffff:")
            return isPrivateOrSpecialIpv4(v4) || !v4.contains('.')
        }
        val firstHextet = lower.substringBefore(':').toIntOrNull(16) ?: return true
        return (firstHextet and 0xfe00) == 0xfc00 ||
            (firstHextet and 0xffc0) == 0xfe80 ||
            (firstHextet and 0xffc0) == 0xfec0 ||
            (firstHextet and 0xff00) == 0xff00
    }

    private fun isSafePlayableUri(ctx: Context, uri: Uri): Boolean {
        val scheme = uri.scheme?.lowercase(Locale.ROOT) ?: return false
        return when (scheme) {
            "file" -> {
                if (!uri.authority.isNullOrEmpty()) return false
                val rawPath = uri.path ?: return false
                try {
                    val allowedRoot = File(ctx.filesDir, "nostr-blue/media").canonicalPath
                    val target = File(rawPath).canonicalPath
                    target.startsWith(allowedRoot + File.separator)
                } catch (_: Exception) {
                    false
                }
            }
            "http", "https" -> {
                if (!uri.userInfo.isNullOrEmpty()) return false
                val host = uri.host?.lowercase(Locale.ROOT)?.trim('[', ']') ?: return false
                if (host.isEmpty()) return false
                if (host == "localhost" ||
                    host.endsWith(".localhost") ||
                    host.endsWith(".local") ||
                    host.endsWith(".internal") ||
                    host.endsWith(".lan") ||
                    host.endsWith(".home.arpa")
                ) {
                    return false
                }
                if (isPrivateOrSpecialIpv4(host) || isPrivateOrSpecialIpv6(host)) {
                    return false
                }
                true
            }
            else -> false
        }
    }

    @Suppress("UnstableApiUsage")
    private fun createLibraryCallback(): MediaLibraryService.MediaLibrarySession.Callback =
        AutoMediaBridge.buildLibraryCallback(
            getAppContext = { appContext },
            isTrustedController = ::isTrustedMediaController,
            isSafePlayableUri = ::isSafePlayableUri,
            scope = scope,
        )

    private fun buildMediaItem(item: NativeQueueItem): MediaItem {
        val builder = MediaItem.Builder()
            .setMediaId(item.id)
            .setUri(Uri.parse(item.mediaUrl))
            .setMediaMetadata(
                MediaMetadata.Builder()
                    .setTitle(item.title)
                    .setArtist(item.artist)
                    .setAlbumTitle(item.album)
                    .setArtworkUri(item.albumArtUrl?.let { Uri.parse(it) })
                    .build()
            )
        if (item.isHls || item.mediaUrl.lowercase(Locale.ROOT).substringBefore('?').endsWith(".m3u8")) {
            builder.setMimeType(MimeTypes.APPLICATION_M3U8)
        }
        return builder.build()
    }

    @Synchronized
    private fun prepareCurrent(playWhenReady: Boolean) {
        if (queue.isEmpty()) return
        this.playWhenReady = playWhenReady
        lastError.set(null)
        clearLiveMetadata()
        val player = ensurePlayer()

        val mediaItems = queue.map(::buildMediaItem)

        val item = queue[currentIndex]
        val startPosMs = if (item.isLiveStream) C.TIME_UNSET else item.startPositionMs.coerceAtLeast(0L)
        player.setMediaItems(mediaItems, currentIndex, startPosMs)
        applyTrackAttributesAndLayout(item)
        player.playWhenReady = playWhenReady
        player.prepare()
        Log.d(AUDIO_TAG, "prepareCurrent: ${item.mediaUrl} isLive=${item.isLiveStream} isHls=${item.isHls} speech=${item.contentTypeSpeech} startMs=$startPosMs queueSize=${queue.size} index=$currentIndex")
    }

    @Synchronized
    private fun releasePlayer() {
        try {
            loudnessEnhancer?.release()
        } catch (_: Exception) {}
        loudnessEnhancer = null
        player?.removeListener(playerListener)
        player?.release()
        player = null
        mediaLibrarySession?.release()
        mediaLibrarySession = null
    }

    private fun resetSnapshotState() {
        currentIndex = 0
        playWhenReady = false
        lastError.set(null)
    }

    private fun parseQueue(queueJson: String, startIndex: Int): ParsedQueueResult {
        val arr = JSONArray(queueJson)
        var adjustedStartIndex = startIndex
        val items = buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val obj = arr.getJSONObject(i)
                val mediaUrl = obj.optString("media_url")
                if (mediaUrl.isBlank()) {
                    if (i < startIndex) {
                        adjustedStartIndex -= 1
                    }
                    continue
                }
                val isPodcast = obj.optBoolean("is_podcast", false)
                add(
                    NativeQueueItem(
                        id = obj.optString("id"),
                        title = obj.optString("title"),
                        artist = obj.optString("artist"),
                        album = obj.optString("album").takeUnless { it.isBlank() },
                        mediaUrl = mediaUrl,
                        albumArtUrl = obj.optString("album_art_url").takeUnless { it.isBlank() },
                        durationSeconds = obj.optDouble("duration").takeUnless { it.isNaN() || it <= 0.0 },
                        isLiveStream = obj.optBoolean("is_live_stream", false),
                        isPodcast = isPodcast,
                        startPositionMs = obj.optLong("start_position_ms", 0L).coerceAtLeast(0L),
                        isHls = obj.optBoolean("is_hls", false),
                        contentTypeSpeech = obj.optBoolean("content_type_speech", isPodcast)
                    )
                )
            }
        }
        return ParsedQueueResult(
            items = items,
            adjustedStartIndex = adjustedStartIndex.coerceAtLeast(0)
        )
    }
}
