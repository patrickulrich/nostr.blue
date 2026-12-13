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
) -> Result<Output<SubscriptionId>, Error> {
    let mut req = match urls {
        Some(urls) => {
            let targets: Vec<_> = urls
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            client.subscribe(targets)
        }
        None => client.subscribe(filter.clone()),
    };
    if let Some(opts) = close_opts {
        req = req.close_on(opts);
    }
    req.await
}

struct SubState {
    sub_id: SubscriptionId,
    client: Arc<Client>,
    handle: Option<DispatcherHandle>,
}

#[allow(clippy::type_complexity, clippy::arc_with_non_send_sync)]
fn spawn_dispatched_listener(
    rx: tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>,
    on_event: OnEvent,
) {
    crate::platform::spawn::spawn_catch_unwind("relay_dispatch", async move {
        let mut rx = rx;
        let mut buffer = Vec::new();
        while let Some(event) = rx.recv().await {
            buffer.push(event);
            while let Ok(event) = rx.try_recv() {
                buffer.push(event);
            }
            if let Ok(mut cb) = on_event.lock() {
                for event in &buffer {
                    cb(event);
                }
            }
            buffer.clear();
        }
    });
}

#[allow(dead_code)]
pub fn use_relay_subscription(
    filter: Option<Filter>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, None, None, on_event);
}

#[allow(dead_code, clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_opts(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, close_opts, None, on_event);
}

#[allow(clippy::arc_with_non_send_sync)]
pub fn use_relay_subscription_to(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    relay_urls: Vec<String>,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    use_relay_subscription_inner(filter, close_opts, Some(relay_urls), on_event);
}

#[allow(clippy::arc_with_non_send_sync)]
fn use_relay_subscription_inner(
    filter: Option<Filter>,
    close_opts: Option<SubscribeAutoCloseOptions>,
    relay_urls: Option<Vec<String>>,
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
    // active subscriptions on the new pool.
    let _client_watch = nostr_client::NOSTR_CLIENT.read().is_some();
    let client_gen = nostr_client::client_generation();

    use_effect(use_reactive(
        (&filter, &relay_urls, &client_gen),
        move |(filter, relay_urls, _client_gen)| {
            let on_event = on_event_slot.clone();
            let cancelled = cancelled.clone();
            let generation = generation.clone();
            spawn(async move {
                let my_generation = generation.fetch_add(1, Ordering::SeqCst) + 1;
                let stale = {
                    let cancelled = cancelled.clone();
                    move || {
                        cancelled.load(Ordering::Relaxed)
                            || generation.load(Ordering::SeqCst) != my_generation
                    }
                };
                let old_sub = sub_state.peek().clone();
                sub_state.set(None);

                if let Some(old) = old_sub {
                    match Arc::try_unwrap(old) {
                        Ok(s) => {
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
                }

                if stale() {
                    return;
                }

                let filter = match filter {
                    Some(f) => f,
                    None => return,
                };

                let client = match nostr_client::get_client() {
                    Some(c) => c,
                    None => return,
                };

                let result = match relay_urls {
                    None => subscribe_with_close_opts(&client, &filter, None, close_opts).await,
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
                        match subscribe_with_close_opts(
                            &client,
                            &filter,
                            Some(urls.clone()),
                            close_opts,
                        )
                        .await
                        {
                            Ok(output) => Ok(output),
                            Err(e) => {
                                // Targeted subscriptions hard-fail the ENTIRE call if
                                // any URL is not a pool member (`RelayNotFound` — see
                                // nostr-relay-pool subscribe_targeted). Intersect with
                                // pool membership and retry.
                                let members: std::collections::HashSet<String> = client
                                    .relays()
                                    .all()
                                    .await
                                    .keys()
                                    .map(|u| u.as_str().to_string())
                                    .collect();
                                let member_urls: Vec<RelayUrl> = urls
                                    .iter()
                                    .filter(|u| members.contains(u.as_str()))
                                    .cloned()
                                    .collect();
                                let dropped: Vec<&str> = urls
                                    .iter()
                                    .filter(|u| !members.contains(u.as_str()))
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
                                    return;
                                }
                                subscribe_with_close_opts(
                                    &client,
                                    &filter,
                                    Some(member_urls),
                                    close_opts,
                                )
                                .await
                            }
                        }
                    }
                };

            if stale() {
                if let Ok(output) = result {
                    let _ = client.unsubscribe(&output.value).await;
                }
                return;
            }

            match result {
                Ok(output) => {
                    let sub_id = output.value;

                    let handle = DispatcherHandle::create(sub_id.clone())
                        .map(|(handle, rx)| {
                            spawn_dispatched_listener(rx, on_event.clone());
                            handle
                        });

                    if handle.is_none() {
                        spawn_fallback_listener(client.clone(), sub_id.clone(), on_event.clone());
                    }

                    if stale() {
                        if let Some(handle) = handle {
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "relay_sub_stale",
                                async move {
                                    handle.unregister().await;
                                },
                            );
                        } else {
                            let _ = client.unsubscribe(&sub_id).await;
                        }
                        return;
                    }

                    sub_state.set(Some(Arc::new(SubState {
                        sub_id: sub_id.clone(),
                        client: client.clone(),
                        handle,
                    })));
                }
                Err(e) => {
                    log::error!("use_relay_subscription: {}", e);
                }
            }
        });
    }));

    use_drop(move || {
        cancelled_drop.store(true, Ordering::Relaxed);
        // Invalidate any subscribe task still in flight.
        generation_drop.fetch_add(1, Ordering::SeqCst);
        // Take the state out of the signal FIRST so this is the last `Arc`:
        // a plain read leaves the signal holding one, `try_unwrap` fails, and
        // the dispatcher entry is never unregistered (it leaked until the
        // client was rebuilt).
        let old = sub_state.try_write().ok().and_then(|mut w| w.take());
        if let Some(old) = old {
            // Cleanup runs on the root scope: a task spawned here on the
            // component's own scope is dropped with the component before it
            // is ever polled, so nothing was ever cleaned up.
            crate::platform::spawn::spawn_forever_catch_unwind("relay_sub_cleanup", async move {
                match Arc::try_unwrap(old) {
                    Ok(s) => {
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
fn spawn_fallback_listener(client: Arc<Client>, sub_id: SubscriptionId, on_event: OnEvent) {
    crate::platform::spawn::spawn_catch_unwind("relay_fallback", async move {
        let mut notifications = client.notifications();
        // Same dedup as the dispatcher / subscription_manager fallback: the
        // same event can arrive as both `Event` (first-seen) and raw
        // `Message(Event)` (already-DB-cached), and the raw shape arrives
        // once per relay. Consuming only `Event` (the previous shape here)
        // silently missed DB-cached events entirely.
        let mut recent = crate::stores::notification_dispatcher::RecentEvents::new();
        loop {
            match notifications.next().await {
                Some(nostr_sdk::client::ClientNotification::Event {
                    subscription_id,
                    event,
                    ..
                }) => {
                    if subscription_id == sub_id
                        && recent.insert((subscription_id.clone(), event.id))
                    {
                        if let Ok(mut cb) = on_event.lock() {
                            cb(&event);
                        }
                    }
                }
                Some(nostr_sdk::client::ClientNotification::Message { message, .. }) => {
                    if let nostr::message::relay::RelayMessage::Event {
                        subscription_id,
                        event,
                    } = message.as_ref()
                    {
                        if **subscription_id == sub_id
                            && recent.insert(((**subscription_id).clone(), event.id))
                        {
                            if let Ok(mut cb) = on_event.lock() {
                                cb(event);
                            }
                        }
                    }
                }
                Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                // Stream ended (client shut down / dropped).
                None => break,
            }
        }
    });
}
