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
    build_commerce_deletion_tags, build_shipping_policy_tags, CommerceDeletionTarget,
    SHIPPING_POLICY_DTAG, WIRE_TAG_SHIPPING_ADJUSTMENTS,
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

impl ReviewSummaryBucket {
    pub fn from_reviews(mut reviews: Vec<ProductReview>) -> Self {
        reviews.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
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
    });
}

/// Cache a product into both O(1) `PRODUCTS_STORE` and `PRODUCTS_CACHE` (newest-wins).
pub fn cache_product(product: Product) {
    ensure_shop_reset_hook_registered();
    let coord_key = normalize_shop_coord(&product.coordinate);
    if dioxus::core::Runtime::try_current().is_some() {
        let store = PRODUCTS_STORE.resolve();
        let should_insert = store
            .peek_entry(&coord_key)
            .is_none_or(|existing| product.created_at >= existing.created_at);
        if should_insert {
            store.insert_entry(coord_key, product.clone());
        }
    }
    let mut cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&product.naddr)
        && product.created_at < existing.created_at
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

/// Cache a shipping option into both `SHIPPING_STORE` and `SHIPPING_CACHE`.
pub fn cache_shipping(shipping: ShippingOption) {
    ensure_shop_reset_hook_registered();
    let coord_key = normalize_shop_coord(&shipping.coordinate);
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SHIPPING_STORE.resolve();
        let should_insert = store
            .peek_entry(&coord_key)
            .is_none_or(|existing| shipping.created_at >= existing.created_at);
        if should_insert {
            store.insert_entry(coord_key.clone(), shipping.clone());
        }
    }
    let mut cache = SHIPPING_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.put(shipping.naddr.clone(), shipping.clone());
    cache.put(coord_key, shipping);
}

/// Cache an Event Market bundle into `EVENT_MARKETS_STORE`.
pub fn cache_event_market_bundle(bundle: EventMarketBundle) {
    ensure_shop_reset_hook_registered();
    if dioxus::core::Runtime::try_current().is_some() {
        let key = normalize_shop_coord(&bundle.roster.coordinate);
        EVENT_MARKETS_STORE.resolve().insert_entry(key, bundle);
    }
}

/// Batch-fetch shipping options by coordinates (e.g., `"30406:pubkey:d-tag"`) in a
/// single relay round-trip (zero N+1 sequential awaits).
pub async fn fetch_shipping_options(coordinates: &[String]) -> Result<Vec<ShippingOption>> {
    if coordinates.is_empty() {
        return Ok(vec![]);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filters = Vec::new();
    let mut cached_hits = Vec::new();
    let mut seen_coords = HashSet::new();

    for coord in coordinates {
        let key = normalize_shop_coord(coord);
        if !seen_coords.insert(key.clone()) {
            continue;
        }
        if let Some(hit) = get_cached_shipping(&key) {
            cached_hits.push(hit);
        }
        let parts: Vec<&str> = coord.trim().split(':').collect();
        if parts.len() >= 3
            && parts[0] == "30406"
            && let Ok(pubkey) = PublicKey::from_hex(parts[1])
        {
            let d_tag = parts[2..].join(":");
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_SHIPPING))
                    .author(pubkey)
                    .identifier(&d_tag)
                    .limit(1),
            );
        }
    }

    if filters.is_empty() {
        return Ok(cached_hits);
    }

    let now = now_secs();
    let mut by_coord: HashMap<String, ShippingOption> = cached_hits
        .into_iter()
        .map(|o| (normalize_shop_coord(&o.coordinate), o))
        .collect();

    if let Ok(events) = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Ui,
    )
    .await
    {
        for event in events {
            if !feeds::is_event_live_commerce(&event, now) {
                continue;
            }
            if let Ok(shipping) = parse_shipping(&event) {
                cache_shipping(shipping.clone());
                let key = normalize_shop_coord(&shipping.coordinate);
                by_coord
                    .entry(key)
                    .and_modify(|prev| {
                        if shipping.created_at > prev.created_at {
                            *prev = shipping.clone();
                        }
                    })
                    .or_insert(shipping);
            }
        }
    }
    Ok(by_coord.into_values().collect())
}

/// Get reviews for a product by coordinate.
pub fn get_product_reviews(product_coordinate: &str) -> Vec<ProductReview> {
    let key = product_coordinate.trim().to_ascii_lowercase();
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(bucket) = PRODUCT_REVIEWS_STORE.resolve().peek_entry(&key)
    {
        return bucket.reviews;
    }
    REVIEWS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

/// Cache a review into both `PRODUCT_REVIEWS_STORE` and `REVIEWS_CACHE`.
pub fn cache_review(review: ProductReview) {
    let key = review.product_coordinate.trim().to_ascii_lowercase();
    let updated_list = {
        let mut cache = REVIEWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let reviews = cache.entry(key.clone()).or_default();
        if !reviews.iter().any(|r| r.event_id == review.event_id) {
            reviews.push(review);
            reviews.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
        }
        reviews.clone()
    };
    if dioxus::core::Runtime::try_current().is_some() {
        PRODUCT_REVIEWS_STORE
            .resolve()
            .insert_entry(key, ReviewSummaryBucket::from_reviews(updated_list));
    }
}

/// Parse and cache reviews from events.
pub fn cache_review_events(events: &[NostrEvent]) {
    for event in events {
        if let Ok(review) = parse_review(event) {
            cache_review(review);
        }
    }
}

/// Calculate average rating (`0.0..=1.0`) for a product.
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
    let mut merged: HashMap<String, Product> = match client.database().query(browse_filter()).await {
        Ok(db_events) => db_events
            .iter()
            .filter(|e| feeds::is_event_live_commerce(e, now))
            .filter_map(|e| parse_product(e).ok())
            .map(|p| {
                cache_product(p.clone());
                (p.coordinate.to_ascii_lowercase(), p)
            })
            .collect(),
        Err(e) => {
            log::warn!("Shop DB query failed, starting from empty cache: {}", e);
            HashMap::new()
        }
    };

    if let Ok(page) = feeds::fetch_browse_products_page(None, BROWSE_PULL_LIMIT).await {
        for p in page.products {
            let key = p.coordinate.to_ascii_lowercase();
            merged
                .entry(key)
                .and_modify(|existing| {
                    if p.created_at > existing.created_at {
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
    let cached: HashMap<String, Product> = match client.database().query(browse_filter()).await {
        Ok(db_events) => db_events
            .iter()
            .filter(|e| feeds::is_event_live_commerce(e, now))
            .filter_map(|e| parse_product(e).ok())
            .map(|p| {
                cache_product(p.clone());
                (p.coordinate.to_ascii_lowercase(), p)
            })
            .collect(),
        Err(e) => {
            log::warn!("Shop DB cache query failed: {}", e);
            HashMap::new()
        }
    };
    let mut all: Vec<Product> = cached.into_values().collect();
    all.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Fetch products by merchant (outbox + commerce relays, expiration & tombstone filtered).
pub async fn fetch_products_by_merchant(pubkey: &str, limit: usize) -> Result<Vec<Product>> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = products_filter_by_author(pk, limit);
    let now = now_secs();
    let events =
        crate::stores::nostr_client::fetch_events_aggregated_outbox(filter, Duration::from_secs(10))
            .await?;
    cache_product_events(&events);
    let mut by_coord: HashMap<String, Product> = HashMap::new();
    for ev in &events {
        if !feeds::is_event_live_commerce(ev, now) {
            continue;
        }
        if let Ok(p) = parse_product(ev) {
            let key = p.coordinate.to_ascii_lowercase();
            by_coord
                .entry(key)
                .and_modify(|prev| {
                    if p.created_at > prev.created_at {
                        *prev = p.clone();
                    }
                })
                .or_insert(p);
        }
    }
    let mut products: Vec<Product> = by_coord.into_values().collect();
    products.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(products)
}

/// Fetch a specific product by naddr.
pub async fn fetch_product_by_naddr(naddr: &str) -> Result<Option<Product>> {
    if let Some(cached) = get_cached_product(naddr)
        && !feeds::is_product_deleted_in_cache(&cached)
    {
        return Ok(Some(cached));
    }
    let nip19 = Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    let coordinate = nip19.coordinate;
    let pk = coordinate.public_key;
    let identifier = coordinate.identifier.clone();
    let filter = product_filter_by_coordinate(pk, &identifier);
    let now = now_secs();
    let events =
        crate::stores::nostr_client::fetch_events_aggregated_outbox(filter, Duration::from_secs(10))
            .await?;
    if let Some(event) = events
        .iter()
        .filter(|e| feeds::is_event_live_commerce(e, now))
        .max_by_key(|e| e.created_at)
        && let Ok(product) = parse_product(event)
    {
        cache_product(product.clone());
        return Ok(Some(product));
    }
    Ok(None)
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

/// Fetch reviews for a product.
pub async fn fetch_product_reviews(product_coordinate: &str) -> Result<Vec<ProductReview>> {
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::fetch_product_reviews",
    )
    .await;
    let filter = reviews_filter_for_product(product_coordinate, 50);
    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
            .await?;
    cache_review_events(&events);
    Ok(get_product_reviews(product_coordinate))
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
    crate::stores::shop_database::clear_persisted_cart();
}

/// Form data for creating or updating a product (`kind 30402`).
#[derive(Clone, Debug, Default)]
pub struct ProductFormData {
    pub title: String,
    pub description: String,
    pub price_amount: f64,
    pub price_currency: String,
    pub images: Vec<String>,
    pub categories: Vec<String>,
    pub is_digital: bool,
    pub stock: Option<u32>,
    pub specs: Vec<(String, String)>,
    pub shipping_options: Vec<String>,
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
    /// Optional weight `(value, unit)` (e.g. `(500.0, "g")`).
    pub weight: Option<(f64, String)>,
    /// Optional dimensions `("LxWxH", unit)` (e.g. `("20x15x5", "cm")`).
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

/// Build the canonical tag set for a `kind 30402` product event.
fn build_product_tags(data: &ProductFormData, d_tag: &str) -> Vec<Tag> {
    let format = if data.is_digital {
        ProductFormat::Digital
    } else {
        ProductFormat::Physical
    };
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![data.title.clone()]),
        Tag::custom("alt", vec![format!("Product listing: {}", data.title)]),
        Tag::custom(
            "price",
            vec![data.price_amount.to_string(), data.price_currency.clone()],
        ),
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
    if data.product_type == ProductType::Variation
        && let Some(parent) = &data.parent_product
        && !parent.is_empty()
    {
        tags.push(Tag::custom("a", vec![parent.clone()]));
    }
    for (idx, img_url) in data.images.iter().enumerate() {
        if !img_url.trim().is_empty() {
            tags.push(Tag::custom(
                "image",
                vec![img_url.trim().to_string(), String::new(), idx.to_string()],
            ));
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
        tags.push(Tag::custom("spec", vec![key.clone(), value.clone()]));
    }
    if !data.is_digital {
        for opt in &data.shipping_options {
            if !opt.trim().is_empty() {
                tags.push(Tag::custom("shipping_option", vec![opt.trim().to_string()]));
            }
        }
        if let Some((val, ref unit)) = data.weight
            && val.is_finite()
            && val > 0.0
            && !unit.trim().is_empty()
        {
            tags.push(Tag::custom(
                "weight",
                vec![val.to_string(), unit.trim().to_string()],
            ));
        }
        if let Some((ref dims, ref unit)) = data.dimensions
            && !dims.trim().is_empty()
            && !unit.trim().is_empty()
        {
            tags.push(Tag::custom(
                "dim",
                vec![dims.trim().to_string(), unit.trim().to_string()],
            ));
        }
        if let Some(ref adj) = data.shipping_adjustments
            && let Ok(json) = serde_json::to_string(adj)
        {
            tags.push(Tag::custom(
                WIRE_TAG_SHIPPING_ADJUSTMENTS,
                vec!["1".to_string(), json],
            ));
        }
    } else {
        if let Some(ref dl) = data.download_url
            && !dl.trim().is_empty()
        {
            tags.push(Tag::custom("download", vec![dl.trim().to_string()]));
        }
        if let Some(ref lic) = data.license_key
            && !lic.trim().is_empty()
        {
            tags.push(Tag::custom("license", vec![lic.trim().to_string()]));
        }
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
    if data.title.trim().is_empty() {
        return Err("Title is required".to_string());
    }
    if data.price_amount <= 0.0 {
        return Err("Price must be greater than 0".to_string());
    }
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

/// Publish a product review (`kind 31555`) via commerce relay fanout.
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
    let d_tag = format!("a:{}", product_coordinate);
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("a", vec![product_coordinate.to_string()]),
        Tag::custom("alt", vec!["Product review".to_string()]),
        Tag::custom(
            "rating",
            vec![format!("{:.1}", overall_rating), "thumb".to_string()],
        ),
    ];
    if let Some(v) = value_rating {
        tags.push(Tag::custom("rating", vec![format!("{:.1}", v), "value".to_string()]));
    }
    if let Some(q) = quality_rating {
        tags.push(Tag::custom("rating", vec![format!("{:.1}", q), "quality".to_string()]));
    }
    if let Some(d) = delivery_rating {
        tags.push(Tag::custom("rating", vec![format!("{:.1}", d), "delivery".to_string()]));
    }
    if let Some(c) = communication_rating {
        tags.push(Tag::custom(
            "rating",
            vec![format!("{:.1}", c), "communication".to_string()],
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

/// Fetch a collection by naddr.
#[allow(dead_code)]
pub async fn fetch_collection_by_naddr(naddr: &str) -> Result<Option<ProductCollection>> {
    if nostr_client::NOSTR_CLIENT.read().is_none() {
        return Err("Client not initialized".to_string());
    }
    let coordinate = nostr::nips::nip19::Nip19::from_bech32(naddr)
        .map_err(|e| format!("Invalid naddr: {}", e))?;
    let (pubkey, d_tag) = match &coordinate {
        nostr::nips::nip19::Nip19::Coordinate(c) => (c.public_key, c.identifier.clone()),
        _ => return Err("Not a valid collection address".to_string()),
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .author(pubkey)
        .identifier(&d_tag)
        .limit(1);
    let now = now_secs();
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch collection: {}", e))?;
    if let Some(event) = events
        .iter()
        .filter(|e| feeds::is_event_live_commerce(e, now))
        .max_by_key(|e| e.created_at)
    {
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

/// Batch-fetch all products in a collection in ONE relay round-trip (zero N+1 awaits).
pub async fn fetch_collection_products(collection: &ProductCollection) -> Result<Vec<Product>> {
    if collection.products.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filters = Vec::new();
    let mut cached_by_coord: HashMap<String, Product> = HashMap::new();

    for coord in &collection.products {
        let key = coord.trim().to_ascii_lowercase();
        if let Some(p) = get_cached_product_by_coord(&key) {
            cached_by_coord.insert(key, p);
        }
        let parts: Vec<&str> = coord.splitn(3, ':').collect();
        if parts.len() >= 3
            && let Ok(pk) = PublicKey::parse(parts[1])
        {
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(KIND_PRODUCT))
                    .author(pk)
                    .identifier(parts[2])
                    .limit(1),
            );
        }
    }

    let now = now_secs();
    if !filters.is_empty()
        && let Ok(events) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(filters),
            nostr_client::FetchProfile::Ui,
        )
        .await
    {
        for ev in events {
            if !feeds::is_event_live_commerce(&ev, now) {
                continue;
            }
            if let Ok(p) = parse_product(&ev) {
                cache_product(p.clone());
                let key = p.coordinate.to_ascii_lowercase();
                cached_by_coord
                    .entry(key)
                    .and_modify(|prev| {
                        if p.created_at > prev.created_at {
                            *prev = p.clone();
                        }
                    })
                    .or_insert(p);
            }
        }
    }

    // Preserve collection display ordering
    let mut ordered = Vec::new();
    for coord in &collection.products {
        if let Some(p) = cached_by_coord.get(&coord.trim().to_ascii_lowercase()) {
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
            vec![data.base_price.to_string(), data.currency.clone()],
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

/// Fetch all shipping options authored by a specific merchant (`kind 30406`).
pub async fn fetch_merchant_shipping_options(merchant_pubkey: &str) -> Result<Vec<ShippingOption>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pk = PublicKey::parse(merchant_pubkey)
        .map_err(|e| format!("Invalid merchant pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_SHIPPING))
        .author(pk)
        .limit(50);
    let now = now_secs();
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch shipping options: {e}"))?;

    let mut by_d: HashMap<String, ShippingOption> = HashMap::new();
    for ev in events {
        if !feeds::is_event_live_commerce(&ev, now) {
            continue;
        }
        if let Ok(opt) = parse_shipping(&ev) {
            cache_shipping(opt.clone());
            by_d.entry(opt.d_tag.clone())
                .and_modify(|prev| {
                    if opt.created_at > prev.created_at {
                        *prev = opt.clone();
                    }
                })
                .or_insert(opt);
        }
    }
    let mut list: Vec<ShippingOption> = by_d.into_values().collect();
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

/// Fetch public collections (`kind 30405`) for the Collections directory.
pub async fn fetch_all_collections(limit: usize) -> Result<Vec<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .limit(limit.clamp(20, 200));
    let now = now_secs();
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch collections: {e}"))?;
    let mut by_coord: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
        if !feeds::is_event_live_commerce(&ev, now) {
            continue;
        }
        if let Ok(col) = parse_collection(&ev) {
            by_coord
                .entry(col.coordinate.clone())
                .and_modify(|prev| {
                    if col.created_at > prev.created_at {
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

/// Fetch collections authored by a specific merchant (`kind 30405`).
pub async fn fetch_merchant_collections(merchant_pubkey: &str) -> Result<Vec<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pk = PublicKey::parse(merchant_pubkey)
        .map_err(|e| format!("Invalid merchant pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .author(pk)
        .limit(50);
    let now = now_secs();
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch merchant collections: {e}"))?;
    let mut by_d: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
        if !feeds::is_event_live_commerce(&ev, now) {
            continue;
        }
        if let Ok(col) = parse_collection(&ev) {
            by_d.entry(col.d_tag.clone())
                .and_modify(|prev| {
                    if col.created_at > prev.created_at {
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

/// Fetch all Kind-31555 reviews across a merchant's products.
pub async fn fetch_merchant_reviews(products: &[Product]) -> Vec<ProductReview> {
    if products.is_empty() {
        return Vec::new();
    }
    let coords: Vec<String> = products.iter().map(|p| p.coordinate.clone()).collect();
    let _ = feeds::fetch_reviews_batch(&coords).await;
    let mut all = Vec::new();
    for p in products {
        all.extend(get_product_reviews(&p.coordinate));
    }
    all.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    all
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
        if !row.sku.trim().is_empty() {
            child.specs.push(("sku".to_string(), row.sku.trim().to_string()));
        }
        if let Some(img) = row.image_override.filter(|s| !s.trim().is_empty()) {
            child.images.insert(0, img);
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
    removed_coords.insert(parent.coordinate.to_ascii_lowercase());
    evict_cached_product(&parent.naddr, &parent.coordinate);
    for v in variations {
        removed_coords.insert(v.coordinate.to_ascii_lowercase());
        evict_cached_product(&v.naddr, &v.coordinate);
    }
    MY_PRODUCTS
        .write()
        .retain(|p| !removed_coords.contains(&p.coordinate.to_ascii_lowercase()));
    Ok(())
}

/// Update a product by republishing with the same `d`-tag and immediately refreshing caches.
pub async fn update_product(d_tag: &str, data: ProductFormData) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    if data.title.trim().is_empty() {
        return Err("Title is required".to_string());
    }
    if data.price_amount <= 0.0 {
        return Err("Price must be greater than 0".to_string());
    }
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

/// Mark a product as sold (or active again when `sold == false`), preserving all fields
/// and refreshing caches immediately.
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
        product.stock.map(|s| s.saturating_sub(1))
    } else {
        product.stock.map(|s| s.max(1))
    };
    let data = ProductFormData {
        title: product.title.clone(),
        description: product
            .description
            .clone()
            .or_else(|| product.summary.clone())
            .unwrap_or_default(),
        price_amount: product.price.amount,
        price_currency: product.price.currency.clone(),
        images: product.images.iter().map(|i| i.url.clone()).collect(),
        categories: product.categories.clone(),
        is_digital: product.format.is_digital(),
        stock: next_stock,
        specs: product
            .specs
            .iter()
            .map(|s| (s.key.clone(), s.value.clone()))
            .collect(),
        shipping_options: product.shipping_options.clone(),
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
        download_url: product.download_url.clone(),
        license_key: product.license_key.clone(),
        content_hash: product.content_hash.clone(),
        file_size: product.file_size,
        file_type: product.file_type.clone(),
        content_warning: product.content_warning.clone(),
    };
    update_product(&product.d_tag, data).await?;
    Ok(())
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
        match s.to_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "ecash" | "cashu" => Some(Self::Ecash),
            "lud16" | "lightning" => Some(Self::Lud16),
            _ => None,
        }
    }
}

/// Resolve a merchant's payment preference from their cached kind-0 metadata.
#[allow(dead_code)]
pub fn resolve_merchant_payment(merchant_pubkey: &str) -> MerchantPaymentPreference {
    if let Some(profile) = crate::stores::profiles::get_cached_profile(merchant_pubkey) {
        if let Some(pref) = profile.payment_preference()
            && let Some(mode) = MerchantPaymentPreference::from_str(&pref)
        {
            return mode;
        }
        if profile
            .lud16
            .as_ref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            return MerchantPaymentPreference::Lud16;
        }
    }
    MerchantPaymentPreference::Manual
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::{parse_product, ProductFormat};

    #[test]
    fn test_build_product_tags_round_trip_physical() {
        let data = ProductFormData {
            title: "Test Widget".to_string(),
            description: "A widget".to_string(),
            price_amount: 50.0,
            price_currency: "USD".to_string(),
            images: vec!["https://example.com/widget.png".to_string()],
            categories: vec!["electronics".to_string(), "gadgets".to_string()],
            is_digital: false,
            stock: Some(7),
            specs: vec![("color".to_string(), "red".to_string())],
            shipping_options: vec!["30406:merchant:us-standard".to_string()],
            condition: Some("new".to_string()),
            published_at: Some(1_700_000_000),
            weight: Some((450.0, "g".to_string())),
            dimensions: Some(("20x10x5".to_string(), "cm".to_string())),
            visibility: ProductVisibility::PreOrder,
            ..Default::default()
        };
        let tags = build_product_tags(&data, "test-widget");
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description.clone())
            .tags(tags)
            .finalize(&keys)
            .expect("sign");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.title, "Test Widget");
        assert_eq!(product.format, ProductFormat::Physical);
        assert_eq!(product.stock, Some(7));
        assert_eq!(product.weight_grams(), Some(450));
        assert_eq!(product.dimensions_cm(), Some((20.0, 10.0, 5.0)));
        assert_eq!(
            product.listing_status(),
            crate::utils::nip99::ListingStatus::PreOrder
        );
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
            download_url: Some("https://example.com/book.pdf".to_string()),
            file_type: Some("application/pdf".to_string()),
            ..Default::default()
        };
        let tags = build_product_tags(&data, "ebook");
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "")
            .tags(tags)
            .finalize(&keys)
            .expect("sign");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.format, ProductFormat::Digital);
        assert!(product.shipping_options.is_empty());
        assert_eq!(
            product.download_url.as_deref(),
            Some("https://example.com/book.pdf")
        );
        assert_eq!(product.file_type.as_deref(), Some("application/pdf"));
    }
}
