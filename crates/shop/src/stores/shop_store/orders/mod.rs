//! Order management for the shop store.
//!
//! Modularized into:
//! - `codec`: `OrderMessageContent`, Kind-16/17 wire tag builders & parsers,
//!   NIP-17 gift wrap sending, and 5-rail payment verification
//! - `sync`: Incoming rumor ingestion, causal `reopens`, timeline & Type-5 chat
//!   projection, and manual catch-up sync
//! - `actions`: Multi-asset order placement, seller/buyer lifecycle mutations,
//!   1-click NWC/Cashu invoicing, digital delivery, and Event Market handoff
//! - `chat`: Inline encrypted Kind-16 Type-5 order chat

use super::*;
use crate::stores::shop_database::PersistedShopReceipt;

mod actions;
mod chat;
mod codec;
mod sync;

#[allow(unused_imports)]
pub use actions::*;
#[allow(unused_imports)]
pub use chat::*;
#[allow(unused_imports)]
pub use codec::{sender_is_buyer, sender_is_merchant, OrderMessageContent};
pub use sync::*;

/// Ensure orders are loaded from DB (call when auth becomes available).
/// Idempotent: returns `Ok(())` if already loaded or no DB.
pub async fn ensure_orders_loaded() -> Result<()> {
    use std::sync::atomic::Ordering;
    let db = match SHOP_DB.read().as_ref() {
        Some(db) => db.clone(),
        None => return Ok(()),
    };
    if !ORDERS_LOADED_FROM_DB.load(Ordering::SeqCst) && restore_orders_from_db(&db).await? {
        ORDERS_LOADED_FROM_DB.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// Reset orders loaded flag (call on logout).
pub fn reset_orders_loaded_flag() {
    use std::sync::atomic::Ordering;
    ORDERS_LOADED_FROM_DB.store(false, Ordering::SeqCst);
    log::debug!("Orders loaded flag reset");
}

/// Initialize the shop store, restore persisted cart/orders/presets, and hydrate
/// cached NIP-09 commerce deletions into `event_cache` for `nostr-ndb` parity.
pub async fn init_shop_store() -> Result<()> {
    if *SHOP_INITIALIZED.read() {
        log::debug!("Shop store already initialized");
        return Ok(());
    }
    log::info!("Initializing shop store...");
    restore_persisted_cart();
    match ShopDatabase::new().await {
        Ok(db) => {
            let db_arc = Arc::new(db);
            *SHOP_DB.write() = Some(db_arc.clone());
            log::info!("Shop database initialized");
            match restore_orders_from_db(&db_arc).await {
                Ok(true) => {
                    use std::sync::atomic::Ordering;
                    ORDERS_LOADED_FROM_DB.store(true, Ordering::SeqCst);
                    log::info!("Orders restored from database, flag set");
                }
                Ok(false) => {
                    log::debug!("Order restore skipped (no auth), will retry on auth");
                }
                Err(e) => {
                    log::warn!("Failed to restore orders from database: {}", e);
                }
            }
            super::presets::load_device_local_shopper_presets().await;
        }
        Err(e) => {
            log::warn!("Failed to initialize shop database: {:?}", e);
        }
    }
    super::feeds::hydrate_commerce_deletions_from_db().await;
    *SHOP_INITIALIZED.write() = true;
    Ok(())
}

/// Restore orders from `ShopDatabase` into memory signals.
/// Returns `true` if orders were processed (or none exist), `false` if skipped due to missing auth.
async fn restore_orders_from_db(db: &ShopDatabase) -> Result<bool> {
    log::info!("Restoring orders from database...");
    let orders = db
        .get_all_orders()
        .await
        .map_err(|e| format!("Failed to load orders: {:?}", e))?;
    if orders.is_empty() {
        log::info!("No persisted orders found");
        return Ok(true);
    }
    let user_pubkey = match nostr_client::get_cached_pubkey() {
        Ok(pk) => pk.to_hex(),
        Err(_) => {
            log::warn!("Cannot load orders - not authenticated");
            return Ok(false);
        }
    };
    let mut buyer_orders = Vec::new();
    let mut seller_orders = Vec::new();
    for order in orders {
        if order.buyer_pubkey.eq_ignore_ascii_case(&user_pubkey) {
            buyer_orders.push(order.clone());
        }
        if order.merchant_pubkey.eq_ignore_ascii_case(&user_pubkey) {
            seller_orders.push(order);
        }
    }
    log::info!(
        "Restored {} buyer orders, {} seller orders",
        buyer_orders.len(),
        seller_orders.len()
    );
    *BUYER_ORDERS.write() = buyer_orders;
    *SELLER_ORDERS.write() = seller_orders;
    Ok(true)
}

/// Persist an order to `ShopDatabase`.
pub async fn persist_order(order: &ShopOrder) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.save_order(order)
            .await
            .map_err(|e| format!("Failed to persist order: {:?}", e))?;
        log::debug!("Persisted order {} to ShopDatabase", order.order_id);
    }
    Ok(())
}

/// Update a persisted order in `ShopDatabase`.
pub async fn update_persisted_order(order: &ShopOrder) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.update_order(order)
            .await
            .map_err(|e| format!("Failed to update order: {:?}", e))?;
        log::debug!("Updated order {} in ShopDatabase", order.order_id);
    }
    Ok(())
}

/// Save a crash-recovery payment receipt into encrypted per-account `ShopDatabase`.
pub async fn save_crash_receipt(receipt: &PersistedShopReceipt) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.save_receipt(receipt).await?;
    }
    Ok(())
}

/// Load any pending crash-recovery payment receipts from encrypted `ShopDatabase`.
pub async fn load_crash_receipts() -> Result<Vec<PersistedShopReceipt>> {
    let db = SHOP_DB.read().clone();
    match db.as_ref() {
        Some(db) => db.get_all_receipts().await,
        None => Ok(Vec::new()),
    }
}

/// Remove a crash-recovery payment receipt once checkout finishes cleanly.
pub async fn remove_crash_receipt(receipt_id: &str) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.remove_receipt(receipt_id).await?;
    }
    Ok(())
}

/// Fetch orders for the current user (as buyer).
pub async fn fetch_my_orders() -> Result<Vec<ShopOrder>> {
    Ok(BUYER_ORDERS.read().clone())
}

/// Fetch orders for the current user (as seller).
pub async fn fetch_seller_orders() -> Result<Vec<ShopOrder>> {
    Ok(SELLER_ORDERS.read().clone())
}

/// Get count of active buyer orders (pending, confirmed, processing).
#[allow(dead_code)]
pub fn get_active_order_count() -> usize {
    BUYER_ORDERS
        .read()
        .iter()
        .filter(|o| o.status.is_active())
        .count()
}

/// Get count of active seller orders.
pub fn get_seller_active_order_count() -> usize {
    SELLER_ORDERS
        .read()
        .iter()
        .filter(|o| o.status.is_active())
        .count()
}

/// Check whether a verified payment proof fingerprint has already been consumed by a
/// different order (durable `ShopDatabase` check — never polluted by unverified claims).
pub async fn is_proof_consumed_by_other_order(fingerprint: &str, order_id: &str) -> bool {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref()
        && let Ok(Some(owner)) = db.get_consumed_proof_owner(fingerprint).await
        && owner != order_id
    {
        return true;
    }
    false
}

/// Durably record a **verified** payment proof fingerprint against `order_id`.
pub async fn record_consumed_proof_for_order(fingerprint: &str, order_id: &str) {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref()
        && let Err(e) = db.record_consumed_proof(fingerprint, order_id).await
    {
        log::warn!("Failed to record consumed shop proof {fingerprint}: {e}");
    }
}

/// Add an order to seller orders with immutable first-order semantics:
/// once an `order_id` exists in `SELLER_ORDERS`, duplicate `OrderCreation` events
/// (even from the same buyer) must NEVER overwrite items, totals, or lifecycle state.
pub async fn add_seller_order(order: ShopOrder) {
    if let Some(existing) = SELLER_ORDERS
        .peek()
        .iter()
        .find(|o| o.order_id == order.order_id)
    {
        log::warn!(
            "Refusing to overwrite existing seller order {} (buyer {}) with duplicate OrderCreation from {}",
            order.order_id,
            truncate_pubkey(&existing.buyer_pubkey),
            truncate_pubkey(&order.buyer_pubkey)
        );
        return;
    }
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist seller order: {}", e);
    }
    let mut orders = SELLER_ORDERS.write();
    if orders.iter().any(|o| o.order_id == order.order_id) {
        return;
    }
    orders.insert(0, order);
}

/// Add an order to buyer orders (deduplicating by `order_id` and rejecting cross-merchant collisions).
pub async fn add_buyer_order(order: ShopOrder) {
    if let Some(existing) = BUYER_ORDERS
        .peek()
        .iter()
        .find(|o| o.order_id == order.order_id)
        && !existing.merchant_pubkey.eq_ignore_ascii_case(&order.merchant_pubkey)
    {
        log::warn!(
            "Refusing to overwrite buyer order {} (merchant {}) with order from {}",
            order.order_id,
            truncate_pubkey(&existing.merchant_pubkey),
            truncate_pubkey(&order.merchant_pubkey)
        );
        return;
    }
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist buyer order: {}", e);
    }
    let mut orders = BUYER_ORDERS.write();
    if let Some(existing) = orders.iter_mut().find(|o| o.order_id == order.order_id) {
        if !existing.merchant_pubkey.eq_ignore_ascii_case(&order.merchant_pubkey) {
            return;
        }
        if order.updated_at >= existing.updated_at {
            *existing = order;
        }
    } else {
        orders.insert(0, order);
    }
}
