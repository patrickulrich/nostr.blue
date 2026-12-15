//! # Feed Cache Service
//!
//! High-level API for caching and retrieving feed items.
//!
//! ## Usage Pattern
//!
//! ```ignore
//! // On page load:
//! // 1. Load cached feed instantly
//! let cached = feed_cache::load_cached_feed(&key, 100).await?;
//! feed_state.set(DataState::Loaded(cached.clone()));
//!
//! // 2. Stream from network, merge progressively
//! let network_items = load_from_network().await;
//! let merged = feed_cache::merge_feed_items(cached, network_items);
//! feed_state.set(DataState::Loaded(merged.clone()));
//!
//! // 3. Persist to cache
//! feed_cache::store_feed_items(&key, &merged).await?;
//! feed_cache::run_eviction_if_needed().await?;
//! ```
#[cfg(feature = "web")]
use super::feed_cache_db::{CachedFeedItem, CachedFeedItemType, FeedCacheDb, FeedCacheMetadata};
use crate::utils::FeedItem;
#[cfg(feature = "web")]
use nostr::event::Event;
use std::collections::HashSet;
#[cfg(feature = "web")]
use std::sync::OnceLock;

use dioxus::prelude::*;

pub static OPTIMISTIC_FEED_INSERTS: GlobalSignal<Vec<FeedItem>> = Signal::global(Vec::new);

pub fn push_optimistic_feed_item(item: FeedItem) {
    OPTIMISTIC_FEED_INSERTS.write().push(item);
}

/// Drop every optimistic feed insert. Called at logout: the items are the
/// account's own posts, shown as pending until the relays echo them back,
/// and must not stay in the next account's feeds.
pub fn clear_optimistic_feed_items() {
    OPTIMISTIC_FEED_INSERTS.write().clear();
}

/// Synchronously remove matching NIP-09 deleted events from optimistic feed inserts
/// (author-verified so forged deletions cannot hide another author's posts).
pub fn purge_deleted_optimistic(
    event_ids: &[nostr::event::EventId],
    author_pubkey: &nostr::key::PublicKey,
) {
    if event_ids.is_empty() || dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let id_set: HashSet<nostr::event::EventId> = event_ids.iter().copied().collect();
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
pub fn purge_author_optimistic(author_pubkey: &nostr::key::PublicKey, vanished_at_secs: u64) {
    if dioxus_core::Runtime::try_current().is_none() {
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

/// Purge author-verified NIP-09 deleted events from the persistent IndexedDB
/// feed cache on Web so they can never resurrect on reload.
#[cfg(feature = "web")]
pub async fn purge_deleted_events_for_author_db(
    event_ids: Vec<nostr::event::EventId>,
    author_pubkey: nostr::key::PublicKey,
) {
    let Some(db) = get_db() else {
        return;
    };
    if event_ids.is_empty() {
        return;
    }
    let target_hexes: HashSet<String> = event_ids.iter().map(|id| id.to_hex()).collect();
    let all_metadata = db.get_all_feed_metadata().await.unwrap_or_default();
    let mut candidate_keys: HashSet<String> = target_hexes.clone();
    for (_, metadata) in &all_metadata {
        for key in &metadata.event_ids {
            if target_hexes.contains(key)
                || target_hexes
                    .iter()
                    .any(|hex| key.starts_with(&format!("repost:{hex}:")))
            {
                candidate_keys.insert(key.clone());
            }
        }
    }
    let candidate_vec: Vec<String> = candidate_keys.into_iter().collect();
    let Ok(found) = db.get_feed_items_with_ids_by_ids(&candidate_vec).await else {
        return;
    };
    let verified_keys: Vec<String> = found
        .into_iter()
        .filter_map(|(key, cached)| {
            let ev = serde_json::from_str::<Event>(&cached.event_json).ok()?;
            if ev.pubkey == author_pubkey && target_hexes.contains(&ev.id.to_hex()) {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    if verified_keys.is_empty() {
        return;
    }
    let _ = db.delete_feed_items(&verified_keys).await;
    let verified_set: HashSet<&String> = verified_keys.iter().collect();
    for (feed_key, mut metadata) in all_metadata {
        let orig_len = metadata.event_ids.len();
        metadata.event_ids.retain(|id| !verified_set.contains(id));
        if metadata.event_ids.len() != orig_len {
            let _ = db.put_feed_metadata(&feed_key, &metadata).await;
        }
    }
}

/// Purge all cached feed items authored by `author_pubkey` with
/// `created_at <= vanished_at_secs` from the persistent IndexedDB feed cache
/// on Web (NIP-62 global vanish).
#[cfg(feature = "web")]
pub async fn purge_author_db(author_pubkey: nostr::key::PublicKey, vanished_at_secs: u64) {
    let Some(db) = get_db() else {
        return;
    };
    let all_metadata = db.get_all_feed_metadata().await.unwrap_or_default();
    let mut all_keys: HashSet<String> = HashSet::new();
    for (_, metadata) in &all_metadata {
        for key in &metadata.event_ids {
            all_keys.insert(key.clone());
        }
    }
    if all_keys.is_empty() {
        return;
    }
    let key_vec: Vec<String> = all_keys.into_iter().collect();
    let Ok(found) = db.get_feed_items_with_ids_by_ids(&key_vec).await else {
        return;
    };
    let to_delete: Vec<String> = found
        .into_iter()
        .filter_map(|(key, cached)| {
            let ev = serde_json::from_str::<Event>(&cached.event_json).ok()?;
            if ev.pubkey == author_pubkey && ev.created_at.as_secs() <= vanished_at_secs {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    if to_delete.is_empty() {
        return;
    }
    let _ = db.delete_feed_items(&to_delete).await;
    let delete_set: HashSet<&String> = to_delete.iter().collect();
    for (feed_key, mut metadata) in all_metadata {
        let orig_len = metadata.event_ids.len();
        metadata.event_ids.retain(|id| !delete_set.contains(id));
        if metadata.event_ids.len() != orig_len {
            let _ = db.put_feed_metadata(&feed_key, &metadata).await;
        }
    }
}

/// Atomically remove and return only the optimistic items matching `pred`.
/// Items that don't match remain queued for other consumers, letting each
/// feed drain only the kinds it renders (e.g. the notes home feed skips
/// kind 30023 articles; the articles feed takes only those).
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
/// Maximum items per feed type
#[cfg(feature = "web")]
pub const MAX_ITEMS_PER_FEED: usize = 500;
/// Maximum total items across all feeds
#[cfg(feature = "web")]
pub const MAX_TOTAL_ITEMS: usize = 5000;
/// Number of items to evict when over limit
#[cfg(feature = "web")]
const EVICTION_BATCH_SIZE: usize = 100;
/// Minimum age (in seconds) before item can be evicted
#[cfg(feature = "web")]
const MIN_AGE_BEFORE_EVICTION_SECS: u64 = 3600;
/// Identifies a specific feed for caching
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
}
impl FeedCacheKey {
    /// Convert to string key for IndexedDB storage
    #[cfg(feature = "web")]
    pub fn to_string_key(&self) -> String {
        match self {
            FeedCacheKey::Following { pubkey } => format!("following:{}", pubkey),
            FeedCacheKey::FollowingWithReplies { pubkey } => {
                format!("following_replies:{}", pubkey)
            }
            FeedCacheKey::Global => "global".to_string(),
            FeedCacheKey::Photos { pubkey } => format!("photos:{}", pubkey),
            FeedCacheKey::PhotosGlobal => "photos_global".to_string(),
            FeedCacheKey::Videos { pubkey } => format!("videos:{}", pubkey),
            FeedCacheKey::VideosGlobal => "videos_global".to_string(),
            FeedCacheKey::Articles { pubkey } => format!("articles:{}", pubkey),
            FeedCacheKey::ArticlesGlobal => "articles_global".to_string(),
            FeedCacheKey::PeopleList { pubkey, list_id } => {
                format!("list:{}:{}", pubkey, list_id)
            }
            FeedCacheKey::RelayFeed { urls } => format!("relay_feed:{}", urls),
            FeedCacheKey::Verts { pubkey } => format!("verts:{}", pubkey),
            FeedCacheKey::VertsGlobal => "verts_global".to_string(),
        }
    }
}
#[cfg(not(feature = "web"))]
pub async fn init_feed_cache() -> Result<(), String> {
    log::warn!("Feed cache not available on native targets");
    Ok(())
}
#[cfg(not(feature = "web"))]
pub async fn load_cached_feed(_key: &FeedCacheKey, _limit: usize) -> Result<Vec<FeedItem>, String> {
    Ok(Vec::new())
}
#[cfg(not(feature = "web"))]
pub async fn store_feed_items(_key: &FeedCacheKey, _items: &[FeedItem]) -> Result<(), String> {
    Ok(())
}
#[cfg(not(feature = "web"))]
pub fn merge_feed_items(cached: Vec<FeedItem>, network: Vec<FeedItem>) -> Vec<FeedItem> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for item in network {
        let id = item.event().id.to_string();
        if seen.insert(id) {
            merged.push(item);
        }
    }
    for item in cached {
        let id = item.event().id.to_string();
        if seen.insert(id) {
            merged.push(item);
        }
    }
    merged.sort_by_key(|item| std::cmp::Reverse(item.sort_timestamp()));
    merged
}
#[cfg(not(feature = "web"))]
pub async fn run_eviction_if_needed() -> Result<usize, String> {
    Ok(0)
}
#[cfg(feature = "web")]
static FEED_CACHE_DB: OnceLock<FeedCacheDb> = OnceLock::new();
/// Initialize the feed cache database
/// Should be called once at application startup
#[cfg(feature = "web")]
pub async fn init_feed_cache() -> Result<(), String> {
    if FEED_CACHE_DB.get().is_some() {
        return Ok(());
    }
    let db = FeedCacheDb::new().await?;
    let _ = FEED_CACHE_DB.set(db);
    log::info!("Feed cache initialized");
    Ok(())
}
/// Get the feed cache database instance
#[cfg(feature = "web")]
fn get_db() -> Option<&'static FeedCacheDb> {
    FEED_CACHE_DB.get()
}

/// Look up a single event by id from the feed cache. Returns `None` on native
/// (the cache is IndexedDB-backed / web-only) or when the event isn't cached.
/// Used as a fallback in `fetch_event_targeted` so an event that was displayed
/// in a feed (and thus cached here) but evicted from the SDK DB can still be
/// resolved when clicked.
pub async fn get_event_by_id(event_id: &nostr::event::EventId) -> Option<nostr::event::Event> {
    #[cfg(feature = "web")]
    {
        let db = get_db()?;
        let id_hex = event_id.to_hex();
        let result = db
            .get_feed_items_by_ids(std::slice::from_ref(&id_hex))
            .await
            .ok()?;
        let cached = result.items.into_iter().next()?;
        let event = serde_json::from_str::<nostr::event::Event>(&cached.event_json).ok()?;
        let now = nostr::types::Timestamp::from(crate::platform::timestamp::now_secs());
        let is_deleted = if let Some(client) = crate::stores::nostr_client::get_client() {
            matches!(
                client.database().check_id(&event.id).await,
                Ok(nostr_database::DatabaseEventStatus::Deleted)
            )
        } else {
            false
        };
        if event.is_expired_at(now) || is_deleted {
            let _ = db.delete_feed_items(&[id_hex]).await;
            return None;
        }
        Some(event)
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = event_id;
        None
    }
}
/// Load cached feed items for instant display
#[cfg(feature = "web")]
pub async fn load_cached_feed(key: &FeedCacheKey, limit: usize) -> Result<Vec<FeedItem>, String> {
    let db = match get_db() {
        Some(db) => db,
        None => return Ok(Vec::new()),
    };
    let feed_key = key.to_string_key();
    let metadata = match db.get_feed_metadata(&feed_key).await? {
        Some(m) => m,
        None => return Ok(Vec::new()),
    };
    let event_ids: Vec<String> = metadata.event_ids.into_iter().take(limit).collect();
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let cached_result = db.get_feed_items_by_ids(&event_ids).await?;
    if cached_result.failed_count > 0 {
        log::warn!(
            "Feed cache: {} items failed deserialization (keys: {:?})",
            cached_result.failed_count,
            cached_result.failed_keys
        );
        if let Ok(Some(mut updated_metadata)) = db.get_feed_metadata(&feed_key).await {
            let failed_set: HashSet<&String> = cached_result.failed_keys.iter().collect();
            updated_metadata
                .event_ids
                .retain(|id| !failed_set.contains(id));
            if let Err(e) = db.put_feed_metadata(&feed_key, &updated_metadata).await {
                log::error!("Failed to persist pruned feed metadata: {}", e);
            }
        }
    }
    let mut feed_items = Vec::new();
    let mut stale_keys: Vec<String> = Vec::new();
    let now_ts = nostr::types::Timestamp::from(crate::platform::timestamp::now_secs());
    let sdk_client = crate::stores::nostr_client::get_client();
    for cached in cached_result.items {
        let event = match serde_json::from_str::<Event>(&cached.event_json) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let feed_item = match cached.item_type {
            CachedFeedItemType::OriginalPost => FeedItem::OriginalPost(event),
            CachedFeedItemType::Repost {
                reposted_by,
                repost_timestamp,
            } => {
                use nostr_sdk::prelude::{PublicKey, Timestamp};
                match PublicKey::parse(&reposted_by) {
                    Ok(pubkey) => FeedItem::Repost {
                        original: event,
                        reposted_by: pubkey,
                        repost_timestamp: Timestamp::from(repost_timestamp),
                    },
                    Err(e) => {
                        log::warn!(
                            "Invalid reposted_by pubkey '{}': {}, skipping",
                            reposted_by,
                            e
                        );
                        continue;
                    }
                }
            }
        };
        // Never resurrect NIP-40 expired or NIP-09/NIP-62 deleted events from
        // the IndexedDB feed cache; prune them lazily on read.
        let ev = feed_item.event();
        let expired = ev.is_expired_at(now_ts);
        let deleted = if !expired && let Some(ref client) = sdk_client {
            matches!(
                client.database().check_id(&ev.id).await,
                Ok(nostr_database::DatabaseEventStatus::Deleted)
            )
        } else {
            false
        };
        if expired || deleted {
            stale_keys.push(feed_item_cache_id(&feed_item));
            continue;
        }
        feed_items.push(feed_item);
    }
    if !stale_keys.is_empty() {
        let _ = db.delete_feed_items(&stale_keys).await;
        if let Ok(Some(mut updated_metadata)) = db.get_feed_metadata(&feed_key).await {
            let stale_set: HashSet<&String> = stale_keys.iter().collect();
            updated_metadata
                .event_ids
                .retain(|id| !stale_set.contains(id));
            let _ = db.put_feed_metadata(&feed_key, &updated_metadata).await;
        }
    }
    feed_items.sort_by_key(|item| std::cmp::Reverse(item.sort_timestamp()));
    // One transaction for the whole page's LRU touches. This used to be a
    // per-item `put_lru_entry` — up to `limit` sequential transactions, each
    // with its own commit latency, on the instant-display path.
    let touched: Vec<String> = feed_items.iter().map(feed_item_cache_id).collect();
    if let Err(e) = db.put_lru_entries(&touched, current_timestamp()).await {
        log::warn!("Feed cache: failed to touch {} LRU entries: {}", touched.len(), e);
    }
    log::info!(
        "Loaded {} items from cache for {}",
        feed_items.len(),
        feed_key
    );
    Ok(feed_items)
}
/// Store feed items in cache.
///
/// Batched (plan wave A2): ONE readonly transaction reads the existing
/// items (for multi-feed `feed_keys` merging), then ONE readwrite
/// transaction writes every item + LRU touch + the feed metadata
/// (`put_feed_page`). The pre-batch path cost up to three transactions per
/// item.
/// Distinct IndexedDB cache key per `FeedItem` so an `OriginalPost` and a
/// `Repost` wrapping the same underlying event never collide and overwrite each other.
#[cfg(feature = "web")]
fn feed_item_cache_id(item: &FeedItem) -> String {
    match item {
        FeedItem::OriginalPost(e) | FeedItem::Composite { underlying: e, .. } => e.id.to_string(),
        FeedItem::Repost {
            original,
            reposted_by,
            repost_timestamp,
        } => format!(
            "repost:{}:{}:{}",
            original.id,
            reposted_by.to_hex(),
            repost_timestamp.as_secs()
        ),
    }
}

#[cfg(feature = "web")]
pub async fn store_feed_items(key: &FeedCacheKey, items: &[FeedItem]) -> Result<(), String> {
    let db = match get_db() {
        Some(db) => db,
        None => return Ok(()),
    };
    if items.is_empty() {
        return Ok(());
    }
    // Phase 1 attribution: IndexedDB serialization of the whole page.
    let _span = crate::platform::perf::begin("cache_store");
    let feed_key = key.to_string_key();
    let now = current_timestamp();
    let page: Vec<FeedItem> = items
        .iter()
        .take(MAX_ITEMS_PER_FEED)
        .cloned()
        .collect();
    // Phase A2 read pass: one bulk read for feed_keys merging.
    let page_ids: Vec<String> = page.iter().map(feed_item_cache_id).collect();
    let mut existing_keys: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (event_id, existing) in db.get_feed_items_with_ids_by_ids(&page_ids).await? {
        existing_keys.insert(event_id, existing.feed_keys);
    }
    let mut cached_items = Vec::with_capacity(page.len());
    let mut event_ids = Vec::with_capacity(page.len());
    let mut newest_ts: Option<u64> = None;
    let mut oldest_ts: Option<u64> = None;
    for item in &page {
        let event = item.event();
        let event_id = feed_item_cache_id(item);
        let sort_ts = item.sort_timestamp().as_secs();
        newest_ts = Some(newest_ts.map_or(sort_ts, |t| t.max(sort_ts)));
        oldest_ts = Some(oldest_ts.map_or(sort_ts, |t| t.min(sort_ts)));
        let mut feed_keys = vec![feed_key.clone()];
        if let Some(existing) = existing_keys.get(&event_id) {
            for key in existing {
                if !feed_keys.contains(key) {
                    feed_keys.push(key.clone());
                }
            }
        }
        let cached_item = CachedFeedItem {
            event_json: serde_json::to_string(event)
                .map_err(|e| format!("Serialize error: {}", e))?,
            item_type: match item {
                FeedItem::OriginalPost(_) => CachedFeedItemType::OriginalPost,
                FeedItem::Repost {
                    reposted_by,
                    repost_timestamp,
                    ..
                } => CachedFeedItemType::Repost {
                    reposted_by: reposted_by.to_string(),
                    repost_timestamp: repost_timestamp.as_secs(),
                },
                // Composite items are cached as OriginalPost (the underlying
                // event). Interaction data is re-fetched on load via the
                // engagement subscription. This is a lossy but safe cache
                // representation for the legacy feed_cache module.
                FeedItem::Composite { .. } => CachedFeedItemType::OriginalPost,
            },
            sort_timestamp: sort_ts,
            cached_at: now,
            feed_keys,
        };
        cached_items.push((event_id.clone(), cached_item));
        event_ids.push(event_id);
    }
    let metadata = FeedCacheMetadata {
        feed_key: feed_key.clone(),
        event_ids,
        newest_timestamp: newest_ts,
        oldest_timestamp: oldest_ts,
        last_sync: now,
    };
    // Phase A2 write pass: one transaction for items + LRU + metadata.
    db.put_feed_page(&cached_items, now, &metadata).await?;
    log::info!(
        "Stored {} items to cache for {}",
        page.len(),
        feed_key
    );
    Ok(())
}
/// Merge cached items with network items, deduplicating by event ID
#[cfg(feature = "web")]
pub fn merge_feed_items(cached: Vec<FeedItem>, network: Vec<FeedItem>) -> Vec<FeedItem> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for item in network {
        let id = item.event().id.to_string();
        if seen.insert(id) {
            merged.push(item);
        }
    }
    for item in cached {
        let id = item.event().id.to_string();
        if seen.insert(id) {
            merged.push(item);
        }
    }
    merged.sort_by_key(|item| std::cmp::Reverse(item.sort_timestamp()));
    merged
}
/// Run LRU eviction if cache exceeds limits
#[cfg(feature = "web")]
pub async fn run_eviction_if_needed() -> Result<usize, String> {
    let db = match get_db() {
        Some(db) => db,
        None => return Ok(0),
    };
    let total_items = db.count_feed_items().await?;
    if (total_items as usize) <= MAX_TOTAL_ITEMS {
        return Ok(0);
    }
    log::info!("Feed cache has {} items, running eviction", total_items);
    let mut lru_entries = db.get_all_lru_entries().await?;
    lru_entries.sort_by_key(|(_, entry)| entry.last_access);
    let now = current_timestamp();
    let min_age = now.saturating_sub(MIN_AGE_BEFORE_EVICTION_SECS);
    let eviction_candidates: Vec<_> = lru_entries
        .iter()
        .filter(|(_, entry)| entry.last_access < min_age)
        .take(EVICTION_BATCH_SIZE)
        .cloned()
        .collect();
    let eviction_candidates =
        if eviction_candidates.is_empty() && total_items > MAX_TOTAL_ITEMS as u32 {
            log::warn!(
                "All items are recent but over hard cap, evicting oldest {} items",
                EVICTION_BATCH_SIZE
            );
            lru_entries
                .iter()
                .take(EVICTION_BATCH_SIZE)
                .cloned()
                .collect()
        } else {
            eviction_candidates
        };
    // One transaction removes the batch from both stores. The per-item
    // loop opened two transactions per evicted item.
    let evicted_ids: Vec<String> = eviction_candidates
        .iter()
        .map(|(event_id, _)| event_id.clone())
        .collect();
    let evicted = evicted_ids.len();
    if evicted > 0 {
        db.delete_feed_items(&evicted_ids).await?;
    }
    if !evicted_ids.is_empty()
        && let Ok(all_metadata) = db.get_all_feed_metadata().await {
            for (feed_key, mut metadata) in all_metadata {
                let original_len = metadata.event_ids.len();
                metadata.event_ids.retain(|id| !evicted_ids.contains(id));
                if metadata.event_ids.len() != original_len {
                    let _ = db.put_feed_metadata(&feed_key, &metadata).await;
                }
            }
        }
    log::info!("Evicted {} items from feed cache", evicted);
    Ok(evicted)
}
#[cfg(feature = "web")]
fn current_timestamp() -> u64 {
    use web_sys::js_sys::Date;
    (Date::now() / 1000.0) as u64
}

#[cfg(feature = "web")]
pub async fn load_feed_cursor(key: &FeedCacheKey) -> Option<u64> {
    let db = get_db()?;
    let feed_key = key.to_string_key();
    db.get_feed_metadata(&feed_key)
        .await
        .ok()
        .flatten()
        .and_then(|m| m.newest_timestamp)
}

#[cfg(feature = "web")]
pub async fn get_cached_item_count(key: &FeedCacheKey) -> usize {
    match get_db() {
        Some(db) => {
            let feed_key = key.to_string_key();
            db.get_feed_metadata(&feed_key)
                .await
                .ok()
                .flatten()
                .map(|m| m.event_ids.len())
                .unwrap_or(0)
        }
        None => 0,
    }
}

#[cfg(not(feature = "web"))]
pub async fn load_feed_cursor(_key: &FeedCacheKey) -> Option<u64> {
    None
}

#[cfg(not(feature = "web"))]
pub async fn get_cached_item_count(_key: &FeedCacheKey) -> usize {
    0
}
