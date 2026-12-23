//! Open Ranking Engine (ORE) HTTP client for `brainstorm.world`.
//!
//! Stateless client (zero Dioxus deps) implementing the six live POST endpoints
//! advertised by `https://api.brainstorm.world/.well-known/open-ranking.json`:
//!
//! - `/search/pubkeys` (`relevance`, `relevance-pov`, max limit 400, ttl 300s)
//! - `/stats/pubkey` (`graperank`, `graperank-pov`, ttl 3600s)
//! - `/rank/pubkeys` (`graperank`, `graperank-pov`, batched <= 200, ttl 3600s)
//! - `/followers` (`graperank`, `graperank-pov`, top-`limit`, ttl 3600s)
//! - `/muters` (`graperank`, `graperank-pov`, top-`limit`, ttl 3600s)
//! - `/recommend/pubkeys` (`merchants`, `merchants-pov`, `merchants-topic`, `merchants-topic-pov`, ttl 3600s)
//!
//! Live-verified wire caveats encoded here:
//! - Algorithm IDs are `graperank-pov` and `relevance-pov` (not `*-personalized`).
//! - `rank` is an `f64` whose scale varies by endpoint (`/search/pubkeys` returns
//!   raw relevance floats ~`5.3e10`; `/stats/pubkey` and `/rank/pubkeys` return
//!   `0.0..=1.0` floats). Sort by `rank`; never display raw floats as 0-100%.
//! - Unprovisioned `pov` queries return HTTP 422 with `X-Reason` explaining the
//!   missing kind-10040 trust provider list; helpers transparently fall back to
//!   the global House Observer algorithm and report `used_pov = false`.
//! - `/rank/pubkeys` returns low non-zero baseline floats (e.g. `~0.035`) even
//!   for unknown pubkeys; only `/recommend/pubkeys` filters above the trust floor.
//! - All requests route through `nostrblue_platform::http::http_client()` so
//!   configured native SOCKS5/Tor proxies are honored. Non-user-initiated
//!   background calls fail closed with [`OreError::ProxyBlocked`] when a full
//!   proxy is active.

use universal_time::Instant;
use lru::LruCache;
use nostrblue_platform::http::{
    http_client, is_full_proxy_active, read_response_bytes_bounded, send_with_timeout,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::Duration;

/// Base URL of the Brainstorm Open Ranking Engine HTTP API.
pub const DEFAULT_API_BASE: &str = "https://api.brainstorm.world";

/// Primary NIP-50 Web-of-Trust search relay URL.
pub const DEFAULT_SEARCH_RELAY: &str = "wss://search.brainstorm.world";

/// Brainstorm Search Relay MCP base URL (`/mcp/<npub>`).
pub const SEARCH_MCP_BASE: &str = "https://search.brainstorm.world/mcp";

/// Brainstorm account setup URL for provisioning a personalized kind-10040 WoT.
pub const SETUP_ACTIVATE_URL: &str = "https://brainstorm.world/setup/activate";

/// Fallback House Observer hex pubkey (refreshed dynamically from NIP-11 / ORE responses).
pub const HOUSE_OBSERVER_FALLBACK_HEX: &str =
    "be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a";

/// Maximum pubkeys accepted by `/search/pubkeys`.
pub const MAX_SEARCH_LIMIT: usize = 400;

/// Maximum pubkeys sent per `/rank/pubkeys` batch call.
pub const MAX_RANK_BATCH: usize = 200;

/// Maximum HTTP response body size accepted from ORE endpoints (2 MiB).
const MAX_ORE_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Default TTL floor if the server omits or zeroes `ttl`.
const MIN_CACHE_TTL_SECS: u64 = 30;
const MAX_CACHE_TTL_SECS: u64 = 7_200;

/// Typed ORE API error preserving exposed `X-Reason` and `Retry-After` headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OreError {
    /// HTTP 422 because the requested `pov` has no provisioned trust provider list.
    UnprovisionedPov { reason: String },
    /// HTTP 400 or 422 for malformed JSON or invalid parameters.
    BadInput { status: u16, reason: String },
    /// HTTP 429 with optional `Retry-After` seconds.
    RateLimited { retry_after_secs: Option<u64> },
    /// Suppressed background HTTP request while a full native SOCKS5/Tor proxy is active.
    ProxyBlocked,
    /// Network, timeout, TLS, or response decoding error.
    Network(String),
}

impl std::fmt::Display for OreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnprovisionedPov { reason } => {
                write!(f, "POV not provisioned on Brainstorm: {reason}")
            }
            Self::BadInput { status, reason } => {
                write!(f, "Brainstorm API rejected input ({status}): {reason}")
            }
            Self::RateLimited { retry_after_secs } => match retry_after_secs {
                Some(secs) => write!(f, "Brainstorm API rate-limited (retry after {secs}s)"),
                None => write!(f, "Brainstorm API rate-limited"),
            },
            Self::ProxyBlocked => {
                write!(
                    f,
                    "Background Brainstorm API call suppressed while full SOCKS5/Tor proxy is active"
                )
            }
            Self::Network(msg) => write!(f, "Brainstorm API network error: {msg}"),
        }
    }
}

/// A pubkey + raw `f64` rank returned by ORE endpoints.
///
/// Sort by `rank` using [`RankedPubkey::cmp_rank_desc`]; never render raw
/// `rank` floats as 0-100 percentages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RankedPubkey {
    pub pubkey: String,
    pub rank: f64,
}

impl RankedPubkey {
    /// Total descending order on `rank` (treating NaN as lowest), tie-breaking
    /// deterministically on `pubkey`.
    pub fn cmp_rank_desc(&self, other: &Self) -> std::cmp::Ordering {
        let a = if self.rank.is_nan() {
            f64::NEG_INFINITY
        } else {
            self.rank
        };
        let b = if other.rank.is_nan() {
            f64::NEG_INFINITY
        } else {
            other.rank
        };
        b.total_cmp(&a).then_with(|| self.pubkey.cmp(&other.pubkey))
    }
}

/// Response from `POST /search/pubkeys`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchPubkeysResponse {
    #[serde(default)]
    pub results: Vec<RankedPubkey>,
    #[serde(default)]
    pub ttl: u64,
    #[serde(default)]
    pub algorithm: Option<String>,
    #[serde(default)]
    pub observer: Option<String>,
    #[serde(default)]
    pub rank_service: Option<String>,
}

/// Response from `POST /stats/pubkey`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PubkeyStatsResponse {
    pub pubkey: String,
    pub rank: f64,
    #[serde(default)]
    pub follows: u64,
    #[serde(default)]
    pub followers: u64,
    #[serde(default)]
    pub mutes: u64,
    #[serde(default)]
    pub muters: u64,
    #[serde(default)]
    pub reports: u64,
    #[serde(default)]
    pub reporters: u64,
    #[serde(default)]
    pub first_seen_at: Option<u64>,
    #[serde(default)]
    pub ttl: u64,
}

/// Response from `POST /rank/pubkeys`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RankPubkeysResponse {
    #[serde(default)]
    pub results: Vec<RankedPubkey>,
    #[serde(default)]
    pub ttl: u64,
}

/// Response from `POST /followers` and `POST /muters`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RankedListResponse {
    #[serde(default)]
    pub results: Vec<RankedPubkey>,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub ttl: u64,
}

/// Response from `POST /recommend/pubkeys`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecommendPubkeysResponse {
    #[serde(default)]
    pub results: Vec<RankedPubkey>,
    #[serde(default)]
    pub ttl: u64,
}

/// Wrapper reporting whether a personalized POV was active or fell back to the
/// global House Observer after an `UnprovisionedPov` 422.
#[derive(Clone, Debug, PartialEq)]
pub struct OreOutcome<T> {
    pub data: T,
    /// `true` if the response was computed through the caller's personalized `pov`.
    pub used_pov: bool,
    /// `true` if a requested `pov` returned 422 and we fell back to the global algorithm.
    pub pov_unprovisioned: bool,
}

#[derive(Clone, Debug)]
struct CachedEntry<T> {
    value: T,
    expires_at: Instant,
}

impl<T: Clone> CachedEntry<T> {
    fn new(value: T, ttl_secs: u64) -> Self {
        let clamped = ttl_secs.clamp(MIN_CACHE_TTL_SECS, MAX_CACHE_TTL_SECS);
        Self {
            value,
            expires_at: Instant::now() + Duration::from_secs(clamped),
        }
    }

    fn get_if_fresh(&self) -> Option<T> {
        if Instant::now() < self.expires_at {
            Some(self.value.clone())
        } else {
            None
        }
    }
}

struct BrainstormCaches {
    search: LruCache<String, CachedEntry<OreOutcome<SearchPubkeysResponse>>>,
    stats: LruCache<String, CachedEntry<OreOutcome<PubkeyStatsResponse>>>,
    ranks: LruCache<String, CachedEntry<OreOutcome<RankPubkeysResponse>>>,
    followers: LruCache<String, CachedEntry<OreOutcome<RankedListResponse>>>,
    muters: LruCache<String, CachedEntry<OreOutcome<RankedListResponse>>>,
    merchants: LruCache<String, CachedEntry<OreOutcome<RecommendPubkeysResponse>>>,
}

impl BrainstormCaches {
    fn new() -> Self {
        Self {
            search: LruCache::new(NonZeroUsize::new(128).unwrap()),
            stats: LruCache::new(NonZeroUsize::new(512).unwrap()),
            ranks: LruCache::new(NonZeroUsize::new(128).unwrap()),
            followers: LruCache::new(NonZeroUsize::new(128).unwrap()),
            muters: LruCache::new(NonZeroUsize::new(128).unwrap()),
            merchants: LruCache::new(NonZeroUsize::new(64).unwrap()),
        }
    }

    fn clear(&mut self) {
        self.search.clear();
        self.stats.clear();
        self.ranks.clear();
        self.followers.clear();
        self.muters.clear();
        self.merchants.clear();
    }
}

static CACHES: LazyLock<Mutex<BrainstormCaches>> =
    LazyLock::new(|| Mutex::new(BrainstormCaches::new()));

static LAST_HOUSE_OBSERVER: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));

/// Clear all cached ORE responses (call on logout / account switch).
pub fn clear_caches() {
    CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Return the most recently observed House Observer hex pubkey reported by the
/// ORE API (if any).
pub fn last_known_house_observer() -> Option<String> {
    LAST_HOUSE_OBSERVER
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn record_house_observer(observer: Option<&str>) {
    if let Some(hex) = observer.and_then(normalize_hex64) {
        *LAST_HOUSE_OBSERVER
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hex);
    }
}

/// Normalize a 64-character hex pubkey to lowercase, returning `None` if invalid.
pub fn normalize_hex64(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parse an error body/header pair into [`OreError`]. Pure function for unit tests.
pub fn classify_ore_error(
    status: u16,
    x_reason: Option<&str>,
    retry_after: Option<&str>,
    body: &str,
) -> OreError {
    if status == 429 {
        let retry_after_secs = retry_after
            .and_then(|s| s.trim().parse::<u64>().ok());
        return OreError::RateLimited { retry_after_secs };
    }

    #[derive(Deserialize)]
    struct ErrorBody {
        error: Option<String>,
        reason: Option<String>,
        message: Option<String>,
    }

    let body_reason = serde_json::from_str::<ErrorBody>(body)
        .ok()
        .and_then(|b| b.error.or(b.reason).or(b.message))
        .unwrap_or_else(|| body.trim().to_string());

    let reason = x_reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(body_reason);

    if status == 422 {
        let lower = reason.to_ascii_lowercase();
        if lower.contains("pov")
            && (lower.contains("provision")
                || lower.contains("10040")
                || lower.contains("trust provider")
                || lower.contains("cannot be served"))
        {
            return OreError::UnprovisionedPov { reason };
        }
    }

    if status == 400 || status == 422 {
        OreError::BadInput { status, reason }
    } else {
        OreError::Network(format!("HTTP {status}: {reason}"))
    }
}

async fn post_ore_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
    path: &str,
    payload: &Req,
    user_initiated: bool,
) -> Result<Resp, OreError> {
    if !user_initiated && is_full_proxy_active() {
        return Err(OreError::ProxyBlocked);
    }

    let url = format!("{DEFAULT_API_BASE}{path}");
    let client = http_client().map_err(OreError::Network)?;
    let req = client
        .post(&url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .json(payload);

    let resp = send_with_timeout(req, "call Brainstorm ORE API")
        .await
        .map_err(OreError::Network)?;

    let status = resp.status().as_u16();
    let x_reason = resp
        .headers()
        .get("x-reason")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let bytes = read_response_bytes_bounded(resp, MAX_ORE_RESPONSE_BYTES)
        .await
        .map_err(OreError::Network)?;

    if !(200..300).contains(&status) {
        let body = String::from_utf8_lossy(&bytes);
        return Err(classify_ore_error(
            status,
            x_reason.as_deref(),
            retry_after.as_deref(),
            &body,
        ));
    }

    serde_json::from_slice::<Resp>(&bytes)
        .map_err(|e| OreError::Network(format!("Invalid ORE JSON from {path}: {e}")))
}

#[derive(Serialize)]
struct SearchPubkeysReq<'a> {
    query: &'a str,
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    algorithm: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pov: Option<&'a str>,
}

/// Search Nostr pubkeys ranked by Brainstorm GrapeRank relevance (`POST /search/pubkeys`).
///
/// When `pov` is `Some`, requests `relevance-pov` and transparently falls back
/// to global `relevance` if the POV is unprovisioned (`422`).
pub async fn search_pubkeys(
    query: &str,
    limit: usize,
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<SearchPubkeysResponse>, OreError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(OreOutcome {
            data: SearchPubkeysResponse {
                results: Vec::new(),
                ttl: 0,
                algorithm: None,
                observer: None,
                rank_service: None,
            },
            used_pov: false,
            pov_unprovisioned: false,
        });
    }
    let clamped_limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let normalized_pov = pov.and_then(normalize_hex64);
    let cache_key = format!(
        "{}|{}|{}",
        trimmed.to_ascii_lowercase(),
        clamped_limit,
        normalized_pov.as_deref().unwrap_or("")
    );

    if let Some(hit) = CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .search
        .get(&cache_key)
        .and_then(CachedEntry::get_if_fresh)
    {
        return Ok(hit);
    }

    let outcome = if let Some(ref pov_hex) = normalized_pov {
        let req = SearchPubkeysReq {
            query: trimmed,
            limit: clamped_limit,
            algorithm: Some("relevance-pov"),
            pov: Some(pov_hex.as_str()),
        };
        match post_ore_json::<_, SearchPubkeysResponse>("/search/pubkeys", &req, user_initiated)
            .await
        {
            Ok(mut data) => {
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                OreOutcome {
                    data,
                    used_pov: true,
                    pov_unprovisioned: false,
                }
            }
            Err(OreError::UnprovisionedPov { .. }) => {
                let fallback_req = SearchPubkeysReq {
                    query: trimmed,
                    limit: clamped_limit,
                    algorithm: Some("relevance"),
                    pov: None,
                };
                let mut data: SearchPubkeysResponse =
                    post_ore_json("/search/pubkeys", &fallback_req, user_initiated).await?;
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                record_house_observer(data.observer.as_deref());
                OreOutcome {
                    data,
                    used_pov: false,
                    pov_unprovisioned: true,
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        let req = SearchPubkeysReq {
            query: trimmed,
            limit: clamped_limit,
            algorithm: Some("relevance"),
            pov: None,
        };
        let mut data: SearchPubkeysResponse =
            post_ore_json("/search/pubkeys", &req, user_initiated).await?;
        data.results.sort_by(RankedPubkey::cmp_rank_desc);
        record_house_observer(data.observer.as_deref());
        OreOutcome {
            data,
            used_pov: false,
            pov_unprovisioned: false,
        }
    };

    let ttl = if outcome.data.ttl > 0 {
        outcome.data.ttl
    } else {
        300
    };
    CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .search
        .put(cache_key, CachedEntry::new(outcome.clone(), ttl));
    Ok(outcome)
}

#[derive(Serialize)]
struct PubkeyStatsReq<'a> {
    pubkey: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    algorithm: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pov: Option<&'a str>,
}

/// Probe whether `pov_hex` is provisioned on Brainstorm without falling back to
/// the global algorithm. Returns `Ok(true)` if provisioned, `Ok(false)` on
/// `422 UnprovisionedPov`, or `Err` on network/proxy failures.
pub async fn probe_pov_provisioned(pov_hex: &str, user_initiated: bool) -> Result<bool, OreError> {
    let Some(hex) = normalize_hex64(pov_hex) else {
        return Ok(false);
    };
    let req = PubkeyStatsReq {
        pubkey: &hex,
        algorithm: Some("graperank-pov"),
        pov: Some(&hex),
    };
    match post_ore_json::<_, PubkeyStatsResponse>("/stats/pubkey", &req, user_initiated).await {
        Ok(data) => {
            let ttl = if data.ttl > 0 { data.ttl } else { 3600 };
            let cache_key = format!("{hex}|{hex}");
            CACHES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stats
                .put(
                    cache_key,
                    CachedEntry::new(
                        OreOutcome {
                            data,
                            used_pov: true,
                            pov_unprovisioned: false,
                        },
                        ttl,
                    ),
                );
            Ok(true)
        }
        Err(OreError::UnprovisionedPov { .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Fetch GrapeRank trust stats for a single pubkey (`POST /stats/pubkey`).
pub async fn pubkey_stats(
    pubkey: &str,
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<PubkeyStatsResponse>, OreError> {
    let Some(pk_hex) = normalize_hex64(pubkey) else {
        return Err(OreError::BadInput {
            status: 400,
            reason: "pubkey must be 64-char hex".to_string(),
        });
    };
    let normalized_pov = pov.and_then(normalize_hex64);
    let cache_key = format!("{pk_hex}|{}", normalized_pov.as_deref().unwrap_or(""));

    if let Some(hit) = CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stats
        .get(&cache_key)
        .and_then(CachedEntry::get_if_fresh)
    {
        return Ok(hit);
    }

    let outcome = if let Some(ref pov_hex) = normalized_pov {
        let req = PubkeyStatsReq {
            pubkey: &pk_hex,
            algorithm: Some("graperank-pov"),
            pov: Some(pov_hex.as_str()),
        };
        match post_ore_json::<_, PubkeyStatsResponse>("/stats/pubkey", &req, user_initiated).await {
            Ok(data) => OreOutcome {
                data,
                used_pov: true,
                pov_unprovisioned: false,
            },
            Err(OreError::UnprovisionedPov { .. }) => {
                let fallback = PubkeyStatsReq {
                    pubkey: &pk_hex,
                    algorithm: Some("graperank"),
                    pov: None,
                };
                let data: PubkeyStatsResponse =
                    post_ore_json("/stats/pubkey", &fallback, user_initiated).await?;
                OreOutcome {
                    data,
                    used_pov: false,
                    pov_unprovisioned: true,
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        let req = PubkeyStatsReq {
            pubkey: &pk_hex,
            algorithm: Some("graperank"),
            pov: None,
        };
        let data: PubkeyStatsResponse =
            post_ore_json("/stats/pubkey", &req, user_initiated).await?;
        OreOutcome {
            data,
            used_pov: false,
            pov_unprovisioned: false,
        }
    };

    let ttl = if outcome.data.ttl > 0 {
        outcome.data.ttl
    } else {
        3600
    };
    CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stats
        .put(cache_key, CachedEntry::new(outcome.clone(), ttl));
    Ok(outcome)
}

#[derive(Serialize)]
struct RankPubkeysReq<'a> {
    pubkeys: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    algorithm: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pov: Option<&'a str>,
}

/// Fetch batched GrapeRank trust scores for up to 200 pubkeys per request
/// (`POST /rank/pubkeys`).
///
/// Note: unknown pubkeys may still receive a low non-zero baseline score
/// (e.g. `~0.035`); presence in the result does not imply trusted.
pub async fn rank_pubkeys(
    pubkeys: &[String],
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<RankPubkeysResponse>, OreError> {
    let mut normalized: Vec<String> = pubkeys
        .iter()
        .filter_map(|pk| normalize_hex64(pk))
        .collect();
    normalized.sort();
    normalized.dedup();
    if normalized.is_empty() {
        return Ok(OreOutcome {
            data: RankPubkeysResponse {
                results: Vec::new(),
                ttl: 0,
            },
            used_pov: false,
            pov_unprovisioned: false,
        });
    }

    let normalized_pov = pov.and_then(normalize_hex64);
    let cache_key = format!(
        "{}|{}",
        normalized.join(","),
        normalized_pov.as_deref().unwrap_or("")
    );

    if let Some(hit) = CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ranks
        .get(&cache_key)
        .and_then(CachedEntry::get_if_fresh)
    {
        return Ok(hit);
    }

    let mut all_results = Vec::with_capacity(normalized.len());
    let mut min_ttl = 3600u64;
    let mut active_pov = normalized_pov.clone();
    let mut used_pov = false;
    let mut pov_unprovisioned = false;

    for chunk in normalized.chunks(MAX_RANK_BATCH) {
        if let Some(ref pov_hex) = active_pov {
            let req = RankPubkeysReq {
                pubkeys: chunk,
                algorithm: Some("graperank-pov"),
                pov: Some(pov_hex.as_str()),
            };
            match post_ore_json::<_, RankPubkeysResponse>("/rank/pubkeys", &req, user_initiated)
                .await
            {
                Ok(resp) => {
                    if resp.ttl > 0 {
                        min_ttl = min_ttl.min(resp.ttl);
                    }
                    all_results.extend(resp.results);
                    used_pov = true;
                }
                Err(OreError::UnprovisionedPov { .. }) => {
                    active_pov = None;
                    pov_unprovisioned = true;
                    let fallback = RankPubkeysReq {
                        pubkeys: chunk,
                        algorithm: Some("graperank"),
                        pov: None,
                    };
                    let resp: RankPubkeysResponse =
                        post_ore_json("/rank/pubkeys", &fallback, user_initiated).await?;
                    if resp.ttl > 0 {
                        min_ttl = min_ttl.min(resp.ttl);
                    }
                    all_results.extend(resp.results);
                }
                Err(e) => return Err(e),
            }
        } else {
            let req = RankPubkeysReq {
                pubkeys: chunk,
                algorithm: Some("graperank"),
                pov: None,
            };
            let resp: RankPubkeysResponse =
                post_ore_json("/rank/pubkeys", &req, user_initiated).await?;
            if resp.ttl > 0 {
                min_ttl = min_ttl.min(resp.ttl);
            }
            all_results.extend(resp.results);
        }
    }

    all_results.sort_by(RankedPubkey::cmp_rank_desc);
    let outcome = OreOutcome {
        data: RankPubkeysResponse {
            results: all_results,
            ttl: min_ttl,
        },
        used_pov,
        pov_unprovisioned,
    };
    CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ranks
        .put(cache_key, CachedEntry::new(outcome.clone(), min_ttl));
    Ok(outcome)
}

#[derive(Serialize)]
struct RankedListReq<'a> {
    pubkey: &'a str,
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    algorithm: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pov: Option<&'a str>,
}

async fn fetch_ranked_list(
    path: &str,
    pubkey: &str,
    limit: usize,
    pov: Option<&str>,
    user_initiated: bool,
    is_muters: bool,
) -> Result<OreOutcome<RankedListResponse>, OreError> {
    let Some(pk_hex) = normalize_hex64(pubkey) else {
        return Err(OreError::BadInput {
            status: 400,
            reason: "pubkey must be 64-char hex".to_string(),
        });
    };
    let clamped_limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let normalized_pov = pov.and_then(normalize_hex64);
    let cache_key = format!(
        "{pk_hex}|{clamped_limit}|{}",
        normalized_pov.as_deref().unwrap_or("")
    );

    {
        let mut guard = CACHES.lock().unwrap_or_else(|e| e.into_inner());
        let cache = if is_muters {
            &mut guard.muters
        } else {
            &mut guard.followers
        };
        if let Some(hit) = cache.get(&cache_key).and_then(CachedEntry::get_if_fresh) {
            return Ok(hit);
        }
    }

    let outcome = if let Some(ref pov_hex) = normalized_pov {
        let req = RankedListReq {
            pubkey: &pk_hex,
            limit: clamped_limit,
            algorithm: Some("graperank-pov"),
            pov: Some(pov_hex.as_str()),
        };
        match post_ore_json::<_, RankedListResponse>(path, &req, user_initiated).await {
            Ok(mut data) => {
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                OreOutcome {
                    data,
                    used_pov: true,
                    pov_unprovisioned: false,
                }
            }
            Err(OreError::UnprovisionedPov { .. }) => {
                let fallback = RankedListReq {
                    pubkey: &pk_hex,
                    limit: clamped_limit,
                    algorithm: Some("graperank"),
                    pov: None,
                };
                let mut data: RankedListResponse =
                    post_ore_json(path, &fallback, user_initiated).await?;
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                OreOutcome {
                    data,
                    used_pov: false,
                    pov_unprovisioned: true,
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        let req = RankedListReq {
            pubkey: &pk_hex,
            limit: clamped_limit,
            algorithm: Some("graperank"),
            pov: None,
        };
        let mut data: RankedListResponse = post_ore_json(path, &req, user_initiated).await?;
        data.results.sort_by(RankedPubkey::cmp_rank_desc);
        OreOutcome {
            data,
            used_pov: false,
            pov_unprovisioned: false,
        }
    };

    let ttl = if outcome.data.ttl > 0 {
        outcome.data.ttl
    } else {
        3600
    };
    let mut guard = CACHES.lock().unwrap_or_else(|e| e.into_inner());
    let cache = if is_muters {
        &mut guard.muters
    } else {
        &mut guard.followers
    };
    cache.put(cache_key, CachedEntry::new(outcome.clone(), ttl));
    Ok(outcome)
}

/// Fetch top WoT-ranked followers of `pubkey` (`POST /followers`).
pub async fn followers(
    pubkey: &str,
    limit: usize,
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<RankedListResponse>, OreError> {
    fetch_ranked_list("/followers", pubkey, limit, pov, user_initiated, false).await
}

/// Fetch top WoT-ranked muters of `pubkey` (`POST /muters`).
pub async fn muters(
    pubkey: &str,
    limit: usize,
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<RankedListResponse>, OreError> {
    fetch_ranked_list("/muters", pubkey, limit, pov, user_initiated, true).await
}

#[derive(Serialize)]
struct RecommendMerchantsReq<'a> {
    algorithm: &'a str,
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pov: Option<&'a str>,
}

/// Fetch trusted kind-30402 marketplace merchants (`POST /recommend/pubkeys`).
///
/// Uses `merchants-topic(-pov)` when `topic` is non-empty, else `merchants(-pov)`.
pub async fn recommend_merchants(
    topic: Option<&str>,
    limit: usize,
    pov: Option<&str>,
    user_initiated: bool,
) -> Result<OreOutcome<RecommendPubkeysResponse>, OreError> {
    let cleaned_topic = topic.map(str::trim).filter(|t| !t.is_empty());
    let clamped_limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let normalized_pov = pov.and_then(normalize_hex64);
    let cache_key = format!(
        "{}|{}|{}",
        cleaned_topic.unwrap_or("").to_ascii_lowercase(),
        clamped_limit,
        normalized_pov.as_deref().unwrap_or("")
    );

    if let Some(hit) = CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .merchants
        .get(&cache_key)
        .and_then(CachedEntry::get_if_fresh)
    {
        return Ok(hit);
    }

    let (pov_algo, global_algo) = if cleaned_topic.is_some() {
        ("merchants-topic-pov", "merchants-topic")
    } else {
        ("merchants-pov", "merchants")
    };

    let outcome = if let Some(ref pov_hex) = normalized_pov {
        let req = RecommendMerchantsReq {
            algorithm: pov_algo,
            limit: clamped_limit,
            topic: cleaned_topic,
            pov: Some(pov_hex.as_str()),
        };
        match post_ore_json::<_, RecommendPubkeysResponse>(
            "/recommend/pubkeys",
            &req,
            user_initiated,
        )
        .await
        {
            Ok(mut data) => {
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                OreOutcome {
                    data,
                    used_pov: true,
                    pov_unprovisioned: false,
                }
            }
            Err(OreError::UnprovisionedPov { .. }) => {
                let fallback = RecommendMerchantsReq {
                    algorithm: global_algo,
                    limit: clamped_limit,
                    topic: cleaned_topic,
                    pov: None,
                };
                let mut data: RecommendPubkeysResponse =
                    post_ore_json("/recommend/pubkeys", &fallback, user_initiated).await?;
                data.results.sort_by(RankedPubkey::cmp_rank_desc);
                OreOutcome {
                    data,
                    used_pov: false,
                    pov_unprovisioned: true,
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        let req = RecommendMerchantsReq {
            algorithm: global_algo,
            limit: clamped_limit,
            topic: cleaned_topic,
            pov: None,
        };
        let mut data: RecommendPubkeysResponse =
            post_ore_json("/recommend/pubkeys", &req, user_initiated).await?;
        data.results.sort_by(RankedPubkey::cmp_rank_desc);
        OreOutcome {
            data,
            used_pov: false,
            pov_unprovisioned: false,
        }
    };

    let ttl = if outcome.data.ttl > 0 {
        outcome.data.ttl
    } else {
        3600
    };
    CACHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .merchants
        .put(cache_key, CachedEntry::new(outcome.clone(), ttl));
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_live_search_pubkeys_scientific_rank() {
        let raw = r#"{"results":[{"pubkey":"c5fb6ecc876e0458e3eca9918e370cbcd376901c58460512fe537a46e58c38bb","rank":5.328111927371948E10},{"pubkey":"82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2","rank":4.89216907056561E10}],"ttl":300,"algorithm":"relevance","observer":"be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a","rank_service":"78ed0837eba0ba244384195ce41d2a21575476a8e99e43f02d6e9729860e29e6"}"#;
        let parsed: SearchPubkeysResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.results.len(), 2);
        assert!(parsed.results[0].rank > 5.0e10);
        assert_eq!(parsed.ttl, 300);
        assert_eq!(parsed.algorithm.as_deref(), Some("relevance"));
        assert_eq!(
            parsed.observer.as_deref(),
            Some(HOUSE_OBSERVER_FALLBACK_HEX)
        );
    }

    #[test]
    fn deserializes_live_stats_followers_muters_rank_recommend() {
        let stats_raw = r#"{"pubkey":"82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2","rank":0.9740765119538835,"follows":695,"followers":157661,"mutes":1,"muters":85,"reports":0,"reporters":25,"first_seen_at":null,"ttl":3600}"#;
        let stats: PubkeyStatsResponse = serde_json::from_str(stats_raw).unwrap();
        assert_eq!(stats.followers, 157661);
        assert_eq!(stats.reporters, 25);
        assert_eq!(stats.first_seen_at, None);
        assert!(stats.rank > 0.97 && stats.rank < 0.98);

        let rank_raw = r#"{"results":[{"pubkey":"82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2","rank":0.9740765119538835},{"pubkey":"0000000000000000000000000000000000000000000000000000000000000001","rank":0.035396481091490184}],"ttl":3600}"#;
        let ranks: RankPubkeysResponse = serde_json::from_str(rank_raw).unwrap();
        assert_eq!(ranks.results.len(), 2);

        let followers_raw = r#"{"results":[{"pubkey":"3b6a3d3bb3358836a64d1c80292b96e7698ec35a2e5ca451defa6bd3af3eeb84","rank":1.0}],"total":157661,"ttl":3600}"#;
        let followers: RankedListResponse = serde_json::from_str(followers_raw).unwrap();
        assert_eq!(followers.total, 157661);

        let rec_raw = r#"{"results":[{"pubkey":"ab8cb80e5e42a5c45fcf0a6c297e758b113a87daa5028b10b22b8adf5395d502","rank":0.9999989932651016}],"ttl":3600}"#;
        let rec: RecommendPubkeysResponse = serde_json::from_str(rec_raw).unwrap();
        assert_eq!(rec.results.len(), 1);
    }

    #[test]
    fn classifies_unprovisioned_pov_422_and_rate_limit() {
        let reason = "algorithm 'relevance-pov' cannot be served for pov 0000: the pov has no trust provider list (kind 10040) naming a rank service";
        let err = classify_ore_error(422, Some(reason), None, r#"{"error":"ignored"}"#);
        assert!(matches!(err, OreError::UnprovisionedPov { .. }));

        let rl = classify_ore_error(429, None, Some("45"), "");
        assert_eq!(
            rl,
            OreError::RateLimited {
                retry_after_secs: Some(45)
            }
        );

        let bad = classify_ore_error(400, None, None, r#"{"error":"malformed json"}"#);
        assert_eq!(
            bad,
            OreError::BadInput {
                status: 400,
                reason: "malformed json".to_string()
            }
        );
    }

    #[test]
    fn cmp_rank_desc_handles_nan_and_sorts_descending() {
        let mut items = [
            RankedPubkey {
                pubkey: "b".repeat(64),
                rank: f64::NAN,
            },
            RankedPubkey {
                pubkey: "a".repeat(64),
                rank: 0.4,
            },
            RankedPubkey {
                pubkey: "c".repeat(64),
                rank: 0.9,
            },
        ];
        items.sort_by(RankedPubkey::cmp_rank_desc);
        assert_eq!(items[0].pubkey, "c".repeat(64));
        assert_eq!(items[1].pubkey, "a".repeat(64));
        assert_eq!(items[2].pubkey, "b".repeat(64));
    }

    #[test]
    fn normalize_hex64_validates_strictly() {
        assert_eq!(
            normalize_hex64(&"AB".repeat(32)),
            Some("ab".repeat(32))
        );
        assert_eq!(normalize_hex64("short"), None);
        assert_eq!(normalize_hex64(&"zz".repeat(32)), None);
    }
}
