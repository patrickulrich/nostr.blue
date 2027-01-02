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
const DERIVATIVE_FAIL_CAP: usize = 256;
const DERIVATIVE_FAIL_TTL_SECS: u64 = 90;
const SEEN_VERTS_CAP: usize = 2_000;
const SEEN_VERTS_TTL_SECS: u64 = 30 * 24 * 3600;
const RESUME_WINDOW_MAX_IDS: usize = 25;
const RESUME_WINDOW_TTL_SECS: u64 = 24 * 3600;
const WATCH_POSITION_CAP: usize = 100;
const BROKEN_STORAGE_PREFIX: &str = "nostr_blue_broken_videos_v1/";
const WATCH_POS_STORAGE_PREFIX: &str = "nostr_blue_video_watch_pos_v1/";
const SEEN_VERTS_STORAGE_PREFIX: &str = "nostr_blue_verts_seen_v1/";
const RESUME_VERTS_STORAGE_PREFIX: &str = "nostr_blue_verts_resume_v1/";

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
    AudioRef {
        event_id: String,
        label: String,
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
            Self::AudioRef { label, .. } => format!("♪ {label}"),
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

/// A vertical video entry in `/videos/verts`, optionally annotated with a
/// NIP-18 `kind 16` generic repost wrapper so the stage can display a subtle
/// `"Reposted by"` attribution pill while keeping feed deduplication keyed on
/// the underlying video event.
#[derive(Clone, Debug, PartialEq)]
pub struct VertsFeedItem {
    pub event: Event,
    pub reposter_pubkey: Option<nostr::key::PublicKey>,
    pub reposted_at: Option<u64>,
}

impl VertsFeedItem {
    pub fn original(event: Event) -> Self {
        Self {
            event,
            reposter_pubkey: None,
            reposted_at: None,
        }
    }

    pub fn repost(
        event: Event,
        reposter_pubkey: nostr::key::PublicKey,
        reposted_at: u64,
    ) -> Self {
        Self {
            event,
            reposter_pubkey: Some(reposter_pubkey),
            reposted_at: Some(reposted_at),
        }
    }

    pub fn sort_timestamp(&self) -> u64 {
        self.reposted_at
            .unwrap_or_else(|| self.event.created_at.as_secs())
    }
}

/// Prefix-preserving cache-to-network splice for `/videos/verts`.
///
/// Retains `existing[..=(current_idx + 1).min(existing.len() - 1)]` untouched so
/// active playback and the warmed next slot are never yanked away when fresh
/// network events arrive, deduplicates `fresh` against that prefix by
/// [`video_identity_key`] (and event ID), and appends the remaining fresh tail
/// right after `current_idx + 1`.
pub fn splice_fresh_verts(
    existing: &[VertsFeedItem],
    fresh: Vec<VertsFeedItem>,
    current_idx: usize,
) -> Vec<VertsFeedItem> {
    if existing.is_empty() {
        return fresh;
    }
    let keep_end = (current_idx.saturating_add(2)).min(existing.len());
    let mut out: Vec<VertsFeedItem> = Vec::with_capacity(keep_end + fresh.len());
    let mut seen_keys: HashMap<String, usize> = HashMap::with_capacity(keep_end + fresh.len());
    let mut seen_ids: HashMap<EventId, usize> = HashMap::with_capacity(keep_end + fresh.len());

    for item in &existing[..keep_end] {
        let pos = out.len();
        seen_keys.insert(video_identity_key(&item.event), pos);
        seen_ids.insert(item.event.id, pos);
        out.push(item.clone());
    }
    for item in fresh {
        let key = video_identity_key(&item.event);
        if let Some(&pos) = seen_ids.get(&item.event.id).or_else(|| seen_keys.get(&key)) {
            // Preserve active/next slot positions while hydrating repost attribution
            // onto cache- or resume-seeded items when fresh network data arrives.
            if out[pos].reposter_pubkey.is_none() && item.reposter_pubkey.is_some() {
                out[pos].reposter_pubkey = item.reposter_pubkey;
                out[pos].reposted_at = item.reposted_at;
            }
            continue;
        }
        let pos = out.len();
        seen_keys.insert(key, pos);
        seen_ids.insert(item.event.id, pos);
        out.push(item);
    }
    out
}

/// Active 0ms playlist handoff consumed by `/videos/verts` on mount.
pub static VERTS_PLAYLIST_HANDOFF: GlobalSignal<Option<VertsPlaylistHandoff>> =
    Signal::global(|| None);

/// One-shot handoff for editing an existing addressable short (`kind 34236`)
/// inside `VideoComposerForm` while preserving its original `d`-tag.
pub static VERTS_EDIT_DRAFT_HANDOFF: GlobalSignal<Option<Event>> = Signal::global(|| None);

/// Open-feed Web-of-Trust filter toggle shared across `/videos`, `/videos/verts`,
/// and `/videos/live` (cleared on logout).
pub static VIDEO_OPEN_FEED_WOT_ONLY: GlobalSignal<bool> = Signal::global(|| false);

/// O(1) reactive registry of video events whose media failed every playback
/// candidate with a confirmed HTTP 404/410 (`event_id_or_coord -> marked_at_secs`, 7-day TTL).
pub static BROKEN_VIDEO_REGISTRY: GlobalEntityStore<String, u64> =
    Global::new(|| EntityMap::new(BROKEN_VIDEO_CAP));

static DERIVATIVE_FAILURE_CACHE: LazyLock<Mutex<LruCache<String, u64>>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(DERIVATIVE_FAIL_CAP).expect("non-zero cap"),
    ))
});

static SEEN_VERTS: LazyLock<Mutex<LruCache<String, u64>>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(SEEN_VERTS_CAP).expect("non-zero cap"),
    ))
});

static VIDEO_WATCH_POSITIONS: LazyLock<Mutex<LruCache<String, WatchProgress>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(WATCH_POSITION_CAP).expect("non-zero cap"),
        ))
    });

static BROKEN_HYDRATED_FOR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
static WATCH_HYDRATED_FOR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
static SEEN_HYDRATED_FOR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
static TEST_STORAGE_SCOPE_OVERRIDE: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

fn active_storage_scope() -> String {
    #[cfg(test)]
    if let Some(override_scope) = TEST_STORAGE_SCOPE_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return override_scope;
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return "guest".to_string();
    }
    auth_store::AUTH_STATE
        .peek()
        .pubkey
        .as_deref()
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

/// Seed an existing addressable short (`kind 34236`) to edit inside `VideoComposerForm`.
pub fn set_verts_edit_draft(event: Event) {
    ensure_video_live_reset_hook_registered();
    *VERTS_EDIT_DRAFT_HANDOFF.write() = Some(event);
}

/// Take and clear the pending addressable short edit draft.
pub fn take_verts_edit_draft() -> Option<Event> {
    VERTS_EDIT_DRAFT_HANDOFF.write().take()
}

/// Clear all account-scoped in-memory video state on logout.
pub fn reset_account_state() {
    *VERTS_PLAYLIST_HANDOFF.write() = None;
    *VERTS_EDIT_DRAFT_HANDOFF.write() = None;
    *VIDEO_OPEN_FEED_WOT_ONLY.write() = false;
    BROKEN_VIDEO_REGISTRY.resolve().clear_entries();
    DERIVATIVE_FAILURE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    SEEN_VERTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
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
    *SEEN_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    crate::stores::verts_prefetch::clear_prefetch_cache();
}

/// Delete per-pubkey local storage caches for broken videos, watch positions,
/// seen shorts, and cross-session resume pointers.
pub fn delete_per_pubkey_storage(pubkey: &str) {
    let scope = pubkey.trim().to_ascii_lowercase();
    if scope.is_empty() {
        return;
    }
    let _ = storage::delete(&format!("{BROKEN_STORAGE_PREFIX}{scope}"));
    let _ = storage::delete(&format!("{WATCH_POS_STORAGE_PREFIX}{scope}"));
    let _ = storage::delete(&format!("{SEEN_VERTS_STORAGE_PREFIX}{scope}"));
    let _ = storage::delete(&format!("{RESUME_VERTS_STORAGE_PREFIX}{scope}"));
}

/// Record a transient derivative URL failure (`404`/`422`/`202`) for 90 seconds
/// so fallback/raw candidates are preferred without blacklisting the video.
pub fn mark_derivative_failed(url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    DERIVATIVE_FAILURE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(trimmed.to_string(), now_secs());
}

/// Whether `url` failed as a transcoded derivative within the last 90 seconds.
pub fn is_derivative_recently_failed(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let now = now_secs();
    let mut cache = DERIVATIVE_FAILURE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match cache.get(trimmed).copied() {
        Some(ts) if now.saturating_sub(ts) < DERIVATIVE_FAIL_TTL_SECS => true,
        Some(_) => {
            cache.pop(trimmed);
            false
        }
        None => false,
    }
}

fn ensure_seen_verts_hydrated() {
    ensure_video_live_reset_hook_registered();
    let scope = active_storage_scope();
    {
        let mut hydrated = SEEN_HYDRATED_FOR
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hydrated.as_deref() == Some(scope.as_str()) {
            return;
        }
        *hydrated = Some(scope.clone());
    }
    let mut cache = SEEN_VERTS.lock().unwrap_or_else(|e| e.into_inner());
    // Unconditionally clear prior scope entries even when the new scope has no
    // stored key so stale entries never leak or get re-persisted under the new scope.
    cache.clear();
    let key = format!("{SEEN_VERTS_STORAGE_PREFIX}{scope}");
    if let Ok(saved) = storage::get::<Vec<(String, u64)>>(&key) {
        let now = now_secs();
        for (id, seen_at) in saved {
            if now.saturating_sub(seen_at) <= SEEN_VERTS_TTL_SECS {
                cache.put(id, seen_at);
            }
        }
    }
}

/// Persist the in-memory seen-shorts LRU to `platform::storage`.
pub fn flush_seen_verts() {
    let scope = active_storage_scope();
    let scope_matches = SEEN_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(scope.as_str());
    if !scope_matches {
        return;
    }
    let now = now_secs();
    let snapshot: Vec<(String, u64)> = {
        let cache = SEEN_VERTS.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .iter()
            .filter(|(_, ts)| now.saturating_sub(**ts) <= SEEN_VERTS_TTL_SECS)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    };
    let key = format!("{SEEN_VERTS_STORAGE_PREFIX}{scope}");
    let _ = storage::set(&key, &snapshot);
}

/// Record a short as watched (call once it plays `>= 1.5s` or finishes a loop).
pub fn mark_vert_seen(video_key: &str) {
    let trimmed = video_key.trim();
    if trimmed.is_empty() {
        return;
    }
    ensure_seen_verts_hydrated();
    SEEN_VERTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(trimmed.to_string(), now_secs());
}

/// Check whether a short was previously watched within the 30-day window.
pub fn is_vert_seen(video_key: &str) -> bool {
    let trimmed = video_key.trim();
    if trimmed.is_empty() {
        return false;
    }
    ensure_seen_verts_hydrated();
    let now = now_secs();
    let mut cache = SEEN_VERTS.lock().unwrap_or_else(|e| e.into_inner());
    match cache.get(trimmed).copied() {
        Some(ts) if now.saturating_sub(ts) <= SEEN_VERTS_TTL_SECS => true,
        Some(_) => {
            cache.pop(trimmed);
            false
        }
        None => false,
    }
}

/// Clear all watched short markers for the active account/guest scope.
pub fn clear_seen_verts() {
    let scope = active_storage_scope();
    SEEN_VERTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *SEEN_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(scope.clone());
    let _ = storage::delete(&format!("{SEEN_VERTS_STORAGE_PREFIX}{scope}"));
}

/// Partition `items` so unseen shorts appear before previously watched shorts
/// while preserving relative chronological ordering within each bucket.
///
/// Returns `(ordered_items, seen_boundary_index)` where `seen_boundary_index`
/// is `Some(idx)` when at least one already-seen item follows the unseen prefix
/// (`Some(0)` means every loaded clip has already been seen -> "All caught up").
pub fn partition_unseen_first(
    items: Vec<VertsFeedItem>,
    unseen_first: bool,
) -> (Vec<VertsFeedItem>, Option<usize>) {
    if !unseen_first || items.is_empty() {
        return (items, None);
    }
    let mut unseen = Vec::with_capacity(items.len());
    let mut seen = Vec::new();
    for item in items {
        let key = video_identity_key(&item.event);
        if is_vert_seen(&key) || is_vert_seen(&item.event.id.to_hex()) {
            seen.push(item);
        } else {
            unseen.push(item);
        }
    }
    let boundary = (!seen.is_empty()).then_some(unseen.len());
    unseen.extend(seen);
    (unseen, boundary)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct VertsResumeRecord {
    saved_at_secs: u64,
    by_source: HashMap<String, Vec<String>>,
}

/// Persist an order-preserving forward resume window (up to 25 event IDs) for
/// `source_key` (e.g. `"following"` or `"discover"`).
pub fn save_verts_resume_window(source_key: &str, event_ids: &[String]) {
    if source_key.is_empty() {
        return;
    }
    let scope = active_storage_scope();
    let key = format!("{RESUME_VERTS_STORAGE_PREFIX}{scope}");
    let mut rec = storage::get::<VertsResumeRecord>(&key).unwrap_or_default();
    rec.saved_at_secs = now_secs();
    let trimmed: Vec<String> = event_ids
        .iter()
        .take(RESUME_WINDOW_MAX_IDS)
        .cloned()
        .collect();
    if trimmed.is_empty() {
        rec.by_source.remove(source_key);
    } else {
        rec.by_source.insert(source_key.to_string(), trimmed);
    }
    let _ = storage::set(&key, &rec);
}

/// Hydrate the order-preserving forward resume window for `source_key` directly
/// from the local SDK database without chronological re-sorting.
pub async fn load_verts_resume_events(source_key: &str) -> Vec<Event> {
    if source_key.is_empty() {
        return Vec::new();
    }
    let scope = active_storage_scope();
    let key = format!("{RESUME_VERTS_STORAGE_PREFIX}{scope}");
    let Ok(rec) = storage::get::<VertsResumeRecord>(&key) else {
        return Vec::new();
    };
    let now = now_secs();
    if now.saturating_sub(rec.saved_at_secs) > RESUME_WINDOW_TTL_SECS {
        return Vec::new();
    }
    let Some(ids_hex) = rec.by_source.get(source_key) else {
        return Vec::new();
    };
    let parsed_ids: Vec<EventId> = ids_hex
        .iter()
        .filter_map(|s| EventId::from_hex(s).ok())
        .collect();
    if parsed_ids.is_empty() {
        return Vec::new();
    }
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let Ok(db_events) = client
        .database()
        .query(Filter::new().ids(parsed_ids))
        .await
    else {
        return Vec::new();
    };
    let mut by_id: HashMap<String, Event> = HashMap::with_capacity(db_events.len());
    for ev in db_events {
        if nostrblue_protocol::event::is_event_expired_at(&ev, now)
            || crate::stores::event_cache::is_event_deleted_peek(&ev.id, &ev.pubkey)
            || crate::stores::event_cache::is_author_vanished_peek(
                &ev.pubkey,
                ev.created_at.as_secs(),
            )
        {
            continue;
        }
        by_id.insert(ev.id.to_hex(), ev);
    }
    let mut ordered = Vec::with_capacity(by_id.len());
    for id_hex in ids_hex {
        if let Some(ev) = by_id.remove(id_hex) {
            ordered.push(ev);
        }
    }
    ordered
}

/// Lazily hydrate broken-video entries from storage for the active account.
pub fn ensure_broken_videos_hydrated() {
    ensure_video_live_reset_hook_registered();
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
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
    let store = BROKEN_VIDEO_REGISTRY.resolve();
    // Unconditionally clear prior scope entries even when the new scope has no
    // stored key so stale entries never leak or get re-persisted under the new scope.
    store.clear_entries();
    let key = format!("{BROKEN_STORAGE_PREFIX}{scope}");
    if let Ok(saved) = storage::get::<HashMap<String, u64>>(&key) {
        let now = now_secs();
        for (id, marked_at) in saved {
            if now.saturating_sub(marked_at) <= BROKEN_VIDEO_TTL_SECS {
                store.insert_entry(id, marked_at);
            }
        }
    }
}

/// Non-reactive check for whether a video event is marked broken (safe inside feed loaders).
pub fn is_video_broken_peek(event: &Event) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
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
    if trimmed.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    ensure_broken_videos_hydrated();
    let now = now_secs();
    BROKEN_VIDEO_REGISTRY
        .resolve()
        .insert_entry(trimmed.to_string(), now);
    persist_broken_videos();
}

/// Remove a video from the broken registry (e.g. when a manual retry succeeds).
pub fn unmark_video_broken(video_key: &str) {
    let trimmed = video_key.trim();
    if trimmed.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    ensure_broken_videos_hydrated();
    BROKEN_VIDEO_REGISTRY
        .resolve()
        .remove_entry(&trimmed.to_string());
    persist_broken_videos();
}

fn persist_broken_videos() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let scope = active_storage_scope();
    let scope_matches = BROKEN_HYDRATED_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(scope.as_str());
    if !scope_matches {
        return;
    }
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
    ensure_video_live_reset_hook_registered();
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
    let mut cache = VIDEO_WATCH_POSITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Unconditionally clear prior scope entries even when the new scope has no
    // stored key so stale entries never leak or get re-persisted under the new scope.
    cache.clear();
    let key = format!("{WATCH_POS_STORAGE_PREFIX}{scope}");
    if let Ok(saved) = storage::get::<Vec<(String, WatchProgress)>>(&key) {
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
    pub user_like_event_id: Option<String>,
    pub user_reposted: bool,
    pub user_repost_id: Option<String>,
    pub user_zapped: bool,
    /// Distinct pubkeys (hex) who reposted this video, newest-first (capped at 16).
    pub reposter_pubkeys: Vec<String>,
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

    // Query local DB for NIP-09 `kind:5` deletions targeting any collected reaction/repost.
    let mut deleted_by_author: HashSet<(EventId, nostr::key::PublicKey)> = HashSet::new();
    let interaction_ids: Vec<EventId> = collected
        .iter()
        .filter(|e| matches!(e.kind, Kind::Reaction | Kind::Repost | Kind::GenericRepost))
        .map(|e| e.id)
        .collect();
    if !interaction_ids.is_empty()
        && let Some(client) = nostr_client::get_client()
        && let Ok(del_evs) = client
            .database()
            .query(
                Filter::new()
                    .kind(Kind::EventDeletion)
                    .events(interaction_ids)
                    .limit(200),
            )
            .await
    {
        for del in del_evs {
            for tag in del.tags.iter() {
                if tag.kind() == "e"
                    && let Some(id_str) = tag.content()
                    && let Ok(tid) = EventId::from_hex(id_str)
                {
                    deleted_by_author.insert((tid, del.pubkey));
                }
            }
        }
    }

    let mut seen: HashSet<EventId> = HashSet::new();
    let current_pk = auth_store::get_pubkey().and_then(|s| nostr::key::PublicKey::parse(&s).ok());
    let allowed_recipients = engagement_port()
        .map(|p| p.allowed_zap_recipients(event))
        .unwrap_or_else(|| vec![event.pubkey]);

    let mut summary = VideoInteractionSummary::default();
    let mut likers: HashSet<nostr::key::PublicKey> = HashSet::new();
    let mut reposters: HashSet<nostr::key::PublicKey> = HashSet::new();

    // Process newest interactions first so `user_like_event_id` / `user_repost_id`
    // and `reposter_pubkeys` reflect the freshest non-deleted events.
    collected.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));

    for ev in collected {
        if ev.id == event.id || !seen.insert(ev.id) {
            continue;
        }
        if deleted_by_author.contains(&(ev.id, ev.pubkey))
            || crate::stores::event_cache::is_event_deleted_peek(&ev.id, &ev.pubkey)
        {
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
                if current_pk.is_some_and(|me| me == ev.pubkey) && !summary.user_liked {
                    summary.user_liked = true;
                    summary.user_like_event_id = Some(ev.id.to_hex());
                }
            }
            Kind::Repost | Kind::GenericRepost => {
                if reposters.insert(ev.pubkey) {
                    summary.reposts += 1;
                    if summary.reposter_pubkeys.len() < 16 {
                        summary.reposter_pubkeys.push(ev.pubkey.to_hex());
                    }
                }
                if current_pk.is_some_and(|me| me == ev.pubkey) && !summary.user_reposted {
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

/// Fetch and parse a single NIP-51 `kind 30005` video curation set by coordinate string
/// (`"30005:<pubkey>:<d-tag>"`), falling back to the video specialty relay.
pub async fn fetch_video_curation_set_by_coord(coord_str: &str) -> Option<VideoCurationSet> {
    let coord = Coordinate::parse(coord_str.trim()).ok()?;
    let filter = Filter::new()
        .kind(coord.kind)
        .author(coord.public_key)
        .identifier(coord.identifier)
        .limit(4);
    let mut events: Vec<Event> = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        if let Ok(db_evs) = client.database().query(filter.clone()).await {
            events.extend(db_evs);
        }
        if let Ok(net_evs) =
            nostr_client::fetch(filter.clone(), nostr_client::FetchProfile::Fast).await
        {
            events.extend(net_evs);
        }
        if events.is_empty()
            && let Some(video_url) =
                crate::stores::relay::ensure_video_relay_url(&client, Duration::from_secs(3)).await
            && let Ok(extra) = crate::stores::relay::fetch_events_from_relays(
                &client,
                filter,
                vec![video_url],
                Duration::from_secs(4),
            )
            .await
        {
            events.extend(extra);
        }
    }
    let newest = events.into_iter().max_by_key(|e| e.created_at)?;
    let private_tags = list_encryption::decrypt_private_tags(&newest)
        .await
        .unwrap_or_default();
    Some(parse_video_curation_set(&newest, &private_tags))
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

    static TEST_CACHE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    struct ScopedTestStorageGuard {
        scopes_to_clean: Vec<String>,
    }

    impl ScopedTestStorageGuard {
        fn new(initial_scope: &str, scopes_to_clean: &[&str]) -> Self {
            for s in scopes_to_clean {
                delete_per_pubkey_storage(s);
            }
            *TEST_STORAGE_SCOPE_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(initial_scope.to_string());
            *SEEN_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *WATCH_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *BROKEN_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            SEEN_VERTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            VIDEO_WATCH_POSITIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            Self {
                scopes_to_clean: scopes_to_clean.iter().map(|s| (*s).to_string()).collect(),
            }
        }

        fn switch_scope(&self, next_scope: &str) {
            *TEST_STORAGE_SCOPE_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(next_scope.to_string());
        }
    }

    impl Drop for ScopedTestStorageGuard {
        fn drop(&mut self) {
            *TEST_STORAGE_SCOPE_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *SEEN_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *WATCH_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *BROKEN_HYDRATED_FOR
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            SEEN_VERTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            VIDEO_WATCH_POSITIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            for s in &self.scopes_to_clean {
                delete_per_pubkey_storage(s);
            }
        }
    }

    #[test]
    fn watch_position_resume_thresholds_work() {
        let _lock = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _scope_guard =
            ScopedTestStorageGuard::new("test_watch_thresholds", &["test_watch_thresholds"]);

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

    #[test]
    fn scope_switch_clears_seen_verts_and_watch_positions_without_leaking() {
        let _lock = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let scope_a = "test_p2_49_scope_a";
        let scope_b = "test_p2_49_scope_b";
        let scope_guard = ScopedTestStorageGuard::new(scope_a, &[scope_a, scope_b]);

        // Populate Scope A caches.
        mark_vert_seen("seen-in-a");
        flush_seen_verts();
        save_watch_position("watch-in-a", 45.0, 120.0);
        assert!(is_vert_seen("seen-in-a"));
        assert_eq!(resume_position_secs("watch-in-a"), Some(45.0));

        // Switch to fresh Scope B (no stored keys on disk): a stale flush must not
        // write Scope A's entries into Scope B, and reads/writes must clear Scope A.
        scope_guard.switch_scope(scope_b);
        flush_seen_verts();
        assert!(!is_vert_seen("seen-in-a"));
        assert_eq!(get_watch_position("watch-in-a"), None);

        // Mutating Scope B must only contain Scope B's entries.
        mark_vert_seen("seen-in-b");
        flush_seen_verts();
        save_watch_position("watch-in-b", 30.0, 120.0);
        assert!(!is_vert_seen("seen-in-a"));
        assert!(is_vert_seen("seen-in-b"));
        assert_eq!(get_watch_position("watch-in-a"), None);
        assert_eq!(resume_position_secs("watch-in-b"), Some(30.0));

        #[cfg(feature = "native")]
        {
            let saved_seen_b =
                storage::get::<Vec<(String, u64)>>(&format!("{SEEN_VERTS_STORAGE_PREFIX}{scope_b}"))
                    .unwrap_or_default();
            assert!(!saved_seen_b.iter().any(|(k, _)| k == "seen-in-a"));
            assert!(saved_seen_b.iter().any(|(k, _)| k == "seen-in-b"));

            let saved_watch_b = storage::get::<Vec<(String, WatchProgress)>>(&format!(
                "{WATCH_POS_STORAGE_PREFIX}{scope_b}"
            ))
            .unwrap_or_default();
            assert!(!saved_watch_b.iter().any(|(k, _)| k == "watch-in-a"));
            assert!(saved_watch_b.iter().any(|(k, _)| k == "watch-in-b"));
        }
    }

    #[test]
    fn scope_switch_clears_broken_video_registry_without_leaking() {
        let _lock = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let scope_a = "test_p2_49_broken_a";
        let scope_b = "test_p2_49_broken_b";
        let scope_guard = ScopedTestStorageGuard::new(scope_a, &[scope_a, scope_b]);

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            BROKEN_VIDEO_REGISTRY.resolve().clear_entries();
            mark_video_broken("broken-in-a");
            assert!(BROKEN_VIDEO_REGISTRY.resolve().peek_entry("broken-in-a").is_some());

            // Switching to fresh Scope B (no persisted key) must clear Scope A's
            // broken-video entry immediately on hydrate or write.
            scope_guard.switch_scope(scope_b);
            ensure_broken_videos_hydrated();
            assert!(BROKEN_VIDEO_REGISTRY.resolve().peek_entry("broken-in-a").is_none());

            // Re-populate Scope A, then switch directly to Scope B and call `mark_video_broken`
            // without a prior hydrate call: Scope A's entry must still be evicted and never
            // re-persisted into Scope B.
            scope_guard.switch_scope(scope_a);
            mark_video_broken("broken-in-a-2");
            assert!(BROKEN_VIDEO_REGISTRY.resolve().peek_entry("broken-in-a-2").is_some());

            scope_guard.switch_scope(scope_b);
            mark_video_broken("broken-in-b");
            assert!(BROKEN_VIDEO_REGISTRY.resolve().peek_entry("broken-in-a-2").is_none());
            assert!(BROKEN_VIDEO_REGISTRY.resolve().peek_entry("broken-in-b").is_some());

            #[cfg(feature = "native")]
            {
                let saved_broken_b = storage::get::<HashMap<String, u64>>(&format!(
                    "{BROKEN_STORAGE_PREFIX}{scope_b}"
                ))
                .unwrap_or_default();
                assert!(!saved_broken_b.contains_key("broken-in-a-2"));
                assert!(saved_broken_b.contains_key("broken-in-b"));
            }
            BROKEN_VIDEO_REGISTRY.resolve().clear_entries();
        });
    }

    #[test]
    fn splice_fresh_verts_preserves_active_and_next_and_dedupes() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;

        let keys = Keys::generate();
        let make_item = |label: &str, ts: u64| {
            let ev = EventBuilder::new(Kind::from(34236u16), label)
                .tags(vec![Tag::identifier(label)])
                .custom_created_at(nostr_sdk::prelude::Timestamp::from(ts))
                .finalize(&keys)
                .unwrap();
            VertsFeedItem::original(ev)
        };

        let a = make_item("a", 100);
        let b = make_item("b", 90);
        let c = make_item("c", 80);
        let d = make_item("d", 110);
        let a_newer = make_item("a", 120); // same coordinate as `a`

        let existing = vec![a.clone(), b.clone(), c.clone()];

        // Active at index 0 -> keeps [a, b], appends unseen [d, c] without duplicating `a` or `b`,
        // and hydrates repost attribution onto kept cache/resume-seeded items.
        let reposter = Keys::generate().public_key();
        let b_repost = VertsFeedItem::repost(b.event.clone(), reposter, 95);
        let fresh_with_repost = vec![a_newer, d.clone(), b_repost, c.clone()];
        let spliced = splice_fresh_verts(&existing, fresh_with_repost, 0);
        let labels: Vec<&str> = spliced.iter().map(|i| i.event.content.as_str()).collect();
        assert_eq!(labels, vec!["a", "b", "d", "c"]);
        assert_eq!(spliced[1].reposter_pubkey, Some(reposter));
        assert_eq!(spliced[1].reposted_at, Some(95));

        // Empty existing returns fresh directly.
        let from_empty = splice_fresh_verts(&[], vec![d.clone(), a.clone()], 0);
        assert_eq!(from_empty.len(), 2);
        assert_eq!(from_empty[0].event.content, "d");
    }

    #[test]
    fn derivative_failure_cache_and_unseen_first_partition_work() {
        let _lock = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _scope_guard =
            ScopedTestStorageGuard::new("test_unseen_first", &["test_unseen_first"]);
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;

        let url = "https://cdn.example.com/derivative-720.mp4";
        assert!(!is_derivative_recently_failed(url));
        mark_derivative_failed(url);
        assert!(is_derivative_recently_failed(url));

        clear_seen_verts();
        let keys = Keys::generate();
        let mk = |label: &str, ts: u64| {
            let ev = EventBuilder::new(Kind::from(34236u16), label)
                .tags(vec![Tag::identifier(label)])
                .custom_created_at(nostr_sdk::prelude::Timestamp::from(ts))
                .finalize(&keys)
                .unwrap();
            VertsFeedItem::original(ev)
        };
        let v1 = mk("v1", 300);
        let v2 = mk("v2", 200);
        let v3 = mk("v3", 100);
        mark_vert_seen(&video_identity_key(&v1.event));

        let (ordered, boundary) =
            partition_unseen_first(vec![v1.clone(), v2.clone(), v3.clone()], true);
        let labels: Vec<&str> = ordered.iter().map(|i| i.event.content.as_str()).collect();
        assert_eq!(labels, vec!["v2", "v3", "v1"]);
        assert_eq!(boundary, Some(2));

        // When toggled off, original chronological order is preserved with no boundary.
        let (chron, chron_boundary) =
            partition_unseen_first(vec![v1.clone(), v2.clone(), v3.clone()], false);
        let chron_labels: Vec<&str> = chron.iter().map(|i| i.event.content.as_str()).collect();
        assert_eq!(chron_labels, vec!["v1", "v2", "v3"]);
        assert_eq!(chron_boundary, None);

        // When all clips are seen, boundary is Some(0) ("all caught up").
        mark_vert_seen(&video_identity_key(&v2.event));
        mark_vert_seen(&video_identity_key(&v3.event));
        let (_, all_seen_boundary) = partition_unseen_first(vec![v1, v2, v3], true);
        assert_eq!(all_seen_boundary, Some(0));
        clear_seen_verts();
    }
}
