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
#[cfg(feature = "cashu")]
mod escrow;
mod stock;
mod sync;

#[allow(unused_imports)]
pub use actions::*;
#[allow(unused_imports)]
pub use chat::*;
#[allow(unused_imports)]
pub use codec::{
    build_order_encrypted_file_rumor, download_and_decrypt_order_file,
    parse_order_encrypted_file_rumor, sender_is_buyer, sender_is_merchant,
    verify_and_decrypt_order_file, OrderEncryptedFileDelivery, OrderMessageContent,
    OrderReturnRequestRecord, ReturnRequestKind, ReturnRequestResolution,
    MAX_ORDER_ENCRYPTED_FILE_BYTES,
};
#[cfg(feature = "cashu")]
#[allow(unused_imports)]
pub use escrow::*;
#[allow(unused_imports)]
pub use stock::*;
pub use sync::*;

/// Clear seller-side organizer fee verification records (called from `shop_store::clear_caches`).
pub(super) fn clear_organizer_fee_records() {
    sync::clear_organizer_fee_records();
}

static IN_FLIGHT_ORDER_PAYMENTS: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// RAII claim lease preventing concurrent in-flight payment debits for the same
/// composite order key across rapid clicks, remounts, or tab switches (`P2-35`).
#[derive(Debug)]
pub struct OrderPaymentClaimGuard {
    key: String,
}

impl Drop for OrderPaymentClaimGuard {
    fn drop(&mut self) {
        IN_FLIGHT_ORDER_PAYMENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Atomically claim exclusive in-flight payment ownership for `order_key`.
/// Returns `None` if a payment attempt for `order_key` is already in flight.
pub fn try_acquire_order_payment_claim(order_key: &str) -> Option<OrderPaymentClaimGuard> {
    let key = order_key.trim().to_string();
    if key.is_empty() {
        return None;
    }
    let mut guard = IN_FLIGHT_ORDER_PAYMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.insert(key.clone()) {
        Some(OrderPaymentClaimGuard { key })
    } else {
        None
    }
}

/// Returns `true` if a payment attempt for `order_key` currently holds an active claim lease.
pub fn is_order_payment_in_flight(order_key: &str) -> bool {
    let key = order_key.trim();
    if key.is_empty() {
        return false;
    }
    IN_FLIGHT_ORDER_PAYMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(key)
}

/// Clear all in-flight order payment claim leases (called on logout / account transition).
pub(super) fn clear_in_flight_order_payments() {
    IN_FLIGHT_ORDER_PAYMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Durable pre-debit state of a persisted `paylater:{order_key}` crash receipt (`P2-35`).
#[derive(Clone, Debug, PartialEq)]
pub enum ExistingPayLaterReceiptState {
    /// No persisted crash receipt exists for this order — safe to proceed.
    None,
    /// An interrupted `"in_flight"` attempt already exists — MUST surface as Ambiguous
    /// rather than overwriting and double-paying.
    InFlight(PersistedShopReceipt),
    /// A settled payment proof already exists locally — MUST resend proof instead of debiting again.
    Settled(PersistedShopReceipt),
}

/// Classify a persisted `paylater:{order_key}` receipt before debiting a wallet.
pub fn classify_existing_paylater_receipt(
    existing: Option<PersistedShopReceipt>,
) -> ExistingPayLaterReceiptState {
    match existing {
        None => ExistingPayLaterReceiptState::None,
        Some(rec) => {
            let trimmed = rec.proof.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("in_flight") {
                ExistingPayLaterReceiptState::InFlight(rec)
            } else {
                ExistingPayLaterReceiptState::Settled(rec)
            }
        }
    }
}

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

/// Single-flight serializer guarding `ShopDatabase` open / scope-transition reopen (`P0-19`).
static SHOP_DB_INIT_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Single-flight, account-scope-aware `ShopDatabase` opener & hydrator (`P0-19`).
///
/// Automatically opens or re-opens `SHOP_DB` whenever:
/// - `SHOP_DB` is `None` (initial boot or after logout/account switch), OR
/// - `SHOP_DB`'s opened `account_scope()` differs from `current_account_scope()`
///   (including `guest -> <pk16>`, `<pkA> -> <pkB>`, and `<pk16> -> guest`).
///
/// On any scope change, drops the previous handle, clears account-scoped in-memory
/// state (`BUYER_ORDERS`, `SELLER_ORDERS`, `CART_ITEMS`, `SHOPPER_PRESETS`,
/// `PROCESSED_ORDER_EVENTS`), resets `ORDERS_LOADED_FROM_DB` & `SHOP_INITIALIZED`,
/// opens the properly scoped `ShopDatabase`, and restores cart, orders, and encrypted
/// device-local shopper presets.
pub async fn ensure_shop_db_for_current_account() -> Result<Arc<ShopDatabase>> {
    ensure_shop_reset_hook_registered();
    let _guard = SHOP_DB_INIT_LOCK.lock().await;
    let has_rt = dioxus::core::Runtime::try_current().is_some();
    let target_scope = crate::stores::shop_database::current_account_scope();

    let existing = if has_rt {
        SHOP_DB.peek().clone()
    } else {
        None
    };
    if let Some(db) = existing.as_ref()
        && !crate::stores::shop_database::shop_db_needs_reopen(
            Some(db.account_scope()),
            &target_scope,
        )
    {
        if has_rt && !*SHOP_INITIALIZED.peek() {
            *SHOP_INITIALIZED.write() = true;
        }
        return Ok(db.clone());
    }

    let scope_changed = existing
        .as_ref()
        .is_some_and(|db| db.account_scope() != target_scope);
    if scope_changed {
        log::info!(
            "ShopDatabase account scope transitioned ({} -> {}); reopening scoped storage",
            existing.as_ref().map(|d| d.account_scope()).unwrap_or("none"),
            target_scope
        );
        use std::sync::atomic::Ordering;
        ORDERS_LOADED_FROM_DB.store(false, Ordering::SeqCst);
        PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        if has_rt {
            *SHOP_DB.write() = None;
            *SHOP_INITIALIZED.write() = false;
            BUYER_ORDERS.write().clear();
            SELLER_ORDERS.write().clear();
            CART_ITEMS.write().clear();
            *CART_TOTAL_SATS.write() = 0;
            *CART_TOTAL_GRAINS.write() = 0;
            *CART_TOTAL_BCH_SATS.write() = 0;
            super::presets::clear_shopper_presets_memory();
        }
    } else if has_rt {
        *SHOP_INITIALIZED.write() = false;
    }

    let db = ShopDatabase::new().await.map_err(|e| {
        format!("Failed to initialize shop database for scope {target_scope}: {e}")
    })?;
    let db_arc = Arc::new(db);
    if has_rt {
        *SHOP_DB.write() = Some(db_arc.clone());
        restore_persisted_cart();
    }
    match restore_orders_from_db(&db_arc).await {
        Ok(true) => {
            use std::sync::atomic::Ordering;
            ORDERS_LOADED_FROM_DB.store(true, Ordering::SeqCst);
            log::info!(
                "Orders restored from database for scope {}, flag set",
                db_arc.account_scope()
            );
        }
        Ok(false) => {
            log::debug!("Order restore skipped (no auth), will retry on auth");
        }
        Err(e) => {
            log::warn!("Failed to restore orders from database: {}", e);
        }
    }
    super::presets::load_device_local_shopper_presets_from_db(&db_arc).await;
    if has_rt {
        *SHOP_INITIALIZED.write() = true;
    }
    Ok(db_arc)
}

/// Ensure orders are loaded from the current account's `ShopDatabase` (call when auth
/// becomes available or after an account switch). Automatically re-opens `SHOP_DB` if
/// cleared on logout or still bound to a previous/guest scope (`P0-19`).
pub async fn ensure_orders_loaded() -> Result<()> {
    use std::sync::atomic::Ordering;
    let db = match ensure_shop_db_for_current_account().await {
        Ok(db) => db,
        Err(e) => {
            log::warn!("Cannot load shop orders — ShopDatabase unavailable: {e}");
            return Ok(());
        }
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

/// Initialize the shop store for the current account scope, restore persisted
/// cart/orders/presets, and hydrate cached NIP-09 commerce deletions into
/// `event_cache` for `nostr-ndb` parity (`P0-19`).
pub async fn init_shop_store() -> Result<()> {
    let target_scope = crate::stores::shop_database::current_account_scope();
    let already_ready = dioxus::core::Runtime::try_current().is_some()
        && *SHOP_INITIALIZED.peek()
        && SHOP_DB.peek().as_ref().is_some_and(|db| {
            !crate::stores::shop_database::shop_db_needs_reopen(
                Some(db.account_scope()),
                &target_scope,
            )
        });
    if already_ready {
        log::debug!("Shop store already initialized for scope {target_scope}");
        return Ok(());
    }
    log::info!("Initializing shop store for scope {target_scope}...");
    if let Err(e) = ensure_shop_db_for_current_account().await {
        log::warn!("{e}");
        if dioxus::core::Runtime::try_current().is_some() {
            restore_persisted_cart();
        }
    }
    super::feeds::hydrate_commerce_deletions_from_db().await;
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
    if dioxus::core::Runtime::try_current().is_some() {
        *BUYER_ORDERS.write() = buyer_orders;
        *SELLER_ORDERS.write() = seller_orders;
    }
    // Replay any durably stored rumors that may have arrived out of order prior to restart.
    if let Err(e) = sync::reconcile_persisted_order_rumors(db, &user_pubkey).await {
        log::warn!("Failed to reconcile persisted order rumors: {e}");
    }
    Ok(true)
}

/// Persist an order to `ShopDatabase` under its composite `(order_id, buyer_pubkey, merchant_pubkey)` key.
pub async fn persist_order(order: &ShopOrder) -> Result<()> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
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
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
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
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
    } else {
        None
    };
    match db.as_ref() {
        Some(db) => db.get_all_receipts().await,
        None => Ok(Vec::new()),
    }
}

/// Inspect `ShopDatabase` for an existing `paylater:{order_key}` crash receipt
/// BEFORE initiating a wallet debit (`P2-35`).
pub async fn inspect_existing_paylater_receipt(
    receipt_id: &str,
) -> Result<ExistingPayLaterReceiptState> {
    let receipts = load_crash_receipts().await?;
    let found = receipts.into_iter().find(|r| r.id == receipt_id);
    Ok(classify_existing_paylater_receipt(found))
}

/// Remove an interrupted `"in_flight"` crash receipt after the buyer explicitly
/// verifies their wallet did not debit and unlocks retry. NEVER deletes a settled proof.
pub async fn clear_interrupted_in_flight_receipt(receipt_id: &str) -> Result<bool> {
    match inspect_existing_paylater_receipt(receipt_id).await? {
        ExistingPayLaterReceiptState::InFlight(_) => {
            remove_crash_receipt(receipt_id).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Remove a crash-recovery payment receipt once checkout finishes cleanly.
pub async fn remove_crash_receipt(receipt_id: &str) -> Result<()> {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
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

/// Evaluate whether a consumed-proof owner lookup rejects `order_key_or_id` (fail-closed
/// on storage error or unavailability).
pub(crate) fn eval_consumed_proof_lookup_fail_closed(
    lookup: std::result::Result<Option<String>, String>,
    order_key_or_id: &str,
) -> bool {
    match lookup {
        Ok(None) => false,
        Ok(Some(owner)) => owner != order_key_or_id,
        Err(_) => true,
    }
}

/// Evaluate a scoped consumed-proof lookup against an order and the persisted order table,
/// rejecting cross-buyer bare-`order_id` collisions and returning `MigrateLegacy` ONLY when
/// a legacy bare `order_id` entry uniquely matches this exact `(order_id, buyer, merchant)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopedProofCheckOutcome {
    Allowed,
    MigrateLegacyToScoped,
    RejectedOrUnavailable,
}

pub(crate) fn evaluate_scoped_consumed_proof_owner(
    owner: Option<&str>,
    order: &ShopOrder,
    all_orders: Option<&[ShopOrder]>,
) -> ScopedProofCheckOutcome {
    let Some(owner) = owner else {
        return ScopedProofCheckOutcome::Allowed;
    };
    let scoped = composite_order_key_for_order(order);
    if owner == scoped {
        return ScopedProofCheckOutcome::Allowed;
    }
    // Legacy bare `order_id` entries (prior to composite `v2:` keys) are ONLY permitted to
    // migrate when the durable order table proves THIS exact `(order_id, buyer, merchant)`
    // is the sole recorded owner of that bare `order_id` — preventing cross-buyer replay.
    if !owner.starts_with("v2:") && owner == order.order_id {
        if let Some(orders) = all_orders {
            let matching_id: Vec<&ShopOrder> = orders
                .iter()
                .filter(|o| o.order_id == order.order_id)
                .collect();
            if matching_id.len() == 1
                && composite_order_key_for_order(matching_id[0]) == scoped
            {
                return ScopedProofCheckOutcome::MigrateLegacyToScoped;
            }
        }
        return ScopedProofCheckOutcome::RejectedOrUnavailable;
    }
    ScopedProofCheckOutcome::RejectedOrUnavailable
}

/// Check whether a verified payment proof fingerprint has already been consumed by a
/// different order (durable `ShopDatabase` check — fails CLOSED whenever `SHOP_DB` is
/// unavailable or errors so replays can never bypass verification).
pub async fn is_proof_consumed_by_other_order(fingerprint: &str, order_key_or_id: &str) -> bool {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
    } else {
        None
    };
    let Some(db) = db.as_ref() else {
        log::warn!(
            "Shop anti-replay DB unavailable while checking proof {fingerprint}; failing closed"
        );
        return true;
    };
    let lookup = db.get_consumed_proof_owner(fingerprint).await;
    if let Err(ref e) = lookup {
        log::warn!(
            "Shop anti-replay DB lookup error for proof {fingerprint} ({e}); failing closed"
        );
    }
    eval_consumed_proof_lookup_fail_closed(lookup, order_key_or_id)
}

/// Check whether a verified payment proof fingerprint has already been consumed by a
/// different scoped `(order_id, buyer_pubkey, merchant_pubkey)` order.
/// Fails CLOSED whenever `SHOP_DB` is unavailable/errors, and safely migrates legacy
/// bare-`order_id` records ONLY when uniquely owned by this exact scoped order.
pub(super) async fn is_proof_consumed_by_other_scoped_order(
    fingerprint: &str,
    order: &ShopOrder,
) -> bool {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
    } else {
        None
    };
    let Some(db) = db.as_ref() else {
        log::warn!(
            "Shop anti-replay DB unavailable for order {}; failing closed",
            order.order_id
        );
        return true;
    };
    let owner = match db.get_consumed_proof_owner(fingerprint).await {
        Ok(owner) => owner,
        Err(e) => {
            log::warn!(
                "Shop anti-replay DB read failed for order {} ({e}); failing closed",
                order.order_id
            );
            return true;
        }
    };
    let all_orders = if owner
        .as_deref()
        .is_some_and(|o| !o.starts_with("v2:") && o == order.order_id)
    {
        db.get_all_orders().await.ok()
    } else {
        None
    };
    match evaluate_scoped_consumed_proof_owner(
        owner.as_deref(),
        order,
        all_orders.as_deref(),
    ) {
        ScopedProofCheckOutcome::Allowed => false,
        ScopedProofCheckOutcome::MigrateLegacyToScoped => {
            let scoped = composite_order_key_for_order(order);
            if let Err(e) = db.record_consumed_proof(fingerprint, &scoped).await {
                log::warn!(
                    "Failed to migrate legacy consumed proof {fingerprint} to scoped key ({e}); failing closed"
                );
                return true;
            }
            false
        }
        ScopedProofCheckOutcome::RejectedOrUnavailable => true,
    }
}

/// Durably record a **verified** payment proof fingerprint against a scoped order key.
pub async fn record_consumed_proof_for_order(fingerprint: &str, order_key_or_id: &str) {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        let target_scope = crate::stores::shop_database::current_account_scope();
        let cached = SHOP_DB.peek().clone();
        if let Some(existing) = cached
            && !crate::stores::shop_database::shop_db_needs_reopen(
                Some(existing.account_scope()),
                &target_scope,
            )
        {
            Some(existing)
        } else {
            Box::pin(ensure_shop_db_for_current_account()).await.ok()
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_order(order_id: &str, buyer: &str, merchant: &str) -> ShopOrder {
        ShopOrder {
            order_id: order_id.to_string(),
            buyer_pubkey: buyer.to_string(),
            merchant_pubkey: merchant.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn consumed_proof_lookup_fails_closed_on_error_and_blocks_cross_buyer_legacy_bypass() {
        // Storage lookup errors fail CLOSED (`true`)
        assert!(eval_consumed_proof_lookup_fail_closed(
            Err("keyring locked".into()),
            "v2:a:m:ord-1"
        ));
        assert!(!eval_consumed_proof_lookup_fail_closed(Ok(None), "v2:a:m:ord-1"));
        assert!(!eval_consumed_proof_lookup_fail_closed(
            Ok(Some("v2:a:m:ord-1".into())),
            "v2:a:m:ord-1"
        ));
        assert!(eval_consumed_proof_lookup_fail_closed(
            Ok(Some("v2:b:m:ord-1".into())),
            "v2:a:m:ord-1"
        ));

        let buyer_a = "11".repeat(32);
        let buyer_b = "22".repeat(32);
        let merchant = "33".repeat(32);
        let order_a = mk_order("shared-id", &buyer_a, &merchant);
        let order_b = mk_order("shared-id", &buyer_b, &merchant);
        let scoped_a = composite_order_key_for_order(&order_a);

        // Same composite key -> Allowed
        assert_eq!(
            evaluate_scoped_consumed_proof_owner(Some(&scoped_a), &order_a, None),
            ScopedProofCheckOutcome::Allowed
        );
        // Different buyer with same bare order_id against composite owner -> Rejected
        assert_eq!(
            evaluate_scoped_consumed_proof_owner(Some(&scoped_a), &order_b, None),
            ScopedProofCheckOutcome::RejectedOrUnavailable
        );
        // Legacy bare `order_id` owner with ONLY buyer_a stored -> safe migration for buyer_a,
        // STRICT REJECTION for buyer_b (no cross-buyer `owner != order.order_id` bypass!)
        let only_a = vec![order_a.clone()];
        assert_eq!(
            evaluate_scoped_consumed_proof_owner(Some("shared-id"), &order_a, Some(&only_a)),
            ScopedProofCheckOutcome::MigrateLegacyToScoped
        );
        assert_eq!(
            evaluate_scoped_consumed_proof_owner(Some("shared-id"), &order_b, Some(&only_a)),
            ScopedProofCheckOutcome::RejectedOrUnavailable
        );
        // Ambiguous legacy bare `order_id` shared by two buyers -> BOTH rejected fail-closed
        let both = vec![order_a.clone(), order_b.clone()];
        assert_eq!(
            evaluate_scoped_consumed_proof_owner(Some("shared-id"), &order_a, Some(&both)),
            ScopedProofCheckOutcome::RejectedOrUnavailable
        );
    }

    #[test]
    fn p2_35_order_payment_claim_guard_is_exclusive_and_receipt_classifier_preserves_inflight() {
        let key = "v2:buyer_p2_35:merchant_p2_35:ord-unique-1";
        assert!(!is_order_payment_in_flight(key));

        {
            let guard = try_acquire_order_payment_claim(key).expect("first claim succeeds");
            assert!(is_order_payment_in_flight(key));
            assert!(
                try_acquire_order_payment_claim(key).is_none(),
                "concurrent duplicate claim for same order must fail closed"
            );
            drop(guard);
        }
        assert!(!is_order_payment_in_flight(key));
        assert!(try_acquire_order_payment_claim(key).is_some());

        // Empty key always fails closed.
        assert!(try_acquire_order_payment_claim("   ").is_none());

        // Clear hook releases leaked keys cleanly.
        let leaked = try_acquire_order_payment_claim("v2:b:m:ord-logout").unwrap();
        std::mem::forget(leaked);
        assert!(is_order_payment_in_flight("v2:b:m:ord-logout"));
        clear_in_flight_order_payments();
        assert!(!is_order_payment_in_flight("v2:b:m:ord-logout"));

        // Durable receipt classification: None vs InFlight vs Settled.
        assert_eq!(
            classify_existing_paylater_receipt(None),
            ExistingPayLaterReceiptState::None
        );
        let mk_rec = |proof: &str| PersistedShopReceipt {
            id: format!("paylater:{key}"),
            merchant_pubkey: "aa".repeat(32),
            merchant_name: String::new(),
            asset: "btc".to_string(),
            amount_minor: 10_000,
            proof_medium: "spark".to_string(),
            proof: proof.to_string(),
            reference: Some(key.to_string()),
            paid_at: 1_700_000_000,
        };
        assert!(matches!(
            classify_existing_paylater_receipt(Some(mk_rec("in_flight"))),
            ExistingPayLaterReceiptState::InFlight(_)
        ));
        assert!(matches!(
            classify_existing_paylater_receipt(Some(mk_rec(""))),
            ExistingPayLaterReceiptState::InFlight(_)
        ));
        assert!(matches!(
            classify_existing_paylater_receipt(Some(mk_rec(&"cd".repeat(32)))),
            ExistingPayLaterReceiptState::Settled(_)
        ));
    }
}
