use crate::stores::notification_dispatcher::DispatcherHandle;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type OnGroupEvent = Arc<Mutex<Box<dyn FnMut(&nostr::event::Event)>>>;

struct GroupSubState {
    sub_id: SubscriptionId,
    client: Arc<nostr_sdk::client::Client>,
    handle: Option<DispatcherHandle>,
}

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_group_listener(
    rx: tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>,
    on_event: OnGroupEvent,
) {
    spawn(async move {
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

#[allow(clippy::arc_with_non_send_sync)]
fn spawn_group_fallback_listener(
    client: Arc<nostr_sdk::client::Client>,
    sub_id: SubscriptionId,
    on_event: OnGroupEvent,
) {
    crate::platform::spawn::spawn_catch_unwind("group_sub", async move {
        let mut notifications = client.notifications();
        loop {
            match notifications.next().await {
                Some(nostr_sdk::client::ClientNotification::Event {
                    subscription_id,
                    event,
                    ..
                }) => {
                    if subscription_id == sub_id {
                        // TODO(0.45-migration): the old broadcast-receiver
                        // `try_recv()` burst-drain was removed —
                        // `notifications()` now returns a Stream with no
                        // try_recv. The callback fires once per event instead
                        // of per drained batch.
                        if let Ok(mut cb) = on_event.lock() {
                            cb(&event);
                        }
                    }
                }
                Some(nostr_sdk::client::ClientNotification::Shutdown) => break,
                // Stream ended (client shut down / dropped).
                None => break,
                Some(_) => {}
            }
        }
    });
}

#[allow(dead_code)]
pub fn use_group_relay(relay_url: String) -> Signal<bool> {
    let mut connected = use_signal(|| false);
    use_effect(move || {
        let relay_url = relay_url.clone();
        spawn(async move {
            if let Some(client) = crate::stores::nostr_client::get_client() {
                let _ = client.add_relay(&relay_url).await;
                let _ = client.connect_relay(&relay_url).await;
                connected.set(true);
            }
        });
    });
    connected
}

#[allow(dead_code, clippy::arc_with_non_send_sync)]
pub fn use_group_subscription(
    relay_url: &str,
    group_id: &str,
    on_event: impl FnMut(&nostr::event::Event) + 'static,
) {
    let mut sub_state: Signal<Option<Arc<GroupSubState>>> = use_signal(|| None);
    let on_event: OnGroupEvent = Arc::new(Mutex::new(Box::new(on_event)));
    let cancelled = use_hook(|| Arc::new(AtomicBool::new(false)));
    let cancelled_drop = cancelled.clone();

    let relay_url = relay_url.to_string();
    let group_id = group_id.to_string();
    let relay_url_drop = relay_url.clone();

    use_effect(move || {
        let on_event = on_event.clone();
        let relay_url = relay_url.clone();
        let group_id = group_id.clone();
        let cancelled = cancelled.clone();
        spawn(async move {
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

            if cancelled.load(Ordering::Relaxed) {
                return;
            }

            let client = match crate::stores::nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };

            let _ = client.add_relay(&relay_url).await;
            let _ = client.connect_relay(&relay_url).await;

            if cancelled.load(Ordering::Relaxed) {
                return;
            }

            let filter =
                crate::stores::social::group_store::group_subscription_filter(&group_id);
            let url = match RelayUrl::parse(&relay_url) {
                Ok(u) => u,
                Err(_) => return,
            };

            match client.subscribe(vec![(url, vec![filter])]).await {
                Ok(output) => {
                    let sub_id = output.value;

                    let handle = DispatcherHandle::create(sub_id.clone())
                        .map(|(handle, rx)| {
                            spawn_group_listener(rx, on_event.clone());
                            handle
                        });

                    if handle.is_none() {
                        spawn_group_fallback_listener(
                            client.clone(),
                            sub_id.clone(),
                            on_event.clone(),
                        );
                    }

                    if cancelled.load(Ordering::Relaxed) {
                        if let Some(handle) = handle {
                            spawn(async move {
                                handle.unregister().await;
                            });
                        } else {
                            let _ = client.unsubscribe(&sub_id).await;
                        }
                        return;
                    }

                    sub_state.set(Some(Arc::new(GroupSubState {
                        sub_id: sub_id.clone(),
                        client: client.clone(),
                        handle,
                    })));
                }
                Err(e) => {
                    log::error!("use_group_subscription: {}", e);
                }
            }
        });
    });

    use_drop(move || {
        cancelled_drop.store(true, Ordering::Relaxed);
        // Take the state out of the signal first (see use_relay_subscription)
        // and run the cleanup on the root scope: a task spawned on the
        // component's own scope inside `use_drop` is never polled.
        let old = sub_state.try_write().ok().and_then(|mut w| w.take());
        let url = relay_url_drop;
        crate::platform::spawn::spawn_forever_catch_unwind("group_sub_cleanup", async move {
            if let Some(old) = old {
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
            }
            if let Some(client) = crate::stores::nostr_client::get_client() {
                let _ = client.remove_relay(&url).force().await;
            }
        });
    });
}
