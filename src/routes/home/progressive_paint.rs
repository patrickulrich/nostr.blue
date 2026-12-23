use crate::hooks::use_stale_guard::StaleGuard;
use crate::feeds::cache as feed_cache;
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::EventId;
use std::rc::Rc;

/// Paint-large-batches-progressively: cards to render in the FIRST turn of
/// a feed epoch. Full-feed first turns measured 1010-1212ms (phase 1); a
/// prefix keeps the first paint interactive and the remainder lands on the
/// next task turn.
pub(super) const PROGRESSIVE_FIRST_PAINT_CARDS: usize = 15;

/// Only split batches at least this large — smaller ones fit one frame.
pub(super) const PROGRESSIVE_MIN_BATCH: usize = 30;

/// Trailing-debounce window for the idle-deferred pagination count flush.
pub(super) const COUNT_FLUSH_DEBOUNCE_MS: u32 = 1_500;

/// Maximum anchors per flush round.
pub(super) const COUNT_FLUSH_MAX_ANCHORS: usize = 50;

/// Failure backoff ceiling for the idle-deferred count flush.
pub(super) const COUNT_FLUSH_MAX_BACKOFF_MS: u32 = 30_000;

/// Single-flight gate for the flush rounds.
pub(super) static COUNT_FLUSH_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// FIFO enqueue with dedup for the idle-deferred count queue.
pub(super) fn enqueue_count_anchors(
    queue: &mut Signal<Vec<EventId>>,
    ids: impl IntoIterator<Item = EventId>,
) {
    let mut q = queue.write();
    for id in ids {
        if !q.contains(&id) {
            q.push(id);
        }
    }
}

/// The currently rendered feed items (empty when not `Loaded`).
pub(super) fn rendered_feed_snapshot(
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
) -> Vec<FeedItem> {
    match &*feed_state.peek() {
        DataState::Loaded(items) => items.to_vec(),
        _ => Vec::new(),
    }
}

/// Write `items` as the feed, then measure the render turn the write
/// costs ([`probe_render_turn`]).
pub(super) fn paint_feed(
    feed_state: &mut Signal<DataState<Rc<Vec<FeedItem>>>>,
    items: Vec<FeedItem>,
) {
    let count = items.len();
    {
        let _span = crate::platform::perf::begin("feed_flush");
        feed_state.set(DataState::Loaded(Rc::new(items)));
    }
    probe_render_turn(count);
}

/// How a chunk of a batch joins the list that is live when it lands.
pub(super) type Join = fn(Vec<FeedItem>, Vec<FeedItem>) -> Vec<FeedItem>;

/// A chunk merged into whatever is live (realtime items may have landed
/// between the writes). Uncapped: pagination never drops the tail.
pub(super) fn merge_onto_feed(live: Vec<FeedItem>, chunk: Vec<FeedItem>) -> Vec<FeedItem> {
    feed_cache::merge_feed_items(live, chunk)
}

/// Engagement-ordered variant of [`merge_onto_feed`].
pub(super) fn merge_onto_feed_engagement(
    live: Vec<FeedItem>,
    chunk: Vec<FeedItem>,
) -> Vec<FeedItem> {
    feed_cache::merge_feed_items_ordered(
        live,
        chunk,
        crate::feeds::definition::FeedSortOrder::Engagement,
    )
}

/// A chunk of accepted banner posts inserted, and the list capped: the
/// oldest tail is dropped only here (the user is at the top by definition
/// of accepting the pill), never during pagination.
pub(super) fn accept_into_feed(live: Vec<FeedItem>, chunk: Vec<FeedItem>) -> Vec<FeedItem> {
    let mut list = crate::feeds::list::FeedList::from_sorted_items(live);
    list.insert_batch(chunk);
    list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
    list.into_items()
}

/// Engagement-ordered variant of [`accept_into_feed`].
pub(super) fn accept_into_feed_engagement(
    live: Vec<FeedItem>,
    chunk: Vec<FeedItem>,
) -> Vec<FeedItem> {
    let mut list = crate::feeds::list::FeedList::from_sorted_items(live);
    list.insert_batch_with_sort(chunk, crate::feeds::definition::FeedSortOrder::Engagement);
    list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
    list.into_items()
}

pub(super) fn merge_join_for(sort_order: crate::feeds::definition::FeedSortOrder) -> Join {
    match sort_order {
        crate::feeds::definition::FeedSortOrder::Chronological => merge_onto_feed,
        crate::feeds::definition::FeedSortOrder::Engagement => merge_onto_feed_engagement,
    }
}

pub(super) fn accept_join_for(sort_order: crate::feeds::definition::FeedSortOrder) -> Join {
    match sort_order {
        crate::feeds::definition::FeedSortOrder::Chronological => accept_into_feed,
        crate::feeds::definition::FeedSortOrder::Engagement => accept_into_feed_engagement,
    }
}

/// Land the rest of a batch across task turns, `chunk_size` at a time and
/// a paint opportunity between the writes (dioxus renders synchronously on
/// the wasm thread).
fn paint_chunks_later(
    mut feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    feed_reset_generation: StaleGuard,
    generation_at_write: u64,
    mut remaining: Vec<FeedItem>,
    chunk_size: usize,
    join: Join,
    aborted: &'static str,
) {
    spawn(async move {
        while !remaining.is_empty() {
            crate::platform::timer::sleep_ms(0).await;
            if feed_reset_generation.current() != generation_at_write {
                log::debug!("{aborted}");
                return;
            }
            let take = chunk_size.min(remaining.len());
            let chunk: Vec<FeedItem> = remaining.drain(..take).collect();
            let live = rendered_feed_snapshot(feed_state);
            paint_feed(&mut feed_state, join(live, chunk));
        }
    });
}

/// Show `items` as the feed. On the transition into `Loaded` with a batch
/// big enough to blow the frame budget in one render turn, only the first
/// screen lands now and the rest one task turn later, merged into whatever
/// arrived meanwhile.
pub(super) fn set_loaded_with_probe(
    feed_state: &mut Signal<DataState<Rc<Vec<FeedItem>>>>,
    feed_reset_generation: StaleGuard,
    items: Vec<FeedItem>,
) {
    let already_loaded = matches!(&*feed_state.peek(), DataState::Loaded(_));
    if !already_loaded && items.len() >= PROGRESSIVE_MIN_BATCH {
        let mut head = items;
        let tail = head.split_off(PROGRESSIVE_FIRST_PAINT_CARDS);
        let generation_at_write = feed_reset_generation.current();
        paint_feed(feed_state, head);
        paint_chunks_later(
            *feed_state,
            feed_reset_generation,
            generation_at_write,
            tail,
            usize::MAX,
            merge_onto_feed,
            "Progressive paint tail skipped: feed epoch changed",
        );
        return;
    }
    paint_feed(feed_state, items);
}

/// Paint a batch of new items onto the live list in progressive chunks.
pub(super) fn paint_items_progressively(
    feed_state: &mut Signal<DataState<Rc<Vec<FeedItem>>>>,
    feed_reset_generation: StaleGuard,
    mut batch: Vec<FeedItem>,
    join: Join,
) {
    let take = PROGRESSIVE_FIRST_PAINT_CARDS.min(batch.len());
    let first: Vec<FeedItem> = batch.drain(..take).collect();
    let generation_at_write = feed_reset_generation.current();
    let live = rendered_feed_snapshot(*feed_state);
    paint_feed(feed_state, join(live, first));
    if batch.is_empty() {
        return;
    }
    paint_chunks_later(
        *feed_state,
        feed_reset_generation,
        generation_at_write,
        batch,
        PROGRESSIVE_FIRST_PAINT_CARDS,
        join,
        "Chunked paint aborted: feed epoch changed",
    );
}

/// Measure the render turn triggered by the signal write that just ran.
fn probe_render_turn(cards: usize) {
    let started = universal_time::Instant::now();
    spawn(async move {
        crate::platform::timer::sleep_ms(0).await;
        let lag = started.elapsed();
        if lag.as_millis() > 300 {
            let (open, prev) = crate::platform::perf::snapshot();
            let concurrent = if open.is_empty() {
                String::new()
            } else {
                let spans: Vec<String> = open
                    .iter()
                    .map(|(op, age)| format!("{op}:{:.1}s", age.as_secs_f64()))
                    .collect();
                format!(" | concurrent: {}", spans.join(", "))
            };
            let last = match prev {
                Some((op, dur)) => format!(" | last: {op}:{:.0}ms", dur.as_secs_f64() * 1000.0),
                None => String::new(),
            };
            log::warn!(
                "FEED RENDER TURN: {}ms ({} cards){}{last}",
                lag.as_millis(),
                cards,
                concurrent
            );
        }
    });
}
