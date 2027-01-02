//! Session-level NIP-11 relay information cache (issue #359).
//!
//! Enriches relay rows in the settings screen (name, icon, paid badge)
//! without refetching the NIP-11 document on every visit. Fetch failures
//! (common on web, where many relays lack CORS headers for `Accept:
//! application/nostr+json`) are negative-cached with an attempt budget so
//! they don't cause refetch storms.
//!
//! Concurrency is bounded (see [`MAX_CONCURRENT_FETCHES`]) and duplicate
//! in-flight requests are coalesced through [`IN_FLIGHT`].

use crate::utils::relay::{fetch_nip11_body, normalize_known_relay_url, relay_http_url};
use dioxus::prelude::*;
use nostr::nips::nip11::RelayInformationDocument;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Compact row-level view of a relay's NIP-11 document, including key
/// `limitation` constraints so clients can honor auth, PoW, and subscription caps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nip11RowInfo {
    pub name: Option<String>,
    pub icon: Option<String>,
    /// `limitation.payment_required == true`
    pub paid: bool,
    /// `limitation.auth_required == true`
    pub auth_required: bool,
    /// `limitation.restricted_writes == true`
    pub restricted_writes: bool,
    /// `limitation.max_subscriptions`
    pub max_subscriptions: Option<u32>,
    /// `limitation.max_message_length`
    pub max_message_length: Option<u32>,
    /// `limitation.max_content_length`
    pub max_content_length: Option<u32>,
    /// `limitation.max_limit`
    pub max_limit: Option<u32>,
    /// `limitation.min_pow_difficulty`
    pub min_pow_difficulty: Option<u8>,
    /// Advertised `supported_nips` list, when the relay publishes one.
    pub supported_nips: Option<Vec<u16>>,
    /// Advertised NIP-50 extension tokens (e.g. `"ext observer"`, `"ext sort"`,
    /// `"query negate"`, `"query exact-phrase-match"`), parsed from the raw
    /// NIP-11 JSON `"nip50"` array.
    pub nip50_extensions: Vec<String>,
    /// Relay operator's NIP-11 public key (`"pubkey"`, lowercase hex).
    pub pubkey: Option<String>,
    /// Relay's own NIP-11 signing public key (`"self"`, lowercase hex), used to
    /// verify NIP-29 relay-authored group metadata/admin/member/role events
    /// (`39000`–`39003`) before falling back to `pubkey`.
    pub self_pubkey: Option<String>,
    /// Whether the relay advertises NIP-29 subgroup support (`"nip29": { "subgroups": true }`).
    pub nip29_subgroups: bool,
    /// Unix timestamp (seconds) when this document was fetched.
    pub fetched_at: u64,
}

impl Nip11RowInfo {
    pub fn from_document(doc: &RelayInformationDocument) -> Self {
        let lim = doc.limitation.as_ref();
        Self {
            name: doc.name.clone().filter(|n| !n.trim().is_empty()),
            icon: doc
                .icon
                .clone()
                .filter(|i| crate::utils::is_valid_http_url(i.as_str()))
                .map(|i| i.to_string()),
            paid: lim.and_then(|l| l.payment_required).unwrap_or(false),
            auth_required: lim.and_then(|l| l.auth_required).unwrap_or(false),
            restricted_writes: lim.and_then(|l| l.restricted_writes).unwrap_or(false),
            max_subscriptions: lim.and_then(|l| l.max_subscriptions).and_then(|v| u32::try_from(v).ok()),
            max_message_length: lim
                .and_then(|l| l.max_message_length)
                .and_then(|v| u32::try_from(v).ok()),
            max_content_length: None,
            max_limit: lim.and_then(|l| l.max_limit).and_then(|v| u32::try_from(v).ok()),
            min_pow_difficulty: lim
                .and_then(|l| l.min_pow_difficulty)
                .and_then(|v| u8::try_from(v).ok()),
            supported_nips: doc.supported_nips.clone(),
            nip50_extensions: Vec::new(),
            pubkey: doc.pubkey.as_ref().map(|pk| pk.to_hex()),
            self_pubkey: doc.self_pubkey.as_ref().map(|pk| pk.to_hex()),
            nip29_subgroups: false,
            fetched_at: now_secs_safe(),
        }
    }

    /// Relay signing pubkey for NIP-29 verification: prefers NIP-11 `"self"`,
    /// falling back to `"pubkey"` for older relays.
    pub fn signing_pubkey_hex(&self) -> Option<&str> {
        self.self_pubkey.as_deref().or(self.pubkey.as_deref())
    }
}

/// Effective filter `limit` ceiling for `relay_url`, taking the tighter of the
/// cached NIP-11 `limitation.max_limit` and any runtime-learned limit from
/// `refusal::learned_max_limit` (`CLOSED`/`OK` feedback).
pub fn effective_max_limit(relay_url: &nostr::types::url::RelayUrl) -> Option<usize> {
    let normalized = normalize_known_relay_url(relay_url.as_str());
    let nip11_limit = NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.max_limit)
        .map(|v| v as usize);
    let learned = crate::stores::relay::refusal::learned_max_limit(relay_url);
    match (nip11_limit, learned) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Cached NIP-11 `limitation.max_message_length` for `relay_url`, if known.
pub fn max_message_length_for(relay_url: &nostr::types::url::RelayUrl) -> Option<u32> {
    let normalized = normalize_known_relay_url(relay_url.as_str());
    NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.max_message_length)
}

/// Cached NIP-11 `limitation.max_content_length` for `relay_url`, if known.
pub fn max_content_length_for(relay_url: &nostr::types::url::RelayUrl) -> Option<u32> {
    let normalized = normalize_known_relay_url(relay_url.as_str());
    NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.max_content_length)
}

/// Effective minimum NIP-13 PoW difficulty for `relay_url`, taking the higher
/// of cached NIP-11 `limitation.min_pow_difficulty` and any runtime-learned
/// `pow:` refusal difficulty from [`crate::stores::relay::refusal::learned_min_pow_difficulty`].
pub fn min_pow_difficulty_for(relay_url: &nostr::types::url::RelayUrl) -> Option<u8> {
    let normalized = normalize_known_relay_url(relay_url.as_str());
    let nip11_pow = NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.min_pow_difficulty)
        .filter(|&bits| bits > 0);
    let learned_pow = crate::stores::relay::refusal::learned_min_pow_difficulty(relay_url);
    match (nip11_pow, learned_pow) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Whether `relay_url` explicitly advertises NIP-77 negentropy sync in its
/// cached NIP-11 document AND is not currently in the NIP-77 negative cache.
/// Uses `.peek()` so async sync loops never subscribe to signal re-renders.
pub fn supports_nip77(relay_url: &nostr::types::url::RelayUrl) -> bool {
    if is_nip77_unsupported(relay_url.as_str()) {
        return false;
    }
    let normalized = normalize_known_relay_url(relay_url.as_str());
    NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.supported_nips.as_ref())
        .is_some_and(|nips| nips.contains(&77))
}

/// Cached NIP-11 `limitation.max_subscriptions` for `relay_url`, if known.
pub fn max_subscriptions_for(relay_url: &nostr::types::url::RelayUrl) -> Option<u32> {
    let normalized = normalize_known_relay_url(relay_url.as_str());
    NIP11_INFO
        .peek()
        .docs
        .get(&normalized)
        .and_then(|info| info.max_subscriptions)
}

/// Positive NIP-11 cache TTL: 24 hours.
const POSITIVE_TTL_SECS: u64 = 24 * 60 * 60;
/// Negative NIP-11 cache TTL: 5 minutes.
const NEGATIVE_TTL_SECS: u64 = 5 * 60;
/// NIP-77 negentropy negative-cache TTL: 10 minutes.
const NIP77_NEGATIVE_TTL_SECS: u64 = 10 * 60;

fn now_secs_safe() -> u64 {
    #[cfg(test)]
    {
        1_700_000_000
    }
    #[cfg(not(test))]
    {
        crate::platform::timestamp::now_secs()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct FailureRecord {
    count: u32,
    last_failed_at: u64,
}

/// Session cache: fetched documents plus failure counters with TTLs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nip11Cache {
    /// Successfully fetched row info, keyed by normalized relay URL.
    docs: HashMap<String, Nip11RowInfo>,
    /// Failed fetch attempts per normalized relay URL (negative cache with TTL).
    failed: HashMap<String, FailureRecord>,
}

/// Runtime-free negative cache for relays that reject NIP-77 negentropy sync.
static NIP77_UNSUPPORTED: std::sync::LazyLock<Mutex<HashMap<String, u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Runtime-free mirror of normalized relay URLs whose NIP-11 `"nip50"` array
/// advertises `"ext observer"` (usable from raw tokio threads such as
/// `auth_coordinator` without a Dioxus runtime).
static WOT_OBSERVER_RELAYS: std::sync::LazyLock<std::sync::RwLock<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(HashSet::new()));

/// Whether `relay_url` supports NIP-50 `observer:<hex>` Web-of-Trust lenses
/// (either known default `search.brainstorm.world` or advertised via NIP-11
/// `"nip50": ["ext observer", ...]`). Runtime-free and safe from any thread.
pub fn supports_wot_observer(relay_url: &str) -> bool {
    let normalized = normalize_known_relay_url(relay_url);
    if normalized == normalize_known_relay_url(crate::services::brainstorm::DEFAULT_SEARCH_RELAY) {
        return true;
    }
    WOT_OBSERVER_RELAYS
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&normalized)
}

fn parse_nip50_extensions(body: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    val.get("nip50")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(|s| s.trim().to_ascii_lowercase()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Record that `relay_url` rejected NIP-77 negentropy sync.
pub fn mark_nip77_unsupported(relay_url: &str) {
    let key = normalize_known_relay_url(relay_url);
    let now = now_secs_safe();
    if let Ok(mut guard) = NIP77_UNSUPPORTED.lock() {
        guard.insert(key, now);
    }
}

/// Whether `relay_url` is within the NIP-77 negative-cache TTL window.
pub fn is_nip77_unsupported(relay_url: &str) -> bool {
    let key = normalize_known_relay_url(relay_url);
    let now = now_secs_safe();
    NIP77_UNSUPPORTED
        .lock()
        .ok()
        .and_then(|guard| guard.get(&key).copied())
        .is_some_and(|ts| now.saturating_sub(ts) < NIP77_NEGATIVE_TTL_SECS)
}

/// Clear the NIP-77 negative cache (session reset).
pub fn clear_nip77_cache() {
    if let Ok(mut guard) = NIP77_UNSUPPORTED.lock() {
        guard.clear();
    }
}

/// Global NIP-11 row-info cache.
pub static NIP11_INFO: GlobalSignal<Nip11Cache> = Signal::global(Nip11Cache::default);

/// Give up on a relay's NIP-11 document after this many failed attempts
/// (per app session). Failures are usually permanent (no CORS / no doc).
const MAX_FAILURES: u32 = 2;
/// Bound concurrent NIP-11 HTTP fetches (mirrors `coverage.rs` patterns).
const MAX_CONCURRENT_FETCHES: usize = 5;

/// Per-URL in-flight fetch coordinator using `tokio::sync::watch` channels
/// so concurrent `ensure_nip11_for` and `fetch_relay_signing_pubkey` callers
/// coalesce onto a single HTTP fetch without polling or lost wakeups.
/// Entries are strictly owned by [`InFlightGuard`] so panics or cancelled
/// futures can never strand a URL in `IN_FLIGHT`.
static IN_FLIGHT: std::sync::LazyLock<Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

struct InFlightGuard {
    url: String,
    tx: Option<tokio::sync::watch::Sender<bool>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut map = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let matches_ours = self
            .tx
            .as_ref()
            .zip(map.get(&self.url))
            .is_some_and(|(ours, current)| ours.same_channel(current));
        if matches_ours {
            map.remove(&self.url);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(true);
        }
    }
}

enum InFlightClaim {
    Leader(InFlightGuard),
    Follower(tokio::sync::watch::Receiver<bool>),
}

fn claim_in_flight(normalized: &str) -> InFlightClaim {
    let mut map = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing_tx) = map.get(normalized) {
        return InFlightClaim::Follower(existing_tx.subscribe());
    }
    let (tx, _rx) = tokio::sync::watch::channel(false);
    map.insert(normalized.to_string(), tx.clone());
    InFlightClaim::Leader(InFlightGuard {
        url: normalized.to_string(),
        tx: Some(tx),
    })
}

fn is_relay_blocked_any(url: &str) -> bool {
    nostr::types::url::RelayUrl::parse(url)
        .is_ok_and(|u| crate::services::admission_policy::is_blocked_relay(&u))
        || super::is_relay_blocked(url)
}

/// Whether a relay URL is eligible for an outbound NIP-11 HTTP(S) fetch:
/// not blocked, connectable under our SSRF/proxy/LOCAL_RELAYS policy, and
/// convertible via [`relay_http_url`].
fn is_nip11_url_allowed(url: &str) -> bool {
    !is_relay_blocked_any(url)
        && super::coverage::is_connectable_relay_url(url)
        && relay_http_url(url).is_ok()
}

/// Parse `"nip29": { "subgroups": true }` from raw NIP-11 JSON.
fn parse_nip29_subgroups(body: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    val.get("nip29")
        .and_then(|v| v.get("subgroups"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Parse `limitation.max_content_length` from raw NIP-11 JSON.
fn parse_max_content_length(body: &str) -> Option<u32> {
    let val = serde_json::from_str::<serde_json::Value>(body).ok()?;
    val.get("limitation")
        .and_then(|l| l.get("max_content_length"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
}

/// Parse a NIP-11 document body into [`Nip11RowInfo`] with tolerant JSON
/// fallback so a single malformed field (e.g. a non-URL `icon` or stringified
/// `supported_nips`) does not discard the rest of the relay metadata.
fn parse_row_info(body: &str) -> Result<Nip11RowInfo, String> {
    let nip50_extensions = parse_nip50_extensions(body);
    let nip29_subgroups = parse_nip29_subgroups(body);
    let max_content_length = parse_max_content_length(body);
    if let Ok(doc) = RelayInformationDocument::from_json(body) {
        let mut info = Nip11RowInfo::from_document(&doc);
        info.nip50_extensions = nip50_extensions;
        info.nip29_subgroups = nip29_subgroups;
        info.max_content_length = max_content_length;
        return Ok(info);
    }
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Failed to parse relay metadata: {}", e))?;
    let Some(obj) = value.as_object() else {
        return Err("Relay metadata JSON is not an object".to_string());
    };
    let pubkey = obj
        .get("pubkey")
        .and_then(|v| v.as_str())
        .and_then(|s| nostr::key::PublicKey::parse(s).ok())
        .map(|pk| pk.to_hex());
    let self_pubkey = obj
        .get("self")
        .and_then(|v| v.as_str())
        .and_then(|s| nostr::key::PublicKey::parse(s).ok())
        .map(|pk| pk.to_hex());
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let icon = obj
        .get("icon")
        .and_then(|v| v.as_str())
        .filter(|s| crate::utils::is_valid_http_url(s))
        .map(str::to_string);
    let supported_nips = obj.get("supported_nips").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|item| {
                item.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .or_else(|| item.as_str().and_then(|s| s.parse::<u16>().ok()))
            })
            .collect::<Vec<u16>>()
    });
    let lim = obj.get("limitation").and_then(|v| v.as_object());
    let paid = lim
        .and_then(|l| l.get("payment_required"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let auth_required = lim
        .and_then(|l| l.get("auth_required"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let restricted_writes = lim
        .and_then(|l| l.get("restricted_writes"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_subscriptions = lim
        .and_then(|l| l.get("max_subscriptions"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let max_message_length = lim
        .and_then(|l| l.get("max_message_length"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let max_limit = lim
        .and_then(|l| l.get("max_limit"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let min_pow_difficulty = lim
        .and_then(|l| l.get("min_pow_difficulty"))
        .and_then(|v| v.as_u64())
        .and_then(|v| u8::try_from(v).ok());
    Ok(Nip11RowInfo {
        name,
        icon,
        pubkey,
        self_pubkey,
        paid,
        auth_required,
        restricted_writes,
        max_subscriptions,
        max_message_length,
        max_content_length,
        max_limit,
        min_pow_difficulty,
        supported_nips,
        nip50_extensions,
        nip29_subgroups,
        fetched_at: now_secs_safe(),
    })
}

/// Fetch and parse the NIP-11 document for a single (normalized) URL.
async fn fetch_one(url: &str) -> Result<Nip11RowInfo, String> {
    if !is_nip11_url_allowed(url) {
        return Err("Relay URL is blocked or not eligible for NIP-11 fetch".to_string());
    }
    let http_url = relay_http_url(url)?;
    let body = fetch_nip11_body(&http_url).await?;
    parse_row_info(&body)
}

/// Pure subset of the pending-selection logic: given cache state and
/// in-flight/disallowed predicates, return the URLs (normalized + deduped)
/// that still need fetching.
fn select_pending_from(
    cache: &Nip11Cache,
    is_in_flight: impl Fn(&str) -> bool,
    relay_urls: &[String],
    is_disallowed: impl Fn(&str) -> bool,
) -> Vec<String> {
    let now = now_secs_safe();
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    for url in relay_urls {
        let normalized = normalize_known_relay_url(url);
        if !seen.insert(normalized.clone()) {
            continue;
        }
        let fresh_doc = cache.docs.get(&normalized).is_some_and(|doc| {
            doc.fetched_at == 0 || now.saturating_sub(doc.fetched_at) < POSITIVE_TTL_SECS
        });
        let fresh_failure = cache.failed.get(&normalized).is_some_and(|rec| {
            rec.count >= MAX_FAILURES
                && (rec.last_failed_at == 0
                    || now.saturating_sub(rec.last_failed_at) < NEGATIVE_TTL_SECS)
        });
        if fresh_doc
            || fresh_failure
            || is_in_flight(&normalized)
            || is_disallowed(&normalized)
        {
            continue;
        }
        pending.push(normalized);
    }
    pending
}

/// Normalize + dedup the given relay URLs and kick off NIP-11 fetches for
/// any that are not cached, negative-cached, blocked, non-public/SSRF, or
/// already in flight. Idempotent: safe to call repeatedly (e.g. from a
/// `use_effect` — uses `.peek()` so it never creates feedback re-render loops).
///
/// Must be called from a Dioxus scope (component/effect/handler) since it
/// spawns via [`crate::platform::spawn::spawn_forever_catch_unwind`] so the
/// cache keeps filling even if the user navigates away mid-fetch.
pub fn ensure_nip11_for(relay_urls: Vec<String>) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let pending: Vec<(String, InFlightGuard)> = {
        let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let cache = NIP11_INFO.peek();
        let candidates = select_pending_from(
            &cache,
            |url| in_flight.contains_key(url),
            &relay_urls,
            |url| !is_nip11_url_allowed(url),
        );
        if candidates.is_empty() {
            return;
        }
        let mut claimed = Vec::with_capacity(candidates.len());
        for url in candidates {
            if in_flight.contains_key(&url) {
                continue;
            }
            let (tx, _rx) = tokio::sync::watch::channel(false);
            in_flight.insert(url.clone(), tx.clone());
            claimed.push((
                url.clone(),
                InFlightGuard {
                    url,
                    tx: Some(tx),
                },
            ));
        }
        claimed
    };
    if pending.is_empty() {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("nip11-info-fetch", async move {
        use futures::StreamExt;
        futures::stream::iter(pending)
            .map(|(url, guard)| async move {
                let outcome = fetch_one(&url).await;
                record_outcome(url, outcome);
                drop(guard);
            })
            .buffer_unordered(MAX_CONCURRENT_FETCHES)
            .for_each(|()| futures::future::ready(()))
            .await;
    });
}

/// Return the cached NIP-11 `pubkey` for `relay_url`, if known.
pub fn cached_relay_pubkey(relay_url: &str) -> Option<nostr::key::PublicKey> {
    dioxus::core::Runtime::try_current()?;
    let normalized = normalize_known_relay_url(relay_url);
    let cache = NIP11_INFO.peek();
    cache
        .docs
        .get(&normalized)
        .and_then(|info| info.pubkey.as_deref())
        .and_then(|hex| nostr::key::PublicKey::from_hex(hex).ok())
}

/// Return the cached NIP-11 signing pubkey (`self` falling back to `pubkey`) for
/// `relay_url`, used to verify NIP-29 relay-signed events (`39000`–`39003`).
pub fn cached_relay_signing_pubkey(relay_url: &str) -> Option<nostr::key::PublicKey> {
    dioxus::core::Runtime::try_current()?;
    let normalized = normalize_known_relay_url(relay_url);
    let cache = NIP11_INFO.peek();
    cache
        .docs
        .get(&normalized)
        .and_then(|info| info.signing_pubkey_hex())
        .and_then(|hex| nostr::key::PublicKey::from_hex(hex).ok())
}

fn is_known_or_recently_failed(normalized: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let cache = NIP11_INFO.peek();
    let now = now_secs_safe();
    cache.docs.contains_key(normalized)
        || cache.failed.get(normalized).is_some_and(|f| {
            f.last_failed_at > 0 && now.saturating_sub(f.last_failed_at) < NEGATIVE_TTL_SECS
        })
}

/// Resolve `relay_url`'s NIP-11 signing pubkey (`self` falling back to `pubkey`),
/// fetching and caching the NIP-11 document once on cache miss (coalescing
/// concurrent callers via per-URL `watch` channels). Returns `None` if blocked,
/// non-public/SSRF, neither field is advertised, or NIP-11 is unreachable.
pub async fn fetch_relay_signing_pubkey(relay_url: &str) -> Option<nostr::key::PublicKey> {
    let normalized = normalize_known_relay_url(relay_url);
    if !is_nip11_url_allowed(&normalized) {
        log::debug!("Refusing NIP-11 signing pubkey fetch for disallowed/blocked relay: {normalized}");
        return None;
    }
    for _ in 0..2 {
        if let Some(pk) = cached_relay_signing_pubkey(&normalized) {
            return Some(pk);
        }
        if is_known_or_recently_failed(&normalized) {
            return None;
        }
        match claim_in_flight(&normalized) {
            InFlightClaim::Follower(mut rx) => {
                let _ = rx.wait_for(|&done| done).await;
            }
            InFlightClaim::Leader(guard) => {
                let outcome = fetch_one(&normalized).await;
                let pk = outcome
                    .as_ref()
                    .ok()
                    .and_then(|info| info.signing_pubkey_hex())
                    .and_then(|hex| nostr::key::PublicKey::from_hex(hex).ok());
                record_outcome(normalized, outcome);
                drop(guard);
                return pk;
            }
        }
    }
    cached_relay_signing_pubkey(&normalized)
}

/// Record a fetch outcome: success inserts into the cache; failure bumps the
/// negative cache. Callers hold [`InFlightGuard`] across `record_outcome` so
/// waiting followers always observe the updated cache upon wakeup.
fn record_outcome(url: String, outcome: Result<Nip11RowInfo, String>) {
    if let Err(e) = &outcome {
        log::debug!("NIP-11 fetch failed for {}: {}", url, e);
    }
    if let Ok(ref info) = outcome
        && info
            .nip50_extensions
            .iter()
            .any(|ext| ext == "ext observer")
    {
        WOT_OBSERVER_RELAYS
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(url.clone());
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut cache = NIP11_INFO.write();
    let now = now_secs_safe();
    match outcome {
        Ok(info) => {
            cache.failed.remove(&url);
            cache.docs.insert(url, info);
        }
        Err(_) => {
            let entry = cache.failed.entry(url).or_default();
            if entry.last_failed_at > 0 && now.saturating_sub(entry.last_failed_at) >= NEGATIVE_TTL_SECS {
                entry.count = 0;
            }
            entry.count = entry.count.saturating_add(1);
            entry.last_failed_at = now;
        }
    }
}

/// Look up cached row info for a relay URL. Subscribes to [`NIP11_INFO`],
/// so components re-render as documents trickle in.
pub fn lookup(relay_url: &str) -> Option<Nip11RowInfo> {
    let cache = NIP11_INFO.read();
    let key = normalize_known_relay_url(relay_url);
    cache.docs.get(&key).cloned()
}

/// Whether `relay_url`'s cached NIP-11 document advertises NIP-29 subgroup support.
pub fn supports_nip29_subgroups(relay_url: &str) -> bool {
    lookup(relay_url).is_some_and(|info| info.nip29_subgroups)
}

/// Whether a relay advertises support for a NIP (e.g. 50 for NIP-50 search).
///
/// Returns `None` when unknown (no document fetched, or the relay does not
/// publish a `supported_nips` list). Capability gating must treat `None` as
/// **allowed** (fail-open): NIP-11 fetches frequently fail on web due to
/// missing CORS headers, and relays often omit the list while still
/// supporting the NIP.
pub fn advertises_nip(relay_url: &str, nip: u16) -> Option<bool> {
    let cache = NIP11_INFO.read();
    let key = normalize_known_relay_url(relay_url);
    cache
        .docs
        .get(&key)
        .and_then(|info| info.supported_nips.as_ref())
        .map(|nips| nips.contains(&nip))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_with(docs: &[(&str, Nip11RowInfo)], failed: &[(&str, u32)]) -> Nip11Cache {
        Nip11Cache {
            docs: docs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            failed: failed
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        FailureRecord {
                            count: *v,
                            last_failed_at: 0,
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn row_info_extracts_name_icon_and_paid() {
        let body = r#"{
            "name": "Example Relay",
            "icon": "https://example.com/icon.png",
            "supported_nips": [1, 2, 50],
            "limitation": {
                "payment_required": true,
                "auth_required": true,
                "max_subscriptions": 20,
                "min_pow_difficulty": 16
            }
        }"#;
        let info = parse_row_info(body).expect("should parse");
        assert_eq!(info.name.as_deref(), Some("Example Relay"));
        assert_eq!(info.icon.as_deref(), Some("https://example.com/icon.png"));
        assert!(info.paid);
        assert!(info.auth_required);
        assert_eq!(info.max_subscriptions, Some(20));
        assert_eq!(info.min_pow_difficulty, Some(16));
        assert_eq!(info.supported_nips, Some(vec![1, 2, 50]));
    }

    #[test]
    fn row_info_defaults_paid_false_and_filters_bad_icon() {
        // Tolerant fallback: a malformed icon is discarded without rejecting
        // the rest of the relay's NIP-11 metadata.
        let body = r#"{ "name": "R", "icon": "not-a-url", "supported_nips": [1, "77"], "limitation": { "auth_required": true } }"#;
        let info = parse_row_info(body).expect("tolerant fallback should succeed");
        assert_eq!(info.name.as_deref(), Some("R"));
        assert_eq!(info.icon, None);
        assert!(info.auth_required);
        assert_eq!(info.supported_nips, Some(vec![1, 77]));

        let body = r#"{ "name": "R" }"#;
        let info = parse_row_info(body).expect("should parse");
        assert!(!info.paid);
        assert_eq!(info.icon, None);
        assert_eq!(info.supported_nips, None);
    }

    #[test]
    fn row_info_rejects_invalid_json() {
        assert!(parse_row_info("not json").is_err());
    }

    #[test]
    fn select_pending_skips_cached_failed_blocked_and_duplicates() {
        let cache = cache_with(
            &[("wss://cached.relay/", Nip11RowInfo::default())],
            &[("wss://failed.relay/", MAX_FAILURES)],
        );
        let in_flight: Vec<String> = vec!["wss://inflight.relay/".to_string()];

        let pending = select_pending_from(
            &cache,
            |url| in_flight.iter().any(|u| u == url),
            &[
                "wss://cached.relay".to_string(),
                "wss://cached.relay/".to_string(),
                "wss://failed.relay".to_string(),
                "wss://inflight.relay".to_string(),
                "wss://blocked.relay".to_string(),
                "wss://new.relay".to_string(),
                "wss://new.relay".to_string(),
            ],
            |url| url.contains("blocked"),
        );

        assert_eq!(pending, vec!["wss://new.relay/".to_string()]);
    }

    #[test]
    fn select_pending_retries_under_failure_budget() {
        let cache = cache_with(&[], &[("wss://flaky.relay/", 1)]);
        let pending = select_pending_from(
            &cache,
            |_| false,
            &["wss://flaky.relay".to_string()],
            |_| false,
        );
        assert_eq!(pending, vec!["wss://flaky.relay/".to_string()]);
    }

    #[test]
    fn row_info_parses_nip50_extensions_and_wot_observer_support() {
        let body = r#"{
            "name": "Brainstorm Search Relay",
            "pubkey": "be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a",
            "supported_nips": [1, 11, 42, 45, 50],
            "nip50": ["ext observer", "ext include:spam", "ext sort", "ext filter:rank", "query negate", "query exact-phrase-match"]
        }"#;
        let info = parse_row_info(body).expect("should parse brainstorm nip11");
        assert_eq!(
            info.pubkey.as_deref(),
            Some("be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a")
        );
        assert!(info.nip50_extensions.iter().any(|e| e == "ext observer"));
        assert!(info.nip50_extensions.iter().any(|e| e == "query negate"));
        assert!(supports_wot_observer("wss://search.brainstorm.world"));
        assert!(supports_wot_observer("wss://search.brainstorm.world/"));
        assert!(!supports_wot_observer("wss://relay.ditto.pub"));
    }

    #[test]
    fn row_info_prefers_nip11_self_over_pubkey_for_signing_verification() {
        let operator = "11".repeat(32);
        let relay_self = "22".repeat(32);
        // Typed NIP-11 path with both `pubkey` and `self`.
        let body = format!(
            r#"{{ "name": "NIP-29 Relay", "pubkey": "{operator}", "self": "{relay_self}" }}"#
        );
        let info = parse_row_info(&body).expect("typed parse");
        assert_eq!(info.pubkey.as_deref(), Some(operator.as_str()));
        assert_eq!(info.self_pubkey.as_deref(), Some(relay_self.as_str()));
        assert_eq!(info.signing_pubkey_hex(), Some(relay_self.as_str()));

        // Tolerant fallback path (malformed icon forces JSON fallback).
        let fallback_body = format!(
            r#"{{ "name": "NIP-29 Relay", "icon": "bad", "pubkey": "{operator}", "self": "{relay_self}" }}"#
        );
        let fallback_info = parse_row_info(&fallback_body).expect("fallback parse");
        assert_eq!(fallback_info.signing_pubkey_hex(), Some(relay_self.as_str()));

        // Falls back to `pubkey` when `self` is absent.
        let legacy_body = format!(r#"{{ "name": "Legacy Relay", "pubkey": "{operator}" }}"#);
        let legacy_info = parse_row_info(&legacy_body).expect("legacy parse");
        assert_eq!(legacy_info.self_pubkey, None);
        assert_eq!(legacy_info.signing_pubkey_hex(), Some(operator.as_str()));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn in_flight_watch_deduplicates_and_releases_on_drop() {
        let key = "wss://coalesce-test.example/";
        let leader = match claim_in_flight(key) {
            InFlightClaim::Leader(g) => g,
            InFlightClaim::Follower(_) => panic!("first caller must be leader"),
        };
        let mut follower_rx = match claim_in_flight(key) {
            InFlightClaim::Follower(rx) => rx,
            InFlightClaim::Leader(_) => panic!("second caller must coalesce as follower"),
        };

        let waiter = tokio::spawn(async move {
            follower_rx.wait_for(|&done| done).await.is_ok()
        });
        // Dropping the leader guard (including on cancel/panic) must wake the
        // follower and remove the entry from `IN_FLIGHT`.
        drop(leader);
        assert!(waiter.await.unwrap());
        assert!(
            !IN_FLIGHT.lock().unwrap().contains_key(key),
            "IN_FLIGHT entry must be removed on InFlightGuard drop"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn nip11_rejects_ssrf_and_blocked_relays_before_http() {
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::stores::nostr_client::set_proxy_mirror(None);
        crate::services::admission_policy::seed_relays_for_tests(&[], &["wss://blocked.nip11.test"]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        for bad in [
            "ws://127.0.0.1:8080",
            "wss://localhost:8443",
            "ws://169.254.169.254/latest/meta-data/",
            "ws://192.168.1.1/",
            "ws://foo.localhost/",
            "wss://blocked.nip11.test",
            "ws://relay.damus.io",
        ] {
            assert!(
                !is_nip11_url_allowed(bad),
                "is_nip11_url_allowed must reject {bad}"
            );
            assert!(
                fetch_relay_signing_pubkey(bad).await.is_none(),
                "fetch_relay_signing_pubkey must reject {bad} without HTTP"
            );
        }

        // Public wss:// and explicitly configured LOCAL_RELAYS are permitted.
        assert!(is_nip11_url_allowed("wss://relay.damus.io"));
        crate::services::admission_policy::seed_local_relays_for_tests(&["ws://127.0.0.1:7777"]);
        assert!(is_nip11_url_allowed("ws://127.0.0.1:7777"));

        crate::services::admission_policy::seed_relays_for_tests(&[], &[]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);
    }
}
