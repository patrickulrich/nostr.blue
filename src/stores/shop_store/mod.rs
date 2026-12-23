//! Shop Store
//!
//! Handles NIP-99 Marketplace events - products, collections, orders, and cart management.
//!
//! Organized into submodules:
//! - `cart` - Shopping cart operations (add, remove, update, totals)
//! - `filters` - Product filtering, sorting, and Nostr filter builders
//! - `orders` - Order lifecycle, gift-wrap messaging, DB persistence
#![allow(unused_imports)]

use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
type Result<T> = std::result::Result<T, String>;
use crate::stores::shop_database::ShopDatabase;
use crate::stores::nostr_client;
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{
    parse_collection, parse_product, parse_review, parse_shipping, CartItem, OrderItem,
    OrderMessageType, OrderPaymentOption, OrderStatus, Product, ProductCollection, ProductFormat,
    ProductReview, ProductType, ProductVisibility, ShippingOption, ShippingService,
    ShippingStatus, ShopOrder, KIND_COLLECTION, KIND_ORDER_MESSAGE, KIND_PAYMENT_RECEIPT,
    KIND_PRODUCT, KIND_REVIEW, KIND_SHIPPING,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

mod cart;
mod events;
mod filters;
mod nip15;
mod orders;

pub use cart::*;
pub use events::*;
pub use filters::*;
pub use nip15::*;
pub use orders::*;

const PRODUCT_CACHE_SIZE: usize = 500;
const SHIPPING_CACHE_SIZE: usize = 100;
const PROCESSED_EVENTS_CACHE_SIZE: usize = 1000;

/// Product cache (keyed by naddr string)
pub static PRODUCTS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Product>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(PRODUCT_CACHE_SIZE).unwrap())));

/// Whether the shop store has been initialized
pub static SHOP_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Shipping options cache (keyed by naddr string)
pub static SHIPPING_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, ShippingOption>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(SHIPPING_CACHE_SIZE).unwrap()))
});

/// Reviews cache (keyed by product coordinate -> Vec<Review>)
pub static REVIEWS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, Vec<ProductReview>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Brainstorm-recommended trusted marketplace merchants (ranked order only,
/// never raw floating-point scores).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrustedMerchantsSnapshot {
    /// Ordered 64-char lowercase hex pubkeys in GrapeRank order.
    pub ordered_pubkeys: Vec<String>,
    /// Fast O(1) lookup from lowercase hex pubkey to 0-based rank position.
    pub rank_by_pubkey: HashMap<String, usize>,
    /// True when computed through the signed-in user's personalized POV.
    pub personalized: bool,
}

const TRUSTED_MERCHANTS_TTL: Duration = Duration::from_secs(15 * 60);

static TRUSTED_MERCHANTS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, (universal_time::Instant, TrustedMerchantsSnapshot)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Fetch Brainstorm-recommended trusted marketplace merchants (optionally scoped
/// to a search `topic` via `merchants-topic` / `merchants-topic-pov`).
///
/// Respects `enable_brainstorm_wot` and Tor/SOCKS5 `user_initiated` rules,
/// caches results for 15 minutes (cleared on logout), and prefetches seller
/// profiles in the background.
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

/// Shopping cart items (local, not persisted to Nostr)
pub static CART_ITEMS: GlobalSignal<Vec<CartItem>> = GlobalSignal::new(Vec::new);

/// Cart total in sats (computed from Bitcoin/fiat items)
pub static CART_TOTAL_SATS: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Cart total in Scruple grains (computed from XSL/grains items; never cross-converted with sats)
pub static CART_TOTAL_GRAINS: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Orders where current user is the buyer
pub static BUYER_ORDERS: GlobalSignal<Vec<ShopOrder>> = GlobalSignal::new(Vec::new);

/// Orders where current user is the merchant/seller
pub static SELLER_ORDERS: GlobalSignal<Vec<ShopOrder>> = GlobalSignal::new(Vec::new);

/// IndexedDB database handle for order persistence
pub static SHOP_DB: GlobalSignal<Option<Arc<ShopDatabase>>> = GlobalSignal::new(|| None);

/// Processed gift wrap event IDs to prevent duplicate order message processing
/// This prevents the same order update from being applied multiple times
/// Uses LRU cache to prevent unbounded memory growth
pub static PROCESSED_ORDER_EVENTS: std::sync::LazyLock<std::sync::Mutex<LruCache<String, ()>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(PROCESSED_EVENTS_CACHE_SIZE).unwrap(),
        ))
    });

/// Flag to track if orders have been loaded from DB for this session
/// Prevents skipping reload when BUYER_ORDERS/SELLER_ORDERS happen to be empty
static ORDERS_LOADED_FROM_DB: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Current user's products (for merchant dashboard)
pub static MY_PRODUCTS: GlobalSignal<Vec<Product>> = GlobalSignal::new(Vec::new);

/// Loading state for my products
pub static LOADING_MY_PRODUCTS: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Current user's collections (Kind 30405)
pub static MY_COLLECTIONS: GlobalSignal<Vec<ProductCollection>> = GlobalSignal::new(Vec::new);

/// Loading state for collections
pub static LOADING_MY_COLLECTIONS: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Slide-over CartSheet open state (accessible across all `/marketplace/*` pages)
pub static CART_DRAWER_OPEN: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Current user's shipping options (Kind 30406)
pub static MY_SHIPPING_OPTIONS: GlobalSignal<Vec<ShippingOption>> = GlobalSignal::new(Vec::new);

/// Loading state for user's shipping options
pub static LOADING_MY_SHIPPING: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Discovered Event Market bundles (Kind 30409 + NIP-52)
pub static EVENT_MARKETS: GlobalSignal<Vec<EventMarketBundle>> = GlobalSignal::new(Vec::new);

/// Loading state for Event Markets timeline
pub static LOADING_EVENT_MARKETS: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Public product collections index (Kind 30405)
pub static ALL_COLLECTIONS: GlobalSignal<Vec<ProductCollection>> = GlobalSignal::new(Vec::new);

/// Get a product from cache by naddr
pub fn get_cached_product(naddr: &str) -> Option<Product> {
    PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(naddr).cloned()
}

/// Cache a product
pub fn cache_product(product: Product) {
    let mut cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    // Addressable event (kind 30402): newest `created_at` wins (replaceable semantics).
    // Guards against a stale DB-cached copy winning over a fresher relay copy.
    if let Some(existing) = cache.peek(&product.naddr)
        && product.created_at <= existing.created_at {
            return;
        }
    cache.put(product.naddr.clone(), product);
}

/// Parse and cache products from events
pub fn cache_product_events(events: &[NostrEvent]) {
    let mut cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for event in events {
        if let Ok(product) = parse_product(event) {
            if let Some(existing) = cache.peek(&product.naddr)
                && product.created_at <= existing.created_at {
                    continue;
                }
            cache.put(product.naddr.clone(), product);
        }
    }
}

/// Get a shipping option from cache by naddr
pub fn get_cached_shipping(naddr: &str) -> Option<ShippingOption> {
    SHIPPING_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(naddr)
        .cloned()
}

/// Cache a shipping option
pub fn cache_shipping(shipping: ShippingOption) {
    SHIPPING_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(shipping.naddr.clone(), shipping);
}

/// Fetch shipping options by coordinates (e.g., "30406:pubkey:d-tag")
/// Returns parsed ShippingOption objects with display methods available
pub async fn fetch_shipping_options(coordinates: &[String]) -> Result<Vec<ShippingOption>> {
    if coordinates.is_empty() {
        return Ok(vec![]);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut shipping_options = Vec::new();
    for coord in coordinates {
        let parts: Vec<&str> = coord.split(':').collect();
        if parts.len() >= 3 && parts[0] == "30406"
            && let Ok(pubkey) = PublicKey::from_hex(parts[1]) {
                let d_tag = parts[2..].join(":");
                let filter = Filter::new()
                    .kind(Kind::Custom(KIND_SHIPPING))
                    .author(pubkey)
                    .identifier(&d_tag)
                    .limit(1);
                if let Ok(events) = nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Auto(vec![filter]),
                    nostr_client::FetchProfile::Ui,
                )
                .await
                {
                    for event in events.iter() {
                        if let Ok(shipping) = parse_shipping(event) {
                            cache_shipping(shipping.clone());
                            shipping_options.push(shipping);
                        }
                    }
                }
            }
    }
    Ok(shipping_options)
}

/// Get reviews for a product by coordinate
pub fn get_product_reviews(product_coordinate: &str) -> Vec<ProductReview> {
    REVIEWS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(product_coordinate)
        .cloned()
        .unwrap_or_default()
}

/// Cache a review
pub fn cache_review(review: ProductReview) {
    let mut cache = REVIEWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let reviews = cache.entry(review.product_coordinate.clone()).or_default();
    if !reviews.iter().any(|r| r.event_id == review.event_id) {
        reviews.push(review);
        reviews.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    }
}

/// Parse and cache reviews from events
pub fn cache_review_events(events: &[NostrEvent]) {
    for event in events {
        if let Ok(review) = parse_review(event) {
            cache_review(review);
        }
    }
}

/// Calculate average rating for a product
pub fn get_product_average_rating(product_coordinate: &str) -> Option<f64> {
    let reviews = get_product_reviews(product_coordinate);
    if reviews.is_empty() {
        return None;
    }
    let total: f64 = reviews.iter().map(|r| r.total_score()).sum();
    Some(total / reviews.len() as f64)
}

/// Explicit per-REQ limit for the browse pull (600 items per relay). Relays
/// truncate unlimited REQs at their own — smaller — internal caps: some relays
/// serve 100 events for an unlimited REQ vs 500+ with an explicit limit.
const BROWSE_PULL_LIMIT: usize = 600;

/// Shared filter for the marketplace browse pipeline (DB cache query, pool
/// pull, commerce pull) so every phase sees the same data shape.
fn browse_filter() -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .limit(BROWSE_PULL_LIMIT)
}

/// Fetch ALL marketplace products for the browse page: DB-first (the accumulating SDK
/// cache) merged with fresh relay pulls, deduped by coordinate (newest
/// `created_at` wins).
///
/// Two concurrent fresh pulls (see `stores/relay/specialty` marketplace
/// relays): the READ pool via `Auto` (quorum-EOSE with the Backfill
/// min-collect floor) and the commerce relays via `Targeted` (GOSSIP-only
/// pool members; manual targets bypass capability checks and gossip, and the
/// per-relay ExitOnOSE path is partial-safe). Union measured at ~1,431
/// unique products vs ~843 from the generic pool alone.
///
/// Anonymous-safe: `wait_for_user_relays` is a no-op when no signer is
/// attached, so logged-out users browse on the default pool immediately.
pub async fn fetch_all_products() -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::relay::wait_for_user_relays(Duration::from_secs(5), "shop::fetch_all_products")
        .await;
    let filter = browse_filter();
    // 1. DB-first: the accumulated cache, painted instantly and grown by prior visits.
    let mut merged: HashMap<String, Product> = match client.database().query(filter.clone()).await {
        Ok(db_events) => db_events
            .iter()
            .filter_map(|e| parse_product(e).ok())
            .map(|p| (p.naddr.clone(), p))
            .collect(),
        Err(e) => {
            log::warn!("Shop DB query failed, starting from empty cache: {}", e);
            HashMap::new()
        }
    };
    // 2. Fresh relay pulls, concurrent: READ pool (quorum + floor) and the
    //    commerce relays (targeted). Both bounded by the Backfill profile
    //    timeout; partial results are fine because the DB already holds
    //    previously-fetched listings.
    crate::stores::relay::connection::ensure_relays_ready(&client).await;
    let marketplace_urls =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let commerce_target: Option<nostr_client::FetchTarget> = {
        let targets: Vec<_> = marketplace_urls
            .iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        if targets.is_empty() {
            None
        } else {
            Some(nostr_client::FetchTarget::Targeted(targets))
        }
    };
    let (pool_result, commerce_result) = futures::join!(
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![filter]),
            nostr_client::FetchProfile::Backfill,
        ),
        async {
            match commerce_target {
                Some(target) => {
                    nostr_client::fetch_with_client(
                        &client,
                        target,
                        nostr_client::FetchProfile::Backfill,
                    )
                    .await
                }
                None => Ok(Vec::new()),
            }
        },
    );
    let mut fresh_count = 0usize;
    for result in [pool_result, commerce_result] {
        match result {
            Ok(events) => {
                fresh_count += events.len();
                let events: Vec<NostrEvent> = events.into_iter().collect();
                cache_product_events(&events); // newest-wins into PRODUCTS_CACHE
                for event in &events {
                    if let Ok(product) = parse_product(event) {
                        merged
                            .entry(product.naddr.clone())
                            .and_modify(|existing| {
                                if product.created_at > existing.created_at {
                                    *existing = product.clone();
                                }
                            })
                            .or_insert(product);
                    }
                }
            }
            Err(e) => log::warn!("Shop browse relay pull failed (using cache): {}", e),
        }
    }
    log::info!("Shop browse: {} fresh relay events", fresh_count);
    // 3. Return merged set, newest first.
    let mut all: Vec<Product> = merged.into_values().collect();
    all.sort_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Query ONLY the local SDK database for cached product events (no relay
/// traffic). Phase 1 of the stale-while-revalidate browse flow in
/// `routes/shop/home.rs`: paints the accumulated cache instantly while
/// [`fetch_all_products`] refreshes from relays. Mirrors the DB half of
/// `fetch_all_products` so both phases see the same data.
pub async fn query_products_db_cache() -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let cached: HashMap<String, Product> = match client.database().query(browse_filter()).await {
        Ok(db_events) => db_events
            .iter()
            .filter_map(|e| parse_product(e).ok())
            .map(|p| (p.naddr.clone(), p))
            .collect(),
        Err(e) => {
            log::warn!("Shop DB cache query failed: {}", e);
            HashMap::new()
        }
    };
    let mut all: Vec<Product> = cached.into_values().collect();
    all.sort_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Fetch products by merchant
pub async fn fetch_products_by_merchant(pubkey: &str, limit: usize) -> Result<Vec<Product>> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = products_filter_by_author(pk, limit);
    // Outbox routing: gossip-route to each merchant's NIP-65 write relays so a merchant
    // whose products live only on their own relays is reachable. (waits for user relays)
    let events =
        crate::stores::nostr_client::fetch_events_aggregated_outbox(filter, Duration::from_secs(10))
            .await?;
    cache_product_events(&events);
    let products: Vec<Product> = events
        .iter()
        .filter_map(|e| parse_product(e).ok())
        .collect();
    Ok(products)
}

/// Fetch a specific product by naddr
pub async fn fetch_product_by_naddr(naddr: &str) -> Result<Option<Product>> {
    if let Some(cached) = get_cached_product(naddr) {
        return Ok(Some(cached));
    }
    let nip19 = Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    let coordinate = nip19.coordinate;
    let pk = coordinate.public_key;
    let identifier = coordinate.identifier.clone();
    let filter = product_filter_by_coordinate(pk, &identifier);
    // Outbox routing to the author's write relays (waits for user relays).
    let events =
        crate::stores::nostr_client::fetch_events_aggregated_outbox(filter, Duration::from_secs(10))
            .await?;
    if let Some(event) = events.first()
        && let Ok(product) = parse_product(event) {
            cache_product(product.clone());
            return Ok(Some(product));
        }
    Ok(None)
}

/// Fetch my products (for merchant dashboard)
pub async fn fetch_my_products() -> Result<Vec<Product>> {
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    *LOADING_MY_PRODUCTS.write() = true;
    let result = fetch_products_by_merchant(&pubkey, 100).await;
    *LOADING_MY_PRODUCTS.write() = false;
    match result {
        Ok(products) => {
            *MY_PRODUCTS.write() = products.clone();
            Ok(products)
        }
        Err(e) => Err(e),
    }
}

/// Fetch reviews for a product (limit defaults to 50)
pub async fn fetch_product_reviews(product_coordinate: &str) -> Result<Vec<ProductReview>> {
    crate::stores::relay::wait_for_user_relays(Duration::from_secs(5), "shop::fetch_product_reviews")
        .await;
    let filter = reviews_filter_for_product(product_coordinate, 50);
    let events =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
            .await?;
    cache_review_events(&events);
    Ok(get_product_reviews(product_coordinate))
}

/// Clear all shop caches (e.g., on logout)
pub fn clear_caches() {
    PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
    CART_ITEMS.write().clear();
    BUYER_ORDERS.write().clear();
    SELLER_ORDERS.write().clear();
    MY_PRODUCTS.write().clear();
    MY_COLLECTIONS.write().clear();
    MY_SHIPPING_OPTIONS.write().clear();
    EVENT_MARKETS.write().clear();
    ALL_COLLECTIONS.write().clear();
    *CART_DRAWER_OPEN.write() = false;
    HANDLER_RECS_PUBLISHED.store(false, AtomicOrdering::SeqCst);
    *CART_TOTAL_SATS.write() = 0;
    *CART_TOTAL_GRAINS.write() = 0;
    *SHOP_INITIALIZED.write() = false;
    crate::stores::shop_database::clear_persisted_cart();
}

/// Shop statistics
#[allow(dead_code)]
pub struct ShopStats {
    pub total_products: usize,
    pub digital_products: usize,
    pub physical_products: usize,
    pub categories: Vec<String>,
    pub merchants: usize,
}

/// Calculate statistics from cached products
#[allow(dead_code)]
pub fn get_shop_stats() -> ShopStats {
    let cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut digital_count = 0;
    let mut physical_count = 0;
    let mut categories = HashSet::new();
    let mut merchants = HashSet::new();
    for (_, product) in cache.iter() {
        match product.format {
            ProductFormat::Digital => digital_count += 1,
            ProductFormat::Physical => physical_count += 1,
        }
        for cat in &product.categories {
            categories.insert(cat.clone());
        }
        merchants.insert(product.pubkey.clone());
    }
    ShopStats {
        total_products: cache.len(),
        digital_products: digital_count,
        physical_products: physical_count,
        categories: categories.into_iter().collect(),
        merchants: merchants.len(),
    }
}

/// Form data for creating a new product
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
    /// Shipping option references (spec `shipping_option` coordinates, e.g. "30406:<pubkey>:<d>").
    pub shipping_options: Vec<String>,
    /// Product condition: new, like_new, used, fair, refurbished
    pub condition: Option<String>,
    /// Original publish timestamp to preserve across edits (NIP-99 `published_at`).
    /// `None` on create → the builder stamps it with the current time.
    pub published_at: Option<u64>,
    /// Listing status (NIP-99 base spec): "active" or "sold". `None` = no tag emitted.
    pub status: Option<String>,
    /// Human-readable location (optional, market-spec `location` tag).
    pub location: Option<String>,
    /// Geohash for precise location (optional, market-spec `g` tag).
    pub geohash: Option<String>,
    /// Optional short summary distinct from the long `content` description (market-spec).
    /// When `None`, the summary tag mirrors the description (legacy behavior).
    pub summary_override: Option<String>,
    /// Product classification (market-spec `type` tag). Defaults to Simple.
    pub product_type: ProductType,
    /// Parent product coordinate for variations (market-spec `a` -> "30402:...").
    pub parent_product: Option<String>,
}

/// Build the tag set for a kind-30402 product event from form data.
///
/// Centralized so `publish_product` and `update_product` emit identical tags and
/// cannot drift from each other (or from `parse_product`). Emits the market-spec
/// `type`/`shipping_option`/`published_at` tags.
fn build_product_tags(data: &ProductFormData, d_tag: &str) -> Vec<Tag> {
    let format = if data.is_digital {
        ProductFormat::Digital
    } else {
        ProductFormat::Physical
    };
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![data.title.clone()]),
        // NIP-31 alt: human-readable description for clients that don't know kind 30402.
        Tag::custom("alt",
            vec![format!("Product listing: {}", data.title)],
        ),
        Tag::custom("price",
            vec![data.price_amount.to_string(), data.price_currency.clone()],
        ),
        // market-spec product classification: ["type", "<simple|variable|variation>", "<digital|physical>"]
        Tag::custom("type",
            vec![
                data.product_type.as_str().to_string(),
                format.as_str().to_string(),
            ],
        ),
        // NIP-99 `published_at` (base spec). Preserve original on edit, else stamp now.
        Tag::custom("published_at",
            vec![data
                .published_at
                .unwrap_or_else(crate::platform::timestamp::now_secs)
                .to_string()],
        ),
    ];
    // Summary: a distinct short summary if provided, else mirror the description (legacy).
    let summary_text = data
        .summary_override
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| data.description.clone());
    if !summary_text.is_empty() {
        tags.push(Tag::custom("summary",
            vec![summary_text],
        ));
    }
    // Variation -> parent product reference (market-spec `a` tag, kind 30402).
    if data.product_type == ProductType::Variation
        && let Some(parent) = &data.parent_product
            && !parent.is_empty() {
                tags.push(Tag::custom("a", vec![parent.clone()]));
            }
    for img_url in &data.images {
        if !img_url.is_empty() {
            tags.push(Tag::custom("image",
                vec![img_url.clone()],
            ));
        }
    }
    for cat in &data.categories {
        if !cat.is_empty() {
            tags.push(Tag::hashtag(cat));
        }
    }
    if let Some(stock) = data.stock {
        tags.push(Tag::custom("stock",
            vec![stock.to_string()],
        ));
    }
    for (key, value) in &data.specs {
        tags.push(Tag::custom("spec",
            vec![key.clone(), value.clone()],
        ));
    }
    // Physical products reference shipping options by coordinate (market-spec `shipping_option`).
    if !data.is_digital {
        for opt in &data.shipping_options {
            if !opt.is_empty() {
                tags.push(Tag::custom("shipping_option",
                    vec![opt.clone()],
                ));
            }
        }
    }
    if let Some(ref condition) = data.condition
        && !condition.is_empty() {
            tags.push(Tag::custom("condition",
                vec![condition.clone()],
            ));
        }
    if let Some(ref status) = data.status
        && !status.is_empty() {
            // NIP-99 base spec: ["status", "active"|"sold"]
            tags.push(Tag::custom("status",
                vec![status.clone()],
            ));
        }
    if let Some(ref location) = data.location
        && !location.is_empty() {
            tags.push(Tag::custom("location",
                vec![location.clone()],
            ));
        }
    if let Some(ref geohash) = data.geohash
        && !geohash.is_empty() {
            tags.push(Tag::custom("g", vec![geohash.clone()]));
        }
    tags
}

/// Publish a new product (Kind 30402)
pub async fn publish_product(data: ProductFormData) -> Result<String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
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
    let content = data.description.clone();
    let event_builder = EventBuilder::new(Kind::Custom(KIND_PRODUCT), content).tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        event_builder,
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    // Advertise nostr.blue as a marketplace handler (NIP-89) on first listing.
    spawn(async {
        let _ = publish_marketplace_handler_recs_if_needed().await;
    });
    spawn(async {
        if let Err(e) = fetch_my_products().await {
            log::error!("Failed to refresh my products: {}", e);
        }
    });
    Ok(d_tag)
}

/// Publish a product review (Kind 31555)
pub async fn publish_review(
    product_coordinate: &str,
    overall_rating: f64,
    content: String,
    value_rating: Option<f64>,
    quality_rating: Option<f64>,
    delivery_rating: Option<f64>,
    communication_rating: Option<f64>,
) -> Result<String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    // market-spec: the review `d` MUST be the product reference "a:30402:<pubkey>:<d>".
    // `reviews_filter_for_product` matches this d-tag, so this makes our own reviews findable.
    let d_tag = format!("a:{}", product_coordinate);
    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("a", vec![product_coordinate.to_string()]),
        Tag::custom("alt",
            vec!["Product review".to_string()],
        ),
        Tag::custom("rating",
            vec![format!("{:.1}", overall_rating), "thumb".to_string()],
        ),
    ];
    if let Some(v) = value_rating {
        tags.push(Tag::custom("rating",
            vec![format!("{:.1}", v), "value".to_string()],
        ));
    }
    if let Some(q) = quality_rating {
        tags.push(Tag::custom("rating",
            vec![format!("{:.1}", q), "quality".to_string()],
        ));
    }
    if let Some(d) = delivery_rating {
        tags.push(Tag::custom("rating",
            vec![format!("{:.1}", d), "delivery".to_string()],
        ));
    }
    if let Some(c) = communication_rating {
        tags.push(Tag::custom("rating",
            vec![format!("{:.1}", c), "communication".to_string()],
        ));
    }
    let event_builder = EventBuilder::new(Kind::Custom(KIND_REVIEW), content).tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        event_builder,
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    Ok(d_tag)
}

/// Fetch a collection by naddr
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
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch collection: {}", e))?;
    if let Some(event) = events.first() {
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

/// Fetch products in a collection
pub async fn fetch_collection_products(collection: &ProductCollection) -> Result<Vec<Product>> {
    let mut products = Vec::new();
    for coord in &collection.products {
        let parts: Vec<&str> = coord.splitn(3, ':').collect();
        if parts.len() >= 3 {
            let pubkey = PublicKey::parse(parts[1]).ok();
            let d_tag = parts[2];
            if let Some(pk) = pubkey {
                let filter = Filter::new()
                    .kind(Kind::Custom(KIND_PRODUCT))
                    .author(pk)
                    .identifier(d_tag)
                    .limit(1);
                if let Ok(events) =
                    nostr_client::fetch_events_aggregated(filter, Duration::from_secs(5)).await
                    && let Some(event) = events.first()
                        && let Ok(product) = parse_product(event) {
                            products.push(product);
                        }
            }
        }
    }
    Ok(products)
}

/// Data for creating/updating a collection
#[derive(Clone, Debug)]
pub struct CollectionFormData {
    pub title: String,
    pub description: String,
    pub image: Option<String>,
    pub products: Vec<String>,
    pub shipping_options: Vec<String>,
}

/// Data for creating/updating a shipping option (Kind 30406).
#[derive(Clone, Debug, Default)]
pub struct ShippingOptionFormData {
    pub title: String,
    /// `None` on create → a new d-tag is generated.
    pub d_tag: Option<String>,
    pub base_price: f64,
    pub currency: String,
    /// ISO 3166-1 alpha-2 country codes.
    pub countries: Vec<String>,
    /// Service type: "standard" | "express" | "overnight" | "pickup".
    pub service: String,
    pub carrier: Option<String>,
    /// ISO 3166-2 region codes.
    pub regions: Vec<String>,
    pub duration_min: Option<u32>,
    pub duration_max: Option<u32>,
    /// ISO 8601 duration unit: "H" | "D" | "W".
    pub duration_unit: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub description: String,
}

/// Create or update a shipping option (Kind 30406) per the market-spec.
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
        Tag::custom("alt",
            vec![format!("Shipping option: {}", data.title)],
        ),
        Tag::custom("price",
            vec![data.base_price.to_string(), data.currency.clone()],
        ),
        Tag::custom("country", data.countries.clone()),
        Tag::custom("service", vec![data.service.clone()]),
    ];
    if let Some(carrier) = &data.carrier
        && !carrier.is_empty() {
            tags.push(Tag::custom("carrier",
                vec![carrier.clone()],
            ));
        }
    if !data.regions.is_empty() {
        tags.push(Tag::custom("region", data.regions.clone()));
    }
    if let (Some(min), Some(max), Some(unit)) =
        (data.duration_min, data.duration_max, &data.duration_unit)
    {
        tags.push(Tag::custom("duration",
            vec![min.to_string(), max.to_string(), unit.clone()],
        ));
    }
    if let Some(loc) = &data.location
        && !loc.is_empty() {
            tags.push(Tag::custom("location", vec![loc.clone()]));
        }
    if let Some(g) = &data.geohash
        && !g.is_empty() {
            tags.push(Tag::custom("g", vec![g.clone()]));
        }
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_SHIPPING), data.description.clone()).tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign shipping option: {}", e))?;
    spawn(async {
        let _ = fetch_my_shipping_options().await;
    });
    Ok(d_tag)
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
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch shipping options: {e}"))?;

    let mut by_d: HashMap<String, ShippingOption> = HashMap::new();
    for ev in events {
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
    list.sort_by_key(|o| std::cmp::Reverse(o.created_at));
    Ok(list)
}

/// Fetch the signed-in merchant's shipping options (`kind 30406`).
pub async fn fetch_my_shipping_options() -> Result<Vec<ShippingOption>> {
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    *LOADING_MY_SHIPPING.write() = true;
    let res = fetch_merchant_shipping_options(&pubkey).await;
    *LOADING_MY_SHIPPING.write() = false;
    if let Ok(ref list) = res {
        *MY_SHIPPING_OPTIONS.write() = list.clone();
    }
    res
}

/// Delete a shipping option (`kind 30406`) via NIP-09 deletion.
pub async fn delete_shipping_option(d_tag: &str) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let coordinate = format!("{KIND_SHIPPING}:{pubkey}:{d_tag}");
    let tags = vec![
        Tag::custom("a", vec![coordinate]),
        Tag::custom("k", vec![KIND_SHIPPING.to_string()]),
    ];
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::EventDeletion, "Shipping option deleted").tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to delete shipping option: {e}"))?;
    MY_SHIPPING_OPTIONS.write().retain(|s| s.d_tag != d_tag);
    Ok(())
}

/// Fetch public collections (`kind 30405`) for the Collections directory.
pub async fn fetch_all_collections(limit: usize) -> Result<Vec<ProductCollection>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .limit(limit.clamp(20, 200));
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch collections: {e}"))?;
    let mut by_coord: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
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
    cols.sort_by_key(|c| std::cmp::Reverse(c.created_at));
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
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch merchant collections: {e}"))?;
    let mut by_d: HashMap<String, ProductCollection> = HashMap::new();
    for ev in events {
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
    list.sort_by_key(|c| std::cmp::Reverse(c.created_at));
    Ok(list)
}

/// Fetch all Kind-31555 reviews across a merchant's products.
pub async fn fetch_merchant_reviews(products: &[Product]) -> Vec<ProductReview> {
    if products.is_empty() {
        return Vec::new();
    }
    let Ok(client) = nostr_client::get_client().ok_or("Client not initialized") else {
        return Vec::new();
    };
    let d_values: Vec<String> = products
        .iter()
        .take(40)
        .map(|p| format!("a:{}", p.coordinate))
        .collect();
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_REVIEW))
        .custom_tags(SingleLetterTag::from_char('d').unwrap(), d_values)
        .limit(150);
    if let Ok(events) = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    {
        let ev_vec: Vec<NostrEvent> = events.into_iter().collect();
        cache_review_events(&ev_vec);
    }
    let mut all = Vec::new();
    for p in products {
        all.extend(get_product_reviews(&p.coordinate));
    }
    all.sort_by_key(|r| std::cmp::Reverse(r.created_at));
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
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_PRODUCT), parent_data.description.clone())
            .tags(parent_tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish parent product: {e}"))?;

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
        crate::stores::publish_queue::enqueue_builder(
            EventBuilder::new(Kind::Custom(KIND_PRODUCT), child.description.clone())
                .tags(child_tags),
            crate::stores::publish_queue::types::QueueEventType::Shop,
        )
        .await
        .map_err(|e| format!("Failed to publish variation {}: {e}", idx + 1))?;
    }

    spawn(async {
        let _ = publish_marketplace_handler_recs_if_needed().await;
        let _ = fetch_my_products().await;
    });
    Ok(parent_d_tag)
}

/// Fetch current user's collections
pub async fn fetch_my_collections() -> Result<Vec<ProductCollection>> {
    let pubkey =
        nostr_client::get_cached_pubkey().map_err(|e| format!("Not authenticated: {}", e))?;
    *LOADING_MY_COLLECTIONS.write() = true;
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_COLLECTION))
        .author(pubkey)
        .limit(100);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
        .await
        .map_err(|e| format!("Failed to fetch collections: {}", e))?;
    let mut collections = Vec::new();
    for event in events.into_iter() {
        if let Ok(collection) = parse_collection(&event) {
            collections.push(collection);
        }
    }
    collections.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    *MY_COLLECTIONS.write() = collections.clone();
    *LOADING_MY_COLLECTIONS.write() = false;
    Ok(collections)
}

/// Create or update a collection (Kind 30405)
pub async fn publish_collection(
    data: CollectionFormData,
    existing_d_tag: Option<String>,
) -> Result<String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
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
        Tag::custom("alt",
            vec![format!("Product collection: {}", data.title)],
        ),
    ];
    if !data.description.trim().is_empty() {
        tags.push(Tag::custom("summary",
            vec![data.description.clone()],
        ));
    }
    if let Some(ref img) = data.image
        && !img.trim().is_empty() {
            tags.push(Tag::custom("image", vec![img.clone()]));
        }
    for coord in &data.products {
        tags.push(Tag::custom("a", vec![coord.clone()]));
    }
    for shipping in &data.shipping_options {
        tags.push(Tag::custom("shipping_option",
            vec![shipping.clone()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_COLLECTION), &data.description).tags(tags);
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let _ = fetch_my_collections().await;
    Ok(d_tag)
}

/// Delete a collection
pub async fn delete_collection(d_tag: &str) -> Result<()> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let collection = MY_COLLECTIONS
        .read()
        .iter()
        .find(|c| c.d_tag == d_tag)
        .cloned()
        .ok_or("Collection not found")?;
    let event_id =
        EventId::parse(&collection.event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    use nostr::nips::nip09::EventDeletionRequest;
    let deletion_request = EventDeletionRequest::new().id(event_id);
    let delete_builder = {
        use nostr::event::IntoEventBuilder;
        deletion_request.into_event_builder()
    };
    crate::stores::publish_queue::enqueue_builder(
        delete_builder,
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    MY_COLLECTIONS.write().retain(|c| c.d_tag != d_tag);
    Ok(())
}

/// Search products by query using NIP-50, with fallback to local filtering
pub async fn search_products(query: &str, limit: usize) -> Result<Vec<Product>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let search_filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .search(query)
        .limit(limit);
    // NIP-50 search requires dedicated search relays (kind 10007); the default READ pool
    // does not serve `search` filters. Target the configured SEARCH relays explicitly.
    let search_relays: Vec<String> = {
        let configured = crate::stores::relay::SEARCH_RELAYS.read().clone();
        if configured.is_empty() {
            crate::stores::relay::nip65::DEFAULT_SEARCH_RELAYS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            configured
        }
    };
    let search_events: Option<Vec<Product>> = if !search_relays.is_empty() {
        let targets: Vec<_> = search_relays
            .iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
            .map(|u| (u, vec![search_filter.clone()]))
            .collect();
        match nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Search,
        )
        .await
        {
            Ok(events) if !events.is_empty() => {
                log::debug!(
                    "NIP-50 search returned {} products for '{}'",
                    events.len(),
                    query
                );
                Some(
                    events
                        .iter()
                        .filter_map(|e| parse_product(e).ok())
                        .filter(|p| p.is_visible())
                        .collect(),
                )
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(products) = search_events {
        return Ok(products);
    }
    log::debug!(
        "NIP-50 search returned no results, falling back to local filter for '{}'",
        query
    );
    // Full merged set (DB ∪ pool ∪ commerce relays) — the old
    // `fetch_products(200)` aggregated path returned stale DB-only results
    // and fire-and-forget the network half (see `fetch_all_products` docs),
    // which made local-filter search permanently stale.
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

/// Delete a product by publishing a deletion event (Kind 5)
pub async fn delete_product(product_naddr: &str, d_tag: &str) -> Result<()> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let _signer = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    let coordinate = format!("{}:{}:{}", KIND_PRODUCT, pubkey.to_hex(), d_tag);
    // NIP-09: include both the addressable `a` coordinate and a `k` tag so relays/clients
    // know which kind is being deleted.
    let tags = vec![
        Tag::custom("a", vec![coordinate]),
        Tag::custom("k", vec![KIND_PRODUCT.to_string()]),
    ];
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::EventDeletion, "Product deleted").tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign deletion event: {}", e))?;
    MY_PRODUCTS.write().retain(|p| p.naddr != product_naddr);
    PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).pop(&product_naddr.to_string());
    Ok(())
}

/// Update a product by republishing with the same d-tag
pub async fn update_product(d_tag: &str, data: ProductFormData) -> Result<String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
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
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description.clone()).tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to sign product event: {}", e))?;
    Ok(d_tag.to_string())
}

/// Mark a product as sold (NIP-99 `status: "sold"`) and decrement its stock by one.
///
/// Re-publishes the listing with the same `d` tag via the publish queue, preserving all
/// other fields and the original `published_at`. Safe to call from a component; the
/// publish queue itself is durable.
pub async fn mark_product_sold(product: Product) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let decremented_stock = product.stock.map(|s| s.saturating_sub(1));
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
        stock: decremented_stock,
        specs: product
            .specs
            .iter()
            .map(|s| (s.key.clone(), s.value.clone()))
            .collect(),
        shipping_options: product.shipping_options.clone(),
        condition: product.condition.clone(),
        published_at: product.published_at.or(Some(product.created_at)),
        status: Some("sold".to_string()),
        location: product.location.clone(),
        geohash: product.geohash.clone(),
        summary_override: None,
        product_type: product.product_type,
        parent_product: product.parent_product.clone(),
    };
    update_product(&product.d_tag, data).await?;
    Ok(())
}

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use crate::platform::timestamp::now_secs;
static HANDLER_RECS_PUBLISHED: AtomicBool = AtomicBool::new(false);
const MARKETPLACE_HANDLER_DTAG: &str = "nostr-blue-marketplace";
const MARKETPLACE_WEB_BASE: &str = "https://nostr.blue";

/// Publish NIP-89 handler recommendations (kinds 31990 + 31989) advertising nostr.blue as
/// a marketplace client for kinds 30402/30405/30406, so other clients can discover and
/// route to it. Runs at most once per session (these are replaceable/addressable events,
/// so re-publishing is harmless but wasteful). No-op without a signer.
pub async fn publish_marketplace_handler_recs_if_needed() -> Result<()> {
    if HANDLER_RECS_PUBLISHED.load(AtomicOrdering::SeqCst) {
        return Ok(());
    }
    if !*nostr_client::HAS_SIGNER.read() {
        return Ok(());
    }
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    // Kind 31990: the handler description (addressable).
    let handler_tags = vec![
        Tag::identifier(MARKETPLACE_HANDLER_DTAG),
        Tag::custom("name",
            vec!["nostr.blue Marketplace".to_string()],
        ),
        Tag::custom("alt", vec!["Marketplace handler".to_string()]),
        Tag::custom("k", vec![KIND_PRODUCT.to_string()]),
        Tag::custom("k", vec![KIND_COLLECTION.to_string()]),
        Tag::custom("k", vec![KIND_SHIPPING.to_string()]),
        Tag::custom("web",
            vec![
                format!("{}/marketplace/{{npub}}", MARKETPLACE_WEB_BASE),
                "npub".to_string(),
            ],
        ),
        Tag::custom("web",
            vec![
                format!("{}/marketplace/product/{{naddr}}", MARKETPLACE_WEB_BASE),
                "naddr".to_string(),
            ],
        ),
    ];
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(31990), "").tags(handler_tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await?;
    // Kind 31989: the recommendation pointing to our handler (replaceable, d = handled kind).
    let handler_coord = format!(
        "31990:{}:{}",
        pubkey.to_hex(),
        MARKETPLACE_HANDLER_DTAG
    );
    let rec_tags = vec![
        Tag::identifier(KIND_PRODUCT.to_string()),
        Tag::custom("a", vec![handler_coord]),
    ];
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(31989), "").tags(rec_tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await?;
    HANDLER_RECS_PUBLISHED.store(true, AtomicOrdering::SeqCst);
    log::info!("Published NIP-89 marketplace handler recommendations");
    Ok(())
}

/// How a merchant prefers to be paid (market-spec `payment_preference` from kind 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MerchantPaymentPreference {
    /// Merchant handles payment requests manually (default).
    Manual,
    /// Merchant accepts Cashu ecash (ideally with a kind 10019 mint).
    Ecash,
    /// Merchant accepts Lightning via their kind-0 `lud16`.
    Lud16,
}

impl MerchantPaymentPreference {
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
///
/// Uses the explicit `payment_preference` field when set, else infers `lud16` when a
/// Lightning address is present, else falls back to `manual` (the spec default).
pub fn resolve_merchant_payment(merchant_pubkey: &str) -> MerchantPaymentPreference {
    if let Some(profile) = crate::stores::profiles::get_cached_profile(merchant_pubkey) {
        if let Some(pref) = profile.payment_preference()
            && let Some(mode) = MerchantPaymentPreference::from_str(&pref) {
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
    use crate::utils::nip99::{parse_product, ProductFormat, ProductType};

    /// B1/B2 round-trip guard: `build_product_tags` must emit tags that `parse_product`
    /// reads back identically. A physical product with a shipping option and a published_at
    /// must survive the round-trip (previously `format`/`shipping` tags were orphaned).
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
            status: None,
            location: None,
            geohash: None,
            summary_override: None,
            product_type: ProductType::Simple,
            parent_product: None,
        };
        let tags = build_product_tags(&data, "test-widget");
        let keys = Keys::generate();
        let event = {
                        EventBuilder::new(Kind::Custom(KIND_PRODUCT), data.description.clone())
                .tags(tags)
                .finalize(&keys)
                .expect("sign")
        };
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.title, "Test Widget");
        assert_eq!(product.d_tag, "test-widget");
        assert_eq!(product.price.amount, 50.0);
        assert_eq!(product.product_type, ProductType::Simple);
        assert_eq!(product.format, ProductFormat::Physical); // B1 fixed
        assert_eq!(product.stock, Some(7));
        assert_eq!(product.published_at, Some(1_700_000_000)); // N-A
        assert_eq!(
            product.shipping_options,
            vec!["30406:merchant:us-standard".to_string()]
        ); // B2 fixed
        assert_eq!(product.categories, vec!["electronics", "gadgets"]);
        assert_eq!(product.condition.as_deref(), Some("new"));
        assert_eq!(product.specs.len(), 1);
        assert_eq!(product.images.len(), 1);
    }

    /// A digital product round-trips with format Digital and no shipping_option tags.
    #[test]
    fn test_build_product_tags_round_trip_digital() {
        let data = ProductFormData {
            title: "E-Book".to_string(),
            description: String::new(),
            price_amount: 1000.0,
            price_currency: "sats".to_string(),
            is_digital: true,
            published_at: Some(1_700_000_000),
            ..Default::default()
        };
        let tags = build_product_tags(&data, "ebook");
        let keys = Keys::generate();
        let event = {
                        EventBuilder::new(Kind::Custom(KIND_PRODUCT), "")
                .tags(tags)
                .finalize(&keys)
                .expect("sign")
        };
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.format, ProductFormat::Digital);
        assert!(product.shipping_options.is_empty());
        assert!(product.summary.is_none()); // empty description -> no summary tag
        assert!(product.description.is_none());
    }
}
