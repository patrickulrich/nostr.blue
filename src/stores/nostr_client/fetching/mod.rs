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
                dioxus::prelude::spawn(async move {
                    relay::connection::ensure_relays_ready(&client_clone).await;
                    if let Err(e) =
                        fetch_events_quorum(&client_clone, filter_clone, timeout).await
                    {
                        log::warn!("Background relay sync failed: {}", e);
                    }
                });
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
                dioxus::prelude::spawn(async move {
                    crate::stores::publish_queue::processor::schedule_corruption_recovery(
                        &recovery_error,
                    )
                    .await;
                });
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

    match client.fetch_events(chess_targets).timeout(timeout).await {
        Ok(relay_events) => {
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

    match client.fetch_events(filter).timeout(timeout).await {
        Ok(relay_events) => {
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

    match client.fetch_events(filter).timeout(timeout).await {
        Ok(relay_events) => {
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
/// Quorum-EOSE collection via [`fetch_events_quorum_multi`]. The previous
/// `client.fetch_events` (pool stream) waited for EVERY targeted relay's
/// EOSE — over a 15+ relay pool that gates the paint on the slowest relay,
/// commonly the full timeout. The quorum path exits once half the reached
/// relays EOSE.
///
/// The old "quorum misses DB-persisted events" concern is obsolete: the SDK
/// broadcasts every raw relay `Event` message externally
/// (`RelayNotification::Message` → `ClientNotification::Message`, verified
/// in nostr-sdk 0.45.4 `relay/inner.rs`), and `fetch_events_quorum_multi`
/// consumes exactly those in addition to first-seen event notifications.
///
/// Relay reach is identical to the old path: both resolve Auto targets
/// through the same `build_targets` gossip breakdown, and author-less radio
/// filters broadcast to every READ-capable pool member — including the
/// radio specialty relays, which `ensure_radio_relays_connected_bounded`
/// adds (default READ|WRITE) before the REQ.
///
/// The 3s min-collect floor mirrors `FetchProfile::Discovery`: most pool
/// relays hold few/no stations and EOSE instantly, while the corpus-bearing
/// radio relays stream for longer — the floor stops the fast-empty quorum
/// from closing the fetch before radio-relay content lands (live-measured:
/// relay.wavefunc.live EOSEs in 0.8–1.1s with the full page). Events
/// arriving after the break are still auto-persisted by the pool, so the
/// DB-first paint and later refreshes pick them up.
pub(super) async fn fetch_radio_events_once(
    client: &std::sync::Arc<Client>,
    filters: Vec<Filter>,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    // Dead-pool fast fail: a client shut down by a login/logout rebuild has
    // an empty relay map (shutdown force-clears it), while any client
    // visible via `NOSTR_CLIENT` was pool-bootstrapped before the swap and
    // is never empty. Skip the pre-flight waits entirely so the caller's
    // staleness retry fires in milliseconds instead of after the full
    // ensure budget.
    if client.relays().all().await.is_empty() {
        return Err("relay pool is empty (client shut down?)".to_string());
    }
    // Bounded (~5s): `ensure_radio_relay` waits up to 30s per relay
    // sequentially, which stalls the /radio critical path and widens the
    // client-rebuild race window this helper's caller guards against.
    relay::ensure_radio_relays_connected_bounded(client, Duration::from_secs(5)).await;
    relay::connection::ensure_relays_ready(client).await;

    let mut events: Vec<nostr::event::Event> = fetch_events_quorum_multi(
        client,
        filters.clone(),
        timeout,
        10_000,
        Duration::from_secs(3),
    )
    .await?;

    if events.is_empty() {
        log::info!("Radio fetch returned 0 events, waiting for relay and retrying...");
        crate::platform::timer::sleep_ms(1000).await;
        relay::ensure_radio_relays_connected_bounded(client, Duration::from_secs(5)).await;
        relay::connection::ensure_relays_ready(client).await;
        events = fetch_events_quorum_multi(
            client,
            filters,
            timeout,
            10_000,
            Duration::from_secs(3),
        )
        .await?;
    }
    Ok(events)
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
    
    client
        .fetch_events(filter.clone())
        .timeout(timeout)
        .await
        .map(|events| {
            let events: Vec<_> = events.into_iter().collect();
            log::info!("fetch_events_from_relays: received {} events", events.len());
            events
        })
        .map_err(|e| {
            log::error!("fetch_events_from_relays error: {}", e);
            e.to_string()
        })
}
