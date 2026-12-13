use dioxus::prelude::*;
use nostr::event::Event;
use std::collections::HashMap;

static NOTIFICATION_EVENT_CACHE: GlobalSignal<HashMap<String, Event>> =
    Signal::global(HashMap::new);

/// Upper bound on cached referenced events. The cache is a render-time
/// convenience fed in ≤100-event batches with a fetch fallback on miss, so a
/// `HashMap` (no ordering) is bounded by evicting wholesale once an incoming
/// batch would push it past the cap — never growing without limit for a
/// long-lived session that keeps scrolling notifications.
const NOTIFICATION_EVENT_CACHE_CAP: usize = 1_000;

pub fn get_cached_referenced_event(event_id: &str) -> Option<Event> {
    NOTIFICATION_EVENT_CACHE.read().get(event_id).cloned()
}

/// Decide whether the cache must be evicted before absorbing `incoming`
/// more entries — the pure half of [`cache_referenced_events`].
fn evicts_at(cached: usize, incoming: usize) -> bool {
    cached + incoming > NOTIFICATION_EVENT_CACHE_CAP
}

pub fn cache_referenced_events(events: Vec<Event>) {
    if events.is_empty() {
        return;
    }
    let mut cache = NOTIFICATION_EVENT_CACHE.write();
    if evicts_at(cache.len(), events.len()) {
        cache.clear();
    }
    // `take` keeps a single oversized batch bounded as well.
    cache.extend(
        events
            .into_iter()
            .take(NOTIFICATION_EVENT_CACHE_CAP)
            .map(|e| (e.id.to_hex(), e)),
    );
}

pub fn clear_notification_event_cache() {
    NOTIFICATION_EVENT_CACHE.write().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_bounded() {
        // Under the cap: keep what is there.
        assert!(!evicts_at(0, 100));
        assert!(!evicts_at(900, 100));
        assert!(!evicts_at(999, 1));
        // Past the cap: evict first, whatever is already cached.
        assert!(evicts_at(901, 100));
        assert!(evicts_at(NOTIFICATION_EVENT_CACHE_CAP, 1));
        // A single oversized batch evicts too (and is then truncated to the cap).
        assert!(evicts_at(0, NOTIFICATION_EVENT_CACHE_CAP + 1));
    }
}
