use crate::error::NostrBlueError;
use crate::feeds::cache as feed_cache;
use crate::feeds::definition::FeedSortOrder;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::feed_loaders::{
    following_authors, load_following_feed, load_following_feed_per_relay,
    load_following_with_replies, load_following_with_replies_per_relay, load_paginated_global_feed,
    load_people_list_feed, load_people_list_feed_per_relay, load_relay_feed,
    merge_paginated_feed_items_ordered, prefetch_author_metadata, FeedPage, PerRelayPage,
    PAGINATION_LIMIT,
};
use crate::routes::home::progressive_paint::{
    enqueue_count_anchors, paint_feed, COUNT_FLUSH_DEBOUNCE_MS, COUNT_FLUSH_GATE,
    COUNT_FLUSH_MAX_ANCHORS, COUNT_FLUSH_MAX_BACKOFF_MS,
};
use crate::routes::home::types::FeedType;
use crate::stores::nostr_client;
use crate::utils::list_encryption::get_all_list_members;
use crate::utils::pagination::{BackwardPageCursor, RelayCursorSet};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, PublicKey};
use std::collections::HashSet;
use std::rc::Rc;

/// Number of items revealed from `buffered_older` into `feed_state` per
/// infinite-scroll trigger (small enough to paint smoothly in one frame).
pub(super) const PAGE_REVEAL_SIZE: usize = 20;

/// When `buffered_older` drops at or below this watermark, kick off a silent
/// background prefetch so the next scroll reveal stays 0ms.
pub(super) const PREFETCH_LOW_WATERMARK: usize = 20;

/// Minimum revealed batch size considered sufficient to push the sentinel out
/// of the infinite-scroll margin without immediately triggering a foreground
/// follow-up network fetch.
const STUB_REVEAL_THRESHOLD: usize = 10;

/// Effective `has_more` invariant: pagination remains active while either
/// relays are not yet exhausted OR `buffered_older` still holds unrevealed
/// items (prevents stranding buffered items when background prefetch hits
/// relay exhaustion).
pub(super) fn compute_has_more(relays_exhausted: bool, buffered_len: usize) -> bool {
    !relays_exhausted || buffered_len > 0
}

/// Merge `buffered` and `incoming` under `sort_order`, drop items already in
/// `existing_ids`, and split into `(to_reveal_now, remaining_buffered)` where
/// `to_reveal_now.len() <= reveal_size`.
pub(super) fn split_reveal_batch(
    buffered: Vec<FeedItem>,
    incoming: Vec<FeedItem>,
    existing_ids: &HashSet<EventId>,
    reveal_size: usize,
    sort_order: FeedSortOrder,
) -> (Vec<FeedItem>, Vec<FeedItem>) {
    let mut pool: Vec<FeedItem> = feed_cache::merge_feed_items_ordered(buffered, incoming, sort_order)
        .into_iter()
        .filter(|item| !existing_ids.contains(&item.event().id))
        .collect();
    if pool.len() <= reveal_size {
        return (pool, Vec::new());
    }
    let remaining = pool.split_off(reveal_size);
    (pool, remaining)
}

/// Phase-1 union page for any feed type: one global `until` for the
/// whole relay union. Used for Global (DB-merge), RelayFeed, and Custom pages,
/// and as the fallback when the Phase-2 per-relay path fails before
/// issuing pages.
async fn union_page_for_feed(
    feed_type: &FeedType,
    until: Option<u64>,
    open_wot_only: bool,
) -> Result<FeedPage, NostrBlueError> {
    match feed_type {
        FeedType::Following => match load_following_feed(until, None, 0).await {
            Ok((page, false)) => Ok(page),
            Ok((_, true)) => Err(NostrBlueError::Other(
                "Contact fetch failed during pagination".to_string(),
            )),
            Err(e) => Err(e),
        },
        FeedType::FollowingWithReplies => match load_following_with_replies(until, None, 0).await {
            Ok((page, false)) => Ok(page),
            Ok((_, true)) => Err(NostrBlueError::Other(
                "Contact fetch failed during pagination".to_string(),
            )),
            Err(e) => Err(e),
        },
        FeedType::Global => load_paginated_global_feed(until, open_wot_only).await,
        FeedType::PeopleList(list) => load_people_list_feed(list, until, None, 0).await,
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            load_relay_feed(feed_type.relay_urls(), until, None, 0, open_wot_only).await
        }
        FeedType::Custom(def) => {
            let page = crate::feeds::planner::fetch_custom_feed_page(def, until, PAGINATION_LIMIT)
                .await
                .map_err(NostrBlueError::Other)?;
            Ok(FeedPage {
                raw_count: page.raw_count,
                items: page.items,
                raw_floor: page.raw_floor,
                added_relays: page.added_relays,
            })
        }
    }
}

/// Shared signal bundle for Home pagination & background prefetching.
#[derive(Clone, Copy)]
pub(super) struct HomePaginationCtx {
    pub(super) feed_type: Signal<FeedType>,
    pub(super) open_feed_wot_only: Signal<bool>,
    pub(super) feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pub(super) pending_posts: Signal<Vec<FeedItem>>,
    pub(super) buffered_older: Signal<Vec<FeedItem>>,
    pub(super) relays_exhausted: Signal<bool>,
    pub(super) prefetch_in_flight: Signal<bool>,
    pub(super) pending_reveal_after_prefetch: Signal<bool>,
    pub(super) initial_epoch_ready: Signal<bool>,
    pub(super) has_more: Signal<bool>,
    pub(super) oldest_timestamp: Signal<Option<u64>>,
    pub(super) backward_cursor: Signal<BackwardPageCursor>,
    pub(super) relay_cursors: Signal<RelayCursorSet>,
    pub(super) pending_count_flush: Signal<Vec<EventId>>,
    pub(super) count_flush_nonce: StaleGuard,
    pub(super) pagination_loading: Signal<bool>,
    pub(super) pagination_error: Signal<Option<String>>,
    pub(super) stale: StaleGuard,
    pub(super) page_guard: StaleGuard,
    pub(super) relay_feed_ephemeral_urls: Signal<Vec<String>>,
}

/// Pop up to `PAGE_REVEAL_SIZE` items from `ctx.buffered_older`, merge-append
/// them into `ctx.feed_state` in a single write (never inserting strictly-newer
/// items above the top of a chronological feed), and kick off profile + count
/// hydration strictly for the newly revealed items.
///
/// Returns `(revealed_count, remaining_buffer_len)`.
fn reveal_from_buffer(
    mut ctx: HomePaginationCtx,
    sort_order: FeedSortOrder,
    preserve_dvm_rank: bool,
) -> (usize, usize) {
    let buffered = std::mem::take(&mut *ctx.buffered_older.write());
    if buffered.is_empty() {
        return (0, 0);
    }

    let current_vec = match &*ctx.feed_state.peek() {
        DataState::Loaded(current) => current.to_vec(),
        _ => {
            ctx.buffered_older.set(buffered);
            return (0, ctx.buffered_older.peek().len());
        }
    };
    let existing_ids: HashSet<EventId> = current_vec.iter().map(|i| i.event().id).collect();
    let (revealed, remaining) = if preserve_dvm_rank {
        let mut pool: Vec<FeedItem> = buffered
            .into_iter()
            .filter(|item| !existing_ids.contains(&item.event().id))
            .collect();
        if pool.len() <= PAGE_REVEAL_SIZE {
            (pool, Vec::new())
        } else {
            let rem = pool.split_off(PAGE_REVEAL_SIZE);
            (pool, rem)
        }
    } else {
        split_reveal_batch(
            buffered,
            Vec::new(),
            &existing_ids,
            PAGE_REVEAL_SIZE,
            sort_order,
        )
    };
    let remaining_len = remaining.len();
    ctx.buffered_older.set(remaining);

    if revealed.is_empty() {
        return (0, remaining_len);
    }

    // For chronological feeds, guard against a late sparse-relay item sorting
    // strictly above the rendered top (route strictly-newer items to
    // `pending_posts` instead of shifting the viewport).
    let to_append = if sort_order == FeedSortOrder::Chronological && !preserve_dvm_rank {
        let top_ts = current_vec.first().map(|i| i.sort_timestamp().as_secs());
        let (strictly_newer, older_or_equal) =
            crate::feeds::list::partition_by_cache_top(revealed, top_ts);
        if !strictly_newer.is_empty() {
            let existing_pending: HashSet<EventId> =
                ctx.pending_posts.peek().iter().map(|i| i.event().id).collect();
            let fresh_pending: Vec<FeedItem> = strictly_newer
                .into_iter()
                .filter(|i| !existing_pending.contains(&i.event().id))
                .collect();
            if !fresh_pending.is_empty() {
                ctx.pending_posts.write().extend(fresh_pending);
            }
        }
        older_or_equal
    } else {
        revealed
    };

    if to_append.is_empty() {
        return (0, remaining_len);
    }

    let (updated, unique_items, existing_mutated) = if preserve_dvm_rank {
        let unique: Vec<FeedItem> = to_append
            .into_iter()
            .filter(|i| !existing_ids.contains(&i.event().id))
            .collect();
        let mut combined = current_vec;
        combined.extend(unique.iter().cloned());
        (combined, unique, false)
    } else {
        let (u, uniq, mutated, _merge_cursor) =
            merge_paginated_feed_items_ordered(current_vec, to_append, sort_order);
        (u, uniq, mutated)
    };
    let revealed_count = unique_items.len();

    if revealed_count > 0 || existing_mutated {
        paint_feed(&mut ctx.feed_state, updated);
    }
    if revealed_count > 0 {
        let prefetch_items = unique_items.clone();
        spawn(async move {
            prefetch_author_metadata(&prefetch_items).await;
        });
        let count_ids: Vec<EventId> = unique_items.iter().map(|item| item.event().id).collect();
        enqueue_count_anchors(&mut ctx.pending_count_flush, count_ids);
        ctx.count_flush_nonce.bump();
    }

    (revealed_count, remaining_len)
}

/// Spawn one adaptive network pagination fetch into `buffered_older` (shared
/// between foreground cold-path loads and silent background prefetches).
///
/// When `reveal_on_finish` is `false` (silent background prefetch), `feed_state`
/// is NEVER mutated on completion unless the user caught up while the fetch was
/// in flight (setting `pending_reveal_after_prefetch = true`).
fn spawn_network_page_fetch(mut ctx: HomePaginationCtx, reveal_on_finish: bool) {
    if *ctx.prefetch_in_flight.peek() || *ctx.relays_exhausted.peek() {
        return;
    }
    ctx.prefetch_in_flight.set(true);
    if reveal_on_finish {
        ctx.pagination_loading.set(true);
        ctx.pagination_error.set(None);
        ctx.pending_reveal_after_prefetch.set(true);
    }

    let stale_guard = ctx.stale;
    let token = stale_guard.current();
    let page_guard = ctx.page_guard;
    let page_token = page_guard.bump();

    spawn(async move {
        // Watchdog protects foreground loads (or background prefetches that a
        // fast scroller subsequently joined) from hanging forever.
        {
            let mut watchdog_loading = ctx.pagination_loading;
            let mut watchdog_prefetch = ctx.prefetch_in_flight;
            let mut watchdog_pending_reveal = ctx.pending_reveal_after_prefetch;
            let mut watchdog_error = ctx.pagination_error;
            spawn(async move {
                crate::platform::timer::sleep_ms(30_000).await;
                if !stale_guard.is_stale(token)
                    && !page_guard.is_stale(page_token)
                    && (*watchdog_loading.peek() || *watchdog_prefetch.peek())
                {
                    log::warn!(
                        "load_more timed out after 30s, retiring page token and resetting pagination flags"
                    );
                    page_guard.bump();
                    let was_foreground =
                        *watchdog_loading.peek() || *watchdog_pending_reveal.peek();
                    watchdog_prefetch.set(false);
                    watchdog_pending_reveal.set(false);
                    if was_foreground {
                        watchdog_error
                            .set(Some("Loading older posts timed out.".to_string()));
                        watchdog_loading.set(false);
                    }
                }
            });
        }

        let until = *ctx.oldest_timestamp.peek();
        let current_feed_type = ctx.feed_type.peek().clone();
        let open_wot = *ctx.open_feed_wot_only.peek();
        let sort_order = current_feed_type.sort_order();
        let preserve_dvm_rank = current_feed_type.preserves_dvm_rank();
        log::info!(
            "Home network page fetch executing - until: {:?}, feed_type: {:?}, foreground: {}",
            until,
            current_feed_type,
            reveal_on_finish
        );

        enum PerRelayPlan {
            NotApplicable,
            Settled,
            Fetch {
                urls: Vec<nostr::types::url::RelayUrl>,
                targets: Vec<(nostr::types::url::RelayUrl, Vec<PublicKey>, Option<u64>)>,
                untils: Vec<(nostr::types::url::RelayUrl, Option<u64>)>,
            },
        }
        let plan = match &current_feed_type {
            FeedType::Following | FeedType::FollowingWithReplies | FeedType::PeopleList(_) => {
                match nostr_client::get_client() {
                    Some(client) => {
                        let (authors_res, is_primary) = match &current_feed_type {
                            FeedType::PeopleList(list) => (
                                get_all_list_members(&list.event)
                                    .await
                                    .map_err(|e| NostrBlueError::Other(e.to_string())),
                                false,
                            ),
                            _ => (following_authors().await, true),
                        };
                        match authors_res {
                            Ok(authors) if !authors.is_empty() => {
                                let outbox =
                                    crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                                        &client, &authors, is_primary,
                                    )
                                    .await;
                                let relay_assignments: Vec<(
                                    nostr::types::url::RelayUrl,
                                    Vec<PublicKey>,
                                )> = if !outbox.relay_authors.is_empty() {
                                    outbox.relay_authors
                                } else {
                                    nostr_client::connected_read_relay_urls(
                                        &client,
                                        "load_more_per_relay",
                                    )
                                    .await
                                    .into_iter()
                                    .map(|url| (url, authors.clone()))
                                    .collect()
                                };
                                if relay_assignments.is_empty() {
                                    PerRelayPlan::NotApplicable
                                } else {
                                    let re_armed = ctx.relay_cursors.write().rearm_retired(
                                        crate::platform::timestamp::now_secs(),
                                        crate::utils::pagination::STALL_RETIRE_COOLDOWN_SECS,
                                    );
                                    if re_armed > 0 {
                                        log::info!(
                                            "Re-admitted {re_armed} strike-out retired relay(s) after cooldown"
                                        );
                                    }
                                    let snapshot = ctx.relay_cursors.peek().clone();
                                    let urls: Vec<nostr::types::url::RelayUrl> = relay_assignments
                                        .iter()
                                        .map(|(url, _)| url.clone())
                                        .collect();
                                    let mut targets = Vec::new();
                                    let mut untils = Vec::new();
                                    for (url, assigned) in relay_assignments {
                                        if !snapshot.is_done(&url) {
                                            let u = snapshot.until_for(&url, until);
                                            untils.push((url.clone(), u));
                                            targets.push((url, assigned, u));
                                        }
                                    }
                                    if targets.is_empty() {
                                        PerRelayPlan::Settled
                                    } else {
                                        PerRelayPlan::Fetch {
                                            urls,
                                            targets,
                                            untils,
                                        }
                                    }
                                }
                            }
                            _ => PerRelayPlan::NotApplicable,
                        }
                    }
                    None => PerRelayPlan::NotApplicable,
                }
            }
            _ => PerRelayPlan::NotApplicable,
        };

        enum PageFetch {
            Union(Result<FeedPage, NostrBlueError>),
            PerRelay(
                Result<PerRelayPage, NostrBlueError>,
                Vec<nostr::types::url::RelayUrl>,
                Vec<(nostr::types::url::RelayUrl, Option<u64>)>,
            ),
            PreSettled,
        }
        let fetch: PageFetch = match plan {
            PerRelayPlan::NotApplicable => PageFetch::Union(
                union_page_for_feed(&current_feed_type, until, open_wot).await,
            ),
            PerRelayPlan::Settled => PageFetch::PreSettled,
            PerRelayPlan::Fetch {
                urls,
                targets,
                untils,
            } => {
                let loaded = match &current_feed_type {
                    FeedType::Following => load_following_feed_per_relay(&targets).await,
                    FeedType::FollowingWithReplies => {
                        load_following_with_replies_per_relay(&targets).await
                    }
                    FeedType::PeopleList(_) => load_people_list_feed_per_relay(&targets).await,
                    _ => unreachable!("per-relay plan is only built for author feeds"),
                };
                PageFetch::PerRelay(loaded, urls, untils)
            }
        };

        if stale_guard.is_stale(token) || page_guard.is_stale(page_token) {
            if let PageFetch::Union(Ok(ref page)) = fetch
                && !page.added_relays.is_empty()
                && let Some(client) = nostr_client::get_client()
            {
                for url in &page.added_relays {
                    let _ = client.remove_relay(url.as_str()).force().await;
                }
            }
            log::debug!(
                "Discarding stale pagination result (token {}, page_token {})",
                token,
                page_token
            );
            return;
        }

        let ingest_into_buffer = move |mut ctx: HomePaginationCtx,
                                       incoming_items: Vec<FeedItem>,
                                       now_exhausted: bool| {
            if now_exhausted {
                ctx.relays_exhausted.set(true);
            }
            if !incoming_items.is_empty() {
                let existing_ids: HashSet<EventId> = match &*ctx.feed_state.peek() {
                    DataState::Loaded(current) => current.iter().map(|i| i.event().id).collect(),
                    _ => HashSet::new(),
                };
                let existing_buf = std::mem::take(&mut *ctx.buffered_older.write());
                let combined: Vec<FeedItem> = if preserve_dvm_rank {
                    crate::routes::home::feed_epoch::merge_items_preserving_order(
                        existing_buf,
                        incoming_items,
                    )
                    .into_iter()
                    .filter(|i| !existing_ids.contains(&i.event().id))
                    .collect()
                } else {
                    feed_cache::merge_feed_items_ordered(existing_buf, incoming_items, sort_order)
                        .into_iter()
                        .filter(|i| !existing_ids.contains(&i.event().id))
                        .collect()
                };
                ctx.buffered_older.set(combined);
            }
            ctx.prefetch_in_flight.set(false);
            let should_reveal = *ctx.pending_reveal_after_prefetch.peek();
            if should_reveal {
                ctx.pending_reveal_after_prefetch.set(false);
                let (_revealed, _remaining) =
                    reveal_from_buffer(ctx, sort_order, preserve_dvm_rank);
                ctx.pagination_loading.set(false);
            }
            let remaining_len = ctx.buffered_older.peek().len();
            let exhausted = *ctx.relays_exhausted.peek();
            ctx.has_more.set(compute_has_more(exhausted, remaining_len));
        };

        let finish_union_page = move |mut ctx: HomePaginationCtx,
                                      page: FeedPage,
                                      request_bound: Option<u64>| {
            let at_limit = page.raw_count >= PAGINATION_LIMIT;
            let advanced = ctx
                .backward_cursor
                .write()
                .fold_page_with_density(page.raw_floor, request_bound, at_limit);
            let next_until = ctx.backward_cursor.peek().next_until();
            if !advanced {
                log::info!(
                    "Pagination window settled (floor: {:?}, bound: {:?}) — relays exhausted",
                    page.raw_floor,
                    request_bound,
                );
                ingest_into_buffer(ctx, page.items, true);
                return;
            }
            log::info!(
                "Pagination advanced: floor {:?} -> next until {:?}",
                page.raw_floor,
                next_until
            );
            ctx.oldest_timestamp.set(next_until);
            ingest_into_buffer(ctx, page.items, false);
        };

        let finish_error = move |mut ctx: HomePaginationCtx, err_msg: String| {
            ctx.prefetch_in_flight.set(false);
            let was_foreground =
                *ctx.pagination_loading.peek() || *ctx.pending_reveal_after_prefetch.peek();
            ctx.pending_reveal_after_prefetch.set(false);
            if was_foreground {
                ctx.pagination_error.set(Some(err_msg));
                ctx.pagination_loading.set(false);
            } else {
                log::debug!("Background prefetch failed silently: {}", err_msg);
            }
        };

        match fetch {
            PageFetch::PreSettled => {
                log::info!(
                    "Per-relay pagination settled before page issue (all live relays done)"
                );
                ingest_into_buffer(ctx, Vec::new(), true);
            }
            PageFetch::Union(result) => match result {
                Ok(mut page) => {
                    if !page.added_relays.is_empty() {
                        let mut newly_tracked = Vec::new();
                        {
                            let mut tracked = ctx.relay_feed_ephemeral_urls.write();
                            for url in std::mem::take(&mut page.added_relays) {
                                if !tracked.contains(&url) {
                                    newly_tracked.push(url.clone());
                                    tracked.push(url);
                                }
                            }
                        }
                        crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                    }
                    finish_union_page(ctx, page, until);
                }
                Err(e) => {
                    log::error!("Failed to load more events: {}", e);
                    finish_error(ctx, e.to_string());
                }
            },
            PageFetch::PerRelay(Ok(per_relay), urls, untils) => {
                let bounds: std::collections::HashMap<nostr::types::url::RelayUrl, Option<u64>> =
                    untils.into_iter().collect();
                let mut any_advanced = false;
                {
                    let mut cursors = ctx.relay_cursors.write();
                    let mut live = urls.clone();
                    live.extend(crate::stores::relay::refusal::recently_refused_urls());
                    live.sort_unstable();
                    live.dedup();
                    cursors.retain_live(&live);
                    for (url, floor, settled, handshake_slow, at_limit) in &per_relay.folds {
                        let bound = bounds.get(url).copied().flatten();
                        if cursors.fold_page_with_density(
                            url,
                            *floor,
                            bound,
                            *settled,
                            *handshake_slow,
                            *at_limit,
                        ) {
                            any_advanced = true;
                        }
                    }
                }
                let deepest = ctx.relay_cursors.peek().deepest_reached();
                let exhausted = ctx.relay_cursors.peek().exhausted(&urls);
                let done_count = ctx.relay_cursors.peek().done_count(&urls);
                log::info!(
                    "Per-relay page folded: advanced={}, done={}/{} relays, deepest reached: {:?}, exhausted: {}",
                    any_advanced,
                    done_count,
                    urls.len(),
                    deepest,
                    exhausted
                );
                if deepest.is_some() {
                    ctx.oldest_timestamp.set(deepest);
                }
                let now_exhausted = exhausted || per_relay.folds.is_empty();
                ingest_into_buffer(ctx, per_relay.page.items, now_exhausted);
            }
            PageFetch::PerRelay(Err(e), _urls, _untils) => {
                log::warn!(
                    "Per-relay pagination failed ({}); falling back to the union loader",
                    e
                );
                match union_page_for_feed(&current_feed_type, until, open_wot).await {
                    Ok(mut page) => {
                        if stale_guard.is_stale(token) || page_guard.is_stale(page_token) {
                            if !page.added_relays.is_empty()
                                && let Some(client) = nostr_client::get_client()
                            {
                                crate::stores::relay::room_relays::cleanup_room_relays(
                                    &client,
                                    &page.added_relays,
                                )
                                .await;
                            }
                            return;
                        }
                        if !page.added_relays.is_empty() {
                            let mut newly_tracked = Vec::new();
                            {
                                let mut tracked = ctx.relay_feed_ephemeral_urls.write();
                                for url in std::mem::take(&mut page.added_relays) {
                                    if !tracked.contains(&url) {
                                        newly_tracked.push(url.clone());
                                        tracked.push(url);
                                    }
                                }
                            }
                            crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                        }
                        finish_union_page(ctx, page, until);
                    }
                    Err(e2) => {
                        if stale_guard.is_stale(token) || page_guard.is_stale(page_token) {
                            return;
                        }
                        log::error!("Failed to load more events: {}", e2);
                        finish_error(ctx, e2.to_string());
                    }
                }
            }
        }
    });
}

pub(super) fn trigger_home_load_more(mut ctx: HomePaginationCtx) {
    if !*ctx.initial_epoch_ready.peek() {
        log::debug!("load_more skipped: initial epoch still loading");
        return;
    }
    if *ctx.pagination_loading.peek() || !*ctx.has_more.peek() {
        log::debug!("load_more blocked by guards");
        return;
    }

    let (sort_order, preserve_dvm_rank) = {
        let ft = ctx.feed_type.peek();
        (ft.sort_order(), ft.preserves_dvm_rank())
    };

    // Fast path (0ms buffer hit): reveal up to `PAGE_REVEAL_SIZE` (20) items
    // synchronously in one frame and silently refill `buffered_older` in the
    // background whenever it drops to or below `PREFETCH_LOW_WATERMARK`.
    if !ctx.buffered_older.peek().is_empty() {
        let (revealed_count, remaining_len) =
            reveal_from_buffer(ctx, sort_order, preserve_dvm_rank);
        let exhausted = *ctx.relays_exhausted.peek();
        ctx.has_more.set(compute_has_more(exhausted, remaining_len));
        log::info!(
            "Home buffer reveal: +{} items in 1 frame ({} remaining in buffer, exhausted={})",
            revealed_count,
            remaining_len,
            exhausted
        );

        if remaining_len <= PREFETCH_LOW_WATERMARK && !exhausted {
            if revealed_count >= STUB_REVEAL_THRESHOLD || remaining_len > 0 {
                // Full reveal or buffer still warm — refill silently in background.
                if !*ctx.prefetch_in_flight.peek() {
                    spawn_network_page_fetch(ctx, false);
                }
                return;
            }
            // Tiny stub reveal emptied the buffer: join an in-flight prefetch
            // or run a foreground fetch immediately so the sentinel cannot stall.
            if *ctx.prefetch_in_flight.peek() {
                ctx.pagination_loading.set(true);
                ctx.pagination_error.set(None);
                ctx.pending_reveal_after_prefetch.set(true);
            } else {
                spawn_network_page_fetch(ctx, true);
            }
            return;
        }
        return;
    }

    // Buffer empty while background prefetch is already running: join it so we
    // never duplicate a relay REQ and reveal immediately when it lands.
    if *ctx.prefetch_in_flight.peek() {
        log::info!("load_more joining in-flight background prefetch");
        ctx.pagination_loading.set(true);
        ctx.pagination_error.set(None);
        ctx.pending_reveal_after_prefetch.set(true);
        return;
    }

    if *ctx.relays_exhausted.peek() {
        ctx.has_more.set(false);
        return;
    }

    // Cold path: fetch next adaptive network page and reveal first 20 items.
    spawn_network_page_fetch(ctx, true);
}

/// Trailing-debounce flush for the idle-deferred pagination count queue.
/// When `on_counts_merged` is provided (e.g. for `FeedSortOrder::Engagement`
/// guarded top-of-feed re-ranking), it runs after new counts land in
/// `INTERACTION_REGISTRY`.
pub(super) fn spawn_count_flush_round(
    nonce: u64,
    nonce_signal: StaleGuard,
    mut pending: Signal<Vec<EventId>>,
    mut failures_signal: Signal<u32>,
    on_counts_merged: Option<Rc<dyn Fn()>>,
) {
    spawn(async move {
        crate::platform::timer::sleep_ms(COUNT_FLUSH_DEBOUNCE_MS).await;
        if nonce_signal.current() != nonce {
            return;
        }
        let Ok(round_permit) = COUNT_FLUSH_GATE.try_acquire() else {
            return;
        };
        let ids: Vec<EventId> = {
            let queue = pending.read();
            let take = queue.len().min(COUNT_FLUSH_MAX_ANCHORS);
            queue.iter().take(take).cloned().collect()
        };
        if ids.is_empty() {
            return;
        }
        let round = crate::services::aggregation::flush_paginated_interaction_counts(
            ids.clone(),
            std::time::Duration::from_secs(5),
        )
        .await;
        match round {
            Ok(new_counts) => {
                failures_signal.set(0);
                {
                    let taken: std::collections::HashSet<EventId> = ids.iter().cloned().collect();
                    let mut queue = pending.write();
                    queue.retain(|id| !taken.contains(id));
                }
                if !new_counts.is_empty() {
                    crate::hooks::merge_global_interactions_batch(&new_counts);
                    if let Some(ref cb) = on_counts_merged {
                        cb();
                    }
                }
            }
            Err(e) => {
                *failures_signal.write() += 1;
                log::warn!("Coalesced pagination count flush failed: {}", e)
            }
        }
        if !pending.read().is_empty() {
            let failures = *failures_signal.read();
            // Always drop `round_permit` BEFORE bumping `nonce_signal` so the
            // rescheduled round is guaranteed to see the permit available.
            drop(round_permit);
            if failures > 0 {
                let backoff = COUNT_FLUSH_DEBOUNCE_MS
                    .saturating_mul(1u32 << failures.min(4))
                    .min(COUNT_FLUSH_MAX_BACKOFF_MS);
                crate::platform::timer::sleep_ms(backoff).await;
                if nonce_signal.current() == nonce {
                    nonce_signal.bump();
                }
                return;
            }
            nonce_signal.bump();
        }
    });
}
