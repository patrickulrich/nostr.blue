//! Event fetching strategies
//!
//! Functions for fetching events from relays and database with various patterns:
//! - Aggregated (database first, relay background sync)
//! - Direct relay fetch (bypassing cache)
//! - Outbox routing (NIP-65 gossip)
//! - Connected-only fetch (fast, bypasses gossip discovery)
//! - Quorum-EOSE fetches: everything that matches ([`fetch_events_quorum`])
//!   or the newest version of one replaceable event
//!   ([`fetch_newest_with_quorum`]) — two exit policies, one cancellation guard
pub use super::signals::get_client;
use crate::stores::relay;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::time::Duration;

mod by_id;
mod outbox;
mod quorum;
#[cfg(test)]
mod tests;

pub use by_id::*;
pub use outbox::*;
pub use quorum::*;

/// Wait for at least one relay to be ready before fetching
pub(crate) async fn ensure_relays_ready(client: &Client) {
    relay::connection::ensure_relays_ready(client).await;
}
#[cfg(feature = "chess")]
pub(crate) async fn ensure_chess_relays_connected(client: &Client) {
    relay::connection::ensure_chess_relays_connected(client).await;
}
/// Query ONLY the local SDK database (zero network traffic, instant 0ms paint)
/// across all platforms (Web `nostr-sqlite`, Desktop/Android `nostr-ndb`).
/// Warms `event_cache` (`NOTES` + `ADDRESSABLES`) and triggers cache recovery
/// if a corruption-class storage error is observed.
pub async fn query_db(
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    query_db_with_client(&client, filter).await
}

/// Client-parameterized local SDK database query (instant, zero network traffic).
pub async fn query_db_with_client(
    client: &Client,
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    match client.database().query(filter).await {
        Ok(events) => {
            let vec: Vec<nostr::event::Event> = events.into_iter().collect();
            crate::stores::event_cache::warm_events_from_db(&vec);
            Ok(vec)
        }
        Err(e) => {
            let msg = e.to_string();
            if crate::utils::db_corruption::is_corruption_error(&msg) {
                log::warn!(
                    "Database query failed with corruption-class error: {msg} — scheduling cache recovery"
                );
                let recovery_error = msg.clone();
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "db_corruption_recovery",
                    async move {
                        crate::stores::publish_queue::processor::schedule_corruption_recovery(
                            &recovery_error,
                        )
                        .await;
                    },
                );
            }
            Err(msg)
        }
    }
}

/// Multi-filter local SDK database query (union deduplicated by `EventId`).
#[allow(dead_code)]
pub async fn query_db_multi(
    filters: Vec<Filter>,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for filter in filters {
        if let Ok(events) = query_db_with_client(&client, filter).await {
            for ev in events {
                if seen.insert(ev.id) {
                    out.push(ev);
                }
            }
        }
    }
    Ok(out)
}

/// Summary of a deduplicated multi-relay NIP-77 negentropy reconciliation.
#[derive(Debug, Clone, Default)]
pub struct DedupedSyncReport {
    pub local: usize,
    pub remote: usize,
    pub received: usize,
    pub sent: usize,
    pub send_failures: usize,
    pub succeeded: usize,
    pub failed: Vec<(RelayUrl, String)>,
}

/// Filter local database events into NIP-77 negentropy items safe for upload.
///
/// `nostr-sdk 0.45.8`'s `upload_neg_events` sends events directly without checking
/// NIP-70 `["-"]` protection, so callers running `SyncDirection::Up` or
/// `SyncDirection::Both` MUST build `.items(items)` through this guard to ensure
/// NIP-70 protected events and third-party events (when `author_guard` is `Some`)
/// are never re-broadcast.
pub fn filter_uploadable_negentropy_items(
    events: impl IntoIterator<Item = nostr::event::Event>,
    author_guard: Option<PublicKey>,
) -> Vec<(EventId, Timestamp)> {
    events
        .into_iter()
        .filter(|ev| !ev.is_protected() && author_guard.is_none_or(|pk| ev.pubkey == pk))
        .map(|ev| (ev.id, ev.created_at))
        .collect()
}

/// Reconcile a single `filter` against multiple target relays while querying
/// the local database **once** instead of once per relay.
///
/// Defaults to [`nostr_sdk::relay::SyncDirection::Down`]. For bidirectional or
/// upload reconciliation with NIP-70 and author guards, call
/// [`sync_filter_with_relays_with_direction`].
pub async fn sync_filter_with_relays_deduped(
    client: &Client,
    filter: Filter,
    targets: Vec<RelayUrl>,
    sync_opts: nostr_sdk::relay::SyncOptions,
    max_concurrency: usize,
) -> std::result::Result<DedupedSyncReport, String> {
    sync_filter_with_relays_with_direction(
        client,
        filter,
        targets,
        nostr_sdk::relay::SyncDirection::Down,
        None,
        sync_opts,
        max_concurrency,
    )
    .await
}

/// Reconcile a single `filter` against multiple target relays with an explicit
/// [`nostr_sdk::relay::SyncDirection`] and optional `upload_author_guard`.
///
/// Because `nostr-sdk 0.45.8` exposes no public getter on `SyncOptions::direction`
/// and does not exclude NIP-70 `["-"]` protected events in `upload_neg_events`,
/// `direction` is passed explicitly here:
/// - `SyncDirection::Down`: queries `database().negentropy_items(filter)` once
///   and requires `relay.capabilities().can_read()`.
/// - `SyncDirection::Up` / `SyncDirection::Both`: queries `database().query(filter)`
///   once, filters strictly via [`filter_uploadable_negentropy_items`] (`!ev.is_protected()`
///   and `upload_author_guard`), and requires BOTH `can_read()` and `can_write()`
///   (`READ|WRITE` or `GOSSIP`) so `READ`-only and `WRITE`-only relays never fail
///   mid-reconciliation.
pub async fn sync_filter_with_relays_with_direction(
    client: &Client,
    filter: Filter,
    targets: Vec<RelayUrl>,
    direction: nostr_sdk::relay::SyncDirection,
    upload_author_guard: Option<PublicKey>,
    sync_opts: nostr_sdk::relay::SyncOptions,
    max_concurrency: usize,
) -> std::result::Result<DedupedSyncReport, String> {
    use futures::stream::{self, StreamExt};
    use std::collections::HashSet;

    if targets.is_empty() {
        return Ok(DedupedSyncReport::default());
    }

    let sync_opts = sync_opts.direction(direction);
    let needs_upload = matches!(
        direction,
        nostr_sdk::relay::SyncDirection::Up | nostr_sdk::relay::SyncDirection::Both
    );

    let mut seen_targets: HashSet<RelayUrl> = HashSet::with_capacity(targets.len());
    let deduped_targets: Vec<RelayUrl> = targets
        .into_iter()
        .filter(|u| seen_targets.insert(u.clone()))
        .collect();

    let items: Vec<(EventId, Timestamp)> = if needs_upload {
        let events = client
            .database()
            .query(filter.clone())
            .await
            .map_err(|e| format!("database query for NIP-77 upload failed: {e}"))?;
        filter_uploadable_negentropy_items(events, upload_author_guard)
    } else {
        client
            .database()
            .negentropy_items(filter.clone())
            .await
            .map_err(|e| format!("negentropy_items failed: {e}"))?
    };

    let mut pool_relays = client.relays().all().await;
    let mut resolved = Vec::with_capacity(deduped_targets.len());
    let mut report = DedupedSyncReport::default();

    for url in deduped_targets {
        if let Some(relay) = pool_relays.remove(&url) {
            let caps = relay.capabilities();
            if !caps.can_read() {
                report
                    .failed
                    .push((url, "relay does not have READ/GOSSIP capability".to_string()));
                continue;
            }
            if needs_upload && !caps.can_write() {
                report
                    .failed
                    .push((url, "relay does not have WRITE/GOSSIP capability".to_string()));
                continue;
            }
            resolved.push((url, relay));
        } else {
            report
                .failed
                .push((url, "relay not found in pool".to_string()));
        }
    }

    let concurrency = max_concurrency.max(1);
    let results: Vec<(
        RelayUrl,
        std::result::Result<nostr_sdk::relay::SyncSummary, nostr_sdk::error::Error>,
    )> = stream::iter(resolved)
        .map(|(url, relay)| {
            let filter = filter.clone();
            let items = items.clone();
            let opts = sync_opts.clone();
            async move {
                // Verified `nostr-sdk 0.45.8` `SyncEvents` API (`IntoFuture<Output = Result<SyncSummary, Error>>`).
                let res = relay.sync(filter).items(items).opts(opts).await;
                (url, res)
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut local_ids: HashSet<EventId> = HashSet::new();
    let mut remote_ids: HashSet<EventId> = HashSet::new();
    let mut received_ids: HashSet<EventId> = HashSet::new();
    let mut sent_ids: HashSet<EventId> = HashSet::new();
    let mut send_failures = 0usize;
    for (url, res) in results {
        match res {
            Ok(summary) => {
                report.succeeded += 1;
                local_ids.extend(summary.local);
                remote_ids.extend(summary.remote);
                received_ids.extend(summary.received);
                sent_ids.extend(summary.sent);
                send_failures += summary.send_failures.len();
            }
            Err(e) => {
                report.failed.push((url, e.to_string()));
            }
        }
    }
    report.local = local_ids.len();
    report.remote = remote_ids.len();
    report.received = received_ids.len();
    report.sent = sent_ids.len();
    report.send_failures = send_failures;
    Ok(report)
}

/// Upload pre-signed, verified, non-NIP-70 events directly to a single
/// already-connected pool relay (used as the non-NIP-77 fallback for Relay Move
/// and Local Relay Sync).
///
/// Enforces `!ev.is_protected()`, `ev.verify()`, optional `author_guard`, and
/// `relay.capabilities().can_write()`. Returns `(accepted, failed, skipped_protected)`.
pub async fn send_presigned_events_to_pool_relay(
    client: &Client,
    relay_url: &RelayUrl,
    events: Vec<nostr::event::Event>,
    author_guard: Option<PublicKey>,
    ok_timeout: Duration,
    max_concurrency: usize,
) -> std::result::Result<(usize, usize, usize), String> {
    use futures::stream::{self, StreamExt};

    let relay = client
        .relay(relay_url)
        .await
        .map_err(|e| format!("Relay lookup failed for {relay_url}: {e}"))?
        .ok_or_else(|| format!("Relay {relay_url} is not in pool"))?;

    if !relay.capabilities().can_write() {
        return Err(format!("Relay {relay_url} does not allow writes"));
    }
    if !relay.status().is_connected() {
        return Err(format!(
            "Relay {relay_url} is not connected ({:?})",
            relay.status()
        ));
    }

    let mut eligible = Vec::with_capacity(events.len());
    let mut skipped_protected = 0usize;
    for ev in events {
        if ev.is_protected() {
            skipped_protected += 1;
            continue;
        }
        if let Some(pk) = author_guard
            && ev.pubkey != pk
        {
            continue;
        }
        if ev.verify().is_err() {
            continue;
        }
        eligible.push(ev);
    }

    let concurrency = max_concurrency.max(1);
    let outcomes: Vec<bool> = stream::iter(eligible)
        .map(|ev| {
            let relay = relay.clone();
            async move {
                #[allow(clippy::disallowed_methods)]
                let res = relay
                    .send_event(&ev)
                    .wait_for_ok(true)
                    .ok_timeout(ok_timeout)
                    .authentication_timeout(ok_timeout)
                    .await;
                match res {
                    Ok(out) => out.status().is_ack(),
                    Err(err) => {
                        let lower = err.to_string().to_ascii_lowercase();
                        lower.contains("duplicate:") || lower.contains("already have")
                    }
                }
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let accepted = outcomes.iter().filter(|ok| **ok).count();
    let failed = outcomes.len().saturating_sub(accepted);
    Ok((accepted, failed, skipped_protected))
}

/// Per-relay provenance for a NIP-77 negentropy reconciliation pass.
///
/// Preserves exact per-relay `received_ids`, completion status, and typed
/// NIP-77 unsupported classification (via `ErrorKind::Unsupported` /
/// `MachineReadablePrefix::Unsupported`) so callers advance per-relay sync
/// watermarks strictly from events actually received from that relay.
#[derive(Debug, Clone, Default)]
pub struct RelaySyncProvenance {
    pub received_ids: std::collections::HashSet<EventId>,
    pub completed: bool,
    pub unsupported: bool,
    pub error: Option<String>,
}

/// Reconcile a single `filter` against multiple target relays while querying
/// `database().negentropy_items(filter)` **once**, returning exact per-relay
/// [`RelaySyncProvenance`] via `Relay::sync(filter).items(items).opts(opts).await`.
pub async fn sync_filter_with_relays_provenance(
    client: &Client,
    filter: Filter,
    targets: Vec<RelayUrl>,
    sync_opts: nostr_sdk::relay::SyncOptions,
    max_concurrency: usize,
) -> std::result::Result<Vec<(RelayUrl, RelaySyncProvenance)>, String> {
    use futures::stream::{self, StreamExt};
    use std::collections::HashSet;

    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let mut seen_targets: HashSet<RelayUrl> = HashSet::with_capacity(targets.len());
    let deduped_targets: Vec<RelayUrl> = targets
        .into_iter()
        .filter(|u| seen_targets.insert(u.clone()))
        .collect();

    let items = client
        .database()
        .negentropy_items(filter.clone())
        .await
        .map_err(|e| format!("negentropy_items failed: {e}"))?;

    let mut pool_relays = client.relays().all().await;
    let mut resolved = Vec::with_capacity(deduped_targets.len());
    let mut out: Vec<(RelayUrl, RelaySyncProvenance)> = Vec::with_capacity(deduped_targets.len());

    for url in deduped_targets {
        if let Some(relay) = pool_relays.remove(&url) {
            if !relay.capabilities().can_read() {
                out.push((
                    url,
                    RelaySyncProvenance {
                        error: Some("relay does not have READ capability".to_string()),
                        ..Default::default()
                    },
                ));
                continue;
            }
            resolved.push((url, relay));
        } else {
            out.push((
                url,
                RelaySyncProvenance {
                    error: Some("relay not found in pool".to_string()),
                    ..Default::default()
                },
            ));
        }
    }

    let concurrency = max_concurrency.max(1);
    let results = stream::iter(resolved)
        .map(|(url, relay)| {
            let filter = filter.clone();
            let items = items.clone();
            let opts = sync_opts.clone();
            async move {
                let res = relay.sync(filter).items(items).opts(opts).await;
                let prov = match res {
                    Ok(summary) => {
                        let connected =
                            relay.status() == nostr_sdk::relay::RelayStatus::Connected;
                        let all_remote_received = summary.received.len() >= summary.remote.len();
                        let completed = connected && all_remote_received;
                        let error = if completed {
                            None
                        } else if !connected {
                            Some("relay disconnected during NIP-77 sync".to_string())
                        } else {
                            Some(format!(
                                "incomplete NIP-77 sync ({} received / {} remote)",
                                summary.received.len(),
                                summary.remote.len()
                            ))
                        };
                        RelaySyncProvenance {
                            received_ids: summary.received,
                            completed,
                            unsupported: false,
                            error,
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        let is_unsupported =
                            err.kind() == nostr_sdk::error::ErrorKind::Unsupported
                                || (err.kind() == nostr_sdk::error::ErrorKind::Rejected
                                    && matches!(
                                        nostr::message::relay::MachineReadablePrefix::parse(&msg),
                                        Some(
                                            nostr::message::relay::MachineReadablePrefix::Unsupported
                                        )
                                    ))
                                || (err.kind() == nostr_sdk::error::ErrorKind::Protocol
                                    && msg.to_ascii_lowercase().contains("unsupported"));
                        RelaySyncProvenance {
                            received_ids: HashSet::new(),
                            completed: false,
                            unsupported: is_unsupported,
                            error: Some(msg),
                        }
                    }
                };
                (url, prov)
            }
        })
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;

    out.extend(results);
    Ok(out)
}

/// Fetch events using aggregated pattern: database first, then relays
///
/// This function:
/// 1. Queries local IndexedDB cache first (instant)
/// 2. If cache hit, returns immediately and syncs in background
/// 3. If cache miss, fetches from relays
pub async fn fetch_events_aggregated(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    fetch_events_aggregated_with_client(&client, filter, timeout).await
}

/// Internal: aggregated fetch using provided client (avoids re-reading NOSTR_CLIENT)
///
/// Dioxus pattern: Get client once via OnceLock/get_or_init, pass same instance
/// through all async operations. No locks held across await points.
pub(super) async fn fetch_events_aggregated_with_client(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    match client.database().query(filter.clone()).await {
        Ok(db_events) => {
            let db_count = db_events.len();
            if db_count > 0 {
                log::info!("Loaded {} events from IndexedDB cache", db_count);
                let client_clone = client.clone();
                let filter_clone = filter.clone();
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "fetch_events_bg_sync",
                    async move {
                        relay::connection::ensure_relays_ready(&client_clone).await;
                        if let Err(e) =
                            fetch_events_quorum(&client_clone, filter_clone, timeout).await
                        {
                            log::warn!("Background relay sync failed: {}", e);
                        }
                    },
                );
                return Ok(db_events.into_iter().collect());
            }
        }
        Err(e) => {
            let msg = e.to_string();
            if crate::utils::db_corruption::is_corruption_error(&msg) {
                // A corrupt local cache starves every DB-first path and —
                // worse — makes nostr-sdk drop each relay EVENT at
                // `save_event` before subscriptions see it. Escalate to the
                // shared cache-rebuild-and-reload path (deduped + circuit
                // breakered) while this fetch still falls back to relays so
                // the UI keeps working until the reload lands.
                log::warn!(
                    "Database query failed with corruption-class error: {msg} — scheduling cache recovery"
                );
                let recovery_error = msg.clone();
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "db_corruption_recovery",
                    async move {
                        crate::stores::publish_queue::processor::schedule_corruption_recovery(
                            &recovery_error,
                        )
                        .await;
                    },
                );
            } else {
                log::warn!("Database query failed: {msg}, falling back to relays");
            }
        }
    }
    log::info!("Fetching from relays (database empty or failed)");
    relay::connection::ensure_relays_ready(client).await;
    fetch_events_quorum(client, filter, timeout).await
}
/// Fetch chess events: DB-first for fast paint, then always refresh from chess relays.
///
/// 1. Query IndexedDB cache → return immediately for fast UI if found
/// 2. Always fetch fresh from chess relays (wss://relay.damus.io, etc.)
/// 3. Merge new relay events with DB events
/// 4. Return combined result (new events auto-saved to DB by nostr-sdk)
#[cfg(feature = "chess")]
pub async fn fetch_chess_events(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    ensure_chess_relays_connected(&client).await;

    let mut seen_ids: std::collections::HashSet<nostr::event::EventId> = std::collections::HashSet::new();
    let mut all_events: Vec<nostr::event::Event> = vec![];

    // 1. DB first (fast paint)
    if let Ok(db_events) = client.database().query(filter.clone()).await
        && !db_events.is_empty() {
            log::info!("Chess DB cache: {} events", db_events.len());
            let db_vec: Vec<nostr::event::Event> = db_events.into_iter().collect();
            for ev in &db_vec {
                seen_ids.insert(ev.id);
            }
            all_events = db_vec;
        }

    // 2. Always fetch fresh from chess relays
    let chess_urls: Vec<RelayUrl> = crate::utils::nips::chess::CHESS_RELAYS
        .iter()
        .filter_map(|u| RelayUrl::parse(u).ok())
        .collect();
    let chess_targets: Vec<(RelayUrl, Vec<Filter>)> = chess_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    match fetch_events_quorum_targeted(&client, chess_targets, timeout, 10_000, Duration::ZERO).await {
        Ok(relay_events) => {
            let relay_events = super::facade::validate_against_filters(
                std::slice::from_ref(&filter),
                relay_events,
            );
            let mut new_count = 0;
            for ev in relay_events {
                if seen_ids.insert(ev.id) {
                    new_count += 1;
                    all_events.push(ev);
                }
            }
            if new_count > 0 {
                log::info!("Chess relay fetch: {} new events merged", new_count);
            }
        }
        Err(e) => {
            log::warn!("Chess relay fetch failed: {} (returning {} DB events)", e, all_events.len());
        }
    }
    crate::stores::event_cache::warm_events_from_db(&all_events);

    Ok(all_events)
}
/// Fetch events using the DB-first + fresh-relay-merge pattern.
///
/// Unlike the aggregated cache pattern (which returns stale DB data and discards
/// fresh relay results in a fire-and-forget spawn), this:
/// 1. Queries the local database (IndexedDB on web) → instant paint if cached
/// 2. Always fetches fresh from connected relays
/// 3. Merges new relay events with DB events (deduped by event id)
/// 4. Returns the combined result so the UI always gets the latest data
pub async fn fetch_events_db_merge(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;

    let mut seen_ids: std::collections::HashSet<nostr::event::EventId> = std::collections::HashSet::new();
    let mut all_events: Vec<nostr::event::Event> = vec![];

    if let Ok(db_events) = client.database().query(filter.clone()).await
        && !db_events.is_empty() {
            log::info!("DB cache: {} events", db_events.len());
            let db_vec: Vec<nostr::event::Event> = db_events.into_iter().collect();
            for ev in &db_vec {
                seen_ids.insert(ev.id);
            }
            all_events = db_vec;
        }

    match fetch_events_quorum_multi(&client, vec![filter.clone()], timeout, 10_000, Duration::ZERO)
        .await
    {
        Ok(relay_events) => {
            let relay_events = super::facade::validate_against_filters(
                std::slice::from_ref(&filter),
                relay_events,
            );
            let mut new_count = 0;
            for ev in relay_events {
                if seen_ids.insert(ev.id) {
                    new_count += 1;
                    all_events.push(ev);
                }
            }
            if new_count > 0 {
                log::info!("Relay fetch: {} new events merged", new_count);
            }
        }
        Err(e) => {
            log::warn!(
                "Relay fetch failed: {} (returning {} DB events)",
                e,
                all_events.len()
            );
        }
    }
    crate::stores::event_cache::warm_events_from_db(&all_events);

    Ok(all_events)
}
/// Fetch topic posts using DB-first + relay-merge pattern.
///
/// See [`fetch_events_db_merge`] for semantics.
pub async fn fetch_topic_events(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_db_merge(filter, timeout).await
}
/// DB-first + relay-merge, with the network half bypassing gossip.
///
/// For author-scoped filters (e.g. kind 30023 from self+contacts), the
/// gossip-routed `client.fetch_events` used by [`fetch_events_db_merge`]
/// first runs a NIP-65 negentropy sync for EVERY author (empty in-memory
/// gossip store after a cold start), then scatters the filter across
/// per-author write relays — on web this routinely yields zero events
/// inside the timeout. The kind-1 home feed avoids this via
/// `fetch_events_from_connected_relays`; this function applies the same
/// routing (pool-direct fetch from connected relays, gossip only as the
/// no-connections fallback) while keeping the DB-first merge semantics.
#[allow(dead_code)]
pub async fn fetch_events_db_merge_from_connected(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;

    let mut seen_ids: std::collections::HashSet<nostr::event::EventId> = std::collections::HashSet::new();
    let mut all_events: Vec<nostr::event::Event> = vec![];

    if let Ok(db_events) = client.database().query(filter.clone()).await
        && !db_events.is_empty() {
            log::info!("DB cache: {} events", db_events.len());
            let db_vec: Vec<nostr::event::Event> = db_events.into_iter().collect();
            for ev in &db_vec {
                seen_ids.insert(ev.id);
            }
            all_events = db_vec;
        }

    match fetch_events_from_connected_relays_with_client(&client, filter, timeout).await {
        Ok(relay_events) => {
            let mut new_count = 0;
            for ev in relay_events {
                if seen_ids.insert(ev.id) {
                    new_count += 1;
                    all_events.push(ev);
                }
            }
            if new_count > 0 {
                log::info!("Connected-relay fetch: {} new events merged", new_count);
            }
        }
        Err(e) => {
            log::warn!(
                "Connected-relay fetch failed: {} (returning {} DB events)",
                e,
                all_events.len()
            );
        }
    }

    Ok(all_events)
}
/// Fetch custom NIPs (kind 30817) using DB-first + relay-merge pattern.
///
/// See [`fetch_events_db_merge`] for semantics.
pub async fn fetch_custom_nip_events(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_db_merge(filter, timeout).await
}
/// Fetch NIP-53 nest (kind 30312 Meeting Space) events using DB-first + relay-merge.
///
/// The aggregated cache pattern (`fetch_events_aggregated_with_client`) returns
/// stale IndexedDB data immediately and discards the fresh relay fetch's result
/// in a fire-and-forget spawn. For nests this means once any rooms are cached,
/// a newly-created room is written to the DB silently but never surfaces in the
/// UI until the cache is emptied.
///
/// Mirrors `fetch_topic_events`: DB-first for fast paint, then always fetch
/// fresh from the connected pool, merge new events (deduped by event id), and
/// return the combined result. Addressable (30312) coordinate-level dedup is
/// handled by the caller after parsing.
/// Query ONLY the local database (no relay traffic) for nest room events.
/// Phase 1 of the stale-while-revalidate feed flow in `routes/nests/home.rs`:
/// renders cached rooms instantly while [`fetch_nest_events`] refreshes from
/// relays. Mirrors the DB half of `fetch_nest_events` so both phases see the
/// same data.
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub async fn query_nest_db_cache(
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    match client.database().query(filter).await {
        Ok(events) => Ok(events.into_iter().collect()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub async fn fetch_nest_events(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;

    let mut seen_ids: std::collections::HashSet<nostr::event::EventId> = std::collections::HashSet::new();
    let mut all_events: Vec<nostr::event::Event> = vec![];

    if let Ok(db_events) = client.database().query(filter.clone()).await
        && !db_events.is_empty() {
            log::info!("Nest DB cache: {} events", db_events.len());
            let db_vec: Vec<nostr::event::Event> = db_events.into_iter().collect();
            for ev in &db_vec {
                seen_ids.insert(ev.id);
            }
            all_events = db_vec;
        }

    match fetch_events_quorum_multi(&client, vec![filter.clone()], timeout, 10_000, Duration::ZERO)
        .await
    {
        Ok(relay_events) => {
            let relay_events = super::facade::validate_against_filters(
                std::slice::from_ref(&filter),
                relay_events,
            );
            let mut new_count = 0;
            for ev in relay_events {
                if seen_ids.insert(ev.id) {
                    new_count += 1;
                    all_events.push(ev);
                }
            }
            if new_count > 0 {
                log::info!("Nest relay fetch: {} new events merged", new_count);
            }
        }
        Err(e) => {
            log::warn!(
                "Nest relay fetch failed: {} (returning {} DB events)",
                e,
                all_events.len()
            );
        }
    }

    // Fallback fanout to GOSSIP-only Nests discovery relays when user relays are sparse
    // (skipped in E2E isolation mode).
    #[cfg(feature = "nests")]
    if all_events.len() < 10 && crate::stores::relay::e2e_override::active_e2e_relay().is_none() {
        let discovery_urls: Vec<String> = crate::stores::relay::specialty::urls::NESTS_DISCOVERY
            .iter()
            .map(|u| (*u).to_string())
            .collect();
        let _membership = crate::stores::relay::ensure_room_relays(&client, &discovery_urls).await;
        let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = discovery_urls
            .iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        if !targets.is_empty()
            && let Ok(extra) = super::facade::fetch_with_client(
                &client,
                super::facade::FetchTarget::Targeted(targets),
                super::facade::FetchProfile::Fast,
            )
            .await
        {
            for ev in extra {
                if seen_ids.insert(ev.id) {
                    all_events.push(ev);
                }
            }
        }
    }

    crate::stores::event_cache::warm_events_from_db(&all_events);

    Ok(all_events)
}
/// Fetch radio events directly from relays, bypassing the aggregated cache.
///
/// The aggregated cache pattern (`fetch_events_aggregated_with_client`) returns
/// stale IndexedDB data immediately and spawns a background relay sync whose
/// results are never propagated to the UI. For radio, this means once a single
/// event is cached, only that one station shows forever.
///
/// Instead, this always fetches fresh from relays. Events are still saved to
/// IndexedDB automatically by nostr-sdk during relay message processing.
///
/// Staleness-aware: the captured `Client` Arc can be shut down mid-flight by a
/// login/logout client rebuild (`rebuild_client` swaps `NOSTR_CLIENT`, then
/// clears the old pool). Every SDK call on the dead pool then fails — most
/// visibly `subscribe`, whose gossip filter breakdown yields
/// "broken down filters are empty" when `read_relay_urls()` is empty. When the
/// client was swapped mid-flight, retry once against the *current* client
/// instead of surfacing the error (Arc identity check — no error-string
/// matching).
pub async fn fetch_radio_events(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_radio_events_multi(vec![filter], timeout).await
}

/// Multi-filter variant of [`fetch_radio_events`] — one REQ carrying all
/// filters (batched coordinate lookups for favorites resolution) instead of
/// one round trip per filter.
pub async fn fetch_radio_events_multi(
    filters: Vec<Filter>,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let mut last_err = String::new();
    for _attempt in 0..2 {
        let Some(client) = get_client() else {
            return Err("Client not initialized".to_string());
        };
        match fetch_radio_events_once(&client, filters.clone(), timeout).await {
            Ok(events) => return Ok(events),
            Err(e) => {
                // Retry only when the client was rebuilt mid-flight; on a live
                // client the error is real (relays down) and propagates as-is.
                let stale = get_client()
                    .as_ref()
                    .map(|current| !std::sync::Arc::ptr_eq(current, &client))
                    .unwrap_or(false);
                if !stale {
                    return Err(e);
                }
                log::info!(
                    "fetch_radio_events: client rebuilt mid-flight ({}), retrying on current client",
                    e
                );
                last_err = e;
            }
        }
    }
    Err(last_err)
}
/// Single-attempt radio fetch against a specific client instance.
///
/// Runs a dual-path fetch:
/// 1. Single-relay `FetchTarget::Targeted` against the dedicated `GOSSIP`-only
///    radio relay (`wss://relay.wavefunc.live`, or the local E2E relay when E2E
///    override is active).
/// 2. Concurrent `FetchTarget::Auto` against the general `READ` pool so stations
///    published only to general relays remain discoverable (skipped in E2E mode
///    to avoid double-querying the same mock relay).
///
/// Results are merged and deduplicated by event ID. Succeeds if either path
/// succeeds; propagates an error only if every attempted path fails.
pub(super) async fn fetch_radio_events_once(
    client: &std::sync::Arc<Client>,
    filters: Vec<Filter>,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    // Dead-pool fast fail: a client shut down by a login/logout rebuild has
    // an empty relay map (shutdown force-clears it). Skip pre-flight waits so
    // the caller's staleness retry fires immediately on the current client.
    if client.relays().all().await.is_empty() {
        return Err("relay pool is empty (client shut down?)".to_string());
    }

    let radio_url = relay::ensure_radio_relay_connected(client).await;
    let is_e2e = relay::e2e_override::active_e2e_relay().is_some();

    let targeted_profile = if timeout <= Duration::from_secs(3) {
        super::facade::FetchProfile::Fast
    } else if timeout <= Duration::from_secs(5) {
        super::facade::FetchProfile::Ui
    } else {
        super::facade::FetchProfile::Std
    };

    let parsed_radio_url = radio_url
        .as_deref()
        .and_then(|u| RelayUrl::parse(u).ok());
    let has_targeted = parsed_radio_url.is_some();
    let run_auto = !is_e2e || !has_targeted;

    let targeted_fut = async {
        let Some(url) = parsed_radio_url else {
            return Ok(Vec::new());
        };
        super::facade::fetch_with_client(
            client,
            super::facade::FetchTarget::Targeted(vec![(url, filters.clone())]),
            targeted_profile,
        )
        .await
        .map_err(|e| e.to_string())
    };
    let auto_fut = async {
        if !run_auto {
            return Ok(Vec::new());
        }
        super::facade::fetch_with_client(
            client,
            super::facade::FetchTarget::Auto(filters.clone()),
            super::facade::FetchProfile::Ui,
        )
        .await
        .map_err(|e| e.to_string())
    };

    let (targeted_res, auto_res) = futures::future::join(targeted_fut, auto_fut).await;
    let any_ok = (has_targeted && targeted_res.is_ok()) || (run_auto && auto_res.is_ok());
    if !any_ok {
        let err = targeted_res
            .err()
            .or_else(|| auto_res.err())
            .unwrap_or_else(|| "Radio relay fetch failed".to_string());
        return Err(err);
    }

    let mut dedup: std::collections::HashMap<EventId, nostr::event::Event> =
        std::collections::HashMap::new();
    for ev in targeted_res
        .unwrap_or_default()
        .into_iter()
        .chain(auto_res.unwrap_or_default())
    {
        dedup.insert(ev.id, ev);
    }
    Ok(dedup.into_values().collect())
}

/// Split raw event batch returned by [`fetch_radio_events_split`].
///
/// Keeping dedicated radio relay events (`wss://relay.wavefunc.live`) separate
/// from general `READ` pool events prevents a sparse general relay's older
/// timestamps from poisoning the WaveFunc pagination cursor.
#[derive(Debug, Default)]
pub struct SplitRadioEvents {
    /// `Some(events)` when the dedicated radio relay succeeded (`None` if skipped or transiently failed).
    pub radio_relay: Option<Vec<nostr::event::Event>>,
    /// `Some(events)` when the general `READ` pool succeeded (`None` if skipped or transiently failed).
    pub pool: Option<Vec<nostr::event::Event>>,
    /// Whether the dedicated radio relay was actually queried on this call.
    pub radio_relay_attempted: bool,
    /// Whether the general `READ` pool was actually queried on this call.
    pub pool_attempted: bool,
}

/// Fetch radio station events with independent per-source filters so each source
/// maintains its own pagination cursor and raw-event exhaustion state.
pub async fn fetch_radio_events_split(
    radio_filter: Option<Filter>,
    pool_filter: Option<Filter>,
    timeout: Duration,
) -> std::result::Result<SplitRadioEvents, String> {
    if radio_filter.is_none() && pool_filter.is_none() {
        return Ok(SplitRadioEvents::default());
    }
    let mut last_err = String::new();
    for _attempt in 0..2 {
        let Some(client) = get_client() else {
            return Err("Client not initialized".to_string());
        };
        match fetch_radio_events_split_once(&client, radio_filter.clone(), pool_filter.clone(), timeout).await {
            Ok(split) => return Ok(split),
            Err(e) => {
                let stale = get_client()
                    .as_ref()
                    .map(|current| !std::sync::Arc::ptr_eq(current, &client))
                    .unwrap_or(false);
                if !stale {
                    return Err(e);
                }
                log::info!(
                    "fetch_radio_events_split: client rebuilt mid-flight ({}), retrying on current client",
                    e
                );
                last_err = e;
            }
        }
    }
    Err(last_err)
}

async fn fetch_radio_events_split_once(
    client: &std::sync::Arc<Client>,
    radio_filter: Option<Filter>,
    pool_filter: Option<Filter>,
    timeout: Duration,
) -> std::result::Result<SplitRadioEvents, String> {
    if client.relays().all().await.is_empty() {
        return Err("relay pool is empty (client shut down?)".to_string());
    }

    let radio_url = if radio_filter.is_some() {
        relay::ensure_radio_relay_connected(client).await
    } else {
        None
    };
    let is_e2e = relay::e2e_override::active_e2e_relay().is_some();

    let targeted_profile = if timeout <= Duration::from_secs(3) {
        super::facade::FetchProfile::Fast
    } else if timeout <= Duration::from_secs(5) {
        super::facade::FetchProfile::Ui
    } else {
        super::facade::FetchProfile::Std
    };

    let parsed_radio_url = radio_url.as_deref().and_then(|u| RelayUrl::parse(u).ok());
    let run_targeted = radio_filter.is_some() && parsed_radio_url.is_some();
    let run_auto = pool_filter.is_some() && (!is_e2e || !run_targeted);

    if !run_targeted && !run_auto {
        return Ok(SplitRadioEvents::default());
    }

    let targeted_fut = async {
        let (Some(url), Some(filter)) = (parsed_radio_url, radio_filter) else {
            return None;
        };
        Some(
            super::facade::fetch_with_client(
                client,
                super::facade::FetchTarget::Targeted(vec![(url, vec![filter])]),
                targeted_profile,
            )
            .await
            .map_err(|e| e.to_string()),
        )
    };
    let auto_fut = async {
        if !run_auto {
            return None;
        }
        let filter = pool_filter?;
        Some(
            super::facade::fetch_with_client(
                client,
                super::facade::FetchTarget::Auto(vec![filter]),
                super::facade::FetchProfile::Ui,
            )
            .await
            .map_err(|e| e.to_string()),
        )
    };

    let (targeted_res, auto_res) = futures::future::join(targeted_fut, auto_fut).await;
    let targeted_ok = matches!(targeted_res, Some(Ok(_)));
    let auto_ok = matches!(auto_res, Some(Ok(_)));
    if !targeted_ok && !auto_ok {
        let err = match (targeted_res, auto_res) {
            (Some(Err(e)), _) | (_, Some(Err(e))) => e,
            _ => "Radio relay fetch failed".to_string(),
        };
        return Err(err);
    }

    let dedup_events = |events: Vec<nostr::event::Event>| -> Vec<nostr::event::Event> {
        let mut by_id: std::collections::HashMap<EventId, nostr::event::Event> =
            std::collections::HashMap::with_capacity(events.len());
        for ev in events {
            by_id.insert(ev.id, ev);
        }
        by_id.into_values().collect()
    };

    Ok(SplitRadioEvents {
        radio_relay: targeted_res.and_then(|r| r.ok()).map(dedup_events),
        pool: auto_res.and_then(|r| r.ok()).map(dedup_events),
        radio_relay_attempted: run_targeted,
        pool_attempted: run_auto,
    })
}

/// Fetch radio-domain events exclusively from the dedicated radio relay
/// (`wss://relay.wavefunc.live`, or the local E2E relay when active).
///
/// Used for queries that only make sense on the dedicated radio relay (NIP-50
/// station search, observer rankings/health `31238`–`31240`, featured list
/// indices `30078`) so general `READ` relays are never polluted.
pub async fn fetch_radio_events_targeted_only(
    filters: Vec<Filter>,
    profile: super::facade::FetchProfile,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let mut last_err = String::new();
    for _attempt in 0..2 {
        let Some(client) = get_client() else {
            return Err("Client not initialized".to_string());
        };
        if client.relays().all().await.is_empty() {
            last_err = "relay pool is empty (client shut down?)".to_string();
            let stale = get_client()
                .as_ref()
                .map(|current| !std::sync::Arc::ptr_eq(current, &client))
                .unwrap_or(false);
            if stale {
                continue;
            }
            return Err(last_err);
        }
        let Some(radio_url) = relay::ensure_radio_relay_connected(&client).await else {
            return Err("Radio relay unavailable".to_string());
        };
        let parsed = RelayUrl::parse(&radio_url)
            .map_err(|e| format!("Invalid radio relay URL {radio_url}: {e}"))?;
        match super::facade::fetch_with_client(
            &client,
            super::facade::FetchTarget::Targeted(vec![(parsed, filters.clone())]),
            profile,
        )
        .await
        {
            Ok(events) => return Ok(events),
            Err(e) => {
                let err = e.to_string();
                let stale = get_client()
                    .as_ref()
                    .map(|current| !std::sync::Arc::ptr_eq(current, &client))
                    .unwrap_or(false);
                if !stale {
                    return Err(err);
                }
                log::info!(
                    "fetch_radio_events_targeted_only: client rebuilt mid-flight ({}), retrying",
                    err
                );
                last_err = err;
            }
        }
    }
    Err(last_err)
}

/// Fetch NIP-50 station search results exclusively from the dedicated radio relay.
///
/// Forces `limit(100)` so even if a user manually placed `wss://relay.wavefunc.live`
/// in their NIP-65 list (with `verify_subscriptions(true)`), Bleve's fixed 100-hit
/// response cap can never trip `Error::limit_exceeded`.
pub async fn fetch_radio_search_events(
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let capped = filter.limit(100);
    fetch_radio_events_targeted_only(vec![capped], super::facade::FetchProfile::Search).await
}
/// Fetch events directly from relays, bypassing cache
///
/// Use this for discovery features where fresh data from the network is needed.
/// Results are still stored in the database for future caching.
pub async fn fetch_events_from_relays(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let connected_count = relays
        .iter()
        .filter(|(_, r)| r.status() == nostr_sdk::relay::RelayStatus::Connected)
        .count();
    log::info!(
        "fetch_events_from_relays: {} relays connected",
        connected_count
    );
    
    fetch_events_quorum_multi(&client, vec![filter.clone()], timeout, 10_000, Duration::ZERO)
        .await
        .map(|events| {
            let validated = super::facade::validate_against_filters(
                std::slice::from_ref(&filter),
                events,
            );
            crate::stores::event_cache::warm_events_from_db(&validated);
            log::info!("fetch_events_from_relays: received {} events", validated.len());
            validated
        })
        .map_err(|e| {
            log::error!("fetch_events_from_relays error: {}", e);
            e
        })
}

/// Fail-closed read for encrypted private NIP-78 / user-owned blobs (`kind 30078`).
///
/// Mirrors the write path symmetrically:
/// - Waits for user relays (`USER_RELAYS_APPLIED`) to settle first.
/// - When `kind 10013` Private Outbox relays (`OUTBOX_RELAYS`) are configured, connects and
///   queries STRICTLY those relays.
/// - Otherwise queries the user's `READ` relays.
/// - Requires at least one relay to return `EOSE` (or matching events) before succeeding, so a
///   transient offline/disconnected state never looks like an empty remote blob and never allows
///   mutators to overwrite remote data.
/// - Merges local DB events only after remote sync succeeds.
pub async fn fetch_private_outbox_events_verified(
    filter: Filter,
    context: &str,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    relay::wait_for_user_relays(Duration::from_secs(4), context).await;
    if !*crate::stores::relay::USER_RELAYS_APPLIED.peek() {
        return Err("User relays are not ready yet".to_string());
    }
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;

    let outbox = crate::stores::relay::nip65::OUTBOX_RELAYS.peek().clone();
    let report = if !outbox.is_empty() {
        let eph =
            crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &outbox)
                .await;
        let urls: Vec<RelayUrl> = eph
            .connected
            .iter()
            .filter_map(|u| RelayUrl::parse(u).ok())
            .collect();
        if urls.is_empty() {
            eph.cleanup().await;
            return Err("Could not connect to any Private Outbox relay".to_string());
        }
        let targets = urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        let report = fetch_events_per_relay_report(&client, targets, Duration::from_secs(6)).await;
        eph.cleanup().await;
        report
    } else {
        let read_relays = client
            .relays()
            .with_capabilities(RelayCapabilities::READ)
            .await;
        let mut urls: Vec<RelayUrl> = read_relays
            .iter()
            .filter(|(_, r)| r.status().is_connected())
            .map(|(u, _)| u.clone())
            .collect();
        if urls.is_empty() {
            urls = read_relays.into_keys().collect();
        }
        if urls.is_empty() {
            return Err("No read relays available".to_string());
        }
        let targets = urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        fetch_events_per_relay_report(&client, targets, Duration::from_secs(6)).await
    };

    let any_eose = report
        .relays
        .iter()
        .any(|r| matches!(r.outcome, RelayPageOutcome::Eose));
    let mut seen_ids: std::collections::HashSet<EventId> = std::collections::HashSet::new();
    let mut raw_network: Vec<nostr::event::Event> = Vec::new();
    for relay_res in report.relays {
        for ev in relay_res.events {
            if seen_ids.insert(ev.id) {
                raw_network.push(ev);
            }
        }
    }
    let mut validated =
        super::facade::validate_against_filters(std::slice::from_ref(&filter), raw_network);
    if !any_eose && validated.is_empty() {
        return Err("Private relay sync did not complete (no EOSE)".to_string());
    }

    let mut validated_ids: std::collections::HashSet<EventId> =
        validated.iter().map(|e| e.id).collect();
    if let Ok(db_events) = client.database().query(filter.clone()).await {
        for ev in db_events {
            if validated_ids.insert(ev.id) {
                validated.push(ev);
            }
        }
    }
    crate::stores::event_cache::warm_events_from_db(&validated);
    Ok(validated)
}

#[cfg(test)]
mod upload_guard_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn filter_uploadable_negentropy_items_excludes_nip70_and_foreign_authors() {
        let user = Keys::generate();
        let other = Keys::generate();

        let normal_user = EventBuilder::new(Kind::TextNote, "public user note")
            .custom_created_at(Timestamp::from(1_700_000_001))
            .finalize(&user)
            .unwrap();
        let protected_user = EventBuilder::new(Kind::TextNote, "nip70 protected user note")
            .tag(Tag::protected())
            .custom_created_at(Timestamp::from(1_700_000_002))
            .finalize(&user)
            .unwrap();
        let normal_other = EventBuilder::new(Kind::TextNote, "third party note")
            .custom_created_at(Timestamp::from(1_700_000_003))
            .finalize(&other)
            .unwrap();

        assert!(protected_user.is_protected());
        assert!(!normal_user.is_protected());

        let items = filter_uploadable_negentropy_items(
            vec![
                normal_user.clone(),
                protected_user.clone(),
                normal_other.clone(),
            ],
            Some(user.public_key()),
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], (normal_user.id, normal_user.created_at));

        // Without an author guard, NIP-70 protected events are still strictly excluded.
        let unguarded = filter_uploadable_negentropy_items(
            vec![normal_user.clone(), protected_user, normal_other.clone()],
            None,
        );
        assert_eq!(unguarded.len(), 2);
        assert!(unguarded.iter().any(|(id, _)| *id == normal_user.id));
        assert!(unguarded.iter().any(|(id, _)| *id == normal_other.id));
    }
}
