use dioxus::prelude::*;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

pub static ONLINE_STATUS: GlobalSignal<bool> = Signal::global(|| true);

/// The connectivity observation to publish, or `None` when the signal
/// already holds it. A signal write notifies every subscriber even for an
/// identical value, and the old poll wrote `navigator.onLine` every 5 s —
/// re-rendering every `ONLINE_STATUS` reader twelve times a minute for a
/// value that rarely moves.
fn status_change(current: bool, observed: bool) -> Option<bool> {
    (current != observed).then_some(observed)
}

/// Publish a connectivity observation (write only on change).
fn publish_online_status(observed: bool) {
    let current = *ONLINE_STATUS.peek();
    if let Some(next) = status_change(current, observed) {
        *ONLINE_STATUS.write() = next;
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

    #[cfg(not(feature = "web"))]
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
