use super::super::signals::get_client;
use super::*;
use crate::stores::relay;
use std::time::Duration;

/// Fetch events using gossip (automatic relay routing)
///
/// This function waits for user relay lists (kind 10002) to be applied before
/// fetching, ensuring gossip routing uses the correct relays for signed-in users.
///
/// Ordering (R7): the readiness wait runs BEFORE the client is acquired. A
/// login/logout during the wait rebuilds `NOSTR_CLIENT`; reading it first
/// would leave the fetch on the old, shut-down client.
pub async fn fetch_events_aggregated_outbox(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    crate::stores::relay::wait_for_user_relays(
        Duration::from_millis(500),
        "fetch_events_aggregated_outbox",
    )
    .await;
    let client = get_client().ok_or("Client not initialized")?;
    fetch_events_aggregated_outbox_with_client(&client, filter, timeout).await
}
/// Internal: Fetch events using gossip with provided client (avoids re-reading NOSTR_CLIENT)
///
/// Dioxus pattern: Get client once, pass same instance through all async operations.
/// Callers hold an explicit `client`, so the readiness wait below cannot
/// re-target it at a rebuilt client — the global wrapper
/// ([`fetch_events_aggregated_outbox`]) performs the wait before acquisition.
pub(crate) async fn fetch_events_aggregated_outbox_with_client(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    ensure_relays_ready(client).await;
    let filter_authors = filter.authors.clone();

    // Two-pass greedy set-cover outbox bypass for multi-author filters:
    // works around the upstream GossipRelayResolver HashMap::extend overwrite
    // bug when hint/most_received relays collide with NIP-65 write relays.
    if let Some(ref authors) = filter_authors
        && authors.len() > 1 {
            let author_vec: Vec<PublicKey> = authors.iter().copied().collect();
            let plan = crate::stores::relay::coverage::compute_outbox_plan(&author_vec, 2, 12);
            if !plan.is_empty() {
                let mut covered_authors: std::collections::HashSet<PublicKey> =
                    std::collections::HashSet::new();
                let plan_urls: Vec<String> = plan.iter().map(|(url, _)| url.to_string()).collect();
                let ephemeral =
                    crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                        client,
                        &plan_urls,
                    )
                    .await;
                let connected_norm: std::collections::HashSet<String> = ephemeral
                    .connected
                    .iter()
                    .map(|u| crate::utils::relay::normalize_known_relay_url(u))
                    .collect();
                let mut targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
                for (url, pks) in plan {
                    let norm = crate::utils::relay::normalize_known_relay_url(url.as_str());
                    if connected_norm.contains(&norm) && !pks.is_empty() {
                        // Only mark authors as covered when their planned relay
                        // actually connected; authors whose planned relays failed
                        // to connect fall through into `uncovered`.
                        covered_authors.extend(pks.iter().copied());
                        let mut relay_filter = filter.clone();
                        relay_filter.authors = Some(pks.into_iter().collect());
                        targets.push((url, vec![relay_filter]));
                    }
                }
                let uncovered: Vec<PublicKey> = author_vec
                    .iter()
                    .copied()
                    .filter(|pk| !covered_authors.contains(pk))
                    .collect();
                if !targets.is_empty() {
                    let targeted_res = fetch_events_quorum_targeted(
                        client,
                        targets,
                        timeout,
                        10_000,
                        Duration::ZERO,
                    )
                    .await;
                    ephemeral.cleanup().await;
                    let targeted_ok = targeted_res.is_ok();
                    let mut merged: std::collections::HashMap<EventId, nostr::event::Event> =
                        std::collections::HashMap::new();
                    if let Ok(events) = targeted_res {
                        let validated = super::super::facade::validate_against_filters(
                            std::slice::from_ref(&filter),
                            events,
                        );
                        for e in validated {
                            if authors.contains(&e.pubkey) {
                                merged.insert(e.id, e);
                            }
                        }
                    }
                    let mut uncovered_ok = true;
                    if !uncovered.is_empty() {
                        let mut fallback_filter = filter.clone();
                        fallback_filter.authors = Some(uncovered.into_iter().collect());
                        match Box::pin(fetch_events_from_connected_relays_with_client(
                            client,
                            fallback_filter,
                            timeout.min(Duration::from_secs(5)),
                        ))
                        .await
                        {
                            Ok(extra) => {
                                for e in extra {
                                    if authors.contains(&e.pubkey) {
                                        merged.insert(e.id, e);
                                    }
                                }
                            }
                            Err(_) => {
                                uncovered_ok = false;
                            }
                        }
                    }
                    // When both targeted outbox and uncovered passes completed cleanly,
                    // return directly (including `Ok(Vec::new())` on genuinely empty results)
                    // instead of falling through to a redundant second multi-author outbox plan.
                    if !merged.is_empty() || (targeted_ok && uncovered_ok) {
                        return Ok(merged.into_values().collect());
                    }
                } else {
                    ephemeral.cleanup().await;
                }
            }
        }

    let events = fetch_events_quorum_multi(
        client,
        vec![filter.clone()],
        timeout,
        10_000,
        Duration::ZERO,
    )
    .await
    .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let validated = super::super::facade::validate_against_filters(
        std::slice::from_ref(&filter),
        events,
    );
    let filtered_events: Vec<nostr::event::Event> = if let Some(ref authors) = filter_authors {
        let author_set: std::collections::HashSet<_> = authors.iter().collect();
        validated
            .into_iter()
            .filter(|e| author_set.contains(&e.pubkey))
            .collect()
    } else {
        validated
    };
    Ok(filtered_events)
}
/// Fetch events from database only (instant, for initial display)
///
/// This is Phase 1 of profile loading - shows cached data immediately.
/// Call `fetch_profile_events_from_relays` afterward for fresh data.
pub async fn fetch_profile_events_db(
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    match client.database().query(filter).await {
        Ok(events) => {
            let count = events.len();
            log::info!("Profile DB: loaded {} events instantly", count);
            Ok(events.into_iter().collect())
        }
        Err(e) => {
            log::warn!("Profile DB query failed: {}", e);
            Ok(Vec::new())
        }
    }
}
/// Fetch events from relays only (for background refresh)
///
/// This is Phase 2 of profile loading - fetches fresh data from relays.
/// Uses gossip/outbox routing for efficient relay selection.
pub async fn fetch_profile_events_from_relays(
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    ensure_relays_ready(&client).await;
    match super::super::streaming::collect_stream_events(&client, filter, timeout).await {
        Ok(events) => {
            let count = events.len();
            log::info!("Profile relays: fetched {} events", count);
            Ok(events)
        }
        Err(e) => {
            log::warn!("Profile relay fetch failed: {}", e);
            Err(format!("Relay fetch failed: {}", e))
        }
    }
}


/// Fetch events from connected relays only (bypasses gossip discovery)
///
/// FAST alternative to fetch_events_aggregated_outbox for pagination:
/// 1. Only queries already-connected relays (no relay discovery)
/// 2. Bypasses the gossip model - no NIP-65 lookups per author
/// 3. Returns results much faster but may miss events from unconnected relays
///
/// Includes client-side author filtering for defense-in-depth against
/// misbehaving relays that ignore filter authors.
pub async fn fetch_events_from_connected_relays(
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    fetch_events_from_connected_relays_with_client(&client, filter, timeout).await
}

/// Pagination broaden-pass variant of [`fetch_events_from_connected_relays`]:
/// identical fetch, but skips the 2s NIP-65 read-relay quorum wait.
///
/// Mid-pagination the pool is already warm and the user is actively
/// waiting for the page — the quorum wait is pure added latency there
/// (it burns its full 2s whenever a read relay is flapping). Used by the
/// profile Posts/Replies loaders when a page from the author's write
/// relays comes back short and the connected pool needs one sweep
/// before "end of feed" may be concluded.
pub async fn fetch_events_from_connected_relays_background(
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    fetch_events_from_connected_relays_background_with_client(&client, filter, timeout).await
}
/// Internal: connected relays fetch using provided client (avoids re-reading NOSTR_CLIENT)
///
/// Dioxus pattern: Get client once, pass same instance through all async operations.
/// No locks held across await points.
pub(crate) async fn fetch_events_from_connected_relays_with_client(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_from_connected_relays_inner(client, filter, timeout, true).await
}

/// F3: background-backfill variant — identical fetch, but skips the 2s
/// NIP-65 read-relay quorum wait. Background data (interaction-count
/// backfills, warm-ups) converges from whatever relay set is already
/// connected; making the user wait for the full read set only adds
/// latency to non-critical fetches.
pub async fn fetch_events_from_connected_relays_background_with_client(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_from_connected_relays_inner(client, filter, timeout, false).await
}

pub(super) async fn fetch_events_from_connected_relays_inner(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: std::time::Duration,
    wait_quorum: bool,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
    relay::connection::ensure_relays_ready(client).await;
    // Snapshot guard: `fetch_events_from` silently skips pool members that
    // are still handshaking (NotReady is logged-and-skipped inside the
    // pool), so a snapshot taken during connection warm-up under-serves the
    // fetch — the sparse-first-load race. Wait briefly (bounded) for a
    // quorum of the user's NIP-65 read relays before snapshotting; no-op
    // when the quorum already holds or the user has no read relays.
    // Background backfills (F3) skip the wait entirely.
    if wait_quorum {
        relay::wait_for_user_read_relays_quorum(
            client,
            std::time::Duration::from_secs(2),
            relay::USER_READ_RELAY_QUORUM_FRACTION,
            "fetch_events_from_connected",
        )
        .await;
    }
    let relays = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await;
    let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
        .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
        .collect();
    // F1: drop relays that recently refused a subscription (CLOSED with
    // error/auth/block) — re-issuing REQs to them is guaranteed waste.
    let (connected_urls, refused_urls) = relay::refusal::partition_refused(connected_urls);
    if !refused_urls.is_empty() {
        log::info!(
            "Skipping {} recently-refused relays: {:?}",
            refused_urls.len(),
            refused_urls
        );
    }
    if connected_urls.is_empty() {
        log::warn!("No connected relays, falling back to gossip fetch");
        return fetch_events_aggregated_outbox_with_client(client, filter.clone(), timeout).await;
    }
    log::info!(
        "Fast fetching from {} connected relays (bypassing gossip)",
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
    let events = fetch_events_quorum_targeted(client, targets, timeout, 10_000, Duration::ZERO)
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let validated = super::super::facade::validate_against_filters(
        std::slice::from_ref(&filter),
        events,
    );
    let result: Vec<nostr::event::Event> = validated
        .into_iter()
        .filter(|event| {
            if let Some(ref authors) = author_set {
                authors.contains(&event.pubkey)
            } else {
                true
            }
        })
        .collect();
    log::info!(
        "Fast fetch completed: {} events (after filtering)",
        result.len()
    );
    Ok(result)
}

/// Count-backfill relay budget (3c-8). The interaction-count backfill is
/// background data — it only needs to sweep the space
/// eventually, not watch all of it at once (per-note engagement REQs
/// go to the author's inbox + seen-on relays; background sweeps cap
/// fan-out at `RELAYS_PER_PASS = 5`). A broadcast here sends the same
/// filter to every connected relay (~7-8), and their EOSE pages land
/// together: ~50/page × N relays raw parse+verify+save on the single
/// wasm thread (measured as a 2450ms stall with one count_fetch span
/// open). Capping to the top coverage relays cuts that multiplier;
/// whatever they miss converges via the live interaction stream.
const COUNT_BACKFILL_MAX_TARGET_RELAYS: usize = 3;
/// Below this many coverage-ranked candidates survive the
/// connected ∩ not-refused intersection the flush degrades to the
/// broadcast path (sparse coverage map, early boot, most-covered relays
/// refused) — a single target relay is too thin for count coverage.
const COUNT_BACKFILL_MIN_TARGET_RELAYS: usize = 2;
/// How many coverage-ranked URLs to consider before intersecting with
/// the connected pool — headroom so refusals/disconnects don't starve
/// the cap.
const COUNT_BACKFILL_RANK_POOL: usize = 8;

/// Pure selection step of
/// [`fetch_events_from_author_coverage_relays_with_client`]:
/// coverage-ranked URLs ∩ connected pool URLs, rank order preserved,
/// capped at `max`.
pub(super) fn intersect_ranked_with_connected(
    ranked: &[String],
    connected: &std::collections::HashSet<String>,
    max: usize,
) -> Vec<String> {
    ranked
        .iter()
        .filter(|url| {
            let norm = crate::utils::relay::normalize_known_relay_url(url);
            connected.contains(&norm) || connected.contains(url.as_str())
        })
        .take(max)
        .cloned()
        .collect()
}

/// Targeted fetch for the interaction-count backfill (3c-8): rank relays
/// by how many of `authors` they cover (NIP-65 lists + event provenance +
/// p-tag hints — see `relay::coverage::top_relays_by_author_coverage`,
/// the same signal the following-feed negentropy sync targets) and send
/// the filter ONLY to the top [`COUNT_BACKFILL_MAX_TARGET_RELAYS`] of
/// those that are connected and not recently refused, via the SDK's
/// per-relay targeted fetch (`ReqTarget::manual` — the same
/// `Vec<(RelayUrl, Vec<Filter>)>` shape as the broadcast path, just
/// fewer entries).
///
/// Degradation ladder:
/// - no authors / fewer than [`COUNT_BACKFILL_MIN_TARGET_RELAYS`]
///   candidates survive → the broadcast path (previous behavior);
/// - no connected relays at all → the broadcast path's own gossip
///   fallback.
///
/// The caller's database leg is unaffected: only the relay fan-out
/// shrinks.
pub async fn fetch_events_from_author_coverage_relays_with_client(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: Duration,
    authors: &[PublicKey],
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    if authors.is_empty() {
        return fetch_events_from_connected_relays_background_with_client(
            client, filter, timeout,
        )
        .await;
    }

    relay::connection::ensure_relays_ready(client).await;
    let ranked =
        relay::coverage::top_relays_by_author_coverage(authors, COUNT_BACKFILL_RANK_POOL);
    // Intersect with connected pool members by URL string — the same
    // matching the following-feed sync target resolution uses.
    use nostr_sdk::relay::{RelayCapabilities, RelayStatus as PoolRelayStatus};
    let connected: std::collections::HashSet<String> = client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected)
        .map(|(url, _)| crate::utils::relay::normalize_known_relay_url(url.as_str()))
        .collect();
    let candidates = intersect_ranked_with_connected(
        &ranked,
        &connected,
        COUNT_BACKFILL_MAX_TARGET_RELAYS,
    );
    // F1: never re-REQ a relay that recently refused a subscription.
    let target_urls: Vec<RelayUrl> = {
        let parsed: Vec<RelayUrl> = candidates
            .iter()
            .filter_map(|u| RelayUrl::parse(u.as_str()).ok())
            .collect();
        let (ok, refused) = relay::refusal::partition_refused(parsed);
        if !refused.is_empty() {
            log::info!(
                "Count backfill: skipping {} recently-refused coverage relays",
                refused.len()
            );
        }
        ok
    };
    if target_urls.len() < COUNT_BACKFILL_MIN_TARGET_RELAYS {
        log::info!(
            "Count backfill: only {} coverage relays connected+clean ({} ranked, {} connected) — broadcasting",
            target_urls.len(),
            ranked.len(),
            connected.len()
        );
        return fetch_events_from_connected_relays_background_with_client(
            client, filter, timeout,
        )
        .await;
    }
    log::info!(
        "Count backfill: targeting {} author-coverage relays of {} connected ({} ranked candidates, {} authors)",
        target_urls.len(),
        connected.len(),
        ranked.len(),
        authors.len()
    );
    let targets: Vec<(RelayUrl, Vec<Filter>)> = target_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let events = fetch_events_quorum_targeted(client, targets, timeout, 10_000, Duration::ZERO)
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let result = super::super::facade::validate_against_filters(
        std::slice::from_ref(&filter),
        events,
    );
    log::info!(
        "Count backfill targeted fetch completed: {} events",
        result.len()
    );
    Ok(result)
}

/// Snapshot the connected READ-capability pool relays after the same
/// readiness gates as [`fetch_events_from_connected_relays_with_client`]
/// (relay warm-up + the user's NIP-65 read-relay quorum). This is the
/// relay set per-relay pagination walks — the snapshot IS the session's
/// live set (churned-out relays are pruned from the cursor state,
/// churned-in ones arm at the global bound).
pub async fn connected_read_relay_urls(
    client: &std::sync::Arc<Client>,
    context: &str,
) -> Vec<nostr::types::url::RelayUrl> {
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
    relay::connection::ensure_relays_ready(client).await;
    relay::wait_for_user_read_relays_quorum(
        client,
        std::time::Duration::from_secs(2),
        relay::USER_READ_RELAY_QUORUM_FRACTION,
        context,
    )
    .await;
    let urls: Vec<nostr::types::url::RelayUrl> = client
        .relays()
        .await
        .iter()
        .filter(|(_, r)| r.status() == PoolRelayStatus::Connected && r.capabilities().has_read())
        .map(|(url, _)| url.clone())
        .collect();
    // F1: per-relay pagination must not walk relays that just refused a
    // subscription — their pages would be all-refusal.
    let (ok, refused) = relay::refusal::partition_refused(urls);
    if !refused.is_empty() {
        log::info!(
            "{}: skipping {} recently-refused relays: {:?}",
            context,
            refused.len(),
            refused
        );
    }
    ok
}

/// One relay's page in a per-relay fetch.
#[derive(Debug, Clone)]
pub struct RelayPageResult {
    pub url: nostr::types::url::RelayUrl,
    pub events: Vec<nostr::event::Event>,
    /// True when the page ended with a clean EOSE. `false` = the relay
    /// **stalled**: it refused the REQ (CLOSE notice — auth-required,
    /// "too many subscriptions"), went silent past the deadline,
    /// disconnected mid-page, or the subscribe itself failed. A stalled
    /// relay's deliveries are still returned, but its cursor must not
    /// advance and it must never be treated as empty (bottomed out).
    pub settled: bool,
    /// True when the subscribe handshake consumed >2/3 of the page
    /// deadline (R3 review): the collect loop then only got the ε
    /// remainder, so an empty unsettled page is NOT evidence the relay
    /// is dead — it never had a chance to deliver. The cursor fold must
    /// skip the stall strike for such pages (slow-but-delivering relays
    /// were cycling retire → 120s re-admit → retire). The page duration
    /// stays ≤ `per_relay_timeout`, preserving the W1 single-budget
    /// arithmetic (3 strikes × ~10s vs the 30s load_more watchdog).
    pub handshake_slow: bool,
}

/// Per-relay page fetch: one targeted stream per `(relay, filter)` pair,
/// preserving which relay answered and how its page ended.
///
/// Unlike `fetch_events` (a per-relay union that hides attribution), this
/// drives independent backward cursors per relay — each relay walks its
/// own timeline, so a sparse relay stops re-serving the window a dense
/// relay already paged past. Each target carries its own REQ and its own
/// deadline (same subscription budget as a targeted `fetch_events`).
///
/// Settled-vs-stalled classification relies on a relay-level stream:
/// EOSE ends the stream cleanly, a CLOSE notice yields an error before
/// the end — but the SDK's own timeout auto-close ALSO ends the stream
/// cleanly, indistinguishable from EOSE. The deadline is therefore ours:
/// a relay that has not finished when it fires counts as stalled, and a
/// stream that ends while the relay is no longer connected counts as
/// stalled too (the connection-closed path ends the stream without an
/// EOSE marker).
pub async fn fetch_page_per_relay(
    client: &std::sync::Arc<Client>,
    targets: Vec<(nostr::types::url::RelayUrl, Filter)>,
    per_relay_timeout: std::time::Duration,
) -> Vec<RelayPageResult> {
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;

    // Use `.all()` so GOSSIP-only relays (not just READ) can also be paged directly.
    let pool = client.relays().all().await;
    let timeout_ms = u32::try_from(per_relay_timeout.as_millis()).unwrap_or(u32::MAX);
    let futures = targets
        .into_iter()
        .map(|(url, filter)| {
            let relay = pool.get(&url).cloned();
            async move {
                let Some(relay) = relay else {
                    // Churned out of the pool between snapshot and fetch.
                    return RelayPageResult {
                        url,
                        events: Vec::new(),
                        settled: false,
                        handshake_slow: false,
                    };
                };
                // W1: the subscribe handshake is awaited under the SAME
                // deadline as the collect loop. A half-open relay (TCP up,
                // websocket stalled) can hang `stream_events` far past the
                // 10s per-relay timeout — observed twice as a 30s watchdog
                // reset on a "1 relays (0 settled)" page where the
                // collect-phase deadline never got a chance to run.
                // Timing out here returns settled:false (relay stays armed
                // per the cursor semantics) and frees the page to fold.
                //
                // R2 review: the deadline is ONE budget shared by the
                // subscribe and the collect — the collect gets the
                // REMAINING time, not a fresh full timeout. Two sequential
                // full budgets doubled the worst-case page to ~2×timeout,
                // broke the STALL_STRIKE_OUT arithmetic (3 × ~10s ≈ 30s
                // vs the real ~60s), and could outlast the 30s load_more
                // watchdog (releasing `pagination_loading` while the fetch
                // is still in flight → two concurrent load_mores).
                let page_started = universal_time::Instant::now();
                let mut stream = {
                    // StreamEvents implements IntoFuture (not Future), so
                    // materialize the boxed future for select.
                    let mut subscribe =
                        std::future::IntoFuture::into_future(relay.stream_events(vec![filter]));
                    let deadline = crate::platform::timer::sleep_ms(timeout_ms);
                    futures::pin_mut!(deadline);
                    match futures::future::select(&mut subscribe, deadline).await {
                        futures::future::Either::Left((Ok(stream), _)) => stream,
                        futures::future::Either::Left((Err(e), _)) => {
                            log::debug!("Per-relay page: subscribe to {url} failed: {e}");
                            return RelayPageResult {
                                url,
                                events: Vec::new(),
                                settled: false,
                                handshake_slow: false,
                            };
                        }
                        futures::future::Either::Right(_) => {
                            log::debug!(
                                "Per-relay page: subscribe to {url} timed out after {}ms",
                                timeout_ms
                            );
                            return RelayPageResult {
                                url,
                                events: Vec::new(),
                                settled: false,
                                // Half-open relay (W1's case): strike-eligible
                                // like any other stall — a relay that cannot
                                // complete the REQ handshake must retire
                                // eventually or it pins `exhausted` false
                                // forever. Only a COMPLETED handshake that
                                // consumed most of the budget withholds the
                                // strike below.
                                handshake_slow: false,
                            };
                        }
                    }
                };
                // R3 review: a completed handshake that consumed most of
                // the budget leaves the collect loop an ε-second window —
                // an empty page from it is not liveness evidence.
                let was_handshake_slow =
                    page_started.elapsed().as_millis() * 3 > u128::from(timeout_ms) * 2;
                let mut events = Vec::new();
                let mut errored = false;
                let collect = async {
                    use futures::StreamExt as _;
                    while let Some(item) = stream.next().await {
                        match item {
                            Ok(event) => events.push(event),
                            Err(e) => {
                                log::debug!("Per-relay page: {url} refused the REQ: {e}");
                                errored = true;
                                break;
                            }
                        }
                    }
                };
                let remaining_ms = per_relay_timeout
                    .saturating_sub(page_started.elapsed())
                    .as_millis() as u64;
                let deadline = crate::platform::timer::sleep_ms(
                    u32::try_from(remaining_ms).unwrap_or(u32::MAX),
                );
                futures::pin_mut!(collect, deadline);
                let timed_out = match futures::future::select(collect, deadline).await {
                    futures::future::Either::Left(_) => false,
                    futures::future::Either::Right(_) => true,
                };
                // Dropping the unfinished collect future here drops the
                // stream, which cancels the subscription (Drop sends the
                // CLOSE) — no leaked REQ on a stalled relay.
                let still_connected = relay.status() == PoolRelayStatus::Connected;
                if was_handshake_slow {
                    log::debug!(
                        "Per-relay page: {url} handshake consumed {}ms of the {}ms budget \
                         (collect got the remainder); stall strike withheld",
                        page_started.elapsed().as_millis(),
                        timeout_ms
                    );
                }
                RelayPageResult {
                    url,
                    events,
                    settled: !timed_out && !errored && still_connected,
                    handshake_slow: was_handshake_slow,
                }
            }
        })
        .collect::<Vec<_>>();
    futures::future::join_all(futures).await
}

