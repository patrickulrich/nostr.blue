//! Shop Store
//!
//! Handles NIP-99 / Open Markets v2 Marketplace state:
//! - O(1) `GlobalEntityStore` registries (`PRODUCTS_STORE`, `SHIPPING_STORE`,
//!   `PRODUCT_REVIEWS_STORE`, `EVENT_MARKETS_STORE`) + `GlobalMemo<usize>` badges
//! - `feeds`: DB-first SWR, local FTS, `PerRelayFetchReport` freshness, NIP-40/NIP-09 filtering,
//!   streaming NIP-50 search, viewport review micro-batching, and NIP-77 seller catalog sync
//! - `authority`: live checkout pre-flight verification (including indexer `10050` checks)
//! - `presets`: NIP-44 encrypted shopper presets (with device-local opt-out)
//! - `analytics`: pure `7d|30d|90d|1y` chart buckets, 5-check readiness, buyer trust evidence
//! - `cart`, `events`, `filters`, `nip15`, `orders/`

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
type Result<T> = std::result::Result<T, String>;
use crate::platform::timestamp::now_secs;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::shop_database::ShopDatabase;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{
    parse_collection, parse_product, parse_review, parse_shipping, CartItem, OrderItem,
    OrderMessageType, OrderPaymentOption, OrderStatus, Product, ProductCollection, ProductFormat,
    ProductReview, ProductShippingAdjustments, ProductType, ProductVisibility, ShippingOption,
    ShippingPolicyTable, ShippingService, ShippingStatus, ShopOrder, KIND_COLLECTION,
    KIND_ORDER_MESSAGE, KIND_PAYMENT_RECEIPT, KIND_PRODUCT, KIND_REVIEW, KIND_SHIPPING,
};
use nostrblue_protocol::nip99_commerce::{
    build_commerce_deletion_tags, build_shipping_policy_tags, currency_fraction_digits,
    format_market_price, is_valid_currency_code, normalize_coordinate,
    normalize_currency_identity, parse_dimensions_cm, parse_product_coordinate,
    sanitize_commerce_http_url, validate_amount_for_currency, weight_to_grams,
    CommerceDeletionTarget, DeletionCandidate, ProductShippingOptionRef, SHIPPING_POLICY_DTAG,
    WIRE_TAG_SHIPPING_ADJUSTMENTS,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;

pub mod analytics;
pub mod authority;
mod cart;
mod events;
pub mod feeds;
mod filters;
mod nip15;
mod orders;
pub mod presets;

#[allow(unused_imports)]
pub use analytics::*;
#[allow(unused_imports)]
pub use authority::*;
pub use cart::*;
pub use events::*;
pub use feeds::*;
pub use filters::*;
pub use nip15::*;
pub use orders::*;
pub use presets::*;

const PRODUCT_STORE_CAP: usize = 2_048;
const SHIPPING_STORE_CAP: usize = 512;
const REVIEWS_STORE_CAP: usize = 1_024;
const EVENT_MARKETS_STORE_CAP: usize = 256;
const PRODUCT_CACHE_SIZE: usize = 500;
const SHIPPING_CACHE_SIZE: usize = 100;
const PROCESSED_EVENTS_CACHE_SIZE: usize = 1_000;

/// Reactive per-product review aggregate stored in [`PRODUCT_REVIEWS_STORE`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReviewSummaryBucket {
    pub reviews: Vec<ProductReview>,
    pub average_score: Option<f64>,
}

/// Canonical NIP-01 comparator for replaceable/addressable events sharing the
/// same `(kind, pubkey, d_tag)`.
///
/// Higher `created_at` wins; when `created_at` is equal, the lexicographically
/// **lowest** `event_id` wins (`(created_at, Reverse(event_id_lower))`).
pub fn compare_replaceable(
    a_ts: u64,
    a_id: &str,
    b_ts: u64,
    b_id: &str,
) -> std::cmp::Ordering {
    a_ts.cmp(&b_ts).then_with(|| {
        b_id.trim()
            .to_ascii_lowercase()
            .cmp(&a_id.trim().to_ascii_lowercase())
    })
}

/// Returns `true` if `candidate` strictly supersedes `existing` under NIP-01
/// replaceable/addressable ordering (`created_at` descending, then lowest `event_id`).
pub fn is_newer_replaceable(
    candidate_ts: u64,
    candidate_id: &str,
    existing_ts: u64,
    existing_id: &str,
) -> bool {
    compare_replaceable(candidate_ts, candidate_id, existing_ts, existing_id)
        == std::cmp::Ordering::Greater
}

/// Returns `true` if `candidate` strictly supersedes `existing` under NIP-01
/// replaceable/addressable ordering (`created_at` descending, then lowest `event_id`).
pub fn is_newer_replaceable_event(candidate: &NostrEvent, existing: &NostrEvent) -> bool {
    (candidate.created_at, std::cmp::Reverse(candidate.id))
        > (existing.created_at, std::cmp::Reverse(existing.id))
}

/// Format an integer minor-unit amount using currency-aware decimal precision:
/// - 0 decimals for `SATS`/`SAT`/`GRAINS`/`BCH-SAT`/`JPY` (and other zero-decimal currencies)
/// - up to 8 trimmed decimals for `BTC`/`BCH`/`XSL` (integer-exact)
/// - 2 decimals for standard fiat (`USD`, `EUR`, etc.).
pub fn format_minor_amount_for_currency(amount_minor: u64, currency: &str) -> String {
    let code = normalize_currency_identity(currency);
    let display_code = if code.is_empty() {
        "USD".to_string()
    } else {
        code
    };
    let digits = currency_fraction_digits(&display_code);
    match digits {
        0 => format_market_price(amount_minor as f64, &display_code),
        8 => {
            let whole = amount_minor / 100_000_000;
            let frac = amount_minor % 100_000_000;
            if frac == 0 {
                format!("{whole} {display_code}")
            } else {
                let frac_full = format!("{frac:08}");
                let frac_trimmed = frac_full.trim_end_matches('0');
                format!("{whole}.{frac_trimmed} {display_code}")
            }
        }
        _ => {
            let scale = 10_f64.powi(digits as i32);
            format_market_price(amount_minor as f64 / scale, &display_code)
        }
    }
}

/// Filter invalid/self reviews and deduplicate addressable Kind-31555 reviews per
/// `(reviewer_pubkey, d_tag)` using strict NIP-01 `(created_at, Reverse(event_id))`
/// winner ordering (`P1-118`, `CM-READ-08`).
pub fn dedup_and_filter_reviews(reviews: Vec<ProductReview>) -> Vec<ProductReview> {
    let mut by_key: HashMap<(String, String), ProductReview> = HashMap::new();
    for r in reviews {
        if parse_product_coordinate(&r.product_coordinate).is_none() || r.is_self_review() {
            continue;
        }
        let key = (r.reviewer_pubkey.trim().to_ascii_lowercase(), r.d_tag.clone());
        by_key
            .entry(key)
            .and_modify(|prev| {
                if is_newer_replaceable(r.created_at, &r.event_id, prev.created_at, &prev.event_id)
                {
                    *prev = r.clone();
                }
            })
            .or_insert(r);
    }
    let mut deduped: Vec<ProductReview> = by_key.into_values().collect();
    deduped.sort_compact_by(|a, b| {
        compare_replaceable(b.created_at, &b.event_id, a.created_at, &a.event_id)
    });
    deduped
}

impl ReviewSummaryBucket {
    pub fn from_reviews(reviews: Vec<ProductReview>) -> Self {
        let reviews = dedup_and_filter_reviews(reviews);
        let average_score = if reviews.is_empty() {
            None
        } else {
            let sum: f64 = reviews.iter().map(|r| r.total_score()).sum();
            Some(sum / reviews.len() as f64)
        };
        Self {
            reviews,
            average_score,
        }
    }
}

/// O(1) reactive product registry keyed by lowercase `30402:<pubkey>:<d>`.
pub static PRODUCTS_STORE: GlobalEntityStore<String, Product> =
    Global::new(|| EntityMap::new(PRODUCT_STORE_CAP));

/// O(1) reactive shipping registry keyed by lowercase `30406:<pubkey>:<d>`.
pub static SHIPPING_STORE: GlobalEntityStore<String, ShippingOption> =
    Global::new(|| EntityMap::new(SHIPPING_STORE_CAP));

/// O(1) reactive review summary registry keyed by lowercase `30402:<pubkey>:<d>`.
pub static PRODUCT_REVIEWS_STORE: GlobalEntityStore<String, ReviewSummaryBucket> =
    Global::new(|| EntityMap::new(REVIEWS_STORE_CAP));

/// O(1) reactive Event Markets registry keyed by lowercase `30409:<org>:<d>`.
pub static EVENT_MARKETS_STORE: GlobalEntityStore<String, EventMarketBundle> =
    Global::new(|| EntityMap::new(EVENT_MARKETS_STORE_CAP));

/// Legacy non-reactive product mirror (safe off-runtime & unit tests, keyed by naddr).
pub static PRODUCTS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Product>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PRODUCT_CACHE_SIZE).unwrap()))
    });

/// Whether the shop store has been initialized.
pub static SHOP_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Default-on toggle to fan out public commerce writes (`30402`/`30405`/`30406`/`30409`/
/// `3841`/`30410`/`31555` + NIP-09 `kind 5`) to `specialty::resolve_marketplace_relay_urls()`
/// in addition to the user's NIP-65 WRITE relays.
pub static COMMERCE_RELAY_FANOUT: GlobalSignal<bool> = GlobalSignal::new(|| true);

/// Legacy non-reactive shipping mirror (keyed by naddr or coordinate).
pub static SHIPPING_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, ShippingOption>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(SHIPPING_CACHE_SIZE).unwrap()))
});

/// Legacy non-reactive reviews mirror (keyed by lowercase product coordinate).
pub static REVIEWS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, Vec<ProductReview>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Shared Web of Trust check used across all `/marketplace` views (single source of truth).
pub fn is_wot_trusted(pk: &str) -> bool {
    if !wot_store::is_wot_active() {
        return true;
    }
    let verdict = wot_store::get_trust_snapshot(pk).verdict(wot_store::configured_min_score());
    matches!(
        verdict,
        TrustVerdict::SelfUser
            | TrustVerdict::DirectFollow { .. }
            | TrustVerdict::SecondHop { .. }
            | TrustVerdict::Nip85Trusted { .. }
    )
}

/// Publish a public commerce event via `publish_queue`, fanning out to specialty
/// marketplace relays ∪ user NIP-65 WRITE relays when [`COMMERCE_RELAY_FANOUT`] is enabled.
pub async fn publish_commerce_builder(builder: EventBuilder) -> Result<NostrEvent> {
    let fanout = if dioxus::core::Runtime::try_current().is_some() {
        *COMMERCE_RELAY_FANOUT.peek()
    } else {
        true
    };
    if fanout {
        let commerce_urls = crate::stores::relay::specialty::resolve_marketplace_relay_urls();
        crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
            builder,
            crate::stores::publish_queue::types::QueueEventType::Shop,
            &commerce_urls,
        )
        .await
    } else {
        crate::stores::publish_queue::enqueue_builder(
            builder,
            crate::stores::publish_queue::types::QueueEventType::Shop,
        )
        .await
    }
}

/// Brainstorm-recommended trusted marketplace merchants (ranked order only,
/// never raw floating-point scores).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrustedMerchantsSnapshot {
    pub ordered_pubkeys: Vec<String>,
    pub rank_by_pubkey: HashMap<String, usize>,
    pub personalized: bool,
}

const TRUSTED_MERCHANTS_TTL: Duration = Duration::from_secs(15 * 60);

static TRUSTED_MERCHANTS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, (universal_time::Instant, TrustedMerchantsSnapshot)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Fetch Brainstorm-recommended trusted marketplace merchants.
pub async fn fetch_trusted_merchants(
    topic: Option<&str>,
    limit: usize,
    user_initiated: bool,
) -> Result<TrustedMerchantsSnapshot> {
    if !crate::services::search::brainstorm_observer::is_brainstorm_wot_enabled() {
        return Ok(TrustedMerchantsSnapshot::default());
    }
    let clean_topic = topic.map(str::trim).filter(|t| !t.is_empty());
    let cache_key = format!(
        "{}:{}",
        clean_topic.map(|t| t.to_ascii_lowercase()).unwrap_or_default(),
        limit
    );
    {
        let guard = TRUSTED_MERCHANTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((fetched_at, snapshot)) = guard.get(&cache_key)
            && fetched_at.elapsed() < TRUSTED_MERCHANTS_TTL
        {
            return Ok(snapshot.clone());
        }
    }

    let obs =
        crate::services::search::brainstorm_observer::resolve_effective_observer(user_initiated)
            .await;
    let pov = obs.ore_pov();
    let outcome = crate::services::brainstorm::recommend_merchants(
        clean_topic,
        limit,
        pov,
        user_initiated,
    )
    .await
    .map_err(|e| e.to_string())?;

    if outcome.pov_unprovisioned
        && let Some(user_hex) = pov
    {
        crate::services::search::brainstorm_observer::mark_pov_unprovisioned(user_hex);
    }

    let mut ordered_pubkeys = Vec::with_capacity(outcome.data.results.len());
    let mut rank_by_pubkey = HashMap::with_capacity(outcome.data.results.len());
    for entry in outcome.data.results {
        let hex = entry.pubkey.to_ascii_lowercase();
        if !rank_by_pubkey.contains_key(&hex) {
            let idx = ordered_pubkeys.len();
            rank_by_pubkey.insert(hex.clone(), idx);
            ordered_pubkeys.push(hex);
        }
    }

    let prefetch_list: Vec<String> = ordered_pubkeys.iter().take(24).cloned().collect();
    if !prefetch_list.is_empty() {
        spawn(async move {
            let _ = crate::stores::profiles::fetch_profiles_batch(prefetch_list).await;
        });
    }

    let snapshot = TrustedMerchantsSnapshot {
        ordered_pubkeys,
        rank_by_pubkey,
        personalized: outcome.used_pov,
    };
    TRUSTED_MERCHANTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cache_key, (universal_time::Instant::now(), snapshot.clone()));
    Ok(snapshot)
}

/// Shopping cart items (local, persisted per account).
pub static CART_ITEMS: GlobalSignal<Vec<CartItem>> = GlobalSignal::new(Vec::new);

/// Cart total in sats (computed from Bitcoin/fiat items).
pub static CART_TOTAL_SATS: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Cart total in Scruple grains (never cross-converted with sats).
pub static CART_TOTAL_GRAINS: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Cart total in Bitcoin Cash satoshis (never cross-converted with BTC sats).
pub static CART_TOTAL_BCH_SATS: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Orders where current user is the buyer.
pub static BUYER_ORDERS: GlobalSignal<Vec<ShopOrder>> = GlobalSignal::new(Vec::new);

/// Orders where current user is the merchant/seller.
pub static SELLER_ORDERS: GlobalSignal<Vec<ShopOrder>> = GlobalSignal::new(Vec::new);

/// Short-circuiting header badge counts (`GlobalMemo` only re-renders `ShopHeader` when count changes).
pub static CART_TOTAL_ITEMS: GlobalMemo<usize> = Memo::global(|| {
    CART_ITEMS
        .read()
        .iter()
        .map(|item| item.quantity as usize)
        .sum()
});

pub static BUYER_ACTIVE_ORDERS_COUNT: GlobalMemo<usize> = Memo::global(|| {
    BUYER_ORDERS
        .read()
        .iter()
        .filter(|o| o.status.is_active())
        .count()
});

pub static SELLER_ACTION_COUNT: GlobalMemo<usize> = Memo::global(|| {
    SELLER_ORDERS
        .read()
        .iter()
        .filter(|o| {
            matches!(
                o.seller_queue(),
                crate::utils::nip99::SellerOrderQueue::PaidFulfill
                    | crate::utils::nip99::SellerOrderQueue::VerifyPayment
                    | crate::utils::nip99::SellerOrderQueue::UnpaidReview
            )
        })
        .count()
});

/// Database handle for order & receipt persistence.
pub static SHOP_DB: GlobalSignal<Option<Arc<ShopDatabase>>> = GlobalSignal::new(|| None);

/// Processed gift wrap event IDs to prevent duplicate order message processing.
pub static PROCESSED_ORDER_EVENTS: std::sync::LazyLock<std::sync::Mutex<LruCache<String, ()>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(PROCESSED_EVENTS_CACHE_SIZE).unwrap(),
        ))
    });

/// Flag to track if orders have been loaded from DB for this session.
static ORDERS_LOADED_FROM_DB: AtomicBool = AtomicBool::new(false);

/// Current user's products (for Seller Studio).
pub static MY_PRODUCTS: GlobalSignal<Vec<Product>> = GlobalSignal::new(Vec::new);

/// Current user's collections (Kind 30405).
pub static MY_COLLECTIONS: GlobalSignal<Vec<ProductCollection>> = GlobalSignal::new(Vec::new);

/// Slide-over CartSheet open state (accessible across `/marketplace/*`).
/// Re-exported from `nostrblue-core` so `Layout` never statically links `shop`.
pub use nostrblue_core::lifecycle::CART_DRAWER_OPEN;

/// Current user's shipping options (Kind 30406).
pub static MY_SHIPPING_OPTIONS: GlobalSignal<Vec<ShippingOption>> = GlobalSignal::new(Vec::new);

/// Discovered Event Market bundles (Kind 30409 + NIP-52).
pub static EVENT_MARKETS: GlobalSignal<Vec<EventMarketBundle>> = GlobalSignal::new(Vec::new);

/// Public product collections index (Kind 30405).
pub static ALL_COLLECTIONS: GlobalSignal<Vec<ProductCollection>> = GlobalSignal::new(Vec::new);

/// Get a product from cache by naddr (or coordinate).
pub fn get_cached_product(naddr: &str) -> Option<Product> {
    if let Some(p) = PRODUCTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(naddr)
        .cloned()
    {
        return Some(p);
    }
    get_cached_product_by_coord(naddr)
}

/// Snapshot all cached products (for instant local search typeahead).
pub fn get_cached_products() -> Vec<Product> {
    PRODUCTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, p)| p.clone())
        .collect()
}

/// Normalize an addressable coordinate (`kind:pubkey:d-tag`) by lowercasing ONLY
/// the 64-hex pubkey while preserving exact NIP-01 case sensitivity of the `d`-tag.
pub fn normalize_shop_coord(coord: &str) -> String {
    nostrblue_protocol::nip99_commerce::normalize_coordinate(coord)
        .unwrap_or_else(|| coord.trim().to_string())
}

/// Get a product from O(1) `PRODUCTS_STORE` (or fallback cache) by coordinate.
pub fn get_cached_product_by_coord(coordinate: &str) -> Option<Product> {
    let key = normalize_shop_coord(coordinate);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(p) = PRODUCTS_STORE.resolve().peek_entry(&key)
    {
        return Some(p);
    }
    PRODUCTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(_, p)| normalize_shop_coord(&p.coordinate) == key)
        .map(|(_, p)| p.clone())
}

/// Tracked O(1) read of a product's reactive review summary bucket (for `ProductCard`).
pub fn get_product_reviews_tracked(product_coordinate: &str) -> Option<ReviewSummaryBucket> {
    dioxus::core::Runtime::try_current()?;
    let key = normalize_shop_coord(product_coordinate);
    PRODUCT_REVIEWS_STORE.resolve().get_tracked(&key)
}

static SHOP_RESET_HOOK_REGISTERED: std::sync::Once = std::sync::Once::new();

/// Ensure `shop_store`'s logout reset hook is registered whenever any shop
/// state is hydrated or mutated — even if the lazy `/marketplace` split chunk
/// has not rendered yet (`P1-14`).
pub(crate) fn ensure_shop_reset_hook_registered() {
    SHOP_RESET_HOOK_REGISTERED.call_once(|| {
        nostrblue_core::lifecycle::register_vertical_signal_reset_hook(|| {
            clear_caches();
            reset_orders_loaded_flag();
        });
        // Delete the logged-out user's persisted cart using the explicit outgoing
        // account pubkey rather than reading `auth_store::get_pubkey()` after
        // `clear_auth()` (which would delete `:guest` instead — `P2-26`).
        nostrblue_core::lifecycle::register_logout_sync_hook(|account| {
            crate::stores::shop_database::clear_persisted_cart_for_account(account);
        });
        // Reset guest-scoped or stale-account ShopDatabase handles synchronously at login
        // start so guest->login and account-switch transitions never retain `:guest` (`P0-19`).
        nostrblue_core::lifecycle::register_login_start_sync_hook(|| {
            reset_shop_for_account_transition();
        });
    });
}

/// Synchronously drop any `SHOP_DB` handle whose scope no longer matches
/// `current_account_scope()` (e.g., guest-to-login or account switch) and reset
/// account-scoped in-memory shop state so the next access or post-login task opens
/// the newly authenticated account's `ShopDatabase` (`P0-19`).
pub fn reset_shop_for_account_transition() {
    let target_scope = crate::stores::shop_database::current_account_scope();
    let has_rt = dioxus::core::Runtime::try_current().is_some();
    let needs_reset = if has_rt {
        let open_scope = SHOP_DB.peek().as_ref().map(|db| db.account_scope().to_string());
        crate::stores::shop_database::shop_db_needs_reopen(open_scope.as_deref(), &target_scope)
            || !*SHOP_INITIALIZED.peek()
    } else {
        true
    };
    if !needs_reset {
        return;
    }
    PROCESSED_ORDER_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    orders::clear_organizer_fee_records();
    orders::clear_in_flight_order_payments();
    ORDERS_LOADED_FROM_DB.store(false, AtomicOrdering::SeqCst);
    if has_rt {
        *SHOP_DB.write() = None;
        *SHOP_INITIALIZED.write() = false;
        BUYER_ORDERS.write().clear();
        SELLER_ORDERS.write().clear();
        CART_ITEMS.write().clear();
        *CART_TOTAL_SATS.write() = 0;
        *CART_TOTAL_GRAINS.write() = 0;
        *CART_TOTAL_BCH_SATS.write() = 0;
        presets::clear_shopper_presets_memory();
    }
}

/// Cache a product into both O(1) `PRODUCTS_STORE` and `PRODUCTS_CACHE` (NIP-01 newest-wins).
pub fn cache_product(product: Product) {
    ensure_shop_reset_hook_registered();
    let coord_key = normalize_shop_coord(&product.coordinate);
    if dioxus::core::Runtime::try_current().is_some() {
        let store = PRODUCTS_STORE.resolve();
        let should_insert = store.peek_entry(&coord_key).is_none_or(|existing| {
            is_newer_replaceable(
                product.created_at,
                &product.event_id,
                existing.created_at,
                &existing.event_id,
            )
        });
        if should_insert {
            store.insert_entry(coord_key, product.clone());
        }
    }
    let mut cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&product.naddr)
        && !is_newer_replaceable(
            product.created_at,
            &product.event_id,
            existing.created_at,
            &existing.event_id,
        )
    {
        return;
    }
    cache.put(product.naddr.clone(), product);
}

/// Parse and cache products from events (respecting NIP-40 expiration & NIP-09 tombstones).
pub fn cache_product_events(events: &[NostrEvent]) {
    let now = now_secs();
    for event in events {
        if !feeds::is_event_live_commerce(event, now) {
            continue;
        }
        if let Ok(product) = parse_product(event) {
            cache_product(product);
        }
    }
}

/// Evict a product by naddr and coordinate from both caches immediately (used on delete).
pub fn evict_cached_product(naddr: &str, coordinate: &str) {
    PRODUCTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&naddr.to_string());
    if dioxus::core::Runtime::try_current().is_some() {
        let key = normalize_shop_coord(coordinate);
        let _ = PRODUCTS_STORE.resolve().remove_entry(&key);
    }
}

/// Get a shipping option from cache by naddr or coordinate.
pub fn get_cached_shipping(naddr_or_coord: &str) -> Option<ShippingOption> {
    if let Some(opt) = SHIPPING_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(naddr_or_coord)
        .cloned()
    {
        return Some(opt);
    }
    let key = normalize_shop_coord(naddr_or_coord);
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(opt) = SHIPPING_STORE.resolve().peek_entry(&key)
    {
        return Some(opt);
    }
    SHIPPING_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(_, opt)| {
            normalize_shop_coord(&opt.coordinate) == key || opt.naddr.eq_ignore_ascii_case(&key)
        })
        .map(|(_, opt)| opt.clone())
}

/// Cache a shipping option into both `SHIPPING_STORE` and `SHIPPING_CACHE` (NIP-01 newest-wins).
pub fn cache_shipping(shipping: ShippingOption) {
    ensure_shop_reset_hook_registered();
    let coord_key = normalize_shop_coord(&shipping.coordinate);
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SHIPPING_STORE.resolve();
        let should_insert = store.peek_entry(&coord_key).is_none_or(|existing| {
            is_newer_replaceable(
                shipping.created_at,
                &shipping.event_id,
                existing.created_at,
                &existing.event_id,
            )
        });
        if should_insert {
            store.insert_entry(coord_key.clone(), shipping.clone());
        }
    }
    let mut cache = SHIPPING_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let should_put_coord = cache.peek(&coord_key).is_none_or(|existing| {
        is_newer_replaceable(
            shipping.created_at,
            &shipping.event_id,
            existing.created_at,
            &existing.event_id,
        )
    });
    if should_put_coord {
        if !shipping.naddr.is_empty() {
            cache.put(shipping.naddr.clone(), shipping.clone());
        }
        cache.put(coord_key, shipping);
    }
}

/// Cache an Event Market bundle into `EVENT_MARKETS_STORE`.
pub fn cache_event_market_bundle(bundle: EventMarketBundle) {
    ensure_shop_reset_hook_registered();
    if dioxus::core::Runtime::try_current().is_some() {
        let key = normalize_shop_coord(&bundle.roster.coordinate);
        EVENT_MARKETS_STORE.resolve().insert_entry(key, bundle);
    }
}

/// Evict a shipping option by naddr and coordinate from both caches immediately (used on delete).
pub fn evict_cached_shipping(naddr: &str, coordinate: &str) {
    let coord_key = normalize_shop_coord(coordinate);
    let mut cache = SHIPPING_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !naddr.is_empty() {
        cache.pop(&naddr.to_string());
    }
    cache.pop(&coord_key);
    drop(cache);
    if dioxus::core::Runtime::try_current().is_some() {
        let _ = SHIPPING_STORE.resolve().remove_entry(&coord_key);
    }
}

/// Collect `marketplace_urls ∪ extra_urls ∪ client READ relays` as deduplicated `RelayUrl`s.
pub(crate) async fn collect_commerce_target_urls(
    client: &Client,
    extra_urls: &[String],
) -> Vec<nostr::types::url::RelayUrl> {
    let mut target_urls: Vec<nostr::types::url::RelayUrl> = Vec::new();
    let marketplace_urls =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(client).await;
    for url_str in marketplace_urls
        .into_iter()
        .chain(extra_urls.iter().cloned())
    {
        if let Ok(u) = nostr::types::url::RelayUrl::parse(&url_str)
            && !target_urls.contains(&u)
        {
            target_urls.push(u);
        }
    }
    for (url, relay) in client.relays().all().await {
        if relay.capabilities().has_read() && !target_urls.contains(&url) {
            target_urls.push(url);
        }
    }
    target_urls
}

/// Fetch live events across `target_urls` (`marketplace_urls ∪ hint_relays ∪ READ pool`)
/// merged with local SDK DB rows (deduped by `EventId`, signature-verified).
pub(crate) async fn fetch_commerce_filters_live(
    client: &Client,
    target_urls: &[nostr::types::url::RelayUrl],
    filters: Vec<Filter>,
    timeout: Duration,
) -> Result<Vec<NostrEvent>> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    if !target_urls.is_empty() {
        let targets: Vec<_> = target_urls
            .iter()
            .cloned()
            .map(|u| (u, filters.clone()))
            .collect();
        let report = nostr_client::fetch_events_per_relay_report(client, targets, timeout).await;
        for ev in report.all_events_deduped() {
            if ev.verify().is_ok() {
                by_id.insert(ev.id, ev);
            }
        }
    } else if let Ok(evs) = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(filters.clone()),
        nostr_client::FetchProfile::Ui,
    )
    .await
    {
        for ev in evs {
            if ev.verify().is_ok() {
                by_id.insert(ev.id, ev);
            }
        }
    }
    for db_filter in filters {
        if let Ok(db_events) = nostr_client::query_db_with_client(client, db_filter).await {
            for ev in db_events {
                if ev.verify().is_ok() {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
        }
    }
    let events: Vec<NostrEvent> = by_id.into_values().collect();
    if !events.is_empty() {
        crate::stores::event_cache::warm_events_from_db(&events);
    }
    Ok(events)
}

fn event_deletion_candidate(event: &NostrEvent) -> DeletionCandidate {
    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let coordinate = event
        .tags
        .identifier()
        .map(|d| format!("{}:{author_pubkey}:{d}", event.kind.as_u16()));
    DeletionCandidate {
        event_id: event.id.to_hex().to_ascii_lowercase(),
        author_pubkey,
        coordinate,
        created_at: event.created_at.as_secs(),
    }
}

fn is_newer_nip01(
    incoming_ts: u64,
    incoming_id: &str,
    existing_ts: u64,
    existing_id: &str,
) -> bool {
    is_newer_replaceable(incoming_ts, incoming_id, existing_ts, existing_id)
}

/// Batch-fetch shipping options by coordinates (e.g., `"30406:pubkey:d-tag"`) live across
/// marketplace relays + READ pool with Kind-5 deletion reconciliation and no `.limit(1)`.
pub async fn fetch_shipping_options(coordinates: &[String]) -> Result<Vec<ShippingOption>> {
    if coordinates.is_empty() {
        return Ok(vec![]);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filters = Vec::new();
    let mut authors = Vec::new();
    let mut seen_coords = HashSet::new();

    for coord in coordinates {
        let key = normalize_shop_coord(coord);
        if !seen_coords.insert(key.clone()) {
            continue;
        }
        let parts: Vec<&str> = key.splitn(3, ':').collect();
        if parts.len() == 3
            && parts[0] == "30406"
            && let Ok(pubkey) = PublicKey::from_hex(parts[1])
            && !parts[2].is_empty()
        {
            authors.push(pubkey);
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_SHIPPING))
                    .author(pubkey)
                    .identifier(parts[2])
                    .limit(10),
            );
        }
    }

    if filters.is_empty() {
        return Ok(Vec::new());
    }

    let target_urls = collect_commerce_target_urls(&client, &[]).await;
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, filters, Duration::from_secs(7)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    let events = events_res?;

    let now = now_secs();
    let mut by_coord: HashMap<String, ShippingOption> = HashMap::new();
    for event in events {
        let candidate = event_deletion_candidate(&event);
        if !feeds::is_event_live_commerce(&event, now) || deletion_index.is_deleted(&candidate) {
            if let Some(ref coord) = candidate.coordinate {
                evict_cached_shipping("", coord);
            }
            continue;
        }
        if let Ok(shipping) = parse_shipping(&event) {
            let key = normalize_shop_coord(&shipping.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_nip01(
                        shipping.created_at,
                        &shipping.event_id,
                        prev.created_at,
                        &prev.event_id,
                    ) {
                        *prev = shipping.clone();
                    }
                })
                .or_insert(shipping);
        }
    }
    let out: Vec<ShippingOption> = by_coord.into_values().collect();
    for opt in &out {
        cache_shipping(opt.clone());
    }
    Ok(out)
}

/// Batch-fetch `kind 30405` collections by canonical coordinates (used for `P1-117`
/// collection-inherited `shipping_option` resolution).
pub async fn fetch_collections_by_coordinates(
    coordinates: &[String],
) -> Result<Vec<ProductCollection>> {
    if coordinates.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filters = Vec::new();
    let mut authors = Vec::new();
    let mut seen = HashSet::new();

    for coord in coordinates {
        let key = normalize_shop_coord(coord);
        if !seen.insert(key.clone()) {
            continue;
        }
        let parts: Vec<&str> = key.splitn(3, ':').collect();
        if parts.len() == 3
            && parts[0] == "30405"
            && let Ok(pk) = PublicKey::from_hex(parts[1])
            && !parts[2].is_empty()
        {
            authors.push(pk);
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_COLLECTION))
                    .author(pk)
                    .identifier(parts[2])
                    .limit(10),
            );
        }
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }

    let target_urls = collect_commerce_target_urls(&client, &[]).await;
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, filters, Duration::from_secs(7)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    let events = events_res?;
    let now = now_secs();
    let mut by_coord: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if !feeds::is_event_live_commerce(&ev, now) || deletion_index.is_deleted(&candidate) {
            continue;
        }
        if let Ok(col) = parse_collection(&ev) {
            let key = normalize_shop_coord(&col.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_nip01(col.created_at, &col.event_id, prev.created_at, &prev.event_id) {
                        *prev = col.clone();
                    }
                })
                .or_insert(col);
        }
    }
    Ok(by_coord.into_values().collect())
}

/// Get reviews for a product by coordinate (deduped by `(reviewer_pubkey, d_tag)` and
/// stripped of self-reviews / malformed targets).
pub fn get_product_reviews(product_coordinate: &str) -> Vec<ProductReview> {
    let key = normalize_shop_coord(product_coordinate);
    let raw = if dioxus::core::Runtime::try_current().is_some()
        && let Some(bucket) = PRODUCT_REVIEWS_STORE.resolve().peek_entry(&key)
    {
        bucket.reviews
    } else {
        REVIEWS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
            .unwrap_or_default()
    };
    dedup_and_filter_reviews(raw)
}

/// Cache a verified non-self review into both `PRODUCT_REVIEWS_STORE` and `REVIEWS_CACHE`,
/// deduplicating by `(reviewer_pubkey, d_tag)` via strict NIP-01 `(created_at, Reverse(event_id))`.
pub fn cache_review(review: ProductReview) {
    if parse_product_coordinate(&review.product_coordinate).is_none() || review.is_self_review() {
        return;
    }
    ensure_shop_reset_hook_registered();
    let key = normalize_shop_coord(&review.product_coordinate);
    let updated_list = {
        let mut cache = REVIEWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = cache.remove(&key).unwrap_or_default();
        list.push(review);
        let deduped = dedup_and_filter_reviews(list);
        cache.insert(key.clone(), deduped.clone());
        deduped
    };
    if dioxus::core::Runtime::try_current().is_some() {
        PRODUCT_REVIEWS_STORE
            .resolve()
            .insert_entry(key, ReviewSummaryBucket::from_reviews(updated_list));
    }
}

/// Replace the cached live review set for `product_coordinate` (evicting deleted/expired reviews).
fn replace_cached_product_reviews(product_coordinate: &str, live_reviews: Vec<ProductReview>) {
    let key = normalize_shop_coord(product_coordinate);
    let deduped = dedup_and_filter_reviews(live_reviews);
    REVIEWS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone(), deduped.clone());
    if dioxus::core::Runtime::try_current().is_some() {
        PRODUCT_REVIEWS_STORE
            .resolve()
            .insert_entry(key, ReviewSummaryBucket::from_reviews(deduped));
    }
}

/// Parse and cache live, signature-verified, non-self reviews from events.
pub fn cache_review_events(events: &[NostrEvent]) {
    let now = now_secs();
    for event in events {
        if event.verify().is_err() || !feeds::is_event_live_commerce(event, now) {
            continue;
        }
        if let Ok(review) = parse_review(event)
            && !review.is_self_review()
        {
            cache_review(review);
        }
    }
}

/// Calculate average rating (`0.0..=1.0`) for a product (excluding self-reviews and
/// counting at most one newest revision per `(reviewer_pubkey, d_tag)`).
pub fn get_product_average_rating(product_coordinate: &str) -> Option<f64> {
    let reviews = get_product_reviews(product_coordinate);
    if reviews.is_empty() {
        return None;
    }
    let total: f64 = reviews.iter().map(|r| r.total_score()).sum();
    Some(total / reviews.len() as f64)
}

const BROWSE_PULL_LIMIT: usize = 600;

fn browse_filter() -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .limit(BROWSE_PULL_LIMIT)
}

/// Fetch marketplace products for the browse page: DB-first merged with fresh
/// per-relay pulls (updating [`SHOP_RELAY_FRESHNESS`] and enforcing NIP-40/NIP-09 filtering).
pub async fn fetch_all_products() -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let mut merged: HashMap<String, Product> = HashMap::new();
    match client.database().query(browse_filter()).await {
        Ok(db_events) => {
            for e in db_events.iter() {
                if !feeds::is_event_live_commerce(e, now) {
                    continue;
                }
                if let Ok(p) = parse_product(e) {
                    let key = normalize_shop_coord(&p.coordinate);
                    merged
                        .entry(key)
                        .and_modify(|existing| {
                            if is_newer_replaceable(
                                p.created_at,
                                &p.event_id,
                                existing.created_at,
                                &existing.event_id,
                            ) {
                                *existing = p.clone();
                            }
                        })
                        .or_insert(p);
                }
            }
            for p in merged.values() {
                cache_product(p.clone());
            }
        }
        Err(e) => {
            log::warn!("Shop DB query failed, starting from empty cache: {}", e);
        }
    }

    if let Ok(page) = feeds::fetch_browse_products_page(None, BROWSE_PULL_LIMIT).await {
        for p in page.products {
            let key = normalize_shop_coord(&p.coordinate);
            merged
                .entry(key)
                .and_modify(|existing| {
                    if is_newer_replaceable(
                        p.created_at,
                        &p.event_id,
                        existing.created_at,
                        &existing.event_id,
                    ) {
                        *existing = p.clone();
                    }
                })
                .or_insert(p);
        }
    }

    let mut all: Vec<Product> = merged.into_values().collect();
    all.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Query ONLY the local SDK database for cached product events (0ms SWR Phase 1).
pub async fn query_products_db_cache() -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let mut cached: HashMap<String, Product> = HashMap::new();
    match client.database().query(browse_filter()).await {
        Ok(db_events) => {
            for e in db_events.iter() {
                if !feeds::is_event_live_commerce(e, now) {
                    continue;
                }
                if let Ok(p) = parse_product(e) {
                    let key = normalize_shop_coord(&p.coordinate);
                    cached
                        .entry(key)
                        .and_modify(|existing| {
                            if is_newer_replaceable(
                                p.created_at,
                                &p.event_id,
                                existing.created_at,
                                &existing.event_id,
                            ) {
                                *existing = p.clone();
                            }
                        })
                        .or_insert(p);
                }
            }
            for p in cached.values() {
                cache_product(p.clone());
            }
        }
        Err(e) => {
            log::warn!("Shop DB cache query failed: {}", e);
        }
    }
    let mut all: Vec<Product> = cached.into_values().collect();
    all.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Fetch products by merchant (delegating to live marketplace + outbox catalog with
/// Kind-5 deletion reconciliation and no stale DB short-circuit).
pub async fn fetch_products_by_merchant(pubkey: &str, limit: usize) -> Result<Vec<Product>> {
    feeds::fetch_merchant_catalog_live(pubkey, limit).await
}

/// Fetch a specific product live by `naddr` across marketplace relays, `naddr` relay hints,
/// merchant NIP-65 write relays, and the READ pool — never short-circuiting on stale cache
/// and reconciling live NIP-09 Kind-5 deletions (without `#k` filter).
pub async fn fetch_product_by_naddr(naddr: &str) -> Result<Option<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let nip19 = Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    let coordinate = nip19.coordinate;
    let pk = coordinate.public_key;
    let canonical_hex = pk.to_hex();
    let identifier = coordinate.identifier.clone();
    let hint_relays: Vec<String> = nip19.relays.into_iter().map(|r| r.to_string()).collect();

    let merchant_write_urls = crate::stores::relay::coverage::resolve_user_relays(
        &canonical_hex,
        crate::stores::relay::coverage::RelayPurpose::Write,
    )
    .await;
    let mut extra_urls = hint_relays;
    for u in merchant_write_urls {
        if !extra_urls.contains(&u) {
            extra_urls.push(u);
        }
    }
    let ephemeral_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &extra_urls)
            .await;
    let target_urls = collect_commerce_target_urls(&client, &ephemeral_guard.connected).await;

    let filter = product_filter_by_coordinate(pk, &identifier).limit(10);
    let authors = [pk];
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    ephemeral_guard.cleanup().await;

    let events = events_res?;
    let now = now_secs();
    let target_coord = format!("{KIND_PRODUCT}:{canonical_hex}:{identifier}");

    let mut winner: Option<NostrEvent> = None;
    let mut saw_deleted = false;
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if deletion_index.is_deleted(&candidate) || !feeds::is_event_live_commerce(&ev, now) {
            if deletion_index.is_deleted(&candidate) {
                saw_deleted = true;
            }
            continue;
        }
        let replace = winner
            .as_ref()
            .is_none_or(|prev| is_newer_replaceable_event(&ev, prev));
        if replace {
            winner = Some(ev);
        }
    }

    if let Some(event) = winner
        && let Ok(product) = parse_product(&event)
    {
        cache_product(product.clone());
        return Ok(Some(product));
    }

    if saw_deleted {
        evict_cached_product(naddr, &target_coord);
    }
    Ok(None)
}

/// Extract any `30409:` Event Market `a` tags from the latest cached/local DB event for
/// `(coordinate, event_id)` so product edits & Mark Sold/Relist preserve them (`P1-150`).
pub async fn fetch_product_event_market_refs(coordinate: &str, event_id: &str) -> Vec<String> {
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let mut filter_opt = None;
    if let Ok(eid) = EventId::from_hex(event_id.trim()) {
        filter_opt = Some(Filter::new().id(eid).limit(1));
    } else if let Some((pk_hex, d_tag)) = parse_product_coordinate(coordinate)
        && let Ok(pk) = PublicKey::from_hex(&pk_hex)
    {
        filter_opt = Some(
            Filter::new()
                .kind(Kind::Custom(KIND_PRODUCT))
                .author(pk)
                .identifier(&d_tag)
                .limit(5),
        );
    }
    let Some(filter) = filter_opt else {
        return Vec::new();
    };
    let Ok(events) = nostr_client::query_db_with_client(&client, filter).await else {
        return Vec::new();
    };
    let Some(newest) = events
        .into_iter()
        .filter(|e| e.kind.as_u16() == KIND_PRODUCT && e.verify().is_ok())
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tag in newest.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("a")
            && let Some(raw) = s.get(1)
            && let Some(norm) = normalize_coordinate(raw)
            && norm.starts_with("30409:")
            && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    out
}

/// Fetch my products (for Seller Studio).
pub async fn fetch_my_products() -> Result<Vec<Product>> {
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let result = fetch_products_by_merchant(&pubkey, 200).await;
    match result {
        Ok(products) => {
            *MY_PRODUCTS.write() = products.clone();
            Ok(products)
        }
        Err(e) => Err(e),
    }
}

/// Fetch live Kind-31555 reviews for a product across marketplace relays + READ pool,
/// applying NIP-09 Kind-5 deletions, NIP-40 expiration, target validation, self-review
/// rejection, and `(reviewer_pubkey, d_tag)` NIP-01 deduplication (`P1-118`, `P1-169`).
pub async fn fetch_product_reviews(product_coordinate: &str) -> Result<Vec<ProductReview>> {
    let Some((merchant_pk, prod_d)) = parse_product_coordinate(product_coordinate) else {
        return Ok(Vec::new());
    };
    let canonical_coord = format!("{KIND_PRODUCT}:{merchant_pk}:{prod_d}");
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::fetch_product_reviews",
    )
    .await;
    let target_urls = collect_commerce_target_urls(&client, &[]).await;
    let filter = reviews_filter_for_product(&canonical_coord, 100);
    let events =
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8))
            .await?;
    let authors: Vec<PublicKey> = events.iter().map(|e| e.pubkey).collect();
    let deletion_index =
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors).await;
    let now = now_secs();
    let mut live_reviews = Vec::new();
    for ev in &events {
        let candidate = event_deletion_candidate(ev);
        if !feeds::is_event_live_commerce(ev, now) || deletion_index.is_deleted(&candidate) {
            continue;
        }
        if let Ok(review) = parse_review(ev)
            && !review.is_self_review()
        {
            live_reviews.push(review);
        }
    }
    replace_cached_product_reviews(&canonical_coord, live_reviews);
    Ok(get_product_reviews(&canonical_coord))
}

/// Clear all shop caches (called on logout via `account_reset.rs`).
pub fn clear_caches() {
    PRODUCTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    SHIPPING_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    REVIEWS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    TRUSTED_MERCHANTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PROCESSED_ORDER_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    orders::clear_organizer_fee_records();
    orders::clear_in_flight_order_payments();
    if dioxus::core::Runtime::try_current().is_some() {
        PRODUCTS_STORE.resolve().clear_entries();
        SHIPPING_STORE.resolve().clear_entries();
        PRODUCT_REVIEWS_STORE.resolve().clear_entries();
        EVENT_MARKETS_STORE.resolve().clear_entries();
        CART_ITEMS.write().clear();
        BUYER_ORDERS.write().clear();
        SELLER_ORDERS.write().clear();
        MY_PRODUCTS.write().clear();
        MY_COLLECTIONS.write().clear();
        MY_SHIPPING_OPTIONS.write().clear();
        EVENT_MARKETS.write().clear();
        ALL_COLLECTIONS.write().clear();
        *CART_DRAWER_OPEN.write() = false;
        *CART_TOTAL_SATS.write() = 0;
        *CART_TOTAL_GRAINS.write() = 0;
        *CART_TOTAL_BCH_SATS.write() = 0;
        *SHOP_DB.write() = None;
        *SHOP_INITIALIZED.write() = false;
        *COMMERCE_RELAY_FANOUT.write() = true;
        *SHOP_RELAY_FRESHNESS.write() = None;
        presets::clear_shopper_presets_memory();
    }
    HANDLER_RECS_PUBLISHED.store(false, AtomicOrdering::SeqCst);
    ORDERS_LOADED_FROM_DB.store(false, AtomicOrdering::SeqCst);
}

/// Form data for creating or updating a product (`kind 30402`).
#[derive(Clone, Debug, Default)]
pub struct ProductFormData {
    pub title: String,
    pub description: String,
    pub price_amount: f64,
    pub price_currency: String,
    /// Optional subscription frequency preserved on `["price", amount, currency, freq]`.
    pub price_frequency: Option<String>,
    pub images: Vec<String>,
    /// Rich image metadata (`dimensions`, `sort_order`, `alt`, `blurhash`, `mime`)
    /// preserved across edits (`P1-150`).
    pub image_metas: Vec<crate::utils::nip99::ProductImage>,
    pub categories: Vec<String>,
    pub is_digital: bool,
    pub stock: Option<u32>,
    pub specs: Vec<(String, String)>,
    /// Dedicated SKU emitted via `["sku", sku]` (never polluted into `spec` tags — `P1-148`).
    pub sku: Option<String>,
    pub shipping_options: Vec<String>,
    /// Structured `shipping_option` refs (`30406:` and `30405:`) preserving optional `extra_cost` (`P1-117`, `P1-150`).
    pub shipping_option_refs: Vec<ProductShippingOptionRef>,
    /// Preserved `30405:` collection coordinates (`["a", "30405:<pk>:<d>"]`).
    pub collections: Vec<String>,
    /// Preserved `30409:` Event Market coordinates (`["a", "30409:<pk>:<d>"]`).
    pub event_market_refs: Vec<String>,
    pub condition: Option<String>,
    pub published_at: Option<u64>,
    pub status: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub summary_override: Option<String>,
    pub product_type: ProductType,
    pub parent_product: Option<String>,
    /// Product visibility (`on-sale`, `pre-order`, `hidden`).
    pub visibility: ProductVisibility,
    /// Optional weight `(value, unit)` (converted to integer `"g"` on wire — `P1-145`).
    pub weight: Option<(f64, String)>,
    /// Optional dimensions `("LxWxH", unit)` (converted to integer `"cm"` on wire — `P1-145`).
    pub dimensions: Option<(String, String)>,
    /// Optional per-product packing allowance & handling adjustments (v2 shipping policy).
    pub shipping_adjustments: Option<ProductShippingAdjustments>,
    /// Digital delivery fields.
    pub download_url: Option<String>,
    pub license_key: Option<String>,
    pub content_hash: Option<String>,
    pub file_size: Option<u64>,
    pub file_type: Option<String>,
    /// Optional NIP-36 content warning label.
    pub content_warning: Option<String>,
}

/// Validate a canonical `30406:` or `30405:` coordinate suitable for a `shipping_option` tag (`P1-145`).
pub fn canonicalize_product_shipping_option_coord(raw: &str) -> Option<String> {
    let norm = normalize_coordinate(raw.trim())?;
    let kind_prefix = norm.split(':').next()?.parse::<u16>().ok()?;
    matches!(kind_prefix, KIND_SHIPPING | KIND_COLLECTION).then_some(norm)
}

/// Validate all product fields (currency precision, shipping adjustments, shipping_option refs,
/// and URL safety) BEFORE signing/publishing a `kind 30402` event (`P1-145`, `P1-146`, `P1-151`).
pub fn validate_product_form_data(data: &ProductFormData) -> Result<()> {
    if data.title.trim().is_empty() {
        return Err("Title is required".to_string());
    }
    if !data.price_amount.is_finite() || data.price_amount <= 0.0 {
        return Err("Price must be greater than 0".to_string());
    }
    validate_amount_for_currency(data.price_amount, &data.price_currency)?;

    if !data.is_digital {
        if let Some(ref adj) = data.shipping_adjustments
            && let Some(ref h) = adj.handling
        {
            if !is_valid_currency_code(&h.currency)
                || !is_valid_currency_code(&h.normalized_currency)
            {
                return Err(format!(
                    "Invalid shipping handling currency '{}'",
                    h.currency
                ));
            }
            if normalize_currency_identity(&h.currency)
                != normalize_currency_identity(&h.normalized_currency)
            {
                return Err(format!(
                    "Shipping handling currency mismatch ('{}' != '{}')",
                    h.currency, h.normalized_currency
                ));
            }
            if normalize_currency_identity(&h.currency)
                != normalize_currency_identity(&data.price_currency)
            {
                return Err(format!(
                    "Shipping handling currency ('{}') must match product price currency ('{}')",
                    h.currency, data.price_currency
                ));
            }
            validate_amount_for_currency(h.amount, &h.currency)?;
        }
        for r in &data.shipping_option_refs {
            if r.extra_cost_malformed {
                return Err(format!(
                    "Malformed extra_cost on shipping_option '{}'",
                    r.coordinate
                ));
            }
            if canonicalize_product_shipping_option_coord(&r.coordinate).is_none() {
                return Err(format!(
                    "Invalid shipping_option coordinate '{}' (must be 30406: or 30405:)",
                    r.coordinate
                ));
            }
            if let Some(ec) = r.extra_cost {
                validate_amount_for_currency(ec, &data.price_currency)?;
            }
        }
    }
    Ok(())
}

/// Format a decimal price/extra_cost value cleanly respecting the currency's fraction digits.
fn format_wire_decimal(amount: f64, currency: &str) -> String {
    let digits = nostrblue_protocol::nip99_commerce::currency_fraction_digits(currency);
    if digits == 0 {
        format!("{}", amount.round() as u64)
    } else {
        let s = format!("{amount:.prec$}", prec = digits as usize);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Build the canonical tag set for a `kind 30402` product event.
fn build_product_tags(data: &ProductFormData, d_tag: &str) -> Vec<Tag> {
    let format = if data.is_digital {
        ProductFormat::Digital
    } else {
        ProductFormat::Physical
    };
    let mut price_vals = vec![
        format_wire_decimal(data.price_amount, &data.price_currency),
        data.price_currency.clone(),
    ];
    if let Some(ref freq) = data.price_frequency
        && !freq.trim().is_empty()
    {
        price_vals.push(freq.trim().to_string());
    }
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![data.title.clone()]),
        Tag::custom("alt", vec![format!("Product listing: {}", data.title)]),
        Tag::custom("price", price_vals),
        Tag::custom(
            "type",
            vec![
                data.product_type.as_str().to_string(),
                format.as_str().to_string(),
            ],
        ),
        Tag::custom("visibility", vec![data.visibility.as_str().to_string()]),
        Tag::custom(
            "published_at",
            vec![data
                .published_at
                .unwrap_or_else(now_secs)
                .to_string()],
        ),
    ];
    let summary_text = data
        .summary_override
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| data.description.clone());
    if !summary_text.is_empty() {
        tags.push(Tag::custom("summary", vec![summary_text]));
    }
    let mut emitted_a: HashSet<String> = HashSet::new();
    if data.product_type == ProductType::Variation
        && let Some(parent) = &data.parent_product
        && let Some(norm) = normalize_coordinate(parent)
        && emitted_a.insert(norm.clone())
    {
        tags.push(Tag::custom("a", vec![norm]));
    }
    // Preserve `30405:` collections & `30409:` Event Market references across edits (`P1-150`).
    for col in &data.collections {
        if let Some(norm) = normalize_coordinate(col)
            && norm.starts_with("30405:")
            && emitted_a.insert(norm.clone())
        {
            tags.push(Tag::custom("a", vec![norm]));
        }
    }
    for em in &data.event_market_refs {
        if let Some(norm) = normalize_coordinate(em)
            && norm.starts_with("30409:")
            && emitted_a.insert(norm.clone())
        {
            tags.push(Tag::custom("a", vec![norm]));
        }
    }
    // Emit `image` + NIP-92 `imeta` preserving dimensions/alt/blurhash/mime (`P1-150`).
    if !data.image_metas.is_empty() {
        for (idx, meta) in data.image_metas.iter().enumerate() {
            let Some(safe_url) = sanitize_commerce_http_url(&meta.url) else {
                continue;
            };
            let dims = meta.dimensions.clone().unwrap_or_default();
            let order = meta.sort_order.unwrap_or(idx as i32).to_string();
            tags.push(Tag::custom("image", vec![safe_url.clone(), dims, order]));
            let has_imeta = meta.alt.as_deref().is_some_and(|s| !s.trim().is_empty())
                || meta.blurhash.as_deref().is_some_and(|s| !s.trim().is_empty())
                || meta.mime.as_deref().is_some_and(|s| !s.trim().is_empty())
                || meta.dimensions.as_deref().is_some_and(|s| !s.trim().is_empty());
            if has_imeta {
                let mut imeta_vals = vec![format!("url {safe_url}")];
                if let Some(ref m) = meta.mime
                    && !m.trim().is_empty()
                {
                    imeta_vals.push(format!("m {}", m.trim()));
                }
                if let Some(ref d) = meta.dimensions
                    && !d.trim().is_empty()
                {
                    imeta_vals.push(format!("dim {}", d.trim()));
                }
                if let Some(ref bh) = meta.blurhash
                    && !bh.trim().is_empty()
                {
                    imeta_vals.push(format!("blurhash {}", bh.trim()));
                }
                if let Some(ref alt) = meta.alt
                    && !alt.trim().is_empty()
                {
                    imeta_vals.push(format!("alt {}", alt.trim()));
                }
                tags.push(Tag::custom("imeta", imeta_vals));
            }
        }
    } else {
        for (idx, img_url) in data.images.iter().enumerate() {
            if let Some(safe_url) = sanitize_commerce_http_url(img_url) {
                tags.push(Tag::custom(
                    "image",
                    vec![safe_url, String::new(), idx.to_string()],
                ));
            }
        }
    }
    for cat in &data.categories {
        if !cat.trim().is_empty() {
            tags.push(Tag::hashtag(cat.trim()));
        }
    }
    if let Some(stock) = data.stock {
        tags.push(Tag::custom("stock", vec![stock.to_string()]));
    }
    for (key, value) in &data.specs {
        if !key.trim().is_empty() && !value.trim().is_empty() {
            tags.push(Tag::custom("spec", vec![key.clone(), value.clone()]));
        }
    }
    if let Some(ref sku) = data.sku
        && !sku.trim().is_empty()
    {
        tags.push(Tag::custom("sku", vec![sku.trim().to_string()]));
    }
    if !data.is_digital {
        // Strictly emit validated `30406:` / `30405:` coordinates in `shipping_option`,
        // preserving optional `extra_cost` and NEVER emitting free-text region strings (`P1-117`, `P1-145`).
        let mut emitted_ship: HashSet<String> = HashSet::new();
        for r in &data.shipping_option_refs {
            if r.extra_cost_malformed {
                continue;
            }
            if let Some(canon) = canonicalize_product_shipping_option_coord(&r.coordinate)
                && emitted_ship.insert(canon.clone())
            {
                let mut vals = vec![canon];
                if let Some(ec) = r.extra_cost
                    && ec.is_finite()
                    && ec >= 0.0
                {
                    vals.push(format_wire_decimal(ec, &data.price_currency));
                }
                tags.push(Tag::custom("shipping_option", vals));
            }
        }
        for opt in &data.shipping_options {
            if let Some(canon) = canonicalize_product_shipping_option_coord(opt)
                && emitted_ship.insert(canon.clone())
            {
                tags.push(Tag::custom("shipping_option", vec![canon]));
            }
        }
        // Normalize weight strictly to integer grams (`"g"`) on the wire (`P1-145`).
        if let Some((val, ref unit)) = data.weight
            && let Some(grams) = weight_to_grams(val, unit)
        {
            tags.push(Tag::custom("weight", vec![grams.to_string(), "g".to_string()]));
        }
        // Normalize dimensions strictly to integer centimeters (`"cm"`) on the wire (`P1-145`).
        if let Some((ref dims, ref unit)) = data.dimensions
            && let Some((l, w, h)) = parse_dimensions_cm(dims, unit)
        {
            let li = l.round().max(1.0) as u64;
            let wi = w.round().max(1.0) as u64;
            let hi = h.round().max(1.0) as u64;
            tags.push(Tag::custom(
                "dim",
                vec![format!("{li}x{wi}x{hi}"), "cm".to_string()],
            ));
        }
        if let Some(ref adj) = data.shipping_adjustments {
            let mut norm_adj = adj.clone();
            if let Some(ref mut h) = norm_adj.handling {
                let norm_cur = normalize_currency_identity(&h.currency);
                h.currency = norm_cur.clone();
                h.normalized_currency = norm_cur;
            }
            if let Ok(json) = serde_json::to_string(&norm_adj) {
                tags.push(Tag::custom(
                    WIRE_TAG_SHIPPING_ADJUSTMENTS,
                    vec!["1".to_string(), json],
                ));
            }
        }
    } else {
        // NEVER emit plaintext `download` or `license` tags on public `kind:30402` events
        // (`3.14-CRIT`); private fulfillment is delivered via encrypted NIP-17 Kind-16 Type-4
        // after payment verification. Only non-secret integrity metadata (`hash`, `size`, `mime`)
        // is published on public listings.
        if let Some(ref hash) = data.content_hash
            && !hash.trim().is_empty()
        {
            tags.push(Tag::custom(
                "hash",
                vec!["sha256".to_string(), hash.trim().to_string()],
            ));
        }
        if let Some(sz) = data.file_size {
            tags.push(Tag::custom("size", vec![sz.to_string()]));
        }
        if let Some(ref mime) = data.file_type
            && !mime.trim().is_empty()
        {
            tags.push(Tag::custom("mime", vec![mime.trim().to_string()]));
        }
    }
    if let Some(ref condition) = data.condition
        && !condition.is_empty()
    {
        tags.push(Tag::custom("condition", vec![condition.clone()]));
    }
    if let Some(ref status) = data.status
        && !status.is_empty()
    {
        tags.push(Tag::custom("status", vec![status.clone()]));
    }
    if let Some(ref location) = data.location
        && !location.is_empty()
    {
        tags.push(Tag::custom("location", vec![location.clone()]));
    }
    if let Some(ref geohash) = data.geohash
        && !geohash.is_empty()
    {
        tags.push(Tag::custom("g", vec![geohash.clone()]));
    }
    if let Some(ref cw) = data.content_warning {
        tags.push(Tag::custom("content-warning", vec![cw.clone()]));
    }
    tags
}

/// Publish a new product (`kind 30402`) via commerce relay fanout.
pub async fn publish_product(data: ProductFormData) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    validate_product_form_data(&data)?;
    let d_tag = crate::utils::format::generate_unique_id();
    let tags = build_product_tags(&data, &d_tag);
    let event_builder = EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description).tags(tags);
    let signed = publish_commerce_builder(event_builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    if let Ok(parsed) = parse_product(&signed) {
        cache_product(parsed.clone());
        let mut mine = MY_PRODUCTS.write();
        mine.retain(|p| p.d_tag != parsed.d_tag);
        mine.insert(0, parsed);
    }
    Ok(d_tag)
}

/// Publish a product review (`kind 31555`) via commerce relay fanout, rejecting
/// invalid product coordinates and merchant self-reviews (`P1-118`).
pub async fn publish_review(
    product_coordinate: &str,
    overall_rating: f64,
    content: String,
    value_rating: Option<f64>,
    quality_rating: Option<f64>,
    delivery_rating: Option<f64>,
    communication_rating: Option<f64>,
) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let (merchant_pk, prod_d) = parse_product_coordinate(product_coordinate)
        .ok_or_else(|| "Invalid product coordinate for review (expected 30402:<64-hex>:<d>)".to_string())?;
    let canonical_coord = format!("{KIND_PRODUCT}:{merchant_pk}:{prod_d}");
    if let Ok(my_pk) = nostr_client::get_cached_pubkey()
        && crate::utils::nip99::is_merchant_self_review(&my_pk.to_hex(), &canonical_coord)
    {
        return Err("Merchants cannot review their own product listings.".to_string());
    }
    let d_tag = format!("a:{canonical_coord}");
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("a", vec![canonical_coord]),
        Tag::custom("alt", vec!["Product review".to_string()]),
        Tag::custom(
            "rating",
            vec![format!("{:.1}", overall_rating.clamp(0.0, 1.0)), "thumb".to_string()],
        ),
    ];
    if let Some(v) = value_rating {
        tags.push(Tag::custom(
            "rating",
            vec![format!("{:.1}", v.clamp(0.0, 1.0)), "value".to_string()],
        ));
    }
    if let Some(q) = quality_rating {
        tags.push(Tag::custom(
            "rating",
            vec![format!("{:.1}", q.clamp(0.0, 1.0)), "quality".to_string()],
        ));
    }
    if let Some(d) = delivery_rating {
        tags.push(Tag::custom(
            "rating",
            vec![format!("{:.1}", d.clamp(0.0, 1.0)), "delivery".to_string()],
        ));
    }
    if let Some(c) = communication_rating {
        tags.push(Tag::custom(
            "rating",
            vec![format!("{:.1}", c.clamp(0.0, 1.0)), "communication".to_string()],
        ));
    }
    let signed = publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_REVIEW), content).tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    if let Ok(rev) = parse_review(&signed) {
        cache_review(rev);
    }
    Ok(d_tag)
}

/// Fetch a collection live by `naddr` across marketplace relays, `naddr` hints, and READ pool
/// with Kind-5 deletion reconciliation and no `.limit(1)` (`P1-169`).
#[allow(dead_code)]
pub async fn fetch_collection_by_naddr(naddr: &str) -> Result<Option<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let coordinate = nostr::nips::nip19::Nip19::from_bech32(naddr)
        .map_err(|e| format!("Invalid naddr: {}", e))?;
    let (pubkey, d_tag, hint_relays) = match coordinate {
        nostr::nips::nip19::Nip19::Coordinate(c) => (
            c.public_key,
            c.identifier.clone(),
            c.relays.into_iter().map(|r| r.to_string()).collect::<Vec<_>>(),
        ),
        _ => return Err("Not a valid collection address".to_string()),
    };
    let ephemeral_guard =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &hint_relays)
            .await;
    let target_urls = collect_commerce_target_urls(&client, &ephemeral_guard.connected).await;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .author(pubkey)
        .identifier(&d_tag)
        .limit(10);
    let authors = [pubkey];
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    ephemeral_guard.cleanup().await;

    let events = events_res?;
    let now = now_secs();
    let winner = events
        .iter()
        .filter(|e| {
            let candidate = event_deletion_candidate(e);
            feeds::is_event_live_commerce(e, now) && !deletion_index.is_deleted(&candidate)
        })
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)));
    if let Some(event) = winner {
        match parse_collection(event) {
            Ok(collection) => Ok(Some(collection)),
            Err(e) => {
                log::warn!("Failed to parse collection: {}", e);
                Ok(None)
            }
        }
    } else {
        Ok(None)
    }
}

/// Batch-fetch all products in a collection live across marketplace relays + READ pool
/// with Kind-5 deletion reconciliation and no `.limit(1)` (`P1-169`).
pub async fn fetch_collection_products(collection: &ProductCollection) -> Result<Vec<Product>> {
    if collection.products.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filters = Vec::new();
    let mut authors = Vec::new();

    for coord in &collection.products {
        if let Some((pk_hex, d_tag)) = parse_product_coordinate(coord)
            && let Ok(pk) = PublicKey::from_hex(&pk_hex)
        {
            authors.push(pk);
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_PRODUCT))
                    .author(pk)
                    .identifier(&d_tag)
                    .limit(10),
            );
        }
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }

    let target_urls = collect_commerce_target_urls(&client, &[]).await;
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, filters, Duration::from_secs(8)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    let events = events_res?;
    let now = now_secs();
    let mut live_by_coord: HashMap<String, Product> = HashMap::new();
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if !feeds::is_event_live_commerce(&ev, now) || deletion_index.is_deleted(&candidate) {
            if let Some(ref coord) = candidate.coordinate {
                evict_cached_product("", coord);
            }
            continue;
        }
        if let Ok(p) = parse_product(&ev) {
            let key = normalize_shop_coord(&p.coordinate);
            live_by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_nip01(p.created_at, &p.event_id, prev.created_at, &prev.event_id) {
                        *prev = p.clone();
                    }
                })
                .or_insert(p);
        }
    }
    for prod in live_by_coord.values() {
        cache_product(prod.clone());
    }

    // Preserve collection display ordering
    let mut ordered = Vec::new();
    for coord in &collection.products {
        if let Some(p) = live_by_coord.get(&normalize_shop_coord(coord)) {
            ordered.push(p.clone());
        }
    }
    Ok(ordered)
}

/// Data for creating/updating a collection.
#[derive(Clone, Debug)]
pub struct CollectionFormData {
    pub title: String,
    pub description: String,
    pub image: Option<String>,
    pub products: Vec<String>,
    pub shipping_options: Vec<String>,
}

/// Data for creating/updating a flat shipping option (`kind 30406`).
#[derive(Clone, Debug, Default)]
pub struct ShippingOptionFormData {
    pub title: String,
    pub d_tag: Option<String>,
    pub base_price: f64,
    pub currency: String,
    pub countries: Vec<String>,
    pub service: String,
    pub carrier: Option<String>,
    pub regions: Vec<String>,
    pub duration_min: Option<u32>,
    pub duration_max: Option<u32>,
    pub duration_unit: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub description: String,
}

/// Create or update a flat shipping option (`kind 30406`) via commerce relay fanout.
pub async fn publish_shipping_option(data: ShippingOptionFormData) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    if data.title.trim().is_empty() {
        return Err("Title is required".to_string());
    }
    validate_amount_for_currency(data.base_price, &data.currency)?;
    if data.countries.is_empty() {
        return Err("At least one country is required".to_string());
    }
    if ShippingService::from_str(&data.service).is_none() {
        return Err(format!(
            "Invalid service '{}': must be standard|express|overnight|pickup",
            data.service
        ));
    }
    let d_tag = data
        .d_tag
        .clone()
        .unwrap_or_else(crate::utils::format::generate_unique_id);
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![data.title.clone()]),
        Tag::custom("alt", vec![format!("Shipping option: {}", data.title)]),
        Tag::custom(
            "price",
            vec![
                format_wire_decimal(data.base_price, &data.currency),
                data.currency.clone(),
            ],
        ),
        Tag::custom("country", data.countries.clone()),
        Tag::custom("service", vec![data.service.clone()]),
    ];
    if let Some(carrier) = &data.carrier
        && !carrier.is_empty()
    {
        tags.push(Tag::custom("carrier", vec![carrier.clone()]));
    }
    if !data.regions.is_empty() {
        tags.push(Tag::custom("region", data.regions.clone()));
    }
    if let (Some(min), Some(max), Some(unit)) =
        (data.duration_min, data.duration_max, &data.duration_unit)
    {
        tags.push(Tag::custom(
            "duration",
            vec![min.to_string(), max.to_string(), unit.clone()],
        ));
    }
    if let Some(loc) = &data.location
        && !loc.is_empty()
    {
        tags.push(Tag::custom("location", vec![loc.clone()]));
    }
    if let Some(g) = &data.geohash
        && !g.is_empty()
    {
        tags.push(Tag::custom("g", vec![g.clone()]));
    }
    let signed = publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_SHIPPING), data.description.clone()).tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to sign shipping option: {}", e))?;
    if let Ok(opt) = parse_shipping(&signed) {
        cache_shipping(opt.clone());
        let mut mine = MY_SHIPPING_OPTIONS.write();
        mine.retain(|s| s.d_tag != opt.d_tag);
        mine.insert(0, opt);
    }
    Ok(d_tag)
}

/// Publish or update the merchant's weight-banded Shipping Policy Table (`kind 30406`,
/// `d = "conduit-shipping-policy"`, omitting top-level `price` so flat-only clients
/// cannot mischarge band #1).
pub async fn publish_shipping_policy_table(
    title: &str,
    description: &str,
    policy: &ShippingPolicyTable,
) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let tags = build_shipping_policy_tags(title, policy)?;
    let signed = publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_SHIPPING), description).tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to publish shipping policy table: {e}"))?;
    if let Ok(opt) = parse_shipping(&signed) {
        cache_shipping(opt.clone());
        let mut mine = MY_SHIPPING_OPTIONS.write();
        mine.retain(|s| s.d_tag != opt.d_tag);
        mine.insert(0, opt);
    }
    Ok(SHIPPING_POLICY_DTAG.to_string())
}

/// Fetch all live shipping options authored by a specific merchant (`kind 30406`)
/// across marketplace relays + merchant NIP-65 write relays + READ pool with Kind-5
/// deletion reconciliation (`P1-144`, `P1-169`).
pub async fn fetch_merchant_shipping_options(merchant_pubkey: &str) -> Result<Vec<ShippingOption>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pk = PublicKey::parse(merchant_pubkey)
        .map_err(|e| format!("Invalid merchant pubkey: {e}"))?;
    let canonical_hex = pk.to_hex();
    let merchant_write_urls = crate::stores::relay::coverage::resolve_user_relays(
        &canonical_hex,
        crate::stores::relay::coverage::RelayPurpose::Write,
    )
    .await;
    let ephemeral_guard = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
        &client,
        &merchant_write_urls,
    )
    .await;
    let target_urls = collect_commerce_target_urls(&client, &ephemeral_guard.connected).await;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_SHIPPING))
        .author(pk)
        .limit(100);
    let authors = [pk];
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    ephemeral_guard.cleanup().await;

    let events = events_res?;
    let now = now_secs();
    let mut by_d: HashMap<String, ShippingOption> = HashMap::new();
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if !feeds::is_event_live_commerce(&ev, now) || deletion_index.is_deleted(&candidate) {
            if let Some(ref coord) = candidate.coordinate {
                evict_cached_shipping("", coord);
            }
            continue;
        }
        if let Ok(opt) = parse_shipping(&ev) {
            by_d.entry(opt.d_tag.clone())
                .and_modify(|prev| {
                    if is_newer_nip01(opt.created_at, &opt.event_id, prev.created_at, &prev.event_id)
                    {
                        *prev = opt.clone();
                    }
                })
                .or_insert(opt);
        }
    }
    let mut list: Vec<ShippingOption> = by_d.into_values().collect();
    for opt in &list {
        cache_shipping(opt.clone());
    }
    list.sort_compact_by_key(|o| std::cmp::Reverse(o.created_at));
    Ok(list)
}

/// Fetch the signed-in merchant's shipping options (`kind 30406`).
pub async fn fetch_my_shipping_options() -> Result<Vec<ShippingOption>> {
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let res = fetch_merchant_shipping_options(&pubkey).await;
    if let Ok(ref list) = res {
        *MY_SHIPPING_OPTIONS.write() = list.clone();
    }
    res
}

/// Delete a shipping option (`kind 30406`) via atomic NIP-09 deletion (`e` + `a` + `k`).
pub async fn delete_shipping_option(d_tag: &str) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let existing_id = MY_SHIPPING_OPTIONS
        .peek()
        .iter()
        .find(|s| s.d_tag == d_tag)
        .map(|s| s.event_id.clone());
    let coordinate = format!("{KIND_SHIPPING}:{pubkey}:{d_tag}");
    let tags = build_commerce_deletion_tags(&[CommerceDeletionTarget {
        event_id: existing_id,
        coordinate: Some(coordinate.clone()),
        kind: KIND_SHIPPING,
    }]);
    publish_commerce_builder(
        EventBuilder::new(Kind::EventDeletion, "Shipping option deleted").tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to delete shipping option: {e}"))?;
    MY_SHIPPING_OPTIONS.write().retain(|s| s.d_tag != d_tag);
    if dioxus::core::Runtime::try_current().is_some() {
        let _ = SHIPPING_STORE
            .resolve()
            .remove_entry(&normalize_shop_coord(&coordinate));
    }
    Ok(())
}

/// Fetch public collections (`kind 30405`) live across marketplace relays + READ pool
/// with Kind-5 deletion reconciliation (`P1-169`).
pub async fn fetch_all_collections(limit: usize) -> Result<Vec<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let target_urls = collect_commerce_target_urls(&client, &[]).await;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .limit(limit.clamp(20, 200));
    let events =
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8))
            .await?;
    let authors: Vec<PublicKey> = events.iter().map(|e| e.pubkey).collect();
    let deletion_index =
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors).await;
    let now = now_secs();
    let mut by_coord: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if !feeds::is_event_live_commerce(&ev, now) || deletion_index.is_deleted(&candidate) {
            continue;
        }
        if let Ok(col) = parse_collection(&ev) {
            let key = normalize_shop_coord(&col.coordinate);
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if is_newer_nip01(col.created_at, &col.event_id, prev.created_at, &prev.event_id)
                    {
                        *prev = col.clone();
                    }
                })
                .or_insert(col);
        }
    }
    let mut cols: Vec<ProductCollection> = by_coord.into_values().collect();
    cols.sort_compact_by_key(|c| std::cmp::Reverse(c.created_at));
    *ALL_COLLECTIONS.write() = cols.clone();
    Ok(cols)
}

/// Fetch collections authored by a specific merchant (`kind 30405`) live across
/// marketplace relays + merchant NIP-65 write relays + READ pool with Kind-5 deletions (`P1-169`).
pub async fn fetch_merchant_collections(merchant_pubkey: &str) -> Result<Vec<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pk = PublicKey::parse(merchant_pubkey)
        .map_err(|e| format!("Invalid merchant pubkey: {e}"))?;
    let canonical_hex = pk.to_hex();
    let merchant_write_urls = crate::stores::relay::coverage::resolve_user_relays(
        &canonical_hex,
        crate::stores::relay::coverage::RelayPurpose::Write,
    )
    .await;
    let ephemeral_guard = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
        &client,
        &merchant_write_urls,
    )
    .await;
    let target_urls = collect_commerce_target_urls(&client, &ephemeral_guard.connected).await;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .author(pk)
        .limit(100);
    let authors = [pk];
    let (events_res, deletion_index) = futures::join!(
        fetch_commerce_filters_live(&client, &target_urls, vec![filter], Duration::from_secs(8)),
        feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &authors),
    );
    ephemeral_guard.cleanup().await;

    let events = events_res?;
    let now = now_secs();
    let mut by_d: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
        let candidate = event_deletion_candidate(&ev);
        if !feeds::is_event_live_commerce(&ev, now) || deletion_index.is_deleted(&candidate) {
            continue;
        }
        if let Ok(col) = parse_collection(&ev) {
            by_d.entry(col.d_tag.clone())
                .and_modify(|prev| {
                    if is_newer_nip01(col.created_at, &col.event_id, prev.created_at, &prev.event_id)
                    {
                        *prev = col.clone();
                    }
                })
                .or_insert(col);
        }
    }
    let mut list: Vec<ProductCollection> = by_d.into_values().collect();
    list.sort_compact_by_key(|c| std::cmp::Reverse(c.created_at));
    Ok(list)
}

/// Fetch all Kind-31555 reviews across a merchant's products in chunks of 40 coordinates
/// (never silently truncating merchants with >40 products — `P1-169`).
pub async fn fetch_merchant_reviews(products: &[Product]) -> Vec<ProductReview> {
    if products.is_empty() {
        return Vec::new();
    }
    let coords: Vec<String> = products.iter().map(|p| p.coordinate.clone()).collect();
    for chunk in coords.chunks(40) {
        let _ = feeds::fetch_reviews_batch(chunk).await;
    }
    let mut all = Vec::new();
    for p in products {
        all.extend(get_product_reviews(&p.coordinate));
    }
    dedup_and_filter_reviews(all)
}

/// Variation entry for publishing a multi-variation product family cleanly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProductVariationRow {
    pub label: String,
    pub specs: Vec<(String, String)>,
    pub price_amount: f64,
    pub stock: Option<u32>,
    pub sku: String,
    pub image_override: Option<String>,
}

/// Publish a parent `Variable` listing plus all child `Variation` listings linked
/// via canonical `a` coordinate (`30402:<merchant>:<parent-d>`).
pub async fn publish_product_family(
    mut parent_data: ProductFormData,
    variations: Vec<ProductVariationRow>,
) -> Result<String> {
    if variations.is_empty() {
        return publish_product(parent_data).await;
    }
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    validate_product_form_data(&parent_data)?;
    for (idx, row) in variations.iter().enumerate() {
        let effective_price = if row.price_amount > 0.0 {
            row.price_amount
        } else {
            parent_data.price_amount
        };
        validate_amount_for_currency(effective_price, &parent_data.price_currency)
            .map_err(|e| format!("Variation {} ('{}') invalid price: {e}", idx + 1, row.label))?;
    }
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;

    let parent_d_tag = crate::utils::format::generate_unique_id();
    let parent_coord = format!("{KIND_PRODUCT}:{pubkey}:{parent_d_tag}");
    parent_data.product_type = ProductType::Variable;
    parent_data.parent_product = None;
    let total_stock: u32 = variations.iter().filter_map(|v| v.stock).sum();
    if variations.iter().any(|v| v.stock.is_some()) {
        parent_data.stock = Some(total_stock);
    }
    let parent_tags = build_product_tags(&parent_data, &parent_d_tag);
    let parent_signed = publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_PRODUCT), parent_data.description.clone())
            .tags(parent_tags),
    )
    .await
    .map_err(|e| format!("Failed to publish parent product: {e}"))?;
    if let Ok(p) = parse_product(&parent_signed) {
        cache_product(p);
    }

    for (idx, row) in variations.into_iter().enumerate() {
        let mut child = parent_data.clone();
        child.product_type = ProductType::Variation;
        child.parent_product = Some(parent_coord.clone());
        if !row.label.trim().is_empty() {
            child.title = format!("{} — {}", parent_data.title.trim(), row.label.trim());
        }
        if row.price_amount > 0.0 {
            child.price_amount = row.price_amount;
        }
        child.stock = row.stock;
        for (k, v) in row.specs {
            child.specs.push((k, v));
        }
        // Emit SKU via dedicated `["sku", ...]` tag, never polluting `spec` axes (`P1-148`).
        child.sku = (!row.sku.trim().is_empty()).then(|| row.sku.trim().to_string());
        if let Some(img) = row.image_override.filter(|s| !s.trim().is_empty()) {
            child.images.insert(0, img.clone());
            if !child.image_metas.is_empty() {
                child.image_metas.insert(
                    0,
                    crate::utils::nip99::ProductImage {
                        url: img,
                        sort_order: Some(0),
                        ..Default::default()
                    },
                );
            }
        }
        let child_d = format!("{parent_d_tag}-v{}", idx + 1);
        let child_tags = build_product_tags(&child, &child_d);
        let child_signed = publish_commerce_builder(
            EventBuilder::new(Kind::Custom(KIND_PRODUCT), child.description.clone())
                .tags(child_tags),
        )
        .await
        .map_err(|e| format!("Failed to publish variation {}: {e}", idx + 1))?;
        if let Ok(p) = parse_product(&child_signed) {
            cache_product(p);
        }
    }

    spawn(async {
        let _ = fetch_my_products().await;
    });
    Ok(parent_d_tag)
}

/// Fetch current user's collections.
pub async fn fetch_my_collections() -> Result<Vec<ProductCollection>> {
    let pubkey =
        nostr_client::get_cached_pubkey().map_err(|e| format!("Not authenticated: {}", e))?;
    let list = fetch_merchant_collections(&pubkey.to_hex()).await?;
    *MY_COLLECTIONS.write() = list.clone();
    Ok(list)
}

/// Create or update a collection (`kind 30405`) via commerce relay fanout.
pub async fn publish_collection(
    data: CollectionFormData,
    existing_d_tag: Option<String>,
) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    if data.title.trim().is_empty() {
        return Err("Title is required".to_string());
    }
    let d_tag = existing_d_tag.unwrap_or_else(crate::utils::format::generate_unique_id);
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![data.title.clone()]),
        Tag::custom("alt", vec![format!("Product collection: {}", data.title)]),
    ];
    if !data.description.trim().is_empty() {
        tags.push(Tag::custom("summary", vec![data.description.clone()]));
    }
    if let Some(ref img) = data.image
        && !img.trim().is_empty()
    {
        tags.push(Tag::custom("image", vec![img.clone()]));
    }
    for coord in &data.products {
        tags.push(Tag::custom("a", vec![coord.clone()]));
    }
    for shipping in &data.shipping_options {
        tags.push(Tag::custom("shipping_option", vec![shipping.clone()]));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_COLLECTION), &data.description).tags(tags);
    let signed = publish_commerce_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    if let Ok(col) = parse_collection(&signed) {
        let mut mine = MY_COLLECTIONS.write();
        mine.retain(|c| c.d_tag != col.d_tag);
        mine.insert(0, col);
    }
    Ok(d_tag)
}

/// Delete a collection (`kind 30405`) via atomic NIP-09 deletion (`e` + `a` + `k`).
pub async fn delete_collection(d_tag: &str) -> Result<()> {
    let collection = MY_COLLECTIONS
        .read()
        .iter()
        .find(|c| c.d_tag == d_tag)
        .cloned()
        .ok_or("Collection not found")?;
    let tags = build_commerce_deletion_tags(&[CommerceDeletionTarget {
        event_id: Some(collection.event_id.clone()),
        coordinate: Some(collection.coordinate.clone()),
        kind: KIND_COLLECTION,
    }]);
    publish_commerce_builder(
        EventBuilder::new(Kind::EventDeletion, "Collection deleted").tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to sign deletion: {}", e))?;
    MY_COLLECTIONS.write().retain(|c| c.d_tag != d_tag);
    ALL_COLLECTIONS
        .write()
        .retain(|c| c.coordinate != collection.coordinate);
    Ok(())
}

/// Search products using instant local FTS + NIP-50 streaming search with local fallback.
#[allow(dead_code)]
pub async fn search_products(query: &str, limit: usize) -> Result<Vec<Product>> {
    let streamed = feeds::stream_search_products(query, limit, |_| {}).await?;
    if !streamed.is_empty() {
        return Ok(streamed);
    }
    let all_products = fetch_all_products().await?;
    let query_lower = query.to_lowercase();
    let filtered: Vec<Product> = all_products
        .into_iter()
        .filter(|p| {
            p.is_visible()
                && (p.title.to_lowercase().contains(&query_lower)
                    || p.description
                        .as_ref()
                        .map(|d| d.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
                    || p.categories
                        .iter()
                        .any(|c| c.to_lowercase().contains(&query_lower)))
        })
        .take(limit)
        .collect();
    Ok(filtered)
}

/// Delete a single product (`kind 30402`) via atomic NIP-09 deletion (`e` + `a` + `k`).
pub async fn delete_product(product_naddr: &str, d_tag: &str) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    let coordinate = format!("{}:{}:{}", KIND_PRODUCT, pubkey.to_hex(), d_tag);
    let existing_id = get_cached_product(product_naddr)
        .or_else(|| get_cached_product_by_coord(&coordinate))
        .map(|p| p.event_id);
    let tags = build_commerce_deletion_tags(&[CommerceDeletionTarget {
        event_id: existing_id,
        coordinate: Some(coordinate.clone()),
        kind: KIND_PRODUCT,
    }]);
    publish_commerce_builder(EventBuilder::new(Kind::EventDeletion, "Product deleted").tags(tags))
        .await
        .map_err(|e| format!("Failed to sign deletion event: {}", e))?;
    MY_PRODUCTS
        .write()
        .retain(|p| p.naddr != product_naddr && p.d_tag != d_tag);
    evict_cached_product(product_naddr, &coordinate);
    Ok(())
}

/// Atomically delete a variable product family (parent + ALL same-author child variations)
/// in a single NIP-09 `kind 5` event carrying `e` + `a` + `k` for every member.
pub async fn delete_product_family(parent: &Product, variations: &[Product]) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut targets = Vec::with_capacity(1 + variations.len());
    targets.push(CommerceDeletionTarget {
        event_id: Some(parent.event_id.clone()),
        coordinate: Some(parent.coordinate.clone()),
        kind: KIND_PRODUCT,
    });
    for v in variations {
        if v.pubkey.eq_ignore_ascii_case(&parent.pubkey) {
            targets.push(CommerceDeletionTarget {
                event_id: Some(v.event_id.clone()),
                coordinate: Some(v.coordinate.clone()),
                kind: KIND_PRODUCT,
            });
        }
    }
    let tags = build_commerce_deletion_tags(&targets);
    publish_commerce_builder(
        EventBuilder::new(Kind::EventDeletion, "Product family deleted").tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to delete product family: {e}"))?;

    let mut removed_coords: HashSet<String> = HashSet::new();
    removed_coords.insert(normalize_shop_coord(&parent.coordinate));
    evict_cached_product(&parent.naddr, &parent.coordinate);
    for v in variations {
        removed_coords.insert(normalize_shop_coord(&v.coordinate));
        evict_cached_product(&v.naddr, &v.coordinate);
    }
    MY_PRODUCTS
        .write()
        .retain(|p| !removed_coords.contains(&normalize_shop_coord(&p.coordinate)));
    Ok(())
}

/// Update a product by republishing with the same `d`-tag and immediately refreshing caches.
pub async fn update_product(d_tag: &str, data: ProductFormData) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    validate_product_form_data(&data)?;
    let tags = build_product_tags(&data, d_tag);
    let signed = publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description.clone()).tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to sign product event: {}", e))?;
    if let Ok(parsed) = parse_product(&signed) {
        cache_product(parsed.clone());
        let mut mine = MY_PRODUCTS.write();
        if let Some(slot) = mine.iter_mut().find(|p| p.d_tag == parsed.d_tag) {
            *slot = parsed;
        } else {
            mine.insert(0, parsed);
        }
    }
    Ok(d_tag.to_string())
}

/// Mark a product as sold (or active again when `sold == false`), setting `stock = Some(0)`
/// when sold and preserving all listing metadata (`30405:` collections, `30409:` Event Market
/// refs, `imeta` fields, `price.frequency`, and `shipping_option` `extra_cost` — `P1-150`).
#[allow(dead_code)]
pub async fn mark_product_sold(product: Product) -> Result<()> {
    set_product_sold_status(product, true).await
}

/// Toggle a listing's NIP-99 `status` between `"sold"` and `"active"`.
pub async fn set_product_sold_status(product: Product, sold: bool) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let next_stock = if sold {
        Some(0)
    } else {
        match product.stock {
            Some(0) => Some(1),
            other => other,
        }
    };
    let event_market_refs =
        fetch_product_event_market_refs(&product.coordinate, &product.event_id).await;
    let data = ProductFormData {
        title: product.title.clone(),
        description: product
            .description
            .clone()
            .or_else(|| product.summary.clone())
            .unwrap_or_default(),
        price_amount: product.price.amount,
        price_currency: product.price.currency.clone(),
        price_frequency: product.price.frequency.clone(),
        images: product.images.iter().map(|i| i.url.clone()).collect(),
        image_metas: product.images.clone(),
        categories: product.categories.clone(),
        is_digital: product.format.is_digital(),
        stock: next_stock,
        specs: product
            .specs
            .iter()
            .map(|s| (s.key.clone(), s.value.clone()))
            .collect(),
        sku: None,
        shipping_options: product.shipping_options.clone(),
        shipping_option_refs: product.shipping_option_refs.clone(),
        collections: product.collections.clone(),
        event_market_refs,
        condition: product.condition.clone(),
        published_at: product.published_at.or(Some(product.created_at)),
        status: Some(if sold { "sold" } else { "active" }.to_string()),
        location: product.location.clone(),
        geohash: product.geohash.clone(),
        summary_override: product.summary.clone(),
        product_type: product.product_type,
        parent_product: product.parent_product.clone(),
        visibility: product.visibility,
        weight: product.weight.clone(),
        dimensions: product.dimensions.clone(),
        shipping_adjustments: product.shipping_adjustments.clone(),
        // Strip any legacy public download/license secrets when republishing (`3.14-CRIT`).
        download_url: None,
        license_key: None,
        content_hash: product.content_hash.clone(),
        file_size: product.file_size,
        file_type: product.file_type.clone(),
        content_warning: product.content_warning.clone(),
    };
    update_product(&product.d_tag, data).await?;
    Ok(())
}

/// Update a listing's NIP-99 `stock` count (setting `status = "sold"` when `next_stock == 0`
/// and `"active"` otherwise) while preserving all metadata (`30405:` collections, `30409:`
/// Event Market refs, `imeta`, `price.frequency`, and shipping options) and stripping legacy
/// public download/license secrets (`3.14e`).
pub async fn set_product_stock(product: Product, next_stock: u32) -> Result<Product> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let event_market_refs =
        fetch_product_event_market_refs(&product.coordinate, &product.event_id).await;
    let status = if next_stock == 0 { "sold" } else { "active" };
    let data = ProductFormData {
        title: product.title.clone(),
        description: product
            .description
            .clone()
            .or_else(|| product.summary.clone())
            .unwrap_or_default(),
        price_amount: product.price.amount,
        price_currency: product.price.currency.clone(),
        price_frequency: product.price.frequency.clone(),
        images: product.images.iter().map(|i| i.url.clone()).collect(),
        image_metas: product.images.clone(),
        categories: product.categories.clone(),
        is_digital: product.format.is_digital(),
        stock: Some(next_stock),
        specs: product
            .specs
            .iter()
            .map(|s| (s.key.clone(), s.value.clone()))
            .collect(),
        sku: None,
        shipping_options: product.shipping_options.clone(),
        shipping_option_refs: product.shipping_option_refs.clone(),
        collections: product.collections.clone(),
        event_market_refs,
        condition: product.condition.clone(),
        published_at: product.published_at.or(Some(product.created_at)),
        status: Some(status.to_string()),
        location: product.location.clone(),
        geohash: product.geohash.clone(),
        summary_override: product.summary.clone(),
        product_type: product.product_type,
        parent_product: product.parent_product.clone(),
        visibility: product.visibility,
        weight: product.weight.clone(),
        dimensions: product.dimensions.clone(),
        shipping_adjustments: product.shipping_adjustments.clone(),
        download_url: None,
        license_key: None,
        content_hash: product.content_hash.clone(),
        file_size: product.file_size,
        file_type: product.file_type.clone(),
        content_warning: product.content_warning.clone(),
    };
    let d_tag = product.d_tag.clone();
    update_product(&d_tag, data).await?;
    let refreshed = MY_PRODUCTS
        .peek()
        .iter()
        .find(|p| p.d_tag == d_tag)
        .cloned()
        .unwrap_or(Product {
            stock: Some(next_stock),
            status: Some(status.to_string()),
            ..product
        });
    Ok(refreshed)
}

static HANDLER_RECS_PUBLISHED: AtomicBool = AtomicBool::new(false);

/// Canonical NIP-89 storefront web template (`https://nostr.blue/marketplace/store/{npub}`).
#[allow(dead_code)]
pub const MARKETPLACE_STORE_URL_TEMPLATE: &str = "https://nostr.blue/marketplace/store/{npub}";

/// Retained as a clean no-op: per-merchant `kind 31990` handler definitions are
/// intentionally no longer spammed on every seller publish.
#[allow(dead_code)]
pub async fn publish_marketplace_handler_recs_if_needed() -> Result<()> {
    HANDLER_RECS_PUBLISHED.store(true, AtomicOrdering::SeqCst);
    Ok(())
}

/// How a merchant prefers to be paid (market-spec `payment_preference` from kind 0).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MerchantPaymentPreference {
    Manual,
    Ecash,
    Lud16,
}

#[allow(dead_code)]
impl MerchantPaymentPreference {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "ecash" | "cashu" => Some(Self::Ecash),
            "lud16" | "lightning" => Some(Self::Lud16),
            _ => None,
        }
    }
}

/// Resolve a merchant's payment preference from a kind-0 [`crate::stores::profiles::Profile`].
/// Defaults to [`MerchantPaymentPreference::Manual`] when `payment_preference` is unset
/// (even when `lud16` is populated — `MKT-06`).
pub fn resolve_merchant_payment_from_profile(
    profile: Option<&crate::stores::profiles::Profile>,
) -> MerchantPaymentPreference {
    if let Some(profile) = profile
        && let Some(pref) = profile.payment_preference()
        && let Some(mode) = MerchantPaymentPreference::from_str(&pref)
    {
        return mode;
    }
    MerchantPaymentPreference::Manual
}

/// Resolve a merchant's payment preference from their cached kind-0 metadata.
#[allow(dead_code)]
pub fn resolve_merchant_payment(merchant_pubkey: &str) -> MerchantPaymentPreference {
    let profile = crate::stores::profiles::get_cached_profile(merchant_pubkey);
    resolve_merchant_payment_from_profile(profile.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::{parse_product, ProductFormat};

    #[test]
    fn test_build_product_tags_round_trip_physical() {
        let merch_pk = "a".repeat(64);
        let ship_coord = format!("30406:{merch_pk}:us-standard");
        let col_ship_coord = format!("30405:{merch_pk}:summer-ship");
        let col_coord = format!("30405:{merch_pk}:featured");
        let em_coord = format!("30409:{merch_pk}:spring-fest");
        let data = ProductFormData {
            title: "Test Widget".to_string(),
            description: "A widget".to_string(),
            price_amount: 50.0,
            price_currency: "USD".to_string(),
            price_frequency: Some("M".to_string()),
            images: vec!["https://example.com/widget.png".to_string()],
            image_metas: vec![crate::utils::nip99::ProductImage {
                url: "https://example.com/widget.png".to_string(),
                dimensions: Some("800x600".to_string()),
                sort_order: Some(0),
                alt: Some("Front view".to_string()),
                blurhash: Some("LKO2?U%2Tw=w]~RBVZRi".to_string()),
                mime: Some("image/png".to_string()),
            }],
            categories: vec!["electronics".to_string(), "gadgets".to_string()],
            is_digital: false,
            stock: Some(7),
            specs: vec![("color".to_string(), "red".to_string())],
            sku: Some("WDG-RED-01".to_string()),
            shipping_options: vec!["Worldwide".to_string(), ship_coord.clone()],
            shipping_option_refs: vec![
                ProductShippingOptionRef {
                    coordinate: ship_coord.clone(),
                    d_tag: Some("us-standard".to_string()),
                    extra_cost: Some(3.5),
                    extra_cost_malformed: false,
                },
                ProductShippingOptionRef {
                    coordinate: col_ship_coord.clone(),
                    d_tag: Some("summer-ship".to_string()),
                    extra_cost: Some(2.0),
                    extra_cost_malformed: false,
                },
            ],
            collections: vec![col_coord.clone()],
            event_market_refs: vec![em_coord.clone()],
            condition: Some("new".to_string()),
            published_at: Some(1_700_000_000),
            weight: Some((1.0, "lb".to_string())),
            dimensions: Some(("10x5x2".to_string(), "in".to_string())),
            visibility: ProductVisibility::PreOrder,
            ..Default::default()
        };
        validate_product_form_data(&data).expect("valid form data");
        let tags = build_product_tags(&data, "test-widget");
        // Free-text "Worldwide" MUST NOT be emitted into shipping_option tags (`P1-145`).
        assert!(!tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("shipping_option")
                && t.as_slice().get(1).map(String::as_str) == Some("Worldwide")));
        // Weight & dimensions normalized to integer "g" and "cm" (`P1-145`).
        assert!(tags.iter().any(|t| t.as_slice() == ["weight", "454", "g"]));
        assert!(tags.iter().any(|t| t.as_slice() == ["dim", "25x13x5", "cm"]));
        // SKU emitted via dedicated `sku` tag, NOT `spec` (`P1-148`).
        assert!(tags.iter().any(|t| t.as_slice() == ["sku", "WDG-RED-01"]));
        assert!(!tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("spec")
                && t.as_slice().get(1).map(String::as_str) == Some("sku")));
        // 30409 Event Market ref preserved (`P1-150`).
        assert!(tags
            .iter()
            .any(|t| t.as_slice() == ["a", em_coord.as_str()]));

        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description.clone())
            .tags(tags)
            .finalize(&keys)
            .expect("sign");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.title, "Test Widget");
        assert_eq!(product.format, ProductFormat::Physical);
        assert_eq!(product.stock, Some(7));
        assert_eq!(product.price.frequency.as_deref(), Some("M"));
        assert_eq!(product.weight_grams(), Some(454));
        assert_eq!(product.dimensions_cm(), Some((25.0, 13.0, 5.0)));
        assert_eq!(product.images[0].alt.as_deref(), Some("Front view"));
        assert_eq!(product.images[0].mime.as_deref(), Some("image/png"));
        assert_eq!(product.collections, vec![col_coord]);
        assert_eq!(product.shipping_extra_cost_for(&ship_coord).unwrap(), Some(3.5));
        assert_eq!(product.shipping_extra_cost_for(&col_ship_coord).unwrap(), Some(2.0));
        assert_eq!(
            product.listing_status(),
            crate::utils::nip99::ListingStatus::PreOrder
        );
    }

    #[test]
    fn test_validate_product_form_data_rejects_bad_precision_and_currency() {
        let bad_sats = ProductFormData {
            title: "Widget".into(),
            price_amount: 10.5,
            price_currency: "SATS".into(),
            ..Default::default()
        };
        assert!(validate_product_form_data(&bad_sats).is_err());

        let bad_btc = ProductFormData {
            title: "Widget".into(),
            price_amount: 0.000000001,
            price_currency: "BTC".into(),
            ..Default::default()
        };
        assert!(validate_product_form_data(&bad_btc).is_err());

        let bad_cur = ProductFormData {
            title: "Widget".into(),
            price_amount: 10.0,
            price_currency: "FAKECUR".into(),
            ..Default::default()
        };
        assert!(validate_product_form_data(&bad_cur).is_err());

        // Cross-currency handling adjustment MUST fail closed (`W1-P1-17`)
        let bad_handling_cur = ProductFormData {
            title: "Widget".into(),
            price_amount: 25.0,
            price_currency: "USD".into(),
            shipping_adjustments: Some(ProductShippingAdjustments {
                weight_allowance_grams: Some(50),
                handling: Some(nostrblue_protocol::nip99_commerce::SourcePriceQuote {
                    amount: 2.0,
                    currency: "EUR".into(),
                    normalized_currency: "EUR".into(),
                }),
            }),
            ..Default::default()
        };
        assert!(validate_product_form_data(&bad_handling_cur).is_err());

        let ok_handling_cur = ProductFormData {
            title: "Widget".into(),
            price_amount: 25.0,
            price_currency: "USD".into(),
            shipping_adjustments: Some(ProductShippingAdjustments {
                weight_allowance_grams: Some(50),
                handling: Some(nostrblue_protocol::nip99_commerce::SourcePriceQuote {
                    amount: 2.0,
                    currency: "usd".into(),
                    normalized_currency: "USD".into(),
                }),
            }),
            ..Default::default()
        };
        assert!(validate_product_form_data(&ok_handling_cur).is_ok());
    }

    #[test]
    fn test_reviews_dedup_by_author_d_tag_and_reject_self_reviews() {
        let merch = "a".repeat(64);
        let buyer = "b".repeat(64);
        let coord = format!("30402:{merch}:widget");
        let d_tag = format!("a:{coord}");

        let older = ProductReview {
            d_tag: d_tag.clone(),
            event_id: "2".repeat(64),
            reviewer_pubkey: buyer.clone(),
            created_at: 100,
            product_coordinate: coord.clone(),
            thumb_rating: 0.2,
            content: "initial".into(),
            value_rating: None,
            quality_rating: None,
            delivery_rating: None,
            communication_rating: None,
            custom_ratings: vec![],
        };
        let newer = ProductReview {
            d_tag: d_tag.clone(),
            event_id: "1".repeat(64),
            reviewer_pubkey: buyer.clone(),
            created_at: 200,
            product_coordinate: coord.clone(),
            thumb_rating: 1.0,
            content: "updated".into(),
            value_rating: None,
            quality_rating: None,
            delivery_rating: None,
            communication_rating: None,
            custom_ratings: vec![],
        };
        let self_rev = ProductReview {
            d_tag: d_tag.clone(),
            event_id: "3".repeat(64),
            reviewer_pubkey: merch.clone(),
            created_at: 300,
            product_coordinate: coord.clone(),
            thumb_rating: 1.0,
            content: "my own item".into(),
            value_rating: None,
            quality_rating: None,
            delivery_rating: None,
            communication_rating: None,
            custom_ratings: vec![],
        };
        let bad_target = ProductReview {
            d_tag: "a:30402:nothex:widget".into(),
            event_id: "4".repeat(64),
            reviewer_pubkey: "c".repeat(64),
            created_at: 400,
            product_coordinate: "30402:nothex:widget".into(),
            thumb_rating: 1.0,
            content: "bad".into(),
            value_rating: None,
            quality_rating: None,
            delivery_rating: None,
            communication_rating: None,
            custom_ratings: vec![],
        };

        let bucket = ReviewSummaryBucket::from_reviews(vec![older, newer.clone(), self_rev, bad_target]);
        assert_eq!(bucket.reviews.len(), 1);
        assert_eq!(bucket.reviews[0].event_id, newer.event_id);
        assert_eq!(bucket.average_score, Some(1.0));
    }

    #[test]
    fn test_build_product_tags_round_trip_digital() {
        let data = ProductFormData {
            title: "E-Book".to_string(),
            description: String::new(),
            price_amount: 1000.0,
            price_currency: "sats".to_string(),
            is_digital: true,
            published_at: Some(1_700_000_000),
            // Even if populated on a legacy form struct, public `kind:30402` tags
            // MUST NEVER emit plaintext `download` or `license` secrets (`3.14-CRIT`).
            download_url: Some("https://example.com/secret-book.pdf".to_string()),
            license_key: Some("SECRET-LICENSE-KEY-123".to_string()),
            content_hash: Some("aa".repeat(32)),
            file_size: Some(42_000),
            file_type: Some("application/pdf".to_string()),
            ..Default::default()
        };
        let tags = build_product_tags(&data, "ebook");
        assert!(!tags
            .iter()
            .any(|t| matches!(t.kind(), "download" | "license")));
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "")
            .tags(tags)
            .finalize(&keys)
            .expect("sign");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.format, ProductFormat::Digital);
        assert!(product.has_digital_delivery());
        assert!(product.shipping_options.is_empty());
        assert!(product.download_url.is_none());
        assert!(product.license_key.is_none());
        assert_eq!(product.content_hash.as_deref(), Some("aa".repeat(32).as_str()));
        assert_eq!(product.file_size, Some(42_000));
        assert_eq!(product.file_type.as_deref(), Some("application/pdf"));
    }

    #[test]
    fn test_compare_and_is_newer_replaceable_nip01_lowest_id_wins() {
        assert!(is_newer_replaceable(200, "ffff", 100, "0001"));
        assert!(!is_newer_replaceable(100, "0001", 200, "ffff"));
        // Equal timestamp: lexicographically LOWER event_id MUST win per NIP-01.
        assert!(is_newer_replaceable(100, "000a", 100, "000b"));
        assert!(is_newer_replaceable(100, "000A", 100, "000b"));
        assert!(!is_newer_replaceable(100, "000b", 100, "000a"));
        assert!(!is_newer_replaceable(100, "000a", 100, "000a"));
        assert_eq!(
            compare_replaceable(100, "000a", 100, "000b"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn test_format_minor_amount_for_currency_precision() {
        assert_eq!(format_minor_amount_for_currency(1500, "SATS"), "1,500 sats");
        assert_eq!(format_minor_amount_for_currency(1500, "SAT"), "1,500 sats");
        assert_eq!(format_minor_amount_for_currency(1500, "JPY"), "¥1,500 JPY");
        assert_eq!(
            format_minor_amount_for_currency(12345, "BTC"),
            "0.00012345 BTC"
        );
        assert_eq!(format_minor_amount_for_currency(100_000_000, "BTC"), "1 BTC");
        assert_eq!(format_minor_amount_for_currency(50_000_000, "BCH"), "0.5 BCH");
        assert_eq!(
            format_minor_amount_for_currency(250_000, "XSL"),
            "0.0025 XSL"
        );
        assert_eq!(format_minor_amount_for_currency(1050, "USD"), "$10.50 USD");
        assert_eq!(format_minor_amount_for_currency(0, "USD"), "$0.00 USD");
        assert_eq!(
            format_minor_amount_for_currency(500, "GRAINS"),
            "500 grains"
        );
        assert_eq!(
            format_minor_amount_for_currency(500, "BCH-SAT"),
            "500 BCH sats"
        );
    }

    #[test]
    fn test_resolve_merchant_payment_defaults_to_manual_even_with_lud16() {
        let keys = Keys::generate();
        let ev_lud16_only = EventBuilder::new(
            Kind::Metadata,
            r#"{"name":"shop","lud16":"shop@example.com"}"#,
        )
        .finalize(&keys)
        .unwrap();
        let p_lud16 = crate::stores::profiles::parse_profile_event(&ev_lud16_only).unwrap();
        assert_eq!(
            resolve_merchant_payment_from_profile(Some(&p_lud16)),
            MerchantPaymentPreference::Manual
        );

        let ev_pref_tag = EventBuilder::new(
            Kind::Metadata,
            r#"{"name":"shop","lud16":"shop@example.com"}"#,
        )
        .tags([Tag::custom("payment_preference", ["lud16"])])
        .finalize(&keys)
        .unwrap();
        let p_pref_tag = crate::stores::profiles::parse_profile_event(&ev_pref_tag).unwrap();
        assert_eq!(
            resolve_merchant_payment_from_profile(Some(&p_pref_tag)),
            MerchantPaymentPreference::Lud16
        );

        assert_eq!(
            resolve_merchant_payment_from_profile(None),
            MerchantPaymentPreference::Manual
        );
    }
}
