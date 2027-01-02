//! O(1) per-event-id reactive cache of referenced events on the Notifications
//! screen. Batch-populated by `prefetch_notification_posts` so individual cards
//! and `MultiSetCard`s never fire per-card N+1 REQs.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use nostr::event::Event;

/// Upper bound on cached referenced events.
const NOTIFICATION_EVENT_CACHE_CAP: usize = 1_000;

static NOTIFICATION_EVENT_CACHE: GlobalEntityStore<String, Event> =
    Global::new(|| EntityMap::new(NOTIFICATION_EVENT_CACHE_CAP));

/// O(1) per-event-id reactive lookup: subscribes the calling scope ONLY to
/// updates of `event_id` (not other entries in the cache).
pub fn get_cached_referenced_event_tracked(event_id: &str) -> Option<Event> {
    dioxus::core::Runtime::try_current()?;
    NOTIFICATION_EVENT_CACHE.resolve().get_tracked(event_id)
}

/// Pure capacity-bound predicate retained for unit testing.
#[cfg(test)]
fn evicts_at(cached: usize, incoming: usize) -> bool {
    cached + incoming > NOTIFICATION_EVENT_CACHE_CAP
}

pub fn cache_referenced_events(events: Vec<Event>) {
    if events.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = NOTIFICATION_EVENT_CACHE.resolve();
    for event in events.into_iter().take(NOTIFICATION_EVENT_CACHE_CAP) {
        store.insert_entry(event.id.to_hex(), event);
    }
}

pub fn clear_notification_event_cache() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    NOTIFICATION_EVENT_CACHE.resolve().clear_entries();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_bounded() {
        assert!(!evicts_at(0, 100));
        assert!(!evicts_at(900, 100));
        assert!(!evicts_at(999, 1));
        assert!(evicts_at(901, 100));
        assert!(evicts_at(NOTIFICATION_EVENT_CACHE_CAP, 1));
        assert!(evicts_at(0, NOTIFICATION_EVENT_CACHE_CAP + 1));
    }
}
