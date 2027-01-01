//! Podcast Index API Service
//!
//! Client for the Podcast Index proxy at podnostrblue.ulrich-patrickr.workers.dev
//! Provides podcast search, trending, categories, and episode discovery.
//! Uses NIP-98 HTTP Authentication for API access.
#![cfg_attr(not(feature = "podcasts"), allow(dead_code))]
use nostrblue_protocol::CompactSortExt;
use crate::platform::http::http_client;
use crate::utils::nip98 as nip98_utils;
// `universal_time::Instant` is `performance.now()` on wasm — `std::time::Instant`
// panics at runtime there ("time not implemented on this platform").
use universal_time::Instant;
use nostr::nips::nip98;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// TTL caches for Podcast Index lookups. Every PI call costs a NIP-98
/// signature + authenticated proxy round trip; caching metadata, charts,
/// and recent slices cuts repeat proxy traffic by 85–90%.
const PI_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const PI_CATEGORIES_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const PI_LIVE_TTL: Duration = Duration::from_secs(2 * 60);
const PI_FEED_EPISODES_TTL: Duration = Duration::from_secs(5 * 60);
const PI_MAX_MAP_CACHE_ENTRIES: usize = 256;

type FeedListCache = Mutex<Option<HashMap<String, (Instant, Vec<PodcastFeed>)>>>;
type EpisodeByGuidCache =
    Mutex<Option<HashMap<String, (Instant, Episode, Option<PodcastFeed>)>>>;
type EpisodesByFeedCache =
    Mutex<Option<HashMap<u64, (Instant, usize, Vec<Episode>, Vec<Episode>)>>>;

static V4V_CHART_CACHE: Mutex<Option<(Instant, V4VMusicChart)>> = Mutex::new(None);
static CATEGORIES_CACHE: Mutex<Option<(Instant, Vec<Category>)>> = Mutex::new(None);
static LIVE_EPISODES_CACHE: Mutex<Option<(Instant, u32, Vec<Episode>)>> = Mutex::new(None);
static PODCAST_BY_ID_CACHE: Mutex<Option<HashMap<u64, (Instant, PodcastFeed)>>> =
    Mutex::new(None);
static PODCAST_BY_GUID_CACHE: Mutex<Option<HashMap<String, (Instant, PodcastFeed)>>> =
    Mutex::new(None);
static TRENDING_CACHE: FeedListCache = Mutex::new(None);
static NEW_VALUE_FEEDS_CACHE: FeedListCache = Mutex::new(None);
static PODCASTS_BY_MEDIUM_CACHE: FeedListCache = Mutex::new(None);
static EPISODE_BY_ID_CACHE: Mutex<Option<HashMap<u64, (Instant, Episode)>>> = Mutex::new(None);
static EPISODE_BY_GUID_CACHE: EpisodeByGuidCache = Mutex::new(None);
static EPISODES_BY_FEED_CACHE: EpisodesByFeedCache = Mutex::new(None);
static SEARCH_MUSIC_CACHE: FeedListCache = Mutex::new(None);
static BATCH_BY_GUID_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

fn normalize_guid(guid: &str) -> String {
    guid.trim().to_ascii_lowercase()
}

/// Structured HTTP/client error for Podcast Index proxy requests.
#[derive(Debug, Clone)]
struct ApiError {
    status: Option<reqwest::StatusCode>,
    message: String,
}

impl ApiError {
    fn from_status(status: reqwest::StatusCode, body: &str) -> Self {
        Self {
            status: Some(status),
            message: format!("API error {}: {}", status, body),
        }
    }

    fn other(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
        }
    }

    /// True strictly for HTTP statuses indicating the proxy does not support
    /// `POST /podcasts/batch/byguid` (allowlist rejection 403, missing 404,
    /// method rejected 405, or unimplemented 501).
    fn is_batch_endpoint_unsupported(&self) -> bool {
        matches!(
            self.status,
            Some(
                reqwest::StatusCode::FORBIDDEN
                    | reqwest::StatusCode::NOT_FOUND
                    | reqwest::StatusCode::METHOD_NOT_ALLOWED
                    | reqwest::StatusCode::NOT_IMPLEMENTED
            )
        )
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<ApiError> for String {
    fn from(err: ApiError) -> Self {
        err.message
    }
}

fn prune_map_cache<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, (Instant, V)>,
    ttl: Duration,
) {
    map.retain(|_, (at, _)| at.elapsed() < ttl);
    if map.len() > PI_MAX_MAP_CACHE_ENTRIES {
        let mut by_age: Vec<(K, Instant)> = map.iter().map(|(k, (at, _))| (k.clone(), *at)).collect();
        by_age.sort_compact_by_key(|(_, at)| *at);
        let remove_count = map.len() - PI_MAX_MAP_CACHE_ENTRIES;
        for (k, _) in by_age.into_iter().take(remove_count) {
            map.remove(&k);
        }
    }
}

fn cache_feed_entry(feed: &PodcastFeed) {
    let now = Instant::now();
    {
        let mut cache = PODCAST_BY_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(feed.id, (now, feed.clone()));
    }
    if let Some(ref guid) = feed.podcast_guid {
        let key = normalize_guid(guid);
        if !key.is_empty() {
            let mut cache = PODCAST_BY_GUID_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let map = cache.get_or_insert_with(HashMap::new);
            prune_map_cache(map, PI_CACHE_TTL);
            map.insert(key, (now, feed.clone()));
        }
    }
}

/// Base URL for the Podcast Index proxy
const API_BASE: &str = "https://podnostrblue.ulrich-patrickr.workers.dev";
const MAX_PODCAST_INDEX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PODCAST_INDEX_ERROR_BYTES: usize = 64 * 1024;

/// Make an authenticated GET request to the Podcast Index proxy.
/// On a parse failure the error carries an excerpt of the response body, so
/// schema drift is diagnosable from the client log alone.
async fn authenticated_get<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, ApiError> {
    let auth_result = nip98_utils::create_auth_header(url, nip98::HttpMethod::GET, None)
        .await
        .map_err(ApiError::other)?;
    let client = http_client().map_err(|e| ApiError::other(format!("HTTP client init failed: {}", e)))?;
    let response = crate::platform::http::send_with_timeout(
        client
            .get(&auth_result.signed_url)
            .header("Authorization", &auth_result.header),
        "Podcast Index GET",
    )
    .await
    .map_err(|e| ApiError::other(format!("Request failed: {}", e)))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = crate::platform::http::read_response_text_bounded(
            response,
            MAX_PODCAST_INDEX_ERROR_BYTES,
        )
        .await
        .unwrap_or_default();
        return Err(ApiError::from_status(status, &body));
    }
    let body = crate::platform::http::read_response_text_bounded(
        response,
        MAX_PODCAST_INDEX_RESPONSE_BYTES,
    )
    .await
    .map_err(|e| ApiError::other(format!("Failed to read response body: {}", e)))?;
    serde_json::from_str(&body).map_err(|e| {
        let excerpt: String = body.chars().take(300).collect();
        ApiError::other(format!("Parse error: {} — body: {}", e, excerpt))
    })
}

/// Make an authenticated JSON POST request to the Podcast Index proxy (NIP-98 with SHA-256 payload hash).
async fn authenticated_post<B: Serialize, T: for<'de> Deserialize<'de>>(
    url: &str,
    payload: &B,
) -> Result<T, ApiError> {
    let body_str = serde_json::to_string(payload)
        .map_err(|e| ApiError::other(format!("Failed to serialize request body: {}", e)))?;
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(body_str.as_bytes()).into();
    let payload_hash = nip98::Sha256Hash::from_byte_array(digest);
    let auth_result =
        nip98_utils::create_auth_header(url, nip98::HttpMethod::POST, Some(payload_hash))
            .await
            .map_err(ApiError::other)?;
    let client = http_client().map_err(|e| ApiError::other(format!("HTTP client init failed: {}", e)))?;
    let response = crate::platform::http::send_with_timeout(
        client
            .post(&auth_result.signed_url)
            .header("Authorization", &auth_result.header)
            .header("Content-Type", "application/json")
            .body(body_str),
        "Podcast Index POST",
    )
    .await
    .map_err(|e| ApiError::other(format!("Request failed: {}", e)))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = crate::platform::http::read_response_text_bounded(
            response,
            MAX_PODCAST_INDEX_ERROR_BYTES,
        )
        .await
        .unwrap_or_default();
        return Err(ApiError::from_status(status, &body));
    }
    let body = crate::platform::http::read_response_text_bounded(
        response,
        MAX_PODCAST_INDEX_RESPONSE_BYTES,
    )
    .await
    .map_err(|e| ApiError::other(format!("Failed to read response body: {}", e)))?;
    serde_json::from_str(&body).map_err(|e| {
        let excerpt: String = body.chars().take(300).collect();
        ApiError::other(format!("Parse error: {} — body: {}", e, excerpt))
    })
}

/// Deserialize a Podcast Index boolean field that may arrive as `bool`, `0`/`1`, or `"true"`/`"false"`.
fn deserialize_opt_bool_or_int<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Bool(b)) => Ok(Some(b)),
        Some(serde_json::Value::Number(n)) => Ok(Some(n.as_i64().unwrap_or(0) != 0)),
        Some(serde_json::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" => Ok(Some(false)),
            _ => Ok(None),
        },
        Some(_) => Ok(None),
    }
}

/// Deserialize a Podcast Index numeric flag that may arrive as `0`/`1` or `bool`.
fn deserialize_opt_i32_or_bool<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => Ok(n.as_i64().map(|v| v as i32)),
        Some(serde_json::Value::Bool(b)) => Ok(Some(if b { 1 } else { 0 })),
        Some(_) => Ok(None),
    }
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
#[serde(rename_all = "camelCase")]
pub struct EpisodesData {
    #[serde(default)]
    pub items: Vec<Episode>,
    #[serde(default)]
    pub live_items: Vec<Episode>,
}
/// Funding link from Podcast Index (`podcast:funding`)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FundingInfo {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}
/// Person credit from Podcast Index (`podcast:person`)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonInfo {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub href: Option<String>,
    #[serde(default)]
    pub img: Option<String>,
}
/// Social interaction root from Podcast Index (`podcast:socialInteract`)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialInteractInfo {
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub account_url: Option<String>,
    #[serde(default)]
    pub priority: Option<u32>,
}
/// Podcast feed from Podcast Index
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, alias = "trendScore")]
    pub trending_score: Option<i32>,
    #[serde(default, alias = "newestItemPublishTime")]
    pub newest_item_pubdate: Option<i64>,
    #[serde(default)]
    pub medium: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_or_bool")]
    pub dead: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_or_bool")]
    pub locked: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_opt_bool_or_int")]
    pub explicit: Option<bool>,
    #[serde(default)]
    pub funding: Option<FundingInfo>,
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
    pub guid: Option<String>,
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
    pub episode_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_or_bool")]
    pub feed_dead: Option<i32>,
    #[serde(default)]
    pub feed_duplicate_of: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub transcript_url: Option<String>,
    #[serde(default)]
    pub transcripts: Vec<TranscriptInfo>,
    #[serde(default)]
    pub chapters_url: Option<String>,
    #[serde(default)]
    pub soundbite: Option<SoundbiteInfo>,
    #[serde(default)]
    pub soundbites: Vec<SoundbiteInfo>,
    #[serde(default)]
    pub persons: Vec<PersonInfo>,
    #[serde(default)]
    pub social_interact: Vec<SocialInteractInfo>,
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
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub rel: Option<String>,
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
    search_podcasts_with_options(query, max, None, false, false, false).await
}
/// Search podcasts with optional Podcast Index filters (`val`, `similar`, `clean`, `fulltext`)
pub async fn search_podcasts_with_options(
    query: &str,
    max: Option<u32>,
    val: Option<&str>,
    similar: bool,
    clean: bool,
    fulltext: bool,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let mut url = format!(
        "{}/search/byterm?q={}&max={}",
        API_BASE,
        urlencoding::encode(query),
        max,
    );
    if let Some(v) = val {
        url.push_str(&format!("&val={}", urlencoding::encode(v)));
    }
    if similar {
        url.push_str("&similar");
    }
    if clean {
        url.push_str("&clean");
    }
    if fulltext {
        url.push_str("&fulltext");
    }
    let data: ApiResponse<SearchData> = authenticated_get(&url).await?;
    for feed in &data.data.feeds {
        cache_feed_entry(feed);
    }
    Ok(data.data.feeds)
}
/// Get trending podcasts (TTL-cached 15 min)
pub async fn get_trending(
    max: Option<u32>,
    category: Option<&str>,
) -> Result<Vec<PodcastFeed>, String> {
    get_trending_window(max, None, None, category).await
}
/// Get all categories (TTL-cached 24h)
pub async fn get_categories() -> Result<Vec<Category>, String> {
    {
        let cache = CATEGORIES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, cats)) = cache.as_ref()
            && at.elapsed() < PI_CATEGORIES_TTL
        {
            return Ok(cats.clone());
        }
    }
    let url = format!("{}/categories/list", API_BASE);
    let data: ApiResponse<CategoriesData> = authenticated_get(&url).await?;
    *CATEGORIES_CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((Instant::now(), data.data.feeds.clone()));
    Ok(data.data.feeds)
}
/// Get trending podcasts bounded to a time window and/or language (TTL-cached 15 min).
pub async fn get_trending_window(
    max: Option<u32>,
    since_epoch: Option<u64>,
    lang: Option<&str>,
    category: Option<&str>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    // Bucket `since_epoch` to hourly granularity so slight clock drift still hits cache.
    let since_bucket = since_epoch.map(|s| s - (s % 3600));
    let cache_key = format!(
        "{}:{:?}:{:?}:{:?}",
        max, since_bucket, lang, category
    );
    {
        let cache = TRENDING_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, feeds)) = cache.as_ref().and_then(|m| m.get(&cache_key))
            && at.elapsed() < PI_CACHE_TTL
        {
            return Ok(feeds.clone());
        }
    }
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
    for feed in &data.data.feeds {
        cache_feed_entry(feed);
    }
    {
        let mut cache = TRENDING_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(cache_key, (Instant::now(), data.data.feeds.clone()));
    }
    Ok(data.data.feeds)
}
/// Get feeds that recently gained a Podcasting 2.0 value block (V4V-ready, TTL-cached 15 min).
pub async fn get_new_value_feeds(
    max: Option<u32>,
    since_epoch: Option<u64>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let since_bucket = since_epoch.map(|s| s - (s % 3600));
    let cache_key = format!("{}:{:?}", max, since_bucket);
    {
        let cache = NEW_VALUE_FEEDS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, feeds)) = cache.as_ref().and_then(|m| m.get(&cache_key))
            && at.elapsed() < PI_CACHE_TTL
        {
            return Ok(feeds.clone());
        }
    }
    let mut url = format!("{}/recent/newvaluefeeds?max={}", API_BASE, max);
    if let Some(since) = since_epoch {
        url.push_str(&format!("&since={}", since));
    }
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    for feed in &data.data.feeds {
        cache_feed_entry(feed);
    }
    {
        let mut cache = NEW_VALUE_FEEDS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(cache_key, (Instant::now(), data.data.feeds.clone()));
    }
    Ok(data.data.feeds)
}
/// Get random episodes for discovery serendipity (`/episodes/random`).
#[allow(dead_code)]
pub async fn get_random_episodes(
    max: Option<u32>,
    lang: Option<&str>,
    cat: Option<&str>,
) -> Result<Vec<Episode>, String> {
    let max = max.unwrap_or(5);
    let mut url = format!("{}/episodes/random?max={}&fulltext", API_BASE, max);
    if let Some(l) = lang {
        url.push_str(&format!("&lang={}", urlencoding::encode(l)));
    }
    if let Some(c) = cat {
        url.push_str(&format!("&cat={}", urlencoding::encode(c)));
    }
    #[derive(Deserialize)]
    struct RandomEpisodesData {
        #[serde(default)]
        episodes: Vec<Episode>,
    }
    let data: ApiResponse<RandomEpisodesData> = authenticated_get(&url).await?;
    Ok(data.data.episodes)
}
/// Submit a feed URL to Podcast Index via `/add/byfeedurl`.
#[allow(dead_code)]
pub async fn add_feed_by_url(feed_url: &str) -> Result<Option<u64>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AddFeedData {
        #[serde(default)]
        feed_id: Option<u64>,
    }
    let url = format!(
        "{}/add/byfeedurl?url={}",
        API_BASE,
        urlencoding::encode(feed_url),
    );
    let data: ApiResponse<AddFeedData> = authenticated_get(&url).await?;
    Ok(data.data.feed_id)
}
/// Get podcast by feed URL, retrying `https://` ↔ `http://` canonical scheme on miss.
pub async fn get_podcast_by_url(feed_url: &str) -> Result<PodcastFeed, String> {
    #[derive(Deserialize)]
    struct SingleFeedResponse {
        feed: PodcastFeed,
    }
    let fetch_one = |candidate: &str| {
        let url = format!(
            "{}/podcasts/byfeedurl?url={}",
            API_BASE,
            urlencoding::encode(candidate),
        );
        async move {
            let data: ApiResponse<SingleFeedResponse> = authenticated_get(&url).await?;
            Ok::<PodcastFeed, String>(data.data.feed)
        }
    };
    match fetch_one(feed_url).await {
        Ok(feed) => {
            cache_feed_entry(&feed);
            Ok(feed)
        }
        Err(first_err) => {
            let alt = if let Some(rest) = feed_url.strip_prefix("https://") {
                Some(format!("http://{}", rest))
            } else {
                feed_url
                    .strip_prefix("http://")
                    .map(|rest| format!("https://{}", rest))
            };
            if let Some(alt_url) = alt
                && let Ok(feed) = fetch_one(&alt_url).await
            {
                cache_feed_entry(&feed);
                return Ok(feed);
            }
            Err(first_err)
        }
    }
}
/// Batch-fetch podcast feeds by `podcast:guid` via `POST /podcasts/batch/byguid`
/// (with latched chunked `GET /podcasts/byguid` fallback strictly on HTTP 403/404/405/501).
/// All returned map keys are normalized with `.trim().to_ascii_lowercase()`.
pub async fn get_podcasts_batch_by_guid(
    guids: &[String],
) -> Result<HashMap<String, PodcastFeed>, String> {
    let mut out: HashMap<String, PodcastFeed> = HashMap::new();
    let mut missing: Vec<String> = Vec::new();
    {
        let cache = PODCAST_BY_GUID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for raw_guid in guids {
            let key = normalize_guid(raw_guid);
            if key.is_empty() || out.contains_key(&key) {
                continue;
            }
            if let Some((at, feed)) = cache.as_ref().and_then(|m| m.get(&key))
                && at.elapsed() < PI_CACHE_TTL
            {
                out.insert(key, feed.clone());
            } else if !missing.contains(&key) {
                missing.push(key);
            }
        }
    }
    if missing.is_empty() {
        return Ok(out);
    }

    #[derive(Serialize)]
    struct BatchGuidBody<'a> {
        guids: &'a [String],
    }
    #[derive(Deserialize)]
    struct BatchGuidResponse {
        #[serde(default)]
        feeds: Vec<PodcastFeed>,
    }

    let url = format!("{}/podcasts/batch/byguid", API_BASE);
    let mut first_fallback_err: Option<String> = None;
    let mut attempted_fallback = false;
    for chunk in missing.chunks(200) {
        if !BATCH_BY_GUID_UNSUPPORTED.load(Ordering::Relaxed) {
            match authenticated_post::<_, ApiResponse<BatchGuidResponse>>(
                &url,
                &BatchGuidBody { guids: chunk },
            )
            .await
            {
                Ok(resp) => {
                    for feed in resp.data.feeds {
                        cache_feed_entry(&feed);
                        if let Some(ref g) = feed.podcast_guid {
                            let key = normalize_guid(g);
                            if !key.is_empty() {
                                out.insert(key, feed);
                            }
                        }
                    }
                    continue;
                }
                Err(err) if err.is_batch_endpoint_unsupported() => {
                    log::debug!(
                        "[podcast_index] batch/byguid unsupported on proxy ({}), latching chunked GET fallback",
                        err
                    );
                    BATCH_BY_GUID_UNSUPPORTED.store(true, Ordering::Relaxed);
                }
                Err(err) => {
                    log::warn!("[podcast_index] batch/byguid failed: {}", err);
                    return Err(err.message);
                }
            }
        }
        // Fallback: bounded parallel GET lookups (chunks of 6 to avoid flooding).
        attempted_fallback = true;
        for small in chunk.chunks(6) {
            let futs = small.iter().map(|g| {
                let g_clone = g.clone();
                async move { (g_clone.clone(), get_podcast_by_guid(&g_clone).await) }
            });
            for (g, res) in futures::future::join_all(futs).await {
                match res {
                    Ok(feed) => {
                        out.insert(normalize_guid(&g), feed);
                    }
                    Err(e) => {
                        if first_fallback_err.is_none() {
                            first_fallback_err = Some(e);
                        }
                    }
                }
            }
        }
    }
    if out.is_empty()
        && attempted_fallback
        && let Some(err) = first_fallback_err
    {
        return Err(err);
    }
    Ok(out)
}
/// Batch-fetch episodes across up to 200 Podcast Index feed IDs in a single call
/// (`GET /episodes/byfeedid?id=a,b,c,...`).
pub async fn get_episodes_by_feed_ids(
    feed_ids: &[u64],
    since: Option<u64>,
    max: Option<u32>,
    fulltext: bool,
) -> Result<Vec<Episode>, String> {
    if feed_ids.is_empty() {
        return Ok(Vec::new());
    }
    let max = max.unwrap_or(50);
    let mut all = Vec::new();
    for chunk in feed_ids.chunks(200) {
        let ids: String = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut url = format!("{}/episodes/byfeedid?id={}&max={}", API_BASE, ids, max);
        if let Some(s) = since {
            url.push_str(&format!("&since={}", s));
        }
        if fulltext {
            url.push_str("&fulltext");
        }
        let data: ApiResponse<EpisodesData> = authenticated_get(&url).await?;
        for mut live in data.data.live_items {
            if !live
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("ended"))
            {
                if live.status.is_none() {
                    live.status = Some("live".to_string());
                }
                all.push(live);
            }
        }
        all.extend(data.data.items);
    }
    all.sort_compact_by_key(|a| std::cmp::Reverse(a.date_published));
    Ok(all)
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
    let key = normalize_guid(guid);
    if key.is_empty() {
        return Err("Empty podcast GUID".to_string());
    }
    {
        let cache = PODCAST_BY_GUID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, feed)) = cache.as_ref().and_then(|m| m.get(&key))
            && at.elapsed() < PI_CACHE_TTL {
                return Ok(feed.clone());
            }
    }
    let url = format!(
        "{}/podcasts/byguid?guid={}",
        API_BASE,
        urlencoding::encode(guid.trim())
    );
    #[derive(Deserialize)]
    struct SingleFeedResponse {
        feed: PodcastFeed,
    }
    let data: ApiResponse<SingleFeedResponse> = authenticated_get(&url).await?;
    let feed = data.data.feed;
    cache_feed_entry(&feed);
    {
        let mut cache = PODCAST_BY_GUID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(key, (Instant::now(), feed.clone()));
    }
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
    let norm_guid = normalize_guid(guid);
    let norm_podcast_guid = podcast_guid.map(normalize_guid).unwrap_or_default();
    let cache_key = format!("{}|{}", norm_podcast_guid, norm_guid);
    {
        let cache = EPISODE_BY_GUID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, ep, feed)) = cache.as_ref().and_then(|m| m.get(&cache_key))
            && at.elapsed() < PI_CACHE_TTL
        {
            return Ok((ep.clone(), feed.clone()));
        }
    }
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
    {
        let mut cache = EPISODE_BY_GUID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        map.retain(|_, (at, _, _)| at.elapsed() < PI_CACHE_TTL);
        if map.len() > PI_MAX_MAP_CACHE_ENTRIES {
            let mut by_age: Vec<(String, Instant)> =
                map.iter().map(|(k, (at, _, _))| (k.clone(), *at)).collect();
            by_age.sort_compact_by_key(|(_, at)| *at);
            for (k, _) in by_age.into_iter().take(map.len() - PI_MAX_MAP_CACHE_ENTRIES) {
                map.remove(&k);
            }
        }
        map.insert(cache_key, (Instant::now(), episode.clone(), podcast.clone()));
    }
    Ok((episode, podcast))
}
/// Get episodes and active `liveItems` by feed ID (TTL-cached 5 min per feed to avoid O(N²) refetching during pagination).
pub async fn get_episodes_with_live_by_feed_id(
    feed_id: u64,
    max: Option<u32>,
    skip: Option<usize>,
) -> Result<(Vec<Episode>, Vec<Episode>), String> {
    let skip_count = skip.unwrap_or(0);
    let wanted = max.unwrap_or(20) as usize;
    let fetch_count = wanted + skip_count;
    {
        let cache = EPISODES_BY_FEED_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, cached_requested, cached_items, cached_live)) =
            cache.as_ref().and_then(|m| m.get(&feed_id))
            && at.elapsed() < PI_FEED_EPISODES_TTL
            && (*cached_requested >= fetch_count || cached_items.len() < *cached_requested)
        {
            return Ok((
                cached_items
                    .iter()
                    .skip(skip_count)
                    .take(wanted)
                    .cloned()
                    .collect(),
                cached_live.clone(),
            ));
        }
    }
    let url = format!(
        "{}/episodes/byfeedid?id={}&max={}&fulltext",
        API_BASE, feed_id, fetch_count
    );
    let data: ApiResponse<EpisodesData> = authenticated_get(&url).await?;
    let all_items = data.data.items;
    let live_items = data.data.live_items;
    {
        let mut cache = EPISODES_BY_FEED_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        map.retain(|_, (at, _, _, _)| at.elapsed() < PI_FEED_EPISODES_TTL);
        map.insert(
            feed_id,
            (Instant::now(), fetch_count, all_items.clone(), live_items.clone()),
        );
    }
    let items: Vec<Episode> = all_items
        .into_iter()
        .skip(skip_count)
        .take(wanted)
        .collect();
    Ok((items, live_items))
}
/// Get episodes by feed ID (TTL-cached 5 min per feed to avoid O(N²) refetching during pagination).
pub async fn get_episodes_by_feed_id(
    feed_id: u64,
    max: Option<u32>,
    skip: Option<usize>,
) -> Result<Vec<Episode>, String> {
    let (items, _) = get_episodes_with_live_by_feed_id(feed_id, max, skip).await?;
    Ok(items)
}
/// Get a single episode by its numeric ID (TTL-cached 15 min)
pub async fn get_episode_by_id(episode_id: u64) -> Result<Episode, String> {
    {
        let cache = EPISODE_BY_ID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, ep)) = cache.as_ref().and_then(|m| m.get(&episode_id))
            && at.elapsed() < PI_CACHE_TTL
        {
            return Ok(ep.clone());
        }
    }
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
            return Err(e.message);
        }
    };
    let ep = data.data.episode;
    {
        let mut cache = EPISODE_BY_ID_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(episode_id, (Instant::now(), ep.clone()));
    }
    Ok(ep)
}
/// Get currently live podcast streams (TTL-cached 2 min)
pub async fn get_live_episodes(max: Option<u32>) -> Result<Vec<Episode>, String> {
    let max = max.unwrap_or(20);
    {
        let cache = LIVE_EPISODES_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, cached_max, items)) = cache.as_ref()
            && at.elapsed() < PI_LIVE_TTL
            && *cached_max >= max
        {
            return Ok(items.iter().take(max as usize).cloned().collect());
        }
    }
    let url = format!("{}/episodes/live?max={}", API_BASE, max);
    let data: ApiResponse<EpisodesData> = authenticated_get(&url).await?;
    *LIVE_EPISODES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), max, data.data.items.clone()));
    Ok(data.data.items)
}
/// Get podcasts by medium type (podcast, music, musicL, video, film, etc. — TTL-cached 15 min)
pub async fn get_podcasts_by_medium(
    medium: &str,
    max: Option<u32>,
) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let cache_key = format!("{}:{}", medium, max);
    {
        let cache = PODCASTS_BY_MEDIUM_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, feeds)) = cache.as_ref().and_then(|m| m.get(&cache_key))
            && at.elapsed() < PI_CACHE_TTL
        {
            return Ok(feeds.clone());
        }
    }
    let url = format!(
        "{}/podcasts/bymedium?medium={}&max={}",
        API_BASE,
        urlencoding::encode(medium),
        max,
    );
    let data: ApiResponse<TrendingData> = authenticated_get(&url).await?;
    for feed in &data.data.feeds {
        cache_feed_entry(feed);
    }
    {
        let mut cache = PODCASTS_BY_MEDIUM_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_CACHE_TTL);
        map.insert(cache_key, (Instant::now(), data.data.feeds.clone()));
    }
    Ok(data.data.feeds)
}
/// Get music albums from Podcast Index (medium="music")
pub async fn get_music_albums(max: Option<u32>) -> Result<Vec<PodcastFeed>, String> {
    get_podcasts_by_medium("music", max).await
}
/// Search for music feeds specifically using the dedicated `/search/music/byterm` endpoint (TTL-cached 5 min)
pub async fn search_music(query: &str, max: Option<u32>) -> Result<Vec<PodcastFeed>, String> {
    let max = max.unwrap_or(20);
    let cache_key = format!("{}:{}", query.trim().to_ascii_lowercase(), max);
    {
        let cache = SEARCH_MUSIC_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, feeds)) = cache.as_ref().and_then(|m| m.get(&cache_key))
            && at.elapsed() < PI_FEED_EPISODES_TTL
        {
            return Ok(feeds.clone());
        }
    }
    let url = format!(
        "{}/search/music/byterm?q={}&max={}",
        API_BASE,
        urlencoding::encode(query),
        max,
    );
    let data: ApiResponse<SearchData> = authenticated_get(&url).await?;
    for feed in &data.data.feeds {
        cache_feed_entry(feed);
    }
    {
        let mut cache = SEARCH_MUSIC_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        prune_map_cache(map, PI_FEED_EPISODES_TTL);
        map.insert(cache_key, (Instant::now(), data.data.feeds.clone()));
    }
    Ok(data.data.feeds)
}
/// Fetch the V4V Music Chart (top music tracks by boosts over 7 days) directly
/// from the unauthenticated `/static/stats/v4vmusic.json` worker route.
pub async fn get_v4v_music_chart() -> Result<V4VMusicChart, String> {
    {
        let cache = V4V_CHART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, chart)) = cache.as_ref()
            && at.elapsed() < PI_CACHE_TTL {
                return Ok(chart.clone());
            }
    }
    let url = format!("{}/static/stats/v4vmusic.json", API_BASE);
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = crate::platform::http::send_with_timeout(
        client.get(&url),
        "V4V music chart GET",
    )
    .await
    .map_err(|e| format!("Failed to fetch v4v_music_chart: {}", e))?;
    if !response.status().is_success() {
        return Err(format!(
            "v4v_music_chart fetch failed with status {}",
            response.status()
        ));
    }
    let chart: V4VMusicChart = crate::platform::http::read_response_json_bounded(
        response,
        MAX_PROXIED_PODCAST_RESOURCE_BYTES,
    )
    .await
    .map_err(|e| format!("Failed to parse v4v_music_chart JSON: {}", e))?;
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
/// Fetch podcast chapters through the proxy to avoid CORS issues.
///
/// Deserializes Podcasting 2.0 JSON Chapters via [`crate::utils::podcast::ChaptersFile`]
/// (including structured `{ name, geo, osm }` chapter `location` objects as well as
/// legacy string locations).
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

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn batch_unsupported_status_classification_is_strict() {
        for status in [
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::METHOD_NOT_ALLOWED,
            StatusCode::NOT_IMPLEMENTED,
        ] {
            assert!(
                ApiError::from_status(status, "").is_batch_endpoint_unsupported(),
                "expected {status} to fall back"
            );
        }
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(
                !ApiError::from_status(status, "").is_batch_endpoint_unsupported(),
                "expected {status} NOT to fall back"
            );
        }
        assert!(!ApiError::other("API error 405 in body text").is_batch_endpoint_unsupported());
    }

    #[test]
    fn normalize_guid_trims_and_lowercases() {
        assert_eq!(
            normalize_guid("  EAD4C236-BF58-58C6-A2C6-A6B28D128CB6  "),
            "ead4c236-bf58-58c6-a2c6-a6b28d128cb6"
        );
    }
}
