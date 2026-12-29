//! Mostro deep link state.
//!
//! Phase 11: holds a pending deep-link order_id for the root component
//! to navigate to. Service modules can't call `navigator()` directly
//! (no Dioxus scope), so they set this signal and the root component's
//! `use_effect` picks it up on the next render.

use dioxus::prelude::*;

/// Pending deep-link order_id to navigate to. Set by
/// `services::mostro_deeplink::handle_mostro_deep_link`, consumed by
/// the root component's `use_effect`.
pub static PENDING_DEEP_LINK: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Pending user confirmation prompt before switching the active Mostro escrow
/// daemon from an untrusted `mostro:` deep link.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingDaemonSwitchPrompt {
    pub order_id: String,
    pub naddr: String,
    pub current_pubkey: Option<String>,
    pub target_pubkey: String,
    pub target_relays: Vec<String>,
}

/// Pending Mostro daemon-switch confirmation prompt, rendered by
/// `MostroDeepLinkHandler` inside a `Modal`. Cleared on logout.
pub static PENDING_DAEMON_SWITCH_PROMPT: GlobalSignal<Option<PendingDaemonSwitchPrompt>> =
    Signal::global(|| None);

/// Set a pending deep link target. The root component will navigate
/// to `P2POrderDetail { order_id }` on the next render.
pub fn set_pending_deep_link(order_id: String) {
    *PENDING_DEEP_LINK.write() = Some(order_id);
}

/// Consume (take) the pending deep link, returning it for navigation.
pub fn take_pending_deep_link() -> Option<String> {
    let pending = PENDING_DEEP_LINK.peek().clone();
    if pending.is_some() {
        *PENDING_DEEP_LINK.write() = None;
    }
    pending
}

/// Queue a daemon-switch confirmation prompt for user approval.
pub fn set_pending_daemon_switch_prompt(prompt: PendingDaemonSwitchPrompt) {
    *PENDING_DAEMON_SWITCH_PROMPT.write() = Some(prompt);
}

/// Clear any pending daemon-switch confirmation prompt.
pub fn clear_pending_daemon_switch_prompt() {
    *PENDING_DAEMON_SWITCH_PROMPT.write() = None;
}

#[cfg(not(feature = "web"))]
static NATIVE_DEEPLINK_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Wake the native Mostro deep-link handler after writing `"mostro_pending_deeplink"`.
/// Uses `notify_one()` (not `notify_waiters()`) so a permit is retained if the
/// receiver is currently awaiting `process_mostro_url`.
#[cfg(not(feature = "web"))]
#[allow(dead_code)]
pub fn notify_native_deeplink() {
    NATIVE_DEEPLINK_NOTIFY.notify_one();
}

/// Suspend until a native Mostro deep-link wake signal arrives (replaces 2s disk polling).
#[cfg(not(feature = "web"))]
pub async fn wait_for_native_deeplink_signal() {
    NATIVE_DEEPLINK_NOTIFY.notified().await;
}
