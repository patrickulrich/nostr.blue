package dev.dioxus.main

import android.content.Context
import android.net.Uri
import android.os.Bundle
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
import androidx.media3.session.legacy.MediaConstants
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

object BrowseCache {
    private const val PREFS_NAME = "nostr_blue_browse"
    private const val KEY_CONTINUE_LISTENING = "continue_listening"
    private const val KEY_QUEUE = "queue"
    private const val KEY_SUBSCRIPTIONS = "subscriptions"
    private const val KEY_TRENDING_PODCASTS = "trending_podcasts"
    private const val KEY_TRENDING_MUSIC = "trending_music"
    private const val KEY_MUSIC_LIBRARY = "music_library"
    private const val KEY_RADIO_FAVORITES = "radio_favorites"
    private const val KEY_RADIO_FEATURED = "radio_featured"
    private const val KEY_EPISODES_PREFIX = "episodes:"
    private const val KEY_PLAYLISTS = "playlists"
    private const val KEY_PLAYLIST_PREFIX = "playlist:"
    private const val KEY_SEARCH_PREFIX = "search:"
    private const val KEY_ITEM_PREFIX = "item:"
    private const val KEY_POSITION_PREFIX = "position:"
    private const val MAX_ITEM_KEYS = 600
    private const val MAX_POSITION_KEYS = 500
    private const val MAX_SEARCH_KEYS = 30

    const val EXTRA_IS_LIVE_STREAM = "nostr.blue.extra.IS_LIVE_STREAM"
    const val EXTRA_IS_HLS = "nostr.blue.extra.IS_HLS"
    const val EXTRA_IS_PODCAST = "nostr.blue.extra.IS_PODCAST"
    const val EXTRA_DURATION_SECS = "nostr.blue.extra.DURATION_SECS"

    private fun prefs(ctx: Context) =
        ctx.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private fun prunePrefix(
        sp: android.content.SharedPreferences,
        editor: android.content.SharedPreferences.Editor,
        prefix: String,
        maxKeys: Int,
        keepKey: String? = null,
    ) {
        val matching = sp.all.keys.filter { it.startsWith(prefix) && it != keepKey }
        val excess = matching.size - (maxKeys - 1).coerceAtLeast(0)
        if (excess > 0) {
            for (k in matching.take(excess)) {
                editor.remove(k)
            }
        }
    }

    fun save(ctx: Context, key: String, json: String) {
        val sp = prefs(ctx)
        val editor = sp.edit().putString(key, json)
        if (isTrackListKey(key)) {
            try {
                val arr = JSONArray(json)
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val mediaId = obj.optString("id").takeIf { it.isNotBlank() } ?: continue
                    editor.putString(KEY_ITEM_PREFIX + mediaId, obj.toString())
                }
                prunePrefix(sp, editor, KEY_ITEM_PREFIX, MAX_ITEM_KEYS)
            } catch (_: Exception) {}
        }
        editor.apply()
    }

    fun saveItemJson(ctx: Context, mediaId: String, json: String) {
        if (mediaId.isBlank()) return
        val sp = prefs(ctx)
        val fullKey = KEY_ITEM_PREFIX + mediaId
        val editor = sp.edit().putString(fullKey, json)
        prunePrefix(sp, editor, KEY_ITEM_PREFIX, MAX_ITEM_KEYS, keepKey = fullKey)
        editor.apply()
    }

    fun savePosition(ctx: Context, mediaId: String, positionMs: Long) {
        if (mediaId.isBlank()) return
        val sp = prefs(ctx)
        val fullKey = KEY_POSITION_PREFIX + mediaId
        val editor = sp.edit().putLong(fullKey, positionMs)
        prunePrefix(sp, editor, KEY_POSITION_PREFIX, MAX_POSITION_KEYS, keepKey = fullKey)
        editor.apply()
    }

    /**
     * Clear all persisted account-scoped browse cache entries (continue listening,
     * queue, subscriptions, playlists, favorites, music library, search history,
     * items, and resume positions) on logout or account switch.
     */
    fun clear(ctx: Context) {
        prefs(ctx).edit().clear().apply()
    }

    fun getItem(ctx: Context, mediaId: String): MediaItem? {
        val json = prefs(ctx).getString(KEY_ITEM_PREFIX + mediaId, null) ?: return null
        return parseMusicTrackItem(ctx, json)
    }

    fun resolvePlayableItem(ctx: Context, mediaId: String): MediaItem? {
        if (mediaId.isBlank()) return null
        getItem(ctx, mediaId)?.let { return it }
        for (list in listOf(
            getDownloadsList(ctx),
            getQueueItems(ctx),
            getContinueListeningItems(ctx),
            getMusicLibraryList(ctx),
            getTrendingMusicList(ctx),
            getRadioFavoritesList(ctx),
            getRadioFeaturedList(ctx),
        )) {
            list.firstOrNull { it.mediaId == mediaId }?.let { return it }
        }
        return null
    }

    private fun isTrackListKey(key: String): Boolean {
        return key == "downloads" ||
            key == KEY_QUEUE ||
            key == KEY_CONTINUE_LISTENING ||
            key == KEY_TRENDING_MUSIC ||
            key == KEY_MUSIC_LIBRARY ||
            key == KEY_RADIO_FAVORITES ||
            key == KEY_RADIO_FEATURED ||
            key.startsWith(KEY_EPISODES_PREFIX) ||
            key.startsWith(KEY_PLAYLIST_PREFIX) ||
            key.startsWith(KEY_SEARCH_PREFIX)
    }

    fun getLastPosition(ctx: Context, mediaId: String): Long {
        return prefs(ctx).getLong(KEY_POSITION_PREFIX + mediaId, 0L)
    }

    fun getContinueListeningItems(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_CONTINUE_LISTENING)

    fun getQueueItems(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_QUEUE)

    fun getSubscriptionsList(ctx: Context): List<JSONObject> =
        readJsonArray(ctx, KEY_SUBSCRIPTIONS)

    fun getEpisodes(ctx: Context, key: String): List<MediaItem> =
        readTrackList(ctx, KEY_EPISODES_PREFIX + key)

    fun getTrendingPodcastsList(ctx: Context): List<JSONObject> =
        readJsonArray(ctx, KEY_TRENDING_PODCASTS)

    fun getTrendingMusicList(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_TRENDING_MUSIC)

    fun getMusicLibraryList(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_MUSIC_LIBRARY)

    fun getRadioFavoritesList(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_RADIO_FAVORITES)

    fun getRadioFeaturedList(ctx: Context): List<MediaItem> =
        readTrackList(ctx, KEY_RADIO_FEATURED)

    fun getDownloadsList(ctx: Context): List<MediaItem> =
        readTrackList(ctx, "downloads")

    fun getPlaylistsList(ctx: Context): List<JSONObject> =
        readJsonArray(ctx, KEY_PLAYLISTS)

    fun getPlaylistTrackList(ctx: Context, naddr: String): List<MediaItem> =
        readTrackList(ctx, KEY_PLAYLIST_PREFIX + naddr)

    fun isLiveStreamItem(item: MediaItem): Boolean =
        item.mediaMetadata.extras?.getBoolean(EXTRA_IS_LIVE_STREAM, false) == true

    /**
     * Expanded offline-first search spanning Downloads, Continue Listening,
     * Queue, Music Library, Trending Music, Radio (Favorites + Featured),
     * Subscribed Podcast Shows & cached Episodes, and Playlists.
     */
    fun searchCached(ctx: Context, query: String): List<MediaItem> {
        val q = query.trim().lowercase(Locale.ROOT)
        if (q.isEmpty()) return emptyList()
        val seen = LinkedHashSet<String>()
        val results = mutableListOf<MediaItem>()

        fun matches(item: MediaItem): Boolean {
            val title = item.mediaMetadata.title?.toString()?.lowercase(Locale.ROOT).orEmpty()
            val artist = item.mediaMetadata.artist?.toString()?.lowercase(Locale.ROOT).orEmpty()
            val album = item.mediaMetadata.albumTitle?.toString()?.lowercase(Locale.ROOT).orEmpty()
            return title.contains(q) || artist.contains(q) || album.contains(q)
        }

        fun scan(items: List<MediaItem>) {
            for (item in items) {
                if (matches(item) && seen.add(item.mediaId)) {
                    results.add(item)
                }
            }
        }

        scan(getDownloadsList(ctx))
        scan(getContinueListeningItems(ctx))
        scan(getQueueItems(ctx))
        scan(getMusicLibraryList(ctx))
        scan(getRadioFavoritesList(ctx))
        scan(getRadioFeaturedList(ctx))
        scan(getTrendingMusicList(ctx))

        // Search cached podcast show episodes & playlist tracks.
        val sp = prefs(ctx)
        for (key in sp.all.keys) {
            if (key.startsWith(KEY_EPISODES_PREFIX) || key.startsWith(KEY_PLAYLIST_PREFIX)) {
                scan(readTrackList(ctx, key))
            }
        }
        return results
    }

    fun saveSearchResults(ctx: Context, query: String, items: List<MediaItem>) {
        val sp = prefs(ctx)
        val arr = JSONArray()
        for (item in items) {
            val json = sp.getString(KEY_ITEM_PREFIX + item.mediaId, null) ?: continue
            try {
                arr.put(JSONObject(json))
            } catch (_: Exception) {}
        }
        val fullKey = KEY_SEARCH_PREFIX + query.lowercase(Locale.ROOT)
        val editor = sp.edit().putString(fullKey, arr.toString())
        prunePrefix(sp, editor, KEY_SEARCH_PREFIX, MAX_SEARCH_KEYS, keepKey = fullKey)
        editor.apply()
    }

    fun getSearchResults(ctx: Context, query: String): List<MediaItem> =
        readTrackList(ctx, KEY_SEARCH_PREFIX + query.lowercase(Locale.ROOT))

    private fun readTrackList(ctx: Context, key: String): List<MediaItem> {
        val json = prefs(ctx).getString(key, "[]") ?: "[]"
        if (json.isBlank()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val obj = arr.optJSONObject(i) ?: return@mapNotNull null
                parseMusicTrackItem(ctx, obj.toString())
            }
        } catch (_: Exception) {
            emptyList()
        }
    }

    private fun readJsonArray(ctx: Context, key: String): List<JSONObject> {
        val json = prefs(ctx).getString(key, "[]") ?: "[]"
        if (json.isBlank()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                arr.optJSONObject(i)
            }
        } catch (_: Exception) {
            emptyList()
        }
    }

    @Suppress("UnstableApiUsage")
    private fun parseMusicTrackItem(ctx: Context, json: String): MediaItem? {
        return try {
            val obj = JSONObject(json)
            val mediaId = obj.optString("id").takeIf { it.isNotBlank() } ?: return null
            val isLive = obj.optBoolean("is_live_stream", false)
            val isPodcast = obj.optBoolean("is_podcast", false)
            val durationSecs = obj.optDouble("duration", 0.0).takeIf { !it.isNaN() && it > 0.0 } ?: 0.0
            val mediaUrl = obj.optString("media_url").takeIf { it.isNotBlank() }
            val isHls = obj.optBoolean("is_hls", false) ||
                mediaUrl?.lowercase(Locale.ROOT)?.substringBefore('?')?.endsWith(".m3u8") == true

            val extras = Bundle().apply {
                putBoolean(EXTRA_IS_LIVE_STREAM, isLive)
                putBoolean(EXTRA_IS_HLS, isHls)
                putBoolean(EXTRA_IS_PODCAST, isPodcast)
                if (durationSecs > 0.0) {
                    putDouble(EXTRA_DURATION_SECS, durationSecs)
                    val savedPosMs = getLastPosition(ctx, mediaId)
                    val totalMs = (durationSecs * 1000.0).toLong()
                    if (!isLive && totalMs > 0L && savedPosMs > 0L) {
                        val ratio = (savedPosMs.toDouble() / totalMs.toDouble()).coerceIn(0.0, 1.0)
                        if (ratio >= 0.95) {
                            putInt(
                                MediaConstants.DESCRIPTION_EXTRAS_KEY_COMPLETION_STATUS,
                                MediaConstants.DESCRIPTION_EXTRAS_VALUE_COMPLETION_STATUS_FULLY_PLAYED
                            )
                        } else if (savedPosMs >= 5_000L) {
                            putInt(
                                MediaConstants.DESCRIPTION_EXTRAS_KEY_COMPLETION_STATUS,
                                MediaConstants.DESCRIPTION_EXTRAS_VALUE_COMPLETION_STATUS_PARTIALLY_PLAYED
                            )
                            putDouble(
                                MediaConstants.DESCRIPTION_EXTRAS_KEY_COMPLETION_PERCENTAGE,
                                ratio
                            )
                        }
                    }
                }
            }

            val metadata = MediaMetadata.Builder()
                .setTitle(obj.optString("title"))
                .setArtist(obj.optString("artist"))
                .setAlbumTitle(obj.optString("album").takeIf { it.isNotBlank() && it != "null" })
                .setIsPlayable(true)
                .setIsBrowsable(false)
                .setExtras(extras)
            obj.optString("album_art_url").takeIf { it.isNotBlank() && it != "null" }?.let {
                metadata.setArtworkUri(Uri.parse(it))
            }
            val builder = MediaItem.Builder()
                .setMediaId(mediaId)
                .setUri(mediaUrl?.let { Uri.parse(it) })
                .setMediaMetadata(metadata.build())
            if (isHls) {
                builder.setMimeType(MimeTypes.APPLICATION_M3U8)
            }
            builder.build()
        } catch (_: Exception) { null }
    }
}
