use nostrblue_protocol::CompactSortExt;
use crate::error::NostrBlueError;
#[cfg(test)]
use crate::feeds::classify::classify_events;
use crate::feeds::classify::{
    classify_event_dynamic, classify_events_dynamic, DynamicFeedRules, FeedRules,
};
use crate::feeds::definition::HomeContentTypes;
use crate::hooks::UserList;
use crate::stores::relay;
use crate::stores::{auth_store, nostr_client};
use crate::utils::list_encryption::get_all_list_members;
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr::types::url::RelayUrl;
use nostr_sdk::prelude::{Filter, Kind, PublicKey, Timestamp};
use nostr_sdk::relay::{RelayStatus as PoolRelayStatus, SyncDirection, SyncOptions};
use nostr_sdk::client::Client;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

const SINCE_BUFFER_SECS: u64 = 120;
const RELAY_FEED_LIMIT: usize = 25;
pub const FEED_LIMIT: usize = 25;
/// Per-relay page limit fallback for union/global/custom backward pagination
/// (`until`-bounded pages). Outbox multi-relay paths further scale per-relay
/// limits via [`adaptive_per_relay_limit`] so 25–35 relays do not pull
/// thousands of events per scroll trigger.
pub const PAGINATION_LIMIT: usize = 40;
/// Local SDK DB pre-step limit: 2.5× lower than the old 200-item dump while
/// still yielding ~16–25 visible root posts on 75%-reply Following feeds.
const DB_FEED_LIMIT: usize = 80;

/// Compute a bounded per-relay `Filter::limit` for multi-relay outbox queries
/// so total raw fetched events stay flat as `relay_count` grows (1–35 relays).
///
/// - Initial load (`is_pagination = false`): `(100 / relay_count).clamp(8, 25)`
///   (1–4 relays → 25; 10 relays → 10; 25 relays → 8).
/// - Pagination (`is_pagination = true`): `(160 / relay_count).clamp(12, 35)`
///   (1–4 relays → 35; 10 relays → 16; 25 relays → 12).
pub fn adaptive_per_relay_limit(relay_count: usize, is_pagination: bool) -> usize {
    let count = relay_count.max(1);
    if is_pagination {
        (160 / count).clamp(12, 35)
    } else {
        (100 / count).clamp(8, 25)
    }
}

/// Read the active Home feed content-type settings (falls back to clean
/// Kind-1 + Reposts defaults when called outside a Dioxus runtime in tests).
pub fn current_home_content_types() -> HomeContentTypes {
    if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::settings_store::SETTINGS
            .peek()
            .home_feed
            .content_types
    } else {
        HomeContentTypes::default()
    }
}

/// One backward-pagination page: classified feed items plus the raw floor.
///
/// `raw_floor` is the minimum `created_at` across the fetched events
/// BEFORE classification. Replies and comments the feed rules drop never
/// make it into `items`, but they still bound the next page's cursor —
/// without them a page full of classified-away events would look "empty"
/// and end pagination early (the short-page rule: "a relay returning fewer
/// is its own cap, NOT exhaustion — only an empty page ends a relay").
#[derive(Debug, Clone, Default)]
pub struct FeedPage {
    pub items: Vec<FeedItem>,
    pub raw_floor: Option<u64>,
    /// Number of raw events returned by relays/DB BEFORE classification & spam
    /// filtering. Lets `BackwardPageCursor::fold_page_with_density` detect
    /// dense/classified-away pages accurately without mistaking them for an
    /// empty/exhausted relay.
    pub raw_count: usize,
    /// GOSSIP-only relays newly added to the pool while fetching this page
    /// (e.g. for a `RelayFeed`) so the route's `Keep::NOTHING` teardown can
    /// remove them even if realtime never finished subscribing.
    pub added_relays: Vec<String>,
}

impl FeedPage {
    /// Classify `events` under `rules`, recording the raw floor and count first.
    #[cfg(test)]
    pub fn from_events(events: Vec<nostr::event::Event>, rules: FeedRules) -> Self {
        let raw_count = events.len();
        let raw_floor = events.iter().map(|e| e.created_at.as_secs()).min();
        Self {
            items: classify_events(events, rules),
            raw_floor,
            raw_count,
            added_relays: Vec::new(),
        }
    }

    /// Classify `events` under [`DynamicFeedRules`], recording the raw floor and count first.
    pub fn from_events_dynamic(
        events: Vec<nostr::event::Event>,
        rules: &DynamicFeedRules,
    ) -> Self {
        let raw_count = events.len();
        let raw_floor = events.iter().map(|e| e.created_at.as_secs()).min();
        Self {
            items: classify_events_dynamic(events, rules),
            raw_floor,
            raw_count,
            added_relays: Vec::new(),
        }
    }
}

/// Classify `events` into a page using explicit [`DynamicFeedRules`], then
/// hydrate NIP-18 reposts whose `content` does not embed the original event
/// (enforcing `dynamic` rules and preserving multi-reposter bundling).
async fn feed_page_with_hydration_rules(
    events: Vec<nostr::event::Event>,
    dynamic: DynamicFeedRules,
) -> FeedPage {
    let candidates = if dynamic.content_types.reposts {
        crate::feeds::repost_hydration::select_hydration_candidates(&events)
    } else {
        Vec::new()
    };
    let mut page = FeedPage::from_events_dynamic(events, &dynamic);
    if candidates.is_empty() {
        return page;
    }
    let hydrated = crate::feeds::repost_hydration::hydrate_repost_batch_filtered(
        candidates,
        Some(&dynamic),
    )
    .await;
    if hydrated.is_empty() {
        return page;
    }
    log::info!(
        "Hydrated {} e-tag-only repost(s) into feed page (page now {} items)",
        hydrated.len(),
        page.items.len() + hydrated.len()
    );
    let mut list = crate::feeds::FeedList::from_items(page.items);
    list.insert_batch(hydrated);
    page.items = list.into_items();
    page
}

/// Classify `events` into a page using the active `HomeContentTypes`, then
/// hydrate NIP-18 reposts whose `content` does not embed the original event.
async fn feed_page_with_hydration(
    events: Vec<nostr::event::Event>,
    rules: FeedRules,
) -> FeedPage {
    let dynamic = DynamicFeedRules::for_home(rules, current_home_content_types());
    feed_page_with_hydration_rules(events, dynamic).await
}

fn resolve_since(adaptive_since: u64, cached_cursor: Option<u64>) -> Option<u64> {
    let eose_since = crate::stores::eose_tracker::EoseTracker::get_min_since();
    match (eose_since, cached_cursor) {
        (Some(eose), _) => Some(std::cmp::min(eose, adaptive_since)),
        (None, Some(cursor)) => {
            let cursor_since = cursor.saturating_sub(SINCE_BUFFER_SECS);
            Some(std::cmp::min(cursor_since, adaptive_since))
        }
        (None, None) => Some(adaptive_since),
    }
}

pub fn feed_kinds() -> Vec<Kind> {
    current_home_content_types().all_kinds()
}

/// Volume-separated kind legs for the active Home content-type settings.
/// Keeps bursty kind-1 streams in their own filter leg so non-note verticals
/// (photos, videos, articles, polls, highlights) are never crowded out.
pub fn split_filter_by_kind_legs(base: &Filter) -> Vec<Filter> {
    let legs = current_home_content_types().kind_legs();
    if legs.len() <= 1 {
        return vec![base.clone()];
    }
    legs.into_iter()
        .map(|kinds| {
            let mut f = base.clone();
            f.kinds = Some(kinds.into_iter().collect());
            f
        })
        .collect()
}

const FOLLOWING_INITIAL_WINDOW_SECS: u64 = 86400;

/// Bounds each *paginated* slice (`until = Some`) to a window below the
/// cursor. Without this, paginated DB-first reads (`fetch_events_aggregated`,
/// `fetch_events_ndb_first`) and negentropy syncs are unbounded into the past,
/// so old events deposited by unrelated unbounded fetches (e.g. notification
/// mention backfills) surface in the feed in one page. The guarded
/// cache-to-feed path (`rebuildFeedFromCache`) applies a 24h `since`.
/// Each page still walks back one window at a time, so infinite scroll can
/// paginate arbitrarily deep — just not in a single leap.
const PAGINATION_WINDOW_SECS: u64 = 24 * 3600;

/// The `since` floor for a paginated query at cursor `until_ts`.
/// Author-scoped feeds (following, people lists) use the larger of the
/// pagination window and their adaptive window so quiet feeds (few posts in
/// any given 24h slice) don't stall pagination early.
pub fn pagination_since_floor(until_ts: u64, author_count: Option<usize>) -> u64 {
    let window = match author_count {
        Some(count) => PAGINATION_WINDOW_SECS.max(adaptive_since_window(count)),
        None => PAGINATION_WINDOW_SECS,
    };
    until_ts.saturating_sub(window)
}

pub fn adaptive_since_window(author_count: usize) -> u64 {
    match author_count {
        0..=10 => 7 * 86400,
        11..=30 => 5 * 86400,
        31..=150 => 2 * 86400,
        _ => FOLLOWING_INITIAL_WINDOW_SECS,
    }
}

#[cfg(test)]
pub fn exclusive_pagination_cursor(item: Option<&FeedItem>) -> Option<u64> {
    item.map(|entry| entry.sort_timestamp().as_secs())
}

pub fn merge_paginated_feed_items_ordered(
    current: Vec<FeedItem>,
    fetched_page: Vec<FeedItem>,
    sort_order: crate::feeds::definition::FeedSortOrder,
) -> (Vec<FeedItem>, Vec<FeedItem>, bool, Option<u64>) {
    let mut list = crate::feeds::list::FeedList::from_sorted_items(current);
    let (unique_items, existing_mutated) = list.insert_batch_with_sort(fetched_page, sort_order);
    let next_cursor = list.cursor();
    (list.into_items(), unique_items, existing_mutated, next_cursor)
}

#[cfg(test)]
pub fn merge_paginated_feed_items(
    current: Vec<FeedItem>,
    fetched_page: Vec<FeedItem>,
) -> (Vec<FeedItem>, Vec<FeedItem>, bool, Option<u64>) {
    merge_paginated_feed_items_ordered(
        current,
        fetched_page,
        crate::feeds::definition::FeedSortOrder::Chronological,
    )
}

pub fn build_global_feed_filter(until: Option<u64>, cached_cursor: Option<u64>) -> Filter {
    // Paginated pages are cursored into fresh territory: a larger page
    // limit cuts round trips. Initial loads keep the smaller FEED_LIMIT to
    // bound boot-time work.
    let limit = if until.is_some() {
        PAGINATION_LIMIT
    } else {
        FEED_LIMIT
    };
    let mut filter = Filter::new()
        .kinds(feed_kinds())
        .limit(limit);
    if let Some(until_ts) = until {
        // Backward pagination omits `.since(...)` so sparse feeds across >24h
        // quiet periods do not hit an artificial empty page and terminate early.
        filter = filter.until(Timestamp::from(until_ts));
    } else {
        let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(86400);
        if let Some(since) = resolve_since(adaptive_since, cached_cursor) {
            filter = filter.since(Timestamp::from(since));
        }
    }
    filter
}

pub fn build_following_feed_filter(
    authors: Vec<PublicKey>,
    until: Option<u64>,
    now: Timestamp,
    cached_cursor: Option<u64>,
) -> Filter {
    let author_count = authors.len();
    let limit = if until.is_some() {
        PAGINATION_LIMIT
    } else {
        FEED_LIMIT
    };
    let mut filter = Filter::new()
        .kinds(feed_kinds())
        .authors(authors)
        .limit(limit);

    if let Some(until_ts) = until {
        // Backward pagination omits `.since(...)` so sparse follow graphs can
        // walk across multi-day quiet gaps without premature exhaustion.
        filter = filter.until(Timestamp::from(until_ts));
    } else {
        let window = adaptive_since_window(author_count);
        let adaptive_since = now.as_secs().saturating_sub(window);
        if let Some(since) = resolve_since(adaptive_since, cached_cursor) {
            filter = filter.since(Timestamp::from(since));
        }
    }

    filter
}

/// Max relays for following-feed negentropy reconciliation. Bounds sync cost
/// and keeps the operation clear of the SDK gossip breakdown.
#[cfg(target_arch = "wasm32")]
const FOLLOWING_SYNC_TARGET_BUDGET: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const FOLLOWING_SYNC_TARGET_BUDGET: usize = 12;

/// Cap the initial background negentropy window so Page-1 reconciliation stays
/// lightweight on WASM (6h) and native (12h).
#[cfg(target_arch = "wasm32")]
const FOLLOWING_SYNC_INITIAL_WINDOW_CAP_SECS: u64 = 6 * 3600;
#[cfg(not(target_arch = "wasm32"))]
const FOLLOWING_SYNC_INITIAL_WINDOW_CAP_SECS: u64 = 12 * 3600;

/// Pick bounded, pool-member sync targets for the following feed: the user's
/// NIP-65 read relays first (they hold propagated feed events), then the
/// relays covering the most followed authors (author outboxes, ranked by the
/// coverage map). Degrades to connected READ-capability pool relays when
/// none of the candidates are pool members.
///
/// Every explicit target must be a pool member: `pool.sync` hard-fails the
/// entire call on a non-member URL, so candidates are intersected with
/// membership before use (same lesson as the `subscribe_target` fixes).
async fn resolve_following_sync_targets(
    client: &Arc<Client>,
    authors: &[PublicKey],
) -> Vec<RelayUrl> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut candidates: Vec<String> = relay::get_read_relays()
        .into_iter()
        .filter(|url| seen.insert(url.clone()))
        .collect();
    let coverage_budget = FOLLOWING_SYNC_TARGET_BUDGET.saturating_sub(candidates.len());
    if coverage_budget > 0 {
        for url in
            relay::coverage::top_relays_by_author_coverage(authors, coverage_budget)
        {
            if seen.insert(url.clone()) {
                candidates.push(url);
            }
        }
    }

    let members: HashSet<String> = client
        .relays()
        .all()
        .await
        .keys()
        .map(|u| u.as_str().to_string())
        .collect();
    let targets: Vec<RelayUrl> = candidates
        .iter()
        .filter(|url| members.contains(url.as_str()))
        .filter_map(|url| RelayUrl::parse(url.as_str()).ok())
        .collect();
    if !targets.is_empty() {
        if targets.len() < candidates.len() {
            log::debug!(
                "Following feed sync: {}/{} candidate relays are pool members",
                targets.len(),
                candidates.len()
            );
        }
        return targets;
    }

    // No candidates in the pool: degrade to connected READ relays (bounded
    // by the pool cap; same rule as services/sync.rs::resolve_sync_relays).
    client
        .relays()
        .await
        .iter()
        .filter(|(_, pool_relay)| {
            pool_relay.status() == PoolRelayStatus::Connected
                && pool_relay.capabilities().has_read()
        })
        .filter_map(|(url, _)| RelayUrl::parse(url.as_str()).ok())
        .collect()
}

pub async fn sync_following_feed_page(authors: Vec<PublicKey>, until: Option<u64>) {
    let Some(client) = nostr_client::get_client() else {
        log::debug!("Skipping following feed negentropy sync: client unavailable");
        return;
    };
    if authors.is_empty() {
        return;
    }
    // NIP-77 reconciliation filters omit `.limit(...)` and always bound the
    // time window so initial sync (`until == None`) does not reconcile every
    // followed author's full history.
    let mut filter = Filter::new()
        .kinds(feed_kinds())
        .authors(authors.clone());
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
        filter = filter.since(Timestamp::from(pagination_since_floor(
            until_ts,
            Some(authors.len()),
        )));
    } else {
        let window = adaptive_since_window(authors.len())
            .min(FOLLOWING_SYNC_INITIAL_WINDOW_CAP_SECS);
        let since = crate::platform::timestamp::now_secs().saturating_sub(window);
        filter = filter.since(Timestamp::from(since));
    }
    // Bounded explicit targets using single-query `negentropy_items` +
    // bounded concurrency (2 relays at a time) instead of `client.sync().with()`
    // which repeats `database.negentropy_items()` once per target relay.
    let targets = resolve_following_sync_targets(&client, &authors).await;
    if targets.is_empty() {
        log::debug!("Following feed negentropy sync skipped: no usable targets");
        return;
    }
    let sync_opts = SyncOptions::default()
        .direction(SyncDirection::Down)
        .initial_timeout(Duration::from_secs(5));
    match nostr_client::sync_filter_with_relays_deduped(&client, filter, targets, sync_opts, 2)
        .await
    {
        Ok(report) => {
            if !report.failed.is_empty() {
                log::debug!("Following feed sync failed targets: {:?}", report.failed);
            }
            log::info!(
                "Following feed negentropy sync complete: {} received, {} sent, {} relays succeeded, {} failed",
                report.received,
                report.sent,
                report.succeeded,
                report.failed.len()
            );
        }
        Err(e) => {
            log::warn!("Following feed negentropy sync failed: {}", e);
        }
    }
}

pub async fn load_paginated_global_feed(
    until: Option<u64>,
    wot_only: bool,
) -> Result<FeedPage, NostrBlueError> {
    // Do not block pagination on a 5s NIP-77 `client.sync()` round-trip;
    // `load_global_feed_with_wot` already performs DB-merge + quorum relay fetch.
    load_global_feed_with_wot(until, None, 0, wot_only).await
}

pub async fn load_following_feed(
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
) -> Result<(FeedPage, bool), NostrBlueError> {
    let pubkey_str = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    log::info!(
        "Loading following feed for {} (until: {:?})",
        pubkey_str,
        until
    );
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let global = load_global_feed(until, None, 0).await?;
            return Ok((global, true));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    log::info!("User follows {} accounts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    let filter = build_following_feed_filter(
        authors.clone(),
        until,
        Timestamp::from(crate::platform::timestamp::now_secs()),
        cached_cursor,
    );
    log::info!(
        "Fetching events from {} followed accounts",
        filter.authors.as_ref().map(|a| a.len()).unwrap_or(0)
    );
    let fetch_result = fetch_following_via_outbox(&authors, &filter).await;
    match fetch_result {
        Ok(events) => {
            let raw_count = events.len();
            let page = feed_page_with_hydration(events, FeedRules::FOLLOWING).await;
            log::info!(
                "Loaded {} events (including reposts) from following feed via outbox",
                raw_count
            );
            log::info!(
                "After processing: {} feed items (raw: {}), page floor: {:?}",
                page.items.len(),
                raw_count,
                page.raw_floor
            );
            if page.items.is_empty() {
                log::info!("No posts from followed users, trying favorite relays");
                match try_feed_from_favorite_relays(&authors, until, FeedRules::FOLLOWING).await {
                    Ok(fallback) if !fallback.items.is_empty() => {
                        log::info!("Got {} items from favorite relays", fallback.items.len());
                        return Ok((fallback, false));
                    }
                    _ => {
                        return Ok((page, false));
                    }
                }
            }
            Ok((page, false))
        }
        Err(e) => {
            log::error!(
                "Failed to fetch following feed: {}, trying favorite relays before global fallback",
                e
            );
            match try_feed_from_favorite_relays(&authors, until, FeedRules::FOLLOWING).await {
                Ok(fallback) if !fallback.items.is_empty() => {
                    log::info!("Got {} items from favorite relays", fallback.items.len());
                    Ok((fallback, false))
                }
                _ => {
                    let global = load_global_feed(until, None, 0).await?;
                    Ok((global, true))
                }
            }
        }
    }
}
/// Fetch following-feed events using the reactive outbox planner (`A1`),
/// sending per-relay targeted author filters (split into volume-separated kind
/// legs when extra Home content types are enabled) so every followed author's
/// write relays are queried without hitting the SDK gossip `HashMap::extend` bug.
/// Merges instant local SDK DB rows (Web `nostr-sqlite` & Native `nostr-ndb`)
/// with the targeted relay fetch.
async fn fetch_following_via_outbox(
    authors: &[PublicKey],
    base_filter: &Filter,
) -> Result<Vec<nostr::event::Event>, NostrBlueError> {
    let leg_filters = split_filter_by_kind_legs(base_filter);
    if let Some(client) = nostr_client::get_client() {
        let plan =
            crate::stores::relay::coverage::plan_and_connect_follow_outbox(&client, authors).await;
        if !plan.relay_authors.is_empty() {
            let mut merged: Vec<nostr::event::Event> = Vec::new();
            let mut seen = HashSet::new();
            if let Ok(db_events) =
                nostr_client::query_db_multi(leg_filters.clone()).await
            {
                for ev in db_events {
                    if seen.insert(ev.id) {
                        merged.push(ev);
                    }
                }
            }
            let is_pagination = base_filter.until.is_some();
            let per_relay_lim =
                adaptive_per_relay_limit(plan.relay_authors.len(), is_pagination);
            let max_events = if is_pagination { 400 } else { 300 };
            let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = plan
                .relay_authors
                .into_iter()
                .map(|(url, assigned)| {
                    let per_relay_legs: Vec<Filter> = leg_filters
                        .iter()
                        .map(|leg| {
                            let mut f = leg.clone();
                            f.authors = Some(assigned.iter().copied().collect());
                            f.limit = Some(per_relay_lim);
                            f
                        })
                        .collect();
                    (url, per_relay_legs)
                })
                .collect();
            match nostr_client::fetch_events_quorum_targeted(
                &client,
                targets,
                Duration::from_secs(10),
                max_events,
                Duration::from_millis(800),
            )
            .await
            {
                Ok(relay_events) => {
                    for ev in relay_events {
                        if seen.insert(ev.id) {
                            merged.push(ev);
                        }
                    }
                    return Ok(merged);
                }
                Err(_) if !merged.is_empty() => return Ok(merged),
                Err(e) => return Err(NostrBlueError::Other(e)),
            }
        }
    }
    nostr_client::fetch_events_db_merge(base_filter.clone(), Duration::from_secs(10))
        .await
        .map_err(NostrBlueError::Other)
}

async fn try_feed_from_favorite_relays(
    authors: &[PublicKey],
    until: Option<u64>,
    rules: FeedRules,
) -> Result<FeedPage, NostrBlueError> {
    let favorite_urls = {
        use dioxus::prelude::ReadableExt;
        let relays = crate::stores::relay::nip65::FAVORITE_RELAYS.peek().clone();
        if relays.is_empty() {
            crate::stores::relay::nip65::default_favorite_relays()
        } else {
            relays
        }
    };
    let relay_urls: Vec<nostr::types::url::RelayUrl> = favorite_urls
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    if relay_urls.is_empty() || authors.is_empty() {
        return Ok(FeedPage::default());
    }
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return Ok(FeedPage::default()),
    };
    let filter = build_following_feed_filter(
        authors.to_vec(),
        until,
        Timestamp::from(crate::platform::timestamp::now_secs()),
        None,
    );
    let legs = split_filter_by_kind_legs(&filter);
    let targets: Vec<_> = relay_urls
        .into_iter()
        .map(|u| (u, legs.clone()))
        .collect();
    match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(targets),
        crate::stores::nostr_client::FetchProfile::Slow,
    )
    .await
    {
        Ok(events) => Ok(feed_page_with_hydration(events, rules).await),
        Err(e) => {
            log::warn!("Favorite relay feed fetch failed: {}", e);
            Ok(FeedPage::default())
        }
    }
}

/// Per-relay pagination page: fold inputs (one per relay that carried a
/// REQ this page) plus the classified cross-relay union page.
#[derive(Debug, Default)]
pub struct PerRelayPage {
    /// `(relay, raw floor of its deliveries, settled at EOSE, handshake
    /// consumed >2/3 of the page budget, delivered >= filter limit)` — the
    /// inputs `RelayCursorSet::fold_page_with_density` consumes.
    pub folds: Vec<(RelayUrl, Option<u64>, bool, bool, bool)>,
    pub page: FeedPage,
}

/// Shared per-relay fetch: one filter per relay (its own `until` and assigned
/// outbox author subset), author defense filter applied *before* computing
/// `floor` and `at_limit`, cross-relay dedup, and single dynamic classification.
async fn fetch_feed_page_per_relay(
    rules: FeedRules,
    per_relay_targets: &[(RelayUrl, Vec<PublicKey>, Option<u64>)],
    build_filter: impl Fn(&[PublicKey], Option<u64>) -> Filter,
) -> Result<PerRelayPage, NostrBlueError> {
    let client = nostr_client::get_client()
        .ok_or(NostrBlueError::ClientNotInitialized)?;
    let mut relay_author_sets: HashMap<RelayUrl, HashSet<PublicKey>> =
        HashMap::with_capacity(per_relay_targets.len());
    let mut primary_targets: Vec<(RelayUrl, Filter)> = Vec::with_capacity(per_relay_targets.len());
    let mut extra_leg_targets: Vec<(RelayUrl, Vec<Filter>)> = Vec::new();
    for (url, authors, until) in per_relay_targets {
        if authors.is_empty() {
            continue;
        }
        relay_author_sets.insert(url.clone(), authors.iter().copied().collect());
        let base_filter = build_filter(authors, *until);
        let mut legs = split_filter_by_kind_legs(&base_filter);
        if let Some(primary) = legs.first().cloned() {
            primary_targets.push((url.clone(), primary));
            if legs.len() > 1 {
                legs.remove(0);
                extra_leg_targets.push((url.clone(), legs));
            }
        }
    }
    if primary_targets.is_empty() {
        return Ok(PerRelayPage::default());
    }
    let target_limits: HashMap<RelayUrl, usize> = primary_targets
        .iter()
        .filter_map(|(url, filter)| filter.limit.map(|l| (url.clone(), l)))
        .collect();
    let primary_fut =
        nostr_client::fetch_page_per_relay(&client, primary_targets, Duration::from_secs(10));
    let extra_fut = async {
        if extra_leg_targets.is_empty() {
            Vec::new()
        } else {
            nostr_client::fetch_events_quorum_targeted(
                &client,
                extra_leg_targets,
                Duration::from_secs(8),
                300,
                Duration::from_millis(600),
            )
            .await
            .unwrap_or_default()
        }
    };
    let (results, extra_events) = futures::future::join(primary_fut, extra_fut).await;
    let mut folds = Vec::with_capacity(results.len());
    let mut seen: HashSet<nostr::event::EventId> = HashSet::new();
    let mut union = Vec::new();
    let mut total_matched = 0usize;
    for result in results {
        // Defense-in-depth: filter out off-author events BEFORE computing
        // `floor` and `at_limit` so relays ignoring the authors filter cannot
        // poison this relay's pagination cursor or exhaustion verdict.
        let allowed_authors = relay_author_sets.get(&result.url);
        let matched: Vec<nostr::event::Event> = result
            .events
            .into_iter()
            .filter(|ev| allowed_authors.is_none_or(|set| set.contains(&ev.pubkey)))
            .collect();
        let matched_count = matched.len();
        total_matched += matched_count;
        let at_limit = target_limits
            .get(&result.url)
            .is_some_and(|&lim| lim > 0 && matched_count >= lim);
        let floor = matched.iter().map(|e| e.created_at.as_secs()).min();
        for event in matched {
            if seen.insert(event.id) {
                union.push(event);
            }
        }
        folds.push((result.url, floor, result.settled, result.handshake_slow, at_limit));
    }
    if !extra_events.is_empty() {
        let all_allowed: HashSet<PublicKey> = relay_author_sets
            .values()
            .flat_map(|set| set.iter().copied())
            .collect();
        for event in extra_events {
            if (all_allowed.is_empty() || all_allowed.contains(&event.pubkey))
                && seen.insert(event.id)
            {
                union.push(event);
            }
        }
    }
    log::info!(
        "Per-relay page: {} relays ({} settled), {} matched -> {} unique events",
        folds.len(),
        folds.iter().filter(|(_, _, settled, _, _)| *settled).count(),
        total_matched,
        union.len()
    );
    Ok(PerRelayPage {
        folds,
        page: feed_page_with_hydration(union, rules).await,
    })
}

/// Resolve the followed-author set for the per-relay following loaders.
/// Errors defer to the Phase-1 union loader (which owns the global-feed
/// fallback chain).
pub(super) async fn following_authors() -> Result<Vec<PublicKey>, NostrBlueError> {
    let pubkey_str = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    let contacts = nostr_client::fetch_contacts(pubkey_str).await.map_err(|e| {
        log::warn!("Per-relay pagination: failed to fetch contacts: {}", e);
        NostrBlueError::Other(format!("Failed to fetch contacts: {}", e))
    })?;
    let authors: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if authors.is_empty() {
        return Err(NostrBlueError::Other("No followed accounts".to_string()));
    }
    Ok(authors)
}

/// Phase-2 per-relay variant of `load_following_feed` for pagination:
/// every outbox & read relay gets its own assigned author subset and `until`
/// cursor, and the page reports per-relay fold inputs.
pub async fn load_following_feed_per_relay(
    per_relay_targets: &[(RelayUrl, Vec<PublicKey>, Option<u64>)],
) -> Result<PerRelayPage, NostrBlueError> {
    log::info!(
        "Per-relay following page: {} targeted outbox/read relays",
        per_relay_targets.len(),
    );
    let relay_count = per_relay_targets.len();
    let now = Timestamp::from(crate::platform::timestamp::now_secs());
    fetch_feed_page_per_relay(FeedRules::FOLLOWING, per_relay_targets, |authors, until| {
        // Per-relay backward walks use `until` + `limit` WITHOUT a `since` floor
        // so `RelayCursorSet`'s empty-EOSE exhaustion rule is genuinely gap-proof
        // across quiet periods older than 24h.
        let limit = adaptive_per_relay_limit(relay_count, until.is_some());
        let mut filter = Filter::new()
            .kinds(feed_kinds())
            .authors(authors.to_vec())
            .limit(limit);
        if let Some(until_ts) = until {
            filter = filter.until(Timestamp::from(until_ts));
        } else {
            let window = adaptive_since_window(authors.len());
            let adaptive_since = now.as_secs().saturating_sub(window);
            if let Some(since) = resolve_since(adaptive_since, None) {
                filter = filter.since(Timestamp::from(since));
            }
        }
        filter
    })
    .await
}

/// Phase-2 per-relay variant of `load_following_with_replies`.
pub async fn load_following_with_replies_per_relay(
    per_relay_targets: &[(RelayUrl, Vec<PublicKey>, Option<u64>)],
) -> Result<PerRelayPage, NostrBlueError> {
    let relay_count = per_relay_targets.len();
    fetch_feed_page_per_relay(
        FeedRules::FOLLOWING_WITH_REPLIES,
        per_relay_targets,
        |authors, until| {
            let limit = adaptive_per_relay_limit(relay_count, until.is_some());
            let mut filter = Filter::new()
                .kinds(feed_kinds())
                .authors(authors.to_vec())
                .limit(limit);
            if let Some(until_ts) = until {
                filter = filter.until(Timestamp::from(until_ts));
            } else {
                let window = adaptive_since_window(authors.len());
                let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(window);
                if let Some(since) = resolve_since(adaptive_since, None) {
                    filter = filter.since(Timestamp::from(since));
                }
            }
            filter
        },
    )
    .await
}

/// Phase-2 per-relay variant of `load_people_list_feed`.
pub async fn load_people_list_feed_per_relay(
    per_relay_targets: &[(RelayUrl, Vec<PublicKey>, Option<u64>)],
) -> Result<PerRelayPage, NostrBlueError> {
    let relay_count = per_relay_targets.len();
    fetch_feed_page_per_relay(FeedRules::BROADCAST, per_relay_targets, |authors, until| {
        let limit = adaptive_per_relay_limit(relay_count, until.is_some());
        let mut filter = Filter::new()
            .kinds(feed_kinds())
            .authors(authors.to_vec())
            .limit(limit);
        if let Some(until_ts) = until {
            filter = filter.until(Timestamp::from(until_ts));
        } else {
            let window = adaptive_since_window(authors.len());
            let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(window);
            if let Some(since) = resolve_since(adaptive_since, None) {
                filter = filter.since(Timestamp::from(since));
            }
        }
        filter
    })
    .await
}

/// Map a streamed event to a top-level Following-feed item via the dynamic
/// classifier (honoring Home content-type toggles, dropping replies,
/// unwrapping reposts, keeping topic roots).
fn following_stream_event_to_item(
    event: &nostr::event::Event,
    rules: &DynamicFeedRules,
) -> Option<FeedItem> {
    classify_event_dynamic(event, rules)
}

/// Dropped-repost accumulator for one streaming pass: NIP-18 reposts whose
/// content doesn't embed the original (classifier drop), deduped by
/// referenced original id. Hydrated after the stream completes.
#[derive(Default)]
struct DroppedReposts {
    refs: std::collections::HashSet<nostr::event::EventId>,
    events: Vec<nostr::event::Event>,
}

impl DroppedReposts {
    fn push(&mut self, event: nostr::event::Event, ref_id: nostr::event::EventId) {
        if self.refs.insert(ref_id) {
            self.events.push(event);
        }
    }
}

/// Stream one following-feed batch into `all_items`, deduping via `seen_ids`
/// and forwarding each accepted item to `on_batch`. Reposts the classifier
/// drops (empty `content`, original referenced only by `e` tag) accumulate
/// into `dropped` for post-stream hydration.
#[allow(clippy::too_many_arguments)]
async fn stream_following_batch<F>(
    filter: Filter,
    rules: &DynamicFeedRules,
    timeout: Duration,
    all_items: &mut Vec<FeedItem>,
    seen_ids: &mut std::collections::HashSet<nostr::event::EventId>,
    dropped: &mut DroppedReposts,
    on_batch: &mut F,
) -> Result<(), NostrBlueError>
where
    F: FnMut(Vec<FeedItem>),
{
    nostr_client::stream_events_immediate(filter, timeout, |event| {
        if let Some(feed_item) = following_stream_event_to_item(&event, rules) {
            if seen_ids.insert(feed_item.event().id) {
                all_items.push(feed_item.clone());
                on_batch(vec![feed_item]);
            }
        } else if rules.content_types.reposts
            && let Some(ref_id) = crate::utils::repost::repost_original_ref(&event)
        {
            dropped.push(event, ref_id);
        }
    })
    .await
    .map(|_| ())
}

pub async fn load_following_feed_streaming<F>(
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
    mut on_batch: F,
) -> Result<(FeedPage, bool), NostrBlueError>
where
    F: FnMut(Vec<FeedItem>),
{
    use std::collections::HashSet;
    let pubkey_str = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    log::info!(
        "Loading following feed (streaming) for {} (until: {:?})",
        pubkey_str,
        until
    );
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let global = load_global_feed(until, None, 0).await?;
            return Ok((global, true));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    log::info!("User follows {} accounts, streaming posts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    let content_types = current_home_content_types();
    let rules = DynamicFeedRules::for_home(FeedRules::FOLLOWING, content_types);
    let filter = build_following_feed_filter(
        authors.clone(),
        until,
        Timestamp::from(crate::platform::timestamp::now_secs()),
        cached_cursor,
    );
    let leg_filters = split_filter_by_kind_legs(&filter);
    let mut all_items: Vec<FeedItem> = Vec::new();
    let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut dropped = DroppedReposts::default();

    // Unified SDK DB pre-step across ALL platforms (Web `nostr-sqlite` &
    // Native `nostr-ndb`) for instant first paint before relays respond.
    {
        let db_legs: Vec<Filter> = leg_filters
            .iter()
            .map(|f| f.clone().limit(DB_FEED_LIMIT))
            .collect();
        if let Ok(db_events) = nostr_client::query_db_multi(db_legs).await
            && !db_events.is_empty()
        {
            if rules.content_types.reposts {
                for repost in
                    crate::feeds::repost_hydration::select_hydration_candidates(&db_events)
                {
                    if let Some(ref_id) = crate::utils::repost::repost_original_ref(&repost) {
                        dropped.push(repost, ref_id);
                    }
                }
            }
            let db_items = classify_events_dynamic(db_events, &rules);
            log::info!("local DB pre-step: {} items for following feed", db_items.len());
            for item in &db_items {
                seen_ids.insert(item.event().id);
            }
            if !db_items.is_empty() {
                on_batch(db_items.clone());
                all_items = db_items;
            }
        }
    }

    // Stream the primary note/repost leg immediately for progressive paint,
    // and fetch any enabled extra kind legs (Media / Long-form) via outbox so
    // bursty kind-1 traffic never crowds them out.
    let primary_leg = leg_filters.first().cloned().unwrap_or_else(|| filter.clone());
    let stream_result = stream_following_batch(
        primary_leg.clone(),
        &rules,
        Duration::from_secs(10),
        &mut all_items,
        &mut seen_ids,
        &mut dropped,
        &mut on_batch,
    )
    .await;
    if let Err(e) = stream_result {
        log::error!(
            "Failed to stream following feed: {}, falling back to global",
            e
        );
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }

    if leg_filters.len() > 1 {
        let extra_futs = leg_filters.iter().skip(1).map(|extra| {
            nostr_client::fetch_events_db_merge(extra.clone(), Duration::from_secs(8))
        });
        for extra_events in futures::future::join_all(extra_futs).await.into_iter().flatten() {
            let mut extra_batch = Vec::new();
            for ev in extra_events {
                if let Some(item) = classify_event_dynamic(&ev, &rules)
                    && seen_ids.insert(item.event().id)
                {
                    all_items.push(item.clone());
                    extra_batch.push(item);
                }
            }
            if !extra_batch.is_empty() {
                on_batch(extra_batch);
            }
        }
    }

    if all_items.is_empty()
        && let Some(client) = nostr_client::get_client()
        && !crate::stores::relay::any_user_read_relay_connected(&client).await
    {
        log::info!(
            "Following stream empty with no user NIP-65 relays connected; waiting and retrying once"
        );
        crate::stores::relay::wait_for_user_read_relay_connected(
            &client,
            Duration::from_secs(5),
            "following_feed_retry",
        )
        .await;
        let _ = stream_following_batch(
            primary_leg,
            &rules,
            Duration::from_secs(10),
            &mut all_items,
            &mut seen_ids,
            &mut dropped,
            &mut on_batch,
        )
        .await;
    }
    // NIP-18 e-tag-only reposts dropped during the NDB pre-step / stream:
    // hydrate their originals in one bounded fetch so they join the page —
    // without this the feed cursor stays pinned below them and every load
    // re-fetches and re-drops them.
    if !dropped.events.is_empty() {
        let hydrated = crate::feeds::repost_hydration::hydrate_repost_batch_filtered(
            std::mem::take(&mut dropped.events),
            Some(&rules),
        )
        .await;
        let mut hydrated_count = 0usize;
        for item in hydrated {
            if seen_ids.insert(item.event().id) {
                all_items.push(item.clone());
                on_batch(vec![item]);
                hydrated_count += 1;
            }
        }
        if hydrated_count > 0 {
            log::info!(
                "Hydrated {} e-tag-only repost(s) after following stream",
                hydrated_count
            );
        }
    }
    if all_items.is_empty() {
        log::info!("No posts from followed users via streaming");
        return Ok((FeedPage::default(), false));
    }
    all_items.sort_compact_by_key(|item| std::cmp::Reverse(item.sort_timestamp()));
    log::info!("Streaming complete: {} feed items", all_items.len());
    // Initial-load path: `raw_floor` is a pagination concern (the cursor
    // session starts from the first pagination page's floor), so it stays
    // `None` here.
    let raw_count = all_items.len();
    Ok((
        FeedPage {
            items: all_items,
            raw_floor: None,
            raw_count,
            added_relays: Vec::new(),
        },
        false,
    ))
}

pub async fn load_following_with_replies(
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
) -> Result<(FeedPage, bool), NostrBlueError> {
    let pubkey_str = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    log::info!(
        "Loading following feed with replies for {} (until: {:?})",
        pubkey_str,
        until
    );
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let global = load_global_feed(until, None, 0).await?;
            return Ok((global, true));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    log::info!("User follows {} accounts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let global = load_global_feed(until, None, 0).await?;
        return Ok((global, true));
    }
    let limit = if until.is_some() {
        PAGINATION_LIMIT
    } else {
        FEED_LIMIT
    };
    let mut filter = Filter::new()
        .kinds(feed_kinds())
        .authors(authors.clone())
        .limit(limit);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    } else {
        let window = adaptive_since_window(authors.len());
        let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(window);
        if let Some(since) = resolve_since(adaptive_since, cached_cursor) {
            filter = filter.since(Timestamp::from(since));
        }
    }
    log::info!(
        "Fetching all events (including replies and reposts) from {} followed accounts",
        filter.authors.as_ref().map(|a| a.len()).unwrap_or(0)
    );
    let fetch_result = fetch_following_via_outbox(&authors, &filter).await;
    match fetch_result {
        Ok(events) => {
            let raw_count = events.len();
            let page =
                feed_page_with_hydration(events, FeedRules::FOLLOWING_WITH_REPLIES).await;
            log::info!(
                "Loaded {} events (including replies and reposts) from following feed via outbox",
                raw_count
            );
            log::info!(
                "After processing: {} feed items (raw: {}), page floor: {:?}",
                page.items.len(),
                raw_count,
                page.raw_floor
            );
            if page.items.is_empty() {
                log::info!(
                    "No events from followed users (incl replies), trying favorite relays"
                );
                match try_feed_from_favorite_relays(
                    &authors,
                    until,
                    FeedRules::FOLLOWING_WITH_REPLIES,
                )
                .await
                {
                    Ok(fallback) if !fallback.items.is_empty() => {
                        log::info!("Got {} items from favorite relays", fallback.items.len());
                        return Ok((fallback, false));
                    }
                    _ => {
                        return Ok((page, false));
                    }
                }
            }
            Ok((page, false))
        }
        Err(e) => {
            log::error!(
                "Failed to fetch following feed with replies: {}, trying favorite relays before global fallback",
                e
            );
            match try_feed_from_favorite_relays(
                &authors,
                until,
                FeedRules::FOLLOWING_WITH_REPLIES,
            )
            .await
            {
                Ok(fallback) if !fallback.items.is_empty() => {
                    log::info!("Got {} items from favorite relays", fallback.items.len());
                    Ok((fallback, false))
                }
                _ => {
                    let global = load_global_feed(until, None, 0).await?;
                    Ok((global, true))
                }
            }
        }
    }
}

pub async fn load_global_feed(
    until: Option<u64>,
    cached_cursor: Option<u64>,
    cached_count: usize,
) -> Result<FeedPage, NostrBlueError> {
    load_global_feed_with_wot(until, cached_cursor, cached_count, false).await
}

pub async fn load_global_feed_with_wot(
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
    wot_only: bool,
) -> Result<FeedPage, NostrBlueError> {
    log::info!(
        "Loading global feed (until: {:?}, wot_only: {})...",
        until,
        wot_only
    );
    let filter = build_global_feed_filter(until, cached_cursor);
    let legs = split_filter_by_kind_legs(&filter);
    log::info!("Fetching global events across {} kind leg(s)", legs.len());
    let leg_futs = legs.into_iter().map(|leg| {
        nostr_client::fetch_events_db_merge(leg, Duration::from_secs(10))
    });
    let results = futures::future::join_all(leg_futs).await;
    let mut events = Vec::new();
    let mut seen = HashSet::new();
    let mut last_err = None;
    for res in results {
        match res {
            Ok(batch) => {
                for ev in batch {
                    if seen.insert(ev.id) {
                        events.push(ev);
                    }
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    if events.is_empty()
        && let Some(e) = last_err
    {
        log::error!("Failed to fetch events: {}", e);
        return Err(NostrBlueError::Other(format!("Failed to load feed: {}", e)));
    }
    log::info!("Loaded {} global events", events.len());
    let raw_count = events.len();
    let raw_floor = events.iter().map(|e| e.created_at.as_secs()).min();
    let filtered: Vec<_> = events
        .into_iter()
        .filter(|ev| {
            let pk = ev.pubkey.to_hex();
            let trusted = nostr_client::is_following_cached(&pk)
                || crate::stores::social::wot_store::is_known_or_trusted(&pk);
            crate::stores::social::content_policy::check_broadcast_spam(ev, trusted)
                == nostrblue_protocol::anti_spam::SpamVerdict::Clean
        })
        .collect();
    let mut dynamic = DynamicFeedRules::for_home(FeedRules::BROADCAST, current_home_content_types());
    dynamic.wot_only = wot_only;
    let mut page = feed_page_with_hydration_rules(filtered, dynamic).await;
    page.raw_count = raw_count;
    if raw_floor.is_some() {
        page.raw_floor = raw_floor;
    }
    Ok(page)
}


/// The authors a page puts on screen — a post's, and a repost's both the
/// original author's and the reposter's — sorted and deduplicated.
pub fn author_pubkeys(feed_items: &[FeedItem]) -> Vec<PublicKey> {
    let mut pubkeys = Vec::new();
    for item in feed_items {
        match item {
            FeedItem::OriginalPost(event) => {
                pubkeys.push(event.pubkey);
            }
            FeedItem::Repost {
                original,
                reposted_by,
                ..
            } => {
                pubkeys.push(original.pubkey);
                pubkeys.push(*reposted_by);
            }
            FeedItem::Composite {
                underlying,
                reposts,
                ..
            } => {
                pubkeys.push(underlying.pubkey);
                for r in reposts {
                    pubkeys.push(r.by);
                }
            }
        }
    }
    pubkeys.sort();
    pubkeys.dedup();
    pubkeys
}

/// Prefetch the metadata of a page's authors.
pub async fn prefetch_author_metadata(feed_items: &[FeedItem]) {
    use crate::utils::profile_prefetch;
    let pubkeys = author_pubkeys(feed_items);
    // Update the global feed-pubkey set for the periodic sweep safety net.
    {
        let pk_set: HashSet<String> = pubkeys.iter().map(|pk| pk.to_hex()).collect();
        *crate::stores::profiles::RECENT_FEED_PUBKEYS.write() = pk_set;
    }
    profile_prefetch::prefetch_pubkeys(pubkeys).await;
}

pub async fn load_people_list_feed(
    list: &UserList,
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
) -> Result<FeedPage, NostrBlueError> {
    log::info!(
        "Loading people list feed for '{}' (until: {:?}, cursor: {:?})",
        list.name,
        until,
        cached_cursor
    );
    let members = get_all_list_members(&list.event).await.map_err(|e| {
        log::error!("Failed to get list members: {}", e);
        NostrBlueError::Other(format!("Failed to decrypt list members: {}", e))
    })?;
    if members.is_empty() {
        log::warn!(
            "People list '{}' has no members - check if private decryption failed",
            list.name
        );
        return Ok(FeedPage::default());
    }
    log::info!("People list '{}' has {} members", list.name, members.len());
    let member_count = members.len();
    let limit = if until.is_some() {
        PAGINATION_LIMIT
    } else {
        FEED_LIMIT
    };
    let mut filter = Filter::new()
        .kinds(feed_kinds())
        .authors(members.clone())
        .limit(limit);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    } else {
        let window = adaptive_since_window(member_count);
        let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(window);
        if let Some(since) = resolve_since(adaptive_since, cached_cursor) {
            filter = filter.since(Timestamp::from(since));
        }
    }
    let legs = split_filter_by_kind_legs(&filter);
    let leg_futs = legs.into_iter().map(|leg| {
        nostr_client::fetch_events_db_merge(leg, Duration::from_secs(10))
    });
    let mut events = Vec::new();
    let mut seen = HashSet::new();
    let mut last_err = None;
    for res in futures::future::join_all(leg_futs).await {
        match res {
            Ok(batch) => {
                for ev in batch {
                    if seen.insert(ev.id) {
                        events.push(ev);
                    }
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    if events.is_empty()
        && let Some(e) = last_err
    {
        log::error!(
            "Failed to fetch events for people list '{}': {}",
            list.name,
            e
        );
        return Err(NostrBlueError::Other(format!("Failed to load feed: {}", e)));
    }
    log::info!(
        "Loaded {} events from people list '{}'",
        events.len(),
        list.name
    );
    Ok(feed_page_with_hydration(events, FeedRules::BROADCAST).await)
}

pub async fn load_relay_feed(
    relay_urls: Vec<String>,
    until: Option<u64>,
    cached_cursor: Option<u64>,
    _cached_count: usize,
    wot_only: bool,
) -> Result<FeedPage, NostrBlueError> {
    log::info!("Loading relay feed from {} relays (until: {:?}, cursor: {:?})", relay_urls.len(), until, cached_cursor);
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return Err(NostrBlueError::Other("Client not initialized".to_string())),
    };
    // Subscription targets, GOSSIP-only: a READ member inherits every
    // pool-wide subscription, and the default READ|WRITE membership check
    // used here missed GOSSIP-only members (re-adding READ on top of them).
    let members: std::collections::HashSet<nostr::types::url::RelayUrl> =
        client.relays().all().await.into_keys().collect();
    let diff = crate::stores::relay::room_relays::diff_pool_membership(&relay_urls, &members);
    let mut newly_added: Vec<String> = Vec::with_capacity(diff.to_add.len());
    for relay_url in &diff.to_add {
        match client
            .add_relay(relay_url.clone())
            .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
            .await
        {
            Ok(true) => newly_added.push(relay_url.to_string()),
            Ok(false) => {}
            Err(e) => {
                log::warn!("Failed to add relay feed relay {}: {}", relay_url, e);
            }
        }
    }
    for relay_url in &diff.targets {
        if let Err(e) = client.connect_relay(relay_url.clone()).await {
            log::warn!("Failed to connect relay {}: {}", relay_url, e);
        }
    }
    let mut filter = Filter::new().kinds(feed_kinds()).limit(RELAY_FEED_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    } else {
        let adaptive_since = crate::platform::timestamp::now_secs().saturating_sub(86400);
        if let Some(since) = resolve_since(adaptive_since, cached_cursor) {
            filter = filter.since(Timestamp::from(since));
        }
    }
    let legs = split_filter_by_kind_legs(&filter);
    let targets: Vec<(RelayUrl, Vec<Filter>)> = diff
        .targets
        .into_iter()
        .map(|url| (url, legs.clone()))
        .collect();
    let max_events = if until.is_some() { 400 } else { 300 };
    let fetched = nostr_client::fetch_events_quorum_targeted(
        &client,
        targets,
        Duration::from_secs(10),
        max_events,
        Duration::from_millis(800),
    )
    .await;
    match fetched {
        Ok(events) => {
            log::info!("Relay feed: received {} events", events.len());
            let raw_count = events.len();
            let raw_floor = events.iter().map(|e| e.created_at.as_secs()).min();
            let filtered: Vec<_> = events
                .into_iter()
                .filter(|ev| {
                    let pk = ev.pubkey.to_hex();
                    let trusted = nostr_client::is_following_cached(&pk)
                        || crate::stores::social::wot_store::is_known_or_trusted(&pk);
                    crate::stores::social::content_policy::check_broadcast_spam(ev, trusted)
                        == nostrblue_protocol::anti_spam::SpamVerdict::Clean
                })
                .collect();
            let mut dynamic =
                DynamicFeedRules::for_home(FeedRules::BROADCAST, current_home_content_types());
            dynamic.wot_only = wot_only;
            let mut page = feed_page_with_hydration_rules(filtered, dynamic).await;
            page.raw_count = raw_count;
            if raw_floor.is_some() {
                page.raw_floor = raw_floor;
            }
            page.added_relays = newly_added;
            Ok(page)
        }
        Err(e) => {
            for url in &newly_added {
                let _ = client.remove_relay(url.as_str()).force().await;
            }
            log::error!("Failed to fetch relay feed: {}", e);
            Err(NostrBlueError::Other(format!(
                "Failed to load relay feed: {}",
                e
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys};

    fn test_post(secs: u64, content: &str) -> FeedItem {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, content)
            .custom_created_at(Timestamp::from(secs))
            .finalize(&keys)
            .expect("signed test note");
        FeedItem::original(event)
    }

    fn test_author() -> PublicKey {
        Keys::generate().public_key()
    }

    #[test]
    fn exclusive_cursor_returns_timestamp() {
        let item = test_post(10, "hello");
        assert_eq!(exclusive_pagination_cursor(Some(&item)), Some(10));
    }

    #[test]
    fn following_filter_initial_load_uses_adaptive_window() {
        let now = Timestamp::from(200_000);
        let author = test_author();

        let filter = build_following_feed_filter(vec![author], None, now, None);

        assert_eq!(filter.authors.as_ref().map(|a| a.len()), Some(1));
        assert_eq!(filter.limit, Some(FEED_LIMIT));
        assert_eq!(
            filter.since,
            Some(now - Duration::from_secs(adaptive_since_window(1)))
        );
        assert_eq!(filter.until, None);
    }

    #[test]
    fn following_filter_paginated_load_omits_since_floor() {
        let now = Timestamp::from(200_000);
        let author = test_author();

        let filter = build_following_feed_filter(vec![author], Some(10_000_000), now, None);

        assert_eq!(filter.authors.as_ref().map(|a| a.len()), Some(1));
        assert_eq!(filter.limit, Some(PAGINATION_LIMIT));
        assert_eq!(filter.until, Some(Timestamp::from(10_000_000)));
        assert_eq!(filter.since, None);
    }

    #[test]
    fn following_filter_paginated_load_many_authors_omits_since() {
        let now = Timestamp::from(200_000);
        let authors: Vec<PublicKey> = (0..200).map(|_| test_author()).collect();

        let filter = build_following_feed_filter(authors, Some(1_000_000), now, None);

        assert_eq!(filter.until, Some(Timestamp::from(1_000_000)));
        assert_eq!(filter.since, None);
    }

    #[test]
    fn global_filter_paginated_load_omits_since_floor() {
        let filter = build_global_feed_filter(Some(500_000), None);

        assert_eq!(filter.until, Some(Timestamp::from(500_000)));
        assert_eq!(filter.since, None);
        assert_eq!(filter.limit, Some(PAGINATION_LIMIT));
    }

    #[test]
    fn global_filter_initial_load_keeps_feed_limit() {
        let filter = build_global_feed_filter(None, None);

        assert_eq!(filter.until, None);
        assert_eq!(filter.limit, Some(FEED_LIMIT));
    }

    fn test_event(kind: Kind, secs: u64, content: &str, tags: Vec<nostr::event::Tag>) -> nostr::event::Event {
        let keys = Keys::generate();
        EventBuilder::new(kind, content)
            .tags(tags)
            .custom_created_at(Timestamp::from(secs))
            .finalize(&keys)
            .expect("signed test event")
    }

    #[test]
    fn feed_page_records_raw_floor_before_classification() {
        use nostr::event::EventId;
        use nostr::nips::nip10::{Marker, Nip10Tag};
        // A thread reply at t=100 (dropped by FOLLOWING rules) and a
        // top-level post at t=300 (kept): the raw floor must still be 100 —
        // classified-away events bound the next page's cursor too.
        let reply_tag = nostr::event::Tag::from(Nip10Tag::Event {
            id: EventId::from_slice(&[1u8; 32]).expect("valid id"),
            relay_hint: None,
            marker: Some(Marker::Root),
            public_key: None,
        });
        let events = vec![
            test_event(Kind::TextNote, 300, "post", vec![]),
            test_event(Kind::TextNote, 100, "reply", vec![reply_tag]),
        ];

        let page = FeedPage::from_events(events, FeedRules::FOLLOWING);

        assert_eq!(page.raw_floor, Some(100));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].sort_timestamp().as_secs(), 300);
    }

    #[test]
    fn feed_page_empty_events_yield_no_floor() {
        let page = FeedPage::from_events(Vec::new(), FeedRules::FOLLOWING);
        assert_eq!(page.raw_floor, None);
        assert!(page.items.is_empty());
    }

    #[test]
    fn pagination_since_floor_saturates_at_zero() {
        assert_eq!(pagination_since_floor(1_000, None), 0);
        assert_eq!(pagination_since_floor(1_000, Some(0)), 0);
    }

    #[test]
    fn pagination_since_floor_uses_max_of_window_and_adaptive() {
        // Author-scoped: max(24h, adaptive)
        assert_eq!(pagination_since_floor(10 * 86400, Some(5)), 3 * 86400);
        assert_eq!(pagination_since_floor(10 * 86400, Some(500)), 9 * 86400);
        // Unscoped: fixed 24h
        assert_eq!(pagination_since_floor(10 * 86400, None), 9 * 86400);
    }

    #[test]
    fn merge_paginated_feed_items_dedupes_and_sorts_descending() {
        let newest = test_post(200, "newest");
        let middle = test_post(150, "middle");
        let existing = vec![newest.clone(), middle.clone()];
        let fetched = vec![middle, test_post(125, "older"), test_post(175, "between")];

        let (merged, unique, existing_mutated, next_cursor) =
            merge_paginated_feed_items(existing, fetched);

        assert!(!existing_mutated);
        assert_eq!(unique.len(), 2);
        let timestamps: Vec<u64> = merged
            .iter()
            .map(|item| item.sort_timestamp().as_secs())
            .collect();
        assert_eq!(timestamps, vec![200, 175, 150, 125]);
        assert_eq!(next_cursor, Some(124));
    }

    #[test]
    fn duplicate_boundary_item_advances_cursor() {
        let boundary = test_post(100, "boundary");
        let existing = vec![test_post(120, "fresh"), boundary.clone()];
        let fetched = vec![boundary, test_post(90, "older")];

        let (merged, unique, existing_mutated, next_cursor) =
            merge_paginated_feed_items(existing, fetched);

        assert!(!existing_mutated);

        assert_eq!(unique.len(), 1);
        let timestamps: Vec<u64> = merged
            .iter()
            .map(|item| item.sort_timestamp().as_secs())
            .collect();
        assert_eq!(timestamps, vec![120, 100, 90]);
        assert_eq!(next_cursor, Some(89));
    }

    #[test]
    fn adaptive_since_window_scales_with_author_count() {
        assert_eq!(adaptive_since_window(0), 7 * 86400);
        assert_eq!(adaptive_since_window(10), 7 * 86400);
        assert_eq!(adaptive_since_window(11), 5 * 86400);
        assert_eq!(adaptive_since_window(30), 5 * 86400);
        assert_eq!(adaptive_since_window(31), 2 * 86400);
        assert_eq!(adaptive_since_window(150), 2 * 86400);
        assert_eq!(adaptive_since_window(151), 86400);
        assert_eq!(adaptive_since_window(1000), 86400);
    }

    #[test]
    fn adaptive_per_relay_limit_bounds_outbox_fanout() {
        // Initial load: (100 / relays).clamp(8, 25)
        assert_eq!(adaptive_per_relay_limit(0, false), 25);
        assert_eq!(adaptive_per_relay_limit(1, false), 25);
        assert_eq!(adaptive_per_relay_limit(4, false), 25);
        assert_eq!(adaptive_per_relay_limit(10, false), 10);
        assert_eq!(adaptive_per_relay_limit(25, false), 8);
        assert_eq!(adaptive_per_relay_limit(35, false), 8);

        // Pagination: (160 / relays).clamp(12, 35)
        assert_eq!(adaptive_per_relay_limit(0, true), 35);
        assert_eq!(adaptive_per_relay_limit(1, true), 35);
        assert_eq!(adaptive_per_relay_limit(4, true), 35);
        assert_eq!(adaptive_per_relay_limit(10, true), 16);
        assert_eq!(adaptive_per_relay_limit(25, true), 12);
        assert_eq!(adaptive_per_relay_limit(35, true), 12);
    }
}
