use super::super::signals::get_client;
use super::*;
use crate::stores::relay;
use nostr_sdk::prelude::*;
use std::time::Duration;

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
pub(super) struct UnsubscribeOnDrop {
    client: Option<Client>,
    sub_id: SubscriptionId,
}

impl UnsubscribeOnDrop {
    pub(super) fn new(client: &Client, sub_id: SubscriptionId) -> Self {
        Self {
            client: Some(client.clone()),
            sub_id,
        }
    }

    /// The owner closed the REQ itself; do nothing on drop.
    pub(super) fn disarm(&mut self) {
        self.client = None;
    }

    /// Whether a drop would still send the CLOSE.
    #[cfg(test)]
    pub(super) fn armed(&self) -> bool {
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
pub(super) fn should_defer_closed_for_auth(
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
    let threshold = super::super::eose::fetch_quorum_threshold(target);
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
pub(super) const NEWEST_MIN_COLLECT_WINDOW: Duration = Duration::from_millis(800);

/// Fewest relays that must EOSE before the quorum exit is considered.
pub(super) const NEWEST_MIN_EOSE_RELAYS: usize = 3;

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
pub(super) fn newest_quorum_threshold(reached: usize) -> usize {
    super::super::eose::realtime_liveness_threshold(reached, reached)
}

/// Exit policy evaluated whenever a relay answers (EOSE or CLOSED).
///
/// * Every reached relay answered → done: there is nothing left to collect.
/// * Otherwise the quorum (`max(threshold, NEWEST_MIN_EOSE_RELAYS)`) must be
///   met AND [`NEWEST_MIN_COLLECT_WINDOW`] must have elapsed.
pub(super) fn newest_quorum_reached(eose_relays: usize, reached: usize, elapsed: Duration) -> bool {
    if reached > 0 && eose_relays >= reached {
        return true;
    }
    eose_relays >= newest_quorum_threshold(reached).max(NEWEST_MIN_EOSE_RELAYS)
        && elapsed >= NEWEST_MIN_COLLECT_WINDOW
}

/// Keep the newest event (by `created_at`, NIP-01 tie-breaking equal
/// timestamps by lexicographically lowest `event.id`) seen for this subscription.
pub(super) fn keep_newest(best: &mut Option<nostr::event::Event>, event: nostr::event::Event) {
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
pub(super) async fn collect_newest_with_quorum(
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
pub(super) fn now_ms() -> u64 {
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
