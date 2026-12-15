#![allow(unused_imports)]
use super::super::nip51_lists;
use super::*;
#[cfg(feature = "web")]
use crate::platform::storage;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use futures::StreamExt;
use nostr_sdk::prelude::{
    Client, EventBuilder, Filter, FromBech32, Kind, PublicKey, RelayCapabilities, RelayUrl,
    SubscriptionId, Tag,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[cfg(all(feature = "native", not(feature = "web")))]
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Add indexer relays to the pool as DISCOVERY-only.
///
/// DISCOVERY-only relays are available for `fetch_events_from` but are
/// invisible to broadcast subscriptions (no READ flag). They are evictable
/// by `cleanup_gossip_relays` after inactivity.
///
/// Previously this triple-added each URL, upgrading indexers to
/// READ+WRITE+DISCOVERY, causing every broadcast subscription to fan out
/// to all 6 indexers unnecessarily.
pub async fn add_indexer_relays_to_client(client: Arc<Client>) {
    // Use get_indexer_relay_urls() (falls back to DEFAULT_INDEXER_RELAYS when the
    // user hasn't published or mirrored a custom kind 10086). Reading
    // INDEXER_RELAYS directly may return empty at startup — before the mirror
    // seed or `init_own_relay_lists` populates the signal — so the pool would
    // contain zero indexers and metadata fetches fail.
    let indexer_urls = get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return;
    }
    log::info!("Adding {} indexer relays as DISCOVERY-only", indexer_urls.len());
    for url_str in &indexer_urls {
        if !super::super::coverage::is_connectable_relay_url(url_str) {
            log::warn!(
                "Skipping unconnectable indexer relay (kind 10086, add_indexer_relays): {}",
                url_str
            );
            continue;
        }
        if let Ok(url) = RelayUrl::parse(url_str) {
            let _ = client
                .add_relay(url)
                .capabilities(RelayCapabilities::DISCOVERY)
                .await;
        }
    }
}

/// Make the user's kind 10086 indexer list authoritative in the relay pool.
///
/// Adds the effective indexer set as DISCOVERY-only members and — only when a
/// user list is actually known (`INDEXER_RELAYS` non-empty) — removes the
/// default indexers that the user's list excludes, so "Settings → Relays"
/// reflects the user's configuration instead of keeping six defaults
/// connected forever (issue #374).
///
/// Removal is guarded: only pool members serving **no** other purpose
/// (neither a READ nor a WRITE capability) are removed, so a relay that
/// also carries general traffic (e.g. damus.io is both a default general
/// relay and a boot discovery relay) is never touched. This is safe
/// because indexers are DISCOVERY-only: no READ/WRITE subscription can
/// be disrupted.
pub async fn reconcile_indexer_pool(client: Arc<Client>) {
    let effective = get_indexer_relay_urls();
    if effective.is_empty() {
        return;
    }
    for url in &effective {
        if !super::super::coverage::is_connectable_relay_url(url) {
            log::warn!(
                "Skipping unconnectable indexer relay (kind 10086, reconcile_indexer_pool): {}",
                url
            );
            continue;
        }
        if let Ok(u) = RelayUrl::parse(url) {
            let _ = client
                .add_relay(u)
                .capabilities(RelayCapabilities::DISCOVERY)
                .await;
        }
    }
    // No published/mirrored user list -> the defaults ARE the effective set;
    // nothing is stale. Keep the historical add-only behavior.
    if INDEXER_RELAYS.peek().is_empty() {
        return;
    }
    let effective_set: HashSet<RelayUrl> = effective
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    let stale_candidates: Vec<RelayUrl> = DEFAULT_INDEXER_RELAYS
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .filter(|u| !effective_set.contains(u))
        .collect();
    if stale_candidates.is_empty() {
        return;
    }
    // `relays().all()` includes DISCOVERY-only members (unlike the default
    // `client.relays()` which filters to READ|WRITE).
    let all_relays = client.relays().all().await;
    for url in stale_candidates {
        let removable = all_relays
            .get(&url)
            .map(|relay| {
                let caps = relay.capabilities();
                !caps.has_any(RelayCapabilities::READ)
                    && !caps.has_any(RelayCapabilities::WRITE)
            })
            .unwrap_or(false);
        if removable {
            log::info!(
                "Removing default indexer {} not in the user's kind 10086 list",
                url.as_str()
            );
            let _ = client.remove_relay(url).force().await;
        }
    }
    // Connect any indexers newly added above (`pool.connect()` is a no-op for
    // already-connected members).
    client.connect().await;
}

/// Set when an indexer fetch found no connected indexer. The next successful
/// pass clears it and resets profile exhaustion, so pubkeys marked missing
/// during the disconnected window are retried once the indexers are actually
/// reachable (issue #374: `PROFILE_EXHAUSTED` used to suppress feed-mention
/// retries for 5 minutes even after the right relays connected).
static INDEXERS_EVER_DOWN: AtomicBool = AtomicBool::new(false);

/// Error returned by [`fetch_events_from_indexers`] when indexers are
/// configured but none is connected yet (a cold start racing the TLS
/// handshakes). Public so callers — notably the profile batch fetcher — can
/// distinguish "wait briefly and retry" from hard failures.
pub const INDEXERS_NOT_CONNECTED_ERR: &str = "No indexer relays connected yet";

/// Fetch events from the indexer relays.
///
/// Indexer relays are DISCOVERY-only pool members. `can_read()` includes the
/// DISCOVERY capability (`RelayCapabilities::can_read` = READ | GOSSIP |
/// DISCOVERY), so a targeted `fetch_events` (which sends REQ messages) is
/// permitted on them even though they have no READ capability. This keeps
/// them invisible to broadcast `subscribe`/`fetch_events` calls (which only
/// target READ-capability relays), avoiding fan-out on every subscription
/// while still allowing targeted metadata/relay-list queries.
///
/// **Resilience:** only indexers that are pool members **and currently
/// connected** are targeted. This is essential because the SDK's targeted
/// fetch returns `Ok(empty)` — not an `Err` — when every target relay is
/// still `NotReady`/unconnected (it just logs each relay and skips
/// it). If we passed all indexer URLs blindly, a cold start (indexers still
/// handshaking) would yield `Ok(empty)`, which the profile-exhaustion logic
/// would misread as "genuinely no metadata" and mark every pubkey exhausted —
/// poisoning retries for 5 minutes. By returning a clear `Err` when no indexer
/// is connected yet, the exhaustion logic keeps those pubkeys retryable.
///
/// This is the **only sanctioned way** to read from indexer relays. Never use
/// `client.fetch_events()` for metadata/relay-list discovery — it targets only
/// READ-flagged relays and will silently miss every indexer.
pub async fn fetch_events_from_indexers(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let indexer_urls: Vec<RelayUrl> = get_indexer_relay_urls()
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    if indexer_urls.is_empty() {
        return Err("No indexer relays configured".to_string());
    }
    // `relays().all()` includes DISCOVERY-only relays (unlike the default
    // `client.relays()` which filters to READ|WRITE). Filter to indexers that
    // are actually connected so the fetch can't silently return empty.
    let all_relays = client.relays().all().await;
    let connected: Vec<RelayUrl> = indexer_urls
        .iter()
        .filter(|url| {
            all_relays
                .get(*url)
                .map(|r| r.status().is_connected())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if connected.is_empty() {
        INDEXERS_EVER_DOWN.store(true, Ordering::SeqCst);
        return Err(INDEXERS_NOT_CONNECTED_ERR.to_string());
    }
    // Indexers (re)connected after a disconnected window: pubkeys marked
    // exhausted during that window were likely misses against the wrong or
    // dead relay set, not genuinely missing metadata — retry them, along
    // with any profile fetches that errored outright during the window.
    if INDEXERS_EVER_DOWN.swap(false, Ordering::SeqCst) {
        crate::stores::profiles::reset_profile_exhaustion();
        crate::stores::profiles::retry_profile_fetch_errors();
    }
    let reached = connected.len();
    let targets: Vec<(RelayUrl, Vec<Filter>)> = connected
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    // Stream incrementally with quorum-EOSE early exit instead of waiting for
    // ALL indexers to EOSE: one sluggish indexer can no longer stall past the
    // caller's budget and discard fast results from the other 5 indexers.
    let mut notifications = client.notifications();
    let sub_id = SubscriptionId::generate();
    if let Err(e) = client
        .subscribe(targets)
        .with_id(sub_id.clone())
        .close_on(
            nostr_sdk::prelude::SubscribeAutoCloseOptions::default()
                .exit_policy(nostr_sdk::prelude::ReqExitPolicy::ExitOnEOSE),
        )
        .await
    {
        log::warn!("Indexer fetch subscribe failed: {e}");
        return Err(format!("Indexer fetch failed: {e}"));
    }

    // RAII cancellation guard: if an outer `select!` budget cancels this future
    // mid-flight, send `CLOSE` on the root scope so indexers never leak zombie REQs.
    struct UnsubscribeOnDrop {
        client: Client,
        sub_id: SubscriptionId,
        armed: bool,
    }
    impl Drop for UnsubscribeOnDrop {
        fn drop(&mut self) {
            if !self.armed || std::thread::panicking() {
                return;
            }
            let client = self.client.clone();
            let sub_id = self.sub_id.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "indexer_unsub_drop",
                async move {
                    let _ = client.unsubscribe(&sub_id).await;
                },
            );
        }
    }
    let mut unsub_guard = UnsubscribeOnDrop {
        client: client.clone(),
        sub_id: sub_id.clone(),
        armed: true,
    };
    let quorum = crate::stores::nostr_client::eose::fetch_quorum_threshold(reached).max(1);
    const INDEXER_GRACE: Duration = Duration::from_millis(400);
    let mut events_by_id: HashMap<nostr::event::EventId, nostr::event::Event> = HashMap::new();
    let mut answered: HashSet<RelayUrl> = HashSet::new();
    let mut quorum_hit_at: Option<instant::Instant> = None;
    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    loop {
        let grace_fut = async {
            if let Some(hit) = quorum_hit_at {
                let remaining = INDEXER_GRACE.saturating_sub(hit.elapsed());
                crate::platform::timer::sleep(remaining).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = &mut deadline => break,
            _ = grace_fut => break,
            notif = notifications.next() => {
                match notif {
                    Some(nostr_sdk::client::ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    }) if subscription_id == sub_id => {
                        events_by_id.entry(event.id).or_insert(*event);
                    }
                    Some(nostr_sdk::client::ClientNotification::Message { relay_url, message }) => {
                        match message.as_ref() {
                            nostr::message::relay::RelayMessage::Event { subscription_id, event }
                                if subscription_id.as_ref() == &sub_id =>
                            {
                                events_by_id
                                    .entry(event.id)
                                    .or_insert_with(|| (**event).clone());
                            }
                            nostr::message::relay::RelayMessage::EndOfStoredEvents(id)
                                if id.as_ref() == &sub_id =>
                            {
                                answered.insert(relay_url);
                                if answered.len() >= reached {
                                    break;
                                }
                                if answered.len() >= quorum && quorum_hit_at.is_none() {
                                    quorum_hit_at = Some(instant::Instant::now());
                                }
                            }
                            nostr::message::relay::RelayMessage::Closed { subscription_id, .. }
                                if subscription_id.as_ref() == &sub_id =>
                            {
                                answered.insert(relay_url);
                                if answered.len() >= reached {
                                    break;
                                }
                                if answered.len() >= quorum && quorum_hit_at.is_none() {
                                    quorum_hit_at = Some(instant::Instant::now());
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(nostr_sdk::client::ClientNotification::Shutdown) | None => break,
                    Some(_) => {}
                }
            }
        }
    }
    unsub_guard.armed = false;
    let _ = client.unsubscribe(&sub_id).await;
    Ok(events_by_id.into_values().collect())
}

/// Wait until at least one indexer relay is connected, or `timeout` elapses.
///
/// Event-driven via `nostr_sdk::monitor::Monitor` (zero 500ms polling).
/// Returns `true` if an indexer connected within the timeout, `false` otherwise.
pub async fn wait_for_indexer_connected(client: &Client, timeout: Duration) -> bool {
    use futures::FutureExt;
    use nostr_sdk::monitor::MonitorNotification;
    use nostr_sdk::relay::RelayStatus;

    let indexer_urls: std::collections::HashSet<RelayUrl> = get_indexer_relay_urls()
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    if indexer_urls.is_empty() {
        return false;
    }

    // Subscribe BEFORE checking current state so no transition is missed.
    let mut monitor_rx = crate::stores::nostr_client::subscribe_monitor();

    let is_any_indexer_connected =
        |all_relays: &std::collections::HashMap<RelayUrl, nostr_sdk::relay::Relay>| {
        indexer_urls
            .iter()
            .any(|url| all_relays.get(url).is_some_and(|r| r.status().is_connected()))
    };

    if is_any_indexer_connected(&client.relays().all().await) {
        return true;
    }

    let start = instant::Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            log::warn!(
                "wait_for_indexer_connected: no indexer connected after {:?}",
                timeout
            );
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
                    relay_url,
                    status: RelayStatus::Connected,
                })) if indexer_urls.contains(&relay_url) => return true,
                Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    if is_any_indexer_connected(&client.relays().all().await) {
                        return true;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    monitor_rx = None;
                }
                None => {
                    log::warn!(
                        "wait_for_indexer_connected: no indexer connected after {:?}",
                        timeout
                    );
                    return false;
                }
            }
        } else {
            let step_ms = remaining_ms.min(500);
            crate::platform::timer::sleep_ms(step_ms).await;
            if is_any_indexer_connected(&client.relays().all().await) {
                return true;
            }
        }
    }
}

/// Publish one of the user's own "discovery" events to the indexer relays.
///
/// The user's own kind 0 (metadata), kind 10002 (relay list) and kind 10050
/// (DM inbox relays) events MUST be advertised to the well-known public
/// indexers so other clients can discover the user (NIP-65: "Clients SHOULD
/// spread an author's kind:10002 event to... well-known public indexers").
///
/// Indexer relays are DISCOVERY-only, and `can_write()` does NOT include
/// DISCOVERY (`RelayCapabilities::can_write` = WRITE | GOSSIP), so a
/// targeted send on a DISCOVERY relay is rejected. We therefore
/// open a short-lived ephemeral connection (default capabilities grant
/// READ+WRITE) for the
/// single publish, which idles out afterwards. This is acceptable because
/// self-data publishes are infrequent (profile/relay edits), unlike the
/// constant metadata-fetch path which must never use ephemeral connections
/// (those would grant READ+WRITE and cause broadcast fan-out).
///
/// Self-data advertisement pattern: connect ephemerally only when the
/// relay isn't already connected.
pub async fn publish_event_to_indexers(
    client: &Client,
    event: &nostr::event::Event,
) -> std::result::Result<usize, String> {
    let indexer_urls = get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return Ok(0);
    }
    let ephemeral =
        crate::stores::relay::coverage::connect_ephemeral_relays_guarded(client, &indexer_urls)
            .await;
    if ephemeral.connected.is_empty() {
        ephemeral.cleanup().await;
        log::warn!("Could not connect to any indexer relay for self-data publish");
        return Ok(0);
    }
    let urls: Vec<RelayUrl> = ephemeral
        .connected
        .iter()
        .filter_map(|s| RelayUrl::parse(s).ok())
        .collect();
    // Boot-added DISCOVERY-only indexers already sit in the pool without
    // WRITE or GOSSIP, so `send_event().to(...)` rejects them with
    // `write_disabled`. Temporarily grant `GOSSIP` for this single publish
    // (preserving existing TCP/TLS connections and native SOCKS5 proxy) and
    // restore immediately afterwards.
    let mut temp_promoted: Vec<RelayUrl> = Vec::new();
    for url in &urls {
        if let Ok(Some(relay)) = client.relay(url).await
            && !relay.capabilities().load().can_write() {
                relay.capabilities().add(RelayCapabilities::GOSSIP);
                temp_promoted.push(url.clone());
            }
    }
    let send_res = client.send_event(event).to(urls).await;
    for url in &temp_promoted {
        if let Ok(Some(relay)) = client.relay(url).await {
            relay.capabilities().remove(RelayCapabilities::GOSSIP);
        }
    }
    ephemeral.cleanup().await;
    match send_res {
        Ok(output) => {
            let ok = output.success.len();
            if !output.failed.is_empty() {
                log::warn!(
                    "Self-data publish to indexers: {ok} ok, {} failed: {:?}",
                    output.failed.len(),
                    output.failed.keys().collect::<Vec<_>>()
                );
            } else {
                log::info!("Self-data event advertised to {ok} indexer relay(s)");
            }
            Ok(ok)
        }
        Err(e) => {
            log::warn!("Failed to advertise self-data to indexers: {e}");
            Err(format!("Indexer publish failed: {e}"))
        }
    }
}
/// Backup pass: fetch all of the user's own relay lists from the indexer
/// relays.
///
/// Kinds 10002/10050 keep the timestamp-gated backup-fill below; the NIP-51
/// private kinds re-run the unified apply (`apply_own_nip51_lists`), which
/// merges public tags with the encrypted `.content` and is version-guarded
/// so a stale indexer copy can never regress a fresher list already read
/// from the user's own relays. Routed through `fetch_events_from_indexers`
/// (connected-filter) instead of a raw `fetch_events_from`, so a cold start
/// can't silently yield an empty result.
pub async fn fetch_own_lists_from_indexers(client: Arc<Client>) {
    // Attribution span: interleaves indexer fetch awaits with
    // USER_RELAY_METADATA / own-list signal writes.
    let _span = crate::platform::perf::begin("nip65_backup");
    let my_pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => return,
    };
    log::info!("Fetching own relay lists from indexer relays as backup");
    let mut kinds: Vec<Kind> = vec![Kind::RelayList, Kind::InboxRelays];
    kinds.extend(nip51_lists::OWN_RELAY_LIST_KINDS);
    let filter = Filter::new()
        .author(my_pubkey)
        .kinds(kinds)
        .limit(40);
    let events = match fetch_events_from_indexers(&client, filter, Duration::from_secs(8)).await {
        Ok(events) => events,
        Err(e) => {
            log::warn!("Failed to fetch own lists from indexers: {}", e);
            return;
        }
    };
    let (public_events, private_events): (Vec<&nostr::event::Event>, Vec<&nostr::event::Event>) = events
        .iter()
        .partition(|e| matches!(e.kind.as_u16(), 10002 | 10050));
    apply_own_nip51_lists(private_events.into_iter().cloned().collect()).await;
    let mut best_10002: Option<&nostr::event::Event> = None;
    let mut best_10050: Option<&nostr::event::Event> = None;
    for event in public_events {
        let slot = match event.kind.as_u16() {
            10002 => &mut best_10002,
            10050 => &mut best_10050,
            _ => continue,
        };
        let replace = match slot {
            None => true,
            Some(prev) => {
                event.created_at > prev.created_at
                    || (event.created_at == prev.created_at && event.id < prev.id)
            }
        };
        if replace {
            *slot = Some(event);
        }
    }
    let found_relay_list = best_10002.is_some();
    let found_inbox = best_10050.is_some();
    let mut updated_metadata: Option<RelayListMetadata> = None;
    if let Some(event) = best_10002 {
        let parsed = parse_relay_list_event(event);
        if !parsed.is_empty() {
            let current = USER_RELAY_METADATA.read().clone();
            let event_ts = event.created_at.as_secs();
            let current_ts = current.as_ref().map(|m| m.updated_at).unwrap_or(0);
            if event_ts > current_ts {
                let mut metadata = current.unwrap_or_default();
                metadata.relays = parsed;
                metadata.updated_at = event_ts;
                updated_metadata = Some(metadata.clone());
                *USER_RELAY_METADATA.write() = Some(metadata);
                log::info!("Updated relay list from indexer backup");
            }
        }
    }
    if let Some(event) = best_10050 {
        // Same parser as the primary path: NIP-17 `relay` tags plus legacy `r`
        // tags, gated on its own `dm_relays_updated_at` timestamp.
        let dm_relays = parse_dm_relay_list(event);
        if !dm_relays.is_empty() {
            let current = USER_RELAY_METADATA.read().clone();
            let event_ts = event.created_at.as_secs();
            let current_dm_ts = current
                .as_ref()
                .map(|m| m.dm_relays_updated_at)
                .unwrap_or(0);
            let current_dm_empty = current
                .as_ref()
                .map(|m| m.dm_relays.is_empty())
                .unwrap_or(true);
            if current_dm_empty || event_ts > current_dm_ts {
                let mut metadata = current.unwrap_or_default();
                metadata.dm_relays = dm_relays;
                metadata.dm_relays_updated_at = event_ts;
                updated_metadata = Some(metadata.clone());
                *USER_RELAY_METADATA.write() = Some(metadata);
                log::info!("Updated DM relays from indexer backup");
            }
        }
    }
    if let Some(ref metadata) = updated_metadata {
        crate::services::admission_policy::refresh_relay_mirrors();
        apply_metadata_relays_to_pool(&client, metadata).await;
        client.connect().await;
    }
    log::info!(
        "Indexer backup fetch complete: relay_list={} inbox={}",
        found_relay_list, found_inbox
    );
    finalize_own_lists_applied(client).await;
}
