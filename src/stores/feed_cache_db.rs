//! # IndexedDB Feed Cache Database
//!
//! Browser-native implementation of feed caching using IndexedDB.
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
//! This module only compiles on wasm32 targets. A stub type is provided for
//! native targets to allow type checking.
#![cfg_attr(
    not(feature = "web"),
    allow(dead_code, unused_imports, unused_variables)
)]
#![cfg_attr(feature = "web", allow(dead_code))]
use crate::utils::format::safe_slice;
use serde::{Deserialize, Serialize};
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
/// `FeedCacheDb::put_lru_entries`. IndexedDB commits a transaction once its
/// request chain goes quiet, so nothing async may interleave with the puts;
/// doing every `serde_json` call first keeps the transaction body
/// synchronous. All entries of a batch share one `last_access`, so the JSON
/// is produced once and paired with each key in input order. An empty input
/// is an empty batch (the caller then opens no transaction).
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
#[cfg(not(feature = "web"))]
mod native_stub {
    use super::*;
    /// Stub type for native targets - cannot be instantiated
    #[derive(Clone, Debug)]
    pub struct FeedCacheDb {
        _private: (),
    }
    unsafe impl Send for FeedCacheDb {}
    unsafe impl Sync for FeedCacheDb {}
    impl FeedCacheDb {
        fn make_error(msg: String) -> String {
            msg
        }
        pub async fn new() -> Result<Self, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_feed_item(
            &self,
            _event_id: &str,
        ) -> Result<Option<CachedFeedItem>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn put_feed_item(
            &self,
            _event_id: &str,
            _item: &CachedFeedItem,
        ) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn put_feed_page(
            &self,
            _items: &[(String, CachedFeedItem)],
            _lru_timestamp: u64,
            _metadata: &FeedCacheMetadata,
        ) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn delete_feed_item(&self, _event_id: &str) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_feed_metadata(
            &self,
            _feed_key: &str,
        ) -> Result<Option<FeedCacheMetadata>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn put_feed_metadata(
            &self,
            _feed_key: &str,
            _metadata: &FeedCacheMetadata,
        ) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_lru_entry(&self, _event_id: &str) -> Result<Option<LruEntry>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn put_lru_entry(
            &self,
            _event_id: &str,
            _entry: &LruEntry,
        ) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn put_lru_entries(
            &self,
            _event_ids: &[String],
            _last_access: u64,
        ) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn delete_feed_items(&self, _event_ids: &[String]) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn delete_lru_entry(&self, _event_id: &str) -> Result<(), String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_all_feed_metadata(
            &self,
        ) -> Result<Vec<(String, FeedCacheMetadata)>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_all_lru_entries(&self) -> Result<Vec<(String, LruEntry)>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn count_feed_items(&self) -> Result<u32, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_feed_items_by_ids(
            &self,
            _event_ids: &[String],
        ) -> Result<BulkReadResult<CachedFeedItem>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_feed_items_with_ids_by_ids(
            &self,
            _event_ids: &[String],
        ) -> Result<Vec<(String, CachedFeedItem)>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_all_feed_metadata_bulk(
            &self,
        ) -> Result<BulkReadResult<(String, FeedCacheMetadata)>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn get_all_lru_entries_bulk(
            &self,
        ) -> Result<BulkReadResult<(String, LruEntry)>, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
        pub async fn delete_bad_entries(
            &self,
            _keys: &[String],
            _store_name: &str,
        ) -> Result<usize, String> {
            Err(Self::make_error(
                "FeedCacheDb is only available on wasm32 targets".to_string(),
            ))
        }
    }
}
#[cfg(not(feature = "web"))]
pub use native_stub::FeedCacheDb;
#[cfg(feature = "web")]
mod wasm_impl {
    use super::*;
    use indexed_db_futures::prelude::*;
    use std::future::IntoFuture;
    use std::rc::Rc;
    use wasm_bindgen::JsValue;
    const DB_NAME: &str = "nostr_blue_feed_cache";
    const DB_VERSION: u32 = 1;
    const STORE_FEED_ITEMS: &str = "feed_items";
    const STORE_FEED_METADATA: &str = "feed_metadata";
    const STORE_LRU_ORDER: &str = "lru_order";
    /// IndexedDB-backed feed cache
    #[derive(Clone, Debug)]
    pub struct FeedCacheDb {
        db: Rc<IdbDatabase>,
    }
    unsafe impl Send for FeedCacheDb {}
    unsafe impl Sync for FeedCacheDb {}
    impl FeedCacheDb {
        /// Create a new feed cache database instance
        pub async fn new() -> Result<Self, String> {
            let mut db_req: OpenDbRequest = IdbDatabase::open_u32(DB_NAME, DB_VERSION)
                .map_err(|e| format!("Failed to open feed cache database: {:?}", e))?;
            db_req.set_on_upgrade_needed(Some(|evt: &IdbVersionChangeEvent| {
                log::info!("Feed cache IndexedDB upgrade needed, creating object stores");
                let db = evt.db();
                if !db.object_store_names().any(|n| n == STORE_FEED_ITEMS) {
                    db.create_object_store(STORE_FEED_ITEMS)?;
                }
                if !db.object_store_names().any(|n| n == STORE_FEED_METADATA) {
                    db.create_object_store(STORE_FEED_METADATA)?;
                }
                if !db.object_store_names().any(|n| n == STORE_LRU_ORDER) {
                    db.create_object_store(STORE_LRU_ORDER)?;
                }
                Ok(())
            }));
            let db: IdbDatabase = db_req
                .into_future()
                .await
                .map_err(|e| format!("Failed to open feed cache database: {:?}", e))?;
            log::info!("Feed cache IndexedDB initialized successfully");
            Ok(Self { db: Rc::new(db) })
        }
        /// Helper: Get a value from a store with JSON deserialization
        async fn get_value<T>(&self, store_name: &str, key: &str) -> Result<Option<T>, String>
        where
            T: for<'de> Deserialize<'de>,
        {
            let tx = self
                .db
                .transaction_on_one_with_mode(store_name, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(store_name)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let js_key = JsValue::from_str(key);
            let value_opt = store
                .get(&js_key)
                .map_err(|e| format!("Get error: {:?}", e))?
                .await
                .map_err(|e| format!("Get await error: {:?}", e))?;
            if value_opt.is_none() {
                return Ok(None);
            }
            let value = value_opt.unwrap();
            let json_str = value
                .as_string()
                .ok_or_else(|| "Value is not a string".to_string())?;
            let deserialized: T = serde_json::from_str(&json_str)
                .map_err(|e| format!("JSON deserialization error: {}", e))?;
            Ok(Some(deserialized))
        }
        /// Helper: Put a value into a store with JSON serialization
        async fn put_value<T>(&self, store_name: &str, key: &str, value: &T) -> Result<(), String>
        where
            T: Serialize,
        {
            let tx = self
                .db
                .transaction_on_one_with_mode(store_name, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(store_name)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let json_str = serde_json::to_string(value)
                .map_err(|e| format!("JSON serialization error: {}", e))?;
            let js_key = JsValue::from_str(key);
            let js_value = JsValue::from_str(&json_str);
            store
                .put_key_val(&js_key, &js_value)
                .map_err(|e| format!("Put error: {:?}", e))?;
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            Ok(())
        }
        /// Helper: Delete a value from a store
        async fn delete_value(&self, store_name: &str, key: &str) -> Result<(), String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(store_name, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(store_name)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let js_key = JsValue::from_str(key);
            store
                .delete(&js_key)
                .map_err(|e| format!("Delete error: {:?}", e))?;
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            Ok(())
        }
        /// Get a cached feed item by event ID
        pub async fn get_feed_item(
            &self,
            event_id: &str,
        ) -> Result<Option<CachedFeedItem>, String> {
            self.get_value(STORE_FEED_ITEMS, event_id).await
        }
        /// Store a cached feed item
        pub async fn put_feed_item(
            &self,
            event_id: &str,
            item: &CachedFeedItem,
        ) -> Result<(), String> {
            self.put_value(STORE_FEED_ITEMS, event_id, item).await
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
            // Serialize everything up front: no async work may interleave
            // with the transaction's request chain.
            let mut serialized = Vec::with_capacity(items.len());
            for (event_id, item) in items {
                let json = serde_json::to_string(item)
                    .map_err(|e| format!("JSON serialization error: {}", e))?;
                serialized.push((JsValue::from_str(event_id), JsValue::from_str(&json)));
            }
            let metadata_json = serde_json::to_string(metadata)
                .map_err(|e| format!("JSON serialization error: {}", e))?;
            let metadata_value = JsValue::from_str(&metadata_json);
            let metadata_key = JsValue::from_str(&metadata.feed_key);

            let tx = self
                .db
                .transaction_on_multi_with_mode(
                    &[STORE_FEED_ITEMS, STORE_LRU_ORDER, STORE_FEED_METADATA],
                    IdbTransactionMode::Readwrite,
                )
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            {
                let items_store = tx
                    .object_store(STORE_FEED_ITEMS)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                for (key, value) in &serialized {
                    items_store
                        .put_key_val(key, value)
                        .map_err(|e| format!("Put error: {:?}", e))?;
                }
            }
            {
                let lru_store = tx
                    .object_store(STORE_LRU_ORDER)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                for (key, _) in &serialized {
                    let lru_json = serde_json::to_string(&LruEntry {
                        last_access: lru_timestamp,
                    })
                    .map_err(|e| format!("JSON serialization error: {}", e))?;
                    lru_store
                        .put_key_val(key, &JsValue::from_str(&lru_json))
                        .map_err(|e| format!("Put error: {:?}", e))?;
                }
            }
            {
                let metadata_store = tx
                    .object_store(STORE_FEED_METADATA)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                metadata_store
                    .put_key_val(&metadata_key, &metadata_value)
                    .map_err(|e| format!("Put error: {:?}", e))?;
            }
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            Ok(())
        }
        /// Delete a cached feed item
        pub async fn delete_feed_item(&self, event_id: &str) -> Result<(), String> {
            self.delete_value(STORE_FEED_ITEMS, event_id).await
        }
        /// Delete feed items *and* their LRU entries in ONE readwrite
        /// transaction spanning both stores (mirrors [`Self::put_feed_page`]).
        /// The eviction path used to open two transactions per evicted item,
        /// each with its own commit latency; an empty batch opens none.
        pub async fn delete_feed_items(&self, event_ids: &[String]) -> Result<(), String> {
            if event_ids.is_empty() {
                return Ok(());
            }
            let keys: Vec<JsValue> = event_ids.iter().map(|id| JsValue::from_str(id)).collect();
            let tx = self
                .db
                .transaction_on_multi_with_mode(
                    &[STORE_FEED_ITEMS, STORE_LRU_ORDER],
                    IdbTransactionMode::Readwrite,
                )
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            {
                let items_store = tx
                    .object_store(STORE_FEED_ITEMS)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                for key in &keys {
                    items_store
                        .delete(key)
                        .map_err(|e| format!("Delete error: {:?}", e))?;
                }
            }
            {
                let lru_store = tx
                    .object_store(STORE_LRU_ORDER)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                for key in &keys {
                    lru_store
                        .delete(key)
                        .map_err(|e| format!("Delete error: {:?}", e))?;
                }
            }
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            Ok(())
        }
        /// Get multiple feed items by their IDs, tracking deserialization failures
        pub async fn get_feed_items_by_ids(
            &self,
            event_ids: &[String],
        ) -> Result<BulkReadResult<CachedFeedItem>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_FEED_ITEMS, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_FEED_ITEMS)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let mut items = Vec::new();
            let mut failed_keys = Vec::new();
            for event_id in event_ids {
                let js_key = JsValue::from_str(event_id);
                let value_opt = store
                    .get(&js_key)
                    .map_err(|e| format!("Get error: {:?}", e))?
                    .await
                    .map_err(|e| format!("Get await error: {:?}", e))?;
                if let Some(value) = value_opt {
                    if let Some(json_str) = value.as_string() {
                        match serde_json::from_str::<CachedFeedItem>(&json_str) {
                            Ok(item) => items.push(item),
                            Err(e) => {
                                log::error!(
                                    "Cache corruption: Failed to deserialize feed item '{}': {} - JSON preview: {}",
                                    event_id, e, safe_slice(&json_str, 200)
                                );
                                failed_keys.push(event_id.clone());
                            }
                        }
                    }
                }
            }
            Ok(BulkReadResult {
                items,
                failed_count: failed_keys.len(),
                failed_keys,
            })
        }
        /// Bulk-read items paired with their store keys (event IDs), in one
        /// readonly transaction. Used by `store_feed_items` to merge
        /// multi-feed `feed_keys` without a per-item get.
        ///
        /// Returns only well-formed entries; corrupt rows are logged and
        /// skipped (the write pass rewrites them).
        pub async fn get_feed_items_with_ids_by_ids(
            &self,
            event_ids: &[String],
        ) -> Result<Vec<(String, CachedFeedItem)>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_FEED_ITEMS, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_FEED_ITEMS)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let mut paired = Vec::with_capacity(event_ids.len());
            for event_id in event_ids {
                let js_key = JsValue::from_str(event_id);
                let value_opt = store
                    .get(&js_key)
                    .map_err(|e| format!("Get error: {:?}", e))?
                    .await
                    .map_err(|e| format!("Get await error: {:?}", e))?;
                let Some(value) = value_opt else { continue };
                let Some(json_str) = value.as_string() else { continue };
                match serde_json::from_str::<CachedFeedItem>(&json_str) {
                    Ok(item) => paired.push((event_id.clone(), item)),
                    Err(e) => {
                        log::error!(
                            "Cache corruption: failed to deserialize feed item '{}': {}",
                            event_id,
                            e
                        );
                    }
                }
            }
            Ok(paired)
        }
        /// Count total feed items in cache
        pub async fn count_feed_items(&self) -> Result<u32, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_FEED_ITEMS, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_FEED_ITEMS)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let count = store
                .count()
                .map_err(|e| format!("Count error: {:?}", e))?
                .await
                .map_err(|e| format!("Count await error: {:?}", e))?;
            Ok(count)
        }
        /// Get feed metadata by feed key
        pub async fn get_feed_metadata(
            &self,
            feed_key: &str,
        ) -> Result<Option<FeedCacheMetadata>, String> {
            self.get_value(STORE_FEED_METADATA, feed_key).await
        }
        /// Store feed metadata
        pub async fn put_feed_metadata(
            &self,
            feed_key: &str,
            metadata: &FeedCacheMetadata,
        ) -> Result<(), String> {
            self.put_value(STORE_FEED_METADATA, feed_key, metadata)
                .await
        }
        /// Get all feed metadata entries (for eviction cleanup)
        pub async fn get_all_feed_metadata(
            &self,
        ) -> Result<Vec<(String, FeedCacheMetadata)>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_FEED_METADATA, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_FEED_METADATA)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let cursor = store
                .open_cursor()
                .map_err(|e| format!("Cursor error: {:?}", e))?
                .await
                .map_err(|e| format!("Cursor await error: {:?}", e))?;
            let mut entries = Vec::new();
            if let Some(cursor) = cursor {
                loop {
                    if let Some(key_js) = cursor.key() {
                        let value_js = cursor.value();
                        if let (Some(key_str), Some(value_str)) =
                            (key_js.as_string(), value_js.as_string())
                        {
                            match serde_json::from_str::<FeedCacheMetadata>(&value_str) {
                                Ok(metadata) => entries.push((key_str, metadata)),
                                Err(e) => {
                                    log::warn!(
                                        "Failed to deserialize feed metadata {}: {}",
                                        key_str,
                                        e
                                    );
                                }
                            }
                        }
                    }
                    let has_next = cursor
                        .continue_cursor()
                        .map_err(|e| format!("Cursor continue error: {:?}", e))?
                        .await
                        .map_err(|e| format!("Cursor continue await error: {:?}", e))?;
                    if !has_next {
                        break;
                    }
                }
            }
            Ok(entries)
        }
        /// Get LRU entry for an event
        pub async fn get_lru_entry(&self, event_id: &str) -> Result<Option<LruEntry>, String> {
            self.get_value(STORE_LRU_ORDER, event_id).await
        }
        /// Update LRU entry for an event (touch on access)
        pub async fn put_lru_entry(&self, event_id: &str, entry: &LruEntry) -> Result<(), String> {
            self.put_value(STORE_LRU_ORDER, event_id, entry).await
        }
        /// Touch many LRU entries in ONE readwrite transaction (mirrors
        /// [`Self::put_feed_page`]). The per-entry path cost one transaction
        /// — and one commit latency — per touched item: a cached feed load
        /// touched up to `limit` entries one transaction at a time. Every
        /// put is queued with no `await` between them, so the batch costs a
        /// single commit; an empty batch opens no transaction.
        pub async fn put_lru_entries(
            &self,
            event_ids: &[String],
            last_access: u64,
        ) -> Result<(), String> {
            let serialized = serialize_lru_puts(event_ids, last_access)?;
            if serialized.is_empty() {
                return Ok(());
            }
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_LRU_ORDER, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            {
                let lru_store = tx
                    .object_store(STORE_LRU_ORDER)
                    .map_err(|e| format!("Store error: {:?}", e))?;
                for (key, json) in &serialized {
                    lru_store
                        .put_key_val(&JsValue::from_str(key), &JsValue::from_str(json))
                        .map_err(|e| format!("Put error: {:?}", e))?;
                }
            }
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            Ok(())
        }
        /// Delete LRU entry
        pub async fn delete_lru_entry(&self, event_id: &str) -> Result<(), String> {
            self.delete_value(STORE_LRU_ORDER, event_id).await
        }
        /// Get all LRU entries for eviction processing
        pub async fn get_all_lru_entries(&self) -> Result<Vec<(String, LruEntry)>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_LRU_ORDER, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_LRU_ORDER)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let cursor = store
                .open_cursor()
                .map_err(|e| format!("Cursor error: {:?}", e))?
                .await
                .map_err(|e| format!("Cursor await error: {:?}", e))?;
            let mut entries = Vec::new();
            if let Some(cursor) = cursor {
                loop {
                    if let Some(key_js) = cursor.key() {
                        let value_js = cursor.value();
                        if let (Some(key_str), Some(value_str)) =
                            (key_js.as_string(), value_js.as_string())
                        {
                            match serde_json::from_str::<LruEntry>(&value_str) {
                                Ok(entry) => entries.push((key_str, entry)),
                                Err(e) => {
                                    log::warn!(
                                        "Failed to deserialize LRU entry {}: {}",
                                        key_str,
                                        e
                                    );
                                }
                            }
                        }
                    }
                    let has_next = cursor
                        .continue_cursor()
                        .map_err(|e| format!("Cursor continue error: {:?}", e))?
                        .await
                        .map_err(|e| format!("Cursor continue await error: {:?}", e))?;
                    if !has_next {
                        break;
                    }
                }
            }
            Ok(entries)
        }
        /// Get all feed metadata entries with failure tracking (for eviction cleanup)
        pub async fn get_all_feed_metadata_bulk(
            &self,
        ) -> Result<BulkReadResult<(String, FeedCacheMetadata)>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_FEED_METADATA, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_FEED_METADATA)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let cursor = store
                .open_cursor()
                .map_err(|e| format!("Cursor error: {:?}", e))?
                .await
                .map_err(|e| format!("Cursor await error: {:?}", e))?;
            let mut items = Vec::new();
            let mut failed_keys = Vec::new();
            if let Some(cursor) = cursor {
                loop {
                    if let Some(key_js) = cursor.key() {
                        let value_js = cursor.value();
                        if let (Some(key_str), Some(value_str)) =
                            (key_js.as_string(), value_js.as_string())
                        {
                            match serde_json::from_str::<FeedCacheMetadata>(&value_str) {
                                Ok(metadata) => items.push((key_str, metadata)),
                                Err(e) => {
                                    log::error!(
                                        "Cache corruption: Failed to deserialize feed metadata '{}': {} - JSON preview: {}",
                                        key_str, e, safe_slice(&value_str, 200)
                                    );
                                    failed_keys.push(key_str);
                                }
                            }
                        }
                    }
                    let has_next = cursor
                        .continue_cursor()
                        .map_err(|e| format!("Cursor continue error: {:?}", e))?
                        .await
                        .map_err(|e| format!("Cursor continue await error: {:?}", e))?;
                    if !has_next {
                        break;
                    }
                }
            }
            Ok(BulkReadResult {
                items,
                failed_count: failed_keys.len(),
                failed_keys,
            })
        }
        /// Get all LRU entries with failure tracking (for eviction processing)
        pub async fn get_all_lru_entries_bulk(
            &self,
        ) -> Result<BulkReadResult<(String, LruEntry)>, String> {
            let tx = self
                .db
                .transaction_on_one_with_mode(STORE_LRU_ORDER, IdbTransactionMode::Readonly)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(STORE_LRU_ORDER)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let cursor = store
                .open_cursor()
                .map_err(|e| format!("Cursor error: {:?}", e))?
                .await
                .map_err(|e| format!("Cursor await error: {:?}", e))?;
            let mut items = Vec::new();
            let mut failed_keys = Vec::new();
            if let Some(cursor) = cursor {
                loop {
                    if let Some(key_js) = cursor.key() {
                        let value_js = cursor.value();
                        if let (Some(key_str), Some(value_str)) =
                            (key_js.as_string(), value_js.as_string())
                        {
                            match serde_json::from_str::<LruEntry>(&value_str) {
                                Ok(entry) => items.push((key_str, entry)),
                                Err(e) => {
                                    log::error!(
                                        "Cache corruption: Failed to deserialize LRU entry '{}': {} - JSON preview: {}",
                                        key_str, e, safe_slice(&value_str, 200)
                                    );
                                    failed_keys.push(key_str);
                                }
                            }
                        }
                    }
                    let has_next = cursor
                        .continue_cursor()
                        .map_err(|e| format!("Cursor continue error: {:?}", e))?
                        .await
                        .map_err(|e| format!("Cursor continue await error: {:?}", e))?;
                    if !has_next {
                        break;
                    }
                }
            }
            Ok(BulkReadResult {
                items,
                failed_count: failed_keys.len(),
                failed_keys,
            })
        }
        /// Delete corrupted cache entries by their keys
        pub async fn delete_bad_entries(
            &self,
            keys: &[String],
            store_name: &str,
        ) -> Result<usize, String> {
            if keys.is_empty() {
                return Ok(0);
            }
            let tx = self
                .db
                .transaction_on_one_with_mode(store_name, IdbTransactionMode::Readwrite)
                .map_err(|e| format!("Transaction error: {:?}", e))?;
            let store = tx
                .object_store(store_name)
                .map_err(|e| format!("Store error: {:?}", e))?;
            let mut deleted = 0;
            for key in keys {
                let js_key = JsValue::from_str(key);
                if store.delete(&js_key).is_ok() {
                    deleted += 1;
                }
            }
            tx.await
                .into_result()
                .map_err(|e| format!("Transaction commit error: {:?}", e))?;
            log::info!(
                "Cleaned up {} corrupted cache entries from {}",
                deleted,
                store_name
            );
            Ok(deleted)
        }
    }
}
#[cfg(feature = "web")]
pub use wasm_impl::FeedCacheDb;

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
