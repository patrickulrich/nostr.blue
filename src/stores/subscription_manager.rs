//! Subscription management helpers using SDK's auto-close options
//!
//! Provides consistent subscription patterns:
//! - `subscribe_realtime` - Long-lived subscriptions with inactivity timeout
//! - `subscribe_once` - One-time fetches that close after EOSE
//! - `subscribe_for_events` - Wait for specific number of events
//! - `spawn_subscription` - Dispatcher-backed subscription with a stale
//!   guard and a shutdown handle (replaces the hand-rolled
//!   `spawn + notifications() + loop` boilerplate); the listener is attached
//!   BEFORE the REQ goes out (register-first, see `spawn_subscription_opts`)
//! - `subscribe_tracked` - Listener-less REQ that only warms the shared event
//!   database, returned behind the same leak-safe guard
//! - `ReqWatcher` - one REQ, opened and then watched event by event until a
//!   predicate answers, a deadline passes or a periodic check stops it: the
//!   shape of every "subscribe, send, wait for the reply" flow (replaces the
//!   hand-rolled `subscribe + notifications() + loop + select!` boilerplate)
//! - `spawn_stream_listener` - one listener for a caller-owned *set* of REQs
//! - `FilterDiffTracker` - skip-when-unchanged diffing for re-targeting
use nostr_sdk::relay::{ReqExitPolicy, SubscribeAutoCloseOptions};
use nostr_sdk::prelude::{Client, Filter, SubscriptionId};
use nostr::types::url::RelayUrl;
use std::sync::Arc;
use std::time::Duration;
/// Subscribe for real-time updates with auto-close after inactivity
///
/// The subscription will close automatically after the specified duration
/// of inactivity following EOSE (End Of Stored Events). This prevents
/// resource leaks while allowing real-time event streaming.
///
/// # Arguments
/// * `client` - The Nostr client
/// * `filter` - The subscription filter
/// * `idle_timeout_secs` - Seconds of inactivity after EOSE before auto-close (default: 300)
///
/// # Returns
/// The subscription ID for tracking and manual cleanup if needed
pub async fn subscribe_realtime(
    client: &Client,
    filter: Filter,
    idle_timeout_secs: Option<u64>,
) -> Result<SubscriptionId, String> {
    let timeout = Duration::from_secs(idle_timeout_secs.unwrap_or(300));
    let auto_close = SubscribeAutoCloseOptions::default()
        .exit_policy(ReqExitPolicy::WaitDurationAfterEOSE(timeout));
    client
        .subscribe(filter)
        .close_on(auto_close)
        .await
        .map(|output| output.value)
        .map_err(|e| format!("Failed to subscribe: {}", e))
}
/// Subscribe for a one-time fetch that closes after EOSE
///
/// The subscription will close automatically once all relays have sent EOSE
/// (End Of Stored Events). Use this for initial data fetches where you don't
/// need ongoing updates.
///
/// # Arguments
/// * `client` - The Nostr client
/// * `filter` - The subscription filter
/// * `timeout` - Maximum time to wait for events
///
/// # Returns
/// The subscription ID (subscription will auto-close)
#[allow(dead_code)]
pub async fn subscribe_once(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> Result<SubscriptionId, String> {
    let auto_close = SubscribeAutoCloseOptions::default()
        .exit_policy(ReqExitPolicy::ExitOnEOSE)
        .timeout(Some(timeout));
    client
        .subscribe(filter)
        .close_on(auto_close)
        .await
        .map(|output| output.value)
        .map_err(|e| format!("Failed to subscribe: {}", e))
}
/// Subscribe and wait for a specific number of events after EOSE
///
/// Useful when you expect a certain number of new events and want to
/// close the subscription once they arrive.
///
/// # Arguments
/// * `client` - The Nostr client
/// * `filter` - The subscription filter
/// * `event_count` - Number of events to wait for after EOSE (max 65535)
/// * `timeout` - Maximum time to wait
///
/// # Returns
/// The subscription ID
#[allow(dead_code)]
pub async fn subscribe_for_events(
    client: &Client,
    filter: Filter,
    event_count: u16,
    timeout: Duration,
) -> Result<SubscriptionId, String> {
    let auto_close = SubscribeAutoCloseOptions::default()
        .exit_policy(ReqExitPolicy::WaitForEventsAfterEOSE(event_count))
        .timeout(Some(timeout));
    client
        .subscribe(filter)
        .close_on(auto_close)
        .await
        .map(|output| output.value)
        .map_err(|e| format!("Failed to subscribe: {}", e))
}
/// Subscribe with full control over auto-close behavior
///
/// # Arguments
/// * `client` - The Nostr client
/// * `filter` - The subscription filter
/// * `exit_policy` - When to auto-close the subscription
/// * `timeout` - Optional maximum time for the subscription
/// * `idle_timeout` - Optional timeout for idle connections
///
/// # Returns
/// The subscription ID
#[allow(dead_code)]
pub async fn subscribe_with_options(
    client: &Client,
    filter: Filter,
    exit_policy: ReqExitPolicy,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
) -> Result<SubscriptionId, String> {
    let mut auto_close = SubscribeAutoCloseOptions::default().exit_policy(exit_policy);
    if let Some(t) = timeout {
        auto_close = auto_close.timeout(Some(t));
    }
    if let Some(t) = idle_timeout {
        auto_close = auto_close.idle_timeout(Some(t));
    }
    client
        .subscribe(filter)
        .close_on(auto_close)
        .await
        .map(|output| output.value)
        .map_err(|e| format!("Failed to subscribe: {}", e))
}
/// Unsubscribe from a subscription
///
/// Helper to cleanly unsubscribe and log the result
pub async fn unsubscribe(client: &Client, subscription_id: &SubscriptionId) {
    let _ = client.unsubscribe(subscription_id).await;
    log::debug!("Unsubscribed from {:?}", subscription_id);
}
/// Unsubscribe from multiple subscriptions
///
/// Helper to cleanly unsubscribe from a list of subscriptions
pub async fn unsubscribe_all(client: &Client, subscription_ids: &[SubscriptionId]) {
    for id in subscription_ids {
        unsubscribe(client, id).await;
    }
}

// ---------------------------------------------------------------------------
// spawn_subscription: dispatcher-backed subscription primitive
// ---------------------------------------------------------------------------

/// Where to run the REQ.
#[derive(Clone, Debug)]
pub enum SubTarget {
    /// Pool-auto routing (READ relays, gossip-augmented).
    Auto(Filter),
    /// Pool-auto routing with several OR'd filters in ONE REQ (NIP-01: a
    /// REQ's filter list is a union, while a single `Filter` ANDs its
    /// fields — so "replies OR quotes" needs two filters, not one filter
    /// with both `#e` and `#q`).
    AutoMulti(Vec<Filter>),
    /// Explicit per-relay filters.
    #[allow(dead_code)] // consumed as remaining notification loops migrate (plan phase 3)
    Targeted(Vec<(RelayUrl, Vec<Filter>)>),
}

/// Handle to a subscription spawned with [`spawn_subscription`].
///
/// The listener stops invoking the callback once `is_stale` turns true, but
/// the relay REQ stays open until [`SpawnedSubscription::shutdown`] (or the
/// caller's own unsubscribe) runs — stale-gating alone must not leak REQs.
pub struct SpawnedSubscription {
    client: Arc<Client>,
    sub_id: SubscriptionId,
    handle: Option<crate::stores::notification_dispatcher::DispatcherHandle>,
    /// Raw-stream fallback lifeline (dispatcher not yet up): that listener
    /// ends when this sender drops, so it must live exactly as long as the
    /// subscription — kept here and released by `shutdown`/`Drop`.
    fallback_cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// Set by `shutdown`, which has already closed everything: `Drop` then
    /// has nothing left to do — and must not spawn a second, redundant
    /// close (which also needs a Dioxus runtime).
    closed: bool,
}

impl SpawnedSubscription {
    /// Wrap an already-issued, listener-less subscription in the leak-safe
    /// guard — for REQs that warm the shared event database and are read
    /// through it (or through the dispatcher by id) rather than a callback.
    pub fn track(client: Arc<Client>, sub_id: SubscriptionId) -> Self {
        Self {
            client,
            sub_id,
            handle: None,
            fallback_cancel: None,
            closed: false,
        }
    }

    /// Close the subscription everywhere (dispatcher unlisten + relay CLOSE).
    /// Idempotent-best-effort: safe to call more than once.
    pub async fn shutdown(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.unregister().await;
        }
        let _ = self.client.unsubscribe(&self.sub_id).await;
        log::debug!("spawn_subscription: closed {:?}", self.sub_id);
        self.closed = true;
        // Release the fallback lifeline explicitly: dropping the sender ends
        // the raw-stream listener and fires its `OnEnd` hook, exactly like
        // the dispatcher path does on `unregister`.
        drop(self.fallback_cancel.take());
    }

    #[allow(dead_code)] // consumed as remaining notification loops migrate (plan phase 3)
    pub fn sub_id(&self) -> &SubscriptionId {
        &self.sub_id
    }
}

impl Drop for SpawnedSubscription {
    /// Leak-safety: a dropped guard still unregisters its dispatcher entry
    /// and closes the REQ. Callers that want the subscription to outlive a
    /// scope must keep the guard alive (or hand lifetime to the dispatcher's
    /// own liveness) — see the topics feeds for the canonical pattern.
    fn drop(&mut self) {
        if self.closed || std::thread::panicking() {
            return;
        }
        let client = self.client.clone();
        let sub_id = self.sub_id.clone();
        let handle = self.handle.take();
        crate::platform::spawn::spawn_catch_unwind("sub_drop", async move {
            if let Some(handle) = handle {
                handle.unregister().await;
            }
            let _ = client.unsubscribe(&sub_id).await;
        });
    }
}

/// Subscribe with automatic relay selection OR explicit targets, applying
/// the pool-membership fallback for targeted REQs.
///
/// A targeted subscribe hard-fails with `RelayNotFound` if ANY url is not a
/// current pool member — a relay that disconnects between the caller's
/// snapshot and the subscribe would otherwise kill the whole REQ. This
/// intersects the targets with current pool membership and retries, degrading
/// to pool-auto routing only when nothing survives. Shared by the
/// aggregation interaction streamer and [`subscribe_target_with_id`] (and
/// through it [`spawn_subscription_opts`]).
pub async fn subscribe_target(
    client: &Client,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
) -> Result<nostr_sdk::client::Output<SubscriptionId>, nostr_sdk::error::Error> {
    subscribe_target_with_id(client, target, close_opts, SubscriptionId::generate()).await
}

/// [`subscribe_target`] with a caller-chosen [`SubscriptionId`]: the id rides
/// on every REQ this issues — the first attempt, the pool-membership retry
/// and the pool-wide fallback alike — so `output.value` is always `id`. This
/// is what lets a caller register its dispatcher entry BEFORE the REQ goes
/// out (see [`spawn_subscription_opts`]).
pub async fn subscribe_target_with_id(
    client: &Client,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
    id: SubscriptionId,
) -> Result<nostr_sdk::client::Output<SubscriptionId>, nostr_sdk::error::Error> {
    match target {
        SubTarget::Auto(filter) => {
            subscribe_auto_with_id(client, vec![filter], close_opts, id).await
        }
        SubTarget::AutoMulti(filters) => {
            subscribe_auto_with_id(client, filters, close_opts, id).await
        }
        SubTarget::Targeted(targets) => {
            match targeted_subscribe(client, targets.clone(), close_opts, id.clone()).await {
                Ok(output) => Ok(output),
                Err(e) => {
                    // Targeted subscriptions hard-fail the ENTIRE call if any
                    // URL is not a pool member (`RelayNotFound`). Intersect
                    // with pool membership and retry; degrade to the global
                    // pool if nothing survives (same contract as
                    // `use_relay_subscription_to`).
                    let members: std::collections::HashSet<String> = client
                        .relays()
                        .all()
                        .await
                        .keys()
                        .map(|u| u.as_str().to_string())
                        .collect();
                    let member_urls: Vec<RelayUrl> = targets
                        .iter()
                        .map(|(u, _)| u.clone())
                        .filter(|u| members.contains(u.as_str()))
                        .collect();
                    let dropped: Vec<&str> = targets
                        .iter()
                        .map(|(u, _)| u.as_str())
                        .filter(|u| !members.contains(*u))
                        .collect();
                    if !dropped.is_empty() {
                        log::warn!(
                            "spawn_subscription: {} not in pool ({}), retrying with {}/{} member relays",
                            dropped.join(", "),
                            e,
                            member_urls.len(),
                            targets.len()
                        );
                    }
                    if member_urls.is_empty() {
                        // Degrade to pool-auto with the UNION of the targets'
                        // filters: `SubTarget::Targeted` carries per-relay
                        // filter lists, and taking only the first relay's
                        // first filter would silently drop every other
                        // filter. Per-relay scoping is lost (every filter
                        // goes to every READ relay) — logged, since all
                        // current callers pass identical per-relay filters.
                        let mut union: Vec<Filter> = Vec::new();
                        for (_, fs) in &targets {
                            for f in fs {
                                if !union.contains(f) {
                                    union.push(f.clone());
                                }
                            }
                        }
                        if union.is_empty() {
                            return Err(nostr_sdk::error::Error::other("empty filters"));
                        }
                        log::warn!(
                            "spawn_subscription: no targeted URLs in pool; broadcasting {} merged filter(s) pool-wide (per-relay scoping lost)",
                            union.len()
                        );
                        subscribe_auto_with_id(client, union, close_opts, id).await
                    } else {
                        let retry: Vec<(RelayUrl, Vec<Filter>)> = targets
                            .into_iter()
                            .filter(|(u, _)| members.contains(u.as_str()))
                            .collect();
                        targeted_subscribe(client, retry, close_opts, id).await
                    }
                }
            }
        }
    }
}

/// Pool-auto REQ with an explicit id (one REQ, OR'd filters).
async fn subscribe_auto_with_id(
    client: &Client,
    filters: Vec<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    id: SubscriptionId,
) -> Result<nostr_sdk::client::Output<SubscriptionId>, nostr_sdk::error::Error> {
    let mut req = client.subscribe(filters).with_id(id);
    if let Some(opts) = close_opts {
        req = req.close_on(opts);
    }
    req.await
}

async fn targeted_subscribe(
    client: &Client,
    targets: Vec<(RelayUrl, Vec<Filter>)>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    id: SubscriptionId,
) -> Result<nostr_sdk::client::Output<SubscriptionId>, nostr_sdk::error::Error> {
    let mut req = client.subscribe(targets).with_id(id);
    if let Some(opts) = close_opts {
        req = req.close_on(opts);
    }
    req.await
}

/// Issue a listener-less, tracked subscription (see
/// [`SpawnedSubscription::track`]): one pool-auto REQ with OR'd filters whose
/// events land in the shared SDK database (and reach any dispatcher
/// subscriber by id). The id is pre-generated; the returned guard closes the
/// REQ on `shutdown`/drop.
pub async fn subscribe_tracked(
    client: Arc<Client>,
    filters: Vec<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
) -> Result<SpawnedSubscription, String> {
    if filters.is_empty() {
        return Err("subscribe_tracked: no filters".to_string());
    }
    let sub_id = SubscriptionId::generate();
    let output = subscribe_target_with_id(
        &client,
        SubTarget::AutoMulti(filters),
        close_opts,
        sub_id.clone(),
    )
    .await
    .map_err(|e| format!("subscribe_tracked: subscribe failed: {e}"))?;
    if output.success.is_empty() {
        log::debug!(
            "subscribe_tracked: {:?} accepted by no relay ({} refused)",
            sub_id,
            output.failed.len()
        );
    }
    Ok(SpawnedSubscription::track(client, sub_id))
}

/// Callback + stale-check types: mirror the proven `use_relay_subscription`
/// shapes. Dioxus signals are thread-local (not `Send`), so callbacks that
/// write signals must go through `Arc<Mutex<Box<dyn FnMut>>>` — the same
/// contract the hook's fallback listener already uses on every platform.
pub type OnEvent = std::sync::Arc<std::sync::Mutex<Box<dyn FnMut(&nostr::event::Event)>>>;
pub type StaleCheck = std::sync::Arc<std::sync::Mutex<Box<dyn Fn() -> bool>>>;
/// Optional stream-end hook: invoked once when the listener terminates
/// (stale detected, dispatcher channel closed after a client rebuild, or
/// raw stream end). For callers whose reconnect logic must observe listener
/// death — e.g. the notifications store clears its sub-id so the next
/// effect re-arms the subscription.
pub type OnEnd = std::sync::Arc<std::sync::Mutex<Box<dyn FnMut()>>>;

/// Build an [`OnEvent`].
///
/// The `Arc<Mutex<Box<dyn FnMut…>>>` shape is not `Send`/`Sync` on purpose:
/// Dioxus signals are thread-local, and these callbacks write them. The
/// constructors carry the one allow that shape needs, so no call site has
/// to.
#[allow(clippy::arc_with_non_send_sync)]
pub fn on_event(f: impl FnMut(&nostr::event::Event) + 'static) -> OnEvent {
    std::sync::Arc::new(std::sync::Mutex::new(Box::new(f)))
}

/// Build a [`StaleCheck`]; see [`on_event`].
#[allow(clippy::arc_with_non_send_sync)]
pub fn stale_check(f: impl Fn() -> bool + 'static) -> StaleCheck {
    std::sync::Arc::new(std::sync::Mutex::new(Box::new(f)))
}

/// Build a [`SubFilter`]; see [`on_event`].
#[allow(clippy::arc_with_non_send_sync)]
pub fn sub_filter(f: impl Fn(&SubscriptionId) -> bool + 'static) -> SubFilter {
    std::sync::Arc::new(std::sync::Mutex::new(Box::new(f)))
}

/// Component-scoped [`spawn_subscription_opts`]: the listener is tied to the
/// current reactive scope (dies with the component) — the right default for
/// feeds and card subscriptions.
pub async fn spawn_subscription(
    client: Arc<Client>,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
    is_stale: StaleCheck,
    on_event: OnEvent,
) -> Result<SpawnedSubscription, String> {
    spawn_subscription_opts(client, target, close_opts, false, is_stale, on_event, None).await
}

/// App-lifetime [`spawn_subscription_opts`]: the listener survives route
/// changes (`spawn_forever`) — for subscriptions owned by stores (e.g. the
/// NIP-78 prefs live sync), not components.
pub async fn spawn_subscription_forever(
    client: Arc<Client>,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
    is_stale: StaleCheck,
    on_event: OnEvent,
) -> Result<SpawnedSubscription, String> {
    spawn_subscription_opts(client, target, close_opts, true, is_stale, on_event, None).await
}

/// [`spawn_subscription_forever`] with a stream-end hook — see [`OnEnd`].
pub async fn spawn_subscription_forever_with_end(
    client: Arc<Client>,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
    is_stale: StaleCheck,
    on_event: OnEvent,
    on_end: OnEnd,
) -> Result<SpawnedSubscription, String> {
    spawn_subscription_opts(client, target, close_opts, true, is_stale, on_event, Some(on_end))
        .await
}

/// Subscribe and fan events to `on_event` through the notification
/// dispatcher (with a raw-notifications fallback), replacing the hand-rolled
/// `spawn + notifications() + loop + sub-id match + stale-check` boilerplate.
///
/// Register-first ordering: the `SubscriptionId` is pre-generated and the
/// listener — dispatcher entry, or the raw-stream fallback while the
/// dispatcher is not yet up — is attached BEFORE the REQ goes out. The
/// previous subscribe-then-register order left a window in which relayed
/// events had no subscriber for that id yet and were dropped; a fresh id per
/// call also keeps the SDK's duplicate-REQ-id check happy across re-arms.
/// Nothing is left subscribed when the subscribe fails: the registration is
/// released again (which ends the listener and fires `on_end`).
///
/// - `is_stale`: checked before every callback; once true the listener stops
///   (the REQ itself closes on [`SpawnedSubscription::shutdown`] — typically
///   from the effect re-run that already unsubscribes old ids).
/// - `forever`: app-lifetime scope vs component scope.
/// - `on_end`: optional one-shot stream-end hook (see [`OnEnd`]).
async fn spawn_subscription_opts(
    client: Arc<Client>,
    target: SubTarget,
    close_opts: Option<SubscribeAutoCloseOptions>,
    forever: bool,
    is_stale: StaleCheck,
    on_event: OnEvent,
    on_end: Option<OnEnd>,
) -> Result<SpawnedSubscription, String> {
    fn run_end_hook(on_end: &Option<OnEnd>) {
        if let Some(hook) = on_end {
            if let Ok(mut cb) = hook.lock() {
                cb();
            }
        }
    }
    fn run_stale_check(is_stale: &StaleCheck) -> bool {
        is_stale.lock().map(|f| f()).unwrap_or(true)
    }
    fn spawn_listener(
        forever: bool,
        scoped_name: &'static str,
        forever_name: &'static str,
        listener: impl std::future::Future<Output = ()> + 'static,
    ) {
        if forever {
            crate::platform::spawn::spawn_forever_catch_unwind(forever_name, listener);
        } else {
            crate::platform::spawn::spawn_catch_unwind(scoped_name, listener);
        }
    }

    let sub_id = SubscriptionId::generate();

    if let Some((handle, mut rx)) =
        crate::stores::notification_dispatcher::DispatcherHandle::create(sub_id.clone())
    {
        let listener = async move {
            while let Some(event) = rx.recv().await {
                if run_stale_check(&is_stale) {
                    break;
                }
                if let Ok(mut cb) = on_event.lock() {
                    cb(&event);
                }
            }
            run_end_hook(&on_end);
        };
        spawn_listener(forever, "sub_dispatch", "sub_dispatch_forever", listener);
        if let Err(e) =
            subscribe_target_with_id(&client, target, close_opts, sub_id.clone()).await
        {
            handle.unregister().await;
            return Err(format!("spawn_subscription: subscribe failed: {e}"));
        }
        Ok(SpawnedSubscription {
            client,
            sub_id,
            handle: Some(handle),
            fallback_cancel: None,
            closed: false,
        })
    } else {
        // Dispatcher unavailable (pre-init): raw notifications fallback,
        // consuming BOTH event shapes (first-seen + already-DB-cached
        // Message(Event) — see notification_dispatcher for why) with the
        // same bounded dedup the dispatcher applies — without it the same
        // event fires `on_event` twice here (once per shape). The listener
        // is attached before the REQ and runs until the guard's lifeline
        // (`fallback_cancel`) drops — or a failed subscribe cancels it.
        let fallback_sub = sub_id.clone();
        // Subscribed here, before the task exists: the listener is attached
        // before the REQ goes out, not before its task's first poll.
        let mut notifications = client.notifications();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let fallback = async move {
            use futures::FutureExt;
            use futures::StreamExt;
            let mut recent = crate::stores::notification_dispatcher::RecentEvents::new();
            let cancel = cancel_rx.fuse();
            futures::pin_mut!(cancel);
            loop {
                let next = notifications.next().fuse();
                futures::pin_mut!(next);
                let notification = futures::select! {
                    n = next => n,
                    _ = cancel => break,
                };
                match notification {
                    Some(nostr_sdk::client::ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    }) => {
                        if subscription_id == fallback_sub {
                            if run_stale_check(&is_stale) {
                                break;
                            }
                            if recent.insert((subscription_id.clone(), event.id)) {
                                if let Ok(mut cb) = on_event.lock() {
                                    cb(&event);
                                }
                            }
                        }
                    }
                    Some(nostr_sdk::client::ClientNotification::Message { message, .. }) => {
                        if let nostr::message::relay::RelayMessage::Event {
                            subscription_id,
                            event,
                        } = message.as_ref()
                        {
                            if **subscription_id == fallback_sub {
                                if run_stale_check(&is_stale) {
                                    break;
                                }
                                if recent.insert(((**subscription_id).clone(), event.id)) {
                                    if let Ok(mut cb) = on_event.lock() {
                                        cb(event);
                                    }
                                }
                            }
                        }
                    }
                    Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                    None => break,
                }
            }
            run_end_hook(&on_end);
        };
        spawn_listener(forever, "sub_fallback", "sub_fallback_forever", fallback);
        if let Err(e) =
            subscribe_target_with_id(&client, target, close_opts, sub_id.clone()).await
        {
            let _ = cancel_tx.send(());
            return Err(format!("spawn_subscription: subscribe failed: {e}"));
        }
        Ok(SpawnedSubscription {
            client,
            sub_id,
            handle: None,
            fallback_cancel: Some(cancel_tx),
            closed: false,
        })
    }
}

// ---------------------------------------------------------------------------
// ReqWatcher: one REQ, watched event by event
// ---------------------------------------------------------------------------

/// How a [`ReqWatcher::wait`] ended without `on_event` answering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchEnd {
    /// `on_event` answered.
    Answered,
    /// The deadline elapsed.
    TimedOut,
    /// The periodic check asked to stop ([`ReqWatcher::wait_polling`]).
    Stopped,
    /// The client's notification stream ended (the client was shut down or
    /// dropped).
    StreamClosed,
}

/// The client's notification stream (`Client::notifications()`).
type NotificationStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = nostr_sdk::client::ClientNotification> + Send>>;

/// One REQ, open, with its listener already attached: what a
/// request/response flow holds between "subscribe" and "wait for the reply".
///
/// Opening follows the listen-first rule — the notification stream exists
/// before the REQ goes out, so a relay answering within the same tick is not
/// missed — and goes through [`subscribe_target_with_id`], so a targeted REQ
/// gets the pool-membership fallback. Closing is leak-safe: a watcher dropped
/// without [`ReqWatcher::close`] still closes its REQ.
///
/// Both event shapes are consumed and deduplicated (the same bounded dedup
/// the dispatcher applies). The client emits `Event` only the first time it
/// sees an event, and never for an event this client sent itself; everything
/// else — a reply another listener's REQ already persisted, the echo of our
/// own request — arrives only as a raw `Message(Event)`. A loop that reads
/// one shape misses replies.
pub struct ReqWatcher {
    guard: SpawnedSubscription,
    notifications: NotificationStream,
    sub_id: SubscriptionId,
    recent: crate::stores::notification_dispatcher::RecentEvents,
}

impl ReqWatcher {
    /// Open the REQ. Nothing is left open when the subscribe fails.
    pub async fn open(
        client: impl Into<Arc<Client>>,
        target: SubTarget,
        close_opts: Option<SubscribeAutoCloseOptions>,
        context: &str,
    ) -> Result<Self, String> {
        // Listen first: anything a relay sends before this stream exists is
        // dropped by the SDK's broadcast channel, and a fast relay can
        // answer within the same tick as the subscribe.
        let client: Arc<Client> = client.into();
        let notifications = client.notifications();
        let sub_id = SubscriptionId::generate();
        subscribe_target_with_id(&client, target, close_opts, sub_id.clone())
            .await
            .map_err(|e| format!("{context}: subscribe failed: {e}"))?;
        Ok(Self {
            guard: SpawnedSubscription::track(client, sub_id.clone()),
            notifications,
            sub_id,
            recent: crate::stores::notification_dispatcher::RecentEvents::new(),
        })
    }

    /// Hand every event of the REQ to `on_event` until it answers, the
    /// `deadline` passes, or the stream ends.
    ///
    /// `on_event` returns `Some` for the event that ends the watch; anything
    /// else is dropped and the watch continues.
    pub async fn wait<T, F, Fut>(
        &mut self,
        deadline: Duration,
        on_event: F,
    ) -> (Option<T>, WatchEnd)
    where
        F: FnMut(nostr::event::Event) -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
    {
        self.wait_inner::<T, F, Fut, fn() -> bool>(deadline, None, on_event)
            .await
    }

    /// [`ReqWatcher::wait`], and `stop` is checked every `every` in between
    /// events — for a wait someone else can call off (a payment request the
    /// user cancels) while no event may ever arrive.
    // The one caller today is the Cashu payment listener, which the Play
    // Store build leaves out; the primitive is not Cashu-specific.
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub async fn wait_polling<T, F, Fut, P>(
        &mut self,
        deadline: Duration,
        every: Duration,
        stop: P,
        on_event: F,
    ) -> (Option<T>, WatchEnd)
    where
        F: FnMut(nostr::event::Event) -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
        P: FnMut() -> bool,
    {
        self.wait_inner(deadline, Some((every, stop)), on_event).await
    }

    async fn wait_inner<T, F, Fut, P>(
        &mut self,
        deadline: Duration,
        mut poll: Option<(Duration, P)>,
        mut on_event: F,
    ) -> (Option<T>, WatchEnd)
    where
        F: FnMut(nostr::event::Event) -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
        P: FnMut() -> bool,
    {
        use futures::StreamExt;
        use nostr_sdk::client::ClientNotification;

        let deadline_fut = crate::platform::timer::sleep(deadline);
        tokio::pin!(deadline_fut);
        // Without a poll the tick branch is disabled by its precondition;
        // the future still has to exist, so give it the deadline's length.
        let tick_every = poll.as_ref().map_or(deadline, |(every, _)| *every);
        let tick = crate::platform::timer::sleep(tick_every);
        tokio::pin!(tick);

        loop {
            let next = self.notifications.next();
            futures::pin_mut!(next);
            tokio::select! {
                _ = &mut deadline_fut => return (None, WatchEnd::TimedOut),
                _ = &mut tick, if poll.is_some() => {
                    let (every, stop) = poll
                        .as_mut()
                        .expect("the tick branch runs only with a poll");
                    if stop() {
                        return (None, WatchEnd::Stopped);
                    }
                    tick.as_mut().set(crate::platform::timer::sleep(*every));
                }
                notification = next => {
                    if matches!(notification, None | Some(ClientNotification::Shutdown)) {
                        return (None, WatchEnd::StreamClosed);
                    }
                    let Some(event) = self.event_of(notification) else {
                        continue;
                    };
                    if let Some(answer) = on_event(event).await {
                        return (Some(answer), WatchEnd::Answered);
                    }
                }
            }
        }
    }

    /// The event a notification carries for this REQ, the first time it is
    /// seen. Stream ends are handled by the caller.
    fn event_of(
        &mut self,
        notification: Option<nostr_sdk::client::ClientNotification>,
    ) -> Option<nostr::event::Event> {
        use nostr::message::relay::RelayMessage;
        use nostr_sdk::client::ClientNotification;
        let event = match notification? {
            ClientNotification::Event {
                subscription_id,
                event,
                ..
            } if subscription_id == self.sub_id => *event,
            ClientNotification::Message { message, .. } => match message.as_ref() {
                RelayMessage::Event {
                    subscription_id,
                    event,
                } if **subscription_id == self.sub_id => (**event).clone(),
                _ => return None,
            },
            _ => return None,
        };
        self.recent
            .insert((self.sub_id.clone(), event.id))
            .then_some(event)
    }

    /// Close the REQ and release its listener.
    pub async fn close(self) {
        self.guard.shutdown().await;
    }
}

/// Which subscription ids a [`spawn_stream_listener`] listener delivers.
pub type SubFilter = std::sync::Arc<std::sync::Mutex<Box<dyn Fn(&SubscriptionId) -> bool>>>;

/// A long-lived listener on the client's notification stream that hands
/// `on_event` every event arriving under a subscription id `accepts`.
///
/// For a caller that owns a *set* of REQs with one shared handler — the home
/// feed's author batches — and keeps its own lifecycle for them, which
/// [`spawn_subscription`] (one guard per REQ) does not fit. It replaces the
/// hand-rolled `spawn + notifications() + loop + sub-id match + stale-check`
/// boilerplate: both event shapes are consumed and deduplicated, the stale
/// check runs before every callback, and the listener ends when the stream
/// does. Component-scoped, like [`spawn_subscription`].
pub fn spawn_stream_listener(
    client: Arc<Client>,
    is_stale: StaleCheck,
    accepts: SubFilter,
    on_event: OnEvent,
) {
    use futures::StreamExt;
    use nostr::message::relay::RelayMessage;
    use nostr_sdk::client::ClientNotification;

    // Listen before returning. `Client::notifications` subscribes at the
    // moment it is called, so doing it here — not inside the task, which
    // only runs on its first poll — means nothing that arrives after this
    // call is dropped for want of a listener.
    let mut notifications = client.notifications();
    crate::platform::spawn::spawn_catch_unwind("sub_stream", async move {
        let mut recent = crate::stores::notification_dispatcher::RecentEvents::new();
        // Stream end (client shut down / dropped) ends the listener.
        while let Some(notification) = notifications.next().await {
            if is_stale.lock().map(|stale| stale()).unwrap_or(true) {
                break;
            }
            let (sub_id, event) = match notification {
                ClientNotification::Event {
                    subscription_id,
                    event,
                    ..
                } => (subscription_id, *event),
                ClientNotification::Message { message, .. } => match message.as_ref() {
                    RelayMessage::Event {
                        subscription_id,
                        event,
                    } => ((**subscription_id).clone(), (**event).clone()),
                    _ => continue,
                },
                ClientNotification::Shutdown => break,
            };
            if !accepts.lock().map(|accept| accept(&sub_id)).unwrap_or(false) {
                continue;
            }
            if !recent.insert((sub_id, event.id)) {
                continue;
            }
            if let Ok(mut callback) = on_event.lock() {
                callback(&event);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Filter diffing (skip-when-unchanged)
// ---------------------------------------------------------------------------

/// Outcome of diffing a desired per-relay filter map against the last
/// applied one.
#[allow(dead_code)] // consumed as re-targeting lands in use_relay_subscription (plan phase 3)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubscriptionDiff {
    /// Desired == last applied: skip every relay round-trip. This is the
    /// common case for Dioxus effect re-runs that recompute the same map.
    Unchanged,
    /// The relay set or any relay's filters changed. The SDK (0.45) rejects
    /// duplicate REQ ids per relay and its `unsubscribe` closes on every
    /// relay, so applying this diff means unsubscribe + resubscribe — but
    /// only when something actually changed.
    Changed {
        added_or_changed: Vec<(RelayUrl, Vec<Filter>)>,
        removed: Vec<RelayUrl>,
    },
}

/// Skip-when-unchanged tracker for one subscription's per-relay filter map.
///
/// The per-relay granularity a client gets from owning its transport is not
/// exposed by nostr-sdk 0.45 (duplicate sub ids per relay error; unsubscribe
/// is all-relays), so the diff here is used to SKIP the churn, not to send
/// per-relay deltas.
#[allow(dead_code)] // consumed as re-targeting lands in use_relay_subscription (plan phase 3)
#[derive(Debug, Default)]
pub struct FilterDiffTracker {
    last: Option<std::collections::HashMap<String, Vec<Filter>>>,
}

impl FilterDiffTracker {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { last: None }
    }

    /// Diff `desired` against the last applied map without recording it.
    #[allow(dead_code)]
    pub fn diff(
        &self,
        desired: &std::collections::HashMap<RelayUrl, Vec<Filter>>,
    ) -> SubscriptionDiff {
        let empty = std::collections::HashMap::new();
        let last = self.last.as_ref().unwrap_or(&empty);

        let mut added_or_changed = Vec::new();
        let mut removed = Vec::new();

        for (url, filters) in desired {
            match last.get(url.as_str()) {
                Some(prev) if prev == filters => {}
                _ => added_or_changed.push((url.clone(), filters.clone())),
            }
        }
        for url in last.keys() {
            if !desired.keys().any(|u| u.as_str() == url) {
                if let Ok(relay_url) = RelayUrl::parse(url) {
                    removed.push(relay_url);
                }
            }
        }

        if added_or_changed.is_empty() && removed.is_empty() {
            SubscriptionDiff::Unchanged
        } else {
            SubscriptionDiff::Changed {
                added_or_changed,
                removed,
            }
        }
    }

    /// Record `desired` as the newly applied map (call after subscribing).
    #[allow(dead_code)]
    pub fn applied(&mut self, desired: &std::collections::HashMap<RelayUrl, Vec<Filter>>) {
        self.last = Some(
            desired
                .iter()
                .map(|(u, f)| (u.as_str().to_string(), f.clone()))
                .collect(),
        );
    }

    /// Forget the last applied map (e.g. after an explicit unsubscribe).
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> RelayUrl {
        RelayUrl::parse(s).unwrap()
    }

    fn map(entries: &[(&str, Vec<Filter>)]) -> std::collections::HashMap<RelayUrl, Vec<Filter>> {
        entries
            .iter()
            .map(|(u, f)| (url(u), f.clone()))
            .collect()
    }

    #[test]
    fn diff_first_apply_is_changed() {
        let t = FilterDiffTracker::new();
        let desired = map(&[("wss://a.relay", vec![Filter::new().limit(5)])]);
        match t.diff(&desired) {
            SubscriptionDiff::Changed { added_or_changed, removed } => {
                assert_eq!(added_or_changed.len(), 1);
                assert!(removed.is_empty());
            }
            SubscriptionDiff::Unchanged => panic!("first apply must be Changed"),
        }
    }

    #[test]
    fn diff_identical_map_is_unchanged() {
        let mut t = FilterDiffTracker::new();
        let desired = map(&[
            ("wss://a.relay", vec![Filter::new().limit(5)]),
            ("wss://b.relay", vec![Filter::new().limit(10)]),
        ]);
        t.applied(&desired);
        // A fresh but equal map (different allocation, same content).
        let again = map(&[
            ("wss://a.relay", vec![Filter::new().limit(5)]),
            ("wss://b.relay", vec![Filter::new().limit(10)]),
        ]);
        assert_eq!(t.diff(&again), SubscriptionDiff::Unchanged);
    }

    #[test]
    fn diff_detects_filter_changes_and_removals() {
        let mut t = FilterDiffTracker::new();
        t.applied(&map(&[
            ("wss://a.relay", vec![Filter::new().limit(5)]),
            ("wss://b.relay", vec![Filter::new().limit(10)]),
        ]));
        match t.diff(&map(&[
            ("wss://a.relay", vec![Filter::new().limit(20)]), // changed
            ("wss://c.relay", vec![Filter::new().limit(1)]),  // added
        ])) {
            SubscriptionDiff::Changed { added_or_changed, removed } => {
                assert_eq!(added_or_changed.len(), 2, "changed + added");
                assert_eq!(removed, vec![url("wss://b.relay")]);
            }
            SubscriptionDiff::Unchanged => panic!("must be Changed"),
        }
    }

    #[test]
    fn clear_forces_next_diff_changed() {
        let mut t = FilterDiffTracker::new();
        let desired = map(&[("wss://a.relay", vec![Filter::new().limit(5)])]);
        t.applied(&desired);
        t.clear();
        assert!(matches!(t.diff(&desired), SubscriptionDiff::Changed { .. }));
    }

    // ---- Register-before-subscribe ordering (R8) ----

    #[test]
    fn pre_generated_subscription_ids_are_unique() {
        // A fresh id per subscribe is what lets the dispatcher entry be
        // registered ahead of the REQ without tripping the SDK's
        // duplicate-REQ-id check across re-arms.
        let a = SubscriptionId::generate();
        let b = SubscriptionId::generate();
        assert_ne!(a, b);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn subscribe_tracked_rejects_empty_filters_without_a_req() {
        let client = Arc::new(Client::default());
        let err = subscribe_tracked(client, Vec::new(), None)
            .await
            .err()
            .expect("empty filters must be rejected");
        assert!(err.contains("no filters"), "{err}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn subscribe_target_with_id_puts_the_pre_generated_id_on_the_wire() {
        let relay = nostr_sdk::local_relay::MockRelay::run().await.unwrap();
        let client = Client::default();
        client.add_relay(relay.url().await).await.unwrap();
        client.connect().await;

        let id = SubscriptionId::new("pre-generated-id");
        // OR'd filters in one REQ (NIP-01): a `SubTarget::AutoMulti` REQ
        // must carry both filters under the caller's id.
        let filters = vec![
            Filter::new().kind(nostr::event::Kind::TextNote).limit(1),
            Filter::new().kind(nostr::event::Kind::Reaction).limit(1),
        ];
        let output = subscribe_target_with_id(
            &client,
            SubTarget::AutoMulti(filters),
            None,
            id.clone(),
        )
        .await
        .unwrap();

        assert_eq!(output.value, id, "the caller's id is honoured, not replaced");
        assert!(output.failed.is_empty(), "{:?}", output.failed);
        assert!(
            client.subscriptions().await.contains_key(&id),
            "REQ registered under the pre-generated id"
        );
        let _ = client.unsubscribe(&id).await;
        assert!(
            !client.subscriptions().await.contains_key(&id),
            "long-lived REQ closes on unsubscribe"
        );
    }
}

/// Against the SDK's local relay: these primitives guard the request/reply
/// flows that move money (Mostro orders, Cashu payments). Native-only —
/// `local-relay` is native, and the host `cargo test` default compiles the
/// `web` feature, whose timers are wasm imports.
#[cfg(all(test, not(feature = "web")))]
mod local_relay_tests {
    use super::*;
    use dioxus::prelude::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr_sdk::local_relay::LocalRelay;
    use nostr_sdk::prelude::Keys;
    use nostr_sdk::relay::Relay;

    const KIND: Kind = Kind::TextNote;

    /// A relay, a client watching it, and a second client whose publishes
    /// arrive at the watcher as events it has never seen.
    struct Rig {
        _relay: LocalRelay,
        url: RelayUrl,
        watcher: Client,
        sender: Client,
        keys: Keys,
    }

    impl Rig {
        async fn new() -> Self {
            let relay = LocalRelay::builder().build();
            relay.run().await.unwrap();
            let url = relay.url().await;
            let watcher = Client::default();
            watcher.add_relay(url.clone()).and_connect().await.unwrap();
            let sender = Client::default();
            sender.add_relay(url.clone()).and_connect().await.unwrap();
            Self {
                _relay: relay,
                url,
                watcher,
                sender,
                keys: Keys::generate(),
            }
        }

        fn filter(&self) -> Filter {
            Filter::new().kind(KIND).author(self.keys.public_key()).limit(0)
        }

        /// `who` publishes `content`; the relay hands it to every open REQ.
        async fn publish(&self, who: &Client, content: &str) {
            let event = EventBuilder::new(KIND, content).finalize(&self.keys).unwrap();
            who.send_event(&event).await.unwrap();
        }

        async fn relay_handle(&self) -> Relay {
            self.watcher.relays().await.get(&self.url).cloned().unwrap()
        }
    }

    async fn open(rig: &Rig) -> Result<ReqWatcher, String> {
        ReqWatcher::open(
            rig.watcher.clone(),
            SubTarget::Auto(rig.filter()),
            None,
            "test",
        )
        .await
    }

    async fn subscriptions(relay: &Relay) -> usize {
        relay.subscriptions().await.len()
    }

    /// Whether the relay's live REQ count reaches `n` within ~5s.
    async fn settles_at(relay: &Relay, n: usize) -> bool {
        for _ in 0..250 {
            if subscriptions(relay).await == n {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        subscriptions(relay).await == n
    }

    #[tokio::test]
    async fn wait_answers_with_the_first_event_that_passes_the_predicate() {
        let rig = Rig::new().await;
        let mut watcher = open(&rig).await.unwrap();
        let (_, ()) = tokio::join!(
            async {
                let (answer, end) = watcher
                    .wait(Duration::from_secs(5), |event: nostr::event::Event| async move {
                        (event.content == "reply").then_some(event.content)
                    })
                    .await;
                assert_eq!(answer.as_deref(), Some("reply"));
                assert_eq!(end, WatchEnd::Answered);
                watcher.close().await;
            },
            async {
                // Sent after the REQ is open and the watch is listening.
                tokio::time::sleep(Duration::from_millis(150)).await;
                rig.publish(&rig.sender, "not it").await;
                rig.publish(&rig.sender, "reply").await;
            }
        );
    }

    /// An event the watching client published itself never produces an
    /// `Event` notification — the SDK leaves those out — so it reaches the
    /// REQ only as the raw `Message(Event)` echo. A loop that reads one
    /// shape, which is what these call sites used to hand-roll, never sees
    /// it.
    #[tokio::test]
    async fn watch_sees_an_event_the_watching_client_published_itself() {
        let rig = Rig::new().await;
        let mut watcher = open(&rig).await.unwrap();
        let (_, ()) = tokio::join!(
            async {
                let (answer, end) = watcher
                    .wait(Duration::from_secs(5), |event: nostr::event::Event| async move {
                        Some(event.content)
                    })
                    .await;
                assert_eq!(answer.as_deref(), Some("own echo"));
                assert_eq!(end, WatchEnd::Answered);
                watcher.close().await;
            },
            async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                rig.publish(&rig.watcher, "own echo").await;
            }
        );
    }

    #[tokio::test]
    async fn wait_ends_at_the_deadline_when_nothing_answers() {
        let rig = Rig::new().await;
        let mut watcher = open(&rig).await.unwrap();
        let started = std::time::Instant::now();
        let (answer, end) = watcher
            .wait(Duration::from_millis(300), |_event: nostr::event::Event| async {
                None::<()>
            })
            .await;
        assert_eq!((answer, end), (None, WatchEnd::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "must return at the deadline"
        );
        watcher.close().await;
    }

    /// The cancellation path: nothing arrives, and the periodic check is
    /// what ends the wait.
    #[tokio::test]
    async fn wait_polling_stops_when_asked_even_with_no_events() {
        let rig = Rig::new().await;
        let mut watcher = open(&rig).await.unwrap();
        let mut checks = 0u32;
        let (answer, end) = watcher
            .wait_polling(
                Duration::from_secs(30),
                Duration::from_millis(50),
                || {
                    checks += 1;
                    checks >= 3
                },
                |_event: nostr::event::Event| async { None::<()> },
            )
            .await;
        assert_eq!((answer, end), (None, WatchEnd::Stopped));
        assert_eq!(checks, 3);
        watcher.close().await;
    }

    #[tokio::test]
    async fn close_closes_the_req_and_a_dropped_watcher_closes_it_too() {
        let rig = Rig::new().await;
        let relay = rig.relay_handle().await;

        let watcher = open(&rig).await.unwrap();
        assert!(settles_at(&relay, 1).await, "the REQ reached the relay");
        watcher.close().await;
        assert!(settles_at(&relay, 0).await, "close() closed the REQ");

        // Dropped without `close`: the guard's own Drop closes the REQ, on a
        // task it spawns — which needs a Dioxus runtime and a turn of its
        // loop, as it always has in the app.
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        let mut vdom = vdom;
        let watcher = open(&rig).await.unwrap();
        assert!(settles_at(&relay, 1).await);
        // In the app a guard drops inside a scope or one of its tasks; the
        // runtime needs that context to spawn the close.
        runtime.in_scope(ScopeId::ROOT, || drop(watcher));
        for _ in 0..150 {
            vdom.process_events();
            if subscriptions(&relay).await == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            subscriptions(&relay).await,
            0,
            "a watcher dropped without close must not leak its REQ"
        );
    }

    /// Turn the Dioxus loop until `done` holds, for up to ~5s.
    async fn drive_until(vdom: &mut VirtualDom, mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..250 {
            vdom.process_events();
            if done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        vdom.process_events();
        done()
    }

    /// Two REQs with the same filter: the listener accepts one of them, and
    /// the relay delivers every matching event under both. Each event must
    /// reach the callback exactly once — through the accepted REQ, in either
    /// notification shape.
    #[tokio::test]
    async fn the_stream_listener_delivers_each_event_of_the_accepted_req_once() {
        let rig = Rig::new().await;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        let mut vdom = vdom;

        let wanted = subscribe_target(&rig.watcher, SubTarget::Auto(rig.filter()), None)
            .await
            .unwrap()
            .value;
        let _ignored = subscribe_target(&rig.watcher, SubTarget::Auto(rig.filter()), None)
            .await
            .unwrap()
            .value;

        let delivered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = delivered.clone();
        runtime.in_scope(ScopeId::ROOT, || {
            spawn_stream_listener(
                std::sync::Arc::new(rig.watcher.clone()),
                stale_check(|| false),
                sub_filter(move |sub_id| *sub_id == wanted),
                on_event(move |event| {
                    sink.lock().unwrap().push(event.content.clone());
                }),
            );
        });

        // Rendezvous on a probe before testing anything: an event from the
        // other client reaching the listener proves the whole path — its
        // REQs, the relay's live delivery to them, the listener — is up.
        //
        // The relay registers a REQ only once it has answered it, and these
        // REQs take no backlog (`limit(0)`: live events only). An event the
        // session happens to broadcast in that window is dropped live and
        // nothing returns it — a race of publishing concurrently with a
        // REQ's registration, not of this listener. So: let the REQs settle
        // first, and retry the probe a few times rather than let that window
        // decide the outcome.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut probe_live = false;
        for attempt in 0..3 {
            rig.publish(&rig.sender, &format!("probe {attempt}")).await;
            if drive_until(&mut vdom, || delivered.lock().unwrap().len() == 1).await {
                probe_live = true;
                break;
            }
        }
        assert!(
            probe_live,
            "three probes in a row never arrived: the path under test is not live"
        );
        delivered.lock().unwrap().clear();

        // "from another client" arrives as a first-seen event; "own echo"
        // only as the raw message (the SDK leaves a client's own events out
        // of `Event` notifications).
        rig.publish(&rig.sender, "from another client").await;
        rig.publish(&rig.watcher, "own echo").await;
        assert!(drive_until(&mut vdom, || delivered.lock().unwrap().len() >= 2).await);
        // A later delivery of either must not add a third.
        for _ in 0..5 {
            vdom.process_events();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            *delivered.lock().unwrap(),
            vec!["from another client".to_string(), "own echo".to_string()],
            "each event once, in arrival order, whatever shape it arrived in"
        );
    }

    #[tokio::test]
    async fn a_stale_stream_listener_delivers_nothing() {
        let rig = Rig::new().await;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        let mut vdom = vdom;
        let _sub = subscribe_target(&rig.watcher, SubTarget::Auto(rig.filter()), None)
            .await
            .unwrap();
        let delivered = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let sink = delivered.clone();
        let started = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let checks = started.clone();
        runtime.in_scope(ScopeId::ROOT, || {
            spawn_stream_listener(
                std::sync::Arc::new(rig.watcher.clone()),
                stale_check(move || {
                    *checks.lock().unwrap() += 1;
                    true
                }),
                sub_filter(|_| true),
                on_event(move |_| *sink.lock().unwrap() += 1),
            );
        });
        // The listener must actually have run and judged itself stale —
        // not merely never have been polled. (Settle first, as above: the
        // event has to reach the REQ for the listener to see it at all.)
        tokio::time::sleep(Duration::from_millis(150)).await;
        rig.publish(&rig.sender, "ignored").await;
        assert!(
            drive_until(&mut vdom, || *started.lock().unwrap() >= 1).await,
            "the listener never ran"
        );
        for _ in 0..10 {
            vdom.process_events();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(*delivered.lock().unwrap(), 0);
    }
}
