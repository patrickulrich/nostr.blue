use crate::stores::nostr_client;
use crate::stores::notification_dispatcher::DispatcherHandle;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr_sdk::client::Client;
use nostr_sdk::relay::SubscribeAutoCloseOptions;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type OnEvent = Arc<Mutex<Box<dyn FnMut(&nostr::event::Event)>>>;

async fn subscribe_with_close_opts(
    client: &Client,
    filter: &Filter,
    urls: Option<Vec<RelayUrl>>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    sub_id: SubscriptionId,
) -> Result<Output<SubscriptionId>, Error> {
    let mut req = match urls {
        Some(urls) => {
            let targets: Vec<_> = urls
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            client.subscribe(targets).with_id(sub_id)
        }
        None => client.subscribe(filter.clone()).with_id(sub_id),
    };
    if let Some(opts) = close_opts {
        req = req.close_on(opts);
    }
    req.await
}

async fn subscribe_targets_with_close_opts(
    client: &Client,
    targets: Vec<(RelayUrl, Vec<Filter>)>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    sub_id: SubscriptionId,
) -> Result<Output<SubscriptionId>, Error> {
    let mut req = client.subscribe(targets).with_id(sub_id);
    if let Some(opts) = close_opts {
        req = req.close_on(opts);
    }
    req.await
}

struct SubState {
    sub_id: SubscriptionId,
    client: Arc<Client>,
    handle: Option<DispatcherHandle>,
    fallback_cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

#[allow(clippy::type_complexity, clippy::arc_with_non_send_sync)]
fn spawn_dispatched_listener(
    rx: tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>,
    on_event: OnEvent,
    generation: Arc<AtomicU64>,
    my_generation: u64,
    cancelled: Arc<AtomicBool>,
) {
    crate::platform::spawn::spawn_catch_unwind("relay_dispatch", async move {
        let mut rx = rx;
        let mut buffer = Vec::new();
        while let Some(event) = rx.recv().await {
            if cancelled.load(Ordering::Relaxed)
                || generation.load(Ordering::SeqCst) != my_generation
            {
                break;
            }
            buffer.push(event);
            while let Ok(event) = rx.try_recv() {
                buffer.push(event);
            }
            if let Ok(mut cb) = on_event.lock() {
                for event in &buffer {
                    if cancelled.load(Ordering::Relaxed)
                        || generation.load(Ordering::SeqCst) != my_generation
                    {
                        return;
                    }
                    cb(event);
                }
            }
            buffer.clear();
        }
    });
}

pub fn use_relay_subscription(
    filter: Option<Filter>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, None, None, None, None, on_event);
}

/// Pin a `since` [`Timestamp`] for a live relay subscription until `key` changes.
///
/// Works identically for plain component props (e.g. `String`, `EventId`) and
/// `Signal`-derived keys without writing to any signal during render, avoiding
/// per-render `Timestamp::now()` `CLOSE`+`REQ` churn while refreshing `since`
/// cleanly whenever the component navigates to a different target while mounted.
pub fn use_pinned_since<K: PartialEq + 'static>(key: K) -> Timestamp {
    use_pinned_since_with_lookback(key, 0)
}

/// Pin a `since` [`Timestamp`] offset backward by `lookback_secs` until `key`
/// changes. Useful for subscriptions that need a bounded clock-skew / NIP-59
/// timestamp-jitter lookback (e.g. 48h for gift-wrapped welcomes or 60s for
/// MLS group streams) while refreshing cleanly when account or client
/// generation changes.
pub fn use_pinned_since_with_lookback<K: PartialEq + 'static>(
    key: K,
    lookback_secs: u64,
) -> Timestamp {
    let state = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new(None::<(K, Timestamp)>))
    });
    let mut guard = state.borrow_mut();
    match guard.as_ref() {
        Some((prev_key, ts)) if *prev_key == key => *ts,
        _ => {
            let now = crate::platform::timestamp::now_secs().saturating_sub(lookback_secs);
            let ts = Timestamp::from(now);
            *guard = Some((key, ts));
            ts
        }
    }
}

#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_opts(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, close_opts, None, None, None, on_event);
}

#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_to(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    relay_urls: Vec<String>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, close_opts, Some(relay_urls), None, None, on_event);
}

/// Same as [`use_relay_subscription_to`], additionally associating the active
/// `SubscriptionId` with a logical `RelayCursors` `holder_id` so EOSE frames
/// observed by `NotificationDispatcher` advance that holder's per-relay cursor.
#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_to_holder(
    holder_id: &'static str,
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    relay_urls: Vec<String>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(
        filter,
        close_opts,
        Some(relay_urls),
        None,
        Some(holder_id),
        on_event,
    );
}

/// Subscribe to per-relay filter lists (`(relay_url, filters)`) so each relay
/// receives strictly its own scoped filters (e.g., Marmot `#h` routes chunked
/// to `<= 50` per REQ without leaking group IDs across unrelated relays).
#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_targets(
    targets: Vec<(String, Vec<Filter>)>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(None, close_opts, None, Some(targets), None, on_event);
}

/// Same as [`use_relay_subscription_targets`], associating the active
/// per-relay subscriptions with a logical `RelayCursors` `holder_id` so EOSE
/// frames observed by `NotificationDispatcher` advance that holder's cursors.
#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_targets_holder(
    holder_id: &'static str,
    targets: Vec<(String, Vec<Filter>)>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(
        None,
        close_opts,
        None,
        Some(targets),
        Some(holder_id),
        on_event,
    );
}

#[allow(clippy::arc_with_non_send_sync)]
fn use_relay_subscription_inner(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    relay_urls: Option<Vec<String>>,
    per_relay_targets: Option<Vec<(String, Vec<Filter>)>>,
    holder_id: Option<&'static str>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    let mut sub_state: Signal<Option<Arc<SubState>>> = use_signal(|| None);
    // Keep the callback slot stable across renders and refresh the inner
    // closure on every render so handlers never capture stale component state.
    let on_event_slot: OnEvent = use_hook(|| {
        Arc::new(Mutex::new(
            Box::new(|_: &nostr::event::Event| {}) as Box<dyn FnMut(&nostr::event::Event)>,
        ))
    });
    if let Ok(mut cb) = on_event_slot.lock() {
        *cb = Box::new(on_event);
    }
    let cancelled = use_hook(|| Arc::new(AtomicBool::new(false)));
    let cancelled_drop = cancelled.clone();
    // Every effect run gets its own generation; a subscribe task that
    // finishes after a newer run started (or after unmount) installs nothing.
    let generation = use_hook(|| Arc::new(AtomicU64::new(0)));
    let generation_drop = generation.clone();

    // Track `NOSTR_CLIENT` + `client_generation()` so client rebuilds re-arm
    // active subscriptions on the new pool, and include a `PartialEq` close-opts
    // fingerprint so `SessionBacked` (EOSE-close) → `StandaloneLive` (`None`)
    // transitions cleanly re-arm (`M7`).
    let client_ready = nostr_client::NOSTR_CLIENT.read().is_some();
    let client_gen = nostr_client::client_generation();
    let close_opts_key = close_opts.as_ref().map(|opts| format!("{opts:?}"));
    let mut active_task: CopyValue<Option<dioxus::core::Task>> = use_hook(|| CopyValue::new(None));

    use_effect(use_reactive(
        (
            &filter,
            &close_opts_key,
            &relay_urls,
            &per_relay_targets,
            &client_gen,
            &client_ready,
        ),
        move |(filter, _close_opts_key, relay_urls, per_relay_targets, _client_gen, _client_ready)| {
            let on_event = on_event_slot.clone();
            let cancelled = cancelled.clone();
            let generation = generation.clone();
            // Increment synchronously in the effect body so any prior in-flight
            // subscribe task immediately observes staleness before `spawn` runs.
            let my_generation = generation.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(prev_task) = active_task.write().take() {
                prev_task.cancel();
            }
            // Detach old subscription cleanup synchronously before spawning the
            // replacement so cancelling the next task can never skip unregistering
            // `old_sub`.
            let old_sub = sub_state.peek().clone();
            sub_state.set(None);
            if let Some(old) = old_sub {
                crate::stores::subscription_coordinator::unregister_subscription_holder(
                    &old.sub_id,
                );
                crate::platform::spawn::spawn_cleanup_catch_unwind(
                    "use_relay_sub_teardown",
                    async move {
                        match Arc::try_unwrap(old) {
                            Ok(mut s) => {
                                drop(s.fallback_cancel.take());
                                if let Some(handle) = s.handle {
                                    handle.unregister().await;
                                } else {
                                    let _ = s.client.unsubscribe(&s.sub_id).await;
                                }
                            }
                            Err(arc) => {
                                let _ = arc.client.unsubscribe(&arc.sub_id).await;
                            }
                        }
                    },
                );
            }
            let task = spawn(async move {
                let stale = {
                    let cancelled = cancelled.clone();
                    let generation = generation.clone();
                    move || {
                        cancelled.load(Ordering::Relaxed)
                            || generation.load(Ordering::SeqCst) != my_generation
                    }
                };

                if stale() {
                    return;
                }

                let has_per_relay = per_relay_targets
                    .as_ref()
                    .is_some_and(|t| t.iter().any(|(_, fs)| !fs.is_empty()));
                if !has_per_relay && filter.is_none() {
                    return;
                }

                let client = match nostr_client::get_client() {
                    Some(c) => c,
                    None => return,
                };

                // Pre-generate `SubscriptionId` and attach listener BEFORE
                // issuing the REQ so fast relays / local DB replays can never
                // deliver events before the dispatcher entry exists.
                let sub_id = SubscriptionId::generate();
                if let Some(holder) = holder_id {
                    crate::stores::subscription_coordinator::register_subscription_holder(
                        &sub_id,
                        holder,
                    );
                }
                let handle = DispatcherHandle::create(sub_id.clone()).map(|(handle, rx)| {
                    spawn_dispatched_listener(
                        rx,
                        on_event.clone(),
                        generation.clone(),
                        my_generation,
                        cancelled.clone(),
                    );
                    handle
                });
                let fallback_cancel = if handle.is_none() {
                    Some(spawn_fallback_listener(
                        client.clone(),
                        sub_id.clone(),
                        on_event.clone(),
                        generation.clone(),
                        my_generation,
                        cancelled.clone(),
                    ))
                } else {
                    None
                };

                // RAII pre-subscribe guard: if this task is cancelled mid-await
                // (e.g. component unmount during `subscribe_with_close_opts`),
                // synchronously unregister the holder & dispatcher entry and
                // schedule a runtime-safe `CLOSE` so neither dispatcher entries
                // nor relay REQs ever leak.
                struct PreSubscribeGuard {
                    sub_id: SubscriptionId,
                    client: Arc<Client>,
                    handle: Option<DispatcherHandle>,
                    fallback_cancel: Option<tokio::sync::oneshot::Sender<()>>,
                    should_unsub: bool,
                    armed: bool,
                }
                impl Drop for PreSubscribeGuard {
                    fn drop(&mut self) {
                        if !self.armed {
                            return;
                        }
                        self.armed = false;
                        crate::stores::subscription_coordinator::unregister_subscription_holder(
                            &self.sub_id,
                        );
                        drop(self.fallback_cancel.take());
                        // Dropping `DispatcherHandle` synchronously removes its
                        // dispatcher entry without requiring a Dioxus runtime.
                        drop(self.handle.take());
                        if self.should_unsub && !std::thread::panicking() {
                            let client = self.client.clone();
                            let sub_id = self.sub_id.clone();
                            crate::platform::spawn::spawn_cleanup_catch_unwind(
                                "relay_sub_abort",
                                async move {
                                    let _ = client.unsubscribe(&sub_id).await;
                                },
                            );
                        }
                    }
                }
                let mut pre_guard = PreSubscribeGuard {
                    sub_id: sub_id.clone(),
                    client: client.clone(),
                    handle,
                    fallback_cancel,
                    should_unsub: false,
                    armed: true,
                };

                let result = if let Some(raw_targets) = per_relay_targets {
                    let parsed_targets: Vec<(RelayUrl, Vec<Filter>)> = raw_targets
                        .into_iter()
                        .filter(|(_, fs)| !fs.is_empty())
                        .filter_map(|(u, fs)| RelayUrl::parse(&u).ok().map(|ru| (ru, fs)))
                        .collect();
                    if parsed_targets.is_empty() {
                        log::debug!("use_relay_subscription_targets: no target relays, not subscribing");
                        return;
                    }
                    pre_guard.should_unsub = true;
                    match subscribe_targets_with_close_opts(
                        &client,
                        parsed_targets.clone(),
                        close_opts,
                        sub_id.clone(),
                    )
                    .await
                    {
                        Ok(output) => Ok(output),
                        Err(e) => {
                            let members: std::collections::HashSet<RelayUrl> = client
                                .relays()
                                .all()
                                .await
                                .into_keys()
                                .collect();
                            let member_targets: Vec<(RelayUrl, Vec<Filter>)> = parsed_targets
                                .into_iter()
                                .filter(|(u, _)| members.contains(u))
                                .collect();
                            if member_targets.is_empty() {
                                log::warn!(
                                    "use_relay_subscription_targets: no target relay in pool ({e}), not subscribing"
                                );
                                pre_guard.should_unsub = false;
                                return;
                            }
                            subscribe_targets_with_close_opts(
                                &client,
                                member_targets,
                                close_opts,
                                sub_id.clone(),
                            )
                            .await
                        }
                    }
                } else {
                    let Some(filter) = filter else {
                        return;
                    };
                    match relay_urls {
                    None => {
                        pre_guard.should_unsub = true;
                        subscribe_with_close_opts(&client, &filter, None, close_opts, sub_id.clone())
                            .await
                    }
                    Some(raw_urls) => {
                        let urls: Vec<RelayUrl> = raw_urls
                            .iter()
                            .filter_map(|u| RelayUrl::parse(u).ok())
                            .collect();

                        // A targeted subscription with no targets subscribes nowhere —
                        // it must never degrade to a pool-wide subscription of a
                        // private/targeted filter.
                        if urls.is_empty() {
                            log::debug!(
                                "use_relay_subscription_to: no target relays, not subscribing"
                            );
                            return;
                        }
                        pre_guard.should_unsub = true;
                        match subscribe_with_close_opts(
                            &client,
                            &filter,
                            Some(urls.clone()),
                            close_opts,
                            sub_id.clone(),
                        )
                        .await
                        {
                            Ok(output) => Ok(output),
                            Err(e) => {
                                // Targeted subscriptions hard-fail the ENTIRE call if
                                // any URL is not a pool member (`RelayNotFound` — see
                                // nostr-relay-pool subscribe_targeted). Intersect with
                                // canonical `RelayUrl` pool membership and retry.
                                let members: std::collections::HashSet<RelayUrl> = client
                                    .relays()
                                    .all()
                                    .await
                                    .into_keys()
                                    .collect();
                                let member_urls: Vec<RelayUrl> = urls
                                    .iter()
                                    .filter(|u| members.contains(u))
                                    .cloned()
                                    .collect();
                                let dropped: Vec<&str> = urls
                                    .iter()
                                    .filter(|u| !members.contains(u))
                                    .map(|u| u.as_str())
                                    .collect();
                                if !dropped.is_empty() {
                                    log::warn!(
                                        "use_relay_subscription: {} not in pool ({}), retrying with {}/{} member relays",
                                        dropped.join(", "),
                                        e,
                                        member_urls.len(),
                                        urls.len()
                                    );
                                }
                                if member_urls.is_empty() {
                                    log::warn!(
                                        "use_relay_subscription: no target relay is in the pool, not subscribing"
                                    );
                                    pre_guard.should_unsub = false;
                                    return;
                                }
                                subscribe_with_close_opts(
                                    &client,
                                    &filter,
                                    Some(member_urls),
                                    close_opts,
                                    sub_id.clone(),
                                )
                                .await
                            }
                        }
                    }
                }
                };

                if stale() {
                    pre_guard.should_unsub = result.is_ok();
                    return;
                }

                match result {
                    Ok(_output) => {
                        pre_guard.armed = false;
                        sub_state.set(Some(Arc::new(SubState {
                            sub_id,
                            client,
                            handle: pre_guard.handle.take(),
                            fallback_cancel: pre_guard.fallback_cancel.take(),
                        })));
                    }
                    Err(e) => {
                        log::error!("use_relay_subscription: {}", e);
                        pre_guard.should_unsub = false;
                    }
                }
            });
            active_task.set(Some(task));
    }));

    use_drop(move || {
        cancelled_drop.store(true, Ordering::Relaxed);
        // Invalidate any subscribe task still in flight.
        generation_drop.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut t) = active_task.try_write()
            && let Some(prev) = t.take()
        {
            prev.cancel();
        }
        let old = sub_state.try_write().ok().and_then(|mut w| w.take());
        if let Some(old) = old {
            crate::stores::subscription_coordinator::unregister_subscription_holder(&old.sub_id);
            crate::platform::spawn::spawn_cleanup_catch_unwind("relay_sub_cleanup", async move {
                match Arc::try_unwrap(old) {
                    Ok(mut s) => {
                        drop(s.fallback_cancel.take());
                        if let Some(handle) = s.handle {
                            handle.unregister().await;
                        } else {
                            let _ = s.client.unsubscribe(&s.sub_id).await;
                        }
                    }
                    Err(still_shared) => {
                        let _ = still_shared.client.unsubscribe(&still_shared.sub_id).await;
                    }
                }
            });
        }
    });
}

#[allow(clippy::type_complexity, clippy::arc_with_non_send_sync)]
fn spawn_fallback_listener(
    client: Arc<Client>,
    sub_id: SubscriptionId,
    on_event: OnEvent,
    generation: Arc<AtomicU64>,
    my_generation: u64,
    cancelled_flag: Arc<AtomicBool>,
) -> tokio::sync::oneshot::Sender<()> {
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    // Subscribe to the broadcast notification stream synchronously BEFORE
    // spawning so early events emitted right after `client.subscribe()` never
    // race the spawned task's first poll.
    let mut notifications = client.notifications();
    crate::platform::spawn::spawn_catch_unwind("relay_fallback", async move {
        use futures::FutureExt;
        let mut recent = crate::stores::notification_dispatcher::RecentEvents::new();
        loop {
            if cancelled_flag.load(Ordering::Relaxed)
                || generation.load(Ordering::SeqCst) != my_generation
            {
                break;
            }
            let next_notif = notifications.next().fuse();
            let cancelled = (&mut cancel_rx).fuse();
            futures::pin_mut!(next_notif, cancelled);
            let notif = futures::select! {
                item = next_notif => item,
                _ = cancelled => break,
            };
            if cancelled_flag.load(Ordering::Relaxed)
                || generation.load(Ordering::SeqCst) != my_generation
            {
                break;
            }
            match notif {
                Some(nostr_sdk::client::ClientNotification::Event {
                    subscription_id,
                    event,
                    ..
                }) => {
                    if subscription_id == sub_id
                        && recent.insert((subscription_id.clone(), event.id))
                        && let Ok(mut cb) = on_event.lock() {
                            cb(&event);
                        }
                }
                Some(nostr_sdk::client::ClientNotification::Message { message, .. }) => {
                    if let nostr::message::relay::RelayMessage::Event {
                        subscription_id,
                        event,
                    } = message.as_ref()
                        && **subscription_id == sub_id
                            && recent.insert(((**subscription_id).clone(), event.id))
                            && let Ok(mut cb) = on_event.lock() {
                                cb(event);
                            }
                }
                Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                // Stream ended (client shut down / dropped).
                None => break,
            }
        }
    });
    cancel_tx
}
