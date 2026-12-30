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
use crate::stores::shop_database::{composite_order_key_for_order, PersistedShopReceipt};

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

/// Canonical composite key scoping an order to `(order_id, buyer_pubkey, merchant_pubkey)`.
pub fn order_composite_key(order: &ShopOrder) -> String {
    composite_order_key_for_order(order)
}

/// Returns `true` if `order` belongs to the exact `(order_id, buyer_pubkey, merchant_pubkey)` scope.
pub fn order_matches_composite(
    order: &ShopOrder,
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> bool {
    order.order_id.trim() == order_id.trim()
        && order
            .buyer_pubkey
            .trim()
            .eq_ignore_ascii_case(buyer_pubkey.trim())
        && order
            .merchant_pubkey
            .trim()
            .eq_ignore_ascii_case(merchant_pubkey.trim())
}

/// Resolve an order in `orders` by either canonical composite key (`"v2:..."`) or bare `order_id`.
pub fn find_order_by_key_or_id<'a>(
    orders: &'a [ShopOrder],
    key_or_id: &str,
) -> Option<&'a ShopOrder> {
    let target = key_or_id.trim();
    if target.starts_with("v2:") {
        orders
            .iter()
            .find(|o| composite_order_key_for_order(o) == target)
    } else {
        orders.iter().find(|o| o.order_id == target)
    }
}

/// Resolve a mutable order in `orders` by either canonical composite key (`"v2:..."`) or bare `order_id`.
pub fn find_order_mut_by_key_or_id<'a>(
    orders: &'a mut [ShopOrder],
    key_or_id: &str,
) -> Option<&'a mut ShopOrder> {
    let target = key_or_id.trim();
    if target.starts_with("v2:") {
        orders
            .iter_mut()
            .find(|o| composite_order_key_for_order(o) == target)
    } else {
        orders.iter_mut().find(|o| o.order_id == target)
    }
}

/// Look up an order in `orders` by exact composite `(order_id, buyer_pubkey, merchant_pubkey)`.
pub(super) fn find_order_by_scope<'a>(
    orders: &'a [ShopOrder],
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> Option<&'a ShopOrder> {
    orders
        .iter()
        .find(|o| order_matches_composite(o, order_id, buyer_pubkey, merchant_pubkey))
}

/// Upsert a deterministically projected order into both `ShopDatabase` (scoped by composite key)
/// and the corresponding reactive in-memory signal (`SELLER_ORDERS` or `BUYER_ORDERS`).
pub(super) async fn upsert_projected_order(order: ShopOrder, is_seller_side: bool) -> Result<()> {
    persist_order(&order).await?;
    let key = composite_order_key_for_order(&order);
    if dioxus::core::Runtime::try_current().is_some() {
        let mut list = if is_seller_side {
            SELLER_ORDERS.write()
        } else {
            BUYER_ORDERS.write()
        };
        if let Some(slot) = list
            .iter_mut()
            .find(|o| composite_order_key_for_order(o) == key)
        {
            *slot = order;
        } else {
            list.insert(0, order);
        }
    }
    Ok(())
}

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

/// Restore orders from `ShopDatabase` into memory signals and replay any persisted
/// out-of-order commerce rumors so state converges deterministically across restarts.
/// Returns `true` if orders were processed (or none exist), `false` if skipped due to missing auth.
async fn restore_orders_from_db(db: &ShopDatabase) -> Result<bool> {
    log::info!("Restoring orders from database...");
    let user_pubkey = match nostr_client::get_cached_pubkey() {
        Ok(pk) => pk.to_hex(),
        Err(_) => {
            log::warn!("Cannot load orders - not authenticated");
            return Ok(false);
        }
    };
    let orders = db
        .get_all_orders()
        .await
        .map_err(|e| format!("Failed to load orders: {:?}", e))?;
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
    // Replay any durably stored rumors that may have arrived out of order prior to restart.
    if let Err(e) = sync::reconcile_persisted_order_rumors(db, &user_pubkey).await {
        log::warn!("Failed to reconcile persisted order rumors: {e}");
    }
    Ok(true)
}

/// Persist an order to `ShopDatabase` under its composite `(order_id, buyer_pubkey, merchant_pubkey)` key.
pub async fn persist_order(order: &ShopOrder) -> Result<()> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = db.as_ref() {
        db.save_order_scoped(order)
            .await
            .map_err(|e| format!("Failed to persist order: {:?}", e))?;
        log::debug!(
            "Persisted scoped order {} ({}) to ShopDatabase",
            order.order_id,
            composite_order_key_for_order(order)
        );
    }
    Ok(())
}

/// Update a persisted order in `ShopDatabase` under its composite key.
pub async fn update_persisted_order(order: &ShopOrder) -> Result<()> {
    persist_order(order).await
}

/// Save a crash-recovery payment receipt into encrypted per-account `ShopDatabase`.
pub async fn save_crash_receipt(receipt: &PersistedShopReceipt) -> Result<()> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = db.as_ref() {
        db.save_receipt(receipt).await?;
    }
    Ok(())
}

/// Load any pending crash-recovery payment receipts from encrypted `ShopDatabase`.
pub async fn load_crash_receipts() -> Result<Vec<PersistedShopReceipt>> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    match db.as_ref() {
        Some(db) => db.get_all_receipts().await,
        None => Ok(Vec::new()),
    }
}

/// Remove a crash-recovery payment receipt once checkout finishes cleanly.
pub async fn remove_crash_receipt(receipt_id: &str) -> Result<()> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = db.as_ref() {
        db.remove_receipt(receipt_id).await?;
    }
    Ok(())
}

/// Fetch orders for the current user (as buyer).
pub async fn fetch_my_orders() -> Result<Vec<ShopOrder>> {
    Ok(BUYER_ORDERS.peek().clone())
}

/// Fetch orders for the current user (as seller).
pub async fn fetch_seller_orders() -> Result<Vec<ShopOrder>> {
    Ok(SELLER_ORDERS.peek().clone())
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
pub async fn is_proof_consumed_by_other_order(fingerprint: &str, order_key_or_id: &str) -> bool {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = db.as_ref()
        && let Ok(Some(owner)) = db.get_consumed_proof_owner(fingerprint).await
        && owner != order_key_or_id
    {
        return true;
    }
    false
}

/// Check whether a verified payment proof fingerprint has already been consumed by a
/// different scoped `(order_id, buyer_pubkey, merchant_pubkey)` order (accepting migrated
/// bare-`order_id` records that belong to this same order).
pub(super) async fn is_proof_consumed_by_other_scoped_order(
    fingerprint: &str,
    order: &ShopOrder,
) -> bool {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    let scoped = composite_order_key_for_order(order);
    if let Some(db) = db.as_ref()
        && let Ok(Some(owner)) = db.get_consumed_proof_owner(fingerprint).await
        && owner != scoped
        && owner != order.order_id
    {
        return true;
    }
    false
}

/// Durably record a **verified** payment proof fingerprint against a scoped order key.
pub async fn record_consumed_proof_for_order(fingerprint: &str, order_key_or_id: &str) {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = db.as_ref()
        && let Err(e) = db.record_consumed_proof(fingerprint, order_key_or_id).await
    {
        log::warn!("Failed to record consumed shop proof {fingerprint}: {e}");
    }
}

/// Add an order to seller orders with immutable first-order semantics scoped by
/// composite `(order_id, buyer_pubkey, merchant_pubkey)`: independent buyers sharing an
/// `order_id` never collide or overwrite each other, while duplicate `OrderCreation` events
/// for the same composite key never overwrite items, totals, or lifecycle state.
pub async fn add_seller_order(order: ShopOrder) {
    let key = composite_order_key_for_order(&order);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(existing) = SELLER_ORDERS
            .peek()
            .iter()
            .find(|o| composite_order_key_for_order(o) == key)
    {
        log::warn!(
            "Refusing to overwrite existing seller order {} (buyer {}) with duplicate OrderCreation",
            order.order_id,
            truncate_pubkey(&existing.buyer_pubkey),
        );
        return;
    }
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist seller order: {}", e);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let mut orders = SELLER_ORDERS.write();
        if orders
            .iter()
            .any(|o| composite_order_key_for_order(o) == key)
        {
            return;
        }
        orders.insert(0, order);
    }
}

/// Add an order to buyer orders keyed strictly by composite `(order_id, buyer_pubkey, merchant_pubkey)`.
/// Independent merchants sharing an `order_id` coexist safely; local-only pickup claim secrets
/// are preserved when merging updates for the same composite key.
pub async fn add_buyer_order(mut order: ShopOrder) {
    let key = composite_order_key_for_order(&order);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(existing) = BUYER_ORDERS
            .peek()
            .iter()
            .find(|o| composite_order_key_for_order(o) == key)
    {
        if order.pickup_claim_secret.is_none() {
            order.pickup_claim_secret = existing.pickup_claim_secret.clone();
        }
        if order.pickup_claim_ref.is_none() {
            order.pickup_claim_ref = existing.pickup_claim_ref.clone();
        }
        if order.pickup_receipt_commitment.is_none() {
            order.pickup_receipt_commitment = existing.pickup_receipt_commitment.clone();
        }
        if order.pickup_claim_code.is_none() {
            order.pickup_claim_code = existing.pickup_claim_code.clone();
        }
    }
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist buyer order: {}", e);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let mut orders = BUYER_ORDERS.write();
        if let Some(existing) = orders
            .iter_mut()
            .find(|o| composite_order_key_for_order(o) == key)
        {
            if order.updated_at >= existing.updated_at {
                *existing = order;
            }
        } else {
            orders.insert(0, order);
        }
    }
}
