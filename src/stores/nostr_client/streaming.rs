//! Progressive event streaming
//!
//! Functions for streaming events with callbacks for progressive UI updates.
use super::fetching::{ensure_relays_ready, get_client};
use crate::error::NostrBlueError;
use nostr_sdk::prelude::*;
use std::time::Duration;
/// Stream events progressively with a callback for each event
///
/// Unlike fetch_events which waits for all events, this function calls the
/// provided callback as each event arrives, enabling progressive UI updates.
///
/// # Arguments
/// * `filter` - The filter to use for the subscription
/// * `timeout` - Maximum duration to wait for events
/// * `on_event` - Callback invoked for each event received
///
/// # Returns
/// Total count of events received
// TODO: remove dead_code allow when video/article feeds use per-event streaming
/// Stream one filter's events for `timeout`, as they arrive, handing each
/// `(relay, event)` to `on_event`. Returns how many were handed over.
///
/// `SubTarget::Targeted` names the relays — the connected search relays for
/// a NIP-50 query; `SubTarget::Auto` lets the pool route it. A relay that
/// fails mid-stream yields `Err` items, which are logged and skipped: one
/// failing relay does not abort the stream.
pub async fn stream_events_from<F>(
    client: &Client,
    target: crate::stores::subscription_manager::SubTarget,
    timeout: std::time::Duration,
    mut on_event: F,
) -> std::result::Result<usize, String>
where
    F: FnMut(RelayUrl, nostr::event::Event),
{
    use crate::stores::subscription_manager::SubTarget;
    use futures::stream::{FuturesUnordered, StreamExt};
    match target {
        SubTarget::Targeted(targets) if targets.len() > 1 => {
            // Fan out per-relay streams concurrently via `FuturesUnordered` so
            // one slow or disconnected relay cannot stall or abort the rest.
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(RelayUrl, nostr::event::Event)>();
            let mut tasks = FuturesUnordered::new();
            for (url, filters) in targets {
                let client = client.clone();
                let tx = tx.clone();
                tasks.push(async move {
                    match client.stream_events(vec![(url.clone(), filters)]).timeout(timeout).await {
                        Ok(mut stream) => {
                            while let Some((relay_url, result)) = stream.next().await {
                                match result {
                                    Ok(event) => {
                                        if tx.send((relay_url, event)).is_err() {
                                            break;
                                        }
                                    }
                                    Err(e) => log::warn!("Stream item from {relay_url} failed: {e}"),
                                }
                            }
                        }
                        Err(e) => log::debug!("Targeted stream to {url} skipped: {e}"),
                    }
                });
            }
            drop(tx);
            let mut count = 0;
            let mut seen = std::collections::HashSet::new();
            let mut tasks_done = false;
            loop {
                tokio::select! {
                    maybe_item = rx.recv() => {
                        match maybe_item {
                            Some((url, event)) => {
                                if seen.insert(event.id) {
                                    on_event(url, event);
                                    count += 1;
                                }
                            }
                            None => break,
                        }
                    }
                    next_done = tasks.next(), if !tasks_done => {
                        if next_done.is_none() {
                            tasks_done = true;
                        }
                    }
                }
            }
            Ok(count)
        }
        other => {
            let stream = match other {
                SubTarget::Auto(filter) => client.stream_events(filter),
                SubTarget::Targeted(targets) => client.stream_events(targets),
                SubTarget::AutoMulti(_) => {
                    return Err(
                        "stream_events_from: one filter per call; merge them first".to_string(),
                    )
                }
            }
            .timeout(timeout)
            .await
            .map_err(|e| format!("Failed to create event stream: {}", e))?;
            let mut stream = stream;
            let mut count = 0;
            // 0.45 stream items are `(RelayUrl, Result<Event, Error>)` tuples.
            while let Some((url, result)) = stream.next().await {
                match result {
                    Ok(event) => {
                        on_event(url, event);
                        count += 1;
                    }
                    Err(e) => log::warn!("Stream item from {url} failed: {e}"),
                }
            }
            Ok(count)
        }
    }
}

/// Stream events with gossip routing, calling a callback for each batch
///
/// This function is optimized for progressive UI updates. It:
/// 1. Waits for user relay lists to be applied (like fetch_events_aggregated_outbox)
/// 2. Streams events as they arrive
/// 3. Calls the callback with batches of events for efficient UI updates
///
/// # Arguments
/// * `filter` - The filter to use for the subscription
/// * `timeout` - Maximum duration to wait for events
/// * `batch_size` - Number of events to collect before calling on_batch
/// * `on_batch` - Callback invoked with each batch of events
///
/// # Returns
/// Total count of events received
// TODO: remove dead_code allow when batch streaming is used for feed loading
pub async fn stream_events_batched<F>(
    filter: Filter,
    timeout: std::time::Duration,
    batch_size: usize,
    mut on_batch: F,
) -> std::result::Result<usize, String>
where
    F: FnMut(Vec<nostr::event::Event>),
{
    use futures::StreamExt;
    if batch_size == 0 {
        return Err("batch_size must be greater than 0".to_string());
    }
    crate::stores::relay::wait_for_user_relays(
        Duration::from_millis(500),
        "stream_events_with_batches",
    )
    .await;
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;
    let filter_authors = filter.authors.clone();
    let author_set: Option<std::collections::HashSet<_>> = filter_authors
        .as_ref()
        .map(|authors| authors.iter().collect());
    let mut stream = client
        .stream_events(filter)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to create event stream: {}", e))?;
    let mut accepted_count = 0;
    let mut filtered_count = 0;
    let mut batch = Vec::with_capacity(batch_size);
    // 0.45: items are `(RelayUrl, Result<Event, Error>)`; per-relay errors
    // are skipped without aborting the batch stream.
    while let Some((_url, result)) = stream.next().await {
        let Ok(event) = result else {
            continue;
        };
        if let Some(ref authors) = author_set
            && !authors.contains(&event.pubkey) {
                filtered_count += 1;
                continue;
            }
        batch.push(event);
        accepted_count += 1;
        if batch.len() >= batch_size {
            let items = std::mem::take(&mut batch);
            batch.reserve(batch_size);
            on_batch(items);
        }
    }
    if !batch.is_empty() {
        on_batch(batch);
    }
    if filtered_count > 0 {
        log::info!(
            "Stream completed: {} accepted events ({} filtered out from non-matching authors)",
            accepted_count,
            filtered_count
        );
    } else {
        log::info!(
            "Stream completed: received {} events in batches",
            accepted_count
        );
    }
    Ok(accepted_count)
}
/// Stream events from connected relays only (bypasses gossip discovery)
///
/// FAST alternative to stream_events_batched that:
/// 1. Only queries already-connected relays (no relay discovery)
/// 2. Bypasses the gossip model - no NIP-65 lookups per author
/// 3. Returns results much faster but may miss events from unconnected relays
///
/// Use for initial feed load where speed is critical.
#[allow(dead_code)]
pub async fn stream_events_from_connected_relays_batched<F>(
    filter: Filter,
    timeout: std::time::Duration,
    batch_size: usize,
    mut on_batch: F,
) -> std::result::Result<usize, String>
where
    F: FnMut(Vec<nostr::event::Event>),
{
    use futures::StreamExt;
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
    if batch_size == 0 {
        return Err("batch_size must be greater than 0".to_string());
    }
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
        .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
        .collect();
    if connected_urls.is_empty() {
        log::warn!("No connected relays, falling back to gossip stream");
        return stream_events_batched(filter, timeout, batch_size, on_batch).await;
    }
    log::info!(
        "Fast streaming from {} connected relays (bypassing gossip)",
        connected_urls.len()
    );
    let filter_authors = filter.authors.clone();
    let author_set: Option<std::collections::HashSet<_>> = filter_authors
        .as_ref()
        .map(|authors| authors.iter().collect());
    let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = connected_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let mut stream = client
        .stream_events(targets)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to create stream: {}", e))?;
    let mut accepted_count = 0;
    let mut filtered_count = 0;
    let mut batch = Vec::with_capacity(batch_size);
    // 0.45: items are `(RelayUrl, Result<Event, Error>)`; per-relay errors
    // are skipped without aborting the batch stream.
    while let Some((_url, result)) = stream.next().await {
        let Ok(event) = result else {
            continue;
        };
        if let Some(ref authors) = author_set
            && !authors.contains(&event.pubkey) {
                filtered_count += 1;
                continue;
            }
        batch.push(event);
        accepted_count += 1;
        if batch.len() >= batch_size {
            let items = std::mem::take(&mut batch);
            batch.reserve(batch_size);
            on_batch(items);
        }
    }
    if !batch.is_empty() {
        on_batch(batch);
    }
    if filtered_count > 0 {
        log::info!(
            "Fast stream completed: {} accepted events ({} filtered out from non-followed authors)",
            accepted_count,
            filtered_count
        );
    } else {
        log::info!(
            "Fast stream completed: {} events from connected relays",
            accepted_count
        );
    }
    Ok(accepted_count)
}
/// Stream events with immediate callback per event (no batching)
///
/// Optimized for time-to-first-post: calls on_event immediately for each event
/// as it arrives from relays, enabling instant UI updates.
///
/// Use for initial feed load where displaying the first post ASAP is critical.
pub async fn stream_events_immediate<F>(
    filter: Filter,
    timeout: std::time::Duration,
    mut on_event: F,
) -> std::result::Result<usize, NostrBlueError>
where
    F: FnMut(nostr::event::Event),
{
    stream_events_immediate_with_origin(filter, timeout, move |_, event| on_event(event)).await
}

/// Scale a per-relay `limit` when fanning one author-scoped stream across
/// multiple outbox relays so total streamed events stay bounded instead of
/// multiplying `base_limit` by 25–35 relays.
///
/// For `base_limit = 25`: 1–4 relays keep `25`, 10 relays get `10`, 25 relays
/// get `8` (leveraging `verify_subscriptions(true)`'s pre-verification limit
/// enforcement on single-filter REQs).
pub(crate) fn scale_outbox_stream_limit(base_limit: usize, relay_count: usize) -> usize {
    if relay_count <= 1 || base_limit == 0 {
        return base_limit;
    }
    let floor = 8.min(base_limit);
    (base_limit.saturating_mul(4) / relay_count).clamp(floor, base_limit)
}

/// Fan out per-relay `Relay::stream_events` calls via `FuturesUnordered` with
/// quorum-EOSE early exit instead of `pool::stream_events`'s double `join_all`
/// (which stalls event #1 until every relay finishes subscribing and waits for
/// ALL relays to EOSE or hit the full timeout).
///
/// Preserves per-relay origin delivery without cross-relay deduplication so
/// origin-aware callers (e.g. notifications pagination) observe every relay's
/// true page floor. Dropping unfinished per-relay streams triggers
/// `SubscriptionActivityEventStream::Drop`, cancelling straggler REQs cleanly.
async fn stream_targeted_relays_quorum<F>(
    client: &Client,
    targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)>,
    timeout: std::time::Duration,
    author_set: Option<&std::collections::HashSet<&nostr::key::PublicKey>>,
    on_event: &mut F,
) -> Option<usize>
where
    F: FnMut(&nostr::types::url::RelayUrl, nostr::event::Event),
{
    use futures::stream::{FuturesUnordered, StreamExt};
    use nostr_sdk::relay::ReqExitPolicy;

    let mut pool_relays = client.relays().all().await;
    let mut resolved = Vec::with_capacity(targets.len());
    for (url, filters) in targets {
        if let Some(relay) = pool_relays.remove(&url) {
            resolved.push((url, relay, filters));
        }
    }
    if resolved.is_empty() {
        return None;
    }

    let total_targets = resolved.len();
    let quorum = super::eose::fetch_quorum_threshold(total_targets);
    let min_collect = std::time::Duration::from_secs(2);
    let post_quorum_grace = std::time::Duration::from_millis(800);
    let started_at = universal_time::Instant::now();

    let (tx, mut rx) =
        tokio::sync::mpsc::unbounded_channel::<(nostr::types::url::RelayUrl, nostr::event::Event)>();
    let mut tasks = FuturesUnordered::new();

    for (url, relay, filters) in resolved {
        let tx = tx.clone();
        tasks.push(async move {
            match relay
                .stream_events(filters)
                .timeout(timeout)
                .policy(ReqExitPolicy::ExitOnEOSE)
                .await
            {
                Ok(mut stream) => {
                    while let Some(item) = stream.next().await {
                        match item {
                            Ok(event) => {
                                if tx.send((url.clone(), event)).is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                log::debug!("Per-relay stream item from {url} failed: {e}");
                            }
                        }
                    }
                }
                Err(e) => {
                    log::debug!("Per-relay stream to {url} failed to open: {e}");
                }
            }
        });
    }
    drop(tx);

    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    let mut grace_fut: Option<
        std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    > = None;
    let mut min_floor_fut: Option<
        std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    > = None;

    let mut count = 0usize;
    let mut completed = 0usize;

    loop {
        if grace_fut.is_none() && completed >= quorum && completed < total_targets {
            if count > 0 || started_at.elapsed() >= min_collect {
                grace_fut = Some(Box::pin(crate::platform::timer::sleep_send(
                    post_quorum_grace,
                )));
                min_floor_fut = None;
            } else if min_floor_fut.is_none() {
                let remaining = min_collect.saturating_sub(started_at.elapsed());
                min_floor_fut = Some(Box::pin(crate::platform::timer::sleep_send(remaining)));
            }
        }

        tokio::select! {
            _ = &mut deadline => {
                log::debug!(
                    "Quorum immediate stream hit timeout after {completed}/{total_targets} relays, {count} events"
                );
                break;
            }
            _ = async {
                if let Some(fut) = grace_fut.as_mut() {
                    fut.await;
                }
            }, if grace_fut.is_some() => {
                log::debug!(
                    "Quorum immediate stream exited after grace tail ({completed}/{total_targets} relays, {count} events)"
                );
                break;
            }
            _ = async {
                if let Some(fut) = min_floor_fut.as_mut() {
                    fut.await;
                }
            }, if min_floor_fut.is_some() => {
                min_floor_fut = None;
                if completed >= quorum && completed < total_targets && grace_fut.is_none() {
                    grace_fut = Some(Box::pin(crate::platform::timer::sleep_send(
                        post_quorum_grace,
                    )));
                }
            }
            maybe_item = rx.recv() => {
                match maybe_item {
                    Some((url, event)) => {
                        if let Some(authors) = author_set
                            && !authors.contains(&event.pubkey)
                        {
                            continue;
                        }
                        on_event(&url, event);
                        count += 1;
                    }
                    None => break,
                }
            }
            next_done = tasks.next() => {
                match next_done {
                    Some(()) => {
                        completed += 1;
                    }
                    None => {
                        // Drain any remaining buffered items already sent before exit.
                        while let Ok((url, event)) = rx.try_recv() {
                            if let Some(authors) = author_set
                                && !authors.contains(&event.pubkey)
                            {
                                continue;
                            }
                            on_event(&url, event);
                            count += 1;
                        }
                        break;
                    }
                }
            }
        }
    }

    // Drain events already queued in `rx` before dropping unfinished tasks.
    while let Ok((url, event)) = rx.try_recv() {
        if let Some(authors) = author_set
            && !authors.contains(&event.pubkey)
        {
            continue;
        }
        on_event(&url, event);
        count += 1;
    }
    drop(tasks);
    Some(count)
}

/// Origin-aware variant of [`stream_events_immediate`]: the per-event callback
/// also receives the relay the event arrived from.
///
/// Needed by callers that paginate with a single shared `until` cursor across
/// heterogeneous relays (e.g. notifications): every relay answers the same
/// `limit`-bounded page, so the cursor must advance to the newest per-relay
/// page boundary (the max of the per-relay oldest events). A cursor derived
/// from the global oldest event lets a sparse relay's deep history jump the
/// cursor past denser relays' un-fetched middle bands, permanently skipping
/// them.
pub async fn stream_events_immediate_with_origin<F>(
    filter: Filter,
    timeout: std::time::Duration,
    mut on_event: F,
) -> std::result::Result<usize, NostrBlueError>
where
    F: FnMut(&nostr::types::url::RelayUrl, nostr::event::Event),
{
    use futures::StreamExt;
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;

    // Wait for user relay lists if signer is present. No-op for callers
    // gated on USER_RELAYS_APPLIED (canonical pattern) and for logged-out
    // users; 5s matches the caller convention (notifications/use_feed) so
    // ungated callers don't stream against DEFAULT relays on cold starts
    // where NIP-65 takes longer than the old 500ms.
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "stream_events_immediate",
    )
    .await;
    let client = get_client().ok_or(NostrBlueError::Other("Client not initialized".into()))?;
    ensure_relays_ready(&client).await;

    let filter_authors = filter.authors.clone();
    let author_set: Option<std::collections::HashSet<_>> = filter_authors
        .as_ref()
        .map(|authors| authors.iter().collect());

    // READ-capability filter: DISCOVERY-only indexer relays are connected pool
    // members but never serve subscribe/stream REQs.
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
        .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
        .collect();

    if !connected_urls.is_empty() {
        let mut targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
        if let Some(ref authors) = filter_authors
            && !authors.is_empty()
        {
            let author_vec: Vec<nostr::key::PublicKey> = authors.iter().copied().collect();
            let plan = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                &client,
                &author_vec,
                false,
            )
            .await;
            if !plan.relay_authors.is_empty() {
                let relay_count = plan.relay_authors.len();
                let scaled_limit = filter
                    .limit
                    .map(|lim| scale_outbox_stream_limit(lim, relay_count));
                for (relay_url, assigned_authors) in plan.relay_authors {
                    let mut per_relay = filter.clone();
                    per_relay.authors = Some(assigned_authors.into_iter().collect());
                    if let Some(lim) = scaled_limit {
                        per_relay.limit = Some(lim);
                    }
                    targets.push((relay_url, vec![per_relay]));
                }
            }
        }
        if targets.is_empty() {
            targets = connected_urls
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
        }

        log::info!(
            "Immediate streaming from {} targeted relays (quorum-EOSE)",
            targets.len()
        );
        if let Some(count) = stream_targeted_relays_quorum(
            &client,
            targets,
            timeout,
            author_set.as_ref(),
            &mut on_event,
        )
        .await
        {
            log::info!("Immediate stream completed: {} events", count);
            return Ok(count);
        }
        log::warn!(
            "Immediate stream targets unavailable in pool; falling back to gossip stream"
        );
    } else {
        log::warn!("No connected relays for immediate stream, falling back to gossip stream");
    }

    // Gossip fallback when no connected/targeted relays were available.
    let mut stream = client.stream_events(filter).timeout(timeout).await?;

    let mut count = 0;
    while let Some((url, result)) = stream.next().await {
        let Ok(event) = result else {
            continue;
        };
        if let Some(ref authors) = author_set
            && !authors.contains(&event.pubkey)
        {
            continue;
        }
        on_event(&url, event);
        count += 1;
    }

    log::info!("Immediate stream completed: {} events", count);
    Ok(count)
}

/// Stream profile events by merging multiple relay sources simultaneously.
///
/// Fires queries to ALL of these sources in parallel and merges results with
/// EventId deduplication (mirrors the SDK's own merge pattern at
/// `pool/mod.rs:1267-1313` and multi-source fan-out):
///
/// 1. **Connected pool relays** (`stream_events_from`): immediate events from
///    damus.io, nos.lol, the user's read relays, etc. Starts streaming within
///    milliseconds — finds the author's content if it happens to be on any
///    general relay.
/// 2. **SDK gossip** (`stream_events`): discovers the author's NIP-65 write
///    relays automatically using our DISCOVERY-flagged indexers for relay-list
///    lookup. Takes 3–10s on cold start (relay discovery); near-instant if the
///    gossip store already has the relay list (from prior kind 10002 ingestion
///    within the 60-min freshness window). Finds content that connected relays
///    don't have.
/// 3. **Targeted outbox relays** (when `write_relay_urls` is non-empty):
///    connects ephemerally to the author's resolved write relays and streams
///    directly. Fastest when relays are already known (from Effect 3's
///    background resolution).
///
/// Events from whichever source delivers first paint immediately; other sources
/// fill in additional events as they arrive: fire to everything
/// available, merge with dedup.
///
/// Returns the total number of unique events delivered to `on_event`.
pub async fn stream_profile_events_from_relays<F>(
    filter: Filter,
    write_relay_urls: &[String],
    timeout: std::time::Duration,
    mut on_event: F,
) -> std::result::Result<usize, NostrBlueError>
where
    F: FnMut(nostr::event::Event),
{
    use futures::StreamExt;
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;

    // Gates: ensure relays are connected and user relay lists are applied
    // (5s defense-in-depth — see stream_events_immediate above).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "stream_profile_events",
    )
    .await;
    let client = get_client().ok_or(NostrBlueError::Other("Client not initialized".into()))?;
    ensure_relays_ready(&client).await;

    // Extract author set for client-side filtering (defense-in-depth against
    // misbehaving relays that ignore filter authors).
    let filter_authors = filter.authors.clone();
    let author_set: Option<std::collections::HashSet<nostr::key::PublicKey>> = filter_authors
        .as_ref()
        .map(|authors| authors.iter().copied().collect());

    // Multi-source merge channel (matches SDK's pool/mod.rs:1269 capacity).
    let (tx, mut rx) = tokio::sync::mpsc::channel::<nostr::event::Event>(512);

    // ── Source 1: Connected pool relays (immediate) ──
    {
        let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
        let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
            .iter()
            .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
            .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
            .collect();
        if !connected_urls.is_empty() {
            let tx = tx.clone();
            let client = client.clone();
            let filter = filter.clone();
            crate::platform::spawn::spawn_catch_unwind(
                "profile_connected_stream",
                async move {
                    log::info!(
                        "Profile connected-relays stream: {} relays",
                        connected_urls.len()
                    );
                    let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = connected_urls
                        .into_iter()
                        .map(|u| (u, vec![filter.clone()]))
                        .collect();
                    match client.stream_events(targets).timeout(timeout).await {
                        Ok(mut stream) => {
                            // 0.45: items are `(RelayUrl, Result<Event, Error>)`;
                            // per-relay errors are skipped.
                            while let Some((_url, result)) = stream.next().await {
                                if let Ok(event) = result
                                    && tx.send(event).await.is_err() {
                                        break;
                                    }
                            }
                        }
                        Err(e) => log::warn!("Connected-relays stream failed: {}", e),
                    }
                },
            );
        }
    }

    // ── Source 2: SDK gossip (discovers author's write relays via NIP-65) ──
    {
        let tx = tx.clone();
        let client = client.clone();
        let filter = filter.clone();
        crate::platform::spawn::spawn_catch_unwind("profile_gossip_stream", async move {
            log::info!("Profile gossip stream starting");
            match client.stream_events(filter).timeout(timeout).await {
                Ok(mut stream) => {
                    while let Some((_url, result)) = stream.next().await {
                        if let Ok(event) = result
                            && tx.send(event).await.is_err() {
                                break;
                            }
                    }
                }
                Err(e) => log::warn!("Gossip stream failed: {}", e),
            }
        });
    }

    // ── Source 3 (optional): Targeted outbox relays if known ──
    if !write_relay_urls.is_empty() {
        let tx = tx.clone();
        let client = client.clone();
        let filter = filter.clone();
        let urls = write_relay_urls.to_vec();
        crate::platform::spawn::spawn_catch_unwind("profile_outbox_stream", async move {
            let ephemeral =
                crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &urls)
                    .await;
            if ephemeral.connected.is_empty() {
                ephemeral.cleanup().await;
                return;
            }
            let connected: Vec<nostr::types::url::RelayUrl> = ephemeral
                .connected
                .iter()
                .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
                .collect();
            log::info!("Profile outbox stream: {} relays", connected.len());
            let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = connected
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            match client.stream_events(targets).timeout(timeout).await {
                Ok(mut stream) => {
                    while let Some((_url, result)) = stream.next().await {
                        if let Ok(event) = result
                            && tx.send(event).await.is_err() {
                                break;
                            }
                    }
                }
                Err(e) => log::warn!("Outbox stream failed: {}", e),
            }
            ephemeral.cleanup().await;
        });
    }

    drop(tx); // All senders spawned; drop original so rx ends when all finish.

    // ── Consumer: merge with EventId dedup + author filter ──
    let mut seen: std::collections::HashSet<nostr::event::EventId> = std::collections::HashSet::new();
    let mut count = 0;
    while let Some(event) = rx.recv().await {
        if let Some(ref authors) = author_set
            && !authors.contains(&event.pubkey) {
                continue;
            }
        if seen.insert(event.id) {
            on_event(event);
            count += 1;
        }
    }

    log::info!("Profile multi-source stream completed: {} unique events", count);
    Ok(count)
}
/// Stream video events from connected `READ` relays plus the dedicated
/// `GOSSIP`-only video specialty relay in a single targeted stream.
pub async fn stream_video_events_from_connected_relays_batched<F>(
    filter: Filter,
    timeout: std::time::Duration,
    batch_size: usize,
    mut on_batch: F,
) -> std::result::Result<usize, String>
where
    F: FnMut(Vec<nostr::event::Event>),
{
    use futures::StreamExt;
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
    if batch_size == 0 {
        return Err("batch_size must be greater than 0".to_string());
    }
    let client = get_client().ok_or("Client not initialized")?;
    let (_, video_relay_url) = futures::join!(
        ensure_relays_ready(&client),
        crate::stores::relay::ensure_video_relay_url(&client, std::time::Duration::from_secs(3)),
    );
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let mut target_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
        .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
        .collect();
    if let Some(video_url_str) = video_relay_url
        && let Ok(video_url) = nostr::types::url::RelayUrl::parse(&video_url_str)
        && !target_urls.contains(&video_url)
    {
        target_urls.push(video_url);
    }
    if target_urls.is_empty() {
        log::warn!("No connected relays for video stream; falling back to gossip stream");
        return stream_events_batched(filter, timeout, batch_size, on_batch).await;
    }
    let filter_authors = filter.authors.clone();
    let author_set: Option<std::collections::HashSet<_>> = filter_authors
        .as_ref()
        .map(|authors| authors.iter().collect());
    let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = target_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    log::info!(
        "Streaming video events from {} targeted relays",
        targets.len()
    );
    let mut stream = client
        .stream_events(targets)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to create video stream: {}", e))?;
    let mut accepted_count = 0;
    let mut batch = Vec::with_capacity(batch_size);
    let mut seen = std::collections::HashSet::new();
    while let Some((_url, result)) = stream.next().await {
        let Ok(event) = result else {
            continue;
        };
        if let Some(ref authors) = author_set
            && !authors.contains(&event.pubkey)
        {
            continue;
        }
        if !seen.insert(event.id) {
            continue;
        }
        batch.push(event);
        accepted_count += 1;
        if batch.len() >= batch_size {
            let items = std::mem::take(&mut batch);
            batch.reserve(batch_size);
            on_batch(items);
        }
    }
    if !batch.is_empty() {
        on_batch(batch);
    }
    log::info!("Video stream completed: {} unique events", accepted_count);
    Ok(accepted_count)
}

#[cfg(test)]
mod tests {
    use super::scale_outbox_stream_limit;

    #[test]
    fn scale_outbox_stream_limit_bounds_multi_relay_fanout() {
        assert_eq!(scale_outbox_stream_limit(25, 0), 25);
        assert_eq!(scale_outbox_stream_limit(25, 1), 25);
        assert_eq!(scale_outbox_stream_limit(25, 4), 25);
        assert_eq!(scale_outbox_stream_limit(25, 10), 10);
        assert_eq!(scale_outbox_stream_limit(25, 25), 8);
        assert_eq!(scale_outbox_stream_limit(25, 35), 8);
        assert_eq!(scale_outbox_stream_limit(5, 25), 5);
        assert_eq!(scale_outbox_stream_limit(0, 10), 0);
    }
}
