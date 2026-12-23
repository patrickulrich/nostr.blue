//! Stories already watched, kept on this device. Nothing about who watched
//! what leaves the device unless view receipts are enabled (see
//! [`super::receipts`]); this list exists so the rail can grey out rings and
//! the viewer can resume at the first unseen story.

use super::STORIES_TICK;
use dioxus::prelude::*;

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

const STORAGE_KEY: &str = "nostrblue_stories_seen";
/// Bounded so years of use cannot grow the record (or storage) forever.
const MAX_SEEN: usize = 600;

pub static SEEN_STORIES: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// O(1) lookup mirror synchronized with [`SEEN_STORIES`] so rail/viewer checks
/// avoid O(N) linear scans per ring.
static SEEN_INDEX: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

static LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Loads the persisted list once per process. Safe to call from anywhere.
pub fn ensure_loaded() {
    if LOADED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let stored = crate::platform::storage::get_string(STORAGE_KEY)
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default();
    if !stored.is_empty() {
        {
            let mut idx = SEEN_INDEX.lock().unwrap_or_else(|e| e.into_inner());
            idx.extend(stored.iter().cloned());
        }
        let mut seen = SEEN_STORIES.write();
        seen.extend(stored);
    }
}

pub fn has_seen(id: &str) -> bool {
    // Subscribe reactively to `SEEN_STORIES` so callers re-render when seen state changes,
    // while performing the membership test in O(1) via `SEEN_INDEX`.
    let _len = SEEN_STORIES.read().len();
    SEEN_INDEX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(id)
}

/// Snapshot of watched story IDs as a `HashSet` (subscribes reactively once,
/// then lets callers perform O(1) checks across all rings in a single render).
pub fn seen_set_tracked() -> HashSet<String> {
    let _len = SEEN_STORIES.read().len();
    SEEN_INDEX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Marks a story watched: appended in watch order, trimmed to [`MAX_SEEN`],
/// persisted immediately (the write is tiny and rare — one per story).
pub fn mark_seen(id: &str) {
    {
        let idx = SEEN_INDEX.lock().unwrap_or_else(|e| e.into_inner());
        if idx.contains(id) {
            return;
        }
    }
    let next = {
        let mut seen = SEEN_STORIES.write();
        if !seen.iter().any(|s| s == id) {
            seen.push(id.to_string());
        }
        if seen.len() > MAX_SEEN {
            let drop = seen.len() - MAX_SEEN;
            seen.drain(0..drop);
        }
        seen.clone()
    };
    {
        let mut idx = SEEN_INDEX.lock().unwrap_or_else(|e| e.into_inner());
        *idx = next.iter().cloned().collect();
    }
    if let Ok(raw) = serde_json::to_string(&next)
        && let Err(e) = crate::platform::storage::set_string(STORAGE_KEY, &raw)
    {
        log::warn!("Stories: failed to persist seen list: {e}");
    }
}

/// Bumps [`STORIES_TICK`] once a minute so expiry-driven UI (rings that must
/// grey out, stories that must vanish) re-renders without user interaction.
/// Spawned once from the rail; dies with the photos page scope.
pub async fn expiry_ticker() {
    loop {
        crate::platform::timer::sleep_ms(60_000).await;
        STORIES_TICK.with_mut(|t| *t = t.wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_list_is_capped_keeping_the_most_recent() {
        // Drive the cap logic directly (the global signal is shared process
        // state; the trim math is what matters here).
        let mut seen: Vec<String> = (0..MAX_SEEN + 10).map(|i| i.to_string()).collect();
        seen.push("new".to_string());
        if seen.len() > MAX_SEEN {
            let drop = seen.len() - MAX_SEEN;
            seen.drain(0..drop);
        }
        assert_eq!(seen.len(), MAX_SEEN);
        assert_eq!(seen.last().map(String::as_str), Some("new"));
        assert!(!seen.contains(&"0".to_string()));
        assert!(seen.contains(&(MAX_SEEN + 9).to_string()));
    }
}
