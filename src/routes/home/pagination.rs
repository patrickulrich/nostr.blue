use crate::error::NostrBlueError;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::feed_loaders::{
    load_following_feed, load_following_feed_per_relay, load_following_with_replies,
    load_following_with_replies_per_relay, load_paginated_global_feed, load_people_list_feed,
    load_people_list_feed_per_relay, load_relay_feed, merge_paginated_feed_items,
    prefetch_author_metadata, FeedPage, PerRelayPage,
};
use crate::routes::home::progressive_paint::{
    enqueue_count_anchors, merge_onto_feed, paint_items_progressively, set_loaded_with_probe,
    COUNT_FLUSH_DEBOUNCE_MS, COUNT_FLUSH_GATE, COUNT_FLUSH_MAX_ANCHORS,
    COUNT_FLUSH_MAX_BACKOFF_MS, PROGRESSIVE_MIN_BATCH,
};
use crate::routes::home::types::FeedType;
use crate::services::aggregation::InteractionCounts;
use crate::stores::nostr_client;
use crate::utils::pagination::{BackwardPageCursor, RelayCursorSet};
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Timestamp};
use std::collections::HashMap;
use std::rc::Rc;

/// Phase-1 union page for any feed type: one global `until` for the
/// whole relay union. Used for Global (DB-merge) and RelayFeed pages,
/// and as the fallback when the Phase-2 per-relay path fails before
/// issuing pages.
async fn union_page_for_feed(
    feed_type: &FeedType,
    until: Option<u64>,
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
        FeedType::Global => load_paginated_global_feed(until).await,
        FeedType::PeopleList(list) => load_people_list_feed(list, until, None, 0).await,
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            load_relay_feed(feed_type.relay_urls(), until, None, 0).await
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn trigger_home_load_more(
    feed_type: Signal<FeedType>,
    mut feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    mut has_more: Signal<bool>,
    mut oldest_timestamp: Signal<Option<u64>>,
    mut backward_cursor: Signal<BackwardPageCursor>,
    mut relay_cursors: Signal<RelayCursorSet>,
    mut pending_count_flush: Signal<Vec<EventId>>,
    count_flush_nonce: StaleGuard,
    mut pagination_loading: Signal<bool>,
    stale: StaleGuard,
    feed_reset_generation: StaleGuard,
) {
    log::info!(
        "load_more called - pagination_loading: {}, has_more: {}",
        *pagination_loading.peek(),
        *has_more.peek()
    );
    if *pagination_loading.peek() || !*has_more.peek() {
        log::info!("load_more blocked by guards");
        return;
    }
    log::info!("load_more setting pagination_loading to true and spawning");
    pagination_loading.set(true);
    let stale_guard = stale;
    let token = stale_guard.current();
    spawn(async move {
        let mut watchdog_loading = pagination_loading;
        let stale_watchdog = stale_guard;
        spawn(async move {
            crate::platform::timer::sleep_ms(30_000).await;
            if !stale_watchdog.is_stale(token) && *watchdog_loading.peek() {
                log::warn!("load_more timed out after 30s, resetting pagination_loading");
                watchdog_loading.set(false);
            }
        });
        let until = *oldest_timestamp.read();
        let current_feed_type = feed_type.read().clone();
        log::info!(
            "load_more spawn executing - until: {:?}, feed_type: {:?}",
            until,
            current_feed_type
        );

        let mut merge_page_items = move |new_items: Vec<FeedItem>| {
            if new_items.is_empty() {
                return;
            }
            let fetched_count = new_items.len();
            let current_state = feed_state.read().clone();
            if let DataState::Loaded(current) = current_state {
                let (updated, unique_items, _merge_cursor) =
                    merge_paginated_feed_items(current.to_vec(), new_items);
                log::info!(
                    "Deduplication: {} total, {} unique items after filtering",
                    fetched_count,
                    unique_items.len()
                );
                if unique_items.is_empty() {
                    return;
                }
                let prefetch_items = unique_items.clone();
                spawn(async move {
                    prefetch_author_metadata(&prefetch_items).await;
                });
                let count_ids: Vec<EventId> =
                    unique_items.iter().map(|item| item.event().id).collect();
                enqueue_count_anchors(&mut pending_count_flush, count_ids);
                count_flush_nonce.bump();
                if unique_items.len() < PROGRESSIVE_MIN_BATCH {
                    set_loaded_with_probe(&mut feed_state, feed_reset_generation, updated);
                    return;
                }
                paint_items_progressively(
                    &mut feed_state,
                    feed_reset_generation,
                    unique_items,
                    merge_onto_feed,
                );
            }
        };

        let mut finish_union_page = move |page: FeedPage, request_bound: Option<u64>| {
            let advanced = backward_cursor
                .write()
                .fold_page(page.raw_floor, request_bound);
            let next_until = backward_cursor.read().next_until();
            if !advanced {
                log::info!(
                    "Pagination window settled (floor: {:?}, bound: {:?}, oldest reached: {:?}) — nothing strictly older; ending pagination",
                    page.raw_floor,
                    request_bound,
                    backward_cursor.read().reached()
                );
                has_more.set(false);
                pagination_loading.set(false);
                return;
            }
            log::info!(
                "Pagination advanced: floor {:?} -> next until {:?}",
                page.raw_floor,
                next_until
            );
            oldest_timestamp.set(next_until);
            merge_page_items(page.items);
            pagination_loading.set(false);
        };

        enum PerRelayPlan {
            NotApplicable,
            Settled,
            Fetch {
                urls: Vec<nostr::types::url::RelayUrl>,
                untils: Vec<(nostr::types::url::RelayUrl, Option<u64>)>,
            },
        }
        let plan = match &current_feed_type {
            FeedType::Following | FeedType::FollowingWithReplies | FeedType::PeopleList(_) => {
                match nostr_client::get_client() {
                    Some(client) => {
                        let urls = nostr_client::connected_read_relay_urls(
                            &client,
                            "load_more_per_relay",
                        )
                        .await;
                        if urls.is_empty() {
                            PerRelayPlan::NotApplicable
                        } else {
                            let re_armed = relay_cursors.write().rearm_retired(
                                Timestamp::now().as_secs(),
                                crate::utils::pagination::STALL_RETIRE_COOLDOWN_SECS,
                            );
                            if re_armed > 0 {
                                log::info!(
                                    "Re-admitted {re_armed} strike-out retired relay(s) after cooldown"
                                );
                            }
                            let snapshot = relay_cursors.read().clone();
                            let untils: Vec<_> = urls
                                .iter()
                                .filter(|url| !snapshot.is_done(url))
                                .map(|url| (url.clone(), snapshot.until_for(url, until)))
                                .collect();
                            if untils.is_empty() {
                                PerRelayPlan::Settled
                            } else {
                                PerRelayPlan::Fetch { urls, untils }
                            }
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
            PerRelayPlan::NotApplicable => {
                PageFetch::Union(union_page_for_feed(&current_feed_type, until).await)
            }
            PerRelayPlan::Settled => PageFetch::PreSettled,
            PerRelayPlan::Fetch { urls, untils } => {
                let loaded = match &current_feed_type {
                    FeedType::Following => load_following_feed_per_relay(&untils).await,
                    FeedType::FollowingWithReplies => {
                        load_following_with_replies_per_relay(&untils).await
                    }
                    FeedType::PeopleList(list) => {
                        load_people_list_feed_per_relay(list, &untils).await
                    }
                    _ => unreachable!("per-relay plan is only built for author feeds"),
                };
                PageFetch::PerRelay(loaded, urls, untils)
            }
        };

        if stale_guard.is_stale(token) {
            log::debug!(
                "Discarding stale pagination result (token {}); feed switched mid-fetch",
                token
            );
            return;
        }
        match fetch {
            PageFetch::PreSettled => {
                log::info!(
                    "Per-relay pagination settled before page issue (all live relays done)"
                );
                has_more.set(false);
                pagination_loading.set(false);
            }
            PageFetch::Union(result) => match result {
                Ok(page) => finish_union_page(page, until),
                Err(e) => {
                    log::error!("Failed to load more events: {}", e);
                    pagination_loading.set(false);
                }
            },
            PageFetch::PerRelay(Ok(per_relay), urls, untils) => {
                let bounds: std::collections::HashMap<nostr::types::url::RelayUrl, Option<u64>> =
                    untils.into_iter().collect();
                let mut any_advanced = false;
                {
                    let mut cursors = relay_cursors.write();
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
                let deepest = relay_cursors.read().deepest_reached();
                let exhausted = relay_cursors.read().exhausted(&urls);
                let done_count = relay_cursors.read().done_count(&urls);
                log::info!(
                    "Per-relay page folded: advanced={}, done={}/{} relays, deepest reached: {:?}, exhausted: {}",
                    any_advanced,
                    done_count,
                    urls.len(),
                    deepest,
                    exhausted
                );
                if deepest.is_some() {
                    oldest_timestamp.set(deepest);
                }
                if exhausted || per_relay.folds.is_empty() {
                    log::info!(
                        "Per-relay pagination window settled — every live relay answered empty or non-advancing"
                    );
                    merge_page_items(per_relay.page.items);
                    has_more.set(false);
                    pagination_loading.set(false);
                } else {
                    merge_page_items(per_relay.page.items);
                    pagination_loading.set(false);
                }
            }
            PageFetch::PerRelay(Err(e), _urls, _untils) => {
                log::warn!(
                    "Per-relay pagination failed ({}); falling back to the union loader",
                    e
                );
                match union_page_for_feed(&current_feed_type, until).await {
                    Ok(page) => {
                        if stale_guard.is_stale(token) {
                            log::debug!("Discarding stale pagination fallback (token {})", token);
                            return;
                        }
                        finish_union_page(page, until);
                    }
                    Err(e2) => {
                        log::error!("Failed to load more events: {}", e2);
                        pagination_loading.set(false);
                    }
                }
            }
        }
    });
}

/// Trailing-debounce flush for the idle-deferred pagination count queue.
pub(super) fn spawn_count_flush_round(
    nonce: u64,
    nonce_signal: StaleGuard,
    mut counts_signal: Signal<HashMap<String, InteractionCounts>>,
    mut pending: Signal<Vec<EventId>>,
    mut failures_signal: Signal<u32>,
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
                    let mut map = counts_signal.write();
                    crate::services::aggregation::merge_counts_monotonic(&mut map, new_counts);
                }
            }
            Err(e) => {
                *failures_signal.write() += 1;
                log::warn!("Coalesced pagination count flush failed: {}", e)
            }
        }
        if !pending.read().is_empty() {
            let failures = *failures_signal.read();
            if failures > 0 {
                drop(round_permit);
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
