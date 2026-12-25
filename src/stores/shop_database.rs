//! Cross-Platform Per-Account Shop Order & Cart Database
//!
//! Persists buyer and seller orders isolated per account pubkey so shipping
//! addresses, emails, phone numbers, and order history never leak across
//! accounts on a shared device:
//! - Web: per-account IndexedDB (`nostr_blue_shop_<pk16>`), plus encrypted
//!   `secure_storage` fallback/cart scoping.
//! - Native Desktop / Android: encrypted at rest via `platform::secure_storage`
//!   under per-account blob key `shop_orders_v2:<pk16>`.

use crate::stores::auth_store;
use crate::utils::nip99::{CartItem, ShopOrder};

#[cfg(target_arch = "wasm32")]
use crate::platform::indexeddb::IdbKvDb;

#[cfg(target_arch = "wasm32")]
const DB_NAME_PREFIX: &str = "nostr_blue_shop_";
#[cfg(target_arch = "wasm32")]
const DB_VERSION: u32 = 1;
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_ORDERS: &str = "shop_orders";

#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ORDERS_BLOB_PREFIX: &str = "shop_orders_v2";

const CART_STORAGE_PREFIX: &str = "nostr_blue_shop_cart_v2";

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

/// Cross-platform per-account orders database.
#[derive(Debug)]
pub struct ShopDatabase {
    #[cfg(target_arch = "wasm32")]
    db: IdbKvDb,
    #[cfg(not(target_arch = "wasm32"))]
    blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    orders: std::sync::Mutex<std::collections::HashMap<String, ShopOrder>>,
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
            let db = IdbKvDb::open(&db_name, DB_VERSION, &[STORE_SHOP_ORDERS], &[])
                .await
                .map_err(|e| format!("Failed to open shop database: {e}"))?;
            log::info!("Shop IndexedDB initialized for account scope {scope}");
            Ok(Self { db })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let blob_key = format!("{NATIVE_ORDERS_BLOB_PREFIX}:{scope}");
            let map: std::collections::HashMap<String, ShopOrder> =
                match crate::platform::secure_storage::lookup_blob(&blob_key).await {
                    crate::platform::secure_storage::BlobLookup::Found(json) => {
                        serde_json::from_str(&json).unwrap_or_default()
                    }
                    crate::platform::secure_storage::BlobLookup::NotFound => {
                        std::collections::HashMap::new()
                    }
                    crate::platform::secure_storage::BlobLookup::Error(e) => {
                        log::warn!("Shop encrypted storage load failed ({blob_key}): {e}");
                        std::collections::HashMap::new()
                    }
                };
            log::info!(
                "Shop encrypted native storage initialized for scope {scope} ({} persisted orders)",
                map.len()
            );
            Ok(Self {
                blob_key,
                orders: std::sync::Mutex::new(map),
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
            crate::platform::secure_storage::set_blob(&self.blob_key, &json).await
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
            list.sort_by_key(|o| std::cmp::Reverse(o.updated_at));
            Ok(list)
        }
    }

    pub async fn update_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.save_order(order).await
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
