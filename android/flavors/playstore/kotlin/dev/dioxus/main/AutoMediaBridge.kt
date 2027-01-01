package dev.dioxus.main

import android.content.Context
import android.net.Uri
import android.os.Bundle
import android.util.Log
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import androidx.media3.session.legacy.MediaConstants
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * Android Auto & Google Assistant Media3 Library bridge (`playstore` flavor only).
 *
 * Connects Media3 MediaLibraryService callbacks to BrowseCache, MediaBrowseTree,
 * and WavlakeClient for Android Auto head units and companion controllers.
 */
object AutoMediaBridge {
    private const val TAG = "nostr.blue.AutoMedia"
    private const val REWIND_AFTER_PAUSE_MS = 3_000L
    private const val MAX_PAGE_SIZE = 100
    const val CLEAR_ALL_CACHE_KEY = "__clear_all__"

    internal fun <T> paginate(items: List<T>, page: Int, pageSize: Int): List<T> {
        val safePage = page.coerceAtLeast(0)
        val safePageSize = pageSize.coerceIn(1, MAX_PAGE_SIZE)
        val offset = (safePage.toLong() * safePageSize.toLong())
            .coerceAtMost(items.size.toLong())
            .toInt()
        return items.drop(offset).take(safePageSize)
    }

    val extraTrustedMediaPackages: Set<String> = setOf(
        "com.google.android.googlequicksearchbox",
        "com.google.android.projection.gearhead",
        "com.google.android.wearable.app",
        "com.google.android.apps.automotive.media",
    )

    fun setHttpClient(client: okhttp3.OkHttpClient) {
        WavlakeClient.setClient(client)
    }

    fun saveBrowseCache(context: Context, key: String, json: String): String {
        if (key == CLEAR_ALL_CACHE_KEY) {
            return clearBrowseCache(context)
        }
        return try {
            BrowseCache.save(context, key, json)
            notifyParentsForKey(key)
            "ok"
        } catch (e: Exception) {
            Log.e(TAG, "saveBrowseCache failed", e)
            "error:${e.message}"
        }
    }

    fun clearBrowseCache(context: Context): String {
        return try {
            BrowseCache.clear(context)
            notifyAllBrowseNodesChanged()
            "ok"
        } catch (e: Exception) {
            Log.e(TAG, "clearBrowseCache failed", e)
            "error:${e.message}"
        }
    }

    private fun notifyAllBrowseNodesChanged() {
        for (nodeId in listOf(
            MediaBrowseTree.ROOT_ID,
            MediaBrowseTree.TAB_HOME,
            MediaBrowseTree.NODE_CONTINUE,
            MediaBrowseTree.NODE_QUEUE,
            MediaBrowseTree.NODE_DOWNLOADS,
            MediaBrowseTree.TAB_PODCASTS,
            MediaBrowseTree.NODE_PODCAST_SUBS,
            MediaBrowseTree.NODE_TRENDING_PODCASTS,
            MediaBrowseTree.TAB_MUSIC,
            MediaBrowseTree.NODE_PLAYLISTS,
            MediaBrowseTree.NODE_MUSIC_LIBRARY,
            MediaBrowseTree.NODE_TRENDING_MUSIC,
            MediaBrowseTree.TAB_RADIO,
            MediaBrowseTree.NODE_RADIO_FAVORITES,
            MediaBrowseTree.NODE_RADIO_FEATURED,
        )) {
            NativeAudioBridge.notifyBrowseChildrenChanged(nodeId)
        }
    }

    fun saveBrowsePosition(context: Context, mediaId: String, positionMs: Long): String {
        return try {
            BrowseCache.savePosition(context, mediaId, positionMs)
            "ok"
        } catch (e: Exception) {
            Log.e(TAG, "saveBrowsePosition failed", e)
            "error:${e.message}"
        }
    }

    private fun notifyParentsForKey(key: String) {
        when {
            key == "continue_listening" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_CONTINUE)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_HOME)
            }
            key == "queue" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_QUEUE)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_HOME)
            }
            key == "downloads" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_DOWNLOADS)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_HOME)
            }
            key == "subscriptions" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_PODCAST_SUBS)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_PODCASTS)
            }
            key == "trending_podcasts" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_TRENDING_PODCASTS)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_PODCASTS)
            }
            key == "playlists" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_PLAYLISTS)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_MUSIC)
            }
            key == "music_library" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_MUSIC_LIBRARY)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_MUSIC)
            }
            key == "trending_music" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_TRENDING_MUSIC)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_MUSIC)
            }
            key == "radio_favorites" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_RADIO_FAVORITES)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_RADIO)
            }
            key == "radio_featured" -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.NODE_RADIO_FEATURED)
                NativeAudioBridge.notifyBrowseChildrenChanged(MediaBrowseTree.TAB_RADIO)
            }
            key.startsWith("episodes:") -> {
                val showKey = key.removePrefix("episodes:")
                NativeAudioBridge.notifyBrowseChildrenChanged("podcast:$showKey")
            }
            key.startsWith("playlist:") -> {
                NativeAudioBridge.notifyBrowseChildrenChanged(key)
            }
        }
    }

    @Suppress("UnstableApiUsage")
    fun isAutoOrCompanionController(
        session: MediaSession,
        controller: MediaSession.ControllerInfo,
    ): Boolean = session.isAutomotiveController(controller) ||
        session.isAutoCompanionController(controller)

    private fun resolveRequestedMediaItems(
        ctx: Context,
        mediaItems: List<MediaItem>,
        isSafePlayableUri: (Context, Uri) -> Boolean,
    ): MutableList<MediaItem> {
        val resolved = mutableListOf<MediaItem>()
        for (req in mediaItems) {
            val cached = BrowseCache.resolvePlayableItem(ctx, req.mediaId) ?: continue
            val uri = cached.localConfiguration?.uri ?: continue
            if (!isSafePlayableUri(ctx, uri)) {
                Log.w(TAG, "Blocked unsafe MediaItem URI for mediaId=${req.mediaId}")
                continue
            }
            resolved.add(cached)
        }
        return resolved
    }

    /** Compute Android Auto start position: `C.TIME_UNSET` for live streams, or
     * saved resume position with a 3s RewindAfterPause safety offset for VOD. */
    private fun startPositionForItem(ctx: Context, item: MediaItem, requestedStartMs: Long): Long {
        if (BrowseCache.isLiveStreamItem(item)) {
            return C.TIME_UNSET
        }
        if (requestedStartMs > 0L) {
            return requestedStartMs
        }
        val saved = BrowseCache.getLastPosition(ctx, item.mediaId)
        return if (saved > 10_000L) {
            (saved - REWIND_AFTER_PAUSE_MS).coerceAtLeast(0L)
        } else {
            0L
        }
    }

    @Suppress("UnstableApiUsage")
    fun buildLibraryCallback(
        getAppContext: () -> Context?,
        isTrustedController: (Context, MediaSession, MediaSession.ControllerInfo) -> Boolean,
        isSafePlayableUri: (Context, Uri) -> Boolean,
        scope: CoroutineScope,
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
                val sessionCommands = MediaSession.ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS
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

            override fun onGetLibraryRoot(
                session: MediaLibraryService.MediaLibrarySession,
                browser: MediaSession.ControllerInfo,
                params: MediaLibraryService.LibraryParams?,
            ): ListenableFuture<LibraryResult<MediaItem>> {
                val rootExtras = Bundle().apply {
                    putBoolean(MediaConstants.BROWSER_SERVICE_EXTRAS_KEY_SEARCH_SUPPORTED, true)
                    putInt(
                        MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_BROWSABLE,
                        MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                    )
                    putInt(
                        MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_PLAYABLE,
                        MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                    )
                }
                val libraryParams = MediaLibraryService.LibraryParams.Builder()
                    .setExtras(rootExtras).build()
                if ("com.google.android.googlequicksearchbox" == browser.packageName) {
                    return Futures.immediateFuture(
                        LibraryResult.ofItem(
                            MediaBrowseTree.browsableItem(MediaBrowseTree.NODE_CONTINUE, "Continue Listening", null),
                            libraryParams
                        )
                    )
                }
                return Futures.immediateFuture(
                    LibraryResult.ofItem(
                        MediaBrowseTree.browsableItem(MediaBrowseTree.ROOT_ID, "nostr.blue", null),
                        libraryParams
                    )
                )
            }

            override fun onGetChildren(
                session: MediaLibraryService.MediaLibrarySession,
                browser: MediaSession.ControllerInfo,
                parentId: String,
                page: Int,
                pageSize: Int,
                params: MediaLibraryService.LibraryParams?,
            ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> {
                val ctx = getAppContext()
                val children: List<MediaItem> = if (ctx != null) {
                    when (parentId) {
                        MediaBrowseTree.ROOT_ID -> MediaBrowseTree.getRootChildren()
                        MediaBrowseTree.TAB_HOME -> MediaBrowseTree.getHomeChildren(ctx)
                        MediaBrowseTree.TAB_PODCASTS -> MediaBrowseTree.getPodcastsTabChildren(ctx)
                        MediaBrowseTree.TAB_MUSIC -> MediaBrowseTree.getMusicTabChildren(ctx)
                        MediaBrowseTree.TAB_RADIO -> MediaBrowseTree.getRadioTabChildren(ctx)
                        MediaBrowseTree.NODE_CONTINUE -> MediaBrowseTree.getContinueListening(ctx)
                        MediaBrowseTree.NODE_QUEUE -> MediaBrowseTree.getQueue(ctx)
                        MediaBrowseTree.NODE_DOWNLOADS -> MediaBrowseTree.getDownloads(ctx)
                        MediaBrowseTree.NODE_PODCAST_SUBS -> MediaBrowseTree.getSubscriptions(ctx)
                        MediaBrowseTree.NODE_TRENDING_PODCASTS -> MediaBrowseTree.getTrendingPodcasts(ctx)
                        MediaBrowseTree.NODE_PLAYLISTS -> MediaBrowseTree.getPlaylists(ctx)
                        MediaBrowseTree.NODE_MUSIC_LIBRARY -> MediaBrowseTree.getMusicLibrary(ctx)
                        MediaBrowseTree.NODE_TRENDING_MUSIC -> MediaBrowseTree.getTrendingMusic(ctx)
                        MediaBrowseTree.NODE_RADIO_FAVORITES -> MediaBrowseTree.getRadioFavorites(ctx)
                        MediaBrowseTree.NODE_RADIO_FEATURED -> MediaBrowseTree.getRadioFeatured(ctx)
                        else -> when {
                            parentId.startsWith("podcast:") ->
                                MediaBrowseTree.getPodcastEpisodes(ctx, parentId)
                            parentId.startsWith("playlist:") ->
                                MediaBrowseTree.getPlaylistTracks(ctx, parentId)
                            else -> emptyList()
                        }
                    }
                } else {
                    emptyList()
                }
                val paged = paginate(children, page, pageSize)
                return Futures.immediateFuture(LibraryResult.ofItemList(paged, params))
            }

            override fun onGetItem(
                session: MediaLibraryService.MediaLibrarySession,
                browser: MediaSession.ControllerInfo,
                mediaId: String,
            ): ListenableFuture<LibraryResult<MediaItem>> {
                val ctx = getAppContext() ?: return Futures.immediateFuture(
                    LibraryResult.ofError(SessionError.ERROR_BAD_VALUE)
                )
                val item = BrowseCache.getItem(ctx, mediaId)
                return if (item != null) {
                    Futures.immediateFuture(LibraryResult.ofItem(item, null))
                } else {
                    Futures.immediateFuture(LibraryResult.ofError(SessionError.ERROR_BAD_VALUE))
                }
            }

            override fun onAddMediaItems(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
                mediaItems: MutableList<MediaItem>,
            ): ListenableFuture<MutableList<MediaItem>> {
                val ctx = getAppContext() ?: return Futures.immediateFuture(mutableListOf())
                return Futures.immediateFuture(resolveRequestedMediaItems(ctx, mediaItems, isSafePlayableUri))
            }

            override fun onSetMediaItems(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
                mediaItems: MutableList<MediaItem>,
                startIndex: Int,
                startPositionMs: Long,
            ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> {
                val ctx = getAppContext() ?: return Futures.immediateFuture(
                    MediaSession.MediaItemsWithStartPosition(emptyList(), 0, 0L)
                )

                // Google Assistant voice play ("Play <query> on nostr.blue") sends a
                // MediaItem whose `requestMetadata.searchQuery` is populated.
                val voiceQuery = mediaItems.firstOrNull()?.requestMetadata?.searchQuery
                    ?.trim()
                    ?.takeIf { it.isNotEmpty() }
                if (voiceQuery != null) {
                    val matches = BrowseCache.searchCached(ctx, voiceQuery)
                        .filter { item ->
                            val uri = item.localConfiguration?.uri
                            uri != null && isSafePlayableUri(ctx, uri)
                        }
                    if (matches.isNotEmpty()) {
                        val first = matches[0]
                        val pos = startPositionForItem(ctx, first, startPositionMs)
                        return Futures.immediateFuture(
                            MediaSession.MediaItemsWithStartPosition(matches, 0, pos)
                        )
                    }
                }

                val resolved = resolveRequestedMediaItems(ctx, mediaItems, isSafePlayableUri)
                if (resolved.isEmpty()) {
                    return Futures.immediateFuture(
                        MediaSession.MediaItemsWithStartPosition(emptyList(), 0, 0L)
                    )
                }
                val index = if (startIndex == C.INDEX_UNSET) 0 else startIndex.coerceIn(0, resolved.size - 1)
                val startPos = startPositionForItem(ctx, resolved[index], startPositionMs)
                return Futures.immediateFuture(
                    MediaSession.MediaItemsWithStartPosition(resolved, index, startPos)
                )
            }

            override fun onPlaybackResumption(
                session: MediaSession,
                controller: MediaSession.ControllerInfo,
                isForPlayback: Boolean,
            ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> {
                val context = getAppContext() ?: return Futures.immediateFuture(
                    MediaSession.MediaItemsWithStartPosition(emptyList(), 0, 0L)
                )
                val lastItem = BrowseCache.getContinueListeningItems(context)
                    .firstOrNull { item ->
                        val uri = item.localConfiguration?.uri
                        uri != null && isSafePlayableUri(context, uri)
                    }
                return if (lastItem != null) {
                    val position = startPositionForItem(context, lastItem, 0L)
                    Futures.immediateFuture(
                        MediaSession.MediaItemsWithStartPosition(listOf(lastItem), 0, position)
                    )
                } else {
                    Futures.immediateFuture(
                        MediaSession.MediaItemsWithStartPosition(emptyList(), 0, 0L)
                    )
                }
            }

            override fun onSearch(
                session: MediaLibraryService.MediaLibrarySession,
                browser: MediaSession.ControllerInfo,
                query: String,
                params: MediaLibraryService.LibraryParams?,
            ): ListenableFuture<LibraryResult<Void>> {
                val context = getAppContext() ?: return Futures.immediateFuture(LibraryResult.ofVoid())
                scope.launch {
                    try {
                        val results = mutableListOf<MediaItem>()
                        results.addAll(BrowseCache.searchCached(context, query))
                        try {
                            results.addAll(WavlakeClient.search(context, query))
                        } catch (_: Exception) {}
                        val deduped = results.distinctBy { it.mediaMetadata.title?.toString()?.lowercase() }
                        BrowseCache.saveSearchResults(context, query, deduped)
                        session.notifySearchResultChanged(browser, query, deduped.size, params)
                    } catch (e: Exception) {
                        Log.w(TAG, "onSearch failed for query=$query", e)
                        try {
                            session.notifySearchResultChanged(browser, query, 0, params)
                        } catch (_: Exception) {}
                    }
                }
                return Futures.immediateFuture(LibraryResult.ofVoid())
            }

            override fun onGetSearchResult(
                session: MediaLibraryService.MediaLibrarySession,
                browser: MediaSession.ControllerInfo,
                query: String,
                page: Int,
                pageSize: Int,
                params: MediaLibraryService.LibraryParams?,
            ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> {
                val context = getAppContext() ?: return Futures.immediateFuture(
                    LibraryResult.ofItemList(ImmutableList.of(), params)
                )
                val results = paginate(BrowseCache.getSearchResults(context, query), page, pageSize)
                return Futures.immediateFuture(LibraryResult.ofItemList(results, params))
            }
        }
}
