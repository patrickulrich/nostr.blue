//! Cross-Platform Per-Account Shop Order, Rumor Log, Payment Receipt & Cart Database
//!
//! Persists scoped buyer and seller orders (keyed by composite `(order_id, buyer_pubkey,
//! merchant_pubkey)`), durable unwrapped NIP-17 commerce rumor logs (for deterministic
//! chronological `(created_at, rumor_id)` replay across restarts), crash-recovery payment
//! receipts (BTC, BCH, and Scruple), and encrypted device-local shopper presets isolated
//! per account pubkey so PII and payment proofs never leak across accounts on a shared device:
//! - Web: per-account IndexedDB (`nostr_blue_shop_<pk16>`, `DB_VERSION = 5` with
//!   object stores `"shop_orders"`, `"shop_receipts"`, `"shop_presets"` (legacy migration
//!   only), `"shop_consumed_proofs"`, `"shop_order_rumors"`, and `"shop_stock_decisions"`),
//!   plus WebCrypto AES-GCM-256 encrypted `platform::secure_storage`
//!   (`shop_presets_local_v1:<pk16>` and, when `cashu` is enabled, `shop_cashu_escrows_v1:<pk16>`).
//! - Native Desktop / Android: encrypted at rest via `platform::secure_storage`
//!   under per-account keys `shop_orders_v2:<pk16>`, `shop_order_rumors_v1:<pk16>`,
//!   `shop_receipts_v1:<pk16>`, `shop_consumed_proofs_v1:<pk16>`,
//!   `shop_stock_decisions_v1:<pk16>`, and `shop_presets_local_v1:<pk16>`.

use nostrblue_protocol::CompactSortExt;
use crate::stores::auth_store;
use crate::utils::nip99::{CartItem, ShopOrder};
use serde::{Deserialize, Serialize};

#[cfg(target_arch = "wasm32")]
use crate::platform::indexeddb::IdbKvDb;

#[cfg(target_arch = "wasm32")]
const DB_NAME_PREFIX: &str = "nostr_blue_shop_";
#[cfg(target_arch = "wasm32")]
const DB_VERSION: u32 = 5;
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_ORDERS: &str = "shop_orders";
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_RECEIPTS: &str = "shop_receipts";
#[cfg(target_arch = "wasm32")]
const STORE_SHOP_PRESETS: &str = "shop_presets";
#[cfg(target_arch = "wasm32")]
const STORE_CONSUMED_PROOFS: &str = "shop_consumed_proofs";
#[cfg(target_arch = "wasm32")]
const STORE_ORDER_RUMORS: &str = "shop_order_rumors";
#[cfg(target_arch = "wasm32")]
const STORE_STOCK_DECISIONS: &str = "shop_stock_decisions";

const PRESETS_BLOB_PREFIX: &str = "shop_presets_local_v1";
#[cfg(feature = "cashu")]
const CASHU_ESCROWS_BLOB_PREFIX: &str = "shop_cashu_escrows_v1";

#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ORDERS_BLOB_PREFIX: &str = "shop_orders_v2";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ORDER_RUMORS_BLOB_PREFIX: &str = "shop_order_rumors_v1";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_RECEIPTS_BLOB_PREFIX: &str = "shop_receipts_v1";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_CONSUMED_PROOFS_BLOB_PREFIX: &str = "shop_consumed_proofs_v1";
#[cfg(not(target_arch = "wasm32"))]
const NATIVE_STOCK_DECISIONS_BLOB_PREFIX: &str = "shop_stock_decisions_v1";

const CART_STORAGE_PREFIX: &str = "nostr_blue_shop_cart_v2";
#[cfg(target_arch = "wasm32")]
const DEVICE_LOCAL_PRESETS_KEY: &str = "active";

/// Canonical composite storage key scoping an order to `(order_id, buyer_pubkey, merchant_pubkey)`
/// so independent counterparties sharing an `order_id` can never collide or overwrite each other.
pub fn composite_order_key(order_id: &str, buyer_pubkey: &str, merchant_pubkey: &str) -> String {
    format!(
        "v2:{}:{}:{}",
        buyer_pubkey.trim().to_ascii_lowercase(),
        merchant_pubkey.trim().to_ascii_lowercase(),
        order_id.trim(),
    )
}

/// Compute the canonical composite storage key for a [`ShopOrder`].
pub fn composite_order_key_for_order(order: &ShopOrder) -> String {
    composite_order_key(&order.order_id, &order.buyer_pubkey, &order.merchant_pubkey)
}

/// Deterministic storage key for a persisted rumor within a scoped order.
pub fn order_rumor_record_key(order_key: &str, rumor_id: &str) -> String {
    format!(
        "{}::{}",
        order_key.trim(),
        rumor_id.trim().to_ascii_lowercase()
    )
}

/// Merchant's persisted per-item stock adjustment decision for an order line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StockAdjustmentDecision {
    /// Listing stock was decremented and republished (`kind:30402`).
    Applied,
    /// Merchant intentionally declined to adjust listing stock for this item.
    Declined,
    /// Listing was unavailable, unlimited, or unpublished when reviewed.
    Unpublished,
}

impl StockAdjustmentDecision {
    pub fn label(self) -> &'static str {
        match self {
            Self::Applied => "Stock Applied",
            Self::Declined => "Declined",
            Self::Unpublished => "Unpublished / Manual",
        }
    }
}

/// Persisted per-`(order_key, product_coord)` seller stock adjustment record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockDecisionRecord {
    pub order_key: String,
    pub order_id: String,
    pub product_coord: String,
    pub decision: StockAdjustmentDecision,
    pub ordered_quantity: u32,
    #[serde(default)]
    pub previous_stock: Option<u32>,
    #[serde(default)]
    pub new_stock: Option<u32>,
    #[serde(default)]
    pub shortfall: u32,
    #[serde(default)]
    pub listing_event_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub decided_at: u64,
}

/// Deterministic storage key scoping a stock decision to `(order_key, product_coord)`.
pub fn stock_decision_record_key(order_key: &str, product_coord: &str) -> String {
    format!(
        "{}::{}",
        order_key.trim(),
        product_coord.trim().to_ascii_lowercase()
    )
}

/// Buyer-local NUT-11 P2PK timelocked Cashu escrow reclaim metadata (persisted encrypted
/// at rest via `platform::secure_storage` and strictly gated on `feature = "cashu"`).
#[cfg(feature = "cashu")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuEscrowRecord {
    pub order_id: String,
    pub merchant_pubkey: String,
    pub mint_url: String,
    pub amount_sats: u64,
    /// Unix timestamp (seconds) after which the buyer's refund pubkey can reclaim proofs.
    pub locktime: u64,
    pub created_at: u64,
    #[serde(default)]
    pub buyer_refund_pubkey: String,
    #[serde(default)]
    pub merchant_p2pk_pubkey: String,
    /// Locked Cashu V4 token (`cashuB...`) or proof reference needed for expired reclaim.
    pub token_or_proof_ref: String,
    #[serde(default)]
    pub reclaimed: bool,
    #[serde(default)]
    pub reclaimed_at: Option<u64>,
}

#[cfg(feature = "cashu")]
impl CashuEscrowRecord {
    /// True once `now_secs` has reached or passed `locktime`.
    pub fn is_expired_at(&self, now_secs: u64) -> bool {
        now_secs >= self.locktime
    }

    /// True when the escrow is expired, has not yet been reclaimed, and retains token/proof material.
    pub fn can_reclaim_at(&self, now_secs: u64) -> bool {
        !self.reclaimed
            && !self.token_or_proof_ref.trim().is_empty()
            && self.is_expired_at(now_secs)
    }

    /// Seconds remaining until `locktime` (0 once expired).
    pub fn seconds_remaining_at(&self, now_secs: u64) -> u64 {
        self.locktime.saturating_sub(now_secs)
    }
}

/// Deterministic storage key scoping a buyer Cashu escrow record to `(order_id, merchant_pubkey)`.
#[cfg(feature = "cashu")]
pub fn cashu_escrow_record_key(order_id: &str, merchant_pubkey: &str) -> String {
    format!(
        "{}::{}",
        merchant_pubkey.trim().to_ascii_lowercase(),
        order_id.trim()
    )
}

fn order_matches_scope(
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

fn deduplicate_orders_by_composite_key(
    orders: impl IntoIterator<Item = ShopOrder>,
) -> Vec<ShopOrder> {
    let mut by_key: std::collections::HashMap<String, ShopOrder> = std::collections::HashMap::new();
    for order in orders {
        let key = composite_order_key_for_order(&order);
        by_key
            .entry(key)
            .and_modify(|prev| {
                if order.updated_at >= prev.updated_at {
                    *prev = order.clone();
                }
            })
            .or_insert(order);
    }
    let mut list: Vec<ShopOrder> = by_key.into_values().collect();
    list.sort_compact_by_key(|o| std::cmp::Reverse(o.updated_at));
    list
}

/// Durable unwrapped NIP-17 commerce rumor persisted per scoped order so order state
/// can be deterministically projected in `(created_at, rumor_id)` chronological order
/// across restarts regardless of relay arrival order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedOrderRumor {
    /// Canonical composite key from [`composite_order_key`].
    pub order_key: String,
    pub order_id: String,
    pub buyer_pubkey: String,
    pub merchant_pubkey: String,
    /// Lowercase hex rumor identifier.
    pub rumor_id: String,
    /// Rumor `created_at` Unix timestamp (seconds).
    pub created_at: u64,
    /// Authenticated sender pubkey (lowercase hex).
    pub sender_pubkey: String,
    /// Nostr rumor kind (e.g. `16` order message, `17` payment receipt).
    pub kind: u16,
    /// Serialized rumor JSON payload.
    pub rumor_json: String,
}

/// Sort persisted commerce rumors deterministically by `(created_at, rumor_id)` ascending.
pub fn sort_order_rumors_chronologically(rumors: &mut [PersistedOrderRumor]) {
    rumors.sort_compact_by(|a, b| {
        a.created_at.cmp(&b.created_at).then_with(|| {
            a.rumor_id
                .to_ascii_lowercase()
                .cmp(&b.rumor_id.to_ascii_lowercase())
        })
    });
}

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

static LAST_ACTIVE_CART_KEY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn account_scope_from_str(account: Option<&str>) -> Option<String> {
    account
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| pk.len() >= 16 && pk.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|pk| pk[..16].to_string())
}

fn active_account_scope() -> Option<String> {
    let pk = auth_store::get_pubkey();
    account_scope_from_str(pk.as_deref())
}

/// Active account scope identifier (`<pk16>` lowercase hex when logged in, or `"guest"`).
pub fn current_account_scope() -> String {
    active_account_scope().unwrap_or_else(|| "guest".to_string())
}

/// Pure scope-change predicate: returns `true` whenever `SHOP_DB` is closed (`None`)
/// or currently open for a different account scope than `target_scope` (e.g.
/// `guest -> <pk16>`, `<pkA> -> <pkB>`, or `<pk16> -> guest`).
pub fn shop_db_needs_reopen(open_scope: Option<&str>, target_scope: &str) -> bool {
    open_scope != Some(target_scope)
}

/// Deterministic per-account cart storage key for an explicit pubkey (or guest when `None`).
pub fn cart_storage_key_for_account(account: Option<&str>) -> String {
    match account_scope_from_str(account) {
        Some(scope) => format!("{CART_STORAGE_PREFIX}:{scope}"),
        None => format!("{CART_STORAGE_PREFIX}:guest"),
    }
}

fn cart_storage_key() -> String {
    match active_account_scope() {
        Some(scope) => format!("{CART_STORAGE_PREFIX}:{scope}"),
        None => format!("{CART_STORAGE_PREFIX}:guest"),
    }
}

fn record_last_active_cart_key(key: &str) {
    *LAST_ACTIVE_CART_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(key.to_string());
}

fn take_last_active_cart_key() -> Option<String> {
    LAST_ACTIVE_CART_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Compute the cart storage keys that should be deleted when logging out `account`.
/// Uses the explicit logged-out `account` pubkey (and any tracked non-guest active
/// key) so logging out an authenticated user never deletes `:guest` instead.
fn logout_cart_keys_to_delete(account: Option<&str>, last_active_key: Option<String>) -> Vec<String> {
    let mut keys = Vec::new();
    let guest_key = format!("{CART_STORAGE_PREFIX}:guest");
    if account_scope_from_str(account).is_some() {
        let explicit = cart_storage_key_for_account(account);
        keys.push(explicit.clone());
        if let Some(last) = last_active_key
            && last != explicit
            && last != guest_key
        {
            keys.push(last);
        }
    } else if let Some(last) = last_active_key {
        keys.push(last);
    } else {
        keys.push(guest_key);
    }
    keys
}

#[cfg(any(not(target_arch = "wasm32"), feature = "cashu"))]
fn decode_native_blob_map<T: serde::de::DeserializeOwned>(
    blob_key: &str,
    lookup: crate::platform::secure_storage::BlobLookup,
) -> Result<std::collections::HashMap<String, T>, String> {
    match lookup {
        crate::platform::secure_storage::BlobLookup::NotFound => {
            Ok(std::collections::HashMap::new())
        }
        crate::platform::secure_storage::BlobLookup::Error(e) => Err(format!(
            "Shop encrypted storage load failed ({blob_key}): {e}"
        )),
        crate::platform::secure_storage::BlobLookup::Found(json) => {
            if json.trim().is_empty() {
                return Ok(std::collections::HashMap::new());
            }
            serde_json::from_str(&json).map_err(|e| {
                format!("Shop encrypted storage corrupted ({blob_key}): {e}")
            })
        }
    }
}

/// Cross-platform per-account orders, rumor log, receipts, stock decisions & encrypted presets database.
#[derive(Debug)]
pub struct ShopDatabase {
    account_scope: String,
    presets_blob_key: String,
    #[cfg(feature = "cashu")]
    cashu_escrows_blob_key: String,
    #[cfg(target_arch = "wasm32")]
    db: IdbKvDb,
    #[cfg(not(target_arch = "wasm32"))]
    orders_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    rumors_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    receipts_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    consumed_proofs_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    stock_decisions_blob_key: String,
    #[cfg(not(target_arch = "wasm32"))]
    orders: tokio::sync::Mutex<std::collections::HashMap<String, ShopOrder>>,
    #[cfg(not(target_arch = "wasm32"))]
    rumors: tokio::sync::Mutex<std::collections::HashMap<String, PersistedOrderRumor>>,
    #[cfg(not(target_arch = "wasm32"))]
    receipts: tokio::sync::Mutex<std::collections::HashMap<String, PersistedShopReceipt>>,
    #[cfg(not(target_arch = "wasm32"))]
    consumed_proofs: tokio::sync::Mutex<std::collections::HashMap<String, String>>,
    #[cfg(not(target_arch = "wasm32"))]
    stock_decisions: tokio::sync::Mutex<std::collections::HashMap<String, StockDecisionRecord>>,
}

// IndexedDB's connection on wasm32 is single-threaded; sharing it behind an Arc
// in a GlobalSignal is safe on wasm32.
#[cfg(target_arch = "wasm32")]
unsafe impl Send for ShopDatabase {}
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for ShopDatabase {}

impl ShopDatabase {
    /// Account scope (`<pk16>` or `"guest"`) that this database handle was opened for.
    pub fn account_scope(&self) -> &str {
        &self.account_scope
    }

    pub async fn new() -> Result<Self, String> {
        let scope = current_account_scope();
        let presets_blob_key = format!("{PRESETS_BLOB_PREFIX}:{scope}");
        #[cfg(feature = "cashu")]
        let cashu_escrows_blob_key = format!("{CASHU_ESCROWS_BLOB_PREFIX}:{scope}");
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
                    STORE_ORDER_RUMORS,
                    STORE_STOCK_DECISIONS,
                ],
                &[],
            )
            .await
            .map_err(|e| format!("Failed to open shop database: {e}"))?;
            log::info!("Shop IndexedDB v{DB_VERSION} initialized for account scope {scope}");
            Ok(Self {
                account_scope: scope,
                presets_blob_key,
                #[cfg(feature = "cashu")]
                cashu_escrows_blob_key,
                db,
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let orders_blob_key = format!("{NATIVE_ORDERS_BLOB_PREFIX}:{scope}");
            let rumors_blob_key = format!("{NATIVE_ORDER_RUMORS_BLOB_PREFIX}:{scope}");
            let receipts_blob_key = format!("{NATIVE_RECEIPTS_BLOB_PREFIX}:{scope}");
            let consumed_proofs_blob_key =
                format!("{NATIVE_CONSUMED_PROOFS_BLOB_PREFIX}:{scope}");
            let stock_decisions_blob_key =
                format!("{NATIVE_STOCK_DECISIONS_BLOB_PREFIX}:{scope}");

            // Fail CLOSED on any secure_storage read error or corrupted JSON so a locked
            // keyring / transient I/O error can NEVER initialize an empty map that would
            // overwrite orders, rumors, receipts, or consumed_proofs on the next write.
            let raw_orders_map: std::collections::HashMap<String, ShopOrder> =
                decode_native_blob_map(
                    &orders_blob_key,
                    crate::platform::secure_storage::lookup_blob(&orders_blob_key).await,
                )?;
            // Transparently re-key any legacy bare `order_id` rows under composite keys
            // while keeping the newest revision on duplicate entries.
            let mut orders_map: std::collections::HashMap<String, ShopOrder> =
                std::collections::HashMap::with_capacity(raw_orders_map.len());
            for order in raw_orders_map.into_values() {
                let key = composite_order_key_for_order(&order);
                orders_map
                    .entry(key)
                    .and_modify(|prev| {
                        if order.updated_at >= prev.updated_at {
                            *prev = order.clone();
                        }
                    })
                    .or_insert(order);
            }

            let raw_rumors_map: std::collections::HashMap<String, PersistedOrderRumor> =
                decode_native_blob_map(
                    &rumors_blob_key,
                    crate::platform::secure_storage::lookup_blob(&rumors_blob_key).await,
                )?;
            let mut rumors_map: std::collections::HashMap<String, PersistedOrderRumor> =
                std::collections::HashMap::with_capacity(raw_rumors_map.len());
            for rumor in raw_rumors_map.into_values() {
                let key = order_rumor_record_key(&rumor.order_key, &rumor.rumor_id);
                rumors_map.insert(key, rumor);
            }

            let receipts_map: std::collections::HashMap<String, PersistedShopReceipt> =
                decode_native_blob_map(
                    &receipts_blob_key,
                    crate::platform::secure_storage::lookup_blob(&receipts_blob_key).await,
                )?;

            let consumed_proofs_map: std::collections::HashMap<String, String> =
                decode_native_blob_map(
                    &consumed_proofs_blob_key,
                    crate::platform::secure_storage::lookup_blob(&consumed_proofs_blob_key).await,
                )?;

            let stock_decisions_map: std::collections::HashMap<String, StockDecisionRecord> =
                decode_native_blob_map(
                    &stock_decisions_blob_key,
                    crate::platform::secure_storage::lookup_blob(&stock_decisions_blob_key).await,
                )?;

            log::info!(
                "Shop encrypted native storage initialized for scope {scope} ({} orders, {} rumors, {} receipts, {} consumed proofs, {} stock decisions)",
                orders_map.len(),
                rumors_map.len(),
                receipts_map.len(),
                consumed_proofs_map.len(),
                stock_decisions_map.len(),
            );
            Ok(Self {
                account_scope: scope,
                presets_blob_key,
                #[cfg(feature = "cashu")]
                cashu_escrows_blob_key,
                orders_blob_key,
                rumors_blob_key,
                receipts_blob_key,
                consumed_proofs_blob_key,
                stock_decisions_blob_key,
                orders: tokio::sync::Mutex::new(orders_map),
                rumors: tokio::sync::Mutex::new(rumors_map),
                receipts: tokio::sync::Mutex::new(receipts_map),
                consumed_proofs: tokio::sync::Mutex::new(consumed_proofs_map),
                stock_decisions: tokio::sync::Mutex::new(stock_decisions_map),
            })
        }
    }

    /// Save an order under its composite `(order_id, buyer_pubkey, merchant_pubkey)` key.
    pub async fn save_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.save_order_scoped(order).await
    }

    /// Persist an order keyed by composite `(order_id, buyer_pubkey, merchant_pubkey)`,
    /// migrating and removing any matching same-scope legacy bare `order_id` row.
    pub async fn save_order_scoped(&self, order: &ShopOrder) -> Result<(), String> {
        let key = composite_order_key_for_order(order);
        let legacy_key = order.order_id.trim();
        #[cfg(target_arch = "wasm32")]
        {
            let remove_legacy = !legacy_key.is_empty()
                && legacy_key != key
                && self
                    .db
                    .get_json::<ShopOrder>(STORE_SHOP_ORDERS, legacy_key)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|old| {
                        order_matches_scope(
                            &old,
                            &order.order_id,
                            &order.buyer_pubkey,
                            &order.merchant_pubkey,
                        )
                    });
            let mut writing = self.db.writing(&[STORE_SHOP_ORDERS])?;
            writing.put_json(STORE_SHOP_ORDERS, &key, order)?;
            if remove_legacy {
                writing.delete(STORE_SHOP_ORDERS, legacy_key)?;
            }
            writing.commit(STORE_SHOP_ORDERS).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut guard = self.orders.lock().await;
            let mut next = guard.clone();
            if !legacy_key.is_empty()
                && legacy_key != key
                && next.get(legacy_key).is_some_and(|old| {
                    order_matches_scope(
                        old,
                        &order.order_id,
                        &order.buyer_pubkey,
                        &order.merchant_pubkey,
                    )
                })
            {
                next.remove(legacy_key);
            }
            next.insert(key, order.clone());
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop orders: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.orders_blob_key, &json).await?;
            *guard = next;
            Ok(())
        }
    }

    /// Look up a single order by composite `(order_id, buyer_pubkey, merchant_pubkey)` key,
    /// falling back cleanly to a verified matching legacy bare-`order_id` row if present.
    pub async fn get_order_scoped(
        &self,
        order_id: &str,
        buyer_pubkey: &str,
        merchant_pubkey: &str,
    ) -> Result<Option<ShopOrder>, String> {
        let key = composite_order_key(order_id, buyer_pubkey, merchant_pubkey);
        let legacy_key = order_id.trim();
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(found) = self.db.get_json::<ShopOrder>(STORE_SHOP_ORDERS, &key).await? {
                return Ok(Some(found));
            }
            if !legacy_key.is_empty() && legacy_key != key {
                let legacy = self
                    .db
                    .get_json::<ShopOrder>(STORE_SHOP_ORDERS, legacy_key)
                    .await?;
                return Ok(legacy.filter(|o| {
                    order_matches_scope(o, order_id, buyer_pubkey, merchant_pubkey)
                }));
            }
            Ok(None)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.orders.lock().await;
            if let Some(found) = guard.get(&key) {
                return Ok(Some(found.clone()));
            }
            if !legacy_key.is_empty() && legacy_key != key {
                return Ok(guard
                    .get(legacy_key)
                    .filter(|o| order_matches_scope(o, order_id, buyer_pubkey, merchant_pubkey))
                    .cloned());
            }
            Ok(None)
        }
    }

    /// Delete a single scoped order by `(order_id, buyer_pubkey, merchant_pubkey)` (plus
    /// any matching same-scope legacy bare-`order_id` row).
    pub async fn delete_order_scoped(
        &self,
        order_id: &str,
        buyer_pubkey: &str,
        merchant_pubkey: &str,
    ) -> Result<(), String> {
        let key = composite_order_key(order_id, buyer_pubkey, merchant_pubkey);
        let legacy_key = order_id.trim();
        #[cfg(target_arch = "wasm32")]
        {
            let remove_legacy = !legacy_key.is_empty()
                && legacy_key != key
                && self
                    .db
                    .get_json::<ShopOrder>(STORE_SHOP_ORDERS, legacy_key)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|old| {
                        order_matches_scope(&old, order_id, buyer_pubkey, merchant_pubkey)
                    });
            let mut writing = self.db.writing(&[STORE_SHOP_ORDERS])?;
            writing.delete(STORE_SHOP_ORDERS, &key)?;
            if remove_legacy {
                writing.delete(STORE_SHOP_ORDERS, legacy_key)?;
            }
            writing.commit(STORE_SHOP_ORDERS).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut guard = self.orders.lock().await;
            let mut next = guard.clone();
            next.remove(&key);
            if !legacy_key.is_empty()
                && legacy_key != key
                && next.get(legacy_key).is_some_and(|old| {
                    order_matches_scope(old, order_id, buyer_pubkey, merchant_pubkey)
                })
            {
                next.remove(legacy_key);
            }
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop orders: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.orders_blob_key, &json).await?;
            *guard = next;
            Ok(())
        }
    }

    pub async fn get_all_orders(&self) -> Result<Vec<ShopOrder>, String> {
        #[cfg(target_arch = "wasm32")]
        {
            let raw: Vec<ShopOrder> = self.db.get_all_json(STORE_SHOP_ORDERS).await?;
            Ok(deduplicate_orders_by_composite_key(raw))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.orders.lock().await;
            Ok(deduplicate_orders_by_composite_key(guard.values().cloned()))
        }
    }

    pub async fn update_order(&self, order: &ShopOrder) -> Result<(), String> {
        self.save_order_scoped(order).await
    }

    /// Persist a single unwrapped NIP-17 commerce rumor idempotently under
    /// `(order_key, rumor_id)` for deterministic chronological order projection.
    pub async fn save_order_rumor(&self, rumor: &PersistedOrderRumor) -> Result<(), String> {
        let record_key = order_rumor_record_key(&rumor.order_key, &rumor.rumor_id);
        #[cfg(target_arch = "wasm32")]
        {
            self.db
                .put_json(STORE_ORDER_RUMORS, &record_key, rumor)
                .await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut guard = self.rumors.lock().await;
            let mut next = guard.clone();
            next.insert(record_key, rumor.clone());
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop order rumors: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.rumors_blob_key, &json).await?;
            *guard = next;
            Ok(())
        }
    }

    /// Check whether `(order_key, rumor_id)` is already present in the durable rumor log.
    pub async fn has_order_rumor(&self, order_key: &str, rumor_id: &str) -> Result<bool, String> {
        let record_key = order_rumor_record_key(order_key, rumor_id);
        #[cfg(target_arch = "wasm32")]
        {
            Ok(self.db.get(STORE_ORDER_RUMORS, &record_key).await?.is_some())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.rumors.lock().await;
            Ok(guard.contains_key(&record_key))
        }
    }

    /// Load all persisted commerce rumors for one scoped `order_key`, sorted
    /// deterministically by `(created_at, rumor_id)` ascending.
    pub async fn load_order_rumors_for_key(
        &self,
        order_key: &str,
    ) -> Result<Vec<PersistedOrderRumor>, String> {
        let target = order_key.trim();
        let mut list: Vec<PersistedOrderRumor> = {
            #[cfg(target_arch = "wasm32")]
            {
                let all: Vec<PersistedOrderRumor> = self.db.get_all_json(STORE_ORDER_RUMORS).await?;
                all.into_iter()
                    .filter(|r| r.order_key.trim() == target)
                    .collect()
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let guard = self.rumors.lock().await;
                guard
                    .values()
                    .filter(|r| r.order_key.trim() == target)
                    .cloned()
                    .collect()
            }
        };
        sort_order_rumors_chronologically(&mut list);
        Ok(list)
    }

    /// Load every persisted commerce rumor across all orders, sorted
    /// deterministically by `(created_at, rumor_id)` ascending.
    pub async fn load_all_order_rumors(&self) -> Result<Vec<PersistedOrderRumor>, String> {
        let mut list: Vec<PersistedOrderRumor> = {
            #[cfg(target_arch = "wasm32")]
            {
                self.db.get_all_json(STORE_ORDER_RUMORS).await?
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let guard = self.rumors.lock().await;
                guard.values().cloned().collect()
            }
        };
        sort_order_rumors_chronologically(&mut list);
        Ok(list)
    }

    /// Delete every persisted commerce rumor belonging to `order_key`.
    pub async fn delete_order_rumors(&self, order_key: &str) -> Result<(), String> {
        let target = order_key.trim();
        #[cfg(target_arch = "wasm32")]
        {
            let prefix = format!("{target}::");
            let keys = self.db.get_all_keys(STORE_ORDER_RUMORS).await?;
            let to_delete: Vec<String> = keys
                .into_iter()
                .filter(|k| k.starts_with(&prefix))
                .collect();
            if to_delete.is_empty() {
                return Ok(());
            }
            let mut writing = self.db.writing(&[STORE_ORDER_RUMORS])?;
            for k in &to_delete {
                writing.delete(STORE_ORDER_RUMORS, k)?;
            }
            writing.commit(STORE_ORDER_RUMORS).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut guard = self.rumors.lock().await;
            let mut next = guard.clone();
            let before = next.len();
            next.retain(|_, r| r.order_key.trim() != target);
            if next.len() == before {
                return Ok(());
            }
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop order rumors: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.rumors_blob_key, &json).await?;
            *guard = next;
            Ok(())
        }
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
            let mut guard = self.receipts.lock().await;
            let mut next = guard.clone();
            next.insert(receipt.id.clone(), receipt.clone());
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop receipts: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.receipts_blob_key, &json).await?;
            *guard = next;
            Ok(())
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
            let guard = self.receipts.lock().await;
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
            let mut guard = self.receipts.lock().await;
            let mut next = guard.clone();
            next.remove(receipt_id);
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize shop receipts: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.receipts_blob_key, &json).await?;
            *guard = next;
            Ok(())
        }
    }

    /// Save raw JSON for device-local-only shopper presets encrypted at rest via
    /// `platform::secure_storage` on ALL targets (WebCrypto AES-GCM-256 vault on Web
    /// WASM; OS keyring / Android Keystore ChaCha20-Poly1305 on native). Never writes
    /// plaintext shipping/contact PII into unencrypted IndexedDB.
    pub async fn save_device_local_presets_json(&self, json: &str) -> Result<(), String> {
        crate::platform::secure_storage::set_blob(&self.presets_blob_key, json).await?;
        #[cfg(target_arch = "wasm32")]
        {
            // Purge any legacy plaintext row from older Web IndexedDB schemas.
            let _ = self
                .db
                .delete(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                .await;
        }
        Ok(())
    }

    /// Load raw JSON for device-local-only shopper presets from encrypted
    /// `platform::secure_storage`. On Web WASM, transparently migrates any legacy
    /// plaintext IndexedDB entry into the encrypted WebCrypto vault and removes the
    /// plaintext row once encryption succeeds.
    pub async fn load_device_local_presets_json(&self) -> Result<Option<String>, String> {
        match crate::platform::secure_storage::lookup_blob(&self.presets_blob_key).await {
            crate::platform::secure_storage::BlobLookup::Found(json) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = self
                        .db
                        .delete(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                        .await;
                }
                Ok(Some(json))
            }
            crate::platform::secure_storage::BlobLookup::Error(e) => Err(e),
            crate::platform::secure_storage::BlobLookup::NotFound => {
                #[cfg(target_arch = "wasm32")]
                {
                    if let Some(legacy_json) = self
                        .db
                        .get(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                        .await?
                    {
                        match crate::platform::secure_storage::set_blob(
                            &self.presets_blob_key,
                            &legacy_json,
                        )
                        .await
                        {
                            Ok(()) => {
                                let _ = self
                                    .db
                                    .delete(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                                    .await;
                                log::info!(
                                    "Migrated legacy plaintext Web shopper presets into encrypted secure_storage"
                                );
                            }
                            Err(e) => {
                                log::warn!(
                                    "Could not yet migrate legacy Web shopper presets into encrypted secure_storage: {e}"
                                );
                            }
                        }
                        return Ok(Some(legacy_json));
                    }
                    Ok(None)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    Ok(None)
                }
            }
        }
    }

    /// Delete device-local shopper presets from encrypted secure storage (and any
    /// legacy plaintext Web IndexedDB entry).
    pub async fn clear_device_local_presets(&self) -> Result<(), String> {
        let _ = crate::platform::secure_storage::delete_blob(&self.presets_blob_key).await;
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self
                .db
                .delete(STORE_SHOP_PRESETS, DEVICE_LOCAL_PRESETS_KEY)
                .await;
        }
        Ok(())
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
            let guard = self.consumed_proofs.lock().await;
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
            let mut guard = self.consumed_proofs.lock().await;
            let mut next = guard.clone();
            next.insert(fingerprint.to_string(), order_id.to_string());
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize consumed shop proofs: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.consumed_proofs_blob_key, &json)
                .await?;
            *guard = next;
            Ok(())
        }
    }

    /// Persist a per-`(order_key, product_coord)` seller stock adjustment decision.
    pub async fn save_stock_decision(&self, record: &StockDecisionRecord) -> Result<(), String> {
        let key = stock_decision_record_key(&record.order_key, &record.product_coord);
        #[cfg(target_arch = "wasm32")]
        {
            self.db.put_json(STORE_STOCK_DECISIONS, &key, record).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut guard = self.stock_decisions.lock().await;
            let mut next = guard.clone();
            next.insert(key, record.clone());
            let json = serde_json::to_string(&next)
                .map_err(|e| format!("Failed to serialize stock decisions: {e}"))?;
            crate::platform::secure_storage::set_blob(&self.stock_decisions_blob_key, &json)
                .await?;
            *guard = next;
            Ok(())
        }
    }

    /// Look up the persisted stock decision for one `(order_key, product_coord)`.
    pub async fn get_stock_decision(
        &self,
        order_key: &str,
        product_coord: &str,
    ) -> Result<Option<StockDecisionRecord>, String> {
        let key = stock_decision_record_key(order_key, product_coord);
        #[cfg(target_arch = "wasm32")]
        {
            self.db.get_json(STORE_STOCK_DECISIONS, &key).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let guard = self.stock_decisions.lock().await;
            Ok(guard.get(&key).cloned())
        }
    }

    /// Load all persisted stock decisions belonging to a scoped `order_key`.
    pub async fn get_stock_decisions_for_order(
        &self,
        order_key: &str,
    ) -> Result<Vec<StockDecisionRecord>, String> {
        let target = order_key.trim();
        let mut list: Vec<StockDecisionRecord> = {
            #[cfg(target_arch = "wasm32")]
            {
                let all: Vec<StockDecisionRecord> =
                    self.db.get_all_json(STORE_STOCK_DECISIONS).await?;
                all.into_iter()
                    .filter(|r| r.order_key.trim() == target)
                    .collect()
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let guard = self.stock_decisions.lock().await;
                guard
                    .values()
                    .filter(|r| r.order_key.trim() == target)
                    .cloned()
                    .collect()
            }
        };
        list.sort_compact_by_key(|r| std::cmp::Reverse(r.decided_at));
        Ok(list)
    }

    /// Persist a buyer NUT-11 timelocked Cashu escrow reclaim record encrypted at rest
    /// via `platform::secure_storage` on all platforms.
    #[cfg(feature = "cashu")]
    pub async fn save_cashu_escrow(&self, record: &CashuEscrowRecord) -> Result<(), String> {
        let mut map: std::collections::HashMap<String, CashuEscrowRecord> =
            decode_native_blob_map(
                &self.cashu_escrows_blob_key,
                crate::platform::secure_storage::lookup_blob(&self.cashu_escrows_blob_key).await,
            )?;
        let key = cashu_escrow_record_key(&record.order_id, &record.merchant_pubkey);
        map.insert(key, record.clone());
        let json = serde_json::to_string(&map)
            .map_err(|e| format!("Failed to serialize Cashu escrow records: {e}"))?;
        crate::platform::secure_storage::set_blob(&self.cashu_escrows_blob_key, &json).await
    }

    /// Look up the buyer's Cashu escrow record for `(order_id, merchant_pubkey)`.
    #[cfg(feature = "cashu")]
    pub async fn get_cashu_escrow(
        &self,
        order_id: &str,
        merchant_pubkey: &str,
    ) -> Result<Option<CashuEscrowRecord>, String> {
        let map: std::collections::HashMap<String, CashuEscrowRecord> = decode_native_blob_map(
            &self.cashu_escrows_blob_key,
            crate::platform::secure_storage::lookup_blob(&self.cashu_escrows_blob_key).await,
        )?;
        let key = cashu_escrow_record_key(order_id, merchant_pubkey);
        Ok(map.get(&key).cloned())
    }

    /// Load all buyer Cashu escrow records for the active account, newest first.
    #[cfg(feature = "cashu")]
    pub async fn get_all_cashu_escrows(&self) -> Result<Vec<CashuEscrowRecord>, String> {
        let map: std::collections::HashMap<String, CashuEscrowRecord> = decode_native_blob_map(
            &self.cashu_escrows_blob_key,
            crate::platform::secure_storage::lookup_blob(&self.cashu_escrows_blob_key).await,
        )?;
        let mut list: Vec<CashuEscrowRecord> = map.into_values().collect();
        list.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
        Ok(list)
    }

    /// Mark an expired buyer Cashu escrow record as reclaimed.
    #[cfg(feature = "cashu")]
    pub async fn mark_cashu_escrow_reclaimed(
        &self,
        order_id: &str,
        merchant_pubkey: &str,
        reclaimed_at: u64,
    ) -> Result<Option<CashuEscrowRecord>, String> {
        let mut map: std::collections::HashMap<String, CashuEscrowRecord> =
            decode_native_blob_map(
                &self.cashu_escrows_blob_key,
                crate::platform::secure_storage::lookup_blob(&self.cashu_escrows_blob_key).await,
            )?;
        let key = cashu_escrow_record_key(order_id, merchant_pubkey);
        let Some(existing) = map.get_mut(&key) else {
            return Ok(None);
        };
        existing.reclaimed = true;
        existing.reclaimed_at = Some(reclaimed_at);
        let updated = existing.clone();
        let json = serde_json::to_string(&map)
            .map_err(|e| format!("Failed to serialize Cashu escrow records: {e}"))?;
        crate::platform::secure_storage::set_blob(&self.cashu_escrows_blob_key, &json).await?;
        Ok(Some(updated))
    }
}

/// Save shopping cart items to per-account local storage.
pub fn save_persisted_cart(items: &[CartItem]) {
    let key = cart_storage_key();
    record_last_active_cart_key(&key);
    if items.is_empty() {
        let _ = crate::platform::storage::delete(&key);
    } else if let Err(e) = crate::platform::storage::set(&key, &items) {
        log::debug!("Failed to persist shopping cart: {e}");
    }
}

/// Load persisted shopping cart items from per-account local storage.
pub fn load_persisted_cart() -> Vec<CartItem> {
    let key = cart_storage_key();
    record_last_active_cart_key(&key);
    crate::platform::storage::get(&key).unwrap_or_default()
}

/// Delete persisted cart storage for an explicit account (called from logout sync hook
/// with the logged-out pubkey, after `clear_auth()` has already cleared `AUTH_STATE`).
pub fn clear_persisted_cart_for_account(account: Option<&str>) {
    let last_key = take_last_active_cart_key();
    for key in logout_cart_keys_to_delete(account, last_key) {
        let _ = crate::platform::storage::delete(&key);
    }
}

/// Delete persisted cart storage for the currently active account (or last tracked key).
#[allow(dead_code)]
pub fn clear_persisted_cart() {
    let pk = auth_store::get_pubkey();
    clear_persisted_cart_for_account(pk.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_order(order_id: &str, buyer: &str, merchant: &str, updated_at: u64) -> ShopOrder {
        ShopOrder {
            order_id: order_id.to_string(),
            buyer_pubkey: buyer.to_string(),
            merchant_pubkey: merchant.to_string(),
            updated_at,
            ..Default::default()
        }
    }

    #[test]
    fn composite_order_key_normalizes_case_and_isolates_counterparties() {
        let k1 = composite_order_key("ord-1", "AABB", "CCDD");
        let k2 = composite_order_key("ord-1", "aabb", "ccdd");
        let k3 = composite_order_key("ord-1", "eeee", "ccdd");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_eq!(k1, "v2:aabb:ccdd:ord-1");
    }

    #[test]
    fn deduplicate_orders_preserves_distinct_buyers_sharing_order_id() {
        let buyer_a_old = sample_order("dup-1", "aaaa", "mmmm", 100);
        let buyer_a_new = sample_order("dup-1", "AAAA", "mmmm", 200);
        let buyer_b = sample_order("dup-1", "bbbb", "mmmm", 150);

        let deduped = deduplicate_orders_by_composite_key([buyer_a_old, buyer_b, buyer_a_new]);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].updated_at, 200);
        assert_eq!(deduped[0].buyer_pubkey, "AAAA");
        assert_eq!(deduped[1].updated_at, 150);
        assert_eq!(deduped[1].buyer_pubkey, "bbbb");
    }

    #[test]
    fn sort_order_rumors_chronologically_orders_by_timestamp_then_id() {
        let key = composite_order_key("ord-9", "1111", "2222");
        let mk = |rumor_id: &str, created_at: u64| PersistedOrderRumor {
            order_key: key.clone(),
            order_id: "ord-9".to_string(),
            buyer_pubkey: "1111".to_string(),
            merchant_pubkey: "2222".to_string(),
            rumor_id: rumor_id.to_string(),
            created_at,
            sender_pubkey: "1111".to_string(),
            kind: 16,
            rumor_json: "{}".to_string(),
        };
        let mut rumors = vec![mk("ffff", 200), mk("bbbb", 100), mk("aaaa", 100)];
        sort_order_rumors_chronologically(&mut rumors);
        let ids: Vec<&str> = rumors.iter().map(|r| r.rumor_id.as_str()).collect();
        assert_eq!(ids, vec!["aaaa", "bbbb", "ffff"]);
        assert_eq!(
            order_rumor_record_key(&key, "AAAA"),
            format!("{key}::aaaa")
        );
    }

    #[test]
    fn logout_cart_keys_targets_logged_out_account_not_guest() {
        let user_pk = "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";
        let expected_user_key = format!("{CART_STORAGE_PREFIX}:aabbccddeeff0011");
        assert_eq!(cart_storage_key_for_account(Some(user_pk)), expected_user_key);
        assert_eq!(
            cart_storage_key_for_account(None),
            format!("{CART_STORAGE_PREFIX}:guest")
        );

        // When logout passes explicit outgoing pubkey after clear_auth(), delete ONLY that
        // user's key — never `:guest`.
        let keys = logout_cart_keys_to_delete(
            Some(user_pk),
            Some(format!("{CART_STORAGE_PREFIX}:guest")),
        );
        assert_eq!(keys, vec![expected_user_key.clone()]);

        // When logout has no explicit pubkey, fall back to the tracked active account key
        // rather than blindly deleting `:guest`.
        let tracked = logout_cart_keys_to_delete(None, Some(expected_user_key.clone()));
        assert_eq!(tracked, vec![expected_user_key]);

        // Only delete `:guest` when neither explicit pubkey nor tracked key is present.
        let guest_only = logout_cart_keys_to_delete(None, None);
        assert_eq!(guest_only, vec![format!("{CART_STORAGE_PREFIX}:guest")]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn decode_native_blob_map_fails_closed_on_error_and_corruption() {
        use crate::platform::secure_storage::BlobLookup;

        let empty: std::collections::HashMap<String, String> =
            decode_native_blob_map("shop:orders:test", BlobLookup::NotFound).unwrap();
        assert!(empty.is_empty());

        let blank: std::collections::HashMap<String, String> =
            decode_native_blob_map("shop:orders:test", BlobLookup::Found("   ".into())).unwrap();
        assert!(blank.is_empty());

        let valid: std::collections::HashMap<String, String> = decode_native_blob_map(
            "shop:proofs:test",
            BlobLookup::Found(r#"{"ln:abc":"v2:b:m:o1"}"#.into()),
        )
        .unwrap();
        assert_eq!(valid.get("ln:abc").map(String::as_str), Some("v2:b:m:o1"));

        // BlobLookup::Error MUST fail closed (never silently return an empty map!)
        let io_err = decode_native_blob_map::<String>(
            "shop:proofs:test",
            BlobLookup::Error("keyring locked".into()),
        );
        assert!(io_err.is_err());

        // Corrupted JSON MUST fail closed (never silently wipe durable records!)
        let corrupt = decode_native_blob_map::<String>(
            "shop:orders:test",
            BlobLookup::Found("{not valid json".into()),
        );
        assert!(corrupt.is_err());
    }

    #[test]
    fn shop_db_scope_reopen_detects_guest_to_login_and_account_switch() {
        let pk_a = "1111111122222222333333334444444455555555666666667777777788888888";
        let pk_b = "aaaaaaaabbbbbbbbccccccccddddddddeeeeeeeeffffffff0000000011111111";
        let scope_a = account_scope_from_str(Some(pk_a)).expect("scope a");
        let scope_b = account_scope_from_str(Some(pk_b)).expect("scope b");
        assert_eq!(scope_a, "1111111122222222");
        assert_eq!(scope_b, "aaaaaaaabbbbbbbb");

        // Uninitialized -> must open
        assert!(shop_db_needs_reopen(None, "guest"));
        assert!(shop_db_needs_reopen(None, &scope_a));
        // Guest -> Login transition MUST re-open under authenticated account scope
        assert!(shop_db_needs_reopen(Some("guest"), &scope_a));
        // Account A -> Account B switch MUST re-open under Account B scope
        assert!(shop_db_needs_reopen(Some(&scope_a), &scope_b));
        // Logout (Account A -> guest) MUST re-open
        assert!(shop_db_needs_reopen(Some(&scope_a), "guest"));
        // Matching scope is idempotent (no reopen)
        assert!(!shop_db_needs_reopen(Some("guest"), "guest"));
        assert!(!shop_db_needs_reopen(Some(&scope_a), &scope_a));
    }

    #[test]
    fn stock_decision_record_key_normalizes_product_coord() {
        let order_key = composite_order_key("ord-42", "aaaa", "bbbb");
        let k1 = stock_decision_record_key(&order_key, "30402:BBBB:Widget-1");
        let k2 = stock_decision_record_key(&order_key, "30402:bbbb:widget-1");
        assert_eq!(k1, k2);
        assert!(k1.starts_with(&order_key));
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn cashu_escrow_locktime_expiry_and_reclaim_eligibility() {
        let mut record = CashuEscrowRecord {
            order_id: "ord-escrow-1".to_string(),
            merchant_pubkey: "bbbb".repeat(16),
            mint_url: "https://mint.example.com".to_string(),
            amount_sats: 25_000,
            locktime: 1_750_604_800,
            created_at: 1_750_000_000,
            buyer_refund_pubkey: format!("02{}", "aa".repeat(32)),
            merchant_p2pk_pubkey: format!("02{}", "bb".repeat(32)),
            token_or_proof_ref: "cashuBo2F0...".to_string(),
            reclaimed: false,
            reclaimed_at: None,
        };

        // Before locktime: active, not expired, not reclaimable.
        assert!(!record.is_expired_at(1_750_604_799));
        assert!(!record.can_reclaim_at(1_750_604_799));
        assert_eq!(record.seconds_remaining_at(1_750_604_700), 100);

        // At locktime: expired and eligible for buyer reclaim.
        assert!(record.is_expired_at(1_750_604_800));
        assert!(record.can_reclaim_at(1_750_604_800));
        assert_eq!(record.seconds_remaining_at(1_750_604_800), 0);

        // After reclaim: no longer eligible for duplicate reclaim.
        record.reclaimed = true;
        record.reclaimed_at = Some(1_750_605_000);
        assert!(record.is_expired_at(1_750_605_000));
        assert!(!record.can_reclaim_at(1_750_605_000));

        // Empty token ref cannot be reclaimed even when expired.
        record.reclaimed = false;
        record.token_or_proof_ref.clear();
        assert!(!record.can_reclaim_at(1_750_605_000));
    }
}
