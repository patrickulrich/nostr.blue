//! Video & Verts session state, broken-video registry, watch-position LRU,
//! dual-pointer (`#e` + `#a`) interaction hydration, and NIP-51 Kind 30005
//! video curation sets.

use nostrblue_protocol::CompactSortExt;
use crate::platform::storage;
use crate::platform::timestamp::now_secs;
use crate::lifecycle::engagement_port;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{auth_store, nostr_client};
use crate::utils::list_encryption;
use crate::utils::video_kinds::{dedupe_video_events, KIND_VIDEO_CURATION_SET};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::{Event, EventId, Kind, Tag};
use nostr::filter::Filter;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::ToBech32;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const BROKEN_VIDEO_CAP: usize = 512;
const BROKEN_VIDEO_TTL_SECS: u64 = 7 * 24 * 3600;
const WATCH_POSITION_CAP: usize = 100;
const BROKEN_STORAGE_PREFIX: &str = "nostr_blue_broken_videos_v1/";
const WATCH_POS_STORAGE_PREFIX: &str = "nostr_blue_video_watch_pos_v1/";

/// Source driving a `/videos/verts` or contextual vertical-player session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VertsSessionSource {
    Following,
    Discover,
    PeopleList {
        id: String,
        name: String,
        authors: Vec<String>,
    },
    VideoList {
        naddr: String,
        title: String,
        coords: Vec<String>,
        event_ids: Vec<String>,
    },
    Relay {
        url: String,
        label: String,
    },
    Hashtag {
        tag: String,
    },
    Hashtags {
        label: String,
        tags: Vec<String>,
    },
    Author {
        pubkey: String,
        display_name: String,
    },
    HubShelf {
        label: String,
        wot_only: bool,
    },
    SingleVideo {
        anchor_id: String,
    },
}

impl VertsSessionSource {
    pub fn display_label(&self) -> String {
        match self {
            Self::Following => "Following".to_string(),
            Self::Discover => "Discover".to_string(),
            Self::PeopleList { name, .. } => name.clone(),
            Self::VideoList { title, .. } => title.clone(),
            Self::Relay { label, .. } => label.clone(),
            Self::Hashtag { tag } => format!("#{tag}"),
            Self::Hashtags { label, .. } => label.clone(),
            Self::Author { display_name, .. } => display_name.clone(),
            Self::HubShelf { label, .. } => label.clone(),
            Self::SingleVideo { .. } => "Short".to_string(),
        }
    }
}

/// 0ms playlist handoff seeded by `/videos` Shorts strip, `/profile` Verts tab,
/// `#hashtag` strips, or `Kind 30005` Video Lists before routing to `/videos/verts`.
#[derive(Clone, Debug, PartialEq)]
pub struct VertsPlaylistHandoff {
    pub source: VertsSessionSource,
    pub events: Vec<Event>,
    pub initial_index: usize,
    pub has_more: bool,
    pub oldest_timestamp: Option<u64>,
    pub back_route: Option<NavigationTarget>,
}

/// Persisted watch-progress record for resuming long-form videos and drawing
/// thumbnail progress bars on cards.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatchProgress {
    pub position_secs: f64,
    pub duration_secs: f64,
    pub updated_at_secs: u64,
}

/// Active 0ms playlist handoff consumed by `/videos/verts` on mount.
pub static VERTS_PLAYLIST_HANDOFF: GlobalSignal<Option<VertsPlaylistHandoff>> =
    Signal::global(|| None);

/// Open-feed Web-of-Trust filter toggle shared across `/videos`, `/videos/verts`,
/// and `/videos/live` (cleared on logout).
pub static VIDEO_OPEN_FEED_WOT_ONLY: GlobalSignal<bool> = Signal::global(|| false);

/// O(1) reactive registry of video events whose media failed every playback
/// candidate (`event_id_or_coord -> marked_at_secs`, 7-day TTL).
pub static BROKEN_VIDEO_REGISTRY: GlobalEntityStore<String, u64> =
    Global::new(|| EntityMap::new(BROKEN_VIDEO_CAP));

static VIDEO_WATCH_POSITIONS: LazyLock<Mutex<LruCache<String, WatchProgress>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(WATCH_POSITION_CAP).expect("non-zero cap"),
        ))
    });

static BROKEN_HYDRATED_FOR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
static WATCH_HYDRATED_FOR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

fn active_storage_scope() -> String {
    if dioxus::core::Runtime::try_current().is_none() {
        return "guest".to_string();
    }
    auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "guest".to_string())
}

/// Stable identifier for tracking watch position / broken media across revisions.
pub fn video_identity_key(event: &Event) -> String {
    if let Some(coord) = event.coordinate() {
        format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        )
    } else {
        event.id.to_hex()
    }
}

static VIDEO_RESET_HOOK_REGISTERED: std::sync::Once = std::sync::Once::new();

/// Ensure `video_store` + `live_store` logout reset hooks are registered
/// whenever any video state is mutated outside `video_live_split` (`P1-14`).
pub(crate) fn ensure_video_live_reset_hook_registered() {
    VIDEO_RESET_HOOK_REGISTERED.call_once(|| {
        nostrblue_core::lifecycle::register_vertical_signal_reset_hook(|| {
            crate::stores::live_store::reset_account_state();
            reset_account_state();
        });
    });
}

/// Seed a 0ms playlist handoff before navigating to `crate::route_paths::videos_verts()`.
pub fn set_verts_playlist_handoff(handoff: VertsPlaylistHandoff) {
    ensure_video_live_reset_hook_registered();
    *VERTS_PLAYLIST_HANDOFF.write() = Some(handoff);
}

/// Take and clear the pending playlist handoff (called by `/videos/verts` on mount).
pub fn take_verts_playlist_handoff() -> Option<VertsPlaylistHandoff> {
    VERTS_PLAYLIST_HANDOFF.write().take()
}

/// Clear all account-scoped in-memory video state on logout.
pub fn reset_account_state() {
    *VERTS_PLAYLIST_HANDOFF.write() = None;
    *VIDEO_OPEN_FEED_WOT_ONLY.write() = false;
    BROKEN_VIDEO_REGISTRY.resolve().clear_entries();
    VIDEO_WATCH_POSITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *BROKEN_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *WATCH_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// Delete per-pubkey local storage caches for broken videos and watch positions.
pub fn delete_per_pubkey_storage(pubkey: &str) {
    let scope = pubkey.trim().to_ascii_lowercase();
    if scope.is_empty() {
        return;
    }
    let _ = storage::delete(&format!("{BROKEN_STORAGE_PREFIX}{scope}"));
    let _ = storage::delete(&format!("{WATCH_POS_STORAGE_PREFIX}{scope}"));
}

/// Lazily hydrate broken-video entries from storage for the active account.
pub fn ensure_broken_videos_hydrated() {
    let scope = active_storage_scope();
    {
        let mut hydrated = BROKEN_HYDRATED_FOR
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hydrated.as_deref() == Some(scope.as_str()) {
            return;
        }
        *hydrated = Some(scope.clone());
    }
    let key = format!("{BROKEN_STORAGE_PREFIX}{scope}");
    if let Ok(saved) = storage::get::<HashMap<String, u64>>(&key) {
        let now = now_secs();
        let store = BROKEN_VIDEO_REGISTRY.resolve();
        for (id, marked_at) in saved {
            if now.saturating_sub(marked_at) <= BROKEN_VIDEO_TTL_SECS {
                store.insert_entry(id, marked_at);
            }
        }
    }
}

/// Non-reactive check for whether a video event is marked broken (safe inside feed loaders).
pub fn is_video_broken_peek(event: &Event) -> bool {
    ensure_broken_videos_hydrated();
    let now = now_secs();
    let store = BROKEN_VIDEO_REGISTRY.resolve();
    let check = |k: String| {
        store
            .peek_entry(&k)
            .is_some_and(|ts| now.saturating_sub(ts) <= BROKEN_VIDEO_TTL_SECS)
    };
    check(video_identity_key(event)) || check(event.id.to_hex())
}

/// Mark a video key broken after exhausting all playback candidates.
pub fn mark_video_broken(video_key: &str) {
    let trimmed = video_key.trim();
    if trimmed.is_empty() {
        return;
    }
    let now = now_secs();
    BROKEN_VIDEO_REGISTRY
        .resolve()
        .insert_entry(trimmed.to_string(), now);
    persist_broken_videos();
}

/// Remove a video from the broken registry (e.g. when a manual retry succeeds).
pub fn unmark_video_broken(video_key: &str) {
    let trimmed = video_key.trim();
    if trimmed.is_empty() {
        return;
    }
    BROKEN_VIDEO_REGISTRY
        .resolve()
        .remove_entry(&trimmed.to_string());
    persist_broken_videos();
}

fn persist_broken_videos() {
    let scope = active_storage_scope();
    let key = format!("{BROKEN_STORAGE_PREFIX}{scope}");
    let now = now_secs();
    let entries: HashMap<String, u64> = BROKEN_VIDEO_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_iter()
        .filter(|(_, ts)| now.saturating_sub(*ts) <= BROKEN_VIDEO_TTL_SECS)
        .collect();
    let _ = storage::set(&key, &entries);
}

fn ensure_watch_positions_hydrated() {
    let scope = active_storage_scope();
    {
        let mut hydrated = WATCH_HYDRATED_FOR
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hydrated.as_deref() == Some(scope.as_str()) {
            return;
        }
        *hydrated = Some(scope.clone());
    }
    let key = format!("{WATCH_POS_STORAGE_PREFIX}{scope}");
    if let Ok(saved) = storage::get::<Vec<(String, WatchProgress)>>(&key) {
        let mut cache = VIDEO_WATCH_POSITIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (id, progress) in saved {
            cache.put(id, progress);
        }
    }
}

/// Record playback progress for a video (debounced persistence handled by caller).
pub fn save_watch_position(video_key: &str, position_secs: f64, duration_secs: f64) {
    ensure_video_live_reset_hook_registered();
    let trimmed = video_key.trim();
    if trimmed.is_empty() || !position_secs.is_finite() || !duration_secs.is_finite() {
        return;
    }
    if position_secs < 0.0 || duration_secs <= 0.0 {
        return;
    }
    ensure_watch_positions_hydrated();
    let entry = WatchProgress {
        position_secs,
        duration_secs,
        updated_at_secs: now_secs(),
    };
    let snapshot: Vec<(String, WatchProgress)> = {
        let mut cache = VIDEO_WATCH_POSITIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.put(trimmed.to_string(), entry);
        cache.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let scope = active_storage_scope();
    let key = format!("{WATCH_POS_STORAGE_PREFIX}{scope}");
    let _ = storage::set(&key, &snapshot);
}

/// Look up cached watch progress for a video key.
pub fn get_watch_position(video_key: &str) -> Option<WatchProgress> {
    ensure_watch_positions_hydrated();
    let mut cache = VIDEO_WATCH_POSITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.get(video_key).cloned()
}

/// Return a resume seek timestamp when the viewer has watched `>= 5s` and `< 95%`.
pub fn resume_position_secs(video_key: &str) -> Option<f64> {
    let p = get_watch_position(video_key)?;
    if p.duration_secs <= 15.0 {
        return None;
    }
    let frac = p.position_secs / p.duration_secs;
    if p.position_secs >= 5.0 && frac < 0.95 {
        Some(p.position_secs)
    } else {
        None
    }
}

/// Return watched progress fraction (`0.0..=1.0`) for thumbnail progress bars.
pub fn watch_fraction(video_key: &str) -> Option<f32> {
    let p = get_watch_position(video_key)?;
    if p.duration_secs <= 0.0 || p.position_secs < 2.0 {
        return None;
    }
    Some((p.position_secs / p.duration_secs).clamp(0.0, 1.0) as f32)
}

/// Aggregated interaction state for a single video (dual-pointer `#e` + `#a`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoInteractionSummary {
    pub likes: usize,
    pub reposts: usize,
    pub comments: usize,
    pub zaps: usize,
    pub zap_sats: u64,
    pub user_liked: bool,
    pub user_reposted: bool,
    pub user_repost_id: Option<String>,
    pub user_zapped: bool,
}

/// Fetch reactions, reposts (`Kind 6`/`16`), comments (`Kind 1111`/`1`), and
/// cryptographically verified NIP-57 zaps targeting BOTH `#e` and (for
/// addressable videos `34235`/`34236`) `#a`, deduplicated by event ID.
pub async fn fetch_video_interaction_summary(event: &Event) -> VideoInteractionSummary {
    let kinds = [
        Kind::Reaction,
        Kind::Repost,
        Kind::GenericRepost,
        Kind::Comment,
        Kind::TextNote,
        Kind::ZapReceipt,
    ];
    let coord_str = event.coordinate().map(|c| {
        format!(
            "{}:{}:{}",
            c.kind.as_u16(),
            c.public_key.to_hex(),
            c.identifier
        )
    });
    let mut filters = vec![Filter::new().kinds(kinds).event(event.id).limit(400)];
    if let Some(ref coord) = coord_str {
        filters.push(
            Filter::new()
                .kinds(kinds)
                .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_A, coord.clone())
                .limit(400),
        );
    }

    let mut collected: Vec<Event> = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        for f in &filters {
            if let Ok(db_evs) = client.database().query(f.clone()).await {
                collected.extend(db_evs);
            }
        }
    }
    if let Ok(net_evs) = nostr_client::fetch(filters, nostr_client::FetchProfile::Ui).await {
        collected.extend(net_evs);
    }

    let mut seen: HashSet<EventId> = HashSet::new();
    let current_pk = auth_store::get_pubkey().and_then(|s| nostr::key::PublicKey::parse(&s).ok());
    let allowed_recipients = engagement_port()
        .map(|p| p.allowed_zap_recipients(event))
        .unwrap_or_else(|| vec![event.pubkey]);

    let mut summary = VideoInteractionSummary::default();
    let mut likers: HashSet<nostr::key::PublicKey> = HashSet::new();
    let mut reposters: HashSet<nostr::key::PublicKey> = HashSet::new();

    for ev in collected {
        if ev.id == event.id || !seen.insert(ev.id) {
            continue;
        }
        match ev.kind {
            Kind::Reaction => {
                if ev.content.trim() == "-" {
                    continue;
                }
                if likers.insert(ev.pubkey) {
                    summary.likes += 1;
                }
                if current_pk.is_some_and(|me| me == ev.pubkey) {
                    summary.user_liked = true;
                }
            }
            Kind::Repost | Kind::GenericRepost => {
                if reposters.insert(ev.pubkey) {
                    summary.reposts += 1;
                }
                if current_pk.is_some_and(|me| me == ev.pubkey) {
                    summary.user_reposted = true;
                    summary.user_repost_id = Some(ev.id.to_hex());
                }
            }
            Kind::Comment | Kind::TextNote => {
                summary.comments += 1;
            }
            Kind::ZapReceipt => {
                let verified = engagement_port().and_then(|p| {
                    p.verified_zap_for_recipients(&ev, Some(&event.id), &allowed_recipients)
                        .or_else(|| {
                            coord_str.as_deref().and_then(|c| {
                                p.verified_zap_for_coordinate_recipients(
                                    &ev,
                                    Some(c),
                                    Some(&allowed_recipients),
                                )
                                .map(|(z, _)| z)
                            })
                        })
                });
                if let Some(zap) = verified {
                    summary.zaps += 1;
                    summary.zap_sats = summary.zap_sats.saturating_add(zap.amount_sats);
                    if current_pk.is_some_and(|me| zap.sender == Some(me)) {
                        summary.user_zapped = true;
                    }
                }
            }
            _ => {}
        }
    }

    summary
}

/// Parsed NIP-51 Kind 30005 video curation set.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoCurationSet {
    pub event: Event,
    pub naddr: String,
    pub identifier: String,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub video_coords: Vec<String>,
    pub video_event_ids: Vec<String>,
    pub has_private_items: bool,
}

impl VideoCurationSet {
    pub fn total_items(&self) -> usize {
        self.video_coords.len() + self.video_event_ids.len()
    }
}

/// Parse a NIP-51 Kind 30005 video curation set event + optional decrypted private tags.
pub fn parse_video_curation_set(event: &Event, private_tags: &[Tag]) -> VideoCurationSet {
    let identifier = event.tags.identifier().unwrap_or_default().to_string();
    let title = event
        .tags
        .iter()
        .find(|t| matches!(t.as_slice().first().map(String::as_str), Some("title" | "name")))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if identifier.is_empty() {
                "Untitled Video List".to_string()
            } else {
                identifier.clone()
            }
        });
    let description = crate::utils::event::tag_value(event, "description")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let image = crate::utils::event::tag_value(event, "image")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let naddr = Coordinate::new(Kind::from(KIND_VIDEO_CURATION_SET), event.pubkey)
        .identifier(identifier.clone())
        .to_bech32()
        .unwrap_or_else(|_| event.id.to_hex());

    let mut video_coords = Vec::new();
    let mut seen_coords = HashSet::new();
    let mut video_event_ids = Vec::new();
    let mut seen_ids = HashSet::new();

    for tag in event.tags.iter().chain(private_tags.iter()) {
        let s = tag.as_slice();
        match s.first().map(String::as_str) {
            Some("a") => {
                if let Some(val) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
                    && seen_coords.insert(val.to_string())
                {
                    video_coords.push(val.to_string());
                }
            }
            Some("e") => {
                if let Some(val) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
                    && seen_ids.insert(val.to_string())
                {
                    video_event_ids.push(val.to_string());
                }
            }
            _ => {}
        }
    }

    VideoCurationSet {
        event: event.clone(),
        naddr,
        identifier,
        title,
        description,
        image,
        video_coords,
        video_event_ids,
        has_private_items: !event.content.is_empty(),
    }
}

/// Fetch the signed-in user's NIP-51 Kind 30005 video lists (decrypting own private tags).
pub async fn fetch_user_video_lists() -> Vec<VideoCurationSet> {
    let Ok(pubkey) = nostr_client::get_cached_pubkey() else {
        return Vec::new();
    };
    let filter = Filter::new()
        .kind(Kind::from(KIND_VIDEO_CURATION_SET))
        .author(pubkey)
        .limit(50);

    let mut events = Vec::new();
    if let Some(client) = nostr_client::get_client()
        && let Ok(db_evs) = client.database().query(filter.clone()).await
    {
        events.extend(db_evs);
    }
    if let Ok(net_evs) = nostr_client::fetch(filter, nostr_client::FetchProfile::Ui).await {
        events.extend(net_evs);
    }

    // Keep newest revision per d-tag.
    let mut by_d: HashMap<String, Event> = HashMap::new();
    for ev in events {
        let d = ev.tags.identifier().unwrap_or_default().to_string();
        match by_d.get(&d) {
            Some(prev) if prev.created_at >= ev.created_at => {}
            _ => {
                by_d.insert(d, ev);
            }
        }
    }

    let mut sets = Vec::with_capacity(by_d.len());
    for ev in by_d.into_values() {
        let private_tags = list_encryption::decrypt_private_tags(&ev)
            .await
            .unwrap_or_default();
        sets.push(parse_video_curation_set(&ev, &private_tags));
    }
    sets.sort_compact_by_key(|a| a.title.to_lowercase());
    sets
}

/// Non-reactive O(1) check against `MUTE_LIST_CACHE` for whether a video event's
/// author is blocked or the event itself is muted.
pub fn is_event_muted_or_blocked_peek(event: &Event) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let pk_hex = event.pubkey.to_hex();
    let id_hex = event.id.to_hex();
    nostr_client::MUTE_LIST_CACHE
        .peek()
        .as_ref()
        .is_some_and(|list| {
            nostr_client::is_user_blocked_cached(&pk_hex, &list.blocked_users).unwrap_or(false)
                || nostr_client::is_post_muted_cached(&id_hex, &list.muted_posts).unwrap_or(false)
        })
}

/// Reactive check against `MUTE_LIST_CACHE` for whether an author pubkey is blocked.
pub fn is_author_blocked_tracked(pubkey_hex: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    nostr_client::MUTE_LIST_CACHE
        .read()
        .as_ref()
        .is_some_and(|list| {
            nostr_client::is_user_blocked_cached(pubkey_hex, &list.blocked_users).unwrap_or(false)
        })
}

/// Resolve video events referenced by coordinate (`a`) and event-id (`e`) lists,
/// preserving reference order and falling back to the video specialty relay.
pub async fn fetch_video_refs_events(
    video_coords: &[String],
    video_event_ids: &[String],
) -> Vec<Event> {
    let mut filters: Vec<Filter> = Vec::new();
    let mut parsed_ids: Vec<EventId> = Vec::new();
    for raw_id in video_event_ids {
        if let Ok(eid) = EventId::from_hex(raw_id) {
            parsed_ids.push(eid);
        }
    }
    if !parsed_ids.is_empty() {
        filters.push(Filter::new().ids(parsed_ids.clone()).limit(parsed_ids.len()));
    }

    // Group addressable coordinates by (kind, author) for compact REQs.
    let mut coord_groups: HashMap<(u16, nostr::key::PublicKey), Vec<String>> = HashMap::new();
    for raw_coord in video_coords {
        if let Ok(coord) = Coordinate::parse(raw_coord) {
            coord_groups
                .entry((coord.kind.as_u16(), coord.public_key))
                .or_default()
                .push(coord.identifier);
        }
    }
    for ((kind, author), ids) in coord_groups {
        filters.push(
            Filter::new()
                .kind(Kind::from(kind))
                .author(author)
                .identifiers(ids.clone())
                .limit(ids.len() * 2),
        );
    }

    if filters.is_empty() {
        return Vec::new();
    }

    let mut fetched: Vec<Event> = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        for f in &filters {
            if let Ok(db_evs) = client.database().query(f.clone()).await {
                fetched.extend(db_evs);
            }
        }
        if let Ok(net_evs) =
            nostr_client::fetch(filters.clone(), nostr_client::FetchProfile::Std).await
        {
            fetched.extend(net_evs);
        }
        if let Some(video_url) =
            crate::stores::relay::ensure_video_relay_url(&client, Duration::from_secs(3)).await
        {
            for f in filters {
                if let Ok(extra) = crate::stores::relay::fetch_events_from_relays(
                    &client,
                    f,
                    vec![video_url.clone()],
                    Duration::from_secs(4),
                )
                .await
                {
                    fetched.extend(extra);
                }
            }
        }
    }

    let deduped = dedupe_video_events(fetched);
    let mut by_coord: HashMap<String, Event> = HashMap::new();
    let mut by_id: HashMap<String, Event> = HashMap::new();
    for ev in &deduped {
        by_id.insert(ev.id.to_hex(), ev.clone());
        if let Some(c) = ev.coordinate() {
            by_coord.insert(
                format!("{}:{}:{}", c.kind.as_u16(), c.public_key.to_hex(), c.identifier),
                ev.clone(),
            );
        }
    }

    let mut ordered = Vec::new();
    let mut emitted = HashSet::new();
    for c in video_coords {
        if let Some(ev) = by_coord.get(c)
            && emitted.insert(ev.id)
        {
            ordered.push(ev.clone());
        }
    }
    for id in video_event_ids {
        if let Some(ev) = by_id.get(id)
            && emitted.insert(ev.id)
        {
            ordered.push(ev.clone());
        }
    }
    ordered
}

/// Resolve the video events referenced by a [`VideoCurationSet`] (preserving list order).
pub async fn fetch_video_curation_set_events(set: &VideoCurationSet) -> Vec<Event> {
    fetch_video_refs_events(&set.video_coords, &set.video_event_ids).await
}

/// Add a video event to an existing user-authored Kind 30005 list.
pub async fn add_video_to_curation_set(
    list_event: &Event,
    video_event: &Event,
) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to save videos to a list.".to_string());
    }
    let mut tags: Vec<Tag> = crate::utils::nips::nip89::strip_client_tags(
        list_event.tags.clone().into_iter().collect(),
    );
    let new_tag = if let Some(coord) = video_event.coordinate() {
        let coord_str = format!(
            "{}:{}:{}",
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier
        );
        if tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("a") && t.content() == Some(coord_str.as_str()))
        {
            return Ok(());
        }
        Tag::parse(["a", &coord_str]).map_err(|e| format!("Invalid a-tag: {e}"))?
    } else {
        let id_hex = video_event.id.to_hex();
        if tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("e") && t.content() == Some(id_hex.as_str()))
        {
            return Ok(());
        }
        Tag::event(video_event.id)
    };
    tags.push(new_tag);
    let builder =
        nostr::event::EventBuilder::new(Kind::from(KIND_VIDEO_CURATION_SET), list_event.content.clone())
            .tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("video_list".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to update video list: {e}"))?;
    Ok(())
}

/// Create a new NIP-51 Kind 30005 video curation set, optionally seeded with an initial video.
pub async fn create_video_curation_set(
    title: String,
    description: Option<String>,
    initial_video: Option<&Event>,
) -> Result<Event, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to create a video list.".to_string());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("List name cannot be empty.".to_string());
    }
    let d_tag = format!("videos-{}", uuid::Uuid::new_v4());
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![title.to_string()]),
        Tag::custom("alt", vec![format!("Video list: {title}")]),
    ];
    if let Some(desc) = description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()) {
        tags.push(Tag::custom("description", vec![desc]));
    }
    if let Some(video) = initial_video {
        if let Some(coord) = video.coordinate() {
            let coord_str = format!(
                "{}:{}:{}",
                coord.kind.as_u16(),
                coord.public_key.to_hex(),
                coord.identifier
            );
            tags.push(Tag::parse(["a", &coord_str]).map_err(|e| format!("Invalid a-tag: {e}"))?);
        } else {
            tags.push(Tag::event(video.id));
        }
    }
    let builder =
        nostr::event::EventBuilder::new(Kind::from(KIND_VIDEO_CURATION_SET), "").tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("video_list".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to create video list: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_position_resume_thresholds_work() {
        // Short clip (< 15s) does not resume.
        save_watch_position("short-clip", 7.0, 10.0);
        assert_eq!(resume_position_secs("short-clip"), None);

        // Long clip at 3s (< 5s) does not resume.
        save_watch_position("long-clip", 3.0, 120.0);
        assert_eq!(resume_position_secs("long-clip"), None);

        // Long clip at 40s resumes.
        save_watch_position("long-clip", 40.0, 120.0);
        assert_eq!(resume_position_secs("long-clip"), Some(40.0));
        let frac = watch_fraction("long-clip").expect("fraction");
        assert!((frac - (40.0 / 120.0)).abs() < 0.01);

        // Near-finished (>= 95%) does not resume.
        save_watch_position("long-clip", 116.0, 120.0);
        assert_eq!(resume_position_secs("long-clip"), None);
    }
}
