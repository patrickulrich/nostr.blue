//! Shop Order Database
//!
//! The shop's orders, kept on the device by order id: the buyer's and the
//! seller's. Extracted from `indexeddb_database.rs` to decouple shop
//! storage from the Cashu wallet.

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_imports, unused_variables))]

use crate::platform::indexeddb::IdbKvDb;
use crate::utils::nip99::ShopOrder;

const DB_NAME: &str = "nostr_blue_shop";
const DB_VERSION: u32 = 1;
const STORE_SHOP_ORDERS: &str = "shop_orders";

/// The orders database.
#[derive(Debug)]
pub struct ShopDatabase {
    db: IdbKvDb,
}

// The handle is held in a global signal. IndexedDB's connection is neither
// `Send` nor `Sync`, and the wasm executor is single-threaded, so a shared
// handle is equivalent to the per-task moves it replaced.
#[cfg(feature = "web")]
unsafe impl Send for ShopDatabase {}
#[cfg(feature = "web")]
unsafe impl Sync for ShopDatabase {}

impl ShopDatabase {
    pub async fn new() -> Result<Self, String> {
        let db = IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_SHOP_ORDERS], &[])
            .await
            .map_err(|e| format!("Failed to open shop database: {e}"))?;
        log::info!("Shop database initialized successfully");
        Ok(Self { db })
    }

    pub async fn save_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.db.put_json(STORE_SHOP_ORDERS, &order.order_id, order).await
    }

    pub async fn get_all_orders(&self) -> Result<Vec<ShopOrder>, String> {
        self.db.get_all_json(STORE_SHOP_ORDERS).await
    }

    pub async fn update_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.save_order(order).await
    }
}
