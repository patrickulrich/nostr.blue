#![cfg_attr(not(feature = "web"), allow(dead_code))]

use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use std::rc::Rc;

// --- Page-wake staleness epochs -----------------------------------------
//
// A Home page left open stops receiving realtime events once the browser
// kills its idle WebSockets — and on web (WASM) the SDK cannot ping to
// notice (`PingTracker` is a stub on wasm32), so a socket dropped without
// a close frame (OS sleep, NAT timeout) looks `Connected` forever. The
// feed pipeline is epoch-driven and nothing re-runs on an already-loaded
// page, so returning to a stale Home never re-checked for new posts on
// its own (the manual refresh button was the only recovery).
//
// The wake trigger (installed in `Home`, web-gated) turns "user came back
// and the feed top is stale" into a new unattended epoch: the existing
// cache-top partition buffers everything newer into the pending-posts
// banner (no viewport jump), the pool is revived
// (`relay::connection::revive_stale_pool`), and the realtime session
// re-keys with `since` = the rendered feed top so the missed backlog
// replays into the banner. Native builds skip the listeners (real WS
// pings make zombie sockets unlikely there) but keep the epoch plumbing.
//
// Three signals feed the trigger: visibilitychange (tab switch), window
// focus, and a freeze-detection poll (timer drift: a 30s sleep that took
// ≥5min of wall clock proves the tab was suspended).

/// Rendered-feed staleness required before a page wake may re-epoch:
/// a fresher feed means realtime is alive and an epoch would be pure churn.
pub(super) const WAKE_FEED_STALE_SECS: u64 = 180;

/// Minimum spacing between wake epochs. Absorbs quick tab switching so a
/// stale-but-quiet feed (no new posts to find) doesn't re-epoch on every
/// focus flick — the grace-window idea.
pub(super) const WAKE_MIN_INTERVAL_SECS: u64 = 60;

/// Safety-net poll interval for the freeze-detection wake check: covers
/// OS-sleep-with-visible-tab, where `visibilitychange` never fires.
pub(super) const WAKE_POLL_INTERVAL_MS: u32 = 30_000;

/// Wall-clock elapsed across one poll sleep that proves the tab was
/// frozen/suspended (OS sleep with the tab visible).
pub(super) const WAKE_FREEZE_MIN_ELAPSED_MS: u64 = 300_000;

/// Pure decision for the freeze-detection poll: did this tick's
/// wall-clock elapsed prove the tab was frozen?
pub(super) fn poll_drift_indicates_freeze(elapsed_ms: u64) -> bool {
    elapsed_ms >= WAKE_FREEZE_MIN_ELAPSED_MS
}

/// Pure decision for the page-wake path: should the just-returned-to page
/// run a staleness epoch? Requires the document to be visible, a rendered
/// feed top staler than [`WAKE_FEED_STALE_SECS`], and at least
/// `min_interval_secs` (see [`wake_min_interval`]) since the last accepted wake.
pub(super) fn should_wake_reload(
    is_hidden_now: bool,
    feed_top_age_secs: Option<u64>,
    now: u64,
    last_wake_bumped: u64,
    min_interval_secs: u64,
) -> bool {
    if is_hidden_now {
        return false;
    }
    let Some(age) = feed_top_age_secs else {
        return false;
    };
    if age < WAKE_FEED_STALE_SECS {
        return false;
    }
    if last_wake_bumped > 0 && now.saturating_sub(last_wake_bumped) < min_interval_secs {
        return false;
    }
    true
}

/// Minimum spacing between wake epochs after `streak` consecutive
/// unproductive ones (epochs after which the feed top never moved).
pub(super) fn wake_min_interval(unproductive_streak: u32) -> u64 {
    match unproductive_streak {
        0 | 1 => WAKE_MIN_INTERVAL_SECS,
        2 | 3 => 5 * 60,
        _ => 15 * 60,
    }
}

/// Timestamp of the rendered feed's newest item (`None` when nothing rendered).
pub(super) fn feed_top_timestamp(feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>) -> Option<u64> {
    match &*feed_state.peek() {
        DataState::Loaded(items) => items.first().map(|i| i.sort_timestamp().as_secs()),
        _ => None,
    }
}

/// `document.hidden()` — `false` when unknown (act, don't stall the wake).
#[cfg(feature = "web")]
pub(super) fn document_is_hidden() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .map(|d| d.hidden())
        .unwrap_or(false)
}

/// Timestamp of the newest item across both the rendered feed and buffered
/// pending posts (`None` when nothing has rendered yet).
pub(super) fn effective_top_timestamp(
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pending_posts: Signal<Vec<FeedItem>>,
) -> Option<u64> {
    let rendered = feed_top_timestamp(feed_state);
    let pending = pending_posts
        .peek()
        .iter()
        .map(|i| i.sort_timestamp().as_secs())
        .max();
    match (rendered, pending) {
        (Some(r), Some(p)) => Some(r.max(p)),
        (Some(only), None) => Some(only),
        (None, _) => None,
    }
}

/// Shared wake gate for the JS listeners and the safety-net poll: bump
/// `wake_trigger` (a main-load-effect epoch source) when the return-to-page
/// conditions hold.
#[cfg(feature = "web")]
#[allow(clippy::too_many_arguments)]
pub(super) fn attempt_wake_reload(
    source: &str,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pending_posts: Signal<Vec<FeedItem>>,
    mut wake_trigger: Signal<u32>,
    mut wake_last_bumped: Signal<u64>,
    mut wake_streak: Signal<u32>,
    mut wake_top_at_bump: Signal<Option<u64>>,
) {
    let now = crate::platform::timestamp::now_secs();
    let top_now = effective_top_timestamp(feed_state, pending_posts);
    let age = top_now.map(|top| now.saturating_sub(top));
    if !should_wake_reload(
        document_is_hidden(),
        age,
        now,
        *wake_last_bumped.peek(),
        wake_min_interval(*wake_streak.peek()),
    ) {
        return;
    }
    let next_streak = match (top_now, *wake_top_at_bump.peek()) {
        (Some(top), Some(prev)) if top == prev => (*wake_streak.peek()).saturating_add(1),
        _ => 0,
    };
    *wake_streak.write() = next_streak;
    *wake_top_at_bump.write() = top_now;
    *wake_last_bumped.write() = now;
    let next = wake_trigger.peek().wrapping_add(1);
    wake_trigger.set(next);
    log::info!(
        "Page wake ({source}): feed top age {:?}s exceeds {}s — running staleness epoch (unproductive streak {next_streak}, next min interval {}s)",
        age,
        WAKE_FEED_STALE_SECS,
        wake_min_interval(next_streak)
    );
}
