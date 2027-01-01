//! Relay health tracking and quarantine
//!
//! Periodically polls SDK relay status to maintain an accurate health picture.
//! A relay accrues a "consecutive failure" ONLY when the SDK reports it in a
//! state that means the connection is actually down — `Disconnected`,
//! `Terminated`, `Banned` or `Shutdown` — or when it has been stuck in
//! `Connecting` across several consecutive polls (a half-open socket).
//! States that are part of normal operation never accrue:
//!
//! - `Connected` — healthy; resets the streak.
//! - `Sleeping` — the SDK's idle backoff (`sleep_when_idle`), entered only
//!   from a connected relay and left by the next `connect()`. A normal state,
//!   not an outage.
//! - `Initialized` / `Pending` — pre-connection states that last until the
//!   first connection attempt.
//! - `Connecting` — a handshake in progress; only a *sustained* one counts
//!   (see [`CONNECTING_STRIKE_POLLS`]).
//!
//! Two tiers act on the streak (see [`quarantine_dead_relays`]):
//!
//! - Tier 1 ([`QUARANTINE_THRESHOLD`]): soft quarantine — logged and tracked
//!   only. The SDK's built-in auto-reconnection keeps retrying with
//!   incremental backoff.
//! - Tier 2 ([`REMOVE_THRESHOLD`]): the relay IS removed from the pool via
//!   `client.remove_relay(url)` (GOSSIP-only members are downgraded instead of
//!   removed).
//!
//! The decision itself is pure ([`status_counts_as_failure`] /
//! [`next_failure_streak`]) so it is unit-tested without a client.
//!
//! # Architecture
//!
//! - `RELAY_HEALTH` GlobalSignal stores per-relay health snapshots
//! - `poll_relay_health()` queries the SDK pool and updates the signal
//! - `quarantine_dead_relays()` acts on relays whose streak crossed a tier
//! - `start_health_poll()` spawns the periodic background task
use nostrblue_protocol::CompactSortExt;
use super::signals::RelayPoolStoreStoreExt;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr_sdk::relay::RelayStatus;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayHealthEntry {
    pub connected: bool,
    /// Consecutive polls in a failure state (`Disconnected` / `Terminated` /
    /// `Banned` / `Shutdown`, or sustained `Connecting`). Reset by any
    /// healthy poll; held (neither incremented nor reset) by a `Connecting`
    /// poll that has not yet sustained.
    pub consecutive_failures: u32,
    /// Consecutive polls that observed the relay in `Connecting`. Feeds the
    /// sustained-`Connecting` strike; reset by any other status.
    pub consecutive_connecting_polls: u32,
    pub last_connected_at: Option<u64>,
    pub quarantine_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayHealthState {
    pub relays: HashMap<String, RelayHealthEntry>,
}

pub static RELAY_HEALTH: GlobalSignal<RelayHealthState> = Signal::global(RelayHealthState::default);

/// How many consecutive failures before soft-quarantining a relay (5 min at 60s poll, log only)
const QUARANTINE_THRESHOLD: u32 = 5;

/// How many consecutive failures before actively removing a relay (20 min at 60s poll).
/// Uses remove_relay() which respects GOSSIP flag (downgrades rather than kills).
const REMOVE_THRESHOLD: u32 = 20;

/// Consecutive polls a relay may sit in `Connecting` before that state itself
/// counts as a failure (4 min at the 60s poll). A normal handshake resolves
/// within a poll or two; only a half-open socket (TCP up, websocket stalled)
/// stays `Connecting` this long.
const CONNECTING_STRIKE_POLLS: u32 = 4;

/// Minimum time (ms) between background quarantine/maintenance ticks.
/// UI relay status (`RELAY_POOL` / `RELAY_CONNECTED`) is pushed reactively by
/// [`start_monitor_sync`] on every `nostr_sdk::monitor::Monitor` transition.
const POLL_INTERVAL_MS: u64 = 60_000;

fn now_millis() -> u64 {
    crate::platform::timestamp::now_millis()
}

/// Pure decision (R4): does a relay in `status` accrue a failure this poll?
///
/// Only states that mean the connection is down count. `Sleeping` (the SDK's
/// idle backoff), `Initialized`, `Pending` and `Connected` are normal
/// operation and never accrue; `Connecting` does not count on its own — only
/// a *sustained* one does (see [`connecting_poll_is_failure`]). Counting
/// every non-connected status (the previous behavior) evicted healthy idle
/// relays at the removal threshold.
pub(crate) fn status_counts_as_failure(status: RelayStatus) -> bool {
    matches!(
        status,
        RelayStatus::Disconnected
            | RelayStatus::Terminated
            | RelayStatus::Banned
            | RelayStatus::Shutdown
    )
}

/// Pure decision (R4): does a relay observed `Connecting` for the
/// `consecutive_connecting_polls`-th poll in a row accrue a failure?
pub(crate) fn connecting_poll_is_failure(consecutive_connecting_polls: u32) -> bool {
    consecutive_connecting_polls >= CONNECTING_STRIKE_POLLS
}

/// Pure per-poll fold of a relay's failure streak (R4). Returns the new
/// `(consecutive_failures, consecutive_connecting_polls)`:
///
/// - failure state → failures + 1, connecting streak reset;
/// - `Connecting` → connecting streak + 1; a failure is added once the
///   streak is sustained, otherwise the failure streak is held;
/// - any other state (`Connected`, `Sleeping`, `Initialized`, `Pending`) →
///   healthy: both streaks reset.
pub(crate) fn next_failure_streak(
    status: RelayStatus,
    prev_failures: u32,
    prev_connecting_polls: u32,
) -> (u32, u32) {
    if status_counts_as_failure(status) {
        return (prev_failures.saturating_add(1), 0);
    }
    if status == RelayStatus::Connecting {
        let polls = prev_connecting_polls.saturating_add(1);
        let failures = if connecting_poll_is_failure(polls) {
            prev_failures.saturating_add(1)
        } else {
            prev_failures
        };
        return (failures, polls);
    }
    (0, 0)
}

/// Query the SDK pool and update RELAY_HEALTH with current status.
/// Returns the number of connected user/default/discovery relays (excluding
/// ephemeral GOSSIP-only relays from user-relay health & eviction streaks).
pub async fn poll_relay_health(client: &Client) -> usize {
    let relays = client.relays().all().await;
    let is_tracked_relay = |relay: &nostr_sdk::relay::Relay| {
        let caps = relay.capabilities();
        caps.has_read() || caps.has_write() || caps.has_discovery()
    };
    let connected = relays
        .values()
        .filter(|r| is_tracked_relay(r) && r.status().is_connected())
        .count();
    let is_online = *crate::stores::ui::online_status::ONLINE_STATUS.peek();
    // E5: Never accrue consecutive failure streaks while offline or when zero
    // relays are connected (full network outage / device sleep), otherwise a
    // 20-minute offline window permanently evicts every relay in the pool.
    let freeze_failures = !is_online || connected == 0;
    let mut new_state = RelayHealthState::default();

    for (url, relay) in &relays {
        let url_str = url.as_str().trim_end_matches('/').to_string();
        let status = relay.status();
        let is_connected = status.is_connected();

        let prev = RELAY_HEALTH
            .peek()
            .relays
            .get(&url_str)
            .cloned()
            .unwrap_or_default();

        // Only accrue eviction failure streaks for non-GOSSIP-only pool members.
        let (consecutive_failures, consecutive_connecting_polls) =
            if freeze_failures || !is_tracked_relay(relay) {
                (prev.consecutive_failures, prev.consecutive_connecting_polls)
            } else {
                next_failure_streak(
                    status,
                    prev.consecutive_failures,
                    prev.consecutive_connecting_polls,
                )
            };

        let last_connected_at = if is_connected {
            if !prev.connected || prev.last_connected_at.is_none() {
                Some(now_millis())
            } else {
                prev.last_connected_at
            }
        } else {
            prev.last_connected_at
        };

        new_state.relays.insert(
            url_str,
            RelayHealthEntry {
                connected: is_connected,
                consecutive_failures,
                consecutive_connecting_polls,
                last_connected_at,
                quarantine_count: prev.quarantine_count,
            },
        );
    }

    if *RELAY_HEALTH.peek() != new_state {
        *RELAY_HEALTH.write() = new_state;
    }
    connected
}

/// Two-tier relay quarantine:
///
/// Tier 1 (QUARANTINE_THRESHOLD = 5 failures / 5 min at 60s poll):
///   Soft quarantine — log only. The SDK's built-in adaptive retry
///   (10s -> 60s with jitter) continues retrying automatically.
///
/// Tier 2 (REMOVE_THRESHOLD = 20 failures / 20 min at 60s poll):
///   Active removal via `client.remove_relay(url)`. In `nostr-sdk 0.45.7`,
///   `remove_relay` returns `Ok(())` both when removing a relay and when
///   downgrading a GOSSIP relay (removing its READ/WRITE flags).
///   NOT `disconnect_relay()`, which sets `Terminated` without removing it.
///
/// E5 safety invariants:
/// - Skips all quarantine/removal whenever offline or `connected == 0`.
/// - Never removes the last READ or last WRITE relay in the pool.
pub async fn quarantine_dead_relays(client: &Client) -> Vec<String> {
    if !*crate::stores::ui::online_status::ONLINE_STATUS.peek() {
        return Vec::new();
    }
    let pool_relays = client.relays().await;
    let connected_count = pool_relays
        .values()
        .filter(|r| r.status().is_connected())
        .count();
    if connected_count == 0 {
        return Vec::new();
    }

    let mut remaining_read = pool_relays
        .values()
        .filter(|r| r.capabilities().has_read())
        .count();
    let mut remaining_write = pool_relays
        .values()
        .filter(|r| r.capabilities().has_write())
        .count();

    let mut to_soft_quarantine: Vec<String> = Vec::new();
    let mut to_remove: Vec<String> = Vec::new();

    {
        let health = RELAY_HEALTH.peek();
        for (url, entry) in &health.relays {
            if entry.connected {
                continue;
            }
            if entry.consecutive_failures >= REMOVE_THRESHOLD
                && entry.quarantine_count < 2
            {
                to_remove.push(url.clone());
            } else if entry.consecutive_failures >= QUARANTINE_THRESHOLD
                && entry.quarantine_count == 0
            {
                to_soft_quarantine.push(url.clone());
            }
        }
    }

    for url in &to_soft_quarantine {
        log::warn!(
            "Relay {} has {} consecutive failures (SDK auto-retry active)",
            url,
            QUARANTINE_THRESHOLD
        );
    }

    let mut actually_removed: Vec<String> = Vec::new();
    for url in &to_remove {
        // Maintain a minimum floor of 1 READ relay and 1 WRITE relay in the pool.
        let (is_read, is_write) = nostr::types::url::RelayUrl::parse(url)
            .ok()
            .and_then(|u| pool_relays.get(&u))
            .map(|r| {
                let caps = r.capabilities();
                (caps.has_read(), caps.has_write())
            })
            .unwrap_or((false, false));
        if (is_read && remaining_read <= 1) || (is_write && remaining_write <= 1) {
            log::debug!(
                "Skipping removal of dead relay {} to preserve min READ/WRITE pool floor (read={}, write={})",
                url,
                remaining_read,
                remaining_write
            );
            continue;
        }
        log::warn!(
            "Relay {} has {}+ consecutive failures, removing from pool",
            url,
            REMOVE_THRESHOLD
        );
        if let Err(e) = client.remove_relay(url).await {
            log::debug!("Relay {} removal returned error: {:?}", url, e);
        } else {
            if is_read {
                remaining_read = remaining_read.saturating_sub(1);
            }
            if is_write {
                remaining_write = remaining_write.saturating_sub(1);
            }
            actually_removed.push(url.clone());
        }
    }

    let total = to_soft_quarantine.len() + actually_removed.len();
    if total > 0 {
        let mut state = RELAY_HEALTH.write();
        for url in &to_soft_quarantine {
            if let Some(entry) = state.relays.get_mut(url) {
                entry.quarantine_count = 1;
            }
        }
        for url in &actually_removed {
            if let Some(entry) = state.relays.get_mut(url) {
                entry.quarantine_count = 2;
            }
        }
        log::info!(
            "Quarantined {} relays (soft: {}, removed: {})",
            total,
            to_soft_quarantine.len(),
            actually_removed.len()
        );
    }

    to_soft_quarantine
        .into_iter()
        .chain(actually_removed)
        .collect()
}

/// Ensure the pool still has READ and WRITE relays upon online recovery (`E5`):
/// if an extended outage or prior cleanup left zero READ or WRITE relays,
/// re-apply `USER_RELAY_METADATA` (or `DEFAULT_RELAYS`) before reconnecting.
pub async fn ensure_min_relays_on_recovery(client: &Client) {
    let relays = client.relays().await;
    let has_read = relays.values().any(|r| r.capabilities().has_read());
    let has_write = relays.values().any(|r| r.capabilities().has_write());
    if has_read && has_write {
        return;
    }
    log::warn!(
        "Online recovery detected empty relay floor (has_read={has_read}, has_write={has_write}); re-applying relays"
    );
    let user_relays = super::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|m| m.relays.clone())
        .filter(|list| !list.is_empty());
    if let Some(list) = user_relays {
        for cfg in list {
            if !super::coverage::is_connectable_relay_url(&cfg.url) {
                continue;
            }
            if let Ok(url) = nostr::types::url::RelayUrl::parse(&cfg.url) {
                let caps = match (cfg.read, cfg.write) {
                    (true, true) => Some(
                        nostr_sdk::relay::RelayCapabilities::READ
                            | nostr_sdk::relay::RelayCapabilities::WRITE,
                    ),
                    (true, false) => Some(nostr_sdk::relay::RelayCapabilities::READ),
                    (false, true) => Some(nostr_sdk::relay::RelayCapabilities::WRITE),
                    (false, false) => None,
                };
                if let Some(caps) = caps {
                    let _ = client.add_relay(url).capabilities(caps).await;
                }
            }
        }
    } else {
        for url in super::pool::DEFAULT_RELAYS {
            let _ = client
                .add_relay(*url)
                .capabilities(
                    nostr_sdk::relay::RelayCapabilities::READ
                        | nostr_sdk::relay::RelayCapabilities::WRITE,
                )
                .await;
        }
    }
}

/// Prune unconnectable relays (ws:// or .onion) found in the pool.
///
/// Round 4 jb55 close-out: static analysis eliminated every app-side
/// `add_relay` path (all filtered/constant/user-triggered), yet
/// `ws://relay.jb55.com` still dials. This tripwire catches the intruder
/// at observation time regardless of entry path — and the attribution is
/// built in: the v3/v4 add-site WARNs fire on every app-side rejection, so
/// trip-WARN present + rejection-WARN absent ⇒ SDK-internal entry.
///
/// Churn guard: each URL is pruned at most ONCE per session. If the SDK
/// re-adds it, we WARN once more and leave it (one timeout error per
/// session beats 60s remove/re-add churn). `pruned` is the caller's
/// session-lifetime set (both platform poll loops keep one next to `tick`).
pub async fn prune_unconnectable_relays(client: &Client, pruned: &mut std::collections::HashSet<String>) {
    // `.all()` — NOT the default `relays()` policy (READ|WRITE only): the
    // intruder may be a GOSSIP-only member.
    let all = client.relays().all().await;
    for url in all.keys() {
        let url_str = url.to_string();
        if super::coverage::is_connectable_relay_url(&url_str) {
            continue;
        }
        if pruned.contains(&url_str) {
            // Already pruned once and the SDK re-added it — stop fighting.
            // One WARN (rate-limited by the set check below is NOT enough
            // because we'd re-log every tick) — only log the first re-add.
            // Use a second set? Simpler: leave silently; the original WARN
            // plus the eventual timeout error carry the information.
            continue;
        }
        pruned.insert(url_str.clone());
        log::warn!(
            "UNCONNECTABLE RELAY IN POOL (pruning): {} — not an app-side add (no rejection WARN fired); SDK-internal entry suspected",
            url_str
        );
        let _ = client.remove_relay(url).force().await;
    }
}

/// Update the `RELAY_CONNECTED` and `RELAY_POOL` UI signals from SDK state.
pub async fn sync_ui_signals(client: &Client) {
    let all_relays = client.relays().all().await;
    let any_connected = all_relays
        .values()
        .any(|r| (r.capabilities().has_read() || r.capabilities().has_write()) && r.status().is_connected());

    if any_connected && !*super::signals::RELAY_CONNECTED.peek() {
        *super::signals::RELAY_CONNECTED.write() = true;
    } else if !any_connected && *super::signals::RELAY_CONNECTED.peek() {
        *super::signals::RELAY_CONNECTED.write() = false;
    }

    let metadata = super::nip65::USER_RELAY_METADATA.peek().clone();
    let mut relay_infos = Vec::new();

    for (url, relay) in &all_relays {
        let caps = relay.capabilities();
        if !caps.has_read() && !caps.has_write() {
            continue;
        }
        let url_str = url.as_str().trim_end_matches('/').to_string();
        let status = if relay.status().is_connected() {
            nostr_sdk::relay::RelayStatus::Connected
        } else {
            nostr_sdk::relay::RelayStatus::Disconnected
        };

        let is_default = super::pool::DEFAULT_RELAYS
            .iter()
            .any(|d| d.trim_end_matches('/') == url_str);
        let (has_read, has_write, source) = if let Some(ref m) = metadata {
            if let Some(user_relay) = m
                .relays
                .iter()
                .find(|r| r.url.trim_end_matches('/') == url_str)
            {
                (user_relay.read, user_relay.write, super::signals::RelaySource::UserNip65)
            } else if is_default {
                (true, true, super::signals::RelaySource::Default)
            } else {
                (caps.has_read(), caps.has_write(), super::signals::RelaySource::Manual)
            }
        } else if is_default {
            (true, true, super::signals::RelaySource::Default)
        } else {
            (caps.has_read(), caps.has_write(), super::signals::RelaySource::Manual)
        };

        relay_infos.push(super::signals::RelayInfo::with_flags(
            url_str, status, has_read, has_write, source,
        ));
    }

    // Reuse the `.all()` pool snapshot captured above (not just READ|WRITE) so
    // GOSSIP, specialty, DM, and indexer relays do not have their holder
    // cursors falsely pruned, without querying the pool twice.
    let connected_urls: std::collections::HashSet<nostr::types::url::RelayUrl> = all_relays
        .iter()
        .filter(|(_, relay)| relay.status().is_connected())
        .map(|(url, _)| url.clone())
        .collect();
    crate::stores::subscription_coordinator::prune_disconnected_cursors(&connected_urls);

    // Sort deterministically by URL before comparing so HashMap iteration order
    // does not churn RELAY_POOL and trigger 60s re-renders across subscribers.
    relay_infos.sort_compact_by(|a, b| a.url.cmp(&b.url));

    // Only write RELAY_POOL if the data actually changed, to avoid
    // re-rendering every UI component subscribed to it every 60s.
    let current = super::signals::RELAY_POOL.resolve().data().peek().clone();
    if current != relay_infos {
        super::signals::RELAY_POOL
            .resolve()
            .data()
            .write()
            .clone_from(&relay_infos);
    }
}

/// Subscribe to `nostr_sdk::monitor::Monitor` so `RELAY_CONNECTED`,
/// `RELAY_POOL`, and `RelayCursors` update reactively on every relay status
/// transition (coalesced over a 100ms burst window) instead of waiting for the
/// periodic background maintenance timer.
///
/// Guarded by a generation-checked `AtomicU64` RAII `Drop` latch so each
/// `VirtualDom` runs at most one instance and cleanly restarts on Android
/// Activity recreation (`W3-P1-03`).
pub fn start_monitor_sync() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static MONITOR_SYNC_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static MONITOR_SYNC_RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    struct MonitorSyncGuard(u64);
    impl Drop for MonitorSyncGuard {
        fn drop(&mut self) {
            let _ = MONITOR_SYNC_RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let Some(mut rx) = crate::stores::nostr_client::subscribe_monitor() else {
        log::warn!("start_monitor_sync: Monitor not initialized yet");
        return;
    };
    let mut my_gen = MONITOR_SYNC_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = MONITOR_SYNC_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if MONITOR_SYNC_RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let guard = MonitorSyncGuard(my_gen);
    crate::platform::spawn::spawn_forever_catch_unwind("relay_monitor_sync", async move {
        let _guard = guard;
        while let Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) = rx.recv().await
        {
            // Coalesce burst transitions (e.g., 8 relays connecting at boot).
            crate::platform::timer::sleep_ms(100).await;
            while rx.try_recv().is_ok() {}
            if let Some(client) = crate::stores::nostr_client::get_client() {
                sync_ui_signals(&client).await;
            }
        }
    });
    log::info!("Event-driven relay Monitor sync started");
}

/// Start the background health maintenance loop (quarantine, unconnectable
/// pruning, and dormant gossip sweep). UI state is driven reactively by
/// [`start_monitor_sync`].
///
/// Guarded by a generation-checked `AtomicU64` RAII `Drop` latch so each
/// `VirtualDom` runs at most one instance and cleanly restarts on Android
/// Activity recreation (`W3-P1-03`).
///
/// The poll loop re-reads `get_client()` every tick instead of holding the
/// boot-time `Arc<Client>` forever (the client is rebuilt on login/logout).
pub fn start_health_poll(_client: Arc<Client>) {
    use std::sync::atomic::{AtomicU64, Ordering};

    static HEALTH_POLL_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static HEALTH_POLL_RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    struct HealthPollGuard(u64);
    impl Drop for HealthPollGuard {
        fn drop(&mut self) {
            let _ = HEALTH_POLL_RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let mut my_gen = HEALTH_POLL_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = HEALTH_POLL_NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if HEALTH_POLL_RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let guard = HealthPollGuard(my_gen);
    #[cfg(target_arch = "wasm32")]
    {
        // Single sequential loop — matches the native path below.
        // Previously this spawned a nested `spawn_local` per 60s tick, which
        // risked task accumulation and handle churn in the externref table
        // when the tab was idle (the very symptom this file is hardening against).
        crate::platform::spawn::spawn_local_catch_unwind("health_poll", async move {
            let _guard = guard;
            let mut tick: u32 = 0;
            let mut pruned: std::collections::HashSet<String> = Default::default();
            let mut last_gen = crate::stores::nostr_client::client_generation();
            loop {
                crate::platform::timer::sleep_ms(POLL_INTERVAL_MS as u32).await;
                let cur_gen = crate::stores::nostr_client::client_generation();
                if cur_gen != last_gen {
                    last_gen = cur_gen;
                    pruned.clear();
                    RELAY_HEALTH.write().relays.clear();
                }
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    continue;
                };
                let connected = poll_relay_health(&client).await;
                let _ = connected;
                sync_ui_signals(&client).await;
                quarantine_dead_relays(&client).await;
                prune_unconnectable_relays(&client, &mut pruned).await;
                tick = tick.wrapping_add(1);
                if tick.is_multiple_of(10) {
                    super::coverage::cleanup_gossip_relays(&client).await;
                }
            }
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::platform::spawn::spawn_forever_catch_unwind("health_poll", async move {
            let _guard = guard;
            let mut tick: u32 = 0;
            let mut pruned: std::collections::HashSet<String> = Default::default();
            let mut last_gen = crate::stores::nostr_client::client_generation();
            loop {
                crate::platform::timer::sleep_ms(POLL_INTERVAL_MS as u32).await;
                let cur_gen = crate::stores::nostr_client::client_generation();
                if cur_gen != last_gen {
                    last_gen = cur_gen;
                    pruned.clear();
                    RELAY_HEALTH.write().relays.clear();
                }
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    continue;
                };
                let connected = poll_relay_health(&client).await;
                let _ = connected;
                sync_ui_signals(&client).await;
                quarantine_dead_relays(&client).await;
                prune_unconnectable_relays(&client, &mut pruned).await;
                tick = tick.wrapping_add(1);
                if tick.is_multiple_of(10) {
                    super::coverage::cleanup_gossip_relays(&client).await;
                }
            }
        });
    }
    log::info!("Relay health polling started (interval: {}s)", POLL_INTERVAL_MS / 1000);
}



#[cfg(test)]
mod tests {
    use super::*;

    /// Every status except the genuine outage ones must be failure-free.
    /// `Sleeping` is the R4 regression: the idle backoff used to accrue a
    /// failure per poll and evicted healthy relays at `REMOVE_THRESHOLD`.
    #[test]
    fn only_outage_statuses_count_as_failures() {
        assert!(status_counts_as_failure(RelayStatus::Disconnected));
        assert!(status_counts_as_failure(RelayStatus::Terminated));
        assert!(status_counts_as_failure(RelayStatus::Banned));
        assert!(status_counts_as_failure(RelayStatus::Shutdown));
        assert!(!status_counts_as_failure(RelayStatus::Connected));
        assert!(!status_counts_as_failure(RelayStatus::Sleeping));
        assert!(!status_counts_as_failure(RelayStatus::Initialized));
        assert!(!status_counts_as_failure(RelayStatus::Pending));
        // A single `Connecting` poll is a handshake, not a failure.
        assert!(!status_counts_as_failure(RelayStatus::Connecting));
    }

    #[test]
    fn sleeping_relay_never_accrues_failures() {
        let (mut failures, mut connecting) = (0, 0);
        // Longer than the removal threshold in polls.
        for _ in 0..(REMOVE_THRESHOLD * 2) {
            (failures, connecting) =
                next_failure_streak(RelayStatus::Sleeping, failures, connecting);
            assert_eq!(failures, 0);
            assert_eq!(connecting, 0);
        }
        // Same for the other pre/normal states, starting from a dirty streak.
        for status in [
            RelayStatus::Initialized,
            RelayStatus::Pending,
            RelayStatus::Connected,
        ] {
            assert_eq!(next_failure_streak(status, 7, 2), (0, 0));
        }
    }

    #[test]
    fn outage_statuses_accrue_and_connected_resets() {
        let mut failures = 0;
        for _ in 0..3 {
            failures = next_failure_streak(RelayStatus::Disconnected, failures, 0).0;
        }
        assert_eq!(failures, 3);
        // A brief success clears the streak.
        assert_eq!(next_failure_streak(RelayStatus::Connected, failures, 0).0, 0);
        // Saturates instead of overflowing.
        assert_eq!(
            next_failure_streak(RelayStatus::Terminated, u32::MAX, 0).0,
            u32::MAX
        );
    }

    /// A relay that flaps `Disconnected`/`Connecting` still accrues from its
    /// `Disconnected` polls: `Connecting` before the strike threshold holds
    /// the streak rather than resetting it.
    #[test]
    fn early_connecting_polls_hold_the_streak() {
        let (failures, connecting) = next_failure_streak(RelayStatus::Disconnected, 0, 0);
        assert_eq!((failures, connecting), (1, 0));
        let (failures, connecting) = next_failure_streak(RelayStatus::Connecting, failures, connecting);
        assert_eq!((failures, connecting), (1, 1));
        let (failures, connecting) = next_failure_streak(RelayStatus::Connecting, failures, connecting);
        assert_eq!((failures, connecting), (1, 2));
        let (failures, connecting) = next_failure_streak(RelayStatus::Disconnected, failures, connecting);
        assert_eq!((failures, connecting), (2, 0), "the Connecting streak restarts after an outage poll");
    }

    #[test]
    fn connecting_counts_only_once_sustained() {
        assert!(!connecting_poll_is_failure(0));
        assert!(!connecting_poll_is_failure(CONNECTING_STRIKE_POLLS - 1));
        assert!(connecting_poll_is_failure(CONNECTING_STRIKE_POLLS));
        assert!(connecting_poll_is_failure(CONNECTING_STRIKE_POLLS + 5));

        let (mut failures, mut connecting) = (0, 0);
        for poll in 1..=CONNECTING_STRIKE_POLLS {
            (failures, connecting) = next_failure_streak(RelayStatus::Connecting, failures, connecting);
            assert_eq!(connecting, poll);
            if poll < CONNECTING_STRIKE_POLLS {
                assert_eq!(failures, 0, "poll {poll}: handshake still in progress");
            } else {
                assert_eq!(failures, 1, "poll {poll}: sustained Connecting strikes");
            }
        }
        // Every further sustained poll is another failure ...
        (failures, connecting) = next_failure_streak(RelayStatus::Connecting, failures, connecting);
        assert_eq!(failures, 2);
        // ... until the relay actually connects.
        assert_eq!(next_failure_streak(RelayStatus::Connected, failures, connecting), (0, 0));
    }

    /// The streak the two quarantine tiers act on is the one the fold keeps:
    /// a long-idle pool (every relay `Sleeping`) never reaches either tier.
    #[test]
    fn idle_pool_never_reaches_quarantine_or_removal() {
        let mut failures = 0;
        for _ in 0..1_000 {
            failures = next_failure_streak(RelayStatus::Sleeping, failures, 0).0;
        }
        assert!(failures < QUARANTINE_THRESHOLD);
        assert!(failures < REMOVE_THRESHOLD);
    }
}
