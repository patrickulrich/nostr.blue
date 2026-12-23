//! Relay connection management
//!
//! Functions for managing relay connections and fetching events from specific relays.
//! All functions take `client: &Client` as parameter to avoid circular dependencies.
use super::signals::{RELAY_CONNECTED, USER_RELAYS_APPLIED};
use dioxus::signals::ReadableExt;
use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
use nostr_sdk::prelude::*;
use std::time::Duration;

/// Process the result of client.try_connect(), updating RELAY_CONNECTED and logging.
/// Returns true if at least one relay connected.
fn handle_connect_output(output: &Output<()>, log_prefix: &str) -> bool {
    let success_count = output.success.len();
    let failed_count = output.failed.len();
    if success_count > 0 {
        log::info!("{log_prefix}Connected to {success_count} relay(s), {failed_count} failed");
        if !*RELAY_CONNECTED.peek() {
            *RELAY_CONNECTED.write() = true;
        }
        true
    } else {
        log::warn!("{log_prefix}No relays connected after timeout ({failed_count} failed)");
        if *RELAY_CONNECTED.peek() {
            *RELAY_CONNECTED.write() = false;
        }
        false
    }
}

/// Fast relay connection using SDK's try_connect() with timeout
///
/// Uses the SDK's `try_connect()` method which attempts connection within the
/// timeout without spawning background retry tasks on failure. This is faster
/// for initial connection attempts than the polling-based approach.
///
/// # Arguments
/// * `client` - The Nostr client instance
/// * `timeout` - Maximum time to wait for connection
///
/// # Returns
/// `true` if at least one relay connected, `false` if timeout was reached
pub async fn try_connect_relays(client: &Client, timeout: Duration) -> bool {
    // Check if already connected
    let relays = client.relays().await;
    let any_connected = relays
        .values()
        .any(|r| r.status() == PoolRelayStatus::Connected);

    if any_connected {
        log::debug!("[Fast connect] Already connected to at least one relay");
        if !*RELAY_CONNECTED.peek() {
            *RELAY_CONNECTED.write() = true;
        }
        return true;
    }

    log::info!(
        "[Fast connect] Attempting relay connection with {:?} timeout...",
        timeout
    );

    // Use SDK's try_connect which attempts connection with timeout
    // This is faster than spawning connect() and then polling
    // Returns Output<()> with success/failed relay lists
    let output = client.try_connect().timeout(timeout).await;
    handle_connect_output(&output, "[Fast connect] ")
}

/// Wait for at least one relay to be ready before fetching
/// This is needed because connect() is non-blocking and spawns background tasks
/// Ensure at least one relay is connected before fetching
/// Call this before any direct client.fetch_events() calls
///
/// IMPORTANT: Uses a timeout to prevent blocking the WASM event loop indefinitely.
/// In WASM, blocking connect() calls can freeze the entire UI.
///
/// # Arguments
/// * `client` - The Nostr client instance
///
/// IMPORTANT: Takes client as parameter to avoid circular dependency
pub async fn ensure_relays_ready(client: &Client) {
    let relays = client.relays().await;
    let any_connected = relays
        .values()
        .any(|r| r.status() == PoolRelayStatus::Connected);
    if any_connected {
        log::debug!("At least one relay is already connected, proceeding with fetch");
        if !*RELAY_CONNECTED.peek() {
            *RELAY_CONNECTED.write() = true;
        }
        return;
    }
    log::info!("No relays connected, attempting connection with timeout...");
    let output = client
        .try_connect()
        .timeout(Duration::from_secs(3))
        .await;
    handle_connect_output(&output, "");
}

/// Wait until at least one READ|WRITE relay in `client` is connected, driven
/// reactively by `nostr_sdk::monitor::Monitor` (zero 200ms polling).
pub async fn wait_for_any_relay_connected(client: &Client, timeout: Duration) -> bool {
    use futures::FutureExt;
    use nostr_sdk::monitor::MonitorNotification;

    // Subscribe to Monitor BEFORE checking current state so no transition
    // between the snapshot and the await can be missed.
    let mut monitor_rx = crate::stores::nostr_client::subscribe_monitor();

    let relays = client.relays().await;
    if relays.values().any(|r| r.status().is_connected()) {
        if !*RELAY_CONNECTED.peek() {
            *RELAY_CONNECTED.write() = true;
        }
        return true;
    }

    let start = universal_time::Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return false;
        }
        let remaining_ms = timeout
            .saturating_sub(elapsed)
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;

        if monitor_rx.is_some() {
            let event = {
                let rx = monitor_rx.as_mut().expect("checked is_some");
                let recv_fut = rx.recv().fuse();
                let timer_fut = crate::platform::timer::sleep_ms(remaining_ms).fuse();
                futures::pin_mut!(recv_fut, timer_fut);
                futures::select! {
                    ev = recv_fut => Some(ev),
                    _ = timer_fut => None,
                }
            };
            match event {
                Some(Ok(MonitorNotification::StatusChanged {
                    status: PoolRelayStatus::Connected,
                    ..
                }))
                | Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    if client
                        .relays()
                        .await
                        .values()
                        .any(|r| r.status().is_connected())
                    {
                        if !*RELAY_CONNECTED.peek() {
                            *RELAY_CONNECTED.write() = true;
                        }
                        return true;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    monitor_rx = None;
                }
                None => return false,
            }
        } else {
            // Fallback when Monitor is unavailable (e.g. unit tests with a standalone client).
            let output = client
                .try_connect()
                .timeout(timeout.saturating_sub(elapsed))
                .await;
            return handle_connect_output(&output, "[wait_for_any_relay_connected] ");
        }
    }
}

/// Silence window after which a relay the client still considers
/// `Connected` is treated as a zombie socket (see [`revive_stale_pool`]).
pub const ZOMBIE_RELAY_SILENCE_SECS: u64 = 600;

/// Determine whether `url` matches a configured NIP-50 search relay (which
/// uses `verify_subscriptions(false)` so WoT context-expanded hits are not
/// rejected by SDK `received_events > limit` checks).
fn is_configured_search_relay(url: &RelayUrl) -> bool {
    let target = crate::utils::relay::normalize_known_relay_url(url.as_str());
    if dioxus::core::Runtime::try_current().is_some() {
        let configured = super::nip65::SEARCH_RELAYS.peek();
        if !configured.is_empty() {
            return configured
                .iter()
                .any(|u| crate::utils::relay::normalize_known_relay_url(u) == target);
        }
    }
    super::nip65::DEFAULT_SEARCH_RELAYS
        .iter()
        .any(|u| crate::utils::relay::normalize_known_relay_url(u) == target)
}

/// Determine whether `url` matches a configured P2P/Mostro daemon relay (which
/// disables `sleep_when_idle` so persistent GiftWrap subscriptions remain live).
fn is_configured_p2p_relay(url: &RelayUrl) -> bool {
    #[cfg(feature = "mostro")]
    {
        let target = crate::utils::relay::normalize_known_relay_url(url.as_str());
        super::specialty::resolve_p2p_relay_urls()
            .iter()
            .any(|u| crate::utils::relay::normalize_known_relay_url(u) == target)
    }
    #[cfg(not(feature = "mostro"))]
    {
        let _ = url;
        false
    }
}

/// Tear down and rebuild a relay's pool entry while preserving its exact
/// capabilities and active long-lived subscriptions.
///
/// In `nostr-sdk 0.45`, `disconnect_relay` / `relay.disconnect()` marks the
/// relay `Terminated`, after which `connect_relay` / `relay.connect()` is a
/// permanent no-op. Removing with `.force()`, re-adding via granular `AddRelay`
/// builders (preserving client-level proxy/limits/idle config without calling
/// `.opts(...)`), and replaying every saved long-lived subscription is the only
/// way to recover zombie sockets or trigger a fresh NIP-42 `AUTH` challenge.
pub async fn force_reconnect_relay(client: &Client, url: &RelayUrl) -> Result<(), String> {
    let Some(old_relay) = client
        .relay(url.clone())
        .await
        .map_err(|e| format!("lookup relay {url}: {e}"))?
    else {
        return Err(format!("relay {url} is not in pool"));
    };

    let caps = old_relay.capabilities().load();
    let saved_subs: Vec<(nostr::message::SubscriptionId, Vec<Filter>)> = old_relay
        .subscriptions()
        .await
        .into_iter()
        .filter(|(_, filters)| !filters.is_empty())
        .collect();

    client
        .remove_relay(url.clone())
        .force()
        .await
        .map_err(|e| format!("force-remove relay {url}: {e}"))?;

    let mut add = client
        .add_relay(url.clone())
        .capabilities(caps)
        .and_connect();
    if is_configured_search_relay(url)
        || crate::services::admission_policy::relay_key(url.as_str())
            == crate::services::admission_policy::relay_key(super::specialty::urls::RADIO)
    {
        add = add.verify_subscriptions(false);
    }
    if is_configured_p2p_relay(url) {
        add = add.sleep_when_idle(nostr_sdk::relay::SleepWhenIdle::Disabled);
    }
    add.await.map_err(|e| format!("re-add relay {url}: {e}"))?;

    if caps.can_read()
        && !saved_subs.is_empty()
        && let Ok(Some(new_relay)) = client.relay(url.clone()).await
    {
        for (sub_id, filters) in saved_subs {
            if let Err(e) = new_relay.subscribe(filters).with_id(sub_id.clone()).await {
                log::debug!(
                    "force_reconnect_relay: failed to replay sub {:?} on {}: {}",
                    sub_id,
                    url,
                    e
                );
            }
        }
    }
    Ok(())
}

/// Revive the relay pool after a long-idle page wakes up.
///
/// Two failure classes starve an idle page, and neither self-heals:
///
/// - **Zombie sockets** (web only): the SDK cannot send WebSocket pings on
///   WASM (`PingTracker` is a stub on wasm32), so a socket dropped without
///   a close frame — OS sleep, NAT timeout, relay-side idle cull — looks
///   `Connected` forever. `client.connect()` deliberately no-ops for relays
///   it believes are connected, and `disconnect_relay` permanently terminates
///   the relay so `connect_relay` no-ops afterward; instead each zombie is
///   rebuilt via [`force_reconnect_relay`], which preserves capabilities and
///   replays active long-lived REQs.
/// - **Inactive members** (`Idle`/`Sleeping`/`Disconnected`): the SDK's
///   auto-retry may be deep in its backoff (capped at 60s) or — for `Idle`
///   — not scheduled at all. One `client.connect()` wakes every inactive
///   member.
pub async fn revive_stale_pool(client: &Client) {
    let now_secs = Timestamp::now().as_secs();
    let mut zombie_urls: Vec<RelayUrl> = Vec::new();
    {
        // Inspect READ|WRITE members plus any GOSSIP member (DM inbox, Mostro,
        // NIP-29 group) holding live subscriptions; quiet DISCOVERY indexers
        // with no open subs are left untouched.
        let relays = client.relays().all().await;
        for (url, relay) in relays.iter() {
            if relay.status() != PoolRelayStatus::Connected {
                continue;
            }
            let caps = relay.capabilities().load();
            let is_primary = caps.has_any(RelayCapabilities::READ | RelayCapabilities::WRITE);
            if !is_primary && relay.subscriptions().await.is_empty() {
                continue;
            }
            match crate::stores::eose_tracker::EoseTracker::get_last_activity(url.as_str()) {
                Some(last_heard) => {
                    if now_secs.saturating_sub(last_heard) >= ZOMBIE_RELAY_SILENCE_SECS {
                        zombie_urls.push(url.clone());
                    }
                }
                None => {
                    // Never heard from (no completed REQ yet) — leave it
                    // alone; long-lived subs EOSE once on REQ delivery.
                    continue;
                }
            }
        }
    }
    let mut reconnected = 0usize;
    for url in &zombie_urls {
        match force_reconnect_relay(client, url).await {
            Ok(()) => reconnected += 1,
            Err(e) => {
                log::warn!("Wake revival: failed to force-reconnect zombie relay {url}: {e}");
            }
        }
    }
    // Wake Idle/Sleeping/Disconnected members (no-op for connected ones).
    client.connect().await;
    if zombie_urls.is_empty() {
        log::debug!("Wake revival: pool looked healthy (no zombie sockets)");
    } else {
        log::info!(
            "Wake revival: force-reconnected {}/{} zombie relay(s), woke inactive members",
            reconnected,
            zombie_urls.len()
        );
    }
}

/// Safety-net fallback cadence (ms) for [`wait_for_user_relays`]. Production
/// state transitions wake immediately via `nostr_client::notify_readiness_gates()`.
const USER_RELAYS_FALLBACK_MS: u64 = 1_000;

/// One poll's view of the readiness signals — the pure input of
/// [`gate_decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GateSignals {
    /// `HAS_SIGNER`
    pub has_signer: bool,
    /// `USER_RELAYS_APPLIED`
    pub relays_applied: bool,
    /// `user_prefs::AUTH_RESTORING`: the boot-time session restore has not
    /// returned yet, so a signer may still attach.
    pub auth_restoring: bool,
}

/// Outcome of one readiness-gate poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GateOutcome {
    /// Gate satisfied or not applicable: proceed.
    Proceed,
    /// Keep polling: a signer exists (or the boot restore may still attach
    /// one) and the user's NIP-65 relays are not applied yet.
    Wait,
    /// The signer detached while this wait was holding for it (logout): the
    /// request belonged to a session that no longer exists, so the wait is
    /// void rather than satisfied.
    Aborted,
}

/// Pure readiness-gate decision (R7) — evaluated on EVERY poll, never just
/// at entry.
///
/// `entry_had_signer` is `HAS_SIGNER` when the wait began:
///
/// - Entered signed in: `relays_applied` → `Proceed`; still signed in →
///   `Wait`; signer gone → `Aborted` (a logout during the wait must not keep
///   waiting for relays that are being torn down).
/// - Entered signed out: a signer that attached mid-wait (restored session,
///   NIP-46/55 login completing) switches the wait to its relays instead of
///   returning `true` immediately; otherwise the gate only holds while the
///   boot-time session restore is still running and is a no-op for
///   logged-out users.
pub(crate) fn gate_decision(entry_had_signer: bool, signals: GateSignals) -> GateOutcome {
    if entry_had_signer && !signals.has_signer {
        return GateOutcome::Aborted;
    }
    if signals.has_signer {
        return if signals.relays_applied {
            GateOutcome::Proceed
        } else {
            GateOutcome::Wait
        };
    }
    if signals.auth_restoring {
        GateOutcome::Wait
    } else {
        GateOutcome::Proceed
    }
}

/// Wait for `USER_RELAYS_APPLIED`, woken immediately by
/// `nostr_client::notify_readiness_gates()` (with a bounded safety-net fallback
/// timer for any direct signal mutation). Returns `true` when the gate is
/// satisfied (or did not apply), `false` when it timed out or the signer
/// detached mid-wait (logout).
pub async fn wait_for_user_relays(timeout: Duration, context: &str) -> bool {
    use futures::FutureExt;

    let read_signals = || {
        let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.peek();
        GateSignals {
            has_signer: *crate::stores::nostr_client::HAS_SIGNER.peek(),
            relays_applied: *USER_RELAYS_APPLIED.peek(),
            // `AUTH_RESTORING` is also true while the client itself is still
            // booting (before `CLIENT_INITIALIZED`); only the restore window
            // that follows may hold callers.
            auth_restoring: *crate::stores::user_prefs::AUTH_RESTORING.peek() && client_initialized,
        }
    };
    let entry_had_signer = read_signals().has_signer;
    let start = universal_time::Instant::now();
    let notify = crate::stores::nostr_client::readiness_notify();
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        // Arm before evaluating `gate_decision` so no transition is missed.
        notified.as_mut().enable();
        match gate_decision(entry_had_signer, read_signals()) {
            GateOutcome::Proceed => return true,
            GateOutcome::Aborted => {
                log::info!(
                    "{context}: signer detached while waiting for the user relay lists — aborting the wait"
                );
                return false;
            }
            GateOutcome::Wait => {}
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            log::warn!("{context}: proceeding without user relay lists after timeout");
            return false;
        }
        let remaining = timeout.saturating_sub(elapsed);
        let step_ms = remaining
            .min(Duration::from_millis(USER_RELAYS_FALLBACK_MS))
            .as_millis()
            .max(1)
            .min(u32::MAX as u128) as u32;
        let wait_fut = notified.fuse();
        let timer_fut = crate::platform::timer::sleep_ms(step_ms).fuse();
        futures::pin_mut!(wait_fut, timer_fut);
        futures::select! {
            _ = wait_fut => {}
            _ = timer_fut => {}
        }
    }
}

/// Collect pool handles for the user's NIP-65 READ relays.
///
/// Returns an empty Vec when the user has no relay metadata or none of the
/// configured read relays are pool members — callers treat that as "nothing
/// to wait for". URL comparison is `RelayUrl`-based because `Eq` ignores
/// trailing-slash/case differences that raw string comparison would
/// false-mismatch on.
async fn user_read_relay_handles(client: &Client) -> Vec<Relay> {
    // v3 panic fix: scope the peek to a sync block. The previous code bound
    // the `USER_RELAY_METADATA.peek()` guard for the whole function and held
    // it across `client.relay(url).await` inside the loop — a live RefCell
    // borrow parked at an await. When the nip65 own-list apply (or the
    // Settings relay save) wrote USER_RELAY_METADATA concurrently, the
    // `Global::write()` unwrap panicked with AlreadyBorrowed (root-caused
    // offline from the b2939062 panic dump via wasm offset symbolization;
    // writer = nip65.rs apply's USER_RELAY_METADATA.write, holder = here).
    let read_relay_urls: Vec<String> = {
        let metadata = super::nip65::USER_RELAY_METADATA.peek();
        match metadata.as_ref() {
            Some(m) => m
                .relays
                .iter()
                .filter(|r| r.read)
                .map(|r| r.url.clone())
                .collect(),
            None => return Vec::new(),
        }
    };
    let mut handles = Vec::new();
    for url_str in &read_relay_urls {
        let Ok(url) = nostr::types::url::RelayUrl::parse(url_str) else {
            log::debug!("Skipping unparseable user read relay URL: {}", url_str);
            continue;
        };
        match client.relay(url).await {
            // 0.45: `relay()` returns `Ok(None)` when the URL is not a pool
            // member (0.44 errored with RelayNotFound) — both mean "nothing
            // to wait on".
            Ok(Some(relay)) => handles.push(relay),
            Ok(None) | Err(_) => {
                // Not a pool member (blocked / failed to add) — nothing to wait on.
            }
        }
    }
    handles
}

/// Whether at least one of the user's NIP-65 read relays has a live
/// connection. Returns `true` when the user has no relay metadata or no read
/// relays in the pool (nothing specific to gate on — DEFAULT relays carry
/// the request in that case).
pub async fn any_user_read_relay_connected(client: &Client) -> bool {
    let handles = user_read_relay_handles(client).await;
    if handles.is_empty() {
        return true;
    }
    handles.iter().any(|r| r.status().is_connected())
}

/// Share of the user's NIP-65 read relays that must be connected before
/// the feed-readiness gate (`USER_RELAYS_APPLIED`) flips. One connected
/// relay still races one-shot `fetch_events_from` snapshots (which silently
/// skip not-yet-connected pool members), yielding sparse first loads.
///
/// 0.66 combined with the all-but-one clamp in [`quorum_required`]:
/// unreachable relays cycle `Connecting→Disconnected` forever and never
/// reach a terminal state (verified against the SDK's
/// `wait_for_connection`), so an unachievable quorum burns the full gate
/// timeout on every login — and, via `fetch_events_from_connected`, a
/// recurring penalty on every snapshot. Stale NIP-65 lists (one dead
/// relay) are normal; a two-thirds quorum still avoids the sparse race.
pub const USER_READ_RELAY_QUORUM_FRACTION: f32 = 0.66;

/// `ceil(total * fraction)`, clamped to `[1, total-1]` for `total >= 2`
/// (`0` when `total` is `0`): never require *all* of a multi-relay set, so
/// exactly one permanently-dead relay can never make the quorum
/// unachievable regardless of set size.
fn quorum_required(total: usize, fraction: f32) -> usize {
    if total == 0 {
        return 0;
    }
    let required = ((total as f32) * fraction.clamp(0.0, 1.0)).ceil() as usize;
    required.min(total - 1).max(1)
}

/// Wait until a quorum of the user's NIP-65 read relays is connected.
///
/// Event-driven via `Relay::wait_for_connection` (no polling): races a
/// first-of-N futures set over the user's read relays. Each future carries
/// the full `timeout` because `wait_for_connection` never resolves while a
/// relay sits in `Disconnected` (only Connected/Terminated/Banned/Sleeping
/// or timeout resolve it), so the timeout is the only bound for those.
/// `wait_for_connection` also resolves on terminal states, so each winner is
/// re-checked with `is_connected()`. Returns `(total, connected)` — when the
/// quorum is not met within `timeout`, callers proceed anyway (mirroring
/// `wait_for_user_relays`).
async fn wait_user_read_relays(
    client: &Client,
    timeout: Duration,
    fraction: f32,
    context: &str,
) -> (usize, usize) {
    let handles = user_read_relay_handles(client).await;
    let total = handles.len();
    if total == 0 {
        return (0, 0);
    }
    let required = quorum_required(total, fraction);

    // Fast path: quorum already satisfied (already-connected relays also
    // resolve immediately below, so no double counting either way).
    let connected_now = handles
        .iter()
        .filter(|r| r.status().is_connected())
        .count();
    if connected_now >= required {
        return (total, connected_now);
    }

    use futures::StreamExt;
    let start = universal_time::Instant::now();
    let mut waits: futures::stream::FuturesUnordered<_> = handles
        .into_iter()
        .map(|relay| async move {
            relay.wait_for_connection(timeout).await;
            relay
        })
        .collect();
    let mut connected = 0usize;
    while let Some(relay) = waits.next().await {
        if relay.status().is_connected() {
            connected += 1;
            if connected >= required {
                log::debug!(
                    "{context}: {connected}/{total} user read relays connected after {}ms (quorum met)",
                    start.elapsed().as_millis()
                );
                return (total, connected);
            }
        }
    }
    log::warn!(
        "{context}: only {connected}/{total} user read relays connected after {}ms, proceeding anyway",
        start.elapsed().as_millis()
    );
    (total, connected)
}

/// Wait until at least one of the user's NIP-65 read relays is connected.
///
/// `USER_RELAYS_APPLIED` means "relay list applied to the pool", NOT "user
/// relays connected": relays added by `init_user_relay_lists` connect
/// asynchronously after the non-blocking `client.connect()`, and a gated
/// fetch that races ahead targets only the DEFAULT relays (targeted streams
/// silently skip not-yet-connected pool members) — yielding empty-but-
/// successful results that render as "No posts yet" on cold first logins.
///
/// Returns `true` when the user has no relay metadata or no read relays in
/// the pool (nothing specific to gate on — DEFAULT relays carry the request
/// in that case).
pub async fn wait_for_user_read_relay_connected(
    client: &Client,
    timeout: Duration,
    context: &str,
) -> bool {
    // fraction 0.0 → required 1 (first-of-N semantics).
    let (total, connected) = wait_user_read_relays(client, timeout, 0.0, context).await;
    total == 0 || connected >= 1
}

/// Wait until a `fraction` (e.g. [`USER_READ_RELAY_QUORUM_FRACTION`]) of the
/// user's NIP-65 read relays are connected; returns how many are connected
/// when the quorum was met or the timeout expired. Returns 0 when the user
/// has no read relays in the pool.
pub async fn wait_for_user_read_relays_quorum(
    client: &Client,
    timeout: Duration,
    fraction: f32,
    context: &str,
) -> usize {
    wait_user_read_relays(client, timeout, fraction, context)
        .await
        .1
}

/// Fetch events from specific relays (for privacy-sensitive queries like DMs)
/// Uses the SDK's targeted fetch (`fetch_events` with per-URL filter targets)
///
/// This function is designed for scenarios where you want to limit which relays
/// see your query, such as:
/// - DM fetching (only query DM inbox relays)
/// - Private content (only query specific relays)
///
/// # Arguments
/// * `client` - The Nostr client instance
/// * `filter` - Filter describing events to fetch
/// * `relay_urls` - List of relay URLs to query (only these relays will see the query)
/// * `timeout` - Maximum time to wait for responses
///
/// # Returns
/// List of events matching the filter from the specified relays
///
/// IMPORTANT: Takes client as parameter to avoid circular dependency
pub async fn fetch_events_from_relays(
    client: &Client,
    filter: Filter,
    relay_urls: Vec<String>,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let urls: Vec<nostr::types::url::RelayUrl> = relay_urls
        .iter()
        .filter_map(|r| nostr::types::url::RelayUrl::parse(r).ok())
        .collect();
    if urls.is_empty() {
        return Err("No valid relay URLs provided for targeted fetch".to_string());
    }
    log::info!(
        "Fetching events from {} specific relays: {:?}",
        urls.len(),
        urls
    );
    let targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    crate::stores::nostr_client::fetching::fetch_events_quorum_targeted(
        client,
        targets,
        timeout,
        10_000,
        Duration::ZERO,
    )
    .await
    .map(|events| {
        let validated = crate::stores::nostr_client::facade::validate_against_filters(
            std::slice::from_ref(&filter),
            events,
        );
        log::info!(
            "Received {} events from targeted relay fetch",
            validated.len()
        );
        validated
    })
    .map_err(|e| format!("Failed to fetch from specific relays: {}", e))
}
/// Ensure the video relay is connected
/// Delegates to specialty::ensure_video_relay
///
/// # Arguments
/// * `client` - The Nostr client instance
#[allow(dead_code)]
pub async fn ensure_video_relay_connected(client: &Client) {
    super::specialty::ensure_video_relay(client).await;
}
/// Ensure chess relays are in the pool and connecting.
///
/// Non-blocking: adds relays to pool (idempotent) and initiates connections.
/// Actual connection status is handled by `fetch_events_from` which will
/// wait for connections as needed.
#[cfg(feature = "chess")]
pub async fn ensure_chess_relays_connected(client: &Client) {
    if crate::stores::relay::e2e_override::active_e2e_relay().is_some() {
        log::debug!("E2E mode: skipping external chess relays");
        return;
    }
    let urls = crate::stores::chess::chess_config::chess_relay_urls();
    for url in &urls {
        let Ok(relay_url) = nostr::types::url::RelayUrl::parse(url) else {
            log::warn!("Invalid chess relay URL: {}", url);
            continue;
        };
        match client
            .add_relay(relay_url)
            .capabilities(RelayCapabilities::GOSSIP)
            .await
        {
            Ok(_) => log::info!("Added chess relay to pool: {}", url),
            Err(e) if !e.to_string().contains("already") => {
                log::warn!("Failed to add chess relay {}: {}", url, e);
            }
            _ => {}
        }
    }
    let _ = client.connect().await;
}
/// Pick the newest matching replaceable/addressable event using NIP-01
/// tie-breaking (highest `created_at`, then lexicographically lowest `id`),
/// rejecting any event whose kind, author, or `d`-tag does not match.
fn pick_newest_coordinate_event(
    events: impl IntoIterator<Item = nostr::event::Event>,
    parsed_kind: nostr::event::Kind,
    author: nostr::key::PublicKey,
    identifier: &str,
) -> Option<nostr::event::Event> {
    let mut best: Option<nostr::event::Event> = None;
    for ev in events {
        if ev.kind != parsed_kind || ev.pubkey != author {
            continue;
        }
        if parsed_kind.is_addressable()
            && ev.tags.identifier().as_deref().unwrap_or("") != identifier
        {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(cur) => {
                ev.created_at > cur.created_at
                    || (ev.created_at == cur.created_at && ev.id < cur.id)
            }
        };
        if replace {
            best = Some(ev);
        }
    }
    best
}

/// Fetch addressable event by coordinate with relay hints using a targeted
/// multi-phase strategy with `event_cache::ADDRESSABLES`, `hint_index`,
/// NIP-01 newest-wins selection, and non-blocking SWR background refresh.
///
/// - Phase 0: Reactive `event_cache::ADDRESSABLES` hit (0 ms, spawns SWR refresh)
/// - Phase 1: DB check (instant, newest-wins, warms `event_cache`, spawns SWR refresh)
/// - Phase 1.5: Dedicated specialty relay for kind-31237 radio stations
/// - Phase 2: Broadcast to connected READ relays (quorum, fast 3s)
/// - Phase 3: Relay hints from naddr + `hint_index::hints_for_coordinate` (ephemeral, cleaned up)
/// - Phase 4: Author write relays via NIP-65 resolution (ephemeral, cleaned up)
/// - Phase 5: Gossip/outbox fallback (last resort)
pub async fn fetch_event_by_coordinate_with_relays(
    client: &std::sync::Arc<Client>,
    kind: u16,
    pubkey: &str,
    identifier: &str,
    relay_hints: Vec<String>,
) -> Result<Option<nostr::event::Event>, String> {
    use nostr::event::Kind;
    use nostr::filter::Filter;
    use nostr::key::PublicKey;
    let author = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::parse(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let parsed_kind = Kind::from(kind);
    let mut filter = Filter::new().kind(parsed_kind).author(author).limit(5);
    if parsed_kind.is_addressable() {
        filter = filter.identifier(identifier.to_string());
    }
    let author_hex = author.to_hex();
    let coord_str = format!("{kind}:{author_hex}:{identifier}");
    let coord_key = crate::stores::event_cache::CoordinateKey::new(
        kind,
        author,
        if parsed_kind.is_addressable() {
            identifier
        } else {
            ""
        },
    );

    // Combine explicit `naddr` hints with `hint_index::hints_for_coordinate`.
    let mut combined_hints = relay_hints;
    for indexed_hint in super::hint_index::hints_for_coordinate(&coord_str) {
        if !combined_hints.contains(&indexed_hint) {
            combined_hints.push(indexed_hint);
        }
    }
    if kind == 30311
        && !super::is_relay_blocked(super::specialty::urls::LIVELIER)
        && crate::stores::relay::e2e_override::active_e2e_relay().is_none()
        && !combined_hints
            .iter()
            .any(|u| u.eq_ignore_ascii_case(super::specialty::urls::LIVELIER))
    {
        combined_hints.push(super::specialty::urls::LIVELIER.to_string());
    }
    if matches!(kind, 34235 | 34236)
        && !super::is_relay_blocked(super::specialty::urls::VIDEO)
        && crate::stores::relay::e2e_override::active_e2e_relay().is_none()
        && !combined_hints
            .iter()
            .any(|u| u.eq_ignore_ascii_case(super::specialty::urls::VIDEO))
    {
        combined_hints.push(super::specialty::urls::VIDEO.to_string());
    }
    if matches!(kind, 30040 | 30041 | 30045 | 30817)
        && crate::stores::relay::e2e_override::active_e2e_relay().is_none()
    {
        for &url in super::specialty::urls::KNOWLEDGE_BASE {
            if !super::is_relay_blocked(url)
                && !combined_hints.iter().any(|u| u.eq_ignore_ascii_case(url))
            {
                combined_hints.push(url.to_string());
            }
        }
    }
    if kind == 30818 && crate::stores::relay::e2e_override::active_e2e_relay().is_none() {
        for &url in super::specialty::urls::WIKI_DISCOVERY
            .iter()
            .chain(super::specialty::urls::KNOWLEDGE_BASE.iter())
        {
            if !super::is_relay_blocked(url)
                && !combined_hints.iter().any(|u| u.eq_ignore_ascii_case(url))
            {
                combined_hints.push(url.to_string());
            }
        }
    }

    // Spawn a lightweight background SWR refresh when returning a cached
    // replaceable/addressable edition so reactive subscribers (`get_addressable`)
    // automatically observe newer editions without delaying initial paint.
    let spawn_swr_refresh = |client: std::sync::Arc<Client>,
                             filter: Filter,
                             hints: Vec<String>,
                             author_hex: String,
                             identifier: String| {
        crate::platform::spawn::spawn_forever_catch_unwind(
            "coord_swr_refresh",
            async move {
                let mut candidates: Vec<nostr::event::Event> = Vec::new();
                if let Ok(events) =
                    crate::stores::nostr_client::fetching::fetch_events_from_connected_relays_background_with_client(
                        &client,
                        filter.clone(),
                        Duration::from_secs(4),
                    )
                    .await
                {
                    candidates.extend(events);
                }
                let mut extra_urls = hints;
                for u in super::coverage::resolve_user_relays(
                    &author_hex,
                    super::coverage::RelayPurpose::Write,
                )
                .await
                {
                    if !extra_urls.contains(&u) {
                        extra_urls.push(u);
                    }
                }
                if !extra_urls.is_empty() {
                    let ephemeral =
                        super::coverage::connect_ephemeral_relays_guarded(&client, &extra_urls)
                            .await;
                    if !ephemeral.connected.is_empty()
                        && let Ok(events) = fetch_events_from_relays(
                            &client,
                            filter.clone(),
                            ephemeral.connected.clone(),
                            Duration::from_secs(6),
                        )
                        .await
                    {
                        candidates.extend(events);
                    }
                    ephemeral.cleanup().await;
                }
                if let Some(newest) =
                    pick_newest_coordinate_event(candidates, parsed_kind, author, &identifier)
                {
                    let _ = client.database().save_event(&newest).await;
                    crate::stores::event_cache::enqueue_ingested_event(newest);
                }
            },
        );
    };

    // Phase 0: Reactive memory cache (0 ms) + non-blocking SWR refresh
    if let Some(entity) = crate::stores::event_cache::peek_addressable(&coord_key) {
        log::debug!("fetch_event_by_coordinate: Phase 0 ADDRESSABLES hit for {coord_str}");
        spawn_swr_refresh(
            client.clone(),
            filter,
            combined_hints,
            author_hex,
            identifier.to_string(),
        );
        return Ok(Some((*entity.event).clone()));
    }

    // Phase 1: DB check (instant, newest-wins) + non-blocking SWR refresh
    if let Ok(db_events) = client.database().query(filter.clone()).await
        && let Some(event) =
            pick_newest_coordinate_event(db_events, parsed_kind, author, identifier)
    {
        log::debug!("fetch_event_by_coordinate: found kind {kind} in DB: {coord_str}");
        crate::stores::event_cache::ingest_event(&event);
        spawn_swr_refresh(
            client.clone(),
            filter,
            combined_hints,
            author_hex,
            identifier.to_string(),
        );
        return Ok(Some(event));
    }

    log::info!("fetch_event_by_coordinate: fetching kind {kind} {coord_str}");

    // Phase 1.5: Dedicated specialty relays (GOSSIP-only, so Phase 2 broadcast
    // over READ relays does not query them): kind-31237 radio & kind-30311 livestreams.
    if kind == 31237
        && let Some(radio_url) = super::specialty::ensure_radio_relay_connected(client).await
        && let Ok(events) = fetch_events_from_relays(
            client,
            filter.clone(),
            vec![radio_url],
            Duration::from_secs(5),
        )
        .await
        && let Some(event) = pick_newest_coordinate_event(events, parsed_kind, author, identifier)
    {
        log::debug!("fetch_event_by_coordinate: found kind 31237 on radio specialty relay");
        crate::stores::event_cache::ingest_event(&event);
        return Ok(Some(event));
    }
    if kind == 30311
        && let Some(live_url) = super::specialty::ensure_livestream_relays_connected(client).await
        && let Ok(events) = fetch_events_from_relays(
            client,
            filter.clone(),
            vec![live_url],
            Duration::from_secs(4),
        )
        .await
        && let Some(event) = pick_newest_coordinate_event(events, parsed_kind, author, identifier)
    {
        log::debug!("fetch_event_by_coordinate: found kind 30311 on livestream specialty relay");
        crate::stores::event_cache::ingest_event(&event);
        return Ok(Some(event));
    }
    if matches!(kind, 34235 | 34236)
        && let Some(video_url) =
            super::specialty::ensure_video_relay_url(client, Duration::from_secs(3)).await
        && let Ok(events) = fetch_events_from_relays(
            client,
            filter.clone(),
            vec![video_url],
            Duration::from_secs(4),
        )
        .await
        && let Some(event) = pick_newest_coordinate_event(events, parsed_kind, author, identifier)
    {
        log::debug!("fetch_event_by_coordinate: found kind {kind} on video specialty relay");
        crate::stores::event_cache::ingest_event(&event);
        return Ok(Some(event));
    }

    // Phase 2: Broadcast to connected READ relays (fast, 3s)
    if let Ok(events) =
        crate::stores::nostr_client::fetching::fetch_events_from_connected_relays_with_client(
            client,
            filter.clone(),
            Duration::from_secs(3),
        )
        .await
        && let Some(event) = pick_newest_coordinate_event(events, parsed_kind, author, identifier)
    {
        log::debug!("fetch_event_by_coordinate: found via broadcast");
        crate::stores::event_cache::ingest_event(&event);
        return Ok(Some(event));
    }

    // Phase 3: Relay hints from naddr + HintIndex (ephemeral, RAII-guarded)
    if !combined_hints.is_empty() {
        let ephemeral =
            super::coverage::connect_ephemeral_relays_guarded(client, &combined_hints).await;
        if !ephemeral.connected.is_empty() {
            let result = fetch_events_from_relays(
                client,
                filter.clone(),
                ephemeral.connected.clone(),
                Duration::from_secs(10),
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(events) = result
                && let Some(event) =
                    pick_newest_coordinate_event(events, parsed_kind, author, identifier)
            {
                log::debug!("fetch_event_by_coordinate: found via relay hints");
                crate::stores::event_cache::ingest_event(&event);
                return Ok(Some(event));
            }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Phase 4: Author relays via NIP-65 (ephemeral, RAII-guarded)
    let author_relay_urls = super::coverage::resolve_user_relays(
        &author_hex,
        super::coverage::RelayPurpose::Write,
    )
    .await;
    let ephemeral =
        super::coverage::connect_ephemeral_relays_guarded(client, &author_relay_urls).await;
    if !ephemeral.connected.is_empty() {
        let result = fetch_events_from_relays(
            client,
            filter.clone(),
            ephemeral.connected.clone(),
            Duration::from_secs(10),
        )
        .await;
        ephemeral.cleanup().await;
        if let Ok(events) = result
            && let Some(event) =
                pick_newest_coordinate_event(events, parsed_kind, author, identifier)
        {
            log::debug!("fetch_event_by_coordinate: found via author relays");
            crate::stores::event_cache::ingest_event(&event);
            return Ok(Some(event));
        }
    } else {
        ephemeral.cleanup().await;
    }

    // Phase 5: Gossip/outbox fallback
    match crate::stores::nostr_client::fetching::fetch_events_aggregated_outbox_with_client(
        client,
        filter,
        Duration::from_secs(10),
    )
    .await
    {
        Ok(events) => {
            let winner = pick_newest_coordinate_event(events, parsed_kind, author, identifier);
            if let Some(ref ev) = winner {
                log::debug!("fetch_event_by_coordinate: found via gossip fallback");
                crate::stores::event_cache::ingest_event(ev);
            } else {
                log::debug!("fetch_event_by_coordinate: not found (all phases exhausted)");
            }
            Ok(winner)
        }
        Err(e) => {
            log::error!("fetch_event_by_coordinate: gossip fallback failed: {}", e);
            Err(format!("Failed to fetch event: {}", e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{gate_decision, quorum_required, GateOutcome, GateSignals};

    fn signals(has_signer: bool, relays_applied: bool, auth_restoring: bool) -> GateSignals {
        GateSignals {
            has_signer,
            relays_applied,
            auth_restoring,
        }
    }

    #[test]
    fn quorum_required_rounds_up() {
        // ceil(0.66 * 5) = 4
        assert_eq!(quorum_required(5, 0.66), 4);
        // ceil(0.66 * 10) = 7
        assert_eq!(quorum_required(10, 0.66), 7);
        // ceil(0.66 * 3) = 2 — one dead relay of three still meets quorum
        assert_eq!(quorum_required(3, 0.66), 2);
    }

    #[test]
    fn quorum_required_clamps_to_all_but_one() {
        assert_eq!(quorum_required(0, 0.66), 0);
        assert_eq!(quorum_required(1, 0.66), 1);
        // Never require both of a two-relay set: one dead relay must not
        // stall the gate.
        assert_eq!(quorum_required(2, 0.66), 1);
        // Even ceil-equals-total results clamp to total-1.
        assert_eq!(quorum_required(4, 0.8), 3);
        assert_eq!(quorum_required(7, 0.8), 6);
        assert_eq!(quorum_required(4, 1.0), 3);
        // fraction 0.0 = first-of-N semantics → at least 1
        assert_eq!(quorum_required(10, 0.0), 1);
        assert_eq!(quorum_required(1, 1.0), 1);
    }

    // ---- R7: user-relays readiness gate ----

    /// Signed in at entry: wait for the relays, proceed once applied.
    #[test]
    fn signed_in_waits_for_relays_then_proceeds() {
        assert_eq!(
            gate_decision(true, signals(true, false, false)),
            GateOutcome::Wait
        );
        assert_eq!(
            gate_decision(true, signals(true, true, false)),
            GateOutcome::Proceed
        );
        // The restore flag is irrelevant once a signer exists.
        assert_eq!(
            gate_decision(true, signals(true, true, true)),
            GateOutcome::Proceed
        );
    }

    /// R7 regression: a logout during the wait aborts it instead of polling
    /// until the timeout (the old loop peeked `HAS_SIGNER` once, at entry).
    #[test]
    fn logout_during_the_wait_aborts() {
        assert_eq!(
            gate_decision(true, signals(false, false, false)),
            GateOutcome::Aborted
        );
        // Even if `USER_RELAYS_APPLIED` has not been reset yet: the session
        // the caller asked for is gone.
        assert_eq!(
            gate_decision(true, signals(false, true, false)),
            GateOutcome::Aborted
        );
        assert_eq!(
            gate_decision(true, signals(false, false, true)),
            GateOutcome::Aborted
        );
    }

    /// Logged out, restore finished: the gate is a no-op (never delays
    /// logged-out users).
    #[test]
    fn logged_out_proceeds_immediately() {
        assert_eq!(
            gate_decision(false, signals(false, false, false)),
            GateOutcome::Proceed
        );
    }

    /// R7 regression: a signer that attaches AFTER entry (restored NIP-46/55
    /// session) is held for its relays instead of being waved through.
    #[test]
    fn signer_attaching_after_entry_is_held_for_its_relays() {
        assert_eq!(
            gate_decision(false, signals(true, false, false)),
            GateOutcome::Wait
        );
        assert_eq!(
            gate_decision(false, signals(true, true, false)),
            GateOutcome::Proceed
        );
    }

    /// During the boot-time session restore a signed-out-looking caller waits
    /// (bounded by the caller's timeout) because a signer may still attach.
    #[test]
    fn boot_restore_window_holds_signed_out_callers() {
        assert_eq!(
            gate_decision(false, signals(false, false, true)),
            GateOutcome::Wait
        );
    }

    /// Sequence test: the poll loop's observable behavior follows from the
    /// pure decision alone.
    #[test]
    fn gate_sequence_logout_then_relogin() {
        // Entry: signed in, relays not applied.
        let mut s = signals(true, false, false);
        assert_eq!(gate_decision(true, s), GateOutcome::Wait);
        // Logout lands mid-wait (HAS_SIGNER flips first, then the applied flag).
        s.has_signer = false;
        assert_eq!(gate_decision(true, s), GateOutcome::Aborted);
        // Re-login: the applied flag is reset for the new account, so even a
        // wait that missed the signed-out poll keeps waiting for ITS relays
        // rather than proceeding on a stale `applied` flag.
        s.has_signer = true;
        s.relays_applied = false;
        assert_eq!(gate_decision(true, s), GateOutcome::Wait);
        s.relays_applied = true;
        assert_eq!(gate_decision(true, s), GateOutcome::Proceed);
    }
}
