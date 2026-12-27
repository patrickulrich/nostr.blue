//! Cross-Platform Per-Account Shop Order, Payment Receipt & Cart Database
//!
//! Persists buyer and seller orders, crash-recovery payment receipts (BTC, BCH,
//! and Scruple), and optional device-local shopper presets isolated per account
//! pubkey so PII and payment proofs never leak across accounts on a shared device:
//! - Web: per-account IndexedDB (`nostr_blue_shop_<pk16>`, `DB_VERSION = 2` with
//!   object stores `"shop_orders"`, `"shop_receipts"`, and `"shop_presets"`).
//! - Native Desktop / Android: encrypted at rest via `platform::secure_storage`
//!   under per-account keys `shop_orders_v2:<pk16>`, `shop_receipts_v1:<pk16>`,
//!   and `shop_presets_local_v1:<pk16>`.

use nostrblue_protocol::CompactSortExt;
use crate::stores::auth_store;
use crate::utils::nip99::{CartItem, ShopOrder};
use serde::{Deserialize, Serialize};

#[cfg(target_arch = "wasm32")]
use crate::platform::indexeddb::IdbKvDb;

#[cfg(target_arch = "wasm32")]
const DB_NAME_PREFIX: &str = "nostr_blue_shop_";
#[cfg(target_arch = "wasm32")]
const DB_VERSION: u32 = 3;
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_ORDERS: &str = "shop_orders";
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_RECEIPTS: &str = "shop_receipts";
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_PRESETS: &str = "shop_presets";
#[cfg(target_arch = "wasm32")]
const STORE_CONSUMED_PROOFS: &str = "shop_consumed_proofs";

#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ORDERS_BLOB_PREFIX: &str = "shop_orders_v2";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_RECEIPTS_BLOB_PREFIX: &str = "shop_receipts_v1";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_PRESETS_BLOB_PREFIX: &str = "shop_presets_local_v1";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_CONSUMED_PROOFS_BLOB_PREFIX: &str = "shop_consumed_proofs_v1";

const CART_STORAGE_PREFIX: &str = "nostr_blue_shop_cart_v2";
#[cfg(target_arch = "wasm32")]
const DEVICE_LOCAL_PRESETS_KEY: &str = "active";

/// Multi-asset crash-recovery payment receipt persisted until the corresponding
/// Kind-16/17 order confirmation completes cleanly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedShopReceipt {
    pub id: String,
    pub merchant_pubkey: String,
    #[serde(default)]
    pub merchant_name: String,
    /// Asset identifier (`"btc"`, `"bch"`, `"xsl"`).
    pub asset: String,
    /// Minor units paid (`sats`, `bch-sat`, or `grains`).
    pub amount_minor: u64,
    /// Medium (`"lightning"`, `"cashu"`, `"bch_onchain"`, `"scruple_ecash"`, `"scruple_onchain"`).
    pub proof_medium: String,
    /// Preimage, txid, Cashu/Scruple token commitment, or zap receipt ID.
    pub proof: String,
    /// Optional BOLT11 invoice / CashAddr / Scruple address / order reference.
    #[serde(default)]
    pub reference: Option<String>,
    pub paid_at: u64,
}

fn active_account_scope() -> Option<String> {
    auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| pk.len() >= 16 && pk.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|pk| pk[..16].to_string())
}

fn cart_storage_key() -> String {
    match active_account_scope() {
        Some(scope) => format!("{CART_STORAGE_PREFIX}:{scope}"),
        None => format!("{CART_STORAGE_PREFIX}:guest"),
    }
}

/// Cross-platform per-account orders & receipts database.
#[derive(Debug)]
pub struct ShopDatabase {
    #[cfg(target_arch = "wasm32")]
    db: IdbKvDb,
    #[cfg(not(target_arch = "wasm32"))]
    orders_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    receipts_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    presets_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    consumed_proofs_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    orders: std::sync::Mutex<std::collections::HashMap<String, ShopOrder>>,
    #[cfg(not(target_arch = "wasm32"))]
    receipts: std::sync::Mutex<std::collections::HashMap<String, PersistedShopReceipt>>,
    #[cfg(not(target_arch = "wasm32"))]
    consumed_proofs: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

// IndexedDB's connection on wasm32 is single-threaded; sharing it behind an Arc
// in a GlobalSignal is safe on wasm32.
#[cfg(target_arch = "wasm32")]
unsafe impl Send for ShopDatabase {}
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for ShopDatabase {}

impl ShopDatabase {
    pub async fn new() -> Result<Self, String> {
        let scope = active_account_scope().unwrap_or_else(|| "guest".to_string());
        #[cfg(target_arch = "wasm32")]
        {
            let db_name = format!("{DB_NAME_PREFIX}{scope}");
            let db = IdbKvDb::open(
                &db_name,
                DB_VERSION,
                &[
                    STORE_SHOP_ORDERS,
                    STORE_SHOP_RECEIPTS,
                    STORE_SHOP_PRESETS,
                    STORE_CONSUMED_PROOFS,
                ],
                &[],
            )
            .await
            .map_err(|e| format!("Failed to open shop database: {e}"))?;
            log::info!("Shop IndexedDB v{DB_VERSION} initialized for account scope {scope}");
            Ok(Self { db })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let orders_blob_key = format!("{NATIVE_ORDERS_BLOB_PREFIX}:{scope}");
            let receipts_blob_key = format!("{NATIVE_RECEIPTS_BLOB_PREFIX}:{scope}");
            let presets_blob_key = format!("{NATIVE_PRESETS_BLOB_PREFIX}:{scope}");
            let consumed_proofs_blob_key =
                format!("{NATIVE_CONSUMED_PROOFS_BLOB_PREFIX}:{scope}");

            let orders_map: std::collections::HashMap<String, ShopOrder> =
                match crate::platform::secure_storage::lookup_blob(&orders_blob_key).await {
                    crate::platform::secure_storage::BlobLookup::Found(json) => {
                        serde_json::from_str(&json).unwrap_or_default()
                    }
                    crate::platform::secure_storage::BlobLookup::NotFound => {
                        std::collections::HashMap::new()
                    }
                    crate::platform::secure_storage::BlobLookup::Error(e) => {
                        log::warn!("Shop encrypted storage load failed ({orders_blob_key}): {e}");
                        std::collections::HashMap::new()
                    }
                };

            let receipts_map: std::collections::HashMap<String, PersistedShopReceipt> =
                match crate::platform::secure_storage::lookup_blob(&receipts_blob_key).await {
                    crate::platform::secure_storage::BlobLookup::Found(json) => {
                        serde_json::from_str(&json).unwrap_or_default()
                    }
                    crate::platform::secure_storage::BlobLookup::NotFound => {
                        std::collections::HashMap::new()
                    }
                    crate::platform::secure_storage::BlobLookup::Error(e) => {
                        log::warn!(
                            "Shop encrypted receipts load failed ({receipts_blob_key}): {e}"
                        );
                        std::collections::HashMap::new()
                    }
                };

            let consumed_proofs_map: std::collections::HashMap<String, String> =
                match crate::platform::secure_storage::lookup_blob(&consumed_proofs_blob_key).await
                {
                    crate::platform::secure_storage::BlobLookup::Found(json) => {
                        serde_json::from_str(&json).unwrap_or_default()
                    }
                    crate::platform::secure_storage::BlobLookup::NotFound => {
                        std::collections::HashMap::new()
                    }
                    crate::platform::secure_storage::BlobLookup::Error(e) => {
                        log::warn!(
                            "Shop consumed proofs load failed ({consumed_proofs_blob_key}): {e}"
                        );
                        std::collections::HashMap::new()
                    }
                };

            log::info!(
                "Shop encrypted native storage initialized for scope {scope} ({} orders, {} receipts, {} consumed proofs)",
                orders_map.len(),
                receipts_map.len(),
                consumed_proofs_map.len(),
            );
            Ok(Self {
                orders_blob_key,
                receipts_blob_key,
                presets_blob_key,
                consumed_proofs_blob_key,
                orders: std::sync::Mutex::new(orders_map),
                receipts: std::sync::Mutex::new(receipts_map),
                consumed_proofs: std::sync::Mutex::new(consumed_proofs_map),
            })
        }
    }

    pub async fn save_order(&self, order: &ShopOrder) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db.put_json(STORE_SHOP_ORDERS, &order.order_id, order).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let json = {
                let mut guard = self.orders.lock().unwrap_or_else(|e| e.into_inner());
                guard.insert(order.order_id.clone(), order.clone());
                serde_json::to_string(&*guard)
                    .map_err(|e| format!("Failed to serialize shop orders: {e}"))?
            };
            crate::platform::secure_storage::set_blob(&self.orders_blob_key, &json).await
        }
    }

    pub async fn get_all_orders(&self) -> Result<Vec<ShopOrder>, String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db.get_all_json(STORE_SHOP_ORDERS).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.orders.lock().unwrap_or_else(|e| e.into_inner());
            let mut list: Vec<ShopOrder> = guard.values().cloned().collect();
            list.sort_compact_by_key(|o| std::cmp::Reverse(o.updated_at));
            Ok(list)
        }
    }

    pub async fn update_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.save_order(order).await
    }

    /// Persist a crash-recovery payment receipt across BTC, BCH, and Scruple.
    pub async fn save_receipt(&self, receipt: &PersistedShopReceipt) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db
                .put_json(STORE_SHOP_RECEIPTS, &receipt.id, receipt)
                .await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let json = {
                let mut guard = self.receipts.lock().unwrap_or_else(|e| e.into_inner());
                guard.insert(receipt.id.clone(), receipt.clone());
                serde_json::to_string(&*guard)
                    .map_err(|e| format!("Failed to serialize shop receipts: {e}"))?
            };
            crate::platform::secure_storage::set_blob(&self.receipts_blob_key, &json).await
        }
    }

    /// Load all pending crash-recovery payment receipts, newest first.
    pub async fn get_all_receipts(&self) -> Result<Vec<PersistedShopReceipt>, String> {
        #[cfg(target_arch = "wasm32")]
        {
            let mut list: Vec<PersistedShopReceipt> =
                self.db.get_all_json(STORE_SHOP_RECEIPTS).await?;
            list.sort_compact_by_key(|r| std::cmp::Reverse(r.paid_at));
            Ok(list)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.receipts.lock().unwrap_or_else(|e| e.into_inner());
            let mut list: Vec<PersistedShopReceipt> = guard.values().cloned().collect();
            list.sort_compact_by_key(|r| std::cmp::Reverse(r.paid_at));
            Ok(list)
        }
    }

    /// Remove a persisted payment receipt once its order DM has been finalized.
    pub async fn remove_receipt(&self, receipt_id: &str) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db.delete(STORE_SHOP_RECEIPTS, receipt_id).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let json = {
                let mut guard = self.receipts.lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(receipt_id);
                serde_json::to_string(&*guard)
                    .map_err(|e| format!("Failed to serialize shop receipts: {e}"))?
            };
            crate::platform::secure_storage::set_blob(&self.receipts_blob_key, &json).await
        }
    }

    /// Save raw JSON for device-local-only shopper presets (never uploaded to relays).
    pub async fn save_device_local_presets_json(&self, json: &str) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db
                .put(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY, json)
                .await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::platform::secure_storage::set_blob(&self.presets_blob_key, json).await
        }
    }

    /// Load raw JSON for device-local-only shopper presets.
    pub async fn load_device_local_presets_json(&self) -> Result<Option<String>, String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db.get(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            match crate::platform::secure_storage::lookup_blob(&self.presets_blob_key).await {
                crate::platform::secure_storage::BlobLookup::Found(json) => Ok(Some(json)),
                crate::platform::secure_storage::BlobLookup::NotFound => Ok(None),
                crate::platform::secure_storage::BlobLookup::Error(e) => Err(e),
            }
        }
    }

    /// Delete device-local shopper presets.
    pub async fn clear_device_local_presets(&self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db
                .delete(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                .await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = crate::platform::secure_storage::delete_blob(&self.presets_blob_key).await;
            Ok(())
        }
    }

    /// Look up which `order_id` already consumed a verified payment proof fingerprint
    /// (e.g., `bch:<txid>`, `xsl_l1:<txid>`, `xsl_nf:<nullifier>`, `cashu_s:<sha256>`, `ln:<hash>`).
    pub async fn get_consumed_proof_owner(&self, fingerprint: &str) -> Result<Option<String>, String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db.get(STORE_CONSUMED_PROOFS, fingerprint).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self
                .consumed_proofs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            Ok(guard.get(fingerprint).cloned())
        }
    }

    /// Durably bind a **verified** payment proof fingerprint to `order_id` so it cannot
    /// be replayed across orders or across app restarts.
    pub async fn record_consumed_proof(
        &self,
        fingerprint: &str,
        order_id: &str,
    ) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.db
                .put(STORE_CONSUMED_PROOFS, fingerprint, order_id)
                .await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let json = {
                let mut guard = self
                    .consumed_proofs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.insert(fingerprint.to_string(), order_id.to_string());
                serde_json::to_string(&*guard)
                    .map_err(|e| format!("Failed to serialize consumed shop proofs: {e}"))?
            };
            crate::platform::secure_storage::set_blob(&self.consumed_proofs_blob_key, &json).await
        }
    }
}

/// Save shopping cart items to per-account local storage.
pub fn save_persisted_cart(items: &[CartItem]) {
    let key = cart_storage_key();
    if items.is_empty() {
        let _ = crate::platform::storage::delete(&key);
    } else if let Err(e) = crate::platform::storage::set(&key, &items) {
        log::debug!("Failed to persist shopping cart: {e}");
    }
}

/// Load persisted shopping cart items from per-account local storage.
pub fn load_persisted_cart() -> Vec<CartItem> {
    crate::platform::storage::get(&cart_storage_key()).unwrap_or_default()
}

/// Delete persisted cart storage for the active account (called on logout).
pub fn clear_persisted_cart() {
    let _ = crate::platform::storage::delete(&cart_storage_key());
}
