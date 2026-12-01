//! One-shot NIP-78 fetch with quorum-EOSE early-exit.
//!
//! Replaces the previous pattern of `client.fetch_events(filter, timeout)`
//! which waits for ALL relays to EOSE (or the timeout to fire). Since many
//! pool relays are dead and will never EOSE, this often burns the full
//! timeout on every load.
//!
//! Instead, this module manually subscribes, counts EOSE per relay, and
//! early-exits once the quorum has answered AND a minimum collection window
//! has elapsed (threshold via the unified EOSE policy module
//! `stores::nostr_client::eose` — realtime-liveness shape).

use std::collections::HashSet;
use std::time::Duration;

use futures::StreamExt;
use nostr::event::Event;
use nostr::message::relay::RelayMessage;
use nostr::types::RelayUrl;
use nostr_sdk::client::Client;
use nostr_sdk::client::ClientNotification;
use nostr_sdk::prelude::SubscriptionId;

/// The SDK notification stream (`Client::notifications()`).
type NotificationStream = std::pin::Pin<Box<dyn futures::Stream<Item = ClientNotification> + Send>>;

/// Minimum time the fetch keeps collecting before a quorum may end it.
///
/// The quorum alone is `max(3, 30%)` of the relays the REQ reached, and
/// three fast relays that hold nothing EOSE within milliseconds — ending the
/// fetch before the relay that actually stores the blob has answered, which
/// then reads as "no blob on relays" (`LoadedDefaults`) and lets the next
/// save overwrite the remote blob. The floor gives slower relays a chance;
/// a relay that already answered is never waited for again (see
/// [`quorum_reached`]).
pub const MIN_COLLECT_WINDOW: Duration = Duration::from_millis(800);

/// Fewest relays that must EOSE before the quorum exit is considered.
pub const MIN_EOSE_RELAYS: usize = 3;

/// One-shot fetch: subscribe, collect events + EOSE, early-exit on quorum,
/// return the newest event (by `created_at`).
///
/// The notification stream is created BEFORE subscribing (the SDK only
/// delivers messages received after the stream exists), and the
/// subscription is closed on every exit path — including the future being
/// dropped mid-flight — via [`UnsubscribeOnDrop`].
pub async fn fetch_newest_with_quorum(
    client: &Client,
    filter: nostr::filter::Filter,
    timeout: Duration,
) -> Result<Option<Event>, String> {
    // Listen first: anything a relay sends before this stream exists is
    // dropped by the SDK's broadcast channel, and a fast relay can answer
    // within the same tick as the subscribe.
    let notifications: NotificationStream = client.notifications();

    // Subscribe (no auto-close — we manage the lifecycle manually).
    let sub_output = client
        .subscribe(filter)
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    // Denominator for the quorum: the relays the REQ was actually handed
    // to. `client.subscribe()` resolves per relay — connected READ relays
    // (or the gossip outbox breakdown) succeed, disconnected / write-only /
    // DISCOVERY-only members fail — so this is exact, unlike counting pool
    // members.
    let reached = sub_output.success.len();
    let sub_id = sub_output.value;
    if reached == 0 {
        let _ = client.unsubscribe(&sub_id).await;
        return Err("subscribe: no relay reached".to_string());
    }

    let mut unsubscribe_guard = UnsubscribeOnDrop::new(client.clone(), sub_id.clone());
    let result = collect_with_quorum(notifications, &sub_id, reached, timeout).await;
    // Happy path: close explicitly, then disarm the guard so it does not
    // send a second CLOSE.
    let _ = client.unsubscribe(&sub_id).await;
    unsubscribe_guard.disarm();
    result
}

/// Sends `CLOSE` for a subscription when dropped before being disarmed.
///
/// `Drop` cannot await, so the CLOSE is fire-and-forget on the platform
/// executor (`spawn_detached`: no Dioxus runtime is required, which matters
/// because a drop can happen while the runtime is tearing a scope down).
struct UnsubscribeOnDrop {
    cleanup: Option<Client>,
    sub_id: SubscriptionId,
}

impl UnsubscribeOnDrop {
    fn new(client: Client, sub_id: SubscriptionId) -> Self {
        Self {
            cleanup: Some(client),
            sub_id,
        }
    }

    /// The subscription has been closed by the owner; do nothing on drop.
    fn disarm(&mut self) {
        self.cleanup = None;
    }

    fn armed(&self) -> bool {
        self.cleanup.is_some()
    }
}

impl Drop for UnsubscribeOnDrop {
    fn drop(&mut self) {
        if let Some(client) = self.cleanup.take() {
            let sub_id = self.sub_id.clone();
            log::debug!("fetch_newest_with_quorum: cancelled mid-flight, closing {sub_id:?}");
            crate::platform::spawn::spawn_detached(async move {
                let _ = client.unsubscribe(&sub_id).await;
            });
        }
    }
}

/// Quorum threshold for a REQ that reached `reached` relays: the unified
/// realtime-liveness policy — `max(3, 30%)`, capped at `reached`.
pub(crate) fn quorum_threshold(reached: usize) -> usize {
    crate::stores::nostr_client::eose::realtime_liveness_threshold(reached, reached)
}

/// Exit policy evaluated whenever a relay answers (EOSE or CLOSED).
///
/// * Every reached relay answered → done: there is nothing left to collect.
/// * Otherwise the quorum (`max(threshold, MIN_EOSE_RELAYS)`) must be met
///   AND [`MIN_COLLECT_WINDOW`] must have elapsed.
pub(crate) fn quorum_reached(eose_relays: usize, reached: usize, elapsed: Duration) -> bool {
    if reached > 0 && eose_relays >= reached {
        return true;
    }
    eose_relays >= quorum_threshold(reached).max(MIN_EOSE_RELAYS) && elapsed >= MIN_COLLECT_WINDOW
}

/// Keep the newest event (by `created_at`) seen for this subscription.
fn keep_newest(best: &mut Option<Event>, event: Event) {
    match best {
        None => *best = Some(event),
        Some(current) => {
            if event.created_at > current.created_at {
                *best = Some(event);
            }
        }
    }
}

/// Collect events + EOSE for a subscription until quorum or timeout.
async fn collect_with_quorum(
    mut notifications: NotificationStream,
    sub_id: &SubscriptionId,
    reached: usize,
    timeout: Duration,
) -> Result<Option<Event>, String> {
    let mut best: Option<Event> = None;
    // Dedup per relay: a relay that sends EOSE (or duplicate EOSE/CLOSED
    // frames) is counted once.
    let mut answered: HashSet<RelayUrl> = HashSet::new();
    let threshold = quorum_threshold(reached);
    let started = instant::Instant::now();

    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                log::debug!(
                    "fetch_newest_with_quorum: timeout (answered={}/{reached}, threshold={threshold})",
                    answered.len()
                );
                break;
            }
            recv_result = notifications.next() => {
                match recv_result {
                    Some(ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    }) if subscription_id == *sub_id => {
                        keep_newest(&mut best, *event);
                    }
                    Some(ClientNotification::Message { relay_url, message }) => {
                        match message.as_ref() {
                            // The SDK only emits `ClientNotification::Event`
                            // the FIRST time an event is seen; events already
                            // persisted (a prefs blob from a previous load)
                            // surface ONLY as raw `Message(Event)` — consume
                            // them here or cached blobs are silently missed.
                            RelayMessage::Event { subscription_id, event }
                                if subscription_id.as_ref() == sub_id =>
                            {
                                keep_newest(&mut best, (**event).clone());
                            }
                            RelayMessage::EndOfStoredEvents(id) if id.as_ref() == sub_id => {
                                if answered.insert(relay_url)
                                    && quorum_reached(answered.len(), reached, started.elapsed())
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
                            // it as answered so it does not hold the fetch.
                            RelayMessage::Closed { subscription_id, .. }
                                if subscription_id.as_ref() == sub_id
                                    && answered.insert(relay_url)
                                    && quorum_reached(answered.len(), reached, started.elapsed()) =>
                            {
                                break;
                            }
                            _ => {}
                        }
                    }
                    Some(ClientNotification::Shutdown) => break,
                    // Stream ended (client shut down / dropped).
                    None => break,
                    Some(_) => {}
                }
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT_FLOOR: Duration = MIN_COLLECT_WINDOW;
    const BEFORE_FLOOR: Duration = Duration::from_millis(100);

    #[test]
    fn three_fast_empty_relays_no_longer_end_the_fetch() {
        // 10 relays reached, threshold 3. Three EOSE within 100 ms must NOT
        // end the fetch (the relay holding the blob may still answer)...
        assert!(!quorum_reached(3, 10, BEFORE_FLOOR));
        // ...but the same quorum does once the min-collect window elapsed.
        assert!(quorum_reached(3, 10, AT_FLOOR));
    }

    #[test]
    fn every_relay_answering_ends_immediately() {
        // Nothing left to wait for — the floor does not apply.
        assert!(quorum_reached(10, 10, BEFORE_FLOOR));
        assert!(quorum_reached(1, 1, Duration::ZERO));
    }

    #[test]
    fn quorum_below_threshold_never_ends_even_after_the_floor() {
        // 2 of 10 answered after 5s: below the floor of MIN_EOSE_RELAYS.
        assert!(!quorum_reached(2, 10, Duration::from_secs(5)));
        // Two relays reached, one answered: the policy threshold would be
        // 2, and the floor keeps a single relay from ever being a quorum.
        assert!(!quorum_reached(1, 2, Duration::from_secs(5)));
    }

    #[test]
    fn zero_reached_never_quorums() {
        assert!(!quorum_reached(0, 0, Duration::from_secs(5)));
    }

    #[test]
    fn threshold_follows_the_unified_policy() {
        assert_eq!(quorum_threshold(10), 3);
        assert_eq!(quorum_threshold(100), 30);
        assert_eq!(quorum_threshold(2), 2);
        assert_eq!(quorum_threshold(1), 1);
    }

    #[test]
    fn unsubscribe_guard_is_disarmed_by_the_owner() {
        // Only the armed state is observable without an executor (an armed
        // drop schedules a CLOSE via `spawn_detached`); what matters here
        // is that the happy-path `disarm` leaves nothing for `drop` to do.
        let client = Client::new();
        let mut guard = UnsubscribeOnDrop::new(client, SubscriptionId::new("probe"));
        assert!(guard.armed());
        assert_eq!(guard.sub_id, SubscriptionId::new("probe"));
        guard.disarm();
        assert!(!guard.armed());
        assert!(guard.cleanup.is_none());
        drop(guard); // disarmed: nothing scheduled
    }
}
