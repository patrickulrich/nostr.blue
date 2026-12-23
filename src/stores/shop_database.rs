//! Cross-Platform Shop Order & Cart Database
//!
//! Persists buyer and seller orders reliably across Web (IndexedDB) and
//! Native Desktop / Android (`platform::storage` backed by an in-memory map).
//! Also persists the local shopping cart across reloads.

use crate::utils::nip99::{CartItem, ShopOrder};

#[cfg(target_arch = "wasm32")]
use crate::platform::indexeddb::IdbKvDb;

#[cfg(target_arch = "wasm32")]
const DB_NAME: &str = "nostr_blue_shop";
#[cfg(target_arch = "wasm32")]
const DB_VERSION: u32 = 1;
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_ORDERS: &str = "shop_orders";

#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ORDERS_STORAGE_KEY: &str = "nostr_blue_shop_orders_v1";

const CART_STORAGE_KEY: &str = "nostr_blue_shop_cart_v1";

/// Cross-platform orders database.
#[derive(Debug)]
pub struct ShopDatabase {
    #[cfg(target_arch = "wasm32")]
    db: IdbKvDb,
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
        #[cfg(target_arch = "wasm32")]
        {
            let db = IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_SHOP_ORDERS], &[])
                .await
                .map_err(|e| format!("Failed to open shop database: {e}"))?;
            log::info!("Shop IndexedDB initialized successfully");
            Ok(Self { db })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let map: std::collections::HashMap<String, ShopOrder> =
                crate::platform::storage::get(NATIVE_ORDERS_STORAGE_KEY).unwrap_or_default();
            log::info!(
                "Shop native storage initialized ({} persisted orders)",
                map.len()
            );
            Ok(Self {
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
            let snapshot = {
                let mut guard = self.orders.lock().unwrap_or_else(|e| e.into_inner());
                guard.insert(order.order_id.clone(), order.clone());
                guard.clone()
            };
            crate::platform::storage::set(NATIVE_ORDERS_STORAGE_KEY, &snapshot)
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

/// Save shopping cart items to cross-platform local storage.
pub fn save_persisted_cart(items: &[CartItem]) {
    if items.is_empty() {
        let _ = crate::platform::storage::delete(CART_STORAGE_KEY);
    } else if let Err(e) = crate::platform::storage::set(CART_STORAGE_KEY, &items) {
        log::debug!("Failed to persist shopping cart: {e}");
    }
}

/// Load persisted shopping cart items from cross-platform local storage.
pub fn load_persisted_cart() -> Vec<CartItem> {
    crate::platform::storage::get(CART_STORAGE_KEY).unwrap_or_default()
}

/// Delete persisted cart storage (called on logout).
pub fn clear_persisted_cart() {
    let _ = crate::platform::storage::delete(CART_STORAGE_KEY);
}
