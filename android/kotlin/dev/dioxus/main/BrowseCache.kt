package dev.dioxus.main

import android.content.Context
import android.net.Uri
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import org.json.JSONArray
import org.json.JSONObject

object BrowseCache {
    private const val PREFS_NAME = "nostr_blue_browse"
    private const val KEY_CONTINUE_LISTENING = "continue_listening"
    private const val KEY_QUEUE = "queue"
    private const val KEY_SUBSCRIPTIONS = "subscriptions"
    private const val KEY_TRENDING_PODCASTS = "trending_podcasts"
    private const val KEY_TRENDING_MUSIC = "trending_music"
    private const val KEY_EPISODES_PREFIX = "episodes:"
    private const val KEY_PLAYLISTS = "playlists"
    private const val KEY_PLAYLIST_PREFIX = "playlist:"
    private const val KEY_SEARCH_PREFIX = "search:"
    private const val KEY_ITEM_PREFIX = "item:"
    private const val KEY_POSITION_PREFIX = "position:"
    private const val MAX_ITEM_KEYS = 400
    private const val MAX_POSITION_KEYS = 400
    private const val MAX_SEARCH_KEYS = 30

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

    fun getItem(ctx: Context, mediaId: String): MediaItem? {
        val json = prefs(ctx).getString(KEY_ITEM_PREFIX + mediaId, null) ?: return null
        return parseMusicTrackItem(json)
    }

    fun resolvePlayableItem(ctx: Context, mediaId: String): MediaItem? {
        if (mediaId.isBlank()) return null
        getItem(ctx, mediaId)?.let { return it }
        for (list in listOf(
            getDownloadsList(ctx),
            getQueueItems(ctx),
            getContinueListeningItems(ctx),
            getTrendingMusicList(ctx),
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
            key.startsWith(KEY_EPISODES_PREFIX) ||
            key.startsWith(KEY_PLAYLIST_PREFIX) ||
            key.startsWith(KEY_SEARCH_PREFIX)
    }

    fun getLastPosition(ctx: Context, mediaId: String): Long {
        return prefs(ctx).getLong(KEY_POSITION_PREFIX + mediaId, 0L)
    }

    fun getContinueListeningItems(ctx: Context): List<MediaItem> {
        return readTrackList(ctx, KEY_CONTINUE_LISTENING)
    }

    fun getQueueItems(ctx: Context): List<MediaItem> {
        return readTrackList(ctx, KEY_QUEUE)
    }

    fun getSubscriptionsList(ctx: Context): List<JSONObject> {
        return readJsonArray(ctx, KEY_SUBSCRIPTIONS)
    }

    fun getEpisodes(ctx: Context, key: String): List<MediaItem> {
        return readTrackList(ctx, KEY_EPISODES_PREFIX + key)
    }

    fun getTrendingPodcastsList(ctx: Context): List<JSONObject> {
        return readJsonArray(ctx, KEY_TRENDING_PODCASTS)
    }

    fun getTrendingMusicList(ctx: Context): List<MediaItem> {
        return readTrackList(ctx, KEY_TRENDING_MUSIC)
    }

    fun getDownloadsList(ctx: Context): List<MediaItem> {
        return readTrackList(ctx, "downloads")
    }

    fun getPlaylistsList(ctx: Context): List<JSONObject> {
        return readJsonArray(ctx, KEY_PLAYLISTS)
    }

    fun getPlaylistTrackList(ctx: Context, naddr: String): List<MediaItem> {
        return readTrackList(ctx, KEY_PLAYLIST_PREFIX + naddr)
    }

    fun searchCached(ctx: Context, query: String): List<MediaItem> {
        val q = query.lowercase()
        val results = mutableListOf<MediaItem>()
        for (track in getContinueListeningItems(ctx)) {
            if (track.mediaMetadata.title?.toString()?.lowercase()?.contains(q) == true) {
                results.add(track)
            }
        }
        for (track in getQueueItems(ctx)) {
            if (track.mediaMetadata.title?.toString()?.lowercase()?.contains(q) == true) {
                results.add(track)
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
        val fullKey = KEY_SEARCH_PREFIX + query.lowercase()
        val editor = sp.edit().putString(fullKey, arr.toString())
        prunePrefix(sp, editor, KEY_SEARCH_PREFIX, MAX_SEARCH_KEYS, keepKey = fullKey)
        editor.apply()
    }

    fun getSearchResults(ctx: Context, query: String): List<MediaItem> {
        return readTrackList(ctx, KEY_SEARCH_PREFIX + query.lowercase())
    }

    private fun readTrackList(ctx: Context, key: String): List<MediaItem> {
        val json = prefs(ctx).getString(key, "[]") ?: "[]"
        if (json.isBlank()) return emptyList()
        return try {
            val arr = JSONArray(json)
            (0 until arr.length()).mapNotNull { i ->
                val obj = arr.optJSONObject(i) ?: return@mapNotNull null
                parseMusicTrackItem(obj.toString())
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

    private fun parseMusicTrackItem(json: String): MediaItem? {
        return try {
            val obj = JSONObject(json)
            val mediaId = obj.optString("id").takeIf { it.isNotBlank() } ?: return null
            val metadata = MediaMetadata.Builder()
                .setTitle(obj.optString("title"))
                .setArtist(obj.optString("artist"))
                .setAlbumTitle(obj.optString("album").takeIf { it.isNotBlank() && it != "null" })
                .setIsPlayable(true)
                .setIsBrowsable(false)
            obj.optString("album_art_url").takeIf { it.isNotBlank() && it != "null" }?.let {
                metadata.setArtworkUri(Uri.parse(it))
            }
            val mediaUrl = obj.optString("media_url").takeIf { it.isNotBlank() }
            MediaItem.Builder()
                .setMediaId(mediaId)
                .setUri(mediaUrl?.let { Uri.parse(it) })
                .setMediaMetadata(metadata.build())
                .build()
        } catch (_: Exception) { null }
    }
}
