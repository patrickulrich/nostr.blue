use lru::LruCache;
use nostrblue_platform::http::{
    http_client, read_response_json_bounded, read_response_text_bounded, send_with_timeout,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
// `universal_time::Instant` is `performance.now()` on wasm — `std::time::Instant`
// panics at runtime there ("time not implemented on this platform").
use universal_time::Instant;

/// Maximum cached rankings queries kept in memory.
const MAX_RANKINGS_CACHE_ENTRIES: usize = 64;
/// Maximum response body size for Wavlake JSON endpoints.
const MAX_WAVLAKE_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum error body size read for diagnostic logging.
const MAX_WAVLAKE_ERROR_BYTES: usize = 16 * 1024;

/// Bounded short-TTL LRU cache for rankings — genre/day filter toggles on
/// /music all hit the same endpoint; 60s collapses rapid toggling into one HTTP
/// round trip while bounding memory growth.
type RankingsCache = LruCache<String, (Instant, Vec<WavlakeTrack>)>;
static RANKINGS_CACHE: LazyLock<Mutex<RankingsCache>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(MAX_RANKINGS_CACHE_ENTRIES).expect("non-zero rankings cache cap"),
    ))
});
const RANKINGS_TTL: Duration = Duration::from_secs(60);

fn get_cached_rankings(cache_key: &str) -> Option<Vec<WavlakeTrack>> {
    let mut cache = RANKINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, tracks)) = cache.get(cache_key) {
        if at.elapsed() < RANKINGS_TTL {
            return Some(tracks.clone());
        }
        cache.pop(cache_key);
    }
    None
}

fn put_cached_rankings(cache_key: String, tracks: Vec<WavlakeTrack>) {
    let mut cache = RANKINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.put(cache_key, (Instant::now(), tracks));
}
/// Wavlake API base URL
const WAVLAKE_API_BASE: &str = "https://wavlake.com/api/v1";

/// Validate a Wavlake track/album/artist/playlist identifier before
/// interpolating it into an API path segment.
///
/// Accepts UUIDs and `[A-Za-z0-9_-]` slugs (1..=64 chars), rejecting path
/// traversal (`..`, `/`, `\`), query/fragment delimiters (`?`, `#`), and
/// percent-encoding (`%`).
pub fn is_valid_wavlake_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
/// A track from Wavlake
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WavlakeTrack {
    pub id: String,
    pub title: String,
    #[serde(rename = "albumTitle")]
    pub album_title: String,
    pub artist: String,
    #[serde(rename = "artistId")]
    pub artist_id: String,
    #[serde(rename = "albumId")]
    pub album_id: String,
    #[serde(rename = "artistArtUrl")]
    pub artist_art_url: String,
    #[serde(rename = "albumArtUrl")]
    pub album_art_url: String,
    #[serde(rename = "mediaUrl")]
    pub media_url: String,
    pub duration: u32,
    #[serde(rename = "releaseDate", default)]
    pub release_date: Option<String>,
    #[serde(rename = "msatTotal")]
    pub msat_total: String,
    #[serde(rename = "artistNpub", default)]
    pub artist_npub: Option<String>,
    pub order: Option<u32>,
    pub url: Option<String>,
}
/// One page of the `/content/tracks` catalog listing (newest first).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakeTracksPage {
    pub tracks: Vec<WavlakeTrack>,
    /// Opaque pagination cursor; `None` on the last page.
    #[serde(rename = "nextCursor", default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub total: u64,
}
/// A Wavlake artist with their albums
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakeArtist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(rename = "artistArtUrl", default)]
    pub artist_art_url: Option<String>,
    pub albums: Vec<WavlakeAlbumSummary>,
    #[serde(rename = "artistNpub")]
    pub artist_npub: Option<String>,
}
/// Summary information about an album
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakeAlbumSummary {
    pub id: String,
    pub title: String,
    #[serde(rename = "albumArtUrl")]
    pub album_art_url: String,
    #[serde(rename = "releaseDate")]
    pub release_date: String,
}
/// Full album information with tracks
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakeAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(rename = "artistUrl", default)]
    pub artist_url: Option<String>,
    #[serde(rename = "artistArtUrl", default)]
    pub artist_art_url: Option<String>,
    #[serde(rename = "albumArtUrl", default)]
    pub album_art_url: Option<String>,
    #[serde(rename = "releaseDate")]
    pub release_date: String,
    pub tracks: Vec<WavlakeTrack>,
}
/// Search result from Wavlake
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WavlakeSearchResult {
    pub id: String,
    pub name: String,
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub result_type: String,
    #[serde(rename = "albumArtUrl")]
    pub album_art_url: Option<String>,
    #[serde(rename = "artistArtUrl")]
    pub artist_art_url: Option<String>,
    #[serde(rename = "albumId")]
    pub album_id: Option<String>,
    #[serde(rename = "albumTitle")]
    pub album_title: Option<String>,
    #[serde(rename = "artistId")]
    pub artist_id: Option<String>,
    pub artist: Option<String>,
    pub duration: Option<u32>,
}
/// Playlist from Wavlake
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakePlaylist {
    #[serde(rename = "userId")]
    pub user_id: String,
    pub title: String,
    pub tracks: Vec<WavlakeTrack>,
}
/// LNURL response from Wavlake
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WavlakeLnurlResponse {
    pub lnurl: String,
}
/// Wavlake API client
pub struct WavlakeAPI {
    base_url: String,
}
/// Standalone helper function to get artist
pub async fn get_artist(artist_id: &str) -> Result<WavlakeArtist, String> {
    let api = WavlakeAPI::new();
    api.get_artist(artist_id).await
}
/// Standalone helper function to get album
pub async fn get_album(album_id: &str) -> Result<WavlakeAlbum, String> {
    let api = WavlakeAPI::new();
    api.get_album(album_id).await
}
impl WavlakeAPI {
    /// Create a new Wavlake API client
    pub fn new() -> Self {
        Self {
            base_url: WAVLAKE_API_BASE.to_string(),
        }
    }
    /// Fetch one page of the full music catalog (`/content/tracks`).
    ///
    /// Returns every publicly listenable track, NEWEST FIRST, in pages of up
    /// to 100. This is the endpoint for "fresh music" listings — the
    /// rankings endpoint only supports zap-sorted charts now. Cursors are
    /// opaque/stateless; pass `None` for the first page. Rate limited per IP
    /// (30/min).
    pub async fn get_tracks_page(
        &self,
        genre: Option<&str>,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<WavlakeTracksPage, String> {
        let mut params = vec![("limit", limit.to_string())];
        if let Some(g) = genre {
            params.push(("genre", g.to_string()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_string()));
        }
        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("{}/content/tracks?{}", self.base_url, query_string);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake tracks page").await?;
        if !response.status().is_success() {
            return Err(format!("Tracks page failed: HTTP {}", response.status()));
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse tracks page: {}", e))
    }
    /// Search for content on Wavlake
    pub async fn search_content(&self, term: &str) -> Result<Vec<WavlakeSearchResult>, String> {
        let url = format!(
            "{}/content/search?term={}",
            self.base_url,
            urlencoding::encode(term),
        );
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "search Wavlake").await?;
        if !response.status().is_success() {
            return Err(format!("Search failed: HTTP {}", response.status()));
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse search results: {}", e))
    }
    /// Get rankings/trending tracks
    pub async fn get_rankings(
        &self,
        sort: &str,
        days: Option<u32>,
        start_date: Option<&str>,
        end_date: Option<&str>,
        genre: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<WavlakeTrack>, String> {
        let mut params = vec![("sort", sort.to_string())];
        if let Some(d) = days {
            params.push(("days", d.to_string()));
        }
        if let Some(sd) = start_date {
            params.push(("startDate", sd.to_string()));
        }
        if let Some(ed) = end_date {
            params.push(("endDate", ed.to_string()));
        }
        if let Some(g) = genre {
            params.push(("genre", g.to_string()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let query_string = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let cache_key = query_string.clone();
        if let Some(tracks) = get_cached_rankings(&cache_key) {
            return Ok(tracks);
        }
        let url = format!("{}/content/rankings?{}", self.base_url, query_string);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake rankings").await?;
        if !response.status().is_success() {
            return Err(format!("Rankings failed: HTTP {}", response.status()));
        }
        let tracks: Vec<WavlakeTrack> =
            read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
                .await
                .map_err(|e| format!("Failed to parse rankings: {}", e))?;
        put_cached_rankings(cache_key, tracks.clone());
        Ok(tracks)
    }
    /// Get a specific track
    pub async fn get_track(&self, track_id: &str) -> Result<WavlakeTrack, String> {
        let track_id = track_id.trim();
        if !is_valid_wavlake_id(track_id) {
            return Err("Invalid Wavlake track ID".to_string());
        }
        let url = format!("{}/content/track/{}", self.base_url, track_id);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake track").await?;
        if !response.status().is_success() {
            return Err(format!("Track fetch failed: HTTP {}", response.status()));
        }
        let result: Vec<WavlakeTrack> =
            read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
                .await
                .map_err(|e| format!("Failed to parse track: {}", e))?;
        result
            .into_iter()
            .next()
            .ok_or_else(|| "No track found".to_string())
    }
    /// Get an artist's information
    pub async fn get_artist(&self, artist_id: &str) -> Result<WavlakeArtist, String> {
        let artist_id = artist_id.trim();
        if !is_valid_wavlake_id(artist_id) {
            return Err("Invalid Wavlake artist ID".to_string());
        }
        let url = format!("{}/content/artist/{}", self.base_url, artist_id);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake artist").await?;
        if !response.status().is_success() {
            return Err(format!("Artist fetch failed: HTTP {}", response.status()));
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse artist: {}", e))
    }
    /// Get an album's information
    pub async fn get_album(&self, album_id: &str) -> Result<WavlakeAlbum, String> {
        let album_id = album_id.trim();
        if !is_valid_wavlake_id(album_id) {
            return Err("Invalid Wavlake album ID".to_string());
        }
        let url = format!("{}/content/album/{}", self.base_url, album_id);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake album").await?;
        if !response.status().is_success() {
            return Err(format!("Album fetch failed: HTTP {}", response.status()));
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse album: {}", e))
    }
    /// Get a playlist
    pub async fn get_playlist(&self, playlist_id: &str) -> Result<WavlakePlaylist, String> {
        let playlist_id = playlist_id.trim();
        if !is_valid_wavlake_id(playlist_id) {
            return Err("Invalid Wavlake playlist ID".to_string());
        }
        let url = format!("{}/content/playlist/{}", self.base_url, playlist_id);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake playlist").await?;
        if !response.status().is_success() {
            return Err(format!("Playlist fetch failed: HTTP {}", response.status()));
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse playlist: {}", e))
    }
    /// Get LNURL for lightning payments
    pub async fn get_lnurl(
        &self,
        content_id: &str,
        app_id: Option<&str>,
    ) -> Result<WavlakeLnurlResponse, String> {
        let encoded_content_id = urlencoding::encode(content_id);
        let url = if let Some(app) = app_id {
            let encoded_app_id = urlencoding::encode(app);
            format!(
                "{}/lnurl?contentId={}&appId={}",
                self.base_url, encoded_content_id, encoded_app_id
            )
        } else {
            format!("{}/lnurl?contentId={}", self.base_url, encoded_content_id)
        };
        log::debug!("Requesting LNURL from: {}", url);
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&url), "fetch Wavlake LNURL").await?;
        if !response.status().is_success() {
            let status = response.status();
            let body = read_response_text_bounded(response, MAX_WAVLAKE_ERROR_BYTES)
                .await
                .unwrap_or_else(|_| "Unable to read body".to_string());
            let body_truncated: String = body.chars().take(200).collect();
            log::debug!("LNURL error body (status {}): {}", status, body_truncated);
            let error_msg = format!("LNURL fetch failed with status {}", status);
            log::error!("{}", error_msg);
            return Err(error_msg);
        }
        read_response_json_bounded(response, MAX_WAVLAKE_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("Failed to parse LNURL response: {}", e))
    }
}
impl Default for WavlakeAPI {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wavlake_id_validation_rejects_traversal_and_delimiters() {
        assert!(is_valid_wavlake_id("12345678-1234-5678-9abc-123456789abc"));
        assert!(is_valid_wavlake_id("track_slug-01"));
        assert!(!is_valid_wavlake_id(""));
        assert!(!is_valid_wavlake_id("../lnurl"));
        assert!(!is_valid_wavlake_id("a/b"));
        assert!(!is_valid_wavlake_id("a?foo=bar"));
        assert!(!is_valid_wavlake_id("a#frag"));
        assert!(!is_valid_wavlake_id("a%2fb"));
        assert!(!is_valid_wavlake_id("a..b"));
        assert!(!is_valid_wavlake_id(&"a".repeat(65)));
    }

    #[test]
    fn rankings_cache_is_bounded_by_lru_cap() {
        {
            let mut cache = RANKINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.clear();
        }
        for i in 0..(MAX_RANKINGS_CACHE_ENTRIES + 16) {
            put_cached_rankings(format!("sort=sats&genre=g{i}"), Vec::new());
        }
        let len = RANKINGS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        assert_eq!(len, MAX_RANKINGS_CACHE_ENTRIES);
        assert!(get_cached_rankings("sort=sats&genre=g0").is_none());
        assert!(
            get_cached_rankings(&format!("sort=sats&genre=g{}", MAX_RANKINGS_CACHE_ENTRIES + 15))
                .is_some()
        );
    }
}
