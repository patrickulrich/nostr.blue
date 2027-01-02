package dev.dioxus.main

import android.content.Context
import android.net.Uri
import android.os.Bundle
import android.util.Log
import androidx.media3.common.Player
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionResult
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import kotlinx.coroutines.CoroutineScope

/**
 * FOSS AOSP Media3 bridge (`mobile` APK flavor).
 *
 * Keeps full Media3 background audio playback, lock-screen controls,
 * notification shade custom command buttons (-15s, +30s, Speed), and Bluetooth
 * AVRCP without Android Auto head-unit browse trees or Google Play Services
 * package bindings.
 */
object AutoMediaBridge {
    private const val TAG = "nostr.blue.FossMedia"

    val extraTrustedMediaPackages: Set<String> = emptySet()

    fun setHttpClient(@Suppress("UNUSED_PARAMETER") client: okhttp3.OkHttpClient) {
        // No Android Auto browse search client in FOSS APK builds.
    }

    fun saveBrowseCache(
        @Suppress("UNUSED_PARAMETER") context: Context,
        @Suppress("UNUSED_PARAMETER") key: String,
        @Suppress("UNUSED_PARAMETER") json: String,
    ): String = "ok"

    fun saveBrowsePosition(
        @Suppress("UNUSED_PARAMETER") context: Context,
        @Suppress("UNUSED_PARAMETER") mediaId: String,
        @Suppress("UNUSED_PARAMETER") positionMs: Long,
    ): String = "ok"

    fun isAutoOrCompanionController(
        @Suppress("UNUSED_PARAMETER") session: MediaSession,
        @Suppress("UNUSED_PARAMETER") controller: MediaSession.ControllerInfo,
    ): Boolean = false

    @Suppress("UnstableApiUsage")
    fun buildLibraryCallback(
        getAppContext: () -> Context?,
        isTrustedController: (Context, MediaSession, MediaSession.ControllerInfo) -> Boolean,
        @Suppress("UNUSED_PARAMETER") isSafePlayableUri: (Context, Uri) -> Boolean,
        @Suppress("UNUSED_PARAMETER") scope: CoroutineScope,
    ): MediaLibraryService.MediaLibrarySession.Callback =
        object : MediaLibraryService.MediaLibrarySession.Callback {
            override fun onConnect(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
            ): MediaSession.ConnectionResult {
                val ctx = getAppContext()
                if (ctx == null || !isTrustedController(ctx, session, controller)) {
                    Log.w(TAG, "Rejected untrusted MediaSession controller: pkg=${controller.packageName} uid=${controller.uid}")
                    return MediaSession.ConnectionResult.reject()
                }
                val sessionCommands = MediaSession.ConnectionResult.DEFAULT_SESSION_COMMANDS
                    .buildUpon()
                    .add(SessionCommand(NativeAudioBridge.CMD_REWIND_15, Bundle.EMPTY))
                    .add(SessionCommand(NativeAudioBridge.CMD_FORWARD_30, Bundle.EMPTY))
                    .add(SessionCommand(NativeAudioBridge.CMD_CYCLE_SPEED, Bundle.EMPTY))
                    .build()
                return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                    .setAvailableSessionCommands(sessionCommands)
                    .setAvailablePlayerCommands(Player.Commands.Builder().addAllCommands().build())
                    .build()
            }

            override fun onCustomCommand(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
                customCommand: SessionCommand,
                args: Bundle,
            ): ListenableFuture<SessionResult> {
                val handled = NativeAudioBridge.handleCustomCommand(customCommand.customAction)
                return Futures.immediateFuture(
                    SessionResult(if (handled) SessionResult.RESULT_SUCCESS else SessionResult.RESULT_ERROR_NOT_SUPPORTED)
                )
            }
        }
}
