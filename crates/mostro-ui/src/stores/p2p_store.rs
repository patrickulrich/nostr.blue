//! P2P Store
//! Handles NIP-69 P2P order events - caching, filtering, and state management
use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::nip69::{parse_p2p_order, Layer, Network, OrderStatus, OrderType, P2POrder};
use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
const ORDER_CACHE_SIZE: usize = 1500;
/// P2P order cache (keyed by naddr string, O(1) per-order reactive)
pub static P2P_ORDERS_CACHE: GlobalEntityStore<String, P2POrder> =
    Global::new(|| EntityMap::new(ORDER_CACHE_SIZE));
/// Version counter bumped whenever the order cache mutates, so whole-book
/// views (`get_all_cached_orders`) reactively refresh without forcing
/// single-order viewers (`get_cached_order`) to re-render on unrelated orders.
pub static P2P_ORDERS_VERSION: GlobalSignal<u64> = GlobalSignal::new(|| 0);

fn bump_orders_version() {
    if dioxus::core::Runtime::try_current().is_some() {
        let mut v = P2P_ORDERS_VERSION.write();
        *v = v.wrapping_add(1);
    }
}

/// Strip relay hints from a NIP-19 `naddr1…` coordinate so cache and tombstone
/// lookups always resolve to the same canonical key (`M9`).
pub(crate) fn canonicalize_naddr(naddr: &str) -> String {
    let trimmed = naddr.trim();
    match Nip19Coordinate::from_bech32(trimmed) {
        Ok(nip19) => Nip19Coordinate::new(nip19.coordinate, Vec::new())
            .to_bech32()
            .unwrap_or_else(|_| trimmed.to_string()),
        Err(_) => trimmed.to_string(),
    }
}

/// Get an order from cache by naddr (O(1) per-order reactive)
pub fn get_cached_order(naddr: &str) -> Option<P2POrder> {
    dioxus::core::Runtime::try_current()?;
    let key = canonicalize_naddr(naddr);
    P2P_ORDERS_CACHE.resolve().get_tracked(&key)
}
/// Monotonic cache insert: never let an older kind-38383 revision resurrect a
/// newer terminal/in-progress order, and avoid inserting already-terminal
/// orders that aren't currently cached (preventing terminal spam from evicting
/// active Pending orders).
fn is_newer_order(candidate: &P2POrder, existing: &P2POrder) -> bool {
    candidate.created_at > existing.created_at
        || (candidate.created_at == existing.created_at && candidate.event_id < existing.event_id)
}

fn should_accept_order(existing: Option<&P2POrder>, incoming: &P2POrder) -> bool {
    match existing {
        Some(prev) => is_newer_order(incoming, prev) || incoming.event_id == prev.event_id,
        None => !incoming.status.is_terminal(),
    }
}

/// Compact tombstone map (`canonical_naddr` -> `(terminal created_at, event_id)`)
/// so already-closed orders do not bloat `P2P_ORDERS_CACHE`, yet a lagging relay
/// delivering an older or NIP-01 tie-broken `Pending` event cannot resurrect a
/// closed order (`M9`).
static TERMINAL_TOMBSTONES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (u64, String)>>,
> = std::sync::OnceLock::new();

fn tombstones() -> &'static std::sync::Mutex<std::collections::HashMap<String, (u64, String)>> {
    TERMINAL_TOMBSTONES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn record_tombstone(naddr: &str, created_at: u64, event_id: &str) {
    let key = canonicalize_naddr(naddr);
    let mut map = tombstones().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key)
        .and_modify(|(ts, id)| {
            if created_at > *ts || (created_at == *ts && event_id < id.as_str()) {
                *ts = created_at;
                *id = event_id.to_string();
            }
        })
        .or_insert_with(|| (created_at, event_id.to_string()));
    if map.len() > 2_000 {
        let mut by_ts: Vec<(String, u64)> = map.iter().map(|(k, (ts, _))| (k.clone(), *ts)).collect();
        by_ts.sort_compact_by_key(|(_, ts)| *ts);
        for (k, _) in by_ts.into_iter().take(500) {
            map.remove(&k);
        }
    }
}

fn is_superseded_by_tombstone(naddr: &str, created_at: u64, event_id: &str) -> bool {
    let key = canonicalize_naddr(naddr);
    let map = tombstones().lock().unwrap_or_else(|e| e.into_inner());
    map.get(&key).is_some_and(|(ts, id)| {
        created_at < *ts || (created_at == *ts && event_id >= id.as_str())
    })
}

/// Cache an order (monotonic by NIP-01 `(created_at DESC, event_id ASC)`).
pub fn cache_order(mut order: P2POrder) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    order.naddr = canonicalize_naddr(&order.naddr);
    if order.status.is_terminal() {
        record_tombstone(&order.naddr, order.created_at, &order.event_id);
    } else if is_superseded_by_tombstone(&order.naddr, order.created_at, &order.event_id) {
        return;
    }
    let store = P2P_ORDERS_CACHE.resolve();
    let existing = store.peek_entry(&order.naddr);
    if !should_accept_order(existing.as_ref(), &order) {
        return;
    }
    if store.insert_entry(order.naddr.clone(), order) {
        bump_orders_version();
    }
}
/// Parse and cache orders from events (monotonic by `created_at`).
pub fn cache_order_events(events: &[NostrEvent]) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = P2P_ORDERS_CACHE.resolve();
    // Deduplicate incoming batch by naddr using NIP-01 tie-breaker
    // `(created_at DESC, event_id ASC)` so an older Pending event never lands
    // before a newer Canceled/Success one.
    let mut newest_by_naddr: std::collections::HashMap<String, P2POrder> =
        std::collections::HashMap::new();
    for event in events {
        if let Ok(mut order) = parse_p2p_order(event) {
            order.naddr = canonicalize_naddr(&order.naddr);
            newest_by_naddr
                .entry(order.naddr.clone())
                .and_modify(|prev| {
                    if is_newer_order(&order, prev) {
                        *prev = order.clone();
                    }
                })
                .or_insert(order);
        }
    }
    let mut changed = false;
    for order in newest_by_naddr.into_values() {
        if order.status.is_terminal() {
            record_tombstone(&order.naddr, order.created_at, &order.event_id);
        } else if is_superseded_by_tombstone(&order.naddr, order.created_at, &order.event_id) {
            continue;
        }
        let existing = store.peek_entry(&order.naddr);
        if should_accept_order(existing.as_ref(), &order)
            && store.insert_entry(order.naddr.clone(), order)
        {
            changed = true;
        }
    }
    if changed {
        bump_orders_version();
    }
}

/// Parse a single kind 38383 event and insert/update the global cache.
/// Used by the live order book subscription to merge incoming events.
pub fn upsert_order_from_event(event: &NostrEvent) {
    if let Ok(order) = parse_p2p_order(event) {
        cache_order(order);
    }
}
/// Get all cached orders (reactively tracks `P2P_ORDERS_VERSION`)
pub fn get_all_cached_orders() -> Vec<P2POrder> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let _ = *P2P_ORDERS_VERSION.read();
    P2P_ORDERS_CACHE
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}
/// Filter state for client-side filtering
#[derive(Clone, Debug)]
pub struct P2PFilterState {
    pub order_type: Option<OrderType>,
    pub status: Option<OrderStatus>,
    pub currency: Option<String>,
    pub payment_method: Option<String>,
    pub layer: Option<Layer>,
    pub network: Option<Network>,
    pub platform: Option<String>,
    pub min_amount: Option<f64>,
    pub max_amount: Option<f64>,
    pub geohash_prefix: Option<String>,
    pub min_rating: Option<f64>,
    pub range_only: bool,
}
impl Default for P2PFilterState {
    fn default() -> Self {
        Self {
            order_type: None,
            status: Some(OrderStatus::Pending),
            currency: None,
            payment_method: None,
            layer: None,
            network: None,
            platform: None,
            min_amount: None,
            max_amount: None,
            geohash_prefix: None,
            min_rating: None,
            range_only: false,
        }
    }
}
impl P2PFilterState {
    /// Check if any non-default filters are active.
    /// `Default` sets `status: Some(OrderStatus::Pending)`, so treat both `None`
    /// and `Some(OrderStatus::Pending)` as default/empty so clearing filters
    /// actually clears the "On" indicator badge.
    pub fn is_empty(&self) -> bool {
        self.order_type.is_none()
            && matches!(self.status, None | Some(OrderStatus::Pending))
            && self.currency.is_none()
            && self.payment_method.is_none()
            && self.layer.is_none()
            && self.network.is_none()
            && self.platform.is_none()
            && self.min_amount.is_none()
            && self.max_amount.is_none()
            && self.geohash_prefix.is_none()
            && self.min_rating.is_none()
            && !self.range_only
    }
    /// Clear all filters
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
/// Filter orders based on filter state
pub fn filter_orders(orders: &[P2POrder], filters: &P2PFilterState) -> Vec<P2POrder> {
    orders
        .iter()
        .filter(|order| {
            if let Some(ot) = &filters.order_type
                && &order.order_type != ot {
                    return false;
                }
            if let Some(status) = &filters.status
                && &order.status != status {
                    return false;
                }
            if let Some(currency) = &filters.currency
                && !order.currency.eq_ignore_ascii_case(currency)
            {
                return false;
            }
            if let Some(pm) = &filters.payment_method {
                let pm_lower = pm.to_lowercase();
                if !order
                    .payment_methods
                    .iter()
                    .any(|m| m.to_lowercase().contains(&pm_lower))
                {
                    return false;
                }
            }
            if let Some(layer) = &filters.layer
                && &order.layer != layer {
                    return false;
                }
            if let Some(network) = &filters.network
                && &order.network != network {
                    return false;
                }
            if let Some(platform) = &filters.platform {
                match &order.platform {
                    Some(op) if op.eq_ignore_ascii_case(platform) => {}
                    _ => return false,
                }
            }
            if filters.min_amount.is_some() || filters.max_amount.is_some() {
                let (order_min, order_max) = match &order.fiat_amount {
                    crate::utils::nip69::FiatAmount::Fixed(v) => (*v, *v),
                    crate::utils::nip69::FiatAmount::Range { min, max } => (*min, *max),
                };
                if let Some(min_amt) = filters.min_amount
                    && min_amt > 0.0 && order_max < min_amt {
                        return false;
                    }
                if let Some(max_amt) = filters.max_amount
                    && max_amt > 0.0 && order_min > max_amt {
                        return false;
                    }
            }
            if let Some(prefix) = &filters.geohash_prefix {
                match &order.geohash {
                    Some(gh) if gh.starts_with(prefix) => {}
                    _ => return false,
                }
            }
            if let Some(min_rating) = filters.min_rating {
                match &order.rating {
                    Some(r) if r.total_reviews > 0 && r.average() >= min_rating => {}
                    _ => return false,
                }
            }
            !filters.range_only
                || matches!(order.fiat_amount, crate::utils::nip69::FiatAmount::Range { .. })
        })
        .cloned()
        .collect()
}
/// Sort orders by various criteria
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum OrderSortBy {
    #[default]
    Newest,
    Oldest,
    PremiumLow,
    PremiumHigh,
    AmountLow,
    AmountHigh,
    RatingHigh,
    RatingLow,
}
/// Sort orders
pub fn sort_orders(orders: &mut [P2POrder], sort_by: OrderSortBy) {
    match sort_by {
        OrderSortBy::Newest => {
            orders.sort_compact_by_key(|b| std::cmp::Reverse(b.published_at.unwrap_or(b.created_at)))
        }
        OrderSortBy::Oldest => orders.sort_compact_by_key(|a| a.published_at.unwrap_or(a.created_at)),
        OrderSortBy::PremiumLow => orders.sort_compact_by(|a, b| {
            let pa = a.premium.filter(|v| v.is_finite()).unwrap_or(0.0);
            let pb = b.premium.filter(|v| v.is_finite()).unwrap_or(0.0);
            pa.total_cmp(&pb)
        }),
        OrderSortBy::PremiumHigh => orders.sort_compact_by(|a, b| {
            let pa = a.premium.filter(|v| v.is_finite()).unwrap_or(0.0);
            let pb = b.premium.filter(|v| v.is_finite()).unwrap_or(0.0);
            pb.total_cmp(&pa)
        }),
        OrderSortBy::AmountLow => orders.sort_compact_by(|a, b| {
            let aa = match &a.fiat_amount {
                crate::utils::nip69::FiatAmount::Fixed(v) => *v,
                crate::utils::nip69::FiatAmount::Range { min, .. } => *min,
            };
            let ab = match &b.fiat_amount {
                crate::utils::nip69::FiatAmount::Fixed(v) => *v,
                crate::utils::nip69::FiatAmount::Range { min, .. } => *min,
            };
            let aa = if aa.is_finite() { aa } else { 0.0 };
            let ab = if ab.is_finite() { ab } else { 0.0 };
            aa.total_cmp(&ab)
        }),
        OrderSortBy::AmountHigh => orders.sort_compact_by(|a, b| {
            let aa = match &a.fiat_amount {
                crate::utils::nip69::FiatAmount::Fixed(v) => *v,
                crate::utils::nip69::FiatAmount::Range { max, .. } => *max,
            };
            let ab = match &b.fiat_amount {
                crate::utils::nip69::FiatAmount::Fixed(v) => *v,
                crate::utils::nip69::FiatAmount::Range { max, .. } => *max,
            };
            let aa = if aa.is_finite() { aa } else { 0.0 };
            let ab = if ab.is_finite() { ab } else { 0.0 };
            ab.total_cmp(&aa)
        }),
        OrderSortBy::RatingHigh => orders.sort_compact_by(|a, b| {
            let ra = a
                .rating
                .as_ref()
                .map(|r| r.average())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let rb = b
                .rating
                .as_ref()
                .map(|r| r.average())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            rb.total_cmp(&ra)
        }),
        OrderSortBy::RatingLow => orders.sort_compact_by(|a, b| {
            let ra = a
                .rating
                .as_ref()
                .map(|r| r.average())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let rb = b
                .rating
                .as_ref()
                .map(|r| r.average())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            ra.total_cmp(&rb)
        }),
    }
}
/// Build filter for fetching recent NIP-69 P2P orders.
///
/// Intentionally omits `#s = "pending"` on the relay filter so closed/canceled
/// revisions are fetched too and supersede stale `pending` events client-side
/// via NIP-01 `(created_at DESC, event.id ASC)` deduplication.
pub fn orders_filter_all() -> Filter {
    let now_secs = crate::platform::timestamp::now_secs();
    let thirty_days_ago = now_secs.saturating_sub(30 * 24 * 60 * 60);
    Filter::new()
        .kind(Kind::PeerToPeerOrder)
        .custom_tag(SingleLetterTag::from_char('z').unwrap(), "order")
        .since(Timestamp::from(thirty_days_ago))
        .limit(500)
}
/// Build filter for fetching a specific order by coordinate
pub fn order_filter_by_coordinate(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::PeerToPeerOrder)
        .author(pubkey)
        .identifier(identifier)
}
fn deduplicate_order_events(events: &[NostrEvent]) -> Vec<P2POrder> {
    let mut dedup = std::collections::HashMap::<String, P2POrder>::new();
    for order in events.iter().filter_map(|e| parse_p2p_order(e).ok()) {
        dedup
            .entry(order.naddr.clone())
            .and_modify(|existing| {
                if is_newer_order(&order, existing) {
                    *existing = order.clone();
                }
            })
            .or_insert(order);
    }
    dedup.into_values().collect()
}

async fn fetch_p2p_events_with_hints(
    client: &Client,
    filter: Filter,
    hint_relays: &[String],
    profile: crate::stores::nostr_client::FetchProfile,
) -> std::result::Result<Vec<NostrEvent>, String> {
    let mut target_urls: Vec<RelayUrl> = crate::stores::relay::specialty::ensure_p2p_relays_connected(client)
        .await
        .iter()
        .filter_map(|u| RelayUrl::parse(u).ok())
        .collect();
    for hint in hint_relays {
        if let Some(url) = crate::stores::relay::specialty::ensure_event_relay_connected_bounded(
            client,
            hint,
            std::time::Duration::from_secs(3),
        )
        .await
            && !target_urls.contains(&url)
        {
            target_urls.push(url);
        }
    }
    let targets: Vec<(RelayUrl, Vec<Filter>)> = target_urls
        .into_iter()
        .map(|url| (url, vec![filter.clone()]))
        .collect();
    let target = if targets.is_empty() {
        crate::stores::relay::connection::ensure_relays_ready(client).await;
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        crate::stores::nostr_client::FetchTarget::Targeted(targets)
    };
    crate::stores::nostr_client::fetch_with_client(client, target, profile)
        .await
        .map(|events| events.into_iter().collect())
        .map_err(|e| e.to_string())
}

/// Fetch ALL P2P orders (full order book) using `FetchProfile::Discovery`
/// (`min_collect = 3s`) so fast empty relays never short-circuit Mostro relays.
pub async fn fetch_all_orders() -> std::result::Result<Vec<P2POrder>, String> {
    let filter = orders_filter_all();
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let events = fetch_p2p_events_with_hints(
        &client,
        filter,
        &[],
        crate::stores::nostr_client::FetchProfile::Discovery,
    )
    .await?;
    cache_order_events(&events);
    let orders = deduplicate_order_events(&events);
    log::info!("Fetched {} P2P orders for full order book", orders.len());
    Ok(orders)
}

/// Fetch a specific order by naddr, targeting P2P specialty relays PLUS any
/// relay hints encoded inside the `naddr1…`.
pub async fn fetch_order_by_naddr(naddr: &str) -> std::result::Result<Option<P2POrder>, String> {
    if let Some(cached) = get_cached_order(naddr) {
        return Ok(Some(cached));
    }
    let nip19 = Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    let coordinate = nip19.coordinate;
    let hint_relays: Vec<String> = nip19.relays.into_iter().map(|r| r.to_string()).collect();
    let pk = coordinate.public_key;
    let identifier = coordinate.identifier.clone();
    let filter = order_filter_by_coordinate(pk, &identifier);
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let events = fetch_p2p_events_with_hints(
        &client,
        filter,
        &hint_relays,
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await?;
    if let Some(event) = events
        .iter()
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)))
        && let Ok(order) = parse_p2p_order(event)
    {
        cache_order(order.clone());
        return Ok(Some(order));
    }
    Ok(None)
}
/// Clear all caches (e.g., on logout)
pub fn clear_caches() {
    tombstones().lock().unwrap_or_else(|e| e.into_inner()).clear();
    if dioxus::core::Runtime::try_current().is_some() {
        P2P_ORDERS_CACHE.resolve().clear_entries();
        bump_orders_version();
    }
}

#[cfg(test)]
mod monotonicity_tests {
    use super::*;

    fn signed_order(keys: &Keys, d: &str, status: &str, created_at: u64) -> P2POrder {
        let ev = EventBuilder::new(Kind::Custom(38383), "")
            .custom_created_at(Timestamp::from(created_at))
            .tag(Tag::parse(["d", d]).unwrap())
            .tag(Tag::parse(["k", "sell"]).unwrap())
            .tag(Tag::parse(["f", "USD"]).unwrap())
            .tag(Tag::parse(["s", status]).unwrap())
            .tag(Tag::parse(["amt", "100000"]).unwrap())
            .tag(Tag::parse(["fa", "100"]).unwrap())
            .tag(Tag::parse(["pm", "Strike"]).unwrap())
            .tag(Tag::parse(["network", "mainnet"]).unwrap())
            .tag(Tag::parse(["layer", "lightning"]).unwrap())
            .tag(Tag::parse(["y", "mostro"]).unwrap())
            .tag(Tag::parse(["z", "order"]).unwrap())
            .finalize(keys)
            .unwrap();
        parse_p2p_order(&ev).unwrap()
    }

    #[test]
    fn should_accept_order_enforces_monotonicity_and_terminal_spam_guard() {
        let keys = Keys::generate();
        let pending_old = signed_order(&keys, "ord-1", "pending", 100);
        let canceled_new = signed_order(&keys, "ord-1", "canceled", 200);

        // Fresh pending order with no existing entry is accepted.
        assert!(should_accept_order(None, &pending_old));
        // Already-terminal order with no existing entry is skipped (spam guard).
        assert!(!should_accept_order(None, &canceled_new));
        // Newer terminal update over cached pending order IS accepted.
        assert!(should_accept_order(Some(&pending_old), &canceled_new));
        // Older pending revision MUST NOT resurrect a newer canceled order.
        assert!(!should_accept_order(Some(&canceled_new), &pending_old));
    }

    #[test]
    fn canonicalize_naddr_strips_relay_hints_and_tombstones_follow_nip01() {
        let keys = Keys::generate();
        let coord = Coordinate::new(Kind::Custom(38383), keys.public_key()).identifier("ord-canon");
        let plain = Nip19Coordinate::new(coord.clone(), Vec::<RelayUrl>::new())
            .to_bech32()
            .unwrap();
        let hinted = Nip19Coordinate::new(
            coord,
            vec![RelayUrl::parse("wss://relay.mostro.network").unwrap()],
        )
        .to_bech32()
        .unwrap();
        assert_ne!(plain, hinted);
        assert_eq!(canonicalize_naddr(&plain), canonicalize_naddr(&hinted));

        clear_caches();
        let high_id = "ff".repeat(32);
        let low_id = "00".repeat(32);
        record_tombstone(&plain, 500, &high_id);
        // Older created_at is tombstoned.
        assert!(is_superseded_by_tombstone(&hinted, 499, &low_id));
        // Equal created_at with larger event_id is tombstoned.
        assert!(is_superseded_by_tombstone(&hinted, 500, &high_id));
        // Equal created_at with lexicographically smaller event_id wins under NIP-01.
        assert!(!is_superseded_by_tombstone(&hinted, 500, &low_id));
        // Strictly newer created_at is not tombstoned.
        assert!(!is_superseded_by_tombstone(&hinted, 501, &high_id));
        clear_caches();
    }
}
