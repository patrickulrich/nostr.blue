//! Marketplace Feed Pipeline: DB-first SWR, Local FTS, Per-Relay Freshness,
//! NIP-40 Expiration & NIP-09 Tombstone Filtering, Progressive Streaming Search,
//! Viewport Review Micro-Batching, and Seller Studio NIP-77 Negentropy Sync.

use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::nostr_client::fetching::PerRelayFetchReport;
use crate::stores::nostr_client::RelayPageOutcome;
use crate::utils::nip99::Product;
use nostrblue_protocol::nip99_commerce::{
    KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT, KIND_EVENT_MARKET_AUTH,
};

/// Honest relay-coverage telemetry captured from `fetch_events_per_relay_report`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShopRelayFreshness {
    pub total_relays: usize,
    pub eose_relays: usize,
    pub timed_out_relays: usize,
    pub closed_relays: usize,
    pub disconnected_relays: usize,
    pub fetched_at: u64,
    pub is_partial: bool,
}

impl ShopRelayFreshness {
    pub fn from_report(report: &PerRelayFetchReport, now: u64) -> Self {
        let total = report.relays.len();
        let mut eose = 0;
        let mut timed_out = 0;
        let mut closed = 0;
        let mut disconnected = 0;
        for r in &report.relays {
            match r.outcome {
                RelayPageOutcome::Eose => eose += 1,
                RelayPageOutcome::Timeout => timed_out += 1,
                RelayPageOutcome::Closed(_) => closed += 1,
                RelayPageOutcome::Disconnected => disconnected += 1,
            }
        }
        Self {
            total_relays: total,
            eose_relays: eose,
            timed_out_relays: timed_out,
            closed_relays: closed,
            disconnected_relays: disconnected,
            fetched_at: now,
            is_partial: total > 0 && eose < total,
        }
    }

    pub fn status_label(&self) -> String {
        if self.total_relays == 0 {
            "Cached".to_string()
        } else if self.eose_relays == self.total_relays {
            format!("Live ({}/{})", self.eose_relays, self.total_relays)
        } else if self.eose_relays > 0 {
            format!("Partial ({}/{})", self.eose_relays, self.total_relays)
        } else {
            "Stale".to_string()
        }
    }
}

/// Paginated browse response with freshness telemetry and next cursor.
#[derive(Clone, Debug, Default)]
pub struct ShopBrowsePageResult {
    pub products: Vec<Product>,
    #[allow(dead_code)]
    pub freshness: ShopRelayFreshness,
    pub oldest_ts: Option<u64>,
    pub has_more: bool,
}

/// Latest marketplace browse relay-freshness snapshot (cleared on logout).
pub static SHOP_RELAY_FRESHNESS: GlobalSignal<Option<ShopRelayFreshness>> =
    GlobalSignal::new(|| None);

/// Hydrate cached NIP-09 `kind 5` commerce tombstones from the local SDK DB into
/// central `event_cache` so `nostr-ndb` (Desktop/Android — which does not natively
/// process NIP-09 deletions) suppresses deleted listings identically to `nostr-sqlite`.
pub async fn hydrate_commerce_deletions_from_db() {
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let filter = Filter::new()
        .kind(Kind::EventDeletion)
        .custom_tags(
            SingleLetterTag::from_char('k').unwrap(),
            [
                KIND_PRODUCT.to_string(),
                KIND_COLLECTION.to_string(),
                KIND_SHIPPING.to_string(),
                KIND_EVENT_MARKET.to_string(),
                KIND_EVENT_MARKET_ASSIGNMENT.to_string(),
                KIND_EVENT_MARKET_AUTH.to_string(),
            ],
        )
        .limit(500);
    if let Ok(events) = nostr_client::query_db_with_client(&client, filter).await
        && !events.is_empty()
    {
        event_cache::warm_events_from_db(&events);
        log::debug!(
            "Hydrated {} commerce NIP-09 deletion events into event_cache",
            events.len()
        );
    }
}

/// Check whether a signed commerce event is live (not NIP-40 expired, not NIP-09
/// deleted by `e` or `a` tag, and author not NIP-62 vanished).
pub fn is_event_live_commerce(event: &NostrEvent, now_secs_val: u64) -> bool {
    if nostrblue_protocol::event::is_event_expired_at(event, now_secs_val) {
        return false;
    }
    if event_cache::is_event_deleted_peek(&event.id, &event.pubkey) {
        return false;
    }
    if event_cache::is_author_vanished_peek(&event.pubkey, event.created_at.as_secs()) {
        return false;
    }
    if let Some(d_tag) = event.tags.identifier() {
        let key = CoordinateKey::new(event.kind.as_u16(), event.pubkey, d_tag);
        if event_cache::is_coordinate_deleted_peek(&key, event.created_at.as_secs()) {
            return false;
        }
    }
    true
}

/// Untracked check whether a parsed `Product` has a verified tombstone in `event_cache`.
pub fn is_product_deleted_in_cache(product: &Product) -> bool {
    let Ok(author) = PublicKey::from_hex(&product.pubkey) else {
        return false;
    };
    if let Ok(eid) = EventId::from_hex(&product.event_id)
        && event_cache::is_event_deleted_peek(&eid, &author)
    {
        return true;
    }
    if event_cache::is_author_vanished_peek(&author, product.created_at) {
        return true;
    }
    let key = CoordinateKey::new(KIND_PRODUCT, author, &product.d_tag);
    event_cache::is_coordinate_deleted_peek(&key, product.created_at)
}

/// Instant 0ms offline/local Full-Text Search against the local SDK database
/// (`nostr-sqlite` on Web indexes `content` + `title`/`description`/`subject`/`name`
/// tags; `nostr-ndb` on Desktop/Android supports FTS natively).
pub async fn query_local_fts_products(query: &str, limit: usize) -> Result<Vec<Product>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .search(q)
        .limit(limit.clamp(10, 200));
    let now = now_secs();
    let events = nostr_client::query_db_with_client(&client, filter).await?;
    let mut by_coord: HashMap<String, Product> = HashMap::new();
    for ev in events {
        if !is_event_live_commerce(&ev, now) {
            continue;
        }
        if let Ok(p) = parse_product(&ev) {
            cache_product(p.clone());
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
    let mut out: Vec<Product> = by_coord
        .into_values()
        .filter(|p| p.is_visible())
        .collect();
    out.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(out)
}

/// Fetch one page of marketplace products across both the READ pool and specialty
/// commerce relays, capturing honest `PerRelayFetchReport` telemetry for the
/// Discovery Hub freshness badge and cursor pagination (`until`).
pub async fn fetch_browse_products_page(
    until: Option<u64>,
    limit: usize,
) -> Result<ShopBrowsePageResult> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::fetch_browse_products_page",
    )
    .await;
    crate::stores::relay::connection::ensure_relays_ready(&client).await;

    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .limit(limit.clamp(40, 600));
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }

    let marketplace_urls =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let mut target_urls: Vec<nostr::types::url::RelayUrl> = Vec::new();
    for url_str in marketplace_urls {
        if let Ok(u) = nostr::types::url::RelayUrl::parse(&url_str)
            && !target_urls.contains(&u)
        {
            target_urls.push(u);
        }
    }
    // Include connected pool READ relays so general-purpose listings appear too
    for (url, relay) in client.relays().all().await {
        if relay.capabilities().has_read() && !target_urls.contains(&url) {
            target_urls.push(url);
        }
    }

    let targets: Vec<_> = target_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let report =
        nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(10))
            .await;

    let now = now_secs();
    let freshness = ShopRelayFreshness::from_report(&report, now);
    *SHOP_RELAY_FRESHNESS.write() = Some(freshness.clone());

    let events = report.all_events_deduped();
    event_cache::warm_events_from_db(&events);

    let mut by_coord: HashMap<String, Product> = HashMap::new();
    let mut oldest_ts: Option<u64> = None;

    for ev in &events {
        if !is_event_live_commerce(ev, now) {
            continue;
        }
        let ts = ev.created_at.as_secs();
        oldest_ts = Some(oldest_ts.map_or(ts, |prev| prev.min(ts)));
        if let Ok(p) = parse_product(ev) {
            cache_product(p.clone());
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
    let has_more = !events.is_empty() && oldest_ts.is_some();

    Ok(ShopBrowsePageResult {
        products,
        freshness,
        oldest_ts,
        has_more,
    })
}

/// Progressive two-phase search:
/// 1. Yields instant 0ms local DB FTS matches via `on_product`.
/// 2. Streams NIP-50 search relay hits concurrently via `nostr_client::streaming::stream_events_from`
///    so fast relays paint results immediately without blocking on slow relays.
pub async fn stream_search_products<F>(
    query: &str,
    limit: usize,
    mut on_product: F,
) -> Result<Vec<Product>>
where
    F: FnMut(Product),
{
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let mut seen: HashMap<String, Product> = HashMap::new();

    // Phase 1: Instant local FTS
    if let Ok(local) = query_local_fts_products(q, limit).await {
        for p in local {
            let key = p.coordinate.to_ascii_lowercase();
            seen.insert(key, p.clone());
            on_product(p);
        }
    }

    // Phase 2: Concurrent per-relay NIP-50 streaming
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
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .search(q)
        .limit(limit.clamp(20, 150));

    let targets: Vec<_> = search_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    if !targets.is_empty() {
        let _ = nostr_client::stream_events_from(
            &client,
            crate::stores::subscription_manager::SubTarget::Targeted(targets),
            Duration::from_secs(6),
            |_relay_url, ev| {
                if !is_event_live_commerce(&ev, now) {
                    return;
                }
                event_cache::ingest_event(&ev);
                if let Ok(p) = parse_product(&ev)
                    && p.is_visible()
                {
                    cache_product(p.clone());
                    let key = p.coordinate.to_ascii_lowercase();
                    let is_newer = seen
                        .get(&key)
                        .is_none_or(|prev| p.created_at > prev.created_at);
                    if is_newer {
                        seen.insert(key, p.clone());
                        on_product(p);
                    }
                }
            },
        )
        .await;
    }

    let mut all: Vec<Product> = seen.into_values().collect();
    all.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(all)
}

/// Batched Kind-31555 review hydration used by `ProductCard` `onvisible` micro-batching
/// (`<= 20` coordinates per REQ), populating `PRODUCT_REVIEWS_STORE` (O(1) reactive).
pub async fn fetch_reviews_batch(product_coordinates: &[String]) -> Result<usize> {
    if product_coordinates.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut d_values: Vec<String> = Vec::with_capacity(product_coordinates.len().min(40));
    for coord in product_coordinates.iter().take(40) {
        let clean = coord.trim();
        if !clean.is_empty() {
            d_values.push(format!("a:{clean}"));
        }
    }
    if d_values.is_empty() {
        return Ok(0);
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_REVIEW))
        .custom_tags(SingleLetterTag::from_char('d').unwrap(), d_values)
        .limit(200);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch review batch: {e}"))?;
    let count = events.len();
    cache_review_events(&events);
    Ok(count)
}

/// Reconcile the logged-in merchant's catalog (`30402`/`30405`/`30406`/`kind 5`)
/// across their write + commerce relays using NIP-77 Negentropy delta sync
/// (falling back gracefully on relays without NIP-77).
pub async fn sync_my_catalog_negentropy() -> Result<usize> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let mut urls: Vec<nostr::types::url::RelayUrl> =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client)
            .await
            .into_iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(&u).ok())
            .collect();
    for (url, relay) in client.relays().all().await {
        if relay.capabilities().can_read()
            && (relay.capabilities().has_write() || urls.contains(&url))
            && !crate::stores::relay::nip11_info::is_nip77_unsupported(url.as_str())
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls.retain(|u| !crate::stores::relay::nip11_info::is_nip77_unsupported(u.as_str()));
    if urls.is_empty() {
        return Ok(0);
    }
    let filter = Filter::new()
        .author(pubkey)
        .kinds([
            Kind::Custom(KIND_PRODUCT),
            Kind::Custom(KIND_COLLECTION),
            Kind::Custom(KIND_SHIPPING),
            Kind::EventDeletion,
        ]);
    let report = nostr_client::sync_filter_with_relays_deduped(
        &client,
        filter,
        urls,
        nostr_sdk::relay::SyncOptions::default(),
        4,
    )
    .await?;
    for (failed_url, err_msg) in &report.failed {
        let lower = err_msg.to_ascii_lowercase();
        if lower.contains("negentropy")
            || lower.contains("unsupported")
            || lower.contains("not supported")
            || lower.contains("neg-err")
            || lower.contains("unknown message")
        {
            crate::stores::relay::nip11_info::mark_nip77_unsupported(failed_url.as_str());
        }
    }
    hydrate_commerce_deletions_from_db().await;
    Ok(report.received)
}
