use crate::services::aggregation::{
    fetch_interaction_counts_batch_micro, fetch_local_db_counts, InteractionCounts,
};
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

static INTERACTION_QUEUE: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);
/// O(1) per-event reactive interaction cache backed by `SelectorScope::hash_child_unmapped`.
/// Replacing `GlobalSignal<LruCache<..>>` eliminates O(N) re-renders across every
/// card whenever any single event's counts arrive.
static INTERACTION_REGISTRY: GlobalEntityStore<String, InteractionCounts> =
    Global::new(|| EntityMap::new(10_000));
static INTERACTION_NOTIFY: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

/// v2 boot-stall plan: above this many mounted events, the processor skips
/// the RELAY backfill entirely. Large sets are feed surfaces that already
/// have their own count paths (home engagement + live interaction stream,
/// community viewer, route-level fetches); every event still gets instant
/// local-DB counts below. Small batches (threads, embeds) keep full relay
/// accuracy. The model is local counting + live streams, no
/// bulk backfill for large sets.
pub const LARGE_INTERACTION_BATCH_SKIP: usize = 30;

/// O(1) per-event reactive lookup for cached interaction counts.
pub fn get_global_interaction(event_id: &str) -> Option<InteractionCounts> {
    INTERACTION_REGISTRY
        .resolve()
        .get_tracked(&event_id.to_string())
}

pub fn enqueue_interaction_fetch(event_id: &str) {
    // v2 boot-stall plan: don't re-enqueue ids the processor already
    // resolved — feed-state resets remount every card and previously
    // re-triggered overlapping boot backfills. `peek_entry` does not register
    // a reactive subscription during render-scope `use_hook`.
    if INTERACTION_REGISTRY
        .resolve()
        .peek_entry(&event_id.to_string())
        .is_some()
    {
        return;
    }
    let mut queue = INTERACTION_QUEUE.write();
    if queue.insert(event_id.to_string()) {
        INTERACTION_NOTIFY.notify_one();
    }
}

pub fn remove_from_interaction_queue(event_id: &str) {
    INTERACTION_QUEUE.write().remove(event_id);
}

/// Clear cached per-event interactions (e.g. on logout so `user_reposted` /
/// `user_zapped` flags never leak across accounts).
pub fn clear_global_interactions() {
    if dioxus_core::Runtime::try_current().is_some() {
        INTERACTION_REGISTRY.resolve().clear_entries();
    }
}

pub async fn process_interaction_queue() {
    let ids: Vec<String> = {
        let mut queue = INTERACTION_QUEUE.write();
        let ids: Vec<String> = queue.drain().collect();
        ids
    };
    if ids.is_empty() {
        return;
    }
    let parsed: Vec<nostr::event::EventId> = ids
        .iter()
        .filter_map(|id| nostr::event::EventId::from_hex(id).ok())
        .collect();
    if parsed.is_empty() {
        return;
    }

    let local_counts = fetch_local_db_counts(&parsed).await;
    if !local_counts.is_empty() {
        let registry = INTERACTION_REGISTRY.resolve();
        for (id, counts) in local_counts {
            registry.insert_entry(id, counts);
        }
    }

    if parsed.len() >= LARGE_INTERACTION_BATCH_SKIP {
        log::info!(
            "Interaction processor: {} mounted events, skipping relay backfill (local counts kept)",
            parsed.len()
        );
        return;
    }

    if let Ok(counts) = fetch_interaction_counts_batch_micro(parsed, Duration::from_secs(5)).await
    {
        let registry = INTERACTION_REGISTRY.resolve();
        for (id, counts) in counts {
            registry.insert_entry(id, counts);
        }
    }
}

#[component]
pub fn GlobalInteractionProcessor() -> Element {
    use_future(move || async move {
        // Event-driven drain with 250ms batching debounce instead of a 300ms busy loop.
        loop {
            if INTERACTION_QUEUE.peek().is_empty() {
                INTERACTION_NOTIFY.notified().await;
            }
            crate::platform::timer::sleep_ms(250).await;
            process_interaction_queue().await;
        }
    });

    rsx! {}
}

#[component]
pub fn UseGlobalInteraction(event_id: String) -> Element {
    let event_id_drop = event_id.clone();
    use_hook(move || {
        enqueue_interaction_fetch(&event_id);
    });
    use_drop(move || {
        remove_from_interaction_queue(&event_id_drop);
    });

    rsx! {}
}
