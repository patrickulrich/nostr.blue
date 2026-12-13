//! # IndexedDB Feed Cache Database
//!
//! The feed cache's store in the browser, over [`IdbKvDb`].
//!
//! ## Overview
//!
//! This module provides persistent storage for feed items (posts, photos, videos, articles)
//! in web browsers. It enables instant feed loading from cache while background network
//! requests fetch fresh data.
//!
//! ## Storage Model
//!
//! Data is stored as JSON strings in IndexedDB object stores:
//! - `feed_items` - Cached feed items (key: event_id)
//! - `feed_metadata` - Feed-level metadata (key: feed_key)
//! - `lru_order` - LRU access tracking (key: event_id)
//!
//! ## Platform Support
//!
//! IndexedDB is the browser's own: off the web the cache cannot be opened,
//! and the feed reads every feed from the network.
#![cfg_attr(not(feature = "web"), allow(dead_code, unused_imports, unused_variables))]

use crate::platform::indexeddb::IdbKvDb;
use crate::utils::format::safe_slice;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const DB_NAME: &str = "nostr_blue_feed_cache";
const DB_VERSION: u32 = 1;
const STORE_FEED_ITEMS: &str = "feed_items";
const STORE_FEED_METADATA: &str = "feed_metadata";
const STORE_LRU_ORDER: &str = "lru_order";

/// Cached feed item with metadata
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedFeedItem {
    /// Raw event JSON for deserialization
    pub event_json: String,
    /// Type of item (original post or repost)
    pub item_type: CachedFeedItemType,
    /// Timestamp used for sorting (created_at or repost time)
    pub sort_timestamp: u64,
    /// When this item was cached
    pub cached_at: u64,
    /// Feed keys this item belongs to (for multi-feed membership)
    pub feed_keys: Vec<String>,
}

/// Type of cached feed item
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CachedFeedItemType {
    /// Original post by author
    OriginalPost,
    /// Repost of another event
    Repost {
        reposted_by: String,
        repost_timestamp: u64,
    },
}

/// Metadata for a feed cache
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeedCacheMetadata {
    /// Feed key (e.g., "following:pubkey123")
    pub feed_key: String,
    /// Event IDs in this feed, ordered by sort_timestamp descending
    pub event_ids: Vec<String>,
    /// Newest timestamp in the feed
    pub newest_timestamp: Option<u64>,
    /// Oldest timestamp in the feed
    pub oldest_timestamp: Option<u64>,
    /// When this feed was last synced
    pub last_sync: u64,
}

/// LRU tracking entry
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LruEntry {
    /// Last access timestamp
    pub last_access: u64,
}

/// Result of a bulk cache read operation, including failed entries for cleanup
#[derive(Clone, Debug)]
pub struct BulkReadResult<T> {
    /// Successfully deserialized items
    pub items: Vec<T>,
    /// Number of entries that failed to deserialize
    pub failed_count: usize,
    /// Keys of entries that failed to deserialize (for cleanup)
    pub failed_keys: Vec<String>,
}

/// Serialize a batch of LRU touches up front — the pure half of
/// `FeedCacheDb::put_lru_entries`. All entries of a batch share one
/// `last_access`, so the JSON is produced once and paired with each key in
/// input order. An empty input is an empty batch (the caller then opens no
/// transaction).
pub(crate) fn serialize_lru_puts(
    event_ids: &[String],
    last_access: u64,
) -> Result<Vec<(String, String)>, String> {
    let json = serde_json::to_string(&LruEntry { last_access })
        .map_err(|e| format!("JSON serialization error: {}", e))?;
    Ok(event_ids
        .iter()
        .map(|event_id| (event_id.clone(), json.clone()))
        .collect())
}

/// Decode every stored `(key, JSON)` of `store`. An entry that does not
/// decode is logged and left out.
fn decode_all<T: DeserializeOwned>(stored: Vec<(String, String)>, store: &str) -> Vec<(String, T)> {
    stored
        .into_iter()
        .filter_map(|(key, json)| match serde_json::from_str(&json) {
            Ok(value) => Some((key, value)),
            Err(e) => {
                log::warn!("Failed to deserialize {} entry `{}`: {}", store, key, e);
                None
            }
        })
        .collect()
}

/// Decode what a read by ids found in `store`: each key with the value
/// that decoded under it, and the keys of those that did not (a key that
/// was simply not there is neither).
fn decode_found<T: DeserializeOwned>(
    found: Vec<(String, Option<String>)>,
    store: &str,
) -> (Vec<(String, T)>, Vec<String>) {
    let mut decoded = Vec::new();
    let mut failed = Vec::new();
    for (key, json) in found {
        if let Some(json) = json {
            match serde_json::from_str(&json) {
                Ok(value) => decoded.push((key, value)),
                Err(e) => {
                    log::error!(
                        "Cache corruption: Failed to deserialize {} entry '{}': {} - JSON preview: {}",
                        store,
                        key,
                        e,
                        safe_slice(&json, 200)
                    );
                    failed.push(key);
                }
            }
        }
    }
    (decoded, failed)
}

/// IndexedDB-backed feed cache
#[derive(Debug)]
pub struct FeedCacheDb {
    db: IdbKvDb,
}

// The handle is held for the session and moved between tasks. IndexedDB's
// connection is neither `Send` nor `Sync`, and the wasm executor is
// single-threaded, so a shared handle is equivalent to the per-task moves
// it replaced.
#[cfg(feature = "web")]
unsafe impl Send for FeedCacheDb {}
#[cfg(feature = "web")]
unsafe impl Sync for FeedCacheDb {}

impl FeedCacheDb {
    /// Open the feed cache database, creating its stores where they are missing.
    pub async fn new() -> Result<Self, String> {
        let db = IdbKvDb::open(
            DB_NAME,
            DB_VERSION,
            &[STORE_FEED_ITEMS, STORE_FEED_METADATA, STORE_LRU_ORDER],
            &[],
        )
        .await
        .map_err(|e| format!("Failed to open feed cache database: {e}"))?;
        log::info!("Feed cache IndexedDB initialized successfully");
        Ok(Self { db })
    }

    /// Store a whole feed page in ONE readwrite transaction spanning all
    /// three stores (items + LRU touches + feed metadata).
    ///
    /// The pre-batch path opened up to three transactions *per item*
    /// (read existing, put item, put LRU entry) — up to 1500 sequential
    /// transactions for a 500-item page, each with its own commit
    /// latency. Here every request is queued onto a single transaction
    /// with no `await` between the puts (IndexedDB commits a
    /// transaction once its request chain goes quiet), so the whole
    /// page costs one commit.
    ///
    /// `lru_timestamp` is applied to every item's LRU entry.
    pub async fn put_feed_page(
        &self,
        items: &[(String, CachedFeedItem)],
        lru_timestamp: u64,
        metadata: &FeedCacheMetadata,
    ) -> Result<(), String> {
        let mut writing = self
            .db
            .writing(&[STORE_FEED_ITEMS, STORE_LRU_ORDER, STORE_FEED_METADATA])?;
        for (event_id, item) in items {
            writing.put_json(STORE_FEED_ITEMS, event_id, item)?;
            writing.put_json(
                STORE_LRU_ORDER,
                event_id,
                &LruEntry {
                    last_access: lru_timestamp,
                },
            )?;
        }
        writing.put_json(STORE_FEED_METADATA, &metadata.feed_key, metadata)?;
        writing.commit("the feed cache stores").await
    }

    /// Delete feed items *and* their LRU entries in ONE readwrite
    /// transaction spanning both stores (mirrors [`Self::put_feed_page`]).
    /// The eviction path used to open two transactions per evicted item,
    /// each with its own commit latency; an empty batch opens none.
    pub async fn delete_feed_items(&self, event_ids: &[String]) -> Result<(), String> {
        if event_ids.is_empty() {
            return Ok(());
        }
        let mut writing = self.db.writing(&[STORE_FEED_ITEMS, STORE_LRU_ORDER])?;
        for event_id in event_ids {
            writing.delete(STORE_FEED_ITEMS, event_id)?;
            writing.delete(STORE_LRU_ORDER, event_id)?;
        }
        writing.commit("the feed item and LRU stores").await
    }

    /// Get multiple feed items by their IDs, tracking deserialization failures
    pub async fn get_feed_items_by_ids(
        &self,
        event_ids: &[String],
    ) -> Result<BulkReadResult<CachedFeedItem>, String> {
        let found = self.db.get_many(STORE_FEED_ITEMS, event_ids).await?;
        let (pairs, failed_keys) = decode_found(found, STORE_FEED_ITEMS);
        Ok(BulkReadResult {
            failed_count: failed_keys.len(),
            items: pairs.into_iter().map(|(_, item)| item).collect(),
            failed_keys,
        })
    }

    /// Bulk-read items paired with their store keys (event IDs). Used by
    /// `store_feed_items` to merge multi-feed `feed_keys` without a
    /// per-item get.
    ///
    /// Returns only well-formed entries; corrupt rows are logged and
    /// skipped (the write pass rewrites them).
    pub async fn get_feed_items_with_ids_by_ids(
        &self,
        event_ids: &[String],
    ) -> Result<Vec<(String, CachedFeedItem)>, String> {
        let found = self.db.get_many(STORE_FEED_ITEMS, event_ids).await?;
        Ok(decode_found(found, STORE_FEED_ITEMS).0)
    }

    /// Count total feed items in cache
    pub async fn count_feed_items(&self) -> Result<u32, String> {
        self.db.count(STORE_FEED_ITEMS).await
    }

    /// Get feed metadata by feed key
    pub async fn get_feed_metadata(&self, feed_key: &str) -> Result<Option<FeedCacheMetadata>, String> {
        self.db.get_json(STORE_FEED_METADATA, feed_key).await
    }

    /// Store feed metadata
    pub async fn put_feed_metadata(&self, feed_key: &str, metadata: &FeedCacheMetadata) -> Result<(), String> {
        self.db.put_json(STORE_FEED_METADATA, feed_key, metadata).await
    }

    /// Get all feed metadata entries (for eviction cleanup)
    pub async fn get_all_feed_metadata(&self) -> Result<Vec<(String, FeedCacheMetadata)>, String> {
        let stored = self.db.get_all(STORE_FEED_METADATA).await?;
        Ok(decode_all(stored, STORE_FEED_METADATA))
    }

    /// Touch many LRU entries in ONE readwrite transaction (mirrors
    /// [`Self::put_feed_page`]). The per-entry path cost one transaction
    /// — and one commit latency — per touched item: a cached feed load
    /// touched up to `limit` entries one transaction at a time. Every
    /// put is queued with no `await` between them, so the batch costs a
    /// single commit; an empty batch opens no transaction.
    pub async fn put_lru_entries(&self, event_ids: &[String], last_access: u64) -> Result<(), String> {
        let serialized = serialize_lru_puts(event_ids, last_access)?;
        if serialized.is_empty() {
            return Ok(());
        }
        let entries: Vec<(&str, &str)> = serialized
            .iter()
            .map(|(key, json)| (key.as_str(), json.as_str()))
            .collect();
        self.db.put_many(STORE_LRU_ORDER, &entries).await
    }

    /// Every LRU entry (for eviction)
    pub async fn get_all_lru_entries(&self) -> Result<Vec<(String, LruEntry)>, String> {
        let stored = self.db.get_all(STORE_LRU_ORDER).await?;
        Ok(decode_all(stored, STORE_LRU_ORDER))
    }
}

#[cfg(test)]
mod lru_batch_tests {
    use super::{serialize_lru_puts, LruEntry};

    /// A batch is one serialization paired with every key, in input order,
    /// and each value is the same JSON the per-entry path wrote.
    #[test]
    fn batch_serializes_once_and_pairs_every_key_in_order() {
        let ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let puts = serialize_lru_puts(&ids, 1_700_000_000).expect("u64 serializes");
        assert_eq!(puts.len(), 3);
        assert_eq!(puts[0].0, "a");
        assert_eq!(puts[1].0, "b");
        assert_eq!(puts[2].0, "c");
        assert!(puts.iter().all(|(_, json)| json == &puts[0].1));
        let entry: LruEntry = serde_json::from_str(&puts[0].1).unwrap();
        assert_eq!(entry.last_access, 1_700_000_000);
        // Same bytes as the single-entry write it replaces.
        assert_eq!(
            puts[0].1,
            serde_json::to_string(&LruEntry {
                last_access: 1_700_000_000
            })
            .unwrap()
        );
    }

    /// Nothing to touch means no batch: the caller opens no transaction.
    #[test]
    fn empty_input_is_an_empty_batch() {
        assert!(serialize_lru_puts(&[], 7).unwrap().is_empty());
    }

    /// Duplicate keys are passed through — IndexedDB's `put` is an upsert,
    /// so a repeated id is one record, not an error.
    #[test]
    fn duplicate_keys_are_passed_through() {
        let puts = serialize_lru_puts(&["x".to_string(), "x".to_string()], 1).unwrap();
        assert_eq!(puts.len(), 2);
        assert_eq!(puts[0], puts[1]);
    }
}

#[cfg(test)]
mod decode_tests {
    use super::{decode_all, decode_found, LruEntry};

    /// A whole store's entries come back decoded, each under its key; one
    /// that would not decode is left out.
    #[test]
    fn a_whole_store_decodes_under_its_keys() {
        let stored = vec![
            ("a".to_string(), r#"{"last_access":1}"#.to_string()),
            ("bad".to_string(), "not json".to_string()),
            ("c".to_string(), r#"{"last_access":3}"#.to_string()),
        ];
        let decoded = decode_all::<LruEntry>(stored, "lru_order");
        assert_eq!(
            decoded.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert_eq!(decoded[0].1.last_access, 1);
        assert_eq!(decoded[1].1.last_access, 3);
    }

    /// A read by ids decodes what it found; a key that was not there is no
    /// failure, and one that would not decode is.
    #[test]
    fn a_read_by_ids_decodes_what_it_found() {
        let found = vec![
            ("a".to_string(), Some(r#"{"last_access":1}"#.to_string())),
            ("gone".to_string(), None),
            ("bad".to_string(), Some("{".to_string())),
        ];
        let (decoded, failed) = decode_found::<LruEntry>(found, "lru_order");
        assert_eq!(decoded.len(), 1);
        assert_eq!((decoded[0].0.as_str(), decoded[0].1.last_access), ("a", 1));
        assert_eq!(failed, ["bad"]);
    }
}
