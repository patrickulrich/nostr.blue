//! NIP-90 Data Vending Machine (DVM) Store
//!
//! Full NIP-90 & NIP-89 DVM discovery, liveness checking, listen-first job
//! execution, and algorithmic feed hydration:
//! - Multi-kind DVM provider discovery (`kind 31990` with `#k` in `5000..=5999`)
//! - Two-stage liveness detection (`kind 11998` online heartbeats + bounded `kind 6xxx` probe)
//! - Ordered snapshot `DVM_PROVIDERS` for discovered NIP-90 DVM services
//! - Listen-first NIP-90 execution via `subscription_manager::ReqWatcher` (`kind 7000`
//!   status/payment-required/error + `kind (job_kind + 1000)` result)
//! - Rank-preserving `e` + `a` hydration for `kind 5300` -> `kind 6300` feeds
//! - Favorite DVMs persisted per account (with NIP-51 `kind 30003` sync when signed in)

use nostrblue_protocol::CompactSortExt;
use crate::platform;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate, ToBech32};
use nostr::prelude::Coordinate;
use nostr_sdk::prelude::{Event, EventBuilder, EventId, Filter, Kind, PublicKey, Tag, Timestamp};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use url::Url;

/// Content discovery job kind (NIP-90).
pub const KIND_CONTENT_DISCOVERY: u16 = 5300;
/// Content discovery result kind (`5300 + 1000`).
pub const KIND_CONTENT_DISCOVERY_RESULT: u16 = 6300;
/// NIP-90 job feedback kind (status, processing, payment-required, error).
pub const KIND_JOB_FEEDBACK: u16 = 7000;
/// NIP-89 handler information / DVM announcement.
pub const KIND_APP_HANDLER: u16 = 31990;
/// NIP-90 DVM online heartbeat announcement.
pub const KIND_DVM_HEARTBEAT: u16 = 11998;
/// Default content discovery DVM pubkey.
pub const DEFAULT_CONTENT_DVM: &str =
    "0d9ec486275b70f0c4faec277fc4c63b9f14cb1ca1ec029f7d76210e957e5257";

/// Relays known to host active NIP-90 DVM announcements and jobs.
const DVM_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://nostr.wine",
    "wss://relay.primal.net",
];

/// Popular NIP-90 request kinds queried during general DVM discovery.
const POPULAR_DVM_KINDS: &[&str] = &[
    "5300", "5000", "5001", "5002", "5003", "5004", "5005", "5050", "5100", "5200", "5201",
    "5202", "5250", "5301", "5302", "5303", "5900", "5905",
];

const FAVORITE_DVMS_STORAGE_PREFIX: &str = "nostr_blue_favorite_dvms_";
const FAVORITE_DVMS_D_TAG: &str = "favorite-dvms";
/// Upper bound on event/coordinate references hydrated from a single `kind 6300` response.
const MAX_DVM_FEED_REFS: usize = 200;

/// RAII guard that resets a `GlobalSignal<bool>` loading flag to `false` if an
/// async fetch is cancelled or dropped mid-flight.
struct LoadingFlagGuard(&'static GlobalSignal<bool>);

impl Drop for LoadingFlagGuard {
    fn drop(&mut self) {
        *self.0.write() = false;
    }
}

/// Liveness tier inferred from `kind 11998` heartbeats and recent `kind 6xxx` responses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum DvmLiveness {
    Online,
    Recent,
    #[default]
    Unknown,
}

impl DvmLiveness {
    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "Online",
            Self::Recent => "Recent",
            Self::Unknown => "Unverified",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Online | Self::Recent)
    }
}

/// High-level functional categories grouping NIP-90 job kinds (`5000..=5999`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DvmCategory {
    #[default]
    All,
    Feeds,
    TextAndAi,
    Images,
    AudioAndVideo,
    Discovery,
    Other,
}

impl DvmCategory {
    pub const ALL_TABS: [Self; 7] = [
        Self::All,
        Self::Feeds,
        Self::TextAndAi,
        Self::Images,
        Self::AudioAndVideo,
        Self::Discovery,
        Self::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Feeds => "Feeds",
            Self::TextAndAi => "Text & AI",
            Self::Images => "Images",
            Self::AudioAndVideo => "Audio & Video",
            Self::Discovery => "Discovery",
            Self::Other => "Other",
        }
    }

    pub fn from_kind(kind: u16) -> Self {
        match kind {
            5300 => Self::Feeds,
            5000..=5099 => Self::TextAndAi,
            5100..=5199 => Self::Images,
            5200..=5299 => Self::AudioAndVideo,
            5301..=5399 => Self::Discovery,
            5400..=5999 => Self::Other,
            _ => Self::Other,
        }
    }
}

/// Human-readable short label for common NIP-90 job request kinds.
pub fn dvm_kind_label(kind: u16) -> String {
    match kind {
        5000 => "Text Extract (5000)".to_string(),
        5001 => "Summarize (5001)".to_string(),
        5002 => "Translate (5002)".to_string(),
        5003 => "Sentiment (5003)".to_string(),
        5004 => "Classify (5004)".to_string(),
        5050 => "Text Gen (5050)".to_string(),
        5100 => "Image Gen (5100)".to_string(),
        5200 => "Text to Speech (5200)".to_string(),
        5201 => "Speech to Text (5201)".to_string(),
        5202 => "Video Gen (5202)".to_string(),
        5250 => "Audio Transcribe (5250)".to_string(),
        5300 => "Content Feed (5300)".to_string(),
        5301 => "People Discovery (5301)".to_string(),
        5302 => "Search (5302)".to_string(),
        5303 => "Trending (5303)".to_string(),
        5900 => "Event Timestamp (5900)".to_string(),
        5905 => "Nostr Stats (5905)".to_string(),
        other => format!("Kind {other}"),
    }
}

/// DVM Service Provider parsed from a NIP-89 `kind 31990` announcement.
#[derive(Clone, Debug, PartialEq)]
pub struct DvmProvider {
    /// Composite key `"{pubkey_hex}:{d_tag}"` so operators hosting multiple DVMs are distinct.
    pub key: String,
    pub pubkey: PublicKey,
    pub d_tag: String,
    pub event_id: EventId,
    pub naddr: Option<String>,
    pub name: String,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub banner: Option<String>,
    pub supported_kinds: Vec<u16>,
    pub amount: Option<String>,
    pub personalized: bool,
    pub subscription: bool,
    pub liveness: DvmLiveness,
    pub last_seen: Option<u64>,
    pub created_at: Timestamp,
}

fn sanitize_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    Url::parse(trimmed)
        .ok()
        .filter(|u| u.scheme() == "https" || u.scheme() == "http")
        .map(|_| trimmed.to_string())
}

impl DvmProvider {
    /// Parse a `kind 31990` event announcing one or more NIP-90 kinds (`5000..=5999`).
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind.as_u16() != KIND_APP_HANDLER {
            return None;
        }
        let mut supported_kinds: Vec<u16> = Vec::new();
        let mut d_tag = String::new();
        let mut tag_amount: Option<String> = None;
        let mut personalized = false;
        let mut subscription = false;

        for tag in event.tags.iter() {
            let slice = tag.as_slice();
            if slice.len() < 2 {
                continue;
            }
            match slice[0].as_str() {
                "k" => {
                    if let Ok(k) = slice[1].parse::<u16>()
                        && (5000..=5999).contains(&k)
                        && !supported_kinds.contains(&k)
                    {
                        supported_kinds.push(k);
                    }
                }
                "d" if d_tag.is_empty() => {
                    d_tag = slice[1].clone();
                }
                "amount" if tag_amount.is_none() => {
                    let val = slice[1].trim();
                    if !val.is_empty() {
                        tag_amount = Some(val.to_string());
                    }
                }
                "t" => {
                    let lower = slice[1].to_ascii_lowercase();
                    if lower == "personalized" {
                        personalized = true;
                    } else if lower == "subscription" {
                        subscription = true;
                    }
                }
                _ => {}
            }
        }

        if supported_kinds.is_empty() {
            return None;
        }
        supported_kinds.sort_unstable();

        let metadata: serde_json::Value =
            serde_json::from_str(&event.content).unwrap_or(serde_json::Value::Null);

        let name = metadata
            .get("name")
            .or_else(|| metadata.get("display_name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if !d_tag.is_empty() {
                    d_tag.clone()
                } else {
                    format!("DVM {}", crate::utils::format::truncate_pubkey(&event.pubkey.to_hex()))
                }
            });

        let about = metadata
            .get("about")
            .or_else(|| metadata.get("description"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let picture = metadata
            .get("picture")
            .or_else(|| metadata.get("image"))
            .and_then(|v| v.as_str())
            .and_then(sanitize_http_url);

        let banner = metadata
            .get("banner")
            .and_then(|v| v.as_str())
            .and_then(sanitize_http_url);

        let amount = tag_amount.or_else(|| {
            metadata
                .get("amount")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        });

        if metadata.get("personalized").and_then(|v| v.as_bool()) == Some(true) {
            personalized = true;
        }
        if metadata.get("subscription").and_then(|v| v.as_bool()) == Some(true) {
            subscription = true;
        }

        let key = format!("{}:{}", event.pubkey.to_hex(), d_tag);
        let coord = Coordinate::new(Kind::from(KIND_APP_HANDLER), event.pubkey).identifier(&d_tag);
        let naddr = Nip19Coordinate::new(coord, Vec::new()).to_bech32().ok();

        Some(Self {
            key,
            pubkey: event.pubkey,
            d_tag,
            event_id: event.id,
            naddr,
            name,
            about,
            picture,
            banner,
            supported_kinds,
            amount,
            personalized,
            subscription,
            liveness: DvmLiveness::Unknown,
            last_seen: None,
            created_at: event.created_at,
        })
    }

    pub fn supports_kind(&self, kind: u16) -> bool {
        self.supported_kinds.contains(&kind)
    }

    pub fn supports_category(&self, category: DvmCategory) -> bool {
        match category {
            DvmCategory::All => true,
            cat => self
                .supported_kinds
                .iter()
                .any(|&k| DvmCategory::from_kind(k) == cat),
        }
    }

    /// Friendly display label for pricing (`"Free"`, `"50 sats"`, `"Flexible"`).
    pub fn price_label(&self) -> String {
        match self.amount.as_deref().map(str::trim) {
            None | Some("") => "Free / Variable".to_string(),
            Some(a) if a.eq_ignore_ascii_case("free") || a == "0" => "Free".to_string(),
            Some(a) if a.eq_ignore_ascii_case("flexible") => "Flexible".to_string(),
            Some(a) => {
                if let Ok(msats) = a.parse::<u64>() {
                    if msats == 0 {
                        "Free".to_string()
                    } else if msats >= 1000 {
                        format!("{} sats", msats / 1000)
                    } else {
                        format!("{msats} msats")
                    }
                } else {
                    a.to_string()
                }
            }
        }
    }
}

/// Live NIP-90 job execution status derived from `kind 7000` feedback events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DvmJobStatus {
    #[default]
    Idle,
    Submitting,
    WaitingForResponse,
    Processing {
        message: Option<String>,
    },
    PaymentRequired {
        amount_msats: Option<u64>,
        bolt11: Option<String>,
        message: Option<String>,
    },
    Completed,
    Error(String),
}

/// Input specification for running an arbitrary NIP-90 job (`kind 5xxx`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DvmJobInput {
    pub value: String,
    /// NIP-90 input type: `"text"`, `"url"`, `"event"`, or `"job"`.
    pub input_type: String,
    pub params: Vec<(String, String)>,
    pub bid_msats: Option<u64>,
}

/// Completed NIP-90 job response (`kind 6xxx`).
#[derive(Clone, Debug, PartialEq)]
pub struct DvmJobResult {
    pub request_id: EventId,
    pub event: Event,
    pub content: String,
    pub kind: u16,
}

/// Ordered item reference extracted from a `kind 6300` content discovery response.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DvmFeedRef {
    Event(EventId),
    Address(Coordinate),
}

/// Selected content-feed DVM provider pubkey (`None` = use default).
pub static SELECTED_DVM_PROVIDER: GlobalSignal<Option<PublicKey>> = Signal::global(|| None);
/// Ordered snapshot of all discovered DVM providers (multi-kind).
pub static DVM_PROVIDERS: GlobalSignal<Vec<DvmProvider>> = Signal::global(Vec::new);
/// Current feed events from `kind 6300` content discovery response (rank-preserved).
pub static DVM_FEED_EVENTS: GlobalSignal<Vec<Event>> = Signal::global(Vec::new);
/// Loading state for `/explore` content feed.
pub static DVM_FEED_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Live NIP-90 `kind 7000` feedback status for `/explore` feed execution.
pub static DVM_FEED_STATUS: GlobalSignal<DvmJobStatus> = Signal::global(DvmJobStatus::default);
/// Loading state for DVM provider discovery.
pub static DVM_PROVIDERS_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Error message for `/explore` feed execution.
pub static DVM_FEED_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// Account-scoped favorite DVM keys (`"{pubkey_hex}:{d_tag}"` or `"{pubkey_hex}"`).
pub static FAVORITE_DVMS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// Reset per-account DVM state on logout (called by `account_reset.rs`).
pub fn reset_account_state() {
    *FAVORITE_DVMS.write() = Vec::new();
    *SELECTED_DVM_PROVIDER.write() = None;
    *DVM_FEED_EVENTS.write() = Vec::new();
    *DVM_FEED_LOADING.write() = false;
    *DVM_FEED_STATUS.write() = DvmJobStatus::Idle;
    *DVM_FEED_ERROR.write() = None;
}

fn favorite_storage_key() -> String {
    let suffix = auth_store::get_pubkey().unwrap_or_else(|| "anon".to_string());
    format!("{FAVORITE_DVMS_STORAGE_PREFIX}{suffix}")
}

/// Load persisted favorite DVM keys for the current account (and optionally hydrate
/// from NIP-51 `kind 30003` `d = "favorite-dvms"` when signed in).
pub fn load_favorite_dvms() {
    let key = favorite_storage_key();
    let saved: Vec<String> = platform::storage::get(&key).unwrap_or_default();
    *FAVORITE_DVMS.write() = saved;
}

/// Sync favorite DVMs from the user's NIP-51 `kind 30003` `d = "favorite-dvms"` set.
pub async fn sync_favorite_dvms_from_relays() {
    let session_gen = auth_store::session_generation();
    let Some(pk_hex) = auth_store::get_pubkey() else {
        return;
    };
    let Ok(pk) = PublicKey::from_hex(&pk_hex) else {
        return;
    };
    let filter = Filter::new()
        .kind(Kind::from(30003))
        .author(pk)
        .identifier(FAVORITE_DVMS_D_TAG)
        .limit(1);
    let Ok(events) = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(5)).await
    else {
        return;
    };
    if auth_store::session_generation() != session_gen {
        return;
    }
    let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) else {
        return;
    };
    let mut keys: Vec<String> = Vec::new();
    for tag in latest.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() >= 2 && slice[0] == "a" {
            // Format: "31990:<pubkey_hex>:<d_tag>" -> "<pubkey_hex>:<d_tag>"
            let parts: Vec<&str> = slice[1].splitn(3, ':').collect();
            if parts.len() == 3 && parts[0] == "31990" {
                let dvm_key = format!("{}:{}", parts[1], parts[2]);
                if !keys.contains(&dvm_key) {
                    keys.push(dvm_key);
                }
            }
        }
    }
    if !keys.is_empty() {
        let _ = platform::storage::set(&favorite_storage_key(), &keys);
        *FAVORITE_DVMS.write() = keys;
    }
}

/// Toggle favorite state for a DVM provider (`provider.key`), persisting locally
/// immediately and publishing the delta to NIP-51 `kind 30003` when signed in.
pub fn toggle_favorite_dvm(provider: &DvmProvider) {
    let mut current = FAVORITE_DVMS.read().clone();
    let removing = if let Some(pos) = current.iter().position(|k| k == &provider.key) {
        current.remove(pos);
        true
    } else {
        current.push(provider.key.clone());
        false
    };
    let _ = platform::storage::set(&favorite_storage_key(), &current);
    *FAVORITE_DVMS.write() = current;

    if *nostr_client::HAS_SIGNER.peek() {
        let coord_str = format!("{}:{}:{}", KIND_APP_HANDLER, provider.pubkey.to_hex(), provider.d_tag);
        let a_tag = Tag::parse(["a", coord_str.as_str()]).ok();
        if let Some(tag) = a_tag {
            let mutation = if removing {
                let target = coord_str.clone();
                crate::stores::replaceable_publish::ListMutation::remove_where(move |t| {
                    let s = t.as_slice();
                    s.len() >= 2 && s[0] == "a" && s[1] == target
                })
            } else {
                crate::stores::replaceable_publish::ListMutation::add(tag)
            };
            spawn(async move {
                let _ = crate::stores::replaceable_publish::publish_verified_replaceable(
                    Kind::from(30003),
                    Some(FAVORITE_DVMS_D_TAG.to_string()),
                    mutation,
                    crate::stores::publish_queue::types::QueueEventType::Other("dvm".to_string()),
                )
                .await;
            });
        }
    }
}

/// Resolve a `?dvm=<hex|npub|nprofile|naddr>` query parameter to a provider `PublicKey`.
pub fn resolve_provider_param(param: &str) -> Option<PublicKey> {
    let trimmed = param.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(pk) = PublicKey::from_hex(trimmed) {
        return Some(pk);
    }
    if let Ok(nip19) = Nip19::from_bech32(trimmed) {
        return match nip19 {
            Nip19::Pubkey(pk) => Some(pk),
            Nip19::Profile(p) => Some(p.public_key),
            Nip19::Coordinate(c) => Some(c.coordinate.public_key),
            _ => None,
        };
    }
    // Also support composite "{pubkey_hex}:{d_tag}" keys.
    if let Some((pk_hex, _)) = trimmed.split_once(':')
        && let Ok(pk) = PublicKey::from_hex(pk_hex)
    {
        return Some(pk);
    }
    None
}

async fn resolve_dvm_relay_urls(
    client: &nostr_sdk::client::Client,
    provider_pubkey: Option<PublicKey>,
) -> Vec<nostr::types::url::RelayUrl> {
    let mut candidate_strs: Vec<String> = DVM_RELAYS.iter().map(|s| (*s).to_string()).collect();

    // Fetch provider's NIP-65 relay list from indexers (bounded fast lookup) so
    // requests & responses hit the exact relays the DVM listens on.
    if let Some(pk) = provider_pubkey {
        let indexer_filter = Filter::new().author(pk).kind(Kind::RelayList).limit(1);
        if let Ok(events) = relay::nip65::fetch_events_from_indexers(
            client,
            indexer_filter,
            Duration::from_secs(3),
        )
        .await
            && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
        {
            for r in relay::nip65::parse_relay_list_event(&ev) {
                if !candidate_strs
                    .iter()
                    .any(|u| u.trim_end_matches('/') == r.url.trim_end_matches('/'))
                {
                    candidate_strs.push(r.url);
                }
            }
        }
    }

    let mut urls =
        relay::coverage::ensure_gossip_relays_connected(client, &candidate_strs).await;
    let read_relays = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await;
    for (url, r) in read_relays {
        if r.status().is_connected() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

async fn dvm_query_target(
    client: &nostr_sdk::client::Client,
    filters: Vec<Filter>,
    provider_pubkey: Option<PublicKey>,
) -> nostr_client::FetchTarget {
    let urls = resolve_dvm_relay_urls(client, provider_pubkey).await;
    if urls.is_empty() {
        nostr_client::FetchTarget::Auto(filters)
    } else {
        nostr_client::FetchTarget::Targeted(
            urls.into_iter().map(|u| (u, filters.clone())).collect(),
        )
    }
}

/// Discover all NIP-90 DVM providers (`kind 31990` with `#k` in `5000..=5999`)
/// and enrich them with two-stage liveness (`kind 11998` heartbeats + recent `kind 6xxx` probe).
pub async fn discover_all_dvms() -> Result<Vec<DvmProvider>, String> {
    {
        let mut loading = DVM_PROVIDERS_LOADING.write();
        if *loading {
            return Ok(DVM_PROVIDERS.read().clone());
        }
        *loading = true;
    }
    let _loading_guard = LoadingFlagGuard(&DVM_PROVIDERS_LOADING);
    let session_gen = auth_store::session_generation();
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    nostr_client::ensure_relays_ready(&client).await;

    let filter_tagged = Filter::new()
        .kind(Kind::from(KIND_APP_HANDLER))
        .custom_tags(
            nostr::filter::SingleLetterTag::LOWERCASE_K,
            POPULAR_DVM_KINDS.iter().copied(),
        )
        .limit(200);
    let filter_feeds = Filter::new()
        .kind(Kind::from(KIND_APP_HANDLER))
        .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_K, "5300")
        .limit(100);
    let target = dvm_query_target(&client, vec![filter_tagged, filter_feeds], None).await;
    log::info!("Discovering NIP-90 DVMs (kind 31990)");
    let events =
        nostr_client::fetch_with_client(&client, target, nostr_client::FetchProfile::Slow)
            .await
            .map_err(|e| format!("Failed to fetch DVMs: {e}"))?;

    // Deduplicate by composite key `(pubkey, d_tag)` keeping the newest announcement.
    let mut by_key: HashMap<String, DvmProvider> = HashMap::new();
    for event in events {
        if let Some(provider) = DvmProvider::from_event(&event) {
            let replace = by_key
                .get(&provider.key)
                .is_none_or(|existing| provider.created_at > existing.created_at);
            if replace {
                by_key.insert(provider.key.clone(), provider);
            }
        }
    }

    // Two-stage liveness enrichment:
    // Stage 1: `kind 11998` online heartbeats within the last 15 minutes.
    let now = platform::timestamp::now_secs();
    let heartbeat_since = Timestamp::from(now.saturating_sub(15 * 60));
    let recent_since = Timestamp::from(now.saturating_sub(60 * 60));

    let unique_authors: Vec<PublicKey> = by_key
        .values()
        .map(|p| p.pubkey)
        .collect::<HashSet<_>>()
        .into_iter()
        .take(120)
        .collect();

    if !unique_authors.is_empty() {
        let heartbeat_filter = Filter::new()
            .kind(Kind::from(KIND_DVM_HEARTBEAT))
            .since(heartbeat_since)
            .limit(200);
        let recent_result_filter = Filter::new()
            .kinds([
                Kind::from(6300),
                Kind::from(6000),
                Kind::from(6001),
                Kind::from(6002),
                Kind::from(6050),
                Kind::from(6100),
                Kind::from(6200),
            ])
            .authors(unique_authors)
            .since(recent_since)
            .limit(120);
        let liveness_target = dvm_query_target(
            &client,
            vec![heartbeat_filter, recent_result_filter],
            None,
        )
        .await;
        if let Ok(liveness_events) =
            nostr_client::fetch_with_client(&client, liveness_target, nostr_client::FetchProfile::Fast)
                .await
        {
            let mut online_pks: HashMap<PublicKey, u64> = HashMap::new();
            let mut recent_pks: HashMap<PublicKey, u64> = HashMap::new();
            for ev in liveness_events {
                let ts = ev.created_at.as_secs();
                if ev.kind.as_u16() == KIND_DVM_HEARTBEAT {
                    online_pks
                        .entry(ev.pubkey)
                        .and_modify(|prev| *prev = (*prev).max(ts))
                        .or_insert(ts);
                } else {
                    recent_pks
                        .entry(ev.pubkey)
                        .and_modify(|prev| *prev = (*prev).max(ts))
                        .or_insert(ts);
                }
            }
            for provider in by_key.values_mut() {
                if let Some(&ts) = online_pks.get(&provider.pubkey) {
                    provider.liveness = DvmLiveness::Online;
                    provider.last_seen = Some(ts);
                } else if let Some(&ts) = recent_pks.get(&provider.pubkey) {
                    provider.liveness = DvmLiveness::Recent;
                    provider.last_seen = Some(ts);
                }
            }
        }
    }

    let favorites: HashSet<String> = FAVORITE_DVMS.peek().iter().cloned().collect();
    let mut providers: Vec<DvmProvider> = by_key.into_values().collect();
    providers.sort_compact_by(|a, b| {
        let fav_a = favorites.contains(&a.key);
        let fav_b = favorites.contains(&b.key);
        fav_b
            .cmp(&fav_a)
            .then_with(|| a.liveness.cmp(&b.liveness))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    if auth_store::session_generation() != session_gen {
        return Ok(providers);
    }
    log::info!("Discovered {} unique NIP-90 DVM services", providers.len());
    *DVM_PROVIDERS.write() = providers.clone();
    Ok(providers)
}

/// Alias used by `/explore` to discover DVMs (populates the full multi-kind catalog).
pub async fn discover_content_dvms() -> Result<Vec<DvmProvider>, String> {
    discover_all_dvms().await
}

/// Parse a NIP-90 `kind 7000` job feedback event into a [`DvmJobStatus`].
///
/// Validates any attached BOLT11 invoice cryptographically (signature, mainnet
/// currency, expiry, non-zero decoded amount, and match against any `amount` tag).
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_job_feedback(event: &Event) -> Option<DvmJobStatus> {
    parse_job_feedback_with_bid(event, None)
}

/// Parse a NIP-90 `kind 7000` job feedback event, enforcing an optional
/// user-approved maximum bid (`max_bid_msats`) and full BOLT11 verification.
pub fn parse_job_feedback_with_bid(
    event: &Event,
    max_bid_msats: Option<u64>,
) -> Option<DvmJobStatus> {
    if event.kind.as_u16() != KIND_JOB_FEEDBACK {
        return None;
    }
    let mut status_kind: Option<&str> = None;
    let mut extra_info: Option<String> = None;
    let mut amount_msats: Option<u64> = None;
    let mut bolt11: Option<String> = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        match slice[0].as_str() {
            "status" => {
                status_kind = Some(slice[1].as_str());
                if slice.len() >= 3 && !slice[2].trim().is_empty() {
                    extra_info = Some(slice[2].trim().to_string());
                }
            }
            "amount" => {
                amount_msats = slice[1].trim().parse::<u64>().ok();
                if slice.len() >= 3 && !slice[2].trim().is_empty() {
                    bolt11 = Some(slice[2].trim().to_string());
                }
            }
            _ => {}
        }
    }

    let content_msg = (!event.content.trim().is_empty()).then(|| event.content.trim().to_string());
    let message = extra_info.or(content_msg);

    match status_kind?.to_ascii_lowercase().as_str() {
        "payment-required" => {
            if let Some(ref raw_inv) = bolt11 {
                let parsed = match crate::utils::bolt11::validate_invoice(
                    raw_inv,
                    crate::utils::bolt11::InvoiceExpectation::default(),
                ) {
                    Ok(inv) => inv,
                    Err(e) => {
                        log::warn!("Rejected invalid DVM payment-required invoice: {e}");
                        return Some(DvmJobStatus::Error(format!(
                            "DVM returned an invalid payment invoice: {e}"
                        )));
                    }
                };
                let Some(decoded_msats) = parsed.amount_milli_satoshis().filter(|&m| m > 0) else {
                    log::warn!("Rejected amountless or zero-amount DVM BOLT11 invoice");
                    return Some(DvmJobStatus::Error(
                        "DVM returned an amountless or zero-amount invoice".to_string(),
                    ));
                };
                if let Some(claimed_msats) = amount_msats
                    && claimed_msats != decoded_msats
                {
                    log::warn!(
                        "Rejected DVM invoice: tag claimed {} msats, invoice encodes {} msats",
                        claimed_msats,
                        decoded_msats
                    );
                    return Some(DvmJobStatus::Error(format!(
                        "DVM invoice amount ({}) does not match quoted amount ({})",
                        format_msats_as_sats(decoded_msats),
                        format_msats_as_sats(claimed_msats),
                    )));
                }
                if let Some(bid) = max_bid_msats
                    && decoded_msats > bid
                {
                    log::warn!(
                        "Rejected DVM invoice exceeding max bid: {} > {} msats",
                        decoded_msats,
                        bid
                    );
                    return Some(DvmJobStatus::Error(format!(
                        "DVM requested {} sats, exceeding your max bid of {} sats",
                        decoded_msats.div_ceil(1000),
                        bid / 1000,
                    )));
                }
                return Some(DvmJobStatus::PaymentRequired {
                    amount_msats: Some(decoded_msats),
                    bolt11,
                    message,
                });
            }

            if let (Some(bid), Some(claimed_msats)) = (max_bid_msats, amount_msats)
                && claimed_msats > bid
            {
                return Some(DvmJobStatus::Error(format!(
                    "DVM requested {} sats, exceeding your max bid of {} sats",
                    claimed_msats.div_ceil(1000),
                    bid / 1000,
                )));
            }

            Some(DvmJobStatus::PaymentRequired {
                amount_msats,
                bolt11,
                message,
            })
        }
        "processing" | "partial" => Some(DvmJobStatus::Processing { message }),
        "error" => Some(DvmJobStatus::Error(
            message.unwrap_or_else(|| "DVM returned an error".to_string()),
        )),
        "success" => Some(DvmJobStatus::Completed),
        _ => None,
    }
}

/// Format millisatoshis cleanly for DVM UI/error labels, preserving fractional
/// satoshi precision (e.g. `10_000` -> `"10 sats"`, `10_500` -> `"10.5 sats"`,
/// `500` -> `"0.5 sats"`).
pub fn format_msats_as_sats(msats: u64) -> String {
    let whole = msats / 1000;
    let rem = msats % 1000;
    if rem == 0 {
        format!("{whole} sats")
    } else {
        let frac = format!("{rem:03}");
        let trimmed = frac.trim_end_matches('0');
        format!("{whole}.{trimmed} sats")
    }
}

/// Minimum payment wait window granted once a DVM sends `payment-required`
/// so users have ample time to pay via instant wallet or external QR scan.
const DVM_PAYMENT_WAIT_MIN_SECS: u64 = 300;
/// Maximum payment wait window granted for a single `payment-required` event.
const DVM_PAYMENT_WAIT_MAX_SECS: u64 = 600;
/// Hard ceiling on total DVM job watcher lifetime across payment + processing
/// extensions so misbehaving providers cannot hold a subscription open forever.
const DVM_JOB_MAX_TOTAL_SECS: u64 = 900;

/// Compute the extended timeout window when a DVM requests payment for a job.
/// Uses the BOLT11 invoice's remaining lifetime when available, clamped into
/// `[DVM_PAYMENT_WAIT_MIN_SECS, DVM_PAYMENT_WAIT_MAX_SECS]`.
fn compute_payment_wait_window(bolt11: Option<&str>, now_secs: u64) -> Duration {
    let secs = bolt11
        .and_then(|raw| raw.trim().parse::<lightning_invoice::Bolt11Invoice>().ok())
        .and_then(|inv| inv.expires_at())
        .map(|exp| exp.as_secs().saturating_sub(now_secs))
        .unwrap_or(DVM_PAYMENT_WAIT_MIN_SECS)
        .clamp(DVM_PAYMENT_WAIT_MIN_SECS, DVM_PAYMENT_WAIT_MAX_SECS);
    Duration::from_secs(secs)
}
/// Build a spec-compliant NIP-90 `i` input tag (`["i", "<data>", "<input-type>", "<relay>"]`).
///
/// For `"event"` and `"job"` inputs, accepts raw 64-char hex event IDs as well
/// as `note1...` / `nevent1...` (with optional `nostr:` URI prefix), decoding
/// bech32 references to hex and carrying the first `nevent` relay hint in the
/// 4th tag element per NIP-90. Rejects malformed event references instead of
/// emitting invalid raw bech32 strings.
pub fn build_dvm_input_tag(value: &str, input_type: &str) -> Result<Option<Tag>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized_type = if input_type.trim().is_empty() {
        "text"
    } else {
        input_type.trim()
    };
    if matches!(normalized_type, "event" | "job") {
        let raw = trimmed
            .strip_prefix("nostr:")
            .or_else(|| trimmed.strip_prefix("NOSTR:"))
            .unwrap_or(trimmed)
            .trim();
        let (hex_id, relay_hint) = if let Ok(eid) = EventId::from_hex(raw) {
            (eid.to_hex(), None)
        } else if let Ok(nip19) = Nip19::from_bech32(raw) {
            match nip19 {
                Nip19::Event(nevent) => {
                    let hint = nevent
                        .relays
                        .into_iter()
                        .map(|r| r.to_string())
                        .find(|r| !r.is_empty());
                    (nevent.event_id.to_hex(), hint)
                }
                Nip19::EventId(eid) => (eid.to_hex(), None),
                _ => {
                    return Err(
                        "Event input must be a 64-char hex event ID, note1..., or nevent1..."
                            .to_string(),
                    );
                }
            }
        } else {
            return Err(
                "Event input must be a 64-char hex event ID, note1..., or nevent1...".to_string(),
            );
        };
        let tag = if let Some(relay) = relay_hint {
            Tag::custom("i", [hex_id, normalized_type.to_string(), relay])
        } else {
            Tag::custom("i", [hex_id, normalized_type.to_string()])
        };
        return Ok(Some(tag));
    }
    Ok(Some(Tag::custom(
        "i",
        [trimmed.to_string(), normalized_type.to_string()],
    )))
}

/// Execute any NIP-90 job (`kind 5000..=5999`) using a **listen-first `ReqWatcher`**
/// that streams live `kind 7000` feedback (`processing` / `payment-required` / `error`)
/// and resolves immediately when `kind (job_kind + 1000)` arrives.
pub async fn run_dvm_job<F>(
    provider_pubkey: PublicKey,
    job_kind: u16,
    input: DvmJobInput,
    timeout: Duration,
    mut on_status: F,
) -> Result<DvmJobResult, String>
where
    F: FnMut(DvmJobStatus),
{
    if !(5000..=5999).contains(&job_kind) {
        return Err(format!("Invalid NIP-90 job kind: {job_kind}"));
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to submit NIP-90 DVM jobs".to_string());
    }

    let mut tags: Vec<Tag> = vec![Tag::public_key(provider_pubkey)];
    if let Some(tag) = build_dvm_input_tag(&input.value, &input.input_type)? {
        tags.push(tag);
    }
    on_status(DvmJobStatus::Submitting);
    for (k, v) in &input.params {
        if !k.trim().is_empty()
            && !v.trim().is_empty()
            && let Ok(tag) = Tag::parse(["param", k.trim(), v.trim()])
        {
            tags.push(tag);
        }
    }
    if let Some(bid) = input.bid_msats
        && let Ok(tag) = Tag::parse(["bid", &bid.to_string()])
    {
        tags.push(tag);
    }

    let relay_urls = resolve_dvm_relay_urls(&client, Some(provider_pubkey)).await;
    if !relay_urls.is_empty() {
        let mut relays_tag_vals = vec!["relays".to_string()];
        for u in relay_urls.iter().take(5) {
            relays_tag_vals.push(u.as_str().to_string());
        }
        if let Ok(tag) = Tag::parse(relays_tag_vals) {
            tags.push(tag);
        }
    }

    let builder = EventBuilder::new(Kind::from(job_kind), "").tags(tags);
    let signed_event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign DVM job request: {e}"))?;
    let request_id = signed_event.id;
    let result_kind = job_kind + 1000;

    // LISTEN FIRST: open ReqWatcher for kind 7000 feedback + kind (job_kind + 1000) result
    // BEFORE publishing the request so fast DVMs cannot race ahead of our subscription.
    // Both filters are pinned strictly to `provider_pubkey` so third parties cannot
    // inject spoofed payment-required invoices or bogus job results.
    let feedback_filter = Filter::new()
        .kind(Kind::from(KIND_JOB_FEEDBACK))
        .author(provider_pubkey)
        .event(request_id)
        .limit(20);
    let result_filter = Filter::new()
        .kind(Kind::from(result_kind))
        .author(provider_pubkey)
        .event(request_id)
        .limit(5);
    let sub_target = if relay_urls.is_empty() {
        SubTarget::AutoMulti(vec![feedback_filter, result_filter])
    } else {
        SubTarget::Targeted(
            relay_urls
                .iter()
                .cloned()
                .map(|u| (u, vec![feedback_filter.clone(), result_filter.clone()]))
                .collect(),
        )
    };

    let mut watcher = ReqWatcher::open(
        client.clone(),
        sub_target,
        None,
        "dvm_job_watcher",
    )
    .await?;

    // Publish the signed request to write relays + DVM relays + provider NIP-65 relays.
    let mut target_relays = relay::get_write_relays();
    for u in &relay_urls {
        let s = u.as_str();
        if !target_relays
            .iter()
            .any(|r| r.trim_end_matches('/') == s.trim_end_matches('/'))
        {
            target_relays.push(s.to_string());
        }
    }
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue(
        signed_event,
        crate::stores::publish_queue::types::QueueEventType::Other("dvm".to_string()),
        Some(target_relays),
        metadata,
    )
    .await;

    on_status(DvmJobStatus::WaitingForResponse);

    enum WatchStep {
        Result(Event),
        Error(String),
        ExtendTimeout {
            next_timeout: Duration,
            awaiting_payment: bool,
        },
    }

    let max_bid_msats = input.bid_msats;
    let req_id_hex = request_id.to_hex();
    let started_at_secs = crate::platform::timestamp::now_secs();
    let mut current_timeout = timeout;
    let mut awaiting_payment = false;
    let mut extensions_used: u8 = 0;

    let final_outcome: Option<Result<Event, String>> = loop {
        let elapsed_secs = crate::platform::timestamp::now_secs().saturating_sub(started_at_secs);
        let remaining_total_secs = DVM_JOB_MAX_TOTAL_SECS.saturating_sub(elapsed_secs);
        if remaining_total_secs == 0 {
            break None;
        }
        let step_timeout = current_timeout.min(Duration::from_secs(remaining_total_secs));

        let (step, _end) = watcher
            .wait(step_timeout, |ev| {
                let mut next_step: Option<WatchStep> = None;
                // Strictly authenticate every response and feedback event against the
                // requested provider pubkey and request event ID.
                let references_request = ev.tags.iter().any(|t| {
                    let s = t.as_slice();
                    s.len() >= 2 && s[0] == "e" && s[1].eq_ignore_ascii_case(&req_id_hex)
                });
                if ev.pubkey == provider_pubkey && references_request {
                    if ev.kind.as_u16() == result_kind {
                        next_step = Some(WatchStep::Result(ev));
                    } else if ev.kind.as_u16() == KIND_JOB_FEEDBACK
                        && let Some(status) = parse_job_feedback_with_bid(&ev, max_bid_msats)
                    {
                        match &status {
                            DvmJobStatus::Error(msg) => {
                                on_status(status.clone());
                                next_step = Some(WatchStep::Error(msg.clone()));
                            }
                            DvmJobStatus::PaymentRequired { bolt11, .. } => {
                                let now = crate::platform::timestamp::now_secs();
                                let pay_window =
                                    compute_payment_wait_window(bolt11.as_deref(), now);
                                on_status(status);
                                next_step = Some(WatchStep::ExtendTimeout {
                                    next_timeout: pay_window,
                                    awaiting_payment: true,
                                });
                            }
                            DvmJobStatus::Processing { .. } => {
                                on_status(status);
                                // Grant a fresh execution window once the DVM
                                // acknowledges payment or emits progress updates.
                                next_step = Some(WatchStep::ExtendTimeout {
                                    next_timeout: timeout.max(Duration::from_secs(60)),
                                    awaiting_payment: false,
                                });
                            }
                            _ => {
                                on_status(status);
                            }
                        }
                    }
                }
                async move { next_step }
            })
            .await;

        match step {
            Some(WatchStep::Result(ev)) => break Some(Ok(ev)),
            Some(WatchStep::Error(msg)) => break Some(Err(msg)),
            Some(WatchStep::ExtendTimeout {
                next_timeout,
                awaiting_payment: next_awaiting_payment,
            }) => {
                awaiting_payment = next_awaiting_payment;
                if extensions_used < 12 {
                    extensions_used += 1;
                    current_timeout = next_timeout;
                    continue;
                }
                break None;
            }
            None => break None,
        }
    };

    watcher.close().await;

    match final_outcome {
        Some(Ok(ev)) => {
            on_status(DvmJobStatus::Completed);
            Ok(DvmJobResult {
                request_id,
                content: ev.content.clone(),
                kind: ev.kind.as_u16(),
                event: ev,
            })
        }
        Some(Err(msg)) => Err(msg),
        None => {
            let msg = if awaiting_payment {
                "DVM payment window expired before payment was completed.".to_string()
            } else {
                "DVM response timed out. The provider may be offline or awaiting payment."
                    .to_string()
            };
            on_status(DvmJobStatus::Error(msg.clone()));
            Err(msg)
        }
    }
}

/// Request a `kind 5300` -> `kind 6300` algorithmic content discovery feed from a DVM.
///
/// Uses listen-first `ReqWatcher` with live `DVM_FEED_STATUS` updates when signed in,
/// or falls back to the provider's latest public `kind 6300` feed when signed out.
pub async fn request_content_feed(provider: Option<PublicKey>) -> Result<Vec<Event>, String> {
    let session_gen = auth_store::session_generation();
    *DVM_FEED_LOADING.write() = true;
    let _loading_guard = LoadingFlagGuard(&DVM_FEED_LOADING);
    *DVM_FEED_ERROR.write() = None;
    *DVM_FEED_STATUS.write() = DvmJobStatus::Submitting;

    let client = nostr_client::get_client().ok_or_else(|| {
        *DVM_FEED_ERROR.write() = Some("Client not initialized".to_string());
        *DVM_FEED_STATUS.write() = DvmJobStatus::Error("Client not initialized".to_string());
        "Client not initialized".to_string()
    })?;
    let target_pubkey = provider.unwrap_or_else(|| {
        PublicKey::from_hex(DEFAULT_CONTENT_DVM).expect("Invalid DEFAULT_CONTENT_DVM constant")
    });

    if !*nostr_client::HAS_SIGNER.read() {
        log::info!("No signer available, fetching recent public DVM feed");
        return fetch_recent_dvm_results(target_pubkey, session_gen).await;
    }

    let job_result = run_dvm_job(
        target_pubkey,
        KIND_CONTENT_DISCOVERY,
        DvmJobInput::default(),
        Duration::from_secs(30),
        |status| {
            if auth_store::session_generation() == session_gen {
                *DVM_FEED_STATUS.write() = status;
            }
        },
    )
    .await;

    if auth_store::session_generation() != session_gen {
        return Ok(Vec::new());
    }

    match job_result {
        Ok(res) => {
            let feed_events =
                parse_feed_response(&res.event, Some(res.request_id), &client).await?;
            if auth_store::session_generation() != session_gen {
                return Ok(Vec::new());
            }
            *DVM_FEED_EVENTS.write() = feed_events.clone();
            *DVM_FEED_STATUS.write() = DvmJobStatus::Completed;
            Ok(feed_events)
        }
        Err(err) => {
            // If personalized request timed out, try latest cached public kind 6300 once
            // before surfacing the error.
            if err.contains("timed out")
                && let Ok(fallback) = fetch_recent_dvm_results(target_pubkey, session_gen).await
                && !fallback.is_empty()
            {
                return Ok(fallback);
            }
            if auth_store::session_generation() == session_gen {
                *DVM_FEED_EVENTS.write() = Vec::new();
                *DVM_FEED_ERROR.write() = Some(err.clone());
            }
            Err(err)
        }
    }
}

/// Fetch recent public `kind 6300` results from a DVM (fallback when signed out or timed out).
async fn fetch_recent_dvm_results(
    dvm_pubkey: PublicKey,
    session_gen: u64,
) -> Result<Vec<Event>, String> {
    let client = nostr_client::get_client().ok_or_else(|| {
        if auth_store::session_generation() == session_gen {
            *DVM_FEED_EVENTS.write() = Vec::new();
            *DVM_FEED_ERROR.write() = Some("Client not initialized".to_string());
        }
        "Client not initialized".to_string()
    })?;
    let filter = Filter::new()
        .kind(Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
        .author(dvm_pubkey)
        .limit(3);
    let target = dvm_query_target(&client, vec![filter], Some(dvm_pubkey)).await;
    let responses =
        nostr_client::fetch_with_client(&client, target, nostr_client::FetchProfile::Std)
            .await
            .map_err(|e| {
                if auth_store::session_generation() == session_gen {
                    *DVM_FEED_EVENTS.write() = Vec::new();
                    *DVM_FEED_ERROR.write() = Some(format!("Failed to fetch DVM results: {e}"));
                }
                format!("Failed to fetch DVM results: {e}")
            })?;
    if auth_store::session_generation() != session_gen {
        return Ok(Vec::new());
    }
    if let Some(response) = responses.into_iter().max_by_key(|e| e.created_at) {
        let feed_events = parse_feed_response(&response, None, &client).await?;
        if auth_store::session_generation() != session_gen {
            return Ok(Vec::new());
        }
        *DVM_FEED_EVENTS.write() = feed_events.clone();
        *DVM_FEED_STATUS.write() = DvmJobStatus::Completed;
        return Ok(feed_events);
    }
    *DVM_FEED_EVENTS.write() = Vec::new();
    *DVM_FEED_ERROR.write() = Some("No recent feed results found for this DVM".to_string());
    *DVM_FEED_STATUS.write() =
        DvmJobStatus::Error("No recent feed results found for this DVM".to_string());
    Err("No recent feed results found for this DVM".to_string())
}

/// Extract the original `kind 5xxx` job request ID embedded in a NIP-90
/// `["request", "<json>"]` tag on a `kind 6xxx` result event, if present.
fn extract_embedded_request_id(response: &Event) -> Option<EventId> {
    for tag in response.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("request")
            && let Some(raw_json) = slice.get(1)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json)
            && let Some(id_hex) = val.get("id").and_then(|v| v.as_str())
            && let Ok(eid) = EventId::from_hex(id_hex)
        {
            return Some(eid);
        }
    }
    None
}

/// Parse ordered `e` (event ID) and `a` (addressable coordinate) references from
/// a `kind 6300` response while preserving the exact DVM recommendation rank order.
#[cfg(test)]
pub fn parse_feed_references(response: &Event) -> Vec<DvmFeedRef> {
    parse_feed_references_for_request(response, None)
}

/// Parse ordered `e` and `a` references from a `kind 6300` response, excluding
/// the `kind 5300` job-request `e` tag when falling back to event tags.
pub fn parse_feed_references_for_request(
    response: &Event,
    request_id: Option<EventId>,
) -> Vec<DvmFeedRef> {
    let from_content: Option<Vec<Vec<String>>> = serde_json::from_str(&response.content).ok();
    let mut seen: HashSet<DvmFeedRef> = HashSet::new();
    let mut ordered: Vec<DvmFeedRef> = Vec::new();

    if let Some(content_tags) = from_content {
        for tag in content_tags {
            if tag.len() < 2 {
                continue;
            }
            let parsed = match tag[0].as_str() {
                "e" => EventId::from_hex(&tag[1]).ok().map(DvmFeedRef::Event),
                "a" => Coordinate::parse(&tag[1]).ok().map(DvmFeedRef::Address),
                _ => None,
            };
            if let Some(item) = parsed
                && seen.insert(item.clone())
            {
                ordered.push(item);
                if ordered.len() >= MAX_DVM_FEED_REFS {
                    break;
                }
            }
        }
        return ordered;
    }

    // Tag fallback when `content` is not a JSON array of tags:
    // NIP-90 `kind 6300` results always carry an `["e", "<job-request-id>", ...]`
    // tag referencing the `kind 5300` job request — never ingest that request ID
    // as a recommended feed item.
    let embedded_request_id = extract_embedded_request_id(response);
    let mut skipped_implicit_request_e = false;
    let is_dvm_result = response.kind == Kind::from(KIND_CONTENT_DISCOVERY_RESULT);

    for tag in response.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        let parsed = match slice[0].as_str() {
            "e" => {
                let Some(eid) = EventId::from_hex(&slice[1]).ok() else {
                    continue;
                };
                if request_id == Some(eid) || embedded_request_id == Some(eid) {
                    continue;
                }
                if slice
                    .get(3)
                    .map(|m| m.trim().to_ascii_lowercase())
                    .is_some_and(|m| matches!(m.as_str(), "request" | "job"))
                {
                    continue;
                }
                if is_dvm_result
                    && request_id.is_none()
                    && embedded_request_id.is_none()
                    && !skipped_implicit_request_e
                {
                    skipped_implicit_request_e = true;
                    continue;
                }
                Some(DvmFeedRef::Event(eid))
            }
            "a" => Coordinate::parse(&slice[1]).ok().map(DvmFeedRef::Address),
            _ => None,
        };
        if let Some(item) = parsed
            && seen.insert(item.clone())
        {
            ordered.push(item);
            if ordered.len() >= MAX_DVM_FEED_REFS {
                break;
            }
        }
    }

    ordered
}

/// Hydrate a `kind 6300` response (`e` + `a` references) while **preserving exact DVM rank order**.
async fn parse_feed_response(
    response: &Event,
    request_id: Option<EventId>,
    client: &nostr_sdk::client::Client,
) -> Result<Vec<Event>, String> {
    let refs = parse_feed_references_for_request(response, request_id);
    log::info!("DVM response contains {} ordered references", refs.len());
    if refs.is_empty() {
        return Ok(Vec::new());
    }

    let mut event_ids: Vec<EventId> = Vec::new();
    let mut coordinates: Vec<Coordinate> = Vec::new();
    for r in &refs {
        match r {
            DvmFeedRef::Event(id) => event_ids.push(*id),
            DvmFeedRef::Address(coord) => coordinates.push(coord.clone()),
        }
    }

    let mut filters: Vec<Filter> = Vec::new();
    if !event_ids.is_empty() {
        filters.push(Filter::new().ids(event_ids.clone()).limit(event_ids.len()));
    }
    for coord in coordinates.iter().take(40) {
        filters.push(
            Filter::new()
                .kind(coord.kind)
                .author(coord.public_key)
                .identifier(&coord.identifier)
                .limit(1),
        );
    }

    let fetched = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch feed events: {e}"))?;

    Ok(reassemble_ranked_feed(&refs, fetched))
}

/// Reassemble hydrated events into the exact rank order requested by the DVM.
pub fn reassemble_ranked_feed(refs: &[DvmFeedRef], fetched: Vec<Event>) -> Vec<Event> {
    let mut by_id: HashMap<EventId, Event> = HashMap::new();
    let mut by_coord: HashMap<(Kind, PublicKey, String), Event> = HashMap::new();

    for ev in fetched {
        by_id.entry(ev.id).or_insert_with(|| ev.clone());
        if ev.kind.is_addressable()
            && let Some(d_tag) = ev.tags.identifier()
        {
            let key = (ev.kind, ev.pubkey, d_tag.to_string());
            let replace = by_coord
                .get(&key)
                .is_none_or(|prev| ev.created_at > prev.created_at);
            if replace {
                by_coord.insert(key, ev);
            }
        }
    }

    let mut out: Vec<Event> = Vec::with_capacity(refs.len());
    let mut emitted_ids: HashSet<EventId> = HashSet::new();
    for r in refs {
        let found = match r {
            DvmFeedRef::Event(id) => by_id.get(id),
            DvmFeedRef::Address(coord) => {
                by_coord.get(&(coord.kind, coord.public_key, coord.identifier.clone()))
            }
        };
        if let Some(ev) = found
            && emitted_ids.insert(ev.id)
        {
            out.push(ev.clone());
        }
    }
    out
}

/// Set selected content-feed DVM provider.
pub fn set_selected_provider(pubkey: Option<PublicKey>) {
    *SELECTED_DVM_PROVIDER.write() = pubkey;
}

/// Clear feed state (for refresh or provider switch).
pub fn clear_feed() {
    *DVM_FEED_EVENTS.write() = Vec::new();
    *DVM_FEED_ERROR.write() = None;
    *DVM_FEED_LOADING.write() = false;
    *DVM_FEED_STATUS.write() = DvmJobStatus::Idle;
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::Keys;

    fn sign_event(keys: &Keys, kind: u16, content: &str, tags: Vec<Tag>, ts: u64) -> Event {
        EventBuilder::new(Kind::from(kind), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn dvm_provider_parses_multi_kind_and_rejects_non_nip90() {
        let keys = Keys::generate();
        let ev_feed = sign_event(
            &keys,
            KIND_APP_HANDLER,
            r#"{"name":"Signal Feed","about":"Curated feed","picture":"https://example.com/p.png","amount":"free","personalized":true}"#,
            vec![
                Tag::identifier("signal-feed"),
                Tag::parse(["k", "5300"]).unwrap(),
                Tag::parse(["k", "5050"]).unwrap(),
            ],
            100,
        );
        let parsed = DvmProvider::from_event(&ev_feed).expect("valid DVM");
        assert_eq!(parsed.name, "Signal Feed");
        assert_eq!(parsed.d_tag, "signal-feed");
        assert_eq!(parsed.supported_kinds, vec![5050, 5300]);
        assert!(parsed.personalized);
        assert_eq!(parsed.price_label(), "Free");
        assert!(parsed.supports_category(DvmCategory::Feeds));
        assert!(parsed.supports_category(DvmCategory::TextAndAi));
        assert!(!parsed.supports_category(DvmCategory::Images));

        let non_dvm = sign_event(
            &keys,
            KIND_APP_HANDLER,
            r#"{"name":"Ordinary App"}"#,
            vec![Tag::identifier("app"), Tag::parse(["k", "1"]).unwrap()],
            100,
        );
        assert!(DvmProvider::from_event(&non_dvm).is_none());
    }

    #[test]
    fn dvm_category_classifies_nip90_ranges() {
        assert_eq!(DvmCategory::from_kind(5300), DvmCategory::Feeds);
        assert_eq!(DvmCategory::from_kind(5050), DvmCategory::TextAndAi);
        assert_eq!(DvmCategory::from_kind(5100), DvmCategory::Images);
        assert_eq!(DvmCategory::from_kind(5200), DvmCategory::AudioAndVideo);
        assert_eq!(DvmCategory::from_kind(5302), DvmCategory::Discovery);
        assert_eq!(DvmCategory::from_kind(5905), DvmCategory::Other);
    }

    #[test]
    fn feed_hydration_preserves_exact_dvm_rank_order_for_e_and_a_tags() {
        let author = Keys::generate();
        let dvm = Keys::generate();

        let older_note = sign_event(&author, 1, "Rank 1 older note", vec![], 100);
        let newer_note = sign_event(&author, 1, "Rank 3 newer note", vec![], 999);
        let article = sign_event(
            &author,
            30023,
            "Rank 2 article",
            vec![Tag::identifier("my-essay")],
            500,
        );

        let coord_str = format!("30023:{}:my-essay", author.public_key().to_hex());
        let payload = serde_json::json!([
            ["e", older_note.id.to_hex()],
            ["a", coord_str],
            ["e", newer_note.id.to_hex()],
            ["e", older_note.id.to_hex()],
        ])
        .to_string();

        let response = sign_event(&dvm, KIND_CONTENT_DISCOVERY_RESULT, &payload, vec![], 1000);
        let refs = parse_feed_references(&response);
        assert_eq!(refs.len(), 3);

        // Pass fetched events in scrambled timestamp order to prove DVM rank wins over created_at.
        let ordered = reassemble_ranked_feed(&refs, vec![newer_note.clone(), article.clone(), older_note.clone()]);
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].id, older_note.id);
        assert_eq!(ordered[1].id, article.id);
        assert_eq!(ordered[2].id, newer_note.id);
    }

    fn build_test_bolt11(msats: Option<u64>) -> String {
        use bitcoin::hashes::{Hash as _, sha256::Hash as Sha256};
        use bitcoin::secp256k1::{Message, Secp256k1, SecretKey, ecdsa::RecoverableSignature};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};

        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x33; 32]).unwrap();
        let mut builder = InvoiceBuilder::new(Currency::Bitcoin);
        if let Some(m) = msats {
            builder = builder.amount_milli_satoshis(m);
        }
        builder
            .description("DVM job payment".to_string())
            .payment_hash(Sha256::hash(b"dvm test preimage"))
            .payment_secret(PaymentSecret([0x44; 32]))
            .duration_since_epoch(Duration::from_secs(platform::timestamp::now_secs()))
            .expiry_time(Duration::from_secs(3600))
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    #[test]
    fn parse_job_feedback_handles_payment_required_and_processing() {
        let dvm = Keys::generate();
        let valid_inv = build_test_bolt11(Some(21_000));
        let pay_ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "Please pay 21 sats to continue",
            vec![
                Tag::parse(["status", "payment-required"]).unwrap(),
                Tag::parse(["amount", "21000", &valid_inv]).unwrap(),
            ],
            50,
        );
        assert_eq!(
            parse_job_feedback(&pay_ev),
            Some(DvmJobStatus::PaymentRequired {
                amount_msats: Some(21_000),
                bolt11: Some(valid_inv.clone()),
                message: Some("Please pay 21 sats to continue".to_string()),
            })
        );

        // Invoice exceeding max bid must be rejected
        assert!(matches!(
            parse_job_feedback_with_bid(&pay_ev, Some(10_000)),
            Some(DvmJobStatus::Error(_))
        ));

        // Forged / mismatched tag amount must be rejected
        let mismatch_ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "",
            vec![
                Tag::parse(["status", "payment-required"]).unwrap(),
                Tag::parse(["amount", "1000", &valid_inv]).unwrap(),
            ],
            50,
        );
        assert!(matches!(
            parse_job_feedback(&mismatch_ev),
            Some(DvmJobStatus::Error(_))
        ));

        // Invalid/unparseable bolt11 must be rejected
        let bogus_ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "",
            vec![
                Tag::parse(["status", "payment-required"]).unwrap(),
                Tag::parse(["amount", "21000", "lnbc210n1example"]).unwrap(),
            ],
            50,
        );
        assert!(matches!(
            parse_job_feedback(&bogus_ev),
            Some(DvmJobStatus::Error(_))
        ));

        // Amountless bolt11 must be rejected
        let amountless_inv = build_test_bolt11(None);
        let amountless_ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "",
            vec![
                Tag::parse(["status", "payment-required"]).unwrap(),
                Tag::parse(["amount", "21000", &amountless_inv]).unwrap(),
            ],
            50,
        );
        assert!(matches!(
            parse_job_feedback(&amountless_ev),
            Some(DvmJobStatus::Error(_))
        ));

        let proc_ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "",
            vec![Tag::parse(["status", "processing", "Generating summary..."]).unwrap()],
            51,
        );
        assert_eq!(
            parse_job_feedback(&proc_ev),
            Some(DvmJobStatus::Processing {
                message: Some("Generating summary...".to_string()),
            })
        );
    }

    #[test]
    fn format_msats_and_payment_wait_window_handle_fractional_sats_and_expiry() {
        assert_eq!(format_msats_as_sats(10_000), "10 sats");
        assert_eq!(format_msats_as_sats(10_500), "10.5 sats");
        assert_eq!(format_msats_as_sats(500), "0.5 sats");
        assert_eq!(format_msats_as_sats(1_001), "1.001 sats");

        let now = platform::timestamp::now_secs();
        let inv = build_test_bolt11(Some(10_500));
        // Fractional-sat invoice parses cleanly and reports exact msats.
        let dvm = Keys::generate();
        let ev = sign_event(
            &dvm,
            KIND_JOB_FEEDBACK,
            "",
            vec![
                Tag::parse(["status", "payment-required"]).unwrap(),
                Tag::parse(["amount", "10500", &inv]).unwrap(),
            ],
            55,
        );
        assert_eq!(
            parse_job_feedback(&ev),
            Some(DvmJobStatus::PaymentRequired {
                amount_msats: Some(10_500),
                bolt11: Some(inv.clone()),
                message: None,
            })
        );

        // Payment wait window grants >= 300s (clamped to <= 600s) so paid DVM
        // jobs never time out at the 30s/45s initial request timeout.
        let window = compute_payment_wait_window(Some(&inv), now);
        assert!(window >= Duration::from_secs(DVM_PAYMENT_WAIT_MIN_SECS));
        assert!(window <= Duration::from_secs(DVM_PAYMENT_WAIT_MAX_SECS));
        assert_eq!(
            compute_payment_wait_window(None, now),
            Duration::from_secs(DVM_PAYMENT_WAIT_MIN_SECS)
        );
    }

    #[test]
    fn build_dvm_input_tag_decodes_nevent_and_note_to_hex_with_relay_hint() {
        use nostr::nips::nip19::Nip19Event;
        use nostr::types::RelayUrl;

        let author = Keys::generate();
        let note = sign_event(&author, 1, "hello", vec![], 100);
        let hex = note.id.to_hex();

        let nevent = Nip19Event::new(note.id)
            .relays([RelayUrl::parse("wss://relay.example.com").unwrap()])
            .to_bech32()
            .unwrap();
        let tag_nevent = build_dvm_input_tag(&nevent, "event")
            .unwrap()
            .expect("nevent tag");
        assert_eq!(
            tag_nevent.as_slice(),
            &[
                "i".to_string(),
                hex.clone(),
                "event".to_string(),
                "wss://relay.example.com".to_string(),
            ]
        );

        let prefixed = format!("nostr:{nevent}");
        let tag_prefixed = build_dvm_input_tag(&prefixed, "event")
            .unwrap()
            .expect("nostr:nevent tag");
        assert_eq!(tag_prefixed.as_slice()[1], hex);

        let note1 = note.id.to_bech32().unwrap();
        let tag_note1 = build_dvm_input_tag(&note1, "event")
            .unwrap()
            .expect("note1 tag");
        assert_eq!(
            tag_note1.as_slice(),
            &["i".to_string(), hex.clone(), "event".to_string()]
        );

        let tag_hex = build_dvm_input_tag(&hex, "event").unwrap().expect("hex tag");
        assert_eq!(
            tag_hex.as_slice(),
            &["i".to_string(), hex, "event".to_string()]
        );

        // Reject malformed event IDs instead of leaking raw bech32 / junk.
        assert!(build_dvm_input_tag("nevent1invalid", "event").is_err());
        assert!(build_dvm_input_tag("not-an-event", "event").is_err());

        // Plain text and empty values behave normally.
        assert_eq!(build_dvm_input_tag("   ", "event").unwrap(), None);
        let text_tag = build_dvm_input_tag("summarize this", "text")
            .unwrap()
            .expect("text tag");
        assert_eq!(
            text_tag.as_slice(),
            &["i".to_string(), "summarize this".to_string(), "text".to_string()]
        );
    }

    #[test]
    fn kind_6300_tag_fallback_excludes_job_request_e_tag() {
        let user = Keys::generate();
        let dvm = Keys::generate();
        let job_req = sign_event(&user, KIND_CONTENT_DISCOVERY, "", vec![], 90);
        let real_note = sign_event(&user, 1, "Recommended note", vec![], 95);

        // 1. Excluded via explicit request_id parameter.
        let result_with_known_req = sign_event(
            &dvm,
            KIND_CONTENT_DISCOVERY_RESULT,
            "",
            vec![
                Tag::event(job_req.id),
                Tag::event(real_note.id),
                Tag::public_key(user.public_key()),
            ],
            100,
        );
        let refs = parse_feed_references_for_request(&result_with_known_req, Some(job_req.id));
        assert_eq!(refs, vec![DvmFeedRef::Event(real_note.id)]);

        // 2. Excluded via embedded `["request", "<json>"]` tag even when request_id is None.
        let req_json = serde_json::json!({ "id": job_req.id.to_hex(), "kind": 5300 }).to_string();
        let result_with_request_tag = sign_event(
            &dvm,
            KIND_CONTENT_DISCOVERY_RESULT,
            "",
            vec![
                Tag::custom("request", [req_json]),
                Tag::event(real_note.id),
                Tag::event(job_req.id),
            ],
            101,
        );
        let refs2 = parse_feed_references(&result_with_request_tag);
        assert_eq!(refs2, vec![DvmFeedRef::Event(real_note.id)]);

        // 3. Excluded via implicit NIP-90 first-`e` request tag when public result lacks `request` tag.
        let refs3 = parse_feed_references(&result_with_known_req);
        assert_eq!(refs3, vec![DvmFeedRef::Event(real_note.id)]);
    }
}
