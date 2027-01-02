use crate::services::interaction_counts::InteractionCounts;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use std::collections::HashSet;
use std::sync::LazyLock;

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

/// Untracked lookup for non-reactive async/store paths.
pub fn peek_global_interaction(event_id: &str) -> Option<InteractionCounts> {
    dioxus::core::Runtime::try_current()?;
    INTERACTION_REGISTRY
        .resolve()
        .peek_entry(&event_id.to_string())
}

/// Monotonically merge a single event's counts into `INTERACTION_REGISTRY`,
/// dirtying ONLY that event's O(1) hashed child selector.
pub fn merge_global_interaction_max(event_id: &str, counts: &InteractionCounts) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let registry = INTERACTION_REGISTRY.resolve();
    let key = event_id.to_string();
    let mut merged = registry.peek_entry(&key).unwrap_or_default();
    merged.merge_max(counts);
    registry.insert_entry(key, merged);
}

/// Monotonically merge a whole batch of interaction counts into `INTERACTION_REGISTRY`.
pub fn merge_global_interactions_batch(batch: &std::collections::HashMap<String, InteractionCounts>) {
    if dioxus::core::Runtime::try_current().is_none() || batch.is_empty() {
        return;
    }
    let registry = INTERACTION_REGISTRY.resolve();
    for (id, counts) in batch {
        let mut merged = registry.peek_entry(id).unwrap_or_default();
        merged.merge_max(counts);
        registry.insert_entry(id.clone(), merged);
    }
}

/// Apply an incremental streamed delta (plus optional current-user flags)
/// directly to `INTERACTION_REGISTRY`, returning the updated `InteractionCounts`.
/// Works even when L2 `COUNTS_CACHE` had no prior entry (fixing H-26).
#[allow(clippy::too_many_arguments)]
pub fn apply_global_interaction_delta(
    event_id: &str,
    delta: &InteractionCounts,
    kind: nostr::event::Kind,
    content: Option<&str>,
    is_current_user: bool,
    repost_event_id: Option<&str>,
    is_quote: bool,
    seed: Option<&InteractionCounts>,
) -> InteractionCounts {
    let key = event_id.to_string();
    let mut current = peek_global_interaction(event_id)
        .or_else(|| seed.cloned())
        .unwrap_or_default();
    current.add_counters(delta);
    if !is_quote && is_current_user {
        match kind {
            nostr::event::Kind::Reaction => {
                let c = content.unwrap_or("+");
                if c == "-" {
                    current.user_liked = Some(false);
                    current.user_reaction = None;
                    current.user_reaction_url = None;
                } else {
                    current.user_liked = Some(true);
                    current.user_reaction = Some(c.to_string());
                }
            }
            nostr::event::Kind::Repost | nostr::event::Kind::GenericRepost => {
                current.user_reposted = Some(true);
                if let Some(id) = repost_event_id {
                    current.user_repost_id = Some(id.to_string());
                }
            }
            nostr::event::Kind::ZapReceipt => {
                current.user_zapped = Some(true);
            }
            nostr::event::Kind::Custom(k)
                if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP
                    || k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP =>
            {
                current.user_zapped = Some(true);
            }
            nostr::event::Kind::Custom(k)
                if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP =>
            {
                current.user_scruple_tipped = Some(true);
            }
            nostr::event::Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
                current.user_bch_tipped = Some(true);
            }
            _ => {}
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        INTERACTION_REGISTRY
            .resolve()
            .insert_entry(key, current.clone());
    }
    current
}

/// Optimistically update the current user's reaction state inside
/// `INTERACTION_REGISTRY` so every mounted view of `event_id` stays in sync.
pub fn update_global_user_reaction(
    event_id: &str,
    liked: bool,
    like_count: usize,
    reaction: Option<String>,
    reaction_url: Option<String>,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let registry = INTERACTION_REGISTRY.resolve();
    let key = event_id.to_string();
    let mut current = registry.peek_entry(&key).unwrap_or_default();
    current.likes = like_count;
    current.user_liked = Some(liked);
    current.user_reaction = reaction;
    current.user_reaction_url = reaction_url;
    registry.insert_entry(key, current);
}

/// Optimistically update the current user's repost state inside
/// `INTERACTION_REGISTRY` so undo-repost and counts survive registry flushes
/// and virtual-window remounts.
pub fn update_global_user_repost(
    event_id: &str,
    reposted: bool,
    repost_count: usize,
    repost_id: Option<String>,
) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let registry = INTERACTION_REGISTRY.resolve();
    let key = event_id.to_string();
    let mut current = registry.peek_entry(&key).unwrap_or_default();
    current.reposts = repost_count;
    current.user_reposted = Some(reposted);
    current.user_repost_id = repost_id;
    registry.insert_entry(key, current);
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

/// Clear cached per-event interactions and queued IDs (e.g. on logout so
/// `user_reposted` / `user_zapped` flags and stale queued IDs never leak across accounts).
pub fn clear_global_interactions() {
    if dioxus::core::Runtime::try_current().is_some() {
        INTERACTION_QUEUE.write().clear();
        INTERACTION_REGISTRY.resolve().clear_entries();
    }
}

pub async fn process_interaction_queue() {
    let session_gen = crate::stores::auth_store::session_generation();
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

    let Some(port) = crate::lifecycle::engagement_port() else {
        return;
    };
    let local_counts = port.fetch_local_db_counts(parsed.clone()).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    if !local_counts.is_empty() {
        merge_global_interactions_batch(&local_counts);
    }

    if parsed.len() >= LARGE_INTERACTION_BATCH_SKIP {
        log::info!(
            "Interaction processor: {} mounted events, skipping relay backfill (local counts kept)",
            parsed.len()
        );
        return;
    }

    if let Ok(counts) = port.fetch_interaction_counts_batch_micro(parsed, 5).await
        && crate::stores::auth_store::session_current(session_gen)
    {
        merge_global_interactions_batch(&counts);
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
            crate::stores::subscription_coordinator::wait_until_coalescers_active().await;
            crate::platform::timer::sleep_ms(250).await;
            process_interaction_queue().await;
        }
    });

    rsx! {}
}

#[component]
pub fn UseGlobalInteraction(event_id: String) -> Element {
    let mut active_id = use_signal(String::new);
    use_effect(use_reactive(&event_id, move |next_id: String| {
        let prev = active_id.peek().clone();
        if prev != next_id {
            if !prev.is_empty() {
                remove_from_interaction_queue(&prev);
            }
            active_id.set(next_id.clone());
            enqueue_interaction_fetch(&next_id);
        }
    }));
    use_drop(move || {
        let cur = active_id.peek().clone();
        if !cur.is_empty() {
            remove_from_interaction_queue(&cur);
        }
    });

    rsx! {}
}
