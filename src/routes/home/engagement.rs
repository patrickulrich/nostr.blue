use crate::hooks::use_stale_guard::StaleGuard;
use crate::services::aggregation::{
    fetch_interaction_counts_batch_first_load, fetch_local_db_counts,
    flush_paginated_interaction_counts, stream_interaction_counts_global, InteractionStreamHandle,
    COUNTS_FIRST_LOAD_BACKFILL,
};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// Maximum number of feed event anchors tracked by Home's live interaction
/// subscription at once (keeps boot & pagination interaction REQs bounded).
pub const MAX_LIVE_INTERACTION_ANCHORS: usize = 50;

/// Cheap interactions path: paint local-DB counts instantly, then start
/// the live interaction stream (and, only when
/// [`COUNTS_FIRST_LOAD_BACKFILL`] is re-enabled, the bounded first-load
/// backfill before it).
///
/// This used to branch on `is_first_load` into a full negentropy counts
/// sync (`sync_interaction_counts`) for "refresh" loads — but that branch
/// was dead code until the settle pass existed: the epoch reset always
/// resets `interactions_loaded`, so every epoch spawn computed
/// `is_first_load=true`. When the settle pass became the first caller to
/// reach the sync it caused a ~12s main-thread ingest stall (every
/// reconciled event parses + verifies inline on the wasm UI thread —
/// `verify_and_cache` in the SDK relay handler). The settle pass now
/// enqueues its rendered delta into the idle-deferred count queue
/// (`pending_count_flush` in the home feed) instead of re-running this
/// pipeline.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_and_stream_interactions(
    feed_items: &[FeedItem],
    stale: StaleGuard,
    token: u64,
    mut interactions_loaded: Signal<bool>,
    mut interaction_stream_handle: Signal<Option<InteractionStreamHandle>>,
    force_engagement_backfill: bool,
    on_counts_ready: Option<Rc<dyn Fn()>>,
) {
    let event_ids: Vec<_> = feed_items
        .iter()
        .take(MAX_LIVE_INTERACTION_ANCHORS)
        .map(|item| item.event().id)
        .collect();
    if event_ids.is_empty() {
        interactions_loaded.set(true);
        return;
    }

    let local_counts = fetch_local_db_counts(&event_ids).await;
    if !local_counts.is_empty() && !stale.is_stale(token) {
        crate::hooks::merge_global_interactions_batch(&local_counts);
        if let Some(ref cb) = on_counts_ready {
            cb();
        }
    }

    let counts = if force_engagement_backfill {
        flush_paginated_interaction_counts(event_ids.clone(), Duration::from_secs(5)).await
    } else if COUNTS_FIRST_LOAD_BACKFILL {
        crate::platform::timer::sleep_ms(3000).await;
        if stale.is_stale(token) {
            log::debug!("Interaction backfill skipped: stale during stagger");
            return;
        }
        fetch_interaction_counts_batch_first_load(event_ids.clone(), Duration::from_secs(5)).await
    } else {
        Ok(HashMap::new())
    };
    if stale.is_stale(token) {
        return;
    }
    if let Ok(counts) = counts {
        if !counts.is_empty() {
            crate::hooks::merge_global_interactions_batch(&counts);
            if let Some(ref cb) = on_counts_ready {
                cb();
            }
        }
        interactions_loaded.set(true);
        match stream_interaction_counts_global(event_ids.clone(), Some(600)).await {
            Ok(handle) => {
                if stale.is_stale(token) {
                    log::debug!("Discarding stale interaction stream handle");
                    handle.unsubscribe().await;
                    return;
                }
                interaction_stream_handle.set(Some(handle));
            }
            Err(e) => {
                log::error!(
                    "Failed to start interaction stream: {} (event_count={})",
                    e,
                    event_ids.len(),
                );
            }
        }
    }
}

/// Re-arm Home's live interaction stream if the previous 10-minute stream
/// expired while the user stayed on Home, or when pagination has grown the
/// feed by at least 15 events beyond what the active stream tracks.
pub async fn rearm_interaction_stream_if_needed(
    feed_items: &[FeedItem],
    stale: StaleGuard,
    token: u64,
    mut interaction_stream_handle: Signal<Option<InteractionStreamHandle>>,
) {
    if feed_items.is_empty() || stale.is_stale(token) {
        return;
    }
    let desired_ids: Vec<_> = feed_items
        .iter()
        .take(MAX_LIVE_INTERACTION_ANCHORS)
        .map(|item| item.event().id)
        .collect();
    let needs_rearm = {
        let guard = interaction_stream_handle.peek();
        match guard.as_ref() {
            None => true,
            Some(handle) => {
                !handle.is_alive() || desired_ids.len() >= handle.tracked_count().saturating_add(15)
            }
        }
    };
    if !needs_rearm {
        return;
    }
    match stream_interaction_counts_global(desired_ids, Some(600)).await {
        Ok(handle) => {
            if stale.is_stale(token) {
                handle.unsubscribe().await;
                return;
            }
            let old = interaction_stream_handle.write().replace(handle);
            if let Some(prev) = old {
                prev.unsubscribe().await;
            }
        }
        Err(e) => {
            log::debug!("Interaction stream re-arm skipped/failed: {e}");
        }
    }
}
