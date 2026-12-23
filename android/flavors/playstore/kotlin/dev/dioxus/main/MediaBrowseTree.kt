package dev.dioxus.main

import android.content.Context
import android.net.Uri
import android.os.Bundle
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.session.legacy.MediaConstants

/**
 * Android Auto 4-tab MediaBrowseTree (`playstore` flavor only):
 * 1. Home (`tab_home`)       -> Continue Listening, Up Next Queue, Downloads
 * 2. Podcasts (`tab_podcasts`) -> Subscribed Shows (Grid), Trending Podcasts (Grid) -> Episodes (List + progress badges)
 * 3. Music (`tab_music`)     -> Playlists, Music Library, Trending & V4V Music
 * 4. Radio (`tab_radio`)     -> Favorite Stations (Grid), Featured Live Radio (Grid)
 */
object MediaBrowseTree {
    const val ROOT_ID = "__root__"
    const val TAB_HOME = "tab_home"
    const val TAB_PODCASTS = "tab_podcasts"
    const val TAB_MUSIC = "tab_music"
    const val TAB_RADIO = "tab_radio"

    const val NODE_CONTINUE = "__continue__"
    const val NODE_QUEUE = "__queue__"
    const val NODE_DOWNLOADS = "downloads"
    const val NODE_PODCAST_SUBS = "podcasts"
    const val NODE_TRENDING_PODCASTS = "trending_podcasts"
    const val NODE_PLAYLISTS = "playlists"
    const val NODE_MUSIC_LIBRARY = "music_library"
    const val NODE_TRENDING_MUSIC = "trending_music"
    const val NODE_RADIO_FAVORITES = "radio_favorites"
    const val NODE_RADIO_FEATURED = "radio_featured"

    /** 4-tab primary root displayed in Android Auto's top navigation bar. */
    fun getRootChildren(): List<MediaItem> = listOf(
        browsableItem(TAB_HOME, "Home", null, gridChildren = false),
        browsableItem(TAB_PODCASTS, "Podcasts", null, gridChildren = true),
        browsableItem(TAB_MUSIC, "Music", null, gridChildren = false),
        browsableItem(TAB_RADIO, "Radio", null, gridChildren = true),
    )

    fun getHomeChildren(ctx: Context): List<MediaItem> {
        val out = mutableListOf<MediaItem>()
        val contCount = BrowseCache.getContinueListeningItems(ctx).size
        val queueCount = BrowseCache.getQueueItems(ctx).size
        val dlCount = BrowseCache.getDownloadsList(ctx).size
        out.add(
            browsableItem(
                NODE_CONTINUE,
                "Continue Listening",
                null,
                subtitle = if (contCount > 0) "$contCount recent" else "Resume your audio",
                gridChildren = false,
            )
        )
        out.add(
            browsableItem(
                NODE_QUEUE,
                "Up Next Queue",
                null,
                subtitle = if (queueCount > 0) "$queueCount items" else "Empty queue",
                gridChildren = false,
            )
        )
        out.add(
            browsableItem(
                NODE_DOWNLOADS,
                "Downloads",
                null,
                subtitle = if (dlCount > 0) "$dlCount offline" else "Offline episodes & tracks",
                gridChildren = false,
            )
        )
        return out
    }

    fun getPodcastsTabChildren(ctx: Context): List<MediaItem> {
        val subs = getSubscriptions(ctx)
        val out = mutableListOf<MediaItem>()
        if (subs.isNotEmpty()) {
            out.addAll(subs)
        } else {
            out.add(
                browsableItem(
                    NODE_PODCAST_SUBS,
                    "Subscribed Shows",
                    null,
                    subtitle = "Open nostr.blue to sync subscriptions",
                    gridChildren = true,
                )
            )
        }
        out.add(
            browsableItem(
                NODE_TRENDING_PODCASTS,
                "Trending Podcasts",
                null,
                subtitle = "Popular on Podcast Index",
                gridChildren = true,
            )
        )
        return out
    }

    fun getMusicTabChildren(ctx: Context): List<MediaItem> {
        val plCount = BrowseCache.getPlaylistsList(ctx).size
        val libCount = BrowseCache.getMusicLibraryList(ctx).size
        return listOf(
            browsableItem(
                NODE_PLAYLISTS,
                "Playlists",
                null,
                subtitle = if (plCount > 0) "$plCount playlists" else "Your Nostr playlists",
                gridChildren = true,
            ),
            browsableItem(
                NODE_MUSIC_LIBRARY,
                "Music Library",
                null,
                subtitle = if (libCount > 0) "$libCount saved tracks" else "Saved tracks & albums",
                gridChildren = false,
            ),
            browsableItem(
                NODE_TRENDING_MUSIC,
                "Trending & V4V Music",
                null,
                subtitle = "Discover independent music",
                gridChildren = false,
            ),
        )
    }

    fun getRadioTabChildren(ctx: Context): List<MediaItem> {
        val favCount = BrowseCache.getRadioFavoritesList(ctx).size
        val featCount = BrowseCache.getRadioFeaturedList(ctx).size
        return listOf(
            browsableItem(
                NODE_RADIO_FAVORITES,
                "Favorite Stations",
                null,
                subtitle = if (favCount > 0) "$favCount saved stations" else "Your saved live radio",
                gridChildren = true,
            ),
            browsableItem(
                NODE_RADIO_FEATURED,
                "Featured Radio",
                null,
                subtitle = if (featCount > 0) "$featCount live stations" else "Live Nostr radio stations",
                gridChildren = true,
            ),
        )
    }

    fun getDownloads(ctx: Context): List<MediaItem> {
        val list = BrowseCache.getDownloadsList(ctx)
        return list.ifEmpty { listOf(placeholderItem("Download podcasts or music in nostr.blue for offline playback")) }
    }

    fun getContinueListening(ctx: Context): List<MediaItem> =
        BrowseCache.getContinueListeningItems(ctx).take(12)

    fun getQueue(ctx: Context): List<MediaItem> =
        BrowseCache.getQueueItems(ctx)

    fun getSubscriptions(ctx: Context): List<MediaItem> {
        return BrowseCache.getSubscriptionsList(ctx).mapNotNull { sub ->
            try {
                val title = sub.optString("title").takeIf { it.isNotBlank() } ?: "Subscribed Podcast"
                val image = sub.optString("image").takeIf { it.isNotBlank() && it != "null" }
                val guid = sub.optString("podcast_guid")
                val podcastId = sub.optLong("podcast_id", 0L)
                val feedUrl = sub.optString("feed_url")
                val coord = sub.optString("nostr_coordinate")
                val id = when {
                    guid.isNotBlank() -> "podcast:rss:$guid"
                    podcastId > 0L -> "podcast:rss:$podcastId"
                    feedUrl.isNotBlank() -> "podcast:rss:$feedUrl"
                    coord.isNotBlank() -> "podcast:nostr:$coord"
                    else -> return@mapNotNull null
                }
                browsableItem(id, title, image, gridChildren = false)
            } catch (_: Exception) { null }
        }
    }

    fun getPlaylists(ctx: Context): List<MediaItem> {
        return BrowseCache.getPlaylistsList(ctx).mapNotNull { pl ->
            try {
                val naddr = pl.optString("naddr").takeIf { it.isNotBlank() }
                    ?: pl.optString("coordinate").takeIf { it.isNotBlank() }
                    ?: return@mapNotNull null
                val title = pl.optString("title").takeIf { it.isNotBlank() } ?: "Playlist"
                val art = pl.optString("image").takeIf { it.isNotBlank() && it != "null" }
                browsableItem("playlist:$naddr", title, art, gridChildren = false)
            } catch (_: Exception) { null }
        }
    }

    fun getTrendingPodcasts(ctx: Context): List<MediaItem> {
        return BrowseCache.getTrendingPodcastsList(ctx).mapNotNull { feed ->
            try {
                val guid = feed.optString("podcastGuid").takeIf { it.isNotBlank() }
                val key = guid ?: feed.optLong("id").toString()
                val title = feed.optString("title", "Unknown")
                val art = feed.optString("artwork").takeIf { it.isNotBlank() }
                    ?: feed.optString("image").takeIf { it.isNotBlank() }
                browsableItem("podcast:rss:$key", title, art, gridChildren = false)
            } catch (_: Exception) { null }
        }
    }

    fun getTrendingMusic(ctx: Context): List<MediaItem> =
        BrowseCache.getTrendingMusicList(ctx)

    fun getMusicLibrary(ctx: Context): List<MediaItem> =
        BrowseCache.getMusicLibraryList(ctx)

    fun getRadioFavorites(ctx: Context): List<MediaItem> =
        BrowseCache.getRadioFavoritesList(ctx)

    fun getRadioFeatured(ctx: Context): List<MediaItem> =
        BrowseCache.getRadioFeaturedList(ctx)

    fun getPodcastEpisodes(ctx: Context, parentId: String): List<MediaItem> {
        val key = parentId.removePrefix("podcast:")
        val episodes = BrowseCache.getEpisodes(ctx, key)
        if (episodes.isEmpty()) {
            return listOf(placeholderItem("Open this show in nostr.blue to load episodes"))
        }
        return episodes
    }

    fun getPlaylistTracks(ctx: Context, parentId: String): List<MediaItem> {
        val tracks = BrowseCache.getPlaylistTrackList(ctx, parentId.removePrefix("playlist:"))
        if (tracks.isEmpty()) {
            return listOf(placeholderItem("Open this playlist in nostr.blue to load tracks"))
        }
        return tracks
    }

    @Suppress("UnstableApiUsage")
    fun browsableItem(
        id: String,
        title: String,
        artUrl: String?,
        subtitle: String? = null,
        gridChildren: Boolean = false,
    ): MediaItem {
        val style = if (gridChildren) {
            MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_GRID_ITEM
        } else {
            MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
        }
        val extras = Bundle().apply {
            putInt(MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_BROWSABLE, style)
            putInt(MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_PLAYABLE, style)
        }
        val metadata = MediaMetadata.Builder()
            .setTitle(title)
            .setSubtitle(subtitle)
            .setIsBrowsable(true)
            .setIsPlayable(false)
            .setExtras(extras)
        artUrl?.takeIf { it.isNotBlank() }?.let { metadata.setArtworkUri(Uri.parse(it)) }
        return MediaItem.Builder()
            .setMediaId(id)
            .setMediaMetadata(metadata.build())
            .build()
    }

    private fun placeholderItem(message: String): MediaItem {
        val metadata = MediaMetadata.Builder()
            .setTitle(message)
            .setIsPlayable(false)
            .setIsBrowsable(false)
            .build()
        return MediaItem.Builder()
            .setMediaId("placeholder")
            .setMediaMetadata(metadata)
            .build()
    }
}
