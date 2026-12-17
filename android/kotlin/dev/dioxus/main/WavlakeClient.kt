package dev.dioxus.main

import android.content.Context
import android.net.Uri
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONArray
import java.net.URLEncoder
import java.util.concurrent.TimeUnit

object WavlakeClient {
    private const val BASE = "https://wavlake.com/api/v1"
    @Volatile
    private var client: OkHttpClient = buildClient(null)

    private fun buildClient(proxy: java.net.Proxy?): OkHttpClient {
        val builder = OkHttpClient.Builder()
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(8, TimeUnit.SECONDS)
        if (proxy != null) {
            builder.proxy(proxy)
        }
        return builder.build()
    }

    fun setClient(newClient: OkHttpClient) {
        client = newClient.newBuilder()
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(8, TimeUnit.SECONDS)
            .build()
    }

    fun setProxy(proxy: java.net.Proxy?) {
        client = buildClient(proxy)
    }

    fun search(ctx: Context, term: String, max: Int = 21): List<MediaItem> {
        val url = "$BASE/content/search?term=${URLEncoder.encode(term, "UTF-8")}"
        val request = Request.Builder().url(url).build()
        return try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return emptyList()
                val body = response.body?.string() ?: return emptyList()
                val arr = JSONArray(body)
                val results = mutableListOf<MediaItem>()
                for (i in 0 until arr.length()) {
                    if (results.size >= max) break
                    val obj = arr.getJSONObject(i)
                    val type = obj.optString("type", "")
                    if (type != "track") continue
                    val item = resolveTrackItem(ctx, obj)
                    if (item != null) {
                        results.add(item)
                    }
                }
                results
            }
        } catch (_: Exception) { emptyList() }
    }

    private fun resolveTrackItem(ctx: Context, searchResult: org.json.JSONObject): MediaItem? {
        val id = searchResult.optString("id").takeIf { it.isNotBlank() } ?: return null
        val title = searchResult.optString("title", searchResult.optString("name"))
        val artist = searchResult.optString("artist")
        val art = searchResult.optString("albumArtUrl").takeIf { it.isNotBlank() }
            ?: searchResult.optString("artistArtUrl").takeIf { it.isNotBlank() }
        val duration = searchResult.optInt("duration", 0)
        val trackUrl = "$BASE/content/track/$id"
        val request = Request.Builder().url(trackUrl).build()
        return try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return null
                val body = response.body?.string() ?: return null
                val trackArr = JSONArray(body)
                if (trackArr.length() == 0) return null
                val trackObj = trackArr.getJSONObject(0)
                val mediaUrl = trackObj.optString("mediaUrl").takeIf { it.isNotBlank() } ?: return null
                val mediaId = "track:wavlake:$id"
                val cacheObj = org.json.JSONObject().apply {
                    put("id", mediaId)
                    put("title", title)
                    put("artist", artist)
                    if (!art.isNullOrBlank()) put("album_art_url", art)
                    put("media_url", mediaUrl)
                }
                BrowseCache.saveItemJson(ctx, mediaId, cacheObj.toString())
                val metadata = MediaMetadata.Builder()
                    .setTitle(title)
                    .setArtist(artist)
                    .setIsPlayable(true)
                    .setIsBrowsable(false)
                art?.let { metadata.setArtworkUri(Uri.parse(it)) }
                if (duration > 0) metadata.setDurationMs(duration.toLong() * 1000)
                MediaItem.Builder()
                    .setMediaId(mediaId)
                    .setUri(Uri.parse(mediaUrl))
                    .setMediaMetadata(metadata.build())
                    .build()
            }
        } catch (_: Exception) { null }
    }
}
