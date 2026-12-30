//! Cross-platform feed index store, optimistic feed inserts, and merge helpers.
//!
//! All platforms (Web `nostr-sqlite`, Desktop `nostr-ndb`, Android `nostr-ndb`)
//! store full Nostr events once in the SDK database. This module stores only a
//! tiny per-feed ordering index (~5–12 KB per feed key in `platform::storage`):
//! `newest_timestamp` + ordered `(EventId, Option<RepostMeta>)` references.
//!
//! On cold boot or tab switch, [`load_cached_feed`] reads the tiny index
//! synchronously from `platform::storage` (eliminating Web's IndexedDB init
//! race) and resolves the referenced events from the local SDK database in one
//! batched query — giving Desktop, Android, and Web identical instant warm &
//! offline feed paint without duplicating full event JSON.

use crate::feeds::definition::FeedSortOrder;
use crate::feeds::ordering::sort_feed_items;
use crate::feeds::types::FeedItem;
use crate::platform::storage;
use dioxus::prelude::*;
use nostr::event::{Event, EventId};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Optimistic feed items published locally while waiting for relay confirmation.
pub static OPTIMISTIC_FEED_INSERTS: GlobalSignal<Vec<FeedItem>> = Signal::global(Vec::new);

pub fn push_optimistic_feed_item(item: FeedItem) {
    OPTIMISTIC_FEED_INSERTS.write().push(item);
    nostrblue_core::lifecycle::bump_optimistic_feed_rev();
}

/// Drop every optimistic feed insert and clear persisted feed index caches.
/// Called at logout: optimistic items and WoT-scoped feed caches belong to the
/// departing account and must not leak into the next session.
pub fn clear_optimistic_feed_items() {
    OPTIMISTIC_FEED_INSERTS.write().clear();
    clear_all_feed_caches();
}

/// Synchronously remove matching NIP-09 deleted events from optimistic feed
/// inserts (author-verified so forged deletions cannot hide another author's
/// posts).
pub fn purge_deleted_optimistic(event_ids: &[EventId], author_pubkey: &PublicKey) {
    if event_ids.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let id_set: HashSet<EventId> = event_ids.iter().copied().collect();
    let has_match = OPTIMISTIC_FEED_INSERTS.peek().iter().any(|item| {
        let ev = item.event();
        ev.pubkey == *author_pubkey && id_set.contains(&ev.id)
    });
    if has_match {
        OPTIMISTIC_FEED_INSERTS.write().retain(|item| {
            let ev = item.event();
            !(ev.pubkey == *author_pubkey && id_set.contains(&ev.id))
        });
    }
}

/// Synchronously remove a vanished author's events (`created_at <= vanished_at_secs`)
/// from optimistic feed inserts (NIP-62).
pub fn purge_author_optimistic(author_pubkey: &PublicKey, vanished_at_secs: u64) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let has_match = OPTIMISTIC_FEED_INSERTS.peek().iter().any(|item| {
        let ev = item.event();
        ev.pubkey == *author_pubkey && ev.created_at.as_secs() <= vanished_at_secs
    });
    if has_match {
        OPTIMISTIC_FEED_INSERTS.write().retain(|item| {
            let ev = item.event();
            !(ev.pubkey == *author_pubkey && ev.created_at.as_secs() <= vanished_at_secs)
        });
    }
}

/// Atomically remove and return only the optimistic items matching `pred`.
/// Items that don't match remain queued for other consumers, letting each
/// feed drain only the kinds it renders.
pub fn drain_optimistic_feed_items_matching<F>(pred: F) -> Vec<FeedItem>
where
    F: Fn(&FeedItem) -> bool,
{
    if !OPTIMISTIC_FEED_INSERTS.peek().iter().any(&pred) {
        return Vec::new();
    }
    let mut queue = OPTIMISTIC_FEED_INSERTS.write();
    let (matched, remaining): (Vec<FeedItem>, Vec<FeedItem>) =
        queue.drain(..).partition(|item| pred(item));
    *queue = remaining;
    matched
}

/// Merge cached items with network items, deduplicating by visible event ID
/// (network wins on collision) and sorting newest-first with deterministic
/// ascending-id tiebreaking.
pub fn merge_feed_items(cached: Vec<FeedItem>, network: Vec<FeedItem>) -> Vec<FeedItem> {
    merge_feed_items_ordered(cached, network, FeedSortOrder::Chronological)
}

/// Merge cached items with network items while honoring `sort_order`.
pub fn merge_feed_items_ordered(
    cached: Vec<FeedItem>,
    network: Vec<FeedItem>,
    sort_order: FeedSortOrder,
) -> Vec<FeedItem> {
    let mut seen = HashSet::with_capacity(cached.len() + network.len());
    let mut merged = Vec::with_capacity(cached.len() + network.len());
    for item in network {
        if seen.insert(item.event().id) {
            merged.push(item);
        }
    }
    for item in cached {
        if seen.insert(item.event().id) {
            merged.push(item);
        }
    }
    match sort_order {
        FeedSortOrder::Chronological => sort_feed_items(&mut merged),
        FeedSortOrder::Engagement => {
            crate::feeds::planner::sort_custom_feed_items(&mut merged, sort_order);
        }
    }
    merged
}

/// Storage key prefix for tiny per-feed index records.
const FEED_INDEX_PREFIX: &str = "nb_feed_idx_v1:";
/// Storage key tracking the LRU manifest of stored feed index keys.
const FEED_INDEX_MANIFEST_KEY: &str = "nb_feed_idx_v1_manifest";
/// Maximum entries kept per feed index record (~8–12 KB JSON max).
pub const MAX_INDEX_ENTRIES_PER_FEED: usize = 150;
/// Maximum number of distinct feed indices retained in `platform::storage`.
const MAX_STORED_FEED_INDICES: usize = 16;

/// Identifies a specific feed for cross-platform index persistence.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FeedCacheKey {
    /// Home feed - posts from followed users (top-level only)
    Following { pubkey: String },
    /// Home feed with replies
    FollowingWithReplies { pubkey: String },
    /// Global feed
    Global,
    /// Photos feed from followed users
    Photos { pubkey: String },
    /// Photos global feed
    PhotosGlobal,
    /// Videos feed from followed users
    Videos { pubkey: String },
    /// Videos global feed
    VideosGlobal,
    /// Articles feed from followed users
    Articles { pubkey: String },
    /// Articles global feed
    ArticlesGlobal,
    /// People list feed
    PeopleList { pubkey: String, list_id: String },
    /// Relay feed (single relay or relay set)
    RelayFeed { urls: String },
    /// Verts feed from followed users
    Verts { pubkey: String },
    /// Verts global feed
    VertsGlobal,
    /// User-defined custom feed
    Custom { pubkey: String, feed_id: String },
    /// Cache key stamped with a deterministic content-type / definition fingerprint
    /// so editing Home content types or a Custom Feed invalidates stale cached indices.
    Versioned {
        inner: Box<FeedCacheKey>,
        fingerprint: String,
    },
}

impl FeedCacheKey {
    /// Stamp this key with a compact fingerprint (e.g. `HomeContentTypes::cache_fingerprint`
    /// or `FeedDefinition::cache_fingerprint`).
    pub fn with_fingerprint(self, fingerprint: impl Into<String>) -> Self {
        let fp = fingerprint.into();
        if fp.is_empty() {
            return self;
        }
        Self::Versioned {
            inner: Box::new(self),
            fingerprint: fp,
        }
    }

    /// Convert to a stable, compact storage key string.
    pub fn to_string_key(&self) -> String {
        match self {
            FeedCacheKey::Following { pubkey } => format!("following:{pubkey}"),
            FeedCacheKey::FollowingWithReplies { pubkey } => {
                format!("following_replies:{pubkey}")
            }
            FeedCacheKey::Global => "global".to_string(),
            FeedCacheKey::Photos { pubkey } => format!("photos:{pubkey}"),
            FeedCacheKey::PhotosGlobal => "photos_global".to_string(),
            FeedCacheKey::Videos { pubkey } => format!("videos:{pubkey}"),
            FeedCacheKey::VideosGlobal => "videos_global".to_string(),
            FeedCacheKey::Articles { pubkey } => format!("articles:{pubkey}"),
            FeedCacheKey::ArticlesGlobal => "articles_global".to_string(),
            FeedCacheKey::PeopleList { pubkey, list_id } => format!("list:{pubkey}:{list_id}"),
            FeedCacheKey::RelayFeed { urls } => format!("relay_feed:{urls}"),
            FeedCacheKey::Verts { pubkey } => format!("verts:{pubkey}"),
            FeedCacheKey::VertsGlobal => "verts_global".to_string(),
            FeedCacheKey::Custom { pubkey, feed_id } => format!("custom:{pubkey}:{feed_id}"),
            FeedCacheKey::Versioned { inner, fingerprint } => {
                format!("{}:{fingerprint}", inner.to_string_key())
            }
        }
    }

    fn storage_key(&self) -> String {
        format!("{FEED_INDEX_PREFIX}{}", self.to_string_key())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct RepostIndexMeta {
    by: String,
    ts: u64,
}

/// Maximum additional bundled reposters persisted per `Composite` index entry.
const MAX_PERSISTED_EXTRA_REPOSTS: usize = 4;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FeedIndexEntry {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repost: Option<RepostIndexMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_reposts: Vec<RepostIndexMeta>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct FeedIndexRecord {
    newest_timestamp: Option<u64>,
    oldest_timestamp: Option<u64>,
    entries: Vec<FeedIndexEntry>,
    updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FeedIndexManifest {
    /// `(storage_key, updated_at)` sorted most-recently-updated first.
    keys: Vec<(String, u64)>,
}

static FEED_CACHE_LOGOUT_HOOK: std::sync::Once = std::sync::Once::new();

fn on_logout_clear_feed_caches(_pubkey: Option<&str>) {
    clear_all_feed_caches();
}

fn ensure_logout_hook_registered() {
    FEED_CACHE_LOGOUT_HOOK.call_once(|| {
        nostrblue_core::lifecycle::register_logout_sync_hook(on_logout_clear_feed_caches);
    });
}

/// Remove every persisted feed index record and its LRU manifest from
/// `platform::storage`. Invoked automatically on logout so cached Home,
/// Photos, and WoT-filtered feeds never survive logout or cross accounts.
pub fn clear_all_feed_caches() {
    if let Ok(manifest) = storage::get::<FeedIndexManifest>(FEED_INDEX_MANIFEST_KEY) {
        for (storage_key, _) in manifest.keys {
            let _ = storage::delete(&storage_key);
        }
    }
    let _ = storage::delete_by_prefix(FEED_INDEX_PREFIX);
    let _ = storage::delete(FEED_INDEX_MANIFEST_KEY);
}

fn read_index_record(key: &FeedCacheKey) -> Option<FeedIndexRecord> {
    ensure_logout_hook_registered();
    storage::get::<FeedIndexRecord>(&key.storage_key()).ok()
}

fn write_index_record(key: &FeedCacheKey, record: &FeedIndexRecord) -> Result<(), String> {
    ensure_logout_hook_registered();
    let storage_key = key.storage_key();
    storage::set(&storage_key, record)?;

    let mut manifest = storage::get::<FeedIndexManifest>(FEED_INDEX_MANIFEST_KEY).unwrap_or_default();
    manifest.keys.retain(|(k, _)| k != &storage_key);
    manifest.keys.insert(0, (storage_key, record.updated_at));
    if manifest.keys.len() > MAX_STORED_FEED_INDICES {
        let evicted = manifest.keys.split_off(MAX_STORED_FEED_INDICES);
        for (old_key, _) in evicted {
            let _ = storage::delete(&old_key);
        }
    }
    let _ = storage::set(FEED_INDEX_MANIFEST_KEY, &manifest);
    Ok(())
}

fn build_index_record(items: &[FeedItem], now_secs: u64) -> FeedIndexRecord {
    let mut entries = Vec::with_capacity(items.len().min(MAX_INDEX_ENTRIES_PER_FEED));
    let mut seen = HashSet::with_capacity(items.len().min(MAX_INDEX_ENTRIES_PER_FEED));
    let mut newest_ts: Option<u64> = None;
    let mut oldest_ts: Option<u64> = None;

    for item in items.iter().take(MAX_INDEX_ENTRIES_PER_FEED) {
        let ev = item.event();
        if !seen.insert(ev.id) {
            continue;
        }
        let sort_ts = item.sort_timestamp().as_secs();
        newest_ts = Some(newest_ts.map_or(sort_ts, |t| t.max(sort_ts)));
        oldest_ts = Some(oldest_ts.map_or(sort_ts, |t| t.min(sort_ts)));
        let (repost, extra_reposts) = match item {
            FeedItem::OriginalPost(_) => (None, Vec::new()),
            FeedItem::Repost {
                reposted_by,
                repost_timestamp,
                ..
            } => (
                Some(RepostIndexMeta {
                    by: reposted_by.to_hex(),
                    ts: repost_timestamp.as_secs(),
                }),
                Vec::new(),
            ),
            FeedItem::Composite { reposts, .. } => {
                let first = reposts.first().map(|r| RepostIndexMeta {
                    by: r.by.to_hex(),
                    ts: r.at.as_secs(),
                });
                let extras = reposts
                    .iter()
                    .skip(1)
                    .take(MAX_PERSISTED_EXTRA_REPOSTS)
                    .map(|r| RepostIndexMeta {
                        by: r.by.to_hex(),
                        ts: r.at.as_secs(),
                    })
                    .collect();
                (first, extras)
            }
        };
        entries.push(FeedIndexEntry {
            id: ev.id.to_hex(),
            repost,
            extra_reposts,
        });
    }

    FeedIndexRecord {
        newest_timestamp: newest_ts,
        oldest_timestamp: oldest_ts,
        entries,
        updated_at: now_secs,
    }
}

/// Load cached feed items chronologically (default).
pub async fn load_cached_feed(key: &FeedCacheKey, limit: usize) -> Result<Vec<FeedItem>, String> {
    load_cached_feed_ordered(key, limit, FeedSortOrder::Chronological).await
}

/// Load cached feed items while preserving the persisted order for
/// [`FeedSortOrder::Engagement`] or sorting chronologically with deterministic
/// ascending-id tiebreaking.
pub async fn load_cached_feed_ordered(
    key: &FeedCacheKey,
    limit: usize,
    sort_order: FeedSortOrder,
) -> Result<Vec<FeedItem>, String> {
    let Some(record) = read_index_record(key) else {
        return Ok(Vec::new());
    };
    if record.entries.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Ok(Vec::new());
    };

    let selected: Vec<&FeedIndexEntry> = record.entries.iter().take(limit).collect();
    let ids: Vec<EventId> = selected
        .iter()
        .filter_map(|e| EventId::from_hex(&e.id).ok())
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let db_events = match client.database().query(Filter::new().ids(ids)).await {
        Ok(events) => events,
        Err(e) => {
            log::debug!(
                "Feed index DB hydrate failed for {}: {}",
                key.to_string_key(),
                e
            );
            return Ok(Vec::new());
        }
    };

    let now_secs = crate::platform::timestamp::now_secs();
    let mut by_id: HashMap<String, Event> = HashMap::with_capacity(db_events.len());
    let mut warm_batch: Vec<Event> = Vec::with_capacity(db_events.len());
    for event in db_events {
        if nostrblue_protocol::event::is_event_expired_at(&event, now_secs)
            || crate::stores::event_cache::is_event_deleted_peek(&event.id, &event.pubkey)
            || crate::stores::event_cache::is_author_vanished_peek(
                &event.pubkey,
                event.created_at.as_secs(),
            )
        {
            continue;
        }
        warm_batch.push(event.clone());
        by_id.insert(event.id.to_hex(), event);
    }
    crate::stores::event_cache::warm_events_from_db(&warm_batch);

    let mut feed_items = Vec::with_capacity(by_id.len());
    for entry in selected {
        let Some(event) = by_id.remove(&entry.id) else {
            continue;
        };
        let mut item = match &entry.repost {
            None => FeedItem::original(event),
            Some(meta) => match PublicKey::from_hex(&meta.by).or_else(|_| PublicKey::parse(&meta.by))
            {
                Ok(reposted_by) => FeedItem::repost(event, reposted_by, Timestamp::from(meta.ts)),
                Err(_) => FeedItem::original(event),
            },
        };
        for extra in &entry.extra_reposts {
            if let Ok(pk) = PublicKey::from_hex(&extra.by).or_else(|_| PublicKey::parse(&extra.by))
            {
                item.merge_repost(pk, Timestamp::from(extra.ts));
            }
        }
        feed_items.push(item);
    }

    if sort_order == FeedSortOrder::Chronological {
        sort_feed_items(&mut feed_items);
    }
    log::info!(
        "Loaded {} items from cross-platform SDK DB index for {}",
        feed_items.len(),
        key.to_string_key()
    );
    Ok(feed_items)
}

/// Persist a feed's tiny ordering index (`EventId`, optional repost metadata,
/// and `newest_timestamp`) to `platform::storage`. Full events are already
/// persisted in the SDK database by the pool/publish layer.
pub async fn store_feed_items(key: &FeedCacheKey, items: &[FeedItem]) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let _span = crate::platform::perf::begin("cache_store");
    let now = crate::platform::timestamp::now_secs();
    let record = build_index_record(items, now);
    if record.entries.is_empty() {
        return Ok(());
    }
    write_index_record(key, &record)?;
    log::debug!(
        "Stored {} feed index entries for {}",
        record.entries.len(),
        key.to_string_key()
    );
    Ok(())
}

/// Read the newest sort timestamp recorded for `key` (cross-platform, instant).
pub async fn load_feed_cursor(key: &FeedCacheKey) -> Option<u64> {
    read_index_record(key).and_then(|r| r.newest_timestamp)
}

/// Return how many entries are currently indexed for `key`.
pub async fn get_cached_item_count(key: &FeedCacheKey) -> usize {
    read_index_record(key).map_or(0, |r| r.entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;

    #[test]
    fn build_index_record_preserves_repost_meta_and_bounds() {
        let author = Keys::generate();
        let reposter = Keys::generate();
        let ev1 = EventBuilder::new(Kind::TextNote, "first")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&author)
            .unwrap();
        let ev2 = EventBuilder::new(Kind::TextNote, "second")
            .custom_created_at(Timestamp::from(900))
            .finalize(&author)
            .unwrap();
        let items = vec![
            FeedItem::repost(ev2.clone(), reposter.public_key(), Timestamp::from(1_200)),
            FeedItem::original(ev1.clone()),
            // Duplicate event id should be deduped
            FeedItem::original(ev1.clone()),
        ];

        let record = build_index_record(&items, 1_500);
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.newest_timestamp, Some(1_200));
        assert_eq!(record.oldest_timestamp, Some(1_000));
        assert_eq!(record.entries[0].id, ev2.id.to_hex());
        assert_eq!(
            record.entries[0].repost,
            Some(RepostIndexMeta {
                by: reposter.public_key().to_hex(),
                ts: 1_200,
            })
        );
        assert_eq!(record.entries[1].id, ev1.id.to_hex());
        assert!(record.entries[1].repost.is_none());
    }

    #[test]
    fn merge_feed_items_prefers_network_and_sorts_desc() {
        let keys = Keys::generate();
        let old = EventBuilder::new(Kind::TextNote, "old")
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let newer = EventBuilder::new(Kind::TextNote, "newer")
            .custom_created_at(Timestamp::from(200))
            .finalize(&keys)
            .unwrap();

        let merged = merge_feed_items(
            vec![FeedItem::original(old.clone())],
            vec![
                FeedItem::original(newer.clone()),
                FeedItem::original(old.clone()),
            ],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].event().id, newer.id);
        assert_eq!(merged[1].event().id, old.id);
    }

    #[test]
    #[cfg(not(feature = "web"))]
    fn clear_all_feed_caches_removes_persisted_indices_and_manifest() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::TextNote, "cached note")
            .custom_created_at(Timestamp::from(500))
            .finalize(&keys)
            .unwrap();
        let record = build_index_record(&[FeedItem::original(ev)], 600);
        let key_home = FeedCacheKey::Global.with_fingerprint("v1:wot1:alice");
        let key_photos = FeedCacheKey::PhotosGlobal.with_fingerprint("wot:alice");

        write_index_record(&key_home, &record).expect("write home index");
        write_index_record(&key_photos, &record).expect("write photos index");
        assert!(read_index_record(&key_home).is_some());
        assert!(read_index_record(&key_photos).is_some());

        clear_all_feed_caches();

        assert!(read_index_record(&key_home).is_none());
        assert!(read_index_record(&key_photos).is_none());
        assert!(storage::get::<FeedIndexManifest>(FEED_INDEX_MANIFEST_KEY).is_err());
    }

    #[test]
    fn logout_hook_registration_and_clear_is_safe_on_all_targets() {
        ensure_logout_hook_registered();
        clear_all_feed_caches();
    }
}
