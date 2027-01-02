//! Cross-platform memory-pressure signal bridge (`A7`).
//!
//! Android `Activity.onTrimMemory` arrives on the Android UI thread via JNI
//! (outside the Dioxus runtime). This module holds only lock-free/runtime-free
//! primitives (`AtomicU8` + `tokio::sync::Notify`) so JNI callbacks can signal
//! pressure safely without importing upward into app stores or touching Dioxus
//! signals off-runtime.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::LazyLock;
use tokio::sync::Notify;

/// No pending trim request.
pub const TRIM_NONE: u8 = 0;
/// Moderate trim (UI hidden / running low): trim secondary/LRU caches.
pub const TRIM_MODERATE: u8 = 1;
/// Critical trim (running critical / complete): aggressively drop transient caches.
pub const TRIM_CRITICAL: u8 = 2;

static PENDING_LEVEL: AtomicU8 = AtomicU8::new(TRIM_NONE);
static TRIM_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Record a memory-pressure notification from JNI or platform lifecycle hooks
/// (keeping the highest pending severity until drained) and wake the Dioxus
/// runtime trimmer task.
pub fn notify_memory_pressure(level: u8) {
    if level == TRIM_NONE {
        return;
    }
    let clamped = level.min(TRIM_CRITICAL);
    let _ = PENDING_LEVEL.fetch_max(clamped, Ordering::AcqRel);
    TRIM_NOTIFY.notify_one();
}

/// Take any currently pending trim level, resetting to `TRIM_NONE`.
pub fn take_pending_trim_level() -> Option<u8> {
    let prev = PENDING_LEVEL.swap(TRIM_NONE, Ordering::AcqRel);
    if prev == TRIM_NONE {
        None
    } else {
        Some(prev)
    }
}

/// Suspend until the next memory-pressure notification arrives and return its
/// severity (`TRIM_MODERATE` or `TRIM_CRITICAL`).
pub async fn wait_for_memory_pressure() -> u8 {
    loop {
        if let Some(level) = take_pending_trim_level() {
            return level;
        }
        TRIM_NOTIFY.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_highest_severity_until_taken() {
        let _ = take_pending_trim_level();
        notify_memory_pressure(TRIM_MODERATE);
        notify_memory_pressure(TRIM_CRITICAL);
        notify_memory_pressure(TRIM_MODERATE);
        assert_eq!(take_pending_trim_level(), Some(TRIM_CRITICAL));
        assert_eq!(take_pending_trim_level(), None);
    }
}
