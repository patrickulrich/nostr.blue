use dioxus::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

pub static ONLINE_STATUS: GlobalSignal<bool> = Signal::global(|| true);

/// Debounce generation for sustained-offline pool disconnects (`E5`).
/// Waiting >10s before calling `client.disconnect().await` avoids transient
/// network blips and `nostr-sdk`'s `atomic.running` connect/disconnect race,
/// while placing long-offline relays into `Terminated` (`can_connect() == true`)
/// so `client.connect().await` wakes them immediately upon returning online.
const OFFLINE_DISCONNECT_DEBOUNCE_MS: u32 = 12_000;
static OFFLINE_DEBOUNCE_GEN: AtomicU64 = AtomicU64::new(0);

/// Whether background feed activity is paused (Android: set after 30s in
/// background, cleared immediately when returning to foreground).
static BACKGROUND_FEED_PAUSED: AtomicBool = AtomicBool::new(false);

pub fn is_background_paused() -> bool {
    BACKGROUND_FEED_PAUSED.load(Ordering::Relaxed)
}

/// The connectivity observation to publish, or `None` when the signal
/// already holds it. A signal write notifies every subscriber even for an
/// identical value, and the old poll wrote `navigator.onLine` every 5 s —
/// re-rendering every `ONLINE_STATUS` reader twelve times a minute for a
/// value that rarely moves.
fn status_change(current: bool, observed: bool) -> Option<bool> {
    (current != observed).then_some(observed)
}

/// Publish a connectivity observation (write only on change).
///
/// Drives both Web and Android offline/online relay recovery (`E5`):
/// - Sustained offline (>12s): disconnects pool into `Terminated` so returning
///   online isn't stuck behind `Disconnected`'s 60s backoff (`can_connect() == false`).
/// - Online recovery: cancels pending offline disconnect, restores min READ/WRITE
///   floor if empty, wakes/revives relays (`client.connect()` + zombie reconnect),
///   and wakes the publish queue.
pub fn publish_online_status(observed: bool) {
    let current = *ONLINE_STATUS.peek();
    if let Some(next) = status_change(current, observed) {
        *ONLINE_STATUS.write() = next;
        let debounce_gen = OFFLINE_DEBOUNCE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        if next {
            crate::stores::publish_queue::processor::notify_queue();
            if dioxus::core::Runtime::try_current().is_some() {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "online_status_recovery",
                    async move {
                        if let Some(client) = crate::stores::nostr_client::get_client() {
                            crate::stores::relay::health::ensure_min_relays_on_recovery(&client)
                                .await;
                            crate::stores::relay::connection::revive_stale_pool(&client).await;
                        }
                        crate::stores::publish_queue::processor::notify_queue();
                    },
                );
            }
        } else if dioxus::core::Runtime::try_current().is_some() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "offline_status_disconnect_debounce",
                async move {
                    crate::platform::timer::sleep_ms(OFFLINE_DISCONNECT_DEBOUNCE_MS).await;
                    if OFFLINE_DEBOUNCE_GEN.load(Ordering::SeqCst) != debounce_gen {
                        return;
                    }
                    if *ONLINE_STATUS.peek() {
                        return;
                    }
                    if let Some(client) = crate::stores::nostr_client::get_client() {
                        log::info!(
                            "Sustained offline ({}s): disconnecting relay pool for clean reconnect on recovery",
                            OFFLINE_DISCONNECT_DEBOUNCE_MS / 1000
                        );
                        client.disconnect().await;
                    }
                },
            );
        }
    }
}

pub async fn setup_online_status() {
    #[cfg(feature = "web")]
    {
        attach_online_listeners();
        publish_online_status(current_browser_online());
        // Safety net for the rare case the events never fire (a WebView
        // that drops them, or a listener that failed to attach): a slow
        // poll, far below the old 5 s cadence, still converges.
        poll_js_online().await;
    }

    #[cfg(feature = "mobile_platform")]
    {
        let initial = crate::platform::android_connectivity::current_connectivity();
        publish_online_status(initial.online);

        // Foreground/background watcher: pause background feed work 30s after
        // `onStop` and revive relay sockets immediately on `onStart`.
        dioxus::core::spawn_forever(async move {
            use futures::FutureExt;
            let mut fg_rx = crate::platform::android_connectivity::subscribe_foreground();
            while fg_rx.changed().await.is_ok() {
                let in_fg = *fg_rx.borrow_and_update();
                if in_fg {
                    let was_paused = BACKGROUND_FEED_PAUSED.swap(false, Ordering::SeqCst);
                    if was_paused {
                        log::info!("Android foreground resumed: reviving stale relay pool");
                        if let Some(client) = crate::stores::nostr_client::get_client() {
                            crate::stores::relay::connection::revive_stale_pool(&client).await;
                        }
                        crate::stores::publish_queue::processor::notify_queue();
                    }
                } else {
                    crate::stores::privacy_lock::lock_on_background_if_enabled();
                    // Grace period (30s) before pausing background feed work.
                    let timed_out = {
                        let grace = crate::platform::timer::sleep_ms(30_000).fuse();
                        let next_change = fg_rx.changed().fuse();
                        futures::pin_mut!(grace, next_change);
                        futures::select! {
                            _ = grace => true,
                            _ = next_change => false,
                        }
                    };
                    if timed_out {
                        if !*fg_rx.borrow() {
                            BACKGROUND_FEED_PAUSED.store(true, Ordering::SeqCst);
                            log::info!("Android background grace elapsed (30s): paused background feed work");
                        }
                    } else if *fg_rx.borrow_and_update() {
                        BACKGROUND_FEED_PAUSED.store(false, Ordering::SeqCst);
                    }
                }
            }
        });

        let mut net_rx = crate::platform::android_connectivity::subscribe_connectivity();
        let mut last_handle = initial.network_handle;
        let mut was_online = initial.online;
        while net_rx.changed().await.is_ok() {
            let state = *net_rx.borrow_and_update();
            let came_online = state.online && !was_online;
            publish_online_status(state.online);
            // `publish_online_status(true)` already schedules full online
            // recovery on offline -> online transitions; only run an explicit
            // switch-revival here when moving directly between live networks
            // (e.g. Wi-Fi <-> cellular handle change).
            let handle_switched = state.online
                && !came_online
                && last_handle != 0
                && state.network_handle != 0
                && state.network_handle != last_handle;
            last_handle = state.network_handle;
            was_online = state.online;
            if handle_switched {
                log::info!(
                    "Android network change (handle={}, metered={}): reviving relay pool",
                    state.network_handle,
                    state.metered
                );
                if let Some(client) = crate::stores::nostr_client::get_client() {
                    crate::stores::relay::health::ensure_min_relays_on_recovery(&client).await;
                    crate::stores::relay::connection::revive_stale_pool(&client).await;
                }
                crate::stores::publish_queue::processor::notify_queue();
            }
        }
    }

    #[cfg(all(not(feature = "web"), not(feature = "mobile_platform")))]
    {
        publish_online_status(true);
    }
}

/// `navigator.onLine` read directly (no `document::eval` round trip).
#[cfg(feature = "web")]
fn current_browser_online() -> bool {
    web_sys::window()
        .map(|window| window.navigator().on_line())
        .unwrap_or(true)
}

#[cfg(feature = "web")]
thread_local! {
    /// Set once the `online`/`offline` listeners are attached. The app
    /// shell mounts once, but a remount (hot reload) must not stack a
    /// second pair.
    static LISTENERS_ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Push-driven connectivity: the browser fires `online` / `offline` on
/// `window` whenever the network state changes, so the signal is written
/// from the event itself. Previously a JS listener only set a window
/// global that Rust re-read by eval every 5 s.
#[cfg(feature = "web")]
fn attach_online_listeners() {
    if LISTENERS_ATTACHED.with(|attached| attached.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let online = wasm_bindgen::closure::Closure::wrap(Box::new(|| publish_online_status(true))
        as Box<dyn FnMut()>);
    let offline = wasm_bindgen::closure::Closure::wrap(Box::new(|| publish_online_status(false))
        as Box<dyn FnMut()>);
    let _ = window
        .add_event_listener_with_callback("online", online.as_ref().unchecked_ref());
    let _ = window
        .add_event_listener_with_callback("offline", offline.as_ref().unchecked_ref());
    // Process-lifetime listeners: the closures are leaked on purpose so
    // the callbacks stay registered for as long as the page lives.
    online.forget();
    offline.forget();
}

/// Fallback poll for when the events never fire. Slow on purpose — the
/// events drive the signal; this only converges a drifted value.
#[cfg(feature = "web")]
const ONLINE_FALLBACK_POLL_MS: u32 = 60_000;

#[cfg(feature = "web")]
async fn poll_js_online() {
    loop {
        crate::platform::timer::sleep_ms(ONLINE_FALLBACK_POLL_MS).await;
        publish_online_status(current_browser_online());
    }
}

#[cfg(test)]
mod tests {
    use super::status_change;

    /// An observation equal to the current status publishes nothing; only a
    /// real transition does.
    #[test]
    fn only_a_changed_observation_is_published() {
        assert_eq!(status_change(true, true), None);
        assert_eq!(status_change(false, false), None);
        assert_eq!(status_change(true, false), Some(false));
        assert_eq!(status_change(false, true), Some(true));
    }
}
