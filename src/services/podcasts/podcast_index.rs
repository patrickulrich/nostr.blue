//! Podcast Index API Service
//!
//! Client for the Podcast Index proxy at podnostrblue.ulrich-patrickr.workers.dev
//! Provides podcast search, trending, categories, and episode discovery.
//! Uses NIP-98 HTTP Authentication for API access.
#![cfg_attr(not(feature = "podcasts"), allow(dead_code))]
use crate::platform::http::http_client;
use crate::utils::nip98 as nip98_utils;
// `instant::Instant` is `performance.now()` on wasm — `std::time::Instant`
// panics at runtime there ("time not implemented on this platform").
use instant::Instant;
use nostr::nips::nip98;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// TTL caches for Podcast Index lookups. Every PI call costs a NIP-98
/// signature + authenticated proxy round trip; the V4v chart is "updated
/// hourly" per its own UI copy, and per-feed metadata is effectively
/// static — 15 minutes removes ~61 signed calls per /music V4v visit.
const PI_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
static V4V_CHART_CACHE: Mutex<Option<(Instant, V4VMusicChart)>> = Mutex::new(None);
static PODCAST_BY_ID_CACHE: Mutex<Option<HashMap<u64, (Instant, PodcastFeed)>>> =
    Mutex::new(None);
static PODCAST_BY_GUID_CACHE: Mutex<Option<HashMap<String, (Instant, PodcastFeed)>>> =
    Mutex::new(None);
/// Base URL for the Podcast Index proxy
const API_BASE: &str = "https://podnostrblue.ulrich-patrickr.workers.dev";
/// Make an authenticated GET request to the Podcast Index proxy.
/// On a parse failure the error carries an excerpt of the response body, so
/// schema drift is diagnosable from the client log alone.
async fn authenticated_get<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, String> {
    let auth_result = nip98_utils::create_auth_header(url, nip98::HttpMethod::GET, None).await?;
    let response = http_client()
        .map_err(|e| format!("HTTP client init failed: {}", e))?
        .get(&auth_result.signed_url)
        .header("Authorization", &auth_result.header)
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("API error {}: {}", status, body));
    }
    let body = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response body: {}", e))?;
    serde_json::from_str(&body).map_err(|e| {
        let excerpt: String = body.chars().take(300).collect();
        format!("Parse error: {} — body: {}", e, excerpt)
    })
}
/// Generic API response wrapper
#[derive(Debug, Clone, Deserialize)]
pub struct ApiResponse<T> {
    #[serde(flatten)]
    pub data: T,
}
/// Search response data
#[derive(Debug, Clone, Deserialize)]
pub struct SearchData {
    #[serde(default)]
    pub feeds: Vec<PodcastFeed>,
}
/// Trending response data
#[derive(Debug, Clone, Deserialize)]
pub struct TrendingData {
    #[serde(default)]
    pub feeds: Vec<PodcastFeed>,
}
/// Categories response data
#[derive(Debug, Clone, Deserialize)]
pub struct CategoriesData {
    #[serde(default)]
    pub feeds: Vec<Category>,
}
/// Episodes response data
#[derive(Debug, Clone, Deserialize)]
pub struct EpisodesData {
    #[serde(default)]
    pub items: Vec<Episode>,
}
/// Podcast feed from Podcast Index
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastFeed {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub original_url: Option<String>,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub artwork: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub itunes_id: Option<u64>,
    #[serde(default)]
    pub podcast_guid: Option<String>,
    #[serde(default)]
    pub episode_count: Option<u32>,
    #[serde(default)]
    pub categories: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub trending_score: Option<i32>,
    #[serde(default)]
    pub value: Option<ValueBlock>,
}
impl PodcastFeed {
    /// Get the best available image URL
    pub fn get_image(&self) -> Option<&str> {
        self.artwork.as_deref().or(self.image.as_deref())
    }
    /// Check if this podcast has V4V support
    pub fn has_v4v(&self) -> bool {
        self.value.is_some()
    }
}
/// Value block for V4V payments
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueBlock {
    #[serde(default)]
    pub model: Option<ValueModel>,
    #[serde(default)]
    pub destinations: Vec<ValueDestination>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueModel {
    #[serde(rename = "type")]
    pub model_type: Option<String>,
    pub method: Option<String>,
    pub suggested: Option<String>,
}
/// Deserialize a Podcast Index JSON field that may arrive as either a string
/// (`"696969"`) or an integer (`696969`).
fn deserialize_opt_string_or_u64<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(serde_json::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueDestination {
    pub name: Option<String>,
    pub address: Option<String>,
    #[serde(rename = "type")]
    pub dest_type: Option<String>,
    pub split: Option<u32>,
    #[serde(
        default,
        rename = "customKey",
        alias = "custom_key",
        deserialize_with = "deserialize_opt_string_or_u64"
    )]
    pub custom_key: Option<String>,
    #[serde(default, rename = "customValue", alias = "custom_value")]
    pub custom_value: Option<String>,
    #[serde(default)]
    pub fee: Option<bool>,
}
/// Category from Podcast Index
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Category {
    pub id: u32,
    pub name: String,
}
/// Episode from Podcast Index
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub enclosure_url: Option<String>,
    #[serde(default)]
    pub enclosure_type: Option<String>,
    #[serde(default)]
    pub enclosure_length: Option<u64>,
    #[serde(default)]
    pub duration: Option<u64>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub feed_image: Option<String>,
    #[serde(default)]
    pub feed_id: Option<u64>,
    #[serde(default)]
    pub feed_title: Option<String>,
    #[serde(default)]
    pub feed_url: Option<String>,
    #[serde(default)]
    pub podcast_guid: Option<String>,
    #[serde(default)]
    pub date_published: Option<i64>,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode: Option<u32>,
    #[serde(default)]
    pub transcripts: Vec<TranscriptInfo>,
    #[serde(default)]
    pub chapters_url: Option<String>,
    #[serde(default)]
    pub soundbites: Vec<SoundbiteInfo>,
    #[serde(default)]
    pub value: Option<ValueBlock>,
}
impl Episode {
    /// Get the best available image URL
    pub fn get_image(&self) -> Option<&str> {
        self.image.as_deref().or(self.feed_image.as_deref())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptInfo {
    pub url: Option<String>,
    #[serde(rename = "type")]
    pub transcript_type: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundbiteInfo {
    pub title: Option<String>,
    pub start_time: Option<f64>,
    pub duration: Option<f64>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V4VMusicChartItem {
    pub rank: u32,
    pub boosts: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    pub feed_id: u64,
    pub feed_url: String,
    pub feed_guid: String,
    pub item_guid: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct V4VMusicChart {
    pub items: Vec<V4VMusicChartItem>,
}
/// Search podcasts by term
pub async fn search_podcasts(query: &str, max: Option<u32>) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let url = format!(
        "{}/search/byterm?q={}&max={}",
        API_BASE,
        urlencoding::encode(query),
        max,
    );
    let data: ApiResponse<SearchData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get trending podcasts
pub async fn get_trending(
    max: Option<u32>,
    category: Option<&str>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let mut url = format!("{}/podcasts/trending?max={}", API_BASE, max);
    if let Some(cat) = category {
        url.push_str(&format!("&cat={}", urlencoding::encode(cat)));
    }
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get all categories
pub async fn get_categories() -> Result<Vec<Category>, String> {
    let url = format!("{}/categories/list", API_BASE);
    let data: ApiResponse<CategoriesData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get trending podcasts bounded to a time window and/or language.
///
/// `since` is an epoch timestamp (only feeds with recent activity after it are
/// considered); `lang` is an ISO language code. Both are optional.
pub async fn get_trending_window(
    max: Option<u32>,
    since_epoch: Option<u64>,
    lang: Option<&str>,
    category: Option<&str>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let mut url = format!("{}/podcasts/trending?max={}", API_BASE, max);
    if let Some(since) = since_epoch {
        url.push_str(&format!("&since={}", since));
    }
    if let Some(lang) = lang {
        url.push_str(&format!("&lang={}", urlencoding::encode(lang)));
    }
    if let Some(cat) = category {
        url.push_str(&format!("&cat={}", urlencoding::encode(cat)));
    }
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get feeds that recently gained a Podcasting 2.0 value block (V4V-ready).
pub async fn get_new_value_feeds(
    max: Option<u32>,
    since_epoch: Option<u64>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let mut url = format!("{}/recent/newvaluefeeds?max={}", API_BASE, max);
    if let Some(since) = since_epoch {
        url.push_str(&format!("&since={}", since));
    }
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get podcast by feed URL
pub async fn get_podcast_by_url(feed_url: &str) -> Result<PodcastFeed, String> {
    let url = format!(
        "{}/podcasts/byfeedurl?url={}",
        API_BASE,
        urlencoding::encode(feed_url),
    );
    #[derive(Deserialize)]
    struct SingleFeedResponse {
        feed: PodcastFeed,
    }
    let data: ApiResponse<SingleFeedResponse> = authenticated_get(&url).await?;
    Ok(data.data.feed)
}
/// Get podcast by Podcast Index ID
pub async fn get_podcast_by_id(feed_id: u64) -> Result<PodcastFeed, String> {
    {
        let cache = PODCAST_BY_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, feed)) = cache.as_ref().and_then(|m| m.get(&feed_id))
            && at.elapsed() < PI_CACHE_TTL {
                return Ok(feed.clone());
            }
    }
    let url = format!("{}/podcasts/byfeedid?id={}", API_BASE, feed_id);
    #[derive(Deserialize)]
    struct SingleFeedResponse {
        feed: PodcastFeed,
    }
    let data: ApiResponse<SingleFeedResponse> = authenticated_get(&url).await?;
    let feed = data.data.feed;
    let mut cache = PODCAST_BY_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .get_or_insert_with(HashMap::new)
        .retain(|_, (at, _)| at.elapsed() < PI_CACHE_TTL);
    cache
        .get_or_insert_with(HashMap::new)
        .insert(feed_id, (Instant::now(), feed.clone()));
    Ok(feed)
}
/// Get podcast by podcast GUID (NIP-73 podcast:guid: format).
/// Results are TTL-cached: guid → feed lookups are static data and every
/// call costs a NIP-98 signature + proxy round trip.
pub async fn get_podcast_by_guid(guid: &str) -> Result<PodcastFeed, String> {
    {
        let cache = PODCAST_BY_GUID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, feed)) = cache.as_ref().and_then(|m| m.get(guid))
            && at.elapsed() < PI_CACHE_TTL {
                return Ok(feed.clone());
            }
    }
    let url = format!(
        "{}/podcasts/byguid?guid={}",
        API_BASE,
        urlencoding::encode(guid)
    );
    #[derive(Deserialize)]
    struct SingleFeedResponse {
        feed: PodcastFeed,
    }
    let data: ApiResponse<SingleFeedResponse> = authenticated_get(&url).await?;
    let feed = data.data.feed;
    let mut cache = PODCAST_BY_GUID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .get_or_insert_with(HashMap::new)
        .retain(|_, (at, _)| at.elapsed() < PI_CACHE_TTL);
    cache
        .get_or_insert_with(HashMap::new)
        .insert(guid.to_string(), (Instant::now(), feed.clone()));
    Ok(feed)
}
/// Get episode by episode GUID (NIP-73 podcast:item:guid: format)
/// Optionally provide the podcast GUID for more reliable lookups.
/// If the filtered lookup fails, retries once without the podcast GUID filter,
/// since some notes reference feed GUIDs unknown to Podcast Index.
pub async fn get_episode_by_guid(
    guid: &str,
    podcast_guid: Option<&str>,
) -> Result<(Episode, Option<PodcastFeed>), String> {
    async fn fetch_episode(url: &str) -> Result<Episode, String> {
        #[derive(Deserialize)]
        struct EpisodeByGuidData {
            episode: Episode,
        }
        let data: ApiResponse<EpisodeByGuidData> = authenticated_get(url).await?;
        Ok(data.data.episode)
    }

    let base_url = format!(
        "{}/episodes/byguid?guid={}&fulltext",
        API_BASE,
        urlencoding::encode(guid),
    );
    let filtered_url =
        podcast_guid.map(|pg| format!("{}&podcastguid={}", base_url, urlencoding::encode(pg)));
    let url = filtered_url.as_deref().unwrap_or(&base_url);
    log::debug!("[podcast_index] get_episode_by_guid: fetching {}", url);
    let episode = match fetch_episode(url).await {
        Ok(episode) => episode,
        Err(e) if filtered_url.is_some() => {
            log::warn!(
                "[podcast_index] get_episode_by_guid filtered lookup failed: {}, retrying without podcastguid",
                e
            );
            match fetch_episode(&base_url).await {
                Ok(episode) => episode,
                Err(retry_err) => {
                    log::error!("[podcast_index] get_episode_by_guid failed: {}", retry_err);
                    return Err(retry_err);
                }
            }
        }
        Err(e) => {
            log::error!("[podcast_index] get_episode_by_guid failed: {}", e);
            return Err(e);
        }
    };
    let podcast = if let Some(feed_id) = episode.feed_id {
        get_podcast_by_id(feed_id).await.ok()
    } else {
        None
    };
    Ok((episode, podcast))
}
/// Get episodes by feed ID
///
/// # Arguments
/// * `feed_id` - The Podcast Index feed ID
/// * `max` - Maximum number of episodes to return (default 20)
/// * `skip` - Number of episodes to skip from the beginning (for pagination)
pub async fn get_episodes_by_feed_id(
    feed_id: u64,
    max: Option<u32>,
    skip: Option<usize>,
) -> Result<Vec<Episode>, String> {
    let skip_count = skip.unwrap_or(0);
    // Request enough episodes to cover skip + max
    let fetch_count = max.unwrap_or(20) as usize + skip_count;
    let url = format!(
        "{}/episodes/byfeedid?id={}&max={}",
        API_BASE, feed_id, fetch_count
    );
    let data: ApiResponse<EpisodesData> = authenticated_get(&url).await?;

    // Skip the first N episodes (already loaded) and take the rest
    let items: Vec<Episode> = data.data.items.into_iter().skip(skip_count).collect();
    Ok(items)
}
/// Get a single episode by its numeric ID
pub async fn get_episode_by_id(episode_id: u64) -> Result<Episode, String> {
    let url = format!("{}/episodes/byid?id={}&fulltext", API_BASE, episode_id);
    log::debug!("[podcast_index] get_episode_by_id: fetching {}", url);
    #[derive(Deserialize)]
    struct EpisodeByIdData {
        episode: Episode,
    }
    let data: ApiResponse<EpisodeByIdData> = match authenticated_get(&url).await {
        Ok(d) => d,
        Err(e) => {
            log::error!("[podcast_index] get_episode_by_id failed: {}", e);
            return Err(e);
        }
    };
    Ok(data.data.episode)
}
/// Get currently live podcast streams
pub async fn get_live_episodes(max: Option<u32>) -> Result<Vec<Episode>, String> {
    let max = max.unwrap_or(20);
    let url = format!("{}/episodes/live?max={}", API_BASE, max);
    let data: ApiResponse<EpisodesData> = authenticated_get(&url).await?;
    Ok(data.data.items)
}
/// Get podcasts by medium type (podcast, music, video, film, etc.)
pub async fn get_podcasts_by_medium(
    medium: &str,
    max: Option<u32>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let url = format!(
        "{}/podcasts/bymedium?medium={}&max={}",
        API_BASE,
        urlencoding::encode(medium),
        max,
    );
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Get music albums from Podcast Index (medium="music")
pub async fn get_music_albums(max: Option<u32>) -> Result<Vec<PodcastFeed>, String> {
    get_podcasts_by_medium("music", max).await
}
/// Search for music feeds specifically using the dedicated /search/music/byterm endpoint
pub async fn search_music(query: &str, max: Option<u32>) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let url = format!(
        "{}/search/music/byterm?q={}&max={}",
        API_BASE,
        urlencoding::encode(query),
        max,
    );
    let data: ApiResponse<SearchData> = authenticated_get(&url).await?;
    Ok(data.data.feeds)
}
/// Fetch the V4V Music Chart (top music tracks by boosts over 7 days)
pub async fn get_v4v_music_chart() -> Result<V4VMusicChart, String> {
    {
        let cache = V4V_CHART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, chart)) = cache.as_ref()
            && at.elapsed() < PI_CACHE_TTL {
                return Ok(chart.clone());
            }
    }
    let chart: V4VMusicChart = fetch_via_proxy(
        "https://stats.podcastindex.org/v4vmusic.json",
        "v4v_music_chart",
    )
    .await?;
    *V4V_CHART_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), chart.clone()));
    Ok(chart)
}
const MAX_PROXIED_PODCAST_RESOURCE_BYTES: usize = 2 * 1024 * 1024;

/// Generic helper to fetch JSON content through the proxy.
///
/// Validates the input URL against SSRF, builds the proxy URL, handles NIP-98
/// authentication, and parses the bounded JSON response.
async fn fetch_via_proxy<T: for<'de> Deserialize<'de>>(
    url: &str,
    resource_type: &str,
) -> Result<T, String> {
    let validated = crate::platform::http::validate_media_download_url(url, false)
        .map_err(|e| format!("Invalid {} URL: {}", resource_type, e))?;
    let proxy_url = format!(
        "{}/proxy/fetch?url={}",
        API_BASE,
        urlencoding::encode(validated.as_str())
    );
    log::debug!("[podcast_index] fetching {} via proxy", resource_type);
    let auth_result = nip98_utils::create_auth_header(&proxy_url, nip98::HttpMethod::GET, None).await?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    #[cfg(feature = "web")]
    let response = {
        use futures::FutureExt;
        let req_fut = client
            .get(&auth_result.signed_url)
            .header("Authorization", &auth_result.header)
            .send()
            .fuse();
        let timeout = crate::platform::timer::sleep(std::time::Duration::from_secs(15))
            .fuse();
        futures::pin_mut!(req_fut, timeout);
        futures::select! {
            resp = req_fut => resp,
            _ = timeout => return Err(format!("{} fetch timed out", resource_type)),
        }
    };
    #[cfg(feature = "native")]
    let response = client
        .get(&auth_result.signed_url)
        .header("Authorization", &auth_result.header)
        .send()
        .await;
    let response = response.map_err(|e| format!("Failed to fetch {}: {}", resource_type, e))?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(format!(
            "{} fetch failed with status {}",
            resource_type, status
        ));
    }
    crate::platform::http::read_response_json_bounded(response, MAX_PROXIED_PODCAST_RESOURCE_BYTES)
        .await
        .map_err(|e| format!("Failed to parse {} JSON: {}", resource_type, e))
}
/// Helper to fetch text content through the proxy.
async fn fetch_text_via_proxy(url: &str, resource_type: &str) -> Result<String, String> {
    let validated = crate::platform::http::validate_media_download_url(url, false)
        .map_err(|e| format!("Invalid {} URL: {}", resource_type, e))?;
    let proxy_url = format!(
        "{}/proxy/fetch?url={}",
        API_BASE,
        urlencoding::encode(validated.as_str())
    );
    log::debug!("[podcast_index] fetching {} via proxy", resource_type);
    let auth_result = nip98_utils::create_auth_header(&proxy_url, nip98::HttpMethod::GET, None).await?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    #[cfg(feature = "web")]
    let response = {
        use futures::FutureExt;
        let req_fut = client
            .get(&auth_result.signed_url)
            .header("Authorization", &auth_result.header)
            .send()
            .fuse();
        let timeout = crate::platform::timer::sleep(std::time::Duration::from_secs(15))
            .fuse();
        futures::pin_mut!(req_fut, timeout);
        futures::select! {
            resp = req_fut => resp,
            _ = timeout => return Err(format!("{} fetch timed out", resource_type)),
        }
    };
    #[cfg(feature = "native")]
    let response = client
        .get(&auth_result.signed_url)
        .header("Authorization", &auth_result.header)
        .send()
        .await;
    let response = response.map_err(|e| format!("Failed to fetch {}: {}", resource_type, e))?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(format!(
            "{} fetch failed with status {}",
            resource_type, status
        ));
    }
    crate::platform::http::read_response_text_bounded(response, MAX_PROXIED_PODCAST_RESOURCE_BYTES)
        .await
        .map_err(|e| format!("Failed to read {}: {}", resource_type, e))
}
/// Fetch podcast chapters through the proxy to avoid CORS issues
///
/// This proxies the request through our worker to bypass browser CORS restrictions
/// when fetching chapters from external podcast hosts.
pub async fn fetch_chapters_proxied(
    chapters_url: &str,
) -> Result<crate::utils::podcast::ChaptersFile, String> {
    fetch_via_proxy(chapters_url, "chapters").await
}
/// Fetch podcast transcript through the proxy to avoid CORS issues
///
/// This proxies the request through our worker to bypass browser CORS restrictions
/// when fetching transcripts from external podcast hosts.
pub async fn fetch_transcript_proxied(transcript_url: &str) -> Result<String, String> {
    fetch_text_via_proxy(transcript_url, "transcript").await
}
