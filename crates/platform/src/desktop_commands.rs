//! Unified desktop command channel bridging non-UI threads (proxy changes,
//! OS notification clicks, system tray actions, MPRIS raise/quit, single-instance
//! deep-link socket) to the Dioxus desktop main-window UI loop.
//!
//! All payloads are plain Rust primitives/strings so `nostrblue-platform`
//! never imports upward into `nostrblue-core` or root routes.

use std::sync::{Mutex, OnceLock};
use tokio::sync::mpsc;

/// Commands delivered to the Dioxus desktop `LayoutBackgroundWatchers` loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopCommand {
    /// Navigate the desktop router to an internal route path (e.g. `/notifications`, `/messages`).
    Navigate(String),
    /// Open an external `nostr:` / `web+nostr:` URI forwarded from a secondary CLI instance.
    OpenNostrUri(String),
    /// Apply or clear the WebKitGTK network proxy (`Some("http://127.0.0.1:<port>")` or `None`).
    ApplyWebViewProxy(Option<String>),
    /// Show and focus the main desktop window.
    ShowWindow,
    /// Toggle main desktop window visibility (used by system tray click/menu).
    ToggleWindow,
    /// Cleanly exit the desktop application (bypasses hide-to-tray close policy).
    QuitApp,
}

struct DesktopCommandBus {
    tx: mpsc::UnboundedSender<DesktopCommand>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<DesktopCommand>>>,
}

static BUS: OnceLock<DesktopCommandBus> = OnceLock::new();

fn bus() -> &'static DesktopCommandBus {
    BUS.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        DesktopCommandBus {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    })
}

/// Enqueue a [`DesktopCommand`] from any thread (non-blocking).
pub fn send_desktop_command(cmd: DesktopCommand) {
    let _ = bus().tx.send(cmd);
}

/// Take the single consumer receiver for `LayoutBackgroundWatchers`.
/// Returns `None` if already taken by an active watcher.
pub fn take_desktop_command_rx() -> Option<mpsc::UnboundedReceiver<DesktopCommand>> {
    bus()
        .rx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}
