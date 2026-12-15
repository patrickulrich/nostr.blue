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
/// Wait for at least one relay to be ready before fetching
pub(crate) async fn ensure_relays_ready(client: &Client) {
    relay::connection::ensure_relays_ready(client).await;
}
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
/// Minimum collection window before an all-empty quorum may break the
/// fetch (see [`fetch_events_quorum`]).
const MIN_COLLECT_SECS: u64 = 2;

/// One-shot fetch with quorum-EOSE early-exit.
///
/// `Client::fetch_events` waits for EVERY read relay to EOSE (or the full
/// timeout) — one dead relay pins the whole fetch. This helper manually
/// subscribes, counts per-relay answers (EOSE or CLOSED, deduped by relay
/// URL: NIP-42 re-authentication can emit a second EOSE per relay), and
/// exits as soon as
/// [`crate::stores::nostr_client::eose::fetch_quorum_threshold`] of the relays
/// the REQ reached have EOSE'd — with two guards against the empty-relay race
/// (relays holding ZERO matching events EOSE instantly and would otherwise
/// beat content-heavy relays to the quorum):
///
/// 1. The early break only fires once the fetch has received at least one
///    event, or [`MIN_COLLECT_SECS`] have elapsed.
/// 2. The threshold is 50% of targets (vs. the 30% realtime-liveness
///    threshold in `eose::realtime_liveness_threshold`), so fast-but-empty
///    relays alone cannot close the fetch.
///
/// Interactive-tier semantics (no min-collect floor); use
/// [`fetch_events_quorum_multi`] directly for floored backfills.
///
/// The subscription is always closed before returning, and also when the
/// future is dropped mid-flight (see [`UnsubscribeOnDrop`]). Events that
/// arrive after the quorum break are still auto-persisted to the SDK database
/// by the pool, so follow-up DB queries see them.
pub async fn fetch_events_quorum(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_quorum_multi(client, vec![filter], timeout, usize::MAX, Duration::ZERO).await
}

/// Closes a pool REQ when the fetch future is dropped before it completes
/// (R9). `fetch_events_quorum_multi` has half a dozen `await` points; if the
/// caller is cancelled at any of them (Dioxus task drop on unmount, resource
/// re-run, `select!` loser), the `client.unsubscribe` on the normal path
/// never runs and the REQ stays open on every relay it reached. The guard
/// disarms on normal completion; otherwise its `Drop` spawns the CLOSE.
///
/// Both quorum-EOSE collectors use this one guard: it used to exist twice,
/// once per collector.
struct UnsubscribeOnDrop {
    client: Option<Client>,
    sub_id: SubscriptionId,
}

impl UnsubscribeOnDrop {
    fn new(client: &Client, sub_id: SubscriptionId) -> Self {
        Self {
            client: Some(client.clone()),
            sub_id,
        }
    }

    /// The owner closed the REQ itself; do nothing on drop.
    fn disarm(&mut self) {
        self.client = None;
    }

    /// Whether a drop would still send the CLOSE.
    #[cfg(test)]
    fn armed(&self) -> bool {
        self.client.is_some()
    }
}

impl Drop for UnsubscribeOnDrop {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let sub_id = self.sub_id.clone();
            log::debug!(
                "fetch_events_quorum: cancelled mid-flight, closing REQ {sub_id:?}"
            );
            crate::platform::spawn::spawn_detached(async move {
                let _ = client.unsubscribe(&sub_id).await;
            });
        }
    }
}

/// R9: can the collector still be satisfied by waiting? `false` when the REQ
/// reached no relay (`target == 0`: `fetch_quorum_threshold(0)` is 1 and no
/// relay exists to answer it, so the fetch would park for the whole timeout)
/// and when every reached relay has already answered (`answered >= target`:
/// nothing more can arrive for this REQ).
pub(crate) fn quorum_reachable(target: usize, answered: usize) -> bool {
    target > 0 && answered < target
}

/// Whether a `CLOSED "auth-required:"` from `relay_url` should be deferred once
/// (waiting for the SDK's automatic NIP-42 AUTH + resubscribe) instead of
/// immediately marking the relay as answered. Only auto-approved relays with an
/// active signer defer; unapproved/prompted relays complete immediately so
/// feeds never stall waiting for user banner clicks.
fn should_defer_closed_for_auth(
    relay_url: &RelayUrl,
    message: &str,
    deferred_once: &mut std::collections::HashSet<String>,
) -> bool {
    crate::stores::relay::refusal::is_auth_required_refusal(message)
        && crate::stores::relay::refusal::is_auth_available()
        && crate::services::admission_policy::is_auto_approved_for_auth(relay_url)
        && deferred_once.insert(relay_url.to_string())
}

/// R9: a `CLOSED` notice for our subscription completes the sending relay.
/// Merged into the answered set (deduped per relay, like EOSE), so a relay
/// that refuses the REQ — blocked, rate-limited, NIP-42 `auth-required` —
/// counts toward the quorum instead of holding the fetch until the deadline.
/// Returns `true` when this is the relay's first answer.
pub(crate) fn closed_completes_relay(
    relay_url: &RelayUrl,
    answered: &mut std::collections::HashSet<String>,
) -> bool {
    answered.insert(relay_url.to_string())
}

/// R9: may the collector break now that `answered` relays (EOSE ∪ CLOSED)
/// have responded? Requires the quorum (`answered >= threshold`) and the
/// min-collect floor. The empty-result guard (`has_events || 2s elapsed`)
/// — which exists because a *quorum* can be met while other relays still
/// stream — does not apply once EVERY reached relay has answered: nothing
/// can still arrive, so an empty negative lookup exits immediately.
pub(crate) fn quorum_break(
    answered: usize,
    target: usize,
    threshold: usize,
    floor_elapsed: bool,
    has_events: bool,
    elapsed_ms: u64,
) -> bool {
    if answered < threshold || !floor_elapsed {
        return false;
    }
    if !quorum_reachable(target, answered) {
        return true;
    }
    has_events || elapsed_ms >= MIN_COLLECT_SECS * 1_000
}

/// Multi-filter variant used by the facade: subscribes with the whole filter
/// list in one REQ and caps collection at `max_events` (the SDK's builder
/// path *errors* past its default 10,000 — this path stops collecting
/// instead, which is what the `Backfill` profile relies on).
///
/// `min_collect` is a floor on the quorum early-exit: the break may only
/// fire once it has elapsed. Broad fetches over sparse content (marketplace
/// browse: most pool relays hold zero matching events and EOSE instantly
/// while a few content-heavy relays stream for seconds) would otherwise
/// close at the first event + fast-empty quorum — measured at 1-of-843
/// marketplace products in the wild. EOSEs arriving *before* the floor never
/// re-check the break condition on their own, so a dedicated timer branch
/// re-evaluates the quorum when the floor elapses (without it the fetch
/// would always run to the full timeout). `Duration::ZERO` restores the
/// un-floored interactive-tier behavior.
///
/// Termination (R9): a relay is *answered* once it sent EOSE or CLOSED for
/// this REQ; the fetch breaks at the quorum of answered relays (subject to
/// the floor and [`quorum_break`]) and returns `Ok(vec![])` at once when the
/// REQ reached no relay. The REQ is closed on every exit path, including
/// cancellation ([`UnsubscribeOnDrop`]).
pub async fn fetch_events_quorum_multi(
    client: &Client,
    filters: Vec<Filter>,
    timeout: Duration,
    max_events: usize,
    min_collect: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    use nostr::message::relay::RelayMessage;

    // Subscribe to the notification stream BEFORE issuing the REQ: a
    // broadcast receiver only sees messages sent after it subscribed, so
    // EOSEs from the fastest relays could otherwise be missed.
    let mut notifications = client.notifications();
    let sub_output = client
        .subscribe(filters)
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    let sub_id = sub_output.value;
    // From here on the REQ exists on the pool: every exit path must close it.
    let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
    // `success` is the set of relays the REQ was queued to — the exact
    // quorum denominator (vs. counting pool members that are disconnected).
    let target = sub_output.success.len();
    let threshold = super::eose::fetch_quorum_threshold(target);
    // R9: no relay reached — the quorum is unreachable (threshold 1 with
    // nobody to answer it); don't park until the deadline.
    if !quorum_reachable(target, 0) {
        log::debug!("fetch_events_quorum: REQ reached no relay, returning empty");
        // CLOSE first, disarm after: cancelled mid-await, the guard still fires.
        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();
        return Ok(Vec::new());
    }
    let start = now_ms();
    let result = {
        let mut events: Vec<nostr::event::Event> = Vec::new();
        let mut seen_ids: std::collections::HashSet<nostr::event::EventId> =
            std::collections::HashSet::new();
        // Relays that answered this REQ: EOSE ∪ CLOSED (deduped by relay URL:
        // NIP-42 re-authentication can emit a second EOSE per relay).
        let mut answered_relays: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut deferred_auth_relays: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let deadline = crate::platform::timer::sleep(timeout);
        tokio::pin!(deadline);
        // Min-collect floor state. `floor_elapsed` flips once the floor
        // sleep fires; it starts `true` for a zero floor so floor-0 callers
        // keep the exact pre-floor behavior. A completed gloo/tokio sleep
        // polls Ready forever, so the branch precondition disables it after
        // the first fire.
        let mut floor_elapsed = min_collect.is_zero();
        let floor_timer = crate::platform::timer::sleep(min_collect);
        tokio::pin!(floor_timer);
        // Negative-lookup exit: the EOSE break requires
        // `!events.is_empty() || elapsed >= MIN_COLLECT_SECS`, so a fetch
        // where every relay EOSEs empty inside the first 2s fails that
        // guard at EOSE time and — EOSEs being deduped per relay — nothing
        // ever re-evaluates it. This one-shot re-checks quorum at the 2s
        // mark so zero-result fetches exit early instead of parking on the
        // deadline for the full profile timeout. Same disable-after-fire
        // guard as the floor timer (a completed sleep polls Ready forever).
        let mut collect_elapsed = false;
        let collect_timer = crate::platform::timer::sleep(std::time::Duration::from_secs(
            MIN_COLLECT_SECS,
        ));
        tokio::pin!(collect_timer);
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    log::debug!(
                        "fetch_events_quorum: timeout (answered {}/{target} of threshold {threshold}, {} events)",
                        answered_relays.len(),
                        events.len()
                    );
                    break;
                }
                _ = &mut floor_timer, if !floor_elapsed => {
                    floor_elapsed = true;
                    if answered_relays.len() >= threshold {
                        log::debug!(
                            "fetch_events_quorum: min-collect floor elapsed with quorum met ({}/{target}), {} events",
                            answered_relays.len(),
                            events.len()
                        );
                        break;
                    }
                    // Quorum unmet — keep collecting until quorum+EOSE or the
                    // overall deadline.
                }
                _ = &mut collect_timer, if !collect_elapsed => {
                    collect_elapsed = true;
                    // Mirrors the EOSE guard's 2s arm for the empty-result
                    // case; `floor_elapsed` keeps tiers with a longer floor
                    // (Backfill: 3s) on their own schedule.
                    if floor_elapsed && answered_relays.len() >= threshold {
                        log::debug!(
                            "fetch_events_quorum: min-collect window elapsed with quorum met ({}/{target}), {} events",
                            answered_relays.len(),
                            events.len()
                        );
                        break;
                    }
                }
                recv = notifications.next() => {
                    match recv {
                        Some(nostr_sdk::client::ClientNotification::Event { subscription_id, event, .. })
                            if subscription_id == sub_id =>
                        {
                            // First-seen events (not yet in the local DB).
                            if seen_ids.insert(event.id) {
                                events.push((*event).clone());
                            }
                            if events.len() >= max_events {
                                log::debug!(
                                    "fetch_events_quorum: hit max_events cap ({max_events}), stopping collection"
                                );
                                break;
                            }
                        }
                        Some(nostr_sdk::client::ClientNotification::Message { relay_url, message }) => {
                            // Raw relay messages. THREE shapes matter here:
                            //
                            // 1. EOSE — quorum counting (deduped by relay URL:
                            //    NIP-42 re-authentication can emit a second EOSE
                            //    per relay).
                            // 2. CLOSED — the relay refused the REQ (blocked,
                            //    rate-limited, auth-required). It is done
                            //    answering: count it and move on (R9).
                            // 3. `Event`-wrapped messages — the SDK only emits
                            //    `ClientNotification::Event` the FIRST time an
                            //    event is seen; events already persisted (e.g.
                            //    by a previous `send_event`, or fetched on an
                            //    earlier pass) surface ONLY as raw `Message`s.
                            //    Consuming them here (deduped by event id
                            //    against both sources) is what makes refresh
                            //    fetches of already-cached events work.
                            match message.as_ref() {
                                RelayMessage::Event { subscription_id, event }
                                    if **subscription_id == sub_id
                                        && seen_ids.insert(event.id) =>
                                {
                                    events.push((**event).clone());
                                    if events.len() >= max_events {
                                        log::debug!(
                                            "fetch_events_quorum: hit max_events cap ({max_events}), stopping collection"
                                        );
                                        break;
                                    }
                                }
                                RelayMessage::EndOfStoredEvents(id) if **id == sub_id => {
                                    if answered_relays.insert(relay_url.to_string())
                                        && quorum_break(
                                            answered_relays.len(),
                                            target,
                                            threshold,
                                            floor_elapsed,
                                            !events.is_empty(),
                                            now_ms().saturating_sub(start),
                                        )
                                    {
                                        log::debug!(
                                            "fetch_events_quorum: quorum reached ({}/{target}), {} events",
                                            answered_relays.len(),
                                            events.len()
                                        );
                                        break;
                                    }
                                }
                                RelayMessage::Closed { subscription_id, message }
                                    if **subscription_id == sub_id =>
                                {
                                    if should_defer_closed_for_auth(
                                        &relay_url,
                                        message,
                                        &mut deferred_auth_relays,
                                    ) {
                                        log::debug!(
                                            "fetch_events_quorum: deferring auth-required CLOSED on auto-approved relay {relay_url} while NIP-42 handshake completes"
                                        );
                                    } else {
                                        if closed_completes_relay(&relay_url, &mut answered_relays) {
                                            log::debug!(
                                                "fetch_events_quorum: relay {relay_url} refused the REQ (\"{}\") — {}/{} answered",
                                                message.trim(),
                                                answered_relays.len(),
                                                target
                                            );
                                        }
                                        if quorum_break(
                                            answered_relays.len(),
                                            target,
                                            threshold,
                                            floor_elapsed,
                                            !events.is_empty(),
                                            now_ms().saturating_sub(start),
                                        ) {
                                            log::debug!(
                                                "fetch_events_quorum: quorum reached after CLOSED ({}/{target}), {} events",
                                                answered_relays.len(),
                                                events.len()
                                            );
                                            break;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                        // Stream ended (client shut down / dropped).
                        None => break,
                        Some(_) => {}
                    }
                }
            }
        }
        Ok(events)
    };
    // CLOSE first, disarm after: cancelled mid-await, the guard still fires.
    let _ = client.unsubscribe(&sub_id).await;
    guard.disarm();
    result
}

// ─── Newest replaceable event (liveness quorum + min-collect floor) ─────
//
// The other quorum-EOSE shape. [`fetch_events_quorum_multi`] answers "give
// me everything that matches" and may stop at the first event once its
// floor has elapsed. This one answers "give me the newest version of one
// replaceable event" — a preference blob, a settings record — where the
// cost of stopping early is different in kind: a relay that still holds the
// newest version has not answered, the older version from a faster relay is
// returned as the truth, and the next save overwrites the newer event with
// state derived from the older one. So it never breaks on an event, only on
// answers, and it keeps the newest version it saw.

/// Minimum time the fetch keeps collecting before a quorum may end it.
///
/// The quorum alone is `max(3, 30%)` of the relays the REQ reached, and
/// three fast relays that hold nothing EOSE within milliseconds — ending the
/// fetch before the relay that actually stores the event has answered, which
/// then reads as "nothing on relays" and lets the next save overwrite the
/// remote event. The floor gives slower relays a chance; a relay that
/// already answered is never waited for again (see [`newest_quorum_reached`]).
const NEWEST_MIN_COLLECT_WINDOW: Duration = Duration::from_millis(800);

/// Fewest relays that must EOSE before the quorum exit is considered.
const NEWEST_MIN_EOSE_RELAYS: usize = 3;

/// The SDK notification stream (`Client::notifications()`).
type NotificationStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = nostr_sdk::client::ClientNotification> + Send>>;

/// One-shot fetch: subscribe, collect events + EOSE, early-exit on quorum,
/// return the newest event (by `created_at`).
///
/// The notification stream is created BEFORE subscribing (the SDK only
/// delivers messages received after the stream exists), and the
/// subscription is closed on every exit path — including the future being
/// dropped mid-flight — via [`UnsubscribeOnDrop`].
pub async fn fetch_newest_with_quorum(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    // Listen first: anything a relay sends before this stream exists is
    // dropped by the SDK's broadcast channel, and a fast relay can answer
    // within the same tick as the subscribe.
    let notifications: NotificationStream = client.notifications();

    // Subscribe (no auto-close — the lifecycle is managed here).
    let sub_output = client
        .subscribe(filter)
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    let sub_id = sub_output.value;
    // From here on the REQ exists on the pool: every exit path must close it.
    let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
    // Denominator for the quorum: the relays the REQ was actually handed
    // to. `client.subscribe()` resolves per relay — connected READ relays
    // (or the gossip outbox breakdown) succeed, disconnected / write-only /
    // DISCOVERY-only members fail — so this is exact, unlike counting pool
    // members.
    let reached = sub_output.success.len();
    if reached == 0 {
        log::debug!("fetch_newest_with_quorum: REQ reached no relay");
        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();
        return Err("subscribe: no relay reached".to_string());
    }

    let result =
        collect_newest_with_quorum(notifications, &sub_id, reached, timeout).await;
    let _ = client.unsubscribe(&sub_id).await;
    guard.disarm();
    result
}

/// Quorum threshold for a REQ that reached `reached` relays: the unified
/// realtime-liveness policy — `max(3, 30%)`, capped at `reached`.
fn newest_quorum_threshold(reached: usize) -> usize {
    super::eose::realtime_liveness_threshold(reached, reached)
}

/// Exit policy evaluated whenever a relay answers (EOSE or CLOSED).
///
/// * Every reached relay answered → done: there is nothing left to collect.
/// * Otherwise the quorum (`max(threshold, NEWEST_MIN_EOSE_RELAYS)`) must be
///   met AND [`NEWEST_MIN_COLLECT_WINDOW`] must have elapsed.
fn newest_quorum_reached(eose_relays: usize, reached: usize, elapsed: Duration) -> bool {
    if reached > 0 && eose_relays >= reached {
        return true;
    }
    eose_relays >= newest_quorum_threshold(reached).max(NEWEST_MIN_EOSE_RELAYS)
        && elapsed >= NEWEST_MIN_COLLECT_WINDOW
}

/// Keep the newest event (by `created_at`, NIP-01 tie-breaking equal
/// timestamps by lexicographically lowest `event.id`) seen for this subscription.
fn keep_newest(best: &mut Option<nostr::event::Event>, event: nostr::event::Event) {
    match best {
        None => *best = Some(event),
        Some(current) => {
            if event.created_at > current.created_at
                || (event.created_at == current.created_at && event.id < current.id)
            {
                *best = Some(event);
            }
        }
    }
}

/// Collect events + EOSE for a subscription until quorum or timeout.
async fn collect_newest_with_quorum(
    mut notifications: NotificationStream,
    sub_id: &SubscriptionId,
    reached: usize,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use futures::StreamExt;
    use nostr::message::relay::RelayMessage;

    let mut best: Option<nostr::event::Event> = None;
    // Dedup per relay: a relay that sends EOSE (or duplicate EOSE/CLOSED
    // frames) is counted once.
    let mut answered: std::collections::HashSet<RelayUrl> = std::collections::HashSet::new();
    let mut deferred_auth_relays: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let threshold = newest_quorum_threshold(reached);
    let min_quorum = threshold.max(NEWEST_MIN_EOSE_RELAYS);
    // A monotonic clock: the min-collect window is a duration, and a wall
    // clock can be adjusted underneath it.
    let started = instant::Instant::now();

    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    let floor_timer = crate::platform::timer::sleep(NEWEST_MIN_COLLECT_WINDOW);
    tokio::pin!(floor_timer);
    let mut floor_elapsed = false;

    loop {
        tokio::select! {
            _ = &mut deadline => {
                log::debug!(
                    "fetch_newest_with_quorum: timeout (answered={}/{reached}, threshold={threshold})",
                    answered.len()
                );
                break;
            }
            _ = &mut floor_timer, if !floor_elapsed => {
                floor_elapsed = true;
                if answered.len() >= min_quorum {
                    log::debug!(
                        "fetch_newest_with_quorum: floor elapsed with quorum (answered={}/{reached}, threshold={threshold})",
                        answered.len()
                    );
                    break;
                }
            }
            recv_result = notifications.next() => {
                match recv_result {
                    Some(nostr_sdk::client::ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    }) if subscription_id == *sub_id => {
                        keep_newest(&mut best, *event);
                    }
                    Some(nostr_sdk::client::ClientNotification::Message { relay_url, message }) => {
                        match message.as_ref() {
                            // The SDK only emits `ClientNotification::Event`
                            // the FIRST time an event is seen; events already
                            // persisted (a blob from a previous load) surface
                            // ONLY as raw `Message(Event)` — consume them here
                            // or cached blobs are silently missed.
                            RelayMessage::Event { subscription_id, event }
                                if subscription_id.as_ref() == sub_id =>
                            {
                                keep_newest(&mut best, (**event).clone());
                            }
                            RelayMessage::EndOfStoredEvents(id) if id.as_ref() == sub_id => {
                                if answered.insert(relay_url)
                                    && newest_quorum_reached(
                                        answered.len(),
                                        reached,
                                        started.elapsed(),
                                    )
                                {
                                    log::debug!(
                                        "fetch_newest_with_quorum: quorum reached \
                                         (answered={}/{reached}, threshold={threshold}, {}ms)",
                                        answered.len(),
                                        started.elapsed().as_millis()
                                    );
                                    break;
                                }
                            }
                            // A relay that refuses the REQ never EOSEs; count
                            // it as answered unless it is an auto-approved
                            // NIP-42 relay whose first auth-required CLOSED is
                            // racing its automatic AUTH + resubscribe.
                            RelayMessage::Closed { subscription_id, message }
                                if subscription_id.as_ref() == sub_id =>
                            {
                                if should_defer_closed_for_auth(
                                    &relay_url,
                                    message,
                                    &mut deferred_auth_relays,
                                ) {
                                    log::debug!(
                                        "fetch_newest_with_quorum: deferring auth-required CLOSED on auto-approved relay {relay_url}"
                                    );
                                } else if answered.insert(relay_url)
                                    && newest_quorum_reached(
                                        answered.len(),
                                        reached,
                                        started.elapsed(),
                                    )
                                {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                    // Stream ended (client shut down / dropped).
                    None => break,
                    Some(_) => {}
                }
            }
        }
    }
    Ok(best)
}

/// Millisecond clock for fetch windows. `instant::Instant` panics on
/// non-wasm32 targets when its wasm-bindgen backend is compiled in (unit
/// tests run the `web` feature on a host), so use std on native and the JS
/// clock on wasm (every wasm32 build of this crate has the `web` feature).
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
fn now_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}
/// Internal: aggregated fetch using provided client (avoids re-reading NOSTR_CLIENT)
///
/// Dioxus pattern: Get client once via OnceLock/get_or_init, pass same instance
/// through all async operations. No locks held across await points.
async fn fetch_events_aggregated_with_client(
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
pub async fn query_nest_db_cache(
    filter: Filter,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    match client.database().query(filter).await {
        Ok(events) => Ok(events.into_iter().collect()),
        Err(e) => Err(e.to_string()),
    }
}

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
async fn fetch_radio_events_once(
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
    crate::stores::relay::wait_for_user_relays(
        Duration::from_millis(500),
        "fetch_events_aggregated_outbox",
    )
    .await;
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
                    let targeted_res = client.fetch_events(targets).timeout(timeout).await;
                    ephemeral.cleanup().await;
                    let mut merged: std::collections::HashMap<EventId, nostr::event::Event> =
                        std::collections::HashMap::new();
                    if let Ok(events) = targeted_res {
                        for e in events {
                            if authors.contains(&e.pubkey) {
                                merged.insert(e.id, e);
                            }
                        }
                    }
                    if !uncovered.is_empty() {
                        let mut fallback_filter = filter.clone();
                        fallback_filter.authors = Some(uncovered.into_iter().collect());
                        if let Ok(extra) = Box::pin(fetch_events_from_connected_relays_with_client(
                            client,
                            fallback_filter,
                            timeout.min(Duration::from_secs(5)),
                        ))
                        .await
                        {
                            for e in extra {
                                if authors.contains(&e.pubkey) {
                                    merged.insert(e.id, e);
                                }
                            }
                        }
                    }
                    if !merged.is_empty() {
                        return Ok(merged.into_values().collect());
                    }
                } else {
                    ephemeral.cleanup().await;
                }
            }
        }

    let events = client
        .fetch_events(filter)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let filtered_events: Vec<nostr::event::Event> = if let Some(ref authors) = filter_authors {
        let author_set: std::collections::HashSet<_> = authors.iter().collect();
        events
            .into_iter()
            .filter(|e| author_set.contains(&e.pubkey))
            .collect()
    } else {
        events.into_iter().collect()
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
    match client.fetch_events(filter).timeout(timeout).await {
        Ok(events) => {
            let count = events.len();
            log::info!("Profile relays: fetched {} events", count);
            Ok(events.into_iter().collect())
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

async fn fetch_events_from_connected_relays_inner(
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
    let events = client
        .fetch_events(targets)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let result: Vec<nostr::event::Event> = events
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
fn intersect_ranked_with_connected(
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
    use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
    let connected: std::collections::HashSet<String> = client
        .relays()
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
    let events = client
        .fetch_events(targets)
        .timeout(timeout)
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
    let result: Vec<nostr::event::Event> = events.into_iter().collect();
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
                let page_started = instant::Instant::now();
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

/// Fetch events from local nostrdb first (instant), then refresh from relays in background.
/// Only available on native builds. Follows the channel bridge pattern.
#[cfg(feature = "native")]
pub async fn fetch_events_ndb_first(
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let ndb_jsons =
        crate::stores::ndb::queries::sdk_filters_to_ndb_jsons(std::slice::from_ref(&filter));
    match crate::stores::ndb::queries::query_note_keys(ndb_jsons, 1000).await {
        Ok(note_keys) if !note_keys.is_empty() => {
            let mut events = Vec::new();
            for (key, _) in note_keys {
                match crate::stores::ndb::queries::get_note_data(key).await {
                    Ok(note_data) => {
                        if let Ok(event) =
                            crate::stores::ndb::queries::note_data_to_event(&note_data)
                            && !crate::stores::ndb::policy_db::is_event_suppressed_by_policy(&event)
                            {
                                events.push(event);
                            }
                    }
                    Err(e) => log::warn!("Failed to get note data: {}", e),
                }
            }
            if !events.is_empty() {
                log::info!("Loaded {} events from nostrdb", events.len());
                if let Some(client) = get_client() {
                    let filter_clone = filter.clone();
                    dioxus::prelude::spawn(async move {
                        let _ = client
                            .fetch_events(filter_clone)
                            .timeout(timeout)
                            .await;
                    });
                }
                return Ok(events);
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("nostrdb query failed: {}, falling back to relays", e),
    }

    fetch_events_from_connected_relays(filter, timeout).await
}

/// Targeted event fetch with hybrid broadcast+targeted strategy.
///
/// 1. Bridge cache check (instant, native only — bridges nostrdb async ingestion gap)
/// 2. DB check (instant, direct primary key lookup)
/// 3. Broadcast to connected relays (fast, uses existing connections)
/// 4. Targeted author relays via NIP-65 resolution (if author known)
/// 5. Relay hints from nevent (if available)
/// 6. Fallback — gossip/outbox model
pub async fn fetch_event_targeted(
    parsed: crate::utils::nips::nip19::ParsedEventId,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let event_id = parsed.event_id;

    // Phase 0: Bridge cache check (instant, native only)
    #[cfg(feature = "native")]
    {
        let bridge_hit = crate::stores::ndb::get_cached_event(&event_id.to_bytes());
        log::debug!("fetch_event_targeted: Phase 0 bridge cache check for {:?} -> {}", event_id.to_hex(), if bridge_hit.is_some() { "HIT" } else { "MISS" });
        if let Some(event) = bridge_hit {
            return Ok(Some(event));
        }
    }

    // Phase 1: DB check (instant) — direct primary key lookup
    match client.database().event_by_id(&event_id).await {
        Ok(Some(event)) => {
            log::debug!("fetch_event_targeted: Phase 1 DB hit for {:?}", event_id.to_hex());
            return Ok(Some(event));
        }
        Ok(None) => {
            log::debug!("fetch_event_targeted: Phase 1 DB miss for {:?}", event_id.to_hex());
        }
        Err(e) => {
            log::debug!("fetch_event_targeted: Phase 1 DB error for {:?}: {}", event_id.to_hex(), e);
        }
    }

    // Phase 1.5: Feed cache fallback. The app-level feed cache (IndexedDB,
    // web-only) holds full event JSON for items displayed in feeds, which can
    // survive eviction from the bounded SDK DB. Seed the SDK DB with it so
    // future lookups hit Phase 1, then return.
    if let Some(event) = crate::stores::feed_cache::get_event_by_id(&event_id).await {
        log::debug!(
            "fetch_event_targeted: Phase 1.5 feed cache hit for {:?}",
            event_id.to_hex()
        );
        let _ = client.database().save_event(&event).await;
        return Ok(Some(event));
    }

    let filter = Filter::new().id(event_id).limit(1);

    // Phase 2: Broadcast to connected relays (fast)
    match fetch_events_from_connected_relays_with_client(
        &client,
        filter.clone(),
        Duration::from_secs(4),
    )
    .await
    {
        Ok(events) if !events.is_empty() => {
            log::debug!("fetch_event_targeted: Phase 2 broadcast hit for {:?}", event_id.to_hex());
            let event = events.into_iter().next();
            #[cfg(feature = "native")]
            if let Some(ref e) = event {
                crate::stores::ndb::cache_event(e);
            }
            return Ok(event);
        }
        Ok(events) => {
            log::debug!("fetch_event_targeted: Phase 2 broadcast miss for {:?} ({} events)", event_id.to_hex(), events.len());
        }
        Err(e) => {
            log::debug!("fetch_event_targeted: Phase 2 broadcast error for {:?}: {}", event_id.to_hex(), e);
        }
    }

    // Phase 3: Targeted author relays (if known)
    if let Some(author) = &parsed.author {
        let relay_urls = relay::coverage::resolve_user_relays(
            &author.to_hex(),
            relay::coverage::RelayPurpose::Write,
        )
        .await;
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter.clone(),
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(events) = result
                && let Some(event) = events.into_iter().next() {
                    log::debug!("fetch_event_targeted: Phase 3 author relays hit for {:?}", event_id.to_hex());
                    #[cfg(feature = "native")]
                    crate::stores::ndb::cache_event(&event);
                    return Ok(Some(event));
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Phase 4: Relay hints from nevent + HintIndex (`seen_on` and `e`/`q` hints)
    let mut combined_hints = parsed.relay_hints.clone();
    for indexed_hint in relay::hint_index::hints_for_event(&event_id) {
        if !combined_hints.contains(&indexed_hint) {
            combined_hints.push(indexed_hint);
        }
    }
    if !combined_hints.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &combined_hints).await;
        if !ephemeral.connected.is_empty() {
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter.clone(),
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(events) = result
                && let Some(event) = events.into_iter().next() {
                    log::debug!("fetch_event_targeted: Phase 4 relay hints hit for {:?}", event_id.to_hex());
                    #[cfg(feature = "native")]
                    crate::stores::ndb::cache_event(&event);
                    return Ok(Some(event));
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Phase 5: Fallback — outbox (gossip model)
    let events = fetch_events_aggregated_outbox(filter, timeout).await?;
    let event = events.into_iter().next();
    #[cfg(feature = "native")]
    if let Some(ref e) = event {
        crate::stores::ndb::cache_event(e);
    }
    Ok(event)
}

/// Fetch a user's events by targeting their NIP-65 write relays.
///
/// Resolves the user's relay list via the three-tier resolver, connects to those
/// relays (ephemerally), and fetches events. Falls back to the standard
/// `fetch_profile_events_from_relays` (SDK gossip) if no NIP-65 data is available
/// or the targeted fetch returns no results.
pub async fn fetch_profile_events_targeted(
    pubkey_hex: &str,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;

    let relay_urls = relay::coverage::resolve_user_relays(
        pubkey_hex,
        relay::coverage::RelayPurpose::Write,
    )
    .await;

    if !relay_urls.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter.clone(),
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(events) = result
                && !events.is_empty() {
                    log::debug!(
                        "fetch_profile_events_targeted: got {} events from author relays",
                        events.len()
                    );
                    return Ok(events);
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    fetch_profile_events_from_relays(filter, timeout).await
}

/// Parse a kind-0 event's content into `Metadata`.
///
/// Blank content is a valid profile wipe (the author cleared their
/// replaceable kind 0) and yields empty metadata rather than an error —
/// erroring would leave a stale older profile rendered forever.
pub fn parse_metadata_content(event: &nostr::event::Event) -> Result<nostr::nips::nip01::Metadata, String> {
    if event.content.trim().is_empty() {
        return Ok(nostr::nips::nip01::Metadata::new());
    }
    nostr::nips::nip01::Metadata::from_json(&event.content)
        .map_err(|e| format!("Failed to parse metadata: {}", e))
}

/// Fetch a user's metadata (kind 0) by targeting their NIP-65 write relays.
///
/// Resolves the user's relay list via the three-tier resolver, connects to those
/// relays (ephemerally), and queries for metadata. Falls back to the SDK's
/// broadcast `fetch_events` (READ-flagged relays) if no NIP-65 data is
/// available or the targeted fetch returns no results.
///
/// Returns the metadata together with the source event's `created_at` so
/// callers can apply strictly-newer replacement semantics (kind 0 is
/// replaceable; arrival order is not freshness).
pub async fn fetch_metadata_targeted(
    pubkey_hex: &str,
    timeout: Duration,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let public_key = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;

    let relay_urls = relay::coverage::resolve_user_relays(
        pubkey_hex,
        relay::coverage::RelayPurpose::Write,
    )
    .await;

    if !relay_urls.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let filter = Filter::new()
                .author(public_key)
                .kind(Kind::Metadata)
                .limit(1);
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter,
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            // `min()` = first under `Ord for Event` (descending created_at,
            // then id) — the newest snapshot regardless of collection order.
            if let Ok(events) = result
                && let Some(event) = events.into_iter().min() {
                    match parse_metadata_content(&event) {
                        Ok(metadata) => {
                            log::debug!("fetch_metadata_targeted: found via author relays");
                            return Ok(Some((metadata, event.created_at.as_secs())));
                        }
                        Err(e) => {
                            log::warn!("fetch_metadata_targeted: failed to parse metadata: {}", e);
                        }
                    }
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Broadcast fallback (same shape as `Client::fetch_metadata`, but via
    // `fetch_events` so the source event's `created_at` is available).
    let filter = Filter::new()
        .author(public_key)
        .kind(Kind::Metadata)
        .limit(1);
    match client.fetch_events(filter).timeout(timeout).await {
        Ok(events) => match events.into_iter().min() {
            Some(event) => parse_metadata_content(&event).map(|metadata| Some((metadata, event.created_at.as_secs()))),
            None => Ok(None),
        },
        Err(e) => Err(format!("Failed to fetch metadata: {}", e)),
    }
}

/// Fetch a user's metadata (kind 0) from the dedicated indexer relays.
///
/// Indexers (purplepag.es, coracle, …) are DISCOVERY-only pool members
/// connected at boot and purpose-built for kind 0 / 10002 / 10050 discovery.
/// This is the **fast path** for cold-profile metadata: it avoids the
/// `resolve_user_relays` + ephemeral-connect + outbox-fetch chain of
/// [`fetch_metadata_targeted`], which can take 5–10 s on a never-seen pubkey.
///
/// Returns the metadata together with the source event's `created_at` (see
/// [`fetch_metadata_targeted`]). Falls back to the broadcast `fetch_events`
/// only if the indexer fetch errors (e.g. indexers not yet connected).
pub async fn fetch_metadata_from_indexers(
    pubkey_hex: &str,
    timeout: Duration,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let public_key = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(public_key)
        .kind(Kind::Metadata)
        .limit(1);
    match relay::nip65::fetch_events_from_indexers(&client, filter, timeout).await {
        Ok(events) => {
            // Pick the newest kind 0 event (replaceable: highest created_at wins).
            if let Some(event) = events.into_iter().max_by_key(|e| e.created_at) {
                match parse_metadata_content(&event) {
                    Ok(metadata) => {
                        log::debug!("fetch_metadata_from_indexers: found via indexers");
                        return Ok(Some((metadata, event.created_at.as_secs())));
                    }
                    Err(e) => {
                        log::warn!("fetch_metadata_from_indexers: failed to parse metadata: {}", e);
                    }
                }
            }
            Ok(None)
        }
        Err(e) => {
            log::debug!("fetch_metadata_from_indexers: indexer fetch failed ({}); falling back to broadcast", e);
            // Indexers not connected yet or other transient error — fall back to
            // the broadcast fetch which targets READ-flagged relays.
            let filter = Filter::new()
                .author(public_key)
                .kind(Kind::Metadata)
                .limit(1);
            match client.fetch_events(filter).timeout(timeout).await {
                Ok(events) => match events.into_iter().next() {
                    Some(event) => parse_metadata_content(&event).map(|metadata| Some((metadata, event.created_at.as_secs()))),
                    None => Ok(None),
                },
                Err(e) => Err(format!("Failed to fetch metadata: {}", e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::stores::nostr_client::eose::fetch_quorum_threshold;

    #[test]
    fn quorum_eose_threshold_is_half_rounded_up() {
        assert_eq!(fetch_quorum_threshold(0), 1);
        assert_eq!(fetch_quorum_threshold(1), 1);
        assert_eq!(fetch_quorum_threshold(2), 1);
        assert_eq!(fetch_quorum_threshold(3), 2);
        assert_eq!(fetch_quorum_threshold(5), 3);
        assert_eq!(fetch_quorum_threshold(10), 5);
        assert_eq!(fetch_quorum_threshold(15), 8);
    }

    // ---- R9: quorum-EOSE termination (pure helpers) ----

    mod quorum_termination {
        use super::super::{closed_completes_relay, quorum_break, quorum_reachable};
        use nostr::types::url::RelayUrl;
        use std::collections::HashSet;

        fn url(s: &str) -> RelayUrl {
            RelayUrl::parse(s).unwrap()
        }

        /// (3) Zero reached relays: `fetch_quorum_threshold(0)` is 1 and no
        /// relay exists to answer it, so the fetch can only park until the
        /// timeout. The caller must exit instead.
        #[test]
        fn zero_targets_is_unreachable() {
            assert!(!quorum_reachable(0, 0));
            assert!(quorum_reachable(1, 0));
            assert!(quorum_reachable(3, 2));
            // Every reached relay answered: nothing is left to wait for.
            assert!(!quorum_reachable(3, 3));
            assert!(!quorum_reachable(1, 1));
            assert!(!quorum_reachable(2, 5), "answered can only exceed target through miscounting; treated as done");
        }

        /// (2) A CLOSED completes its relay exactly once, and never
        /// double-counts a relay that already EOSE'd (or vice versa).
        #[test]
        fn closed_completes_relay_once() {
            let mut answered = HashSet::new();
            let a = url("wss://a.example");
            let b = url("wss://b.example");
            assert!(closed_completes_relay(&a, &mut answered));
            assert!(!closed_completes_relay(&a, &mut answered), "duplicate CLOSED is ignored");
            // b EOSE'd first, then (after a NIP-42 resubscribe) CLOSED: still one.
            assert!(answered.insert(b.to_string()));
            assert!(!closed_completes_relay(&b, &mut answered));
            assert_eq!(answered.len(), 2);
        }

        #[test]
        fn break_requires_quorum_and_floor() {
            // target 3 → threshold 2; 2s empty-result guard.
            assert!(!quorum_break(1, 3, 2, true, false, 10_000), "quorum unmet");
            assert!(!quorum_break(2, 3, 2, false, true, 10_000), "floor not elapsed");
            // Quorum met, one relay still streaming: the empty guard applies.
            assert!(!quorum_break(2, 3, 2, true, false, 1_999));
            assert!(quorum_break(2, 3, 2, true, false, 2_000));
            assert!(quorum_break(2, 3, 2, true, true, 0));
        }

        /// Every reached relay answered (EOSE ∪ CLOSED): nothing more can
        /// arrive, so an empty result is final without the 2s guard.
        #[test]
        fn all_answered_exits_without_the_empty_guard() {
            assert!(quorum_break(3, 3, 2, true, false, 0));
            assert!(quorum_break(1, 1, 1, true, false, 0));
            // A refusing relay alone is a complete answer when it was the only
            // target — the "one relay CLOSED holds the fetch" regression.
            assert!(quorum_break(1, 1, 1, true, false, 0));
            // ... but the floor still applies.
            assert!(!quorum_break(3, 3, 2, false, false, 10_000));
        }

        /// A single CLOSED among three targets does not by itself end the
        /// fetch (threshold 2): the other two still get their chance.
        #[test]
        fn single_closed_does_not_end_a_three_relay_fetch() {
            assert!(!quorum_break(1, 3, 2, true, false, 10_000));
            // CLOSED + one EOSE = quorum.
            assert!(quorum_break(2, 3, 2, true, false, 2_000));
        }
    }

    // ---- R9: termination against mock relays (native-only: `local-relay`) ----

    // Native-only twice over: `local-relay` is native, and the `web`
    // feature (the host `cargo test` default) routes sleeps through
    // wasm-bindgen imports. Runs under the desktop/mobile test targets.
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "web")))]
    mod quorum_termination_mock {
        use super::super::{fetch_events_quorum_multi, fetch_newest_with_quorum};
        use nostr::filter::Filter;
        use nostr_sdk::client::Client;
        use nostr_sdk::local_relay::{
            LocalRelay, LocalRelayBuilder, QueryPolicy, QueryPolicyResult,
        };
        use std::future::Future;
        use std::pin::Pin;
        use std::time::Duration;

        /// Answers every REQ with `CLOSED <id> "error: ..."` — the shape of a
        /// relay refusing the subscription (blocked / rate-limited).
        #[derive(Debug)]
        struct RefuseAllQueries;

        impl QueryPolicy for RefuseAllQueries {
            fn admit_query<'a>(
                &'a self,
                _query: &'a mut Filter,
                _addr: &'a std::net::SocketAddr,
            ) -> Pin<Box<dyn Future<Output = QueryPolicyResult> + Send + 'a>> {
                Box::pin(async {
                    QueryPolicyResult::reject(
                        nostr::message::MachineReadablePrefix::Error,
                        "too many subscriptions",
                    )
                })
            }
        }

        /// Never answers a REQ: the fetch parks on its deadline, which is
        /// what a cancellation test needs.
        #[derive(Debug)]
        struct NeverAnswers;

        impl QueryPolicy for NeverAnswers {
            fn admit_query<'a>(
                &'a self,
                _query: &'a mut Filter,
                _addr: &'a std::net::SocketAddr,
            ) -> Pin<Box<dyn Future<Output = QueryPolicyResult> + Send + 'a>> {
                Box::pin(std::future::pending())
            }
        }

        async fn refusing_relay_client() -> Client {
            let relay = LocalRelay::builder().query_policy(RefuseAllQueries).build();
            relay.run().await.unwrap();
            let client = Client::default();
            client
                .add_relay(relay.url().await)
                .and_connect()
                .await
                .unwrap();
            client
        }

        /// Poll the relay's live subscription count until `pred` holds (for
        /// at most ~5s); returns whether it ever did.
        async fn wait_subscriptions(
            relay: &nostr_sdk::relay::Relay,
            pred: impl Fn(usize) -> bool,
        ) -> bool {
            for _ in 0..250 {
                if pred(relay.subscriptions().await.len()) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            pred(relay.subscriptions().await.len())
        }

        /// (3) A REQ that reached no relay returns immediately instead of
        /// parking for the whole timeout on an unreachable threshold. Here the
        /// only READ relay refuses the queue (`Banned`): the SDK still returns
        /// `Ok` with an empty `success` set, so `target == 0`, threshold 1,
        /// and nobody ever to answer it.
        #[tokio::test]
        async fn no_reached_relay_returns_empty_immediately() {
            let relay = LocalRelay::builder().build();
            relay.run().await.unwrap();
            let url = relay.url().await;
            let client = Client::default();
            // Member of the pool (READ capability) but never operational.
            client.add_relay(url.clone()).await.unwrap();
            client.relays().await.get(&url).cloned().unwrap().ban();

            let started = std::time::Instant::now();
            let events = fetch_events_quorum_multi(
                &client,
                vec![Filter::new().kind(nostr::event::Kind::TextNote)],
                Duration::from_secs(10),
                10,
                Duration::ZERO,
            )
            .await
            .unwrap();
            assert!(events.is_empty());
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "must not wait for the timeout ({:?})",
                started.elapsed()
            );
        }

        /// (2) A relay that refuses the REQ is done answering: with it as the
        /// only target the fetch completes at once (threshold 1 is met by the
        /// CLOSED) instead of holding until the deadline.
        #[tokio::test]
        async fn closed_relay_completes_the_fetch() {
            let client = refusing_relay_client().await;
            let started = std::time::Instant::now();
            let events = fetch_events_quorum_multi(
                &client,
                vec![Filter::new().kind(nostr::event::Kind::TextNote)],
                Duration::from_secs(10),
                10,
                Duration::ZERO,
            )
            .await
            .unwrap();
            assert!(events.is_empty());
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "CLOSED must end the fetch before the deadline ({:?})",
                started.elapsed()
            );
        }

        /// (1) Dropping the fetch future mid-flight closes the REQ: the SDK
        /// side forgets the subscription (the CLOSE is what the normal path
        /// would have sent).
        #[tokio::test]
        async fn dropping_the_fetch_closes_the_req() {
            let relay = LocalRelay::builder().query_policy(NeverAnswers).build();
            relay.run().await.unwrap();
            let url = relay.url().await;
            let client = Client::default();
            client.add_relay(url.clone()).and_connect().await.unwrap();
            let relay_handle = client.relays().await.get(&url).cloned().unwrap();

            let fetch_client = client.clone();
            let fetch = tokio::spawn(async move {
                fetch_events_quorum_multi(
                    &fetch_client,
                    vec![Filter::new().kind(nostr::event::Kind::TextNote)],
                    // Long deadline: only the cancellation below can end it.
                    Duration::from_secs(30),
                    10,
                    Duration::ZERO,
                )
                .await
            });

            // The REQ is registered on the relay ...
            assert!(
                wait_subscriptions(&relay_handle, |n| n == 1).await,
                "subscription was never registered"
            );
            // ... and is still open shortly before the drop (the relay never answers).
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(relay_handle.subscriptions().await.len(), 1);

            fetch.abort();
            assert!(fetch.await.is_err(), "task was cancelled");

            // Drop guard fired: the CLOSE removed the subscription.
            assert!(
                wait_subscriptions(&relay_handle, |n| n == 0).await,
                "REQ still open after the fetch future was dropped: {:?}",
                relay_handle.subscriptions().await
            );
        }

        /// A preference-blob load cancelled mid-flight (a route unmount) is
        /// dropped the same way; its REQ must not stay open either.
        #[tokio::test]
        async fn dropping_the_newest_fetch_closes_the_req() {
            let relay = LocalRelay::builder().query_policy(NeverAnswers).build();
            relay.run().await.unwrap();
            let url = relay.url().await;
            let client = Client::default();
            client.add_relay(url.clone()).and_connect().await.unwrap();
            let relay_handle = client.relays().await.get(&url).cloned().unwrap();

            let fetch_client = client.clone();
            let fetch = tokio::spawn(async move {
                fetch_newest_with_quorum(
                    &fetch_client,
                    Filter::new().kind(nostr::event::Kind::Custom(30078)),
                    Duration::from_secs(30),
                )
                .await
            });
            assert!(
                wait_subscriptions(&relay_handle, |n| n == 1).await,
                "subscription was never registered"
            );
            fetch.abort();
            assert!(fetch.await.is_err(), "task was cancelled");
            assert!(
                wait_subscriptions(&relay_handle, |n| n == 0).await,
                "REQ still open after the newest fetch was dropped: {:?}",
                relay_handle.subscriptions().await
            );
        }

        /// Two relays, two versions of one addressable event: one relay still
        /// holds an older version (it missed the replacement). The fetch must
        /// answer the newer `created_at`, whichever relay answered first —
        /// returning the stale one would let the next save overwrite the
        /// newer event with state derived from the older one.
        #[tokio::test]
        async fn newest_fetch_answers_the_newest_version_across_relays() {
            use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
            use nostr::types::time::Timestamp;
            use nostr_sdk::prelude::Keys;

            let stale = LocalRelay::builder().build();
            let fresh = LocalRelay::builder().build();
            stale.run().await.unwrap();
            fresh.run().await.unwrap();
            let stale_url = stale.url().await;
            let fresh_url = fresh.url().await;
            let client = Client::default();
            client
                .add_relay(stale_url.clone())
                .and_connect()
                .await
                .unwrap();
            client
                .add_relay(fresh_url.clone())
                .and_connect()
                .await
                .unwrap();

            let keys = Keys::generate();
            let version = |content: &str, created_at: u64| {
                // An addressable event is only valid with its `d` tag: a
                // relay rejects one without it.
                EventBuilder::new(Kind::Custom(30078), content)
                    .tags([Tag::identifier("nostr.blue/test")])
                    .custom_created_at(Timestamp::from(created_at))
                    .finalize(&keys)
                    .unwrap()
            };
            let older = version("older", 1_700_000_000);
            let newer = version("newer", 1_700_000_100);
            // Only the stale relay ever saw the older version, and only the
            // fresh relay the replacement (an addressable event replaces the
            // older version on a relay that sees both).
            for (event, url) in [(&older, &stale_url), (&newer, &fresh_url)] {
                let sent = client.send_event(event).to(vec![url.clone()]).await.unwrap();
                assert_eq!(sent.success.len(), 1, "the relay must accept the fixture event");
            }

            let filter = Filter::new()
                .author(keys.public_key())
                .kind(Kind::Custom(30078))
                .identifier("nostr.blue/test")
                .limit(1);
            let got = fetch_newest_with_quorum(&client, filter, Duration::from_secs(10))
                .await
                .unwrap();
            assert_eq!(
                got.as_ref().map(|e| e.content.as_str()),
                Some("newer"),
                "the newest version must win across relays"
            );
            // Every reached relay answered (two of two): both REQs are closed.
            for url in [&stale_url, &fresh_url] {
                let handle = client.relays().await.get(url).cloned().unwrap();
                assert_eq!(handle.subscriptions().await.len(), 0, "REQ closed on {url}");
            }
        }
    }

    // ---- Newest replaceable event: exit policy (pure helpers) ----

    mod newest_replaceable {
        use super::super::{newest_quorum_reached, newest_quorum_threshold,
                           NEWEST_MIN_COLLECT_WINDOW};
        use std::time::Duration;

        const AT_FLOOR: Duration = NEWEST_MIN_COLLECT_WINDOW;
        const BEFORE_FLOOR: Duration = Duration::from_millis(100);

        #[test]
        fn three_fast_empty_relays_do_not_end_the_fetch() {
            // 10 relays reached, threshold 3. Three EOSE within 100 ms must NOT
            // end the fetch (the relay holding the newest version may still
            // answer)...
            assert!(!newest_quorum_reached(3, 10, BEFORE_FLOOR));
            // ...but the same quorum does once the min-collect window elapsed.
            assert!(newest_quorum_reached(3, 10, AT_FLOOR));
        }

        #[test]
        fn every_relay_answering_ends_immediately() {
            // Nothing left to wait for — the floor does not apply.
            assert!(newest_quorum_reached(10, 10, BEFORE_FLOOR));
            assert!(newest_quorum_reached(1, 1, Duration::ZERO));
        }

        #[test]
        fn quorum_below_the_floor_never_ends_even_after_the_window() {
            // 2 of 10 answered after 5s: below the floor of
            // NEWEST_MIN_EOSE_RELAYS.
            assert!(!newest_quorum_reached(2, 10, Duration::from_secs(5)));
            // Two relays reached, one answered: the policy threshold would
            // be 2, and the floor keeps a single relay from ever being a
            // quorum.
            assert!(!newest_quorum_reached(1, 2, Duration::from_secs(5)));
        }

        #[test]
        fn zero_reached_never_quorums() {
            assert!(!newest_quorum_reached(0, 0, Duration::from_secs(5)));
        }

        #[test]
        fn threshold_follows_the_unified_liveness_policy() {
            assert_eq!(newest_quorum_threshold(10), 3);
            assert_eq!(newest_quorum_threshold(100), 30);
            assert_eq!(newest_quorum_threshold(2), 2);
            assert_eq!(newest_quorum_threshold(1), 1);
        }

        /// The two collectors deliberately disagree: a first event must not
        /// end a newest-version fetch on its own.
        #[test]
        fn an_event_does_not_short_circuit_the_newest_fetch() {
            // `quorum_break` (the everything-fetch) stops at the first event
            // once floored; the newest-version policy has no event arm at all.
            use super::super::{quorum_break, NEWEST_MIN_EOSE_RELAYS};
            assert!(quorum_break(3, 10, 3, true, true, 0));
            let _ = NEWEST_MIN_EOSE_RELAYS;
            // Same shape for the newest fetch: 3 of 10 answered inside the
            // window → keep collecting, whatever has arrived.
            assert!(!newest_quorum_reached(3, 10, BEFORE_FLOOR));
        }
    }

    // ---- The one cancellation guard both collectors share ----

    mod unsubscribe_guard {
        use super::super::UnsubscribeOnDrop;
        use nostr_sdk::client::Client;
        use nostr_sdk::prelude::SubscriptionId;

        #[test]
        fn is_armed_until_the_owner_disarms_it() {
            // Only the armed state is observable without a relay (an armed
            // drop schedules a CLOSE via `spawn_detached`); what matters is
            // that the happy-path `disarm` leaves nothing for `drop` to do,
            // and that a guard starts armed.
            let client = Client::new();
            let guard = UnsubscribeOnDrop::new(&client, SubscriptionId::new("probe"));
            assert!(guard.armed());
            let mut guard = guard;
            guard.disarm();
            assert!(!guard.armed());
            drop(guard); // disarmed: nothing scheduled
        }
    }

    mod count_backfill_targeting {
        use super::super::intersect_ranked_with_connected;
        use std::collections::HashSet;

        fn set(urls: &[&str]) -> HashSet<String> {
            urls.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn preserves_rank_order_and_drops_unconnected() {
            let ranked = vec![
                "wss://a.example".to_string(),
                "wss://b.example".to_string(),
                "wss://c.example".to_string(),
            ];
            // b and c are connected; a (top-ranked) is not in the pool.
            let connected = set(&["wss://b.example", "wss://c.example"]);
            let got = intersect_ranked_with_connected(&ranked, &connected, 3);
            assert_eq!(
                got,
                vec!["wss://b.example".to_string(), "wss://c.example".to_string()]
            );
        }

        #[test]
        fn caps_at_max() {
            let ranked: Vec<String> = (1..=5)
                .map(|i| format!("wss://relay{i}.example"))
                .collect();
            let connected: HashSet<String> = ranked.iter().cloned().collect();
            let got = intersect_ranked_with_connected(&ranked, &connected, 3);
            assert_eq!(got.len(), 3);
            // Rank order: the first three ranked candidates win.
            assert_eq!(got[0], "wss://relay1.example");
            assert_eq!(got[2], "wss://relay3.example");
        }

        #[test]
        fn empty_inputs_yield_empty() {
            assert!(intersect_ranked_with_connected(&[], &set(&["wss://x"]), 3).is_empty());
            assert!(intersect_ranked_with_connected(
                &["wss://x".to_string()],
                &HashSet::new(),
                3
            )
            .is_empty());
            // max == 0 selects nothing.
            assert!(intersect_ranked_with_connected(
                &["wss://x".to_string()],
                &set(&["wss://x"]),
                0
            )
            .is_empty());
        }
    }
}
