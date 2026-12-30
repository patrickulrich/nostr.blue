use nostr_sdk::prelude::*;
use nostr_sdk::client::{Client};
use nostr_sdk::prelude::{SubscriptionId};
use nostr::message::relay::RelayMessage;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type EventSender = tokio::sync::mpsc::UnboundedSender<Arc<nostr::event::Event>>;
/// `(callback_id, client_generation, sender)`
type SubscriberList = Vec<(u64, u64, EventSender)>;

/// Per-subscription multiplexed frame delivered to short-lived collectors
/// (`fetch_events_quorum_multi`, `fetch_newest_with_quorum`,
/// `fetch_events_from_indexers`, `ReqWatcher`) through the single global
/// `NotificationDispatcher` stream instead of cloning `client.notifications()`.
#[derive(Clone, Debug)]
pub enum SubFrame {
    Event(Arc<nostr::event::Event>),
    Eose(RelayUrl),
    Closed { relay_url: RelayUrl, message: String },
    Shutdown,
}

type FrameSender = tokio::sync::mpsc::UnboundedSender<SubFrame>;
type FrameSubscriberList = Vec<(u64, u64, FrameSender)>;

/// Native-listener batching machinery (unused on wasm where the listener
/// runs on the Dioxus runtime without the ndb caches).
#[cfg(not(target_arch = "wasm32"))]
mod native_batching {
    use std::time::Duration;

    /// Flush the native listener's cache batch once it holds this many events.
    pub const BATCH_SIZE: usize = 50;
    /// …or once this much time has passed since the last flush, whichever
    /// comes first (keeps latency bounded during slow trickles).
    pub const BATCH_WINDOW: Duration = Duration::from_millis(100);

    /// Outcome of one notification-stream receive, for the select! loop.
    pub enum ControlFlow {
        Event(
            nostr::message::SubscriptionId,
            nostr::types::url::RelayUrl,
            Box<nostr::event::Event>,
        ),
        Shutdown,
        Closed,
        Continue,
    }

    /// Flush the pending ndb-cache batch: one lock acquisition per cache, one
    /// queue extend — instead of one per event.
    pub fn flush_batch(batch: &mut Vec<nostr::event::Event>) {
        if batch.is_empty() {
            return;
        }
        #[cfg(feature = "native")]
        {
            crate::stores::ndb::cache_events_batch(batch);
            crate::stores::ndb::unknown_ids::queue_events_batch(std::mem::take(batch));
        }
        #[cfg(not(feature = "native"))]
        batch.clear();
    }
}

#[cfg(not(target_arch = "wasm32"))]
use native_batching::flush_batch;
#[cfg(not(target_arch = "wasm32"))]
use native_batching::ControlFlow;
#[cfg(not(target_arch = "wasm32"))]
use native_batching::{BATCH_SIZE, BATCH_WINDOW};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[allow(clippy::type_complexity)]
struct DispatcherInner {
    next_id: u64,
    subscribers: HashMap<SubscriptionId, SubscriberList>,
    frame_subscribers: HashMap<SubscriptionId, FrameSubscriberList>,
    /// Stable identity pointer into the active `Client`'s underlying shared
    /// `InnerClient` allocation (paired with a `Weak` so ABA reuse is impossible).
    active_client_ptr: usize,
    active_client: Option<std::sync::Weak<Client>>,
    active_generation: u64,
}

/// Stable identity pointer for the underlying `InnerClient` shared by all clones
/// of a `nostr_sdk::Client`.
///
/// `Client` is a thin `Arc<InnerClient>` handle, so `(client as *const Client)`
/// compares stack/reference addresses and fails whenever a caller passes a cloned
/// `Client` (e.g. `client.clone()` into a background task). `client.database()`
/// returns `&Arc<dyn NostrDatabase>` stored by value inside `InnerClient`'s pool
/// state, yielding the exact same address for every clone of the same `Client`
/// while remaining distinct for every separately built `Client`.
#[inline]
fn client_identity_ptr(client: &Client) -> usize {
    std::ptr::from_ref(client.database()) as usize
}

/// Forward a non-Event control frame (`Eose` or `Closed`) to any registered
/// `frame_subscribers` for `sub_id` without event deduplication.
fn dispatch_control_frame(
    inner: &Mutex<DispatcherInner>,
    sub_id: &SubscriptionId,
    frame: SubFrame,
) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(senders) = guard.frame_subscribers.get_mut(sub_id) {
        senders.retain(|(_, _, tx)| tx.send(frame.clone()).is_ok());
        if senders.is_empty() {
            guard.frame_subscribers.remove(sub_id);
        }
    }
}

/// Forward a deduplicated event to both `subscribers` and `frame_subscribers`.
fn dispatch_event(
    inner: &Mutex<DispatcherInner>,
    sub_id: &SubscriptionId,
    event: Arc<nostr::event::Event>,
) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(senders) = guard.subscribers.get_mut(sub_id) {
        senders.retain(|(_, _, tx)| tx.send(event.clone()).is_ok());
        if senders.is_empty() {
            guard.subscribers.remove(sub_id);
        }
    }
    if let Some(senders) = guard.frame_subscribers.get_mut(sub_id) {
        let frame = SubFrame::Event(event);
        senders.retain(|(_, _, tx)| tx.send(frame.clone()).is_ok());
        if senders.is_empty() {
            guard.frame_subscribers.remove(sub_id);
        }
    }
}

/// Bounded per-(subscription, event) dedup for dispatcher fan-out.
///
/// Events surface through BOTH `ClientNotification::Event` (first-seen only)
/// and raw `Message(Event)` relay responses — the latter being the ONLY shape
/// for events already persisted to the local DB (replayed REQ results after a
/// reconnect, refresh fetches). Consuming both sources means the same event
/// can reach the dispatcher more than once (once per relay for the raw
/// shape); this set collapses those duplicates so subscribers keep seeing
/// each event exactly once per subscription. Bounded FIFO eviction keeps the
/// memory flat during backfill floods.
///
/// Shared with `subscription_manager`'s pre-init fallback listener so the
/// boot-window path applies the same dedup as the dispatcher.
pub(crate) struct RecentEvents {
    seen: std::collections::HashSet<(SubscriptionId, nostr::event::EventId)>,
    order: std::collections::VecDeque<(SubscriptionId, nostr::event::EventId)>,
}

impl RecentEvents {
    const CAP: usize = 8192;

    pub(crate) fn new() -> Self {
        Self {
            seen: std::collections::HashSet::with_capacity(Self::CAP),
            order: std::collections::VecDeque::with_capacity(Self::CAP),
        }
    }

    /// Returns `true` when the key is new (forward), `false` on duplicate.
    pub(crate) fn insert(&mut self, key: (SubscriptionId, nostr::event::EventId)) -> bool {
        if self.seen.insert(key.clone()) {
            self.order.push_back(key);
            if self.order.len() > Self::CAP
                && let Some(evicted) = self.order.pop_front() {
                    self.seen.remove(&evicted);
                }
            true
        } else {
            false
        }
    }
}

static DISPATCHER: std::sync::OnceLock<NotificationDispatcher> = std::sync::OnceLock::new();

pub struct NotificationDispatcher {
    inner: Arc<Mutex<DispatcherInner>>,
}

impl NotificationDispatcher {
    /// `client` is accepted for signature compatibility and not retained:
    /// the client is rebuilt on login/logout, and a retained one would be a
    /// shut-down client by the time any handle used it.
    pub fn init(_client: Arc<Client>) {
        let dispatcher = NotificationDispatcher {
            inner: Arc::new(Mutex::new(DispatcherInner {
                next_id: 0,
                subscribers: HashMap::new(),
                frame_subscribers: HashMap::new(),
                active_client_ptr: 0,
                active_client: None,
                active_generation: 0,
            })),
        };
        let _ = DISPATCHER.set(dispatcher);
    }

    pub fn instance() -> Option<&'static NotificationDispatcher> {
        DISPATCHER.get()
    }

    /// Register a short-lived frame subscriber (receiving `Event`, `Eose`,
    /// `Closed`, `Shutdown`) ONLY when `client` matches the active global
    /// `Client` currently pumped by the dispatcher. Standalone/test clients
    /// receive `None` and fall back seamlessly to `client.notifications()`.
    pub fn subscribe_frames(
        &self,
        client: &Client,
        sub_id: SubscriptionId,
    ) -> Option<(
        FrameSubscriptionGuard,
        tokio::sync::mpsc::UnboundedReceiver<SubFrame>,
    )> {
        let ptr = client_identity_ptr(client);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches_active = inner.active_client_ptr == ptr
            && inner
                .active_client
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .is_some();
        if !matches_active {
            return None;
        }
        let client_gen = inner.active_generation;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let id = inner.next_id;
        inner.next_id += 1;
        inner
            .frame_subscribers
            .entry(sub_id.clone())
            .or_default()
            .push((id, client_gen, tx));
        Some((
            FrameSubscriptionGuard {
                sub_id,
                callback_id: id,
            },
            rx,
        ))
    }

    fn unsubscribe_frames(&self, sub_id: &SubscriptionId, callback_id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(senders) = inner.frame_subscribers.get_mut(sub_id) {
            senders.retain(|(id, _, _)| *id != callback_id);
            if senders.is_empty() {
                inner.frame_subscribers.remove(sub_id);
            }
        }
    }

    pub fn subscribe(
        &self,
        sub_id: SubscriptionId,
    ) -> (u64, tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Always stamp the current global client generation so a subscription
        // registered right after a client rebuild is never tagged with the old
        // dispatcher generation before `start_listener` swaps clients.
        let client_gen = crate::stores::nostr_client::client_generation();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.subscribers.entry(sub_id).or_default().push((id, client_gen, tx));
        (id, rx)
    }

    pub fn unsubscribe(&self, sub_id: &SubscriptionId, callback_id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(senders) = inner.subscribers.get_mut(sub_id) {
            senders.retain(|(id, _, _)| *id != callback_id);
            if senders.is_empty() {
                inner.subscribers.remove(sub_id);
            }
        }
    }

    pub fn start_listener(&self) {
        let inner = self.inner.clone();

        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("notification dispatcher runtime");

                rt.block_on(async move {
                    // Outer re-read loop: the client is rebuilt on login/logout.
                    // When the old client shuts down its notification stream
                    // ends; re-read `get_client()` and continue with the new
                    // client instead of exiting.
                    loop {
                        // Read `(generation, client)` atomically under one lock so
                        // a concurrent rebuild cannot tag an old client with the
                        // new generation or vice versa.
                        let (generation, maybe_client) =
                            crate::stores::nostr_client::get_client_with_generation();
                        let Some(client) = maybe_client else {
                            crate::platform::timer::sleep_ms(1000).await;
                            continue;
                        };
                        let mut notifications =
                            crate::stores::nostr_client::take_initial_notification_stream(
                                generation,
                                &client,
                            )
                            .unwrap_or_else(|| client.notifications());
                        {
                            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                            guard.active_client_ptr = client_identity_ptr(&client);
                            guard.active_client = Some(Arc::downgrade(&client));
                            guard.active_generation = generation;
                        }
                        // Backfill floods (reconnects, negentropy syncs) deliver
                        // hundreds of events per second. Per-event work here
                        // (INFO logging + mutex lock/unlock per cache insert)
                        // saturates the tao stdout pipe and starves main-thread
                        // lock readers, freezing UI interactions while scrolls
                        // (pure chromium) keep working. Buffer and flush in
                        // batches instead.
                        let mut batch: Vec<nostr::event::Event> = Vec::with_capacity(BATCH_SIZE);
                        let mut batch_deadline =
                            tokio::time::Instant::now() + BATCH_WINDOW;
                        let mut events_seen: u64 = 0;
                        let mut log_window_start = tokio::time::Instant::now();
                        let mut recent = RecentEvents::new();
                        loop {
                            let recv = async {
                                match notifications.next().await {
                                    Some(ClientNotification::Event {
                                        relay_url,
                                        subscription_id,
                                        event,
                                        ..
                                    }) => {
                                        crate::stores::eose_tracker::EoseTracker::record_event_activity(
                                            &relay_url,
                                        );
                                        crate::stores::relay::hint_index::ingest_event(
                                            &event,
                                            Some(&relay_url),
                                        );
                                        ControlFlow::Event(subscription_id, relay_url, event)
                                    }
                                    Some(ClientNotification::Message { relay_url, message }) => {
                                        if let RelayMessage::EndOfStoredEvents(sub_id) =
                                            message.as_ref()
                                        {
                                            crate::stores::eose_tracker::EoseTracker::record_eose(
                                                &relay_url,
                                                sub_id,
                                            );
                                            dispatch_control_frame(
                                                &inner,
                                                sub_id,
                                                SubFrame::Eose(relay_url.clone()),
                                            );
                                        }
                                        // F1: refusal skip-list & per-relay rate gate.
                                        if let RelayMessage::Closed {
                                            subscription_id,
                                            message,
                                        } = message.as_ref()
                                        {
                                            dispatch_control_frame(
                                                &inner,
                                                subscription_id,
                                                SubFrame::Closed {
                                                    relay_url: relay_url.clone(),
                                                    message: message.to_string(),
                                                },
                                            );
                                            crate::stores::relay::refusal::record_learned_hint_from_message(
                                                &relay_url,
                                                message,
                                            );
                                            if crate::stores::relay::refusal::is_refusal_message(
                                                message,
                                            ) {
                                                crate::stores::relay::refusal::mark_refused(
                                                    &relay_url,
                                                    message,
                                                );
                                            }
                                        }
                                        // NIP-42: track the relay's auth
                                        // handshake ONLY for auto-approved
                                        // relays so an unapproved relay's AUTH
                                        // challenge never suppresses refusal
                                        // tracking. Interactive approvals mark
                                        // auth-in-flight upon user approval.
                                        match message.as_ref() {
                                            RelayMessage::Auth { .. } => {
                                                if crate::services::admission_policy::is_auto_approved_for_auth(&relay_url) {
                                                    crate::stores::relay::refusal::mark_auth_in_flight(&relay_url);
                                                }
                                            }
                                            RelayMessage::Ok {
                                                event_id,
                                                status: true,
                                                ..
                                            } => {
                                                if crate::stores::relay::refusal::clear_auth_in_flight_for_event(
                                                    &relay_url,
                                                    *event_id,
                                                ) {
                                                    crate::stores::relay::refusal::clear_relay_refusal(&relay_url);
                                                    log::debug!("NIP-42 AUTH completed on {relay_url}; cleared refusal stamp");
                                                }
                                            }
                                            RelayMessage::Ok {
                                                event_id,
                                                status: false,
                                                message,
                                            } => {
                                                crate::stores::relay::refusal::record_learned_hint_from_message(
                                                    &relay_url,
                                                    message,
                                                );
                                                let _ = crate::stores::relay::refusal::clear_auth_in_flight_for_event(
                                                    &relay_url,
                                                    *event_id,
                                                );
                                            }
                                            _ => {}
                                        }
                                        // Events already persisted to the local DB
                                        // (replayed REQ results after a reconnect,
                                        // refresh fetches) surface ONLY as raw
                                        // `Message(Event)` — the SDK emits
                                        // `ClientNotification::Event` solely on
                                        // first-seen. Route them through the same
                                        // fan-out or subscribers miss them.
                                        if let RelayMessage::Event { subscription_id, event } =
                                            message.as_ref()
                                        {
                                            crate::stores::eose_tracker::EoseTracker::record_event_activity(
                                                &relay_url,
                                            );
                                            crate::stores::relay::hint_index::ingest_event(
                                                event,
                                                Some(&relay_url),
                                            );
                                            ControlFlow::Event(
                                                (**subscription_id).clone(),
                                                relay_url,
                                                Box::new((**event).clone()),
                                            )
                                        } else {
                                            ControlFlow::Continue
                                        }
                                    }
                                    Some(ClientNotification::Shutdown) => ControlFlow::Shutdown,
                                    // Stream ended (client shut down / dropped).
                                    None => ControlFlow::Closed,
                                }
                            };
                            tokio::select! {
                                flow = recv => {
                                    match flow {
                                        ControlFlow::Event(subscription_id, relay_url, event) => {
                                            if !recent.insert((subscription_id.clone(), event.id)) {
                                                continue;
                                            }
                                            events_seen += 1;
                                            crate::stores::event_cache::enqueue_ingested_event_from_relay(
                                                (*event).clone(),
                                                Some(relay_url.to_string()),
                                            );
                                            #[cfg(feature = "native")]
                                            batch.push((*event).clone());
                                            dispatch_event(
                                                &inner,
                                                &subscription_id,
                                                Arc::new((*event).clone()),
                                            );
                                            if batch.len() >= BATCH_SIZE {
                                                flush_batch(&mut batch);
                                            }
                                        }
                                        ControlFlow::Shutdown => {
                                            flush_batch(&mut batch);
                                            log::info!("notification_dispatcher: relay pool shutdown, re-reading client");
                                            break;
                                        }
                                        ControlFlow::Closed => {
                                            flush_batch(&mut batch);
                                            log::info!("notification_dispatcher: notification stream ended, re-reading client");
                                            break;
                                        }
                                        ControlFlow::Continue => {}
                                    }
                                }
                                _ = crate::stores::nostr_client::wait_for_client_rebuild_signal(generation) => {
                                    flush_batch(&mut batch);
                                    log::info!("notification_dispatcher: client rebuilt (gen > {generation}), switching immediately");
                                    break;
                                }
                                _ = tokio::time::sleep_until(batch_deadline) => {
                                    flush_batch(&mut batch);
                                    batch_deadline = tokio::time::Instant::now() + BATCH_WINDOW;
                                }
                            }
                            // One aggregate log line per second instead of one
                            // per event — the per-event version flooded the
                            // stdout pipe during backfills and stalled every
                            // thread that logged.
                            //
                            // Phase 1: rates above the burst threshold log at
                            // WARN — every relay event parses + verifies on
                            // the main thread (wasm), so sustained >50/s is
                            // the CPU-load proxy the stall detector
                            // correlates against.
                            if events_seen > 0
                                && log_window_start.elapsed() >= Duration::from_secs(1)
                            {
                                if events_seen > 50 {
                                    log::warn!(
                                        "notification_dispatcher: EVENT BURST {events_seen}/s (verify+parse load)"
                                    );
                                } else {
                                    log::info!(
                                        "notification_dispatcher: {events_seen} events this second"
                                    );
                                }
                                events_seen = 0;
                                log_window_start = tokio::time::Instant::now();
                            }
                        }
                        // The stream ended because the client is being rebuilt:
                        // every subscriber is drained (their OnEnd hooks fire)
                        // and the loop re-attaches as soon as the new client
                        // is in place — event-driven, with a watchdog rather
                        // than a fixed sleep.
                        {
                            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                            guard.active_client_ptr = 0;
                            guard.active_client = None;
                            guard.active_generation = 0;
                        }
                        if let Some(dispatcher) = NotificationDispatcher::instance() {
                            dispatcher.drain_subscribers_up_to(generation);
                        }
                        crate::stores::nostr_client::wait_for_client_rebuild(generation).await;
                    }
                });
            });
        }

        #[cfg(target_arch = "wasm32")]
        {
        crate::platform::spawn::spawn_local_catch_unwind("dispatcher", async move {
            // Outer re-read loop: the client is rebuilt on login/logout. When
            // the old client shuts down its notification stream ends; re-read
            // `get_client()` and continue with the new client.
            loop {
                // Read `(generation, client)` atomically (see native loop).
                let (generation, maybe_client) =
                    crate::stores::nostr_client::get_client_with_generation();
                let Some(client) = maybe_client else {
                    crate::platform::timer::sleep_ms(1000).await;
                    continue;
                };
                let mut notifications =
                    crate::stores::nostr_client::take_initial_notification_stream(
                        generation,
                        &client,
                    )
                    .unwrap_or_else(|| client.notifications());
                {
                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active_client_ptr = client_identity_ptr(&client);
                    guard.active_client = Some(Arc::downgrade(&client));
                    guard.active_generation = generation;
                }
                let mut recent = RecentEvents::new();
                loop {
                    use futures::FutureExt;
                    let next_notif = notifications.next().fuse();
                    let rebuilt =
                        crate::stores::nostr_client::wait_for_client_rebuild_signal(generation)
                            .fuse();
                    futures::pin_mut!(next_notif, rebuilt);
                    let notif = futures::select! {
                        item = next_notif => item,
                        _ = rebuilt => {
                            log::info!("notification_dispatcher: client rebuilt (gen > {generation}), switching immediately");
                            break;
                        }
                    };
                    match notif {
                        Some(ClientNotification::Event {
                            relay_url,
                            subscription_id,
                            event,
                            ..
                        }) => {
                            crate::stores::eose_tracker::EoseTracker::record_event_activity(
                                &relay_url,
                            );
                            crate::stores::relay::hint_index::ingest_event(
                                &event,
                                Some(&relay_url),
                            );
                            if !recent.insert((subscription_id.clone(), event.id)) {
                                continue;
                            }
                            crate::stores::event_cache::enqueue_ingested_event_from_relay(
                                (*event).clone(),
                                Some(relay_url.to_string()),
                            );
                            dispatch_event(&inner, &subscription_id, Arc::new(*event));
                        }
                        // Events already persisted to the local DB (replayed
                        // REQ results after a reconnect, refresh fetches)
                        // surface ONLY as raw `Message(Event)` — the SDK emits
                        // `ClientNotification::Event` solely on first-seen.
                        // Route them through the same fan-out (deduped) or
                        // subscribers miss them.
                        Some(ClientNotification::Message { relay_url, message }) => {
                            if let RelayMessage::EndOfStoredEvents(sub_id) = message.as_ref() {
                                crate::stores::eose_tracker::EoseTracker::record_eose(
                                    &relay_url,
                                    sub_id,
                                );
                                dispatch_control_frame(
                                    &inner,
                                    sub_id,
                                    SubFrame::Eose(relay_url.clone()),
                                );
                            }
                            // F1: refusal skip-list & per-relay rate gate.
                            if let RelayMessage::Closed {
                                subscription_id,
                                message,
                            } = message.as_ref()
                            {
                                dispatch_control_frame(
                                    &inner,
                                    subscription_id,
                                    SubFrame::Closed {
                                        relay_url: relay_url.clone(),
                                        message: message.to_string(),
                                    },
                                );
                                crate::stores::relay::refusal::record_learned_hint_from_message(
                                    &relay_url,
                                    message,
                                );
                                if crate::stores::relay::refusal::is_refusal_message(message) {
                                    crate::stores::relay::refusal::mark_refused(
                                        &relay_url,
                                        message,
                                    );
                                }
                            }
                            // NIP-42 auth handshake tracking (see the native loop).
                            match message.as_ref() {
                                RelayMessage::Auth { .. } => {
                                    if crate::services::admission_policy::is_auto_approved_for_auth(&relay_url) {
                                        crate::stores::relay::refusal::mark_auth_in_flight(&relay_url);
                                    }
                                }
                                RelayMessage::Ok {
                                    event_id,
                                    status: true,
                                    ..
                                } => {
                                    if crate::stores::relay::refusal::clear_auth_in_flight_for_event(
                                        &relay_url,
                                        *event_id,
                                    ) {
                                        crate::stores::relay::refusal::clear_relay_refusal(&relay_url);
                                        log::debug!("NIP-42 AUTH completed on {relay_url}; cleared refusal stamp");
                                    }
                                }
                                RelayMessage::Ok {
                                    event_id,
                                    status: false,
                                    message,
                                } => {
                                    crate::stores::relay::refusal::record_learned_hint_from_message(
                                        &relay_url,
                                        message,
                                    );
                                    let _ = crate::stores::relay::refusal::clear_auth_in_flight_for_event(
                                        &relay_url,
                                        *event_id,
                                    );
                                }
                                _ => {}
                            }
                            if let RelayMessage::Event { subscription_id, event } =
                                message.as_ref()
                            {
                                crate::stores::eose_tracker::EoseTracker::record_event_activity(
                                    &relay_url,
                                );
                                crate::stores::relay::hint_index::ingest_event(
                                    event,
                                    Some(&relay_url),
                                );
                                let key = ((**subscription_id).clone(), event.id);
                                if !recent.insert(key) {
                                    continue;
                                }
                                crate::stores::event_cache::enqueue_ingested_event_from_relay(
                                    (**event).clone(),
                                    Some(relay_url.to_string()),
                                );
                                dispatch_event(
                                    &inner,
                                    subscription_id,
                                    Arc::new((**event).clone()),
                                );
                            }
                        }
                        Some(ClientNotification::Shutdown) => {
                            log::info!("notification_dispatcher: relay pool shutdown, re-reading client");
                            break;
                        }
                        // Stream ended (client shut down / dropped).
                        None => {
                            log::info!("notification_dispatcher: notification stream ended, re-reading client");
                            break;
                        }
                    }
                }
                {
                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active_client_ptr = 0;
                    guard.active_client = None;
                    guard.active_generation = 0;
                }
                // See the native loop: drain only subscribers registered on the
                // shut-down generation so brand-new subscriptions on the rebuilt
                // client survive intact.
                if let Some(dispatcher) = NotificationDispatcher::instance() {
                    dispatcher.drain_subscribers_up_to(generation);
                }
                crate::stores::nostr_client::wait_for_client_rebuild(generation).await;
            }
        });
        }
    }

    /// Drain subscribers registered on client generations `<= max_generation`:
    /// dropping the sender makes `rx.recv()` return `None`, firing each stale
    /// subscriber's `OnEnd` hook while leaving newer subscriptions registered
    /// against a rebuilt client untouched. Returns the number drained.
    pub fn drain_subscribers_up_to(&self, max_generation: u64) -> usize {
        let mut dropped_senders: Vec<EventSender> = Vec::new();
        let mut dropped_frame_senders: Vec<FrameSender> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.subscribers.retain(|_, list| {
                let mut keep = Vec::with_capacity(list.len());
                for (id, entry_gen, tx) in std::mem::take(list) {
                    if entry_gen <= max_generation {
                        dropped_senders.push(tx);
                    } else {
                        keep.push((id, entry_gen, tx));
                    }
                }
                *list = keep;
                !list.is_empty()
            });
            inner.frame_subscribers.retain(|_, list| {
                let mut keep = Vec::with_capacity(list.len());
                for (id, entry_gen, tx) in std::mem::take(list) {
                    if entry_gen <= max_generation {
                        let _ = tx.send(SubFrame::Shutdown);
                        dropped_frame_senders.push(tx);
                    } else {
                        keep.push((id, entry_gen, tx));
                    }
                }
                *list = keep;
                !list.is_empty()
            });
        }
        let count = dropped_senders.len() + dropped_frame_senders.len();
        drop(dropped_senders);
        drop(dropped_frame_senders);
        if count > 0 {
            log::info!(
                "notification_dispatcher: drained {count} subscribers for client generation <= {max_generation}"
            );
        }
        count
    }
}

/// RAII guard unregistering a `frame_subscribers` entry synchronously on drop.
pub struct FrameSubscriptionGuard {
    sub_id: SubscriptionId,
    callback_id: u64,
}

impl Drop for FrameSubscriptionGuard {
    fn drop(&mut self) {
        if let Some(dispatcher) = NotificationDispatcher::instance() {
            dispatcher.unsubscribe_frames(&self.sub_id, self.callback_id);
        }
    }
}

/// Unified per-subscription frame source: multiplexes through the singleton
/// [`NotificationDispatcher`] whenever `client` is the active global client,
/// and falls back cleanly to a direct `client.notifications()` stream for
/// standalone/test clients or the pre-init boot window.
pub enum SubFrameStream {
    Dispatcher {
        _guard: FrameSubscriptionGuard,
        rx: tokio::sync::mpsc::UnboundedReceiver<SubFrame>,
    },
    Direct {
        stream: crate::stores::nostr_client::ClientNotificationStream,
        sub_id: SubscriptionId,
    },
}

impl SubFrameStream {
    pub fn open(client: &Client, sub_id: SubscriptionId) -> Self {
        if let Some((guard, rx)) = NotificationDispatcher::instance()
            .and_then(|d| d.subscribe_frames(client, sub_id.clone()))
        {
            Self::Dispatcher { _guard: guard, rx }
        } else {
            Self::Direct {
                stream: client.notifications(),
                sub_id,
            }
        }
    }

    /// Receive the next frame belonging to this subscription (or `None` when
    /// the underlying stream closes). Cancel-safe inside `tokio::select!`.
    pub async fn next_frame(&mut self) -> Option<SubFrame> {
        use futures::StreamExt;
        match self {
            Self::Dispatcher { rx, .. } => rx.recv().await,
            Self::Direct { stream, sub_id } => loop {
                match stream.next().await? {
                    ClientNotification::Event {
                        subscription_id,
                        event,
                        ..
                    } if subscription_id == *sub_id => {
                        return Some(SubFrame::Event(Arc::new(*event)));
                    }
                    ClientNotification::Message { relay_url, message } => match message.as_ref() {
                        RelayMessage::Event {
                            subscription_id,
                            event,
                        } if subscription_id.as_ref() == sub_id => {
                            return Some(SubFrame::Event(Arc::new((**event).clone())));
                        }
                        RelayMessage::EndOfStoredEvents(id) if id.as_ref() == sub_id => {
                            return Some(SubFrame::Eose(relay_url));
                        }
                        RelayMessage::Closed {
                            subscription_id,
                            message,
                        } if subscription_id.as_ref() == sub_id => {
                            return Some(SubFrame::Closed {
                                relay_url,
                                message: message.to_string(),
                            });
                        }
                        _ => {}
                    },
                    ClientNotification::Shutdown => return Some(SubFrame::Shutdown),
                    _ => {}
                }
            },
        }
    }
}

pub struct DispatcherHandle {
    sub_id: SubscriptionId,
    callback_id: u64,
    active: bool,
}

impl Drop for DispatcherHandle {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Some(dispatcher) = NotificationDispatcher::instance() {
            dispatcher.unsubscribe(&self.sub_id, self.callback_id);
        }
    }
}

impl DispatcherHandle {
    pub fn create(
        sub_id: SubscriptionId,
    ) -> Option<(
        Self,
        tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>,
    )> {
        let dispatcher = NotificationDispatcher::instance()?;
        let (callback_id, rx) = dispatcher.subscribe(sub_id.clone());
        Some((
            DispatcherHandle {
                sub_id,
                callback_id,
                active: true,
            },
            rx,
        ))
    }

    /// Unregister from the dispatcher and close the subscription. The client
    /// is resolved here, not captured at creation: the client is rebuilt on
    /// login/logout, and a handle made before a rebuild would otherwise
    /// unsubscribe on the old, shut-down client.
    pub async fn unregister(mut self) {
        if self.active {
            self.active = false;
            if let Some(dispatcher) = NotificationDispatcher::instance() {
                dispatcher.unsubscribe(&self.sub_id, self.callback_id);
            }
        }
        if let Some(client) = crate::stores::nostr_client::get_client() {
            let _ = client.unsubscribe(&self.sub_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_identity_ptr_matches_clones_and_distinguishes_clients() {
        let c1 = Arc::new(Client::default());
        let c1_clone: Client = (*c1).clone();
        let c2 = Client::default();

        assert_eq!(client_identity_ptr(&c1), client_identity_ptr(&c1_clone));
        assert_ne!(client_identity_ptr(&c1), client_identity_ptr(&c2));
    }

    #[test]
    fn subscribe_frames_accepts_cloned_active_client_and_rejects_foreign_client() {
        let active = Arc::new(Client::default());
        let active_clone: Client = (*active).clone();
        let foreign = Client::default();

        let dispatcher = NotificationDispatcher {
            inner: Arc::new(Mutex::new(DispatcherInner {
                next_id: 0,
                subscribers: HashMap::new(),
                frame_subscribers: HashMap::new(),
                active_client_ptr: client_identity_ptr(&active),
                active_client: Some(Arc::downgrade(&active)),
                active_generation: 1,
            })),
        };

        assert!(
            dispatcher
                .subscribe_frames(&active_clone, SubscriptionId::new("cloned-sub"))
                .is_some(),
            "cloned handle of the active Client must multiplex through NotificationDispatcher"
        );
        assert!(
            dispatcher
                .subscribe_frames(&foreign, SubscriptionId::new("foreign-sub"))
                .is_none(),
            "distinct standalone Client must fall back to direct notifications"
        );
    }
}
