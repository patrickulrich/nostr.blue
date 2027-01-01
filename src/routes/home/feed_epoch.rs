use crate::error::NostrBlueError;
use crate::feeds::classify::{
    classify_event_dynamic, filter_hydrated_repost_item, DynamicFeedRules, RepliesMode,
};
use crate::feeds::definition::{FeedSortOrder, FeedSource, HomeContentTypes};
use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::engagement::fetch_and_stream_interactions;
use crate::routes::home::feed_loaders::{
    load_following_feed_streaming, load_following_with_replies, load_global_feed_with_wot,
    load_people_list_feed, load_relay_feed, prefetch_author_metadata, sync_following_feed_page,
    FEED_LIMIT,
};
use crate::routes::home::progressive_paint::{
    enqueue_count_anchors, rendered_feed_snapshot, set_loaded_with_probe,
};
use crate::routes::home::types::FeedType;
use crate::services::aggregation::InteractionStreamHandle;
use crate::feeds::cache::{self as feed_cache, FeedCacheKey};
use crate::stores::{auth_store, nostr_client};
use crate::utils::debounced_collector::DebouncedCollector;
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, PublicKey};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// Initial visible card budget on a fresh Home boot (extra Page-1 arrivals are
/// parked in `buffered_older` for 0ms infinite-scroll reveals instead of
/// mounting 100–200 cards upfront).
pub(super) const INITIAL_FEED_TARGET: usize = 25;

/// Read live scroll offset (live DOM on WASM, passively tracked signal on
/// native) without subscribing the calling scope to reactive updates.
pub(super) fn current_scroll_y(scroll_y_sig: Signal<f64>) -> f64 {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_sys::window()
            .and_then(|w| w.scroll_y().ok())
            .unwrap_or_else(|| *scroll_y_sig.peek())
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        *scroll_y_sig.peek()
    }
}

/// Split a sorted initial page into `(visible_head, buffered_overflow)`.
///
/// When `scrolled_past_top` is `true`, never trims `items` so an active reader
/// cannot lose cards already below the initial target.
pub(super) fn split_initial_visible_and_buffer(
    mut items: Vec<FeedItem>,
    visible_target: usize,
    scrolled_past_top: bool,
) -> (Vec<FeedItem>, Vec<FeedItem>) {
    if scrolled_past_top || visible_target == 0 || items.len() <= visible_target {
        return (items, Vec::new());
    }
    let overflow = items.split_off(visible_target);
    (items, overflow)
}

fn visible_ids_match(current: &[FeedItem], next: &[FeedItem]) -> bool {
    current.len() == next.len()
        && current
            .iter()
            .zip(next.iter())
            .all(|(a, b)| a.event().id == b.event().id)
}

/// Composite trigger key tracked by the Home epoch coordinator so in-place
/// fallbacks (such as `Following -> Global` when the user has 0 contacts) can
/// update the recorded feed type without triggering a duplicate network fetch.
#[derive(Clone, PartialEq)]
pub(super) struct HomeEpochKey {
    pub(super) refresh: u32,
    pub(super) feed_type: FeedType,
    pub(super) signer_available: bool,
    pub(super) relays_applied: bool,
    pub(super) wake: u32,
    pub(super) pubkey: String,
    pub(super) content_types: HomeContentTypes,
    pub(super) open_wot_only: bool,
    pub(super) client_gen: u64,
    pub(super) session_gen: u64,
}

/// Everything the shared feed network phase needs. `Copy` so the initial
/// load and its settle pass can each hold one; `token` is the epoch's
/// stale token so a superseded epoch's phase (and settle pass) discards
/// before touching any signal.
#[derive(Clone, Copy)]
pub(super) struct FeedPhaseCtx {
    pub(super) feed_type: Signal<FeedType>,
    pub(super) last_loaded_key: Signal<HomeEpochKey>,
    pub(super) feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pub(super) pending_posts: Signal<Vec<FeedItem>>,
    pub(super) buffered_older: Signal<Vec<FeedItem>>,
    pub(super) scroll_y: Signal<f64>,
    pub(super) initial_visible_target: usize,
    pub(super) feed_reset_generation: StaleGuard,
    pub(super) oldest_timestamp: Signal<Option<u64>>,
    pub(super) interactions_loaded: Signal<bool>,
    pub(super) interaction_stream_handle: Signal<Option<InteractionStreamHandle>>,
    pub(super) stale: StaleGuard,
    pub(super) token: u64,
    pub(super) is_first_load: bool,
    pub(super) cache_top: Option<u64>,
    pub(super) cached_cursor: Option<u64>,
    pub(super) cached_count: usize,
    pub(super) pending_count_flush: Signal<Vec<EventId>>,
    pub(super) count_flush_nonce: StaleGuard,
    pub(super) relay_feed_ephemeral_urls: Signal<Vec<String>>,
    pub(super) home_content_types: HomeContentTypes,
    pub(super) open_wot_only: bool,
}

/// Whether an item is already on screen or already waiting in the banner.
fn already_shown(
    pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    id: EventId,
) -> bool {
    let buffered = pending_posts
        .read()
        .iter()
        .any(|item| item.event().id == id);
    let rendered = match &*feed_state.peek() {
        DataState::Loaded(current) => current.iter().any(|item| item.event().id == id),
        _ => false,
    };
    buffered || rendered
}

/// The profiles a card shows: its author's, and for a repost the
/// reposter's too.
fn shown_profiles(item: &FeedItem) -> Vec<String> {
    let mut pubkeys = vec![item.event().pubkey.to_hex()];
    if let Some((reposted_by, _)) = item.repost_info() {
        pubkeys.push(reposted_by.to_hex());
    }
    pubkeys
}

/// Put a feed item in the pending-posts banner — unless the banner or the
/// rendered list already holds it — and prefetch the profiles its card
/// shows. This is the one way a live item reaches the banner, so every
/// live path dedups and prefetches the same.
pub(super) fn buffer_new_item(
    feed_item: FeedItem,
    mut pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
) {
    if already_shown(pending_posts, feed_state, feed_item.event().id) {
        return;
    }
    for pubkey in shown_profiles(&feed_item) {
        crate::stores::profiles::queue_profile_request(pubkey);
    }
    pending_posts.write().push(feed_item);
    log::info!(
        "Buffered new post, total pending: {}",
        pending_posts.read().len()
    );
}

/// Deduplicate `preferred` followed by `fallback` while preserving input order
/// (used for DVM-ranked feeds where chronological re-sorting would destroy DVM rank).
pub(super) fn merge_items_preserving_order(
    preferred: Vec<FeedItem>,
    fallback: Vec<FeedItem>,
) -> Vec<FeedItem> {
    let mut seen = HashSet::with_capacity(preferred.len() + fallback.len());
    let mut merged = Vec::with_capacity(preferred.len() + fallback.len());
    for item in preferred {
        if seen.insert(item.event().id) {
            merged.push(item);
        }
    }
    for item in fallback {
        if seen.insert(item.event().id) {
            merged.push(item);
        }
    }
    merged
}

/// Merge `cached` and `network` respecting either DVM rank preservation or `sort_order`.
fn merge_for_feed(
    cached: Vec<FeedItem>,
    network: Vec<FeedItem>,
    sort_order: FeedSortOrder,
    preserve_dvm_rank: bool,
) -> Vec<FeedItem> {
    if preserve_dvm_rank {
        merge_items_preserving_order(network, cached)
    } else {
        feed_cache::merge_feed_items_ordered(cached, network, sort_order)
    }
}

/// What a live event means for the feed on screen, under the feed's rules:
/// a feed item goes to the banner ([`buffer_new_item`]); a NIP-18 repost
/// that names only its original is hydrated to get there
/// ([`spawn_repost_hydration_buffer`]); anything else is not this feed's.
pub(super) fn buffer_live_event(
    event: &nostr::event::Event,
    rules: &DynamicFeedRules,
    pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    stale: StaleGuard,
    token: u64,
) {
    if rules.replies == RepliesMode::Broadcast || rules.is_open_broadcast {
        let pk = event.pubkey.to_hex();
        let trusted = nostr_client::is_following_cached(&pk)
            || crate::stores::social::wot_store::is_known_or_trusted(&pk);
        if crate::stores::social::content_policy::check_broadcast_spam(event, trusted).is_spam() {
            return;
        }
    }
    if let Some(feed_item) = classify_event_dynamic(event, rules) {
        buffer_new_item(feed_item, pending_posts, feed_state);
    } else if rules.content_types.reposts
        && let Some(original_ref) = crate::utils::repost::repost_original_ref(event)
        && crate::feeds::repost_hydration::hydration_eligible(&original_ref)
    {
        spawn_repost_hydration_buffer(
            event.clone(),
            original_ref,
            rules.clone(),
            pending_posts,
            feed_state,
            stale,
            token,
        );
    }
}

/// Buffer items into the pending-posts banner ("Show N new posts"),
/// deduplicating against what is already buffered and what is already
/// rendered. Returns how many items were newly buffered.
fn buffer_pending_items(
    mut pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    items: Vec<FeedItem>,
) -> usize {
    if items.is_empty() {
        return 0;
    }
    let mut fresh = Vec::with_capacity(items.len());
    {
        let buffered: HashSet<EventId> =
            pending_posts.read().iter().map(|i| i.event().id).collect();
        let rendered: HashSet<EventId> = match &*feed_state.peek() {
            DataState::Loaded(current) => current.iter().map(|i| i.event().id).collect(),
            _ => HashSet::new(),
        };
        for item in items {
            let id = item.event().id;
            if !buffered.contains(&id) && !rendered.contains(&id) {
                fresh.push(item);
            }
        }
    }
    let added = fresh.len();
    if added > 0 {
        pending_posts.write().extend(fresh);
    }
    added
}

fn cache_store_snapshot_for_feed(
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pending_posts: Signal<Vec<FeedItem>>,
    buffered_older: Signal<Vec<FeedItem>>,
    accumulated: Vec<FeedItem>,
    sort_order: FeedSortOrder,
    preserve_dvm_rank: bool,
) -> Vec<FeedItem> {
    if preserve_dvm_rank {
        let with_buffer = merge_items_preserving_order(
            rendered_feed_snapshot(feed_state),
            buffered_older.peek().clone(),
        );
        let merged = merge_items_preserving_order(with_buffer, accumulated);
        return merge_items_preserving_order(merged, pending_posts.peek().clone());
    }
    cache_store_snapshot(feed_state, pending_posts, buffered_older, accumulated, sort_order)
}

/// The full known feed state for the disk cache: rendered ∪ buffered_older ∪
/// accumulated ∪ pending, honoring `sort_order`. Including `buffered_older`
/// preserves full cache depth (up to `MAX_INDEX_ENTRIES_PER_FEED`) for Back
/// navigation and offline boots even while `feed_state` shows only 25 items.
pub(super) fn cache_store_snapshot(
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pending_posts: Signal<Vec<FeedItem>>,
    buffered_older: Signal<Vec<FeedItem>>,
    accumulated: Vec<FeedItem>,
    sort_order: FeedSortOrder,
) -> Vec<FeedItem> {
    let with_buffer = feed_cache::merge_feed_items_ordered(
        rendered_feed_snapshot(feed_state),
        buffered_older.peek().clone(),
        sort_order,
    );
    let merged = feed_cache::merge_feed_items_ordered(with_buffer, accumulated, sort_order);
    feed_cache::merge_feed_items_ordered(merged, pending_posts.peek().clone(), sort_order)
}

/// Versioned disk-cache key for a feed surface + viewer pubkey + active
/// content-type/definition/WoT fingerprint so filter edits immediately
/// invalidate stale cache slots.
pub(super) fn cache_key_for_feed(
    feed_type: &FeedType,
    pubkey: &str,
    home_content_types: HomeContentTypes,
    open_wot_only: bool,
) -> FeedCacheKey {
    match feed_type {
        FeedType::Following => FeedCacheKey::Following {
            pubkey: pubkey.to_string(),
        }
        .with_fingerprint(home_content_types.cache_fingerprint()),
        FeedType::FollowingWithReplies => FeedCacheKey::FollowingWithReplies {
            pubkey: pubkey.to_string(),
        }
        .with_fingerprint(home_content_types.cache_fingerprint()),
        FeedType::Global => {
            let fp = if open_wot_only {
                let viewer = if pubkey.is_empty() { "anon" } else { pubkey };
                format!("{}:wot1:{viewer}", home_content_types.cache_fingerprint())
            } else {
                format!("{}:wot0", home_content_types.cache_fingerprint())
            };
            FeedCacheKey::Global.with_fingerprint(fp)
        }
        FeedType::PeopleList(list) => FeedCacheKey::PeopleList {
            pubkey: pubkey.to_string(),
            list_id: list.identifier.clone(),
        }
        .with_fingerprint(home_content_types.cache_fingerprint()),
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            let fp = if open_wot_only {
                let viewer = if pubkey.is_empty() { "anon" } else { pubkey };
                format!("{}:wot1:{viewer}", home_content_types.cache_fingerprint())
            } else {
                format!("{}:wot0", home_content_types.cache_fingerprint())
            };
            FeedCacheKey::RelayFeed {
                urls: feed_type.relay_urls().join(","),
            }
            .with_fingerprint(fp)
        }
        FeedType::Custom(def) => FeedCacheKey::Custom {
            pubkey: pubkey.to_string(),
            feed_id: def.id.clone(),
        }
        .with_fingerprint(def.cache_fingerprint()),
    }
}

/// Partition threshold for an unattended epoch's fetch: the disk cache's
/// newest item, lifted to at least the rendered feed's newest.
pub(super) fn effective_cache_top(
    cached_top: Option<u64>,
    rendered_top: Option<u64>,
) -> Option<u64> {
    match (cached_top, rendered_top) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// Whether an epoch's cache paint may MERGE with the rendered feed
/// instead of replacing it.
pub(super) fn should_merge_paint(
    feed_type_changed: bool,
    pubkey_changed: bool,
    has_rendered_data: bool,
) -> bool {
    !feed_type_changed && !pubkey_changed && has_rendered_data
}

/// Union of the disk-cache paint and the rendered feed — sorted by `sort_order`,
/// deduped by visible event id (rendered wins), capped to the live feed cap.
pub(super) fn merge_and_cap_ordered(
    cached: Vec<FeedItem>,
    rendered: Vec<FeedItem>,
    sort_order: FeedSortOrder,
) -> Vec<FeedItem> {
    let mut list = crate::feeds::list::FeedList::from_sorted_items(
        feed_cache::merge_feed_items_ordered(cached, rendered, sort_order),
    );
    list.trim_oldest(crate::feeds::list::DEFAULT_FEED_CAP);
    list.into_items()
}

/// Union of the disk-cache paint and the rendered feed — desc-sorted,
/// deduped by visible event id (rendered wins), capped to the live feed cap.
#[cfg(test)]
pub(super) fn merge_and_cap(cached: Vec<FeedItem>, rendered: Vec<FeedItem>) -> Vec<FeedItem> {
    merge_and_cap_with(cached, rendered, crate::feeds::list::DEFAULT_FEED_CAP)
}

/// [`merge_and_cap`] with an explicit cap, so tests can exercise the
/// trim without building a thousand signed events.
#[cfg(test)]
pub(super) fn merge_and_cap_with(
    cached: Vec<FeedItem>,
    rendered: Vec<FeedItem>,
    cap: usize,
) -> Vec<FeedItem> {
    let mut list = crate::feeds::list::FeedList::from_sorted_items(feed_cache::merge_feed_items(
        cached, rendered,
    ));
    list.trim_oldest(cap);
    list.into_items()
}

/// An epoch's disk cache: its newest page, the cursor the next page
/// resumes from, and how much it holds in all.
pub(super) struct CachedFeed {
    pub(super) items: Vec<FeedItem>,
    pub(super) cursor: Option<u64>,
    pub(super) count: usize,
}

/// Read the feed's disk cache honoring `sort_order` and `limit` (typically
/// [`INITIAL_FEED_TARGET`] on fresh boot, lifted on Back-nav scroll restore).
pub(super) async fn read_cached_feed(
    cache_key: &FeedCacheKey,
    sort_order: FeedSortOrder,
    limit: usize,
) -> CachedFeed {
    CachedFeed {
        items: feed_cache::load_cached_feed_ordered(cache_key, limit.max(INITIAL_FEED_TARGET), sort_order)
            .await
            .unwrap_or_default(),
        cursor: feed_cache::load_feed_cursor(cache_key).await,
        count: feed_cache::get_cached_item_count(cache_key).await,
    }
}

/// What an epoch knows about the feed it loads into.
#[derive(Clone, Copy)]
pub(super) struct Epoch {
    pub(super) feed_type_changed: bool,
    pub(super) pubkey_changed: bool,
    pub(super) has_data: bool,
    pub(super) buffer_new_items: bool,
}

/// Whether an epoch that waits for its signer stops at the cache.
pub(super) fn waits_for_signer(feed_type: &FeedType) -> bool {
    match feed_type {
        FeedType::Following | FeedType::FollowingWithReplies | FeedType::PeopleList(_) => true,
        FeedType::Custom(def) => def.sources.iter().any(|src| {
            matches!(
                src,
                FeedSource::Following | FeedSource::PeopleList { .. } | FeedSource::InterestSet { .. }
            )
        }),
        _ => false,
    }
}

/// Paint an epoch's disk cache and return the fetch partition threshold.
pub(super) fn paint_cached_feed(
    feed_type: &FeedType,
    ctx: &FeedPhaseCtx,
    epoch: &Epoch,
    cached: &CachedFeed,
) -> Option<u64> {
    if !cached.items.is_empty() {
        log::info!(
            "Loaded {} items from cache for {} feed (cursor: {:?}, count: {})",
            cached.items.len(),
            feed_type.label(),
            cached.cursor,
            cached.count
        );
    }
    let rendered_before = rendered_feed_snapshot(ctx.feed_state);
    let preserve_dvm_rank = feed_type.preserves_dvm_rank();
    let cache_top = if epoch.buffer_new_items && !preserve_dvm_rank {
        effective_cache_top(
            cached.items.first().map(|i| i.sort_timestamp().as_secs()),
            rendered_before
                .first()
                .map(|i| i.sort_timestamp().as_secs()),
        )
    } else {
        None
    };
    if !cached.items.is_empty() {
        let items = if should_merge_paint(
            epoch.feed_type_changed,
            epoch.pubkey_changed,
            epoch.has_data,
        ) {
            if preserve_dvm_rank {
                let mut merged = merge_items_preserving_order(rendered_before, cached.items.to_vec());
                merged.truncate(crate::feeds::list::DEFAULT_FEED_CAP);
                merged
            } else {
                merge_and_cap_ordered(
                    cached.items.to_vec(),
                    rendered_before,
                    feed_type.sort_order(),
                )
            }
        } else {
            cached.items.to_vec()
        };
        let mut feed_state = ctx.feed_state;
        set_loaded_with_probe(&mut feed_state, ctx.feed_reset_generation, items);
    }
    cache_top
}

/// Realtime fallback for NIP-18 reposts whose `content` does not embed the
/// original event, validating against [`DynamicFeedRules`] and open-feed spam
/// rules before buffering.
fn spawn_repost_hydration_buffer(
    repost: nostr::event::Event,
    original_ref: EventId,
    rules: DynamicFeedRules,
    pending: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    rt_stale: StaleGuard,
    rt_token: u64,
) {
    spawn(async move {
        match crate::feeds::repost_hydration::hydrate_original(&original_ref).await {
            Some(original) => {
                if rt_stale.is_stale(rt_token) {
                    return;
                }
                if let Err(reason) =
                    crate::utils::repost::validate_repost_target(&repost, &original)
                {
                    log::debug!(
                        "Rejecting realtime hydrated repost {} -> {}: {}",
                        repost.id,
                        original_ref,
                        reason
                    );
                    crate::feeds::repost_hydration::record_hydration_failure(original_ref);
                    return;
                }
                if rules.replies == RepliesMode::Broadcast || rules.is_open_broadcast {
                    let pk = original.pubkey.to_hex();
                    let trusted = nostr_client::is_following_cached(&pk)
                        || crate::stores::social::wot_store::is_known_or_trusted(&pk);
                    if crate::stores::social::content_policy::check_broadcast_spam(
                        &original, trusted,
                    )
                    .is_spam()
                    {
                        return;
                    }
                }
                if let Some(accepted) = filter_hydrated_repost_item(&repost, &original, &rules) {
                    buffer_new_item(accepted, pending, feed_state);
                }
            }
            None => {
                crate::feeds::repost_hydration::record_hydration_failure(original_ref);
            }
        }
    });
}

/// What a feed's fetch came back with.
struct FetchedFeed {
    items: Vec<FeedItem>,
    streamed: Vec<FeedItem>,
    cache_key: FeedCacheKey,
    fell_back: bool,
}

/// Fetch the feed's first page.
async fn fetch_feed_page(
    feed_type: &FeedType,
    ctx: &FeedPhaseCtx,
) -> Result<FetchedFeed, NostrBlueError> {
    let pubkey = auth_store::get_pubkey().unwrap_or_default();
    let cache_key = cache_key_for_feed(
        feed_type,
        &pubkey,
        ctx.home_content_types,
        ctx.open_wot_only,
    );
    let streamed = Vec::new();
    match feed_type {
        FeedType::Following => {
            let accumulated: Rc<RefCell<Vec<FeedItem>>> =
                Rc::new(RefCell::new(rendered_feed_snapshot(ctx.feed_state)));
            // 150ms debounce window eliminates 50ms streaming thrash while
            // keeping progressive paint responsive.
            let collector = DebouncedCollector::<FeedItem>::new(150);
            let cache_top = ctx.cache_top;
            let pending = ctx.pending_posts;
            let stale = ctx.stale;
            let token = ctx.token;
            let visible_target = ctx.initial_visible_target;
            let scroll_y_sig = ctx.scroll_y;
            let (page, fell_back) = load_following_feed_streaming(
                None,
                ctx.cached_cursor,
                ctx.cached_count,
                |batch_items| {
                    if stale.is_stale(token) {
                        log::debug!("Discarding stale streaming batch");
                        return;
                    }
                    let (newer, rest) =
                        crate::feeds::list::partition_by_cache_top(batch_items, cache_top);
                    if !newer.is_empty() {
                        buffer_pending_items(pending, ctx.feed_state, newer);
                    }
                    collector.extend(rest, {
                        let accumulated = accumulated.clone();
                        let mut feed_state = ctx.feed_state;
                        move |items| {
                            if stale.is_stale(token) {
                                log::debug!("Discarding stale debounced streaming flush");
                                return;
                            }
                            let scrolled_past_top = current_scroll_y(scroll_y_sig) > 120.0;
                            if scrolled_past_top {
                                // User already scrolled down during Page-1
                                // stream: never insert above the viewport or
                                // shrink `feed_state`. Route strictly-newer
                                // arrivals to `pending_posts`; accumulate the
                                // rest so finalize parks overflow in
                                // `buffered_older`.
                                let rendered_top = match &*feed_state.peek() {
                                    DataState::Loaded(current) => {
                                        current.first().map(|i| i.sort_timestamp().as_secs())
                                    }
                                    _ => None,
                                };
                                let (strictly_newer, older_or_equal) =
                                    crate::feeds::list::partition_by_cache_top(items, rendered_top);
                                if !strictly_newer.is_empty() {
                                    buffer_pending_items(pending, feed_state, strictly_newer);
                                }
                                if !older_or_equal.is_empty() {
                                    let mut acc = accumulated.borrow_mut();
                                    *acc = feed_cache::merge_feed_items(acc.clone(), older_or_equal);
                                }
                                return;
                            }
                            let mut acc = accumulated.borrow_mut();
                            *acc = feed_cache::merge_feed_items(acc.clone(), items);
                            let cap = visible_target.max(INITIAL_FEED_TARGET);
                            let next_visible: Vec<FeedItem> =
                                acc.iter().take(cap).cloned().collect();
                            let unchanged = match &*feed_state.peek() {
                                DataState::Loaded(current) => {
                                    visible_ids_match(current, &next_visible)
                                }
                                _ => false,
                            };
                            if !unchanged {
                                feed_state.set(DataState::Loaded(Rc::new(next_visible)));
                            }
                        }
                    });
                },
            )
            .await?;
            let mut streamed = accumulated.borrow().clone();
            let tail = collector.drain();
            if !tail.is_empty() {
                streamed = feed_cache::merge_feed_items(streamed, tail);
            }
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back,
            })
        }
        FeedType::FollowingWithReplies => {
            let (page, fell_back) =
                load_following_with_replies(None, ctx.cached_cursor, ctx.cached_count).await?;
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back,
            })
        }
        FeedType::Global => {
            let page = load_global_feed_with_wot(
                None,
                ctx.cached_cursor,
                ctx.cached_count,
                ctx.open_wot_only,
            )
            .await?;
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back: false,
            })
        }
        FeedType::PeopleList(list) => {
            let page =
                load_people_list_feed(list, None, ctx.cached_cursor, ctx.cached_count).await?;
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back: false,
            })
        }
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => {
            let page = load_relay_feed(
                feed_type.relay_urls(),
                None,
                ctx.cached_cursor,
                ctx.cached_count,
                ctx.open_wot_only,
            )
            .await?;
            if !page.added_relays.is_empty() {
                if ctx.stale.is_stale(ctx.token) {
                    if let Some(client) = nostr_client::get_client() {
                        crate::stores::relay::room_relays::cleanup_room_relays(
                            &client,
                            &page.added_relays,
                        )
                        .await;
                    }
                } else {
                    let mut tracked = ctx.relay_feed_ephemeral_urls;
                    let mut guard = tracked.write();
                    let mut newly_tracked = Vec::new();
                    for url in page.added_relays {
                        if !guard.contains(&url) {
                            newly_tracked.push(url.clone());
                            guard.push(url);
                        }
                    }
                    drop(guard);
                    crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                }
            }
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back: false,
            })
        }
        FeedType::Custom(def) => {
            let page = crate::feeds::planner::fetch_custom_feed_page(def, None, FEED_LIMIT)
                .await
                .map_err(NostrBlueError::Other)?;
            if !page.added_relays.is_empty() {
                if ctx.stale.is_stale(ctx.token) {
                    if let Some(client) = nostr_client::get_client() {
                        crate::stores::relay::room_relays::cleanup_room_relays(
                            &client,
                            &page.added_relays,
                        )
                        .await;
                    }
                } else {
                    let mut tracked = ctx.relay_feed_ephemeral_urls;
                    let mut guard = tracked.write();
                    let mut newly_tracked = Vec::new();
                    for url in page.added_relays {
                        if !guard.contains(&url) {
                            newly_tracked.push(url.clone());
                            guard.push(url);
                        }
                    }
                    drop(guard);
                    crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
                }
            }
            Ok(FetchedFeed {
                items: page.items,
                streamed,
                cache_key,
                fell_back: false,
            })
        }
    }
}

/// Split a fetched page around the painted cache top.
fn park_newer(ctx: &FeedPhaseCtx, items: Vec<FeedItem>) -> Vec<FeedItem> {
    let (newer, rest) = crate::feeds::list::partition_by_cache_top(items, ctx.cache_top);
    if !newer.is_empty() {
        buffer_pending_items(ctx.pending_posts, ctx.feed_state, newer);
    }
    rest
}

/// The pagination bound for what is on screen. It may only move deeper.
pub(super) fn deepest_cursor(existing: Option<u64>, rendered: &[FeedItem]) -> Option<u64> {
    let timestamps: Vec<u64> = rendered
        .iter()
        .map(|i| i.sort_timestamp().as_secs())
        .collect();
    match (
        existing,
        crate::utils::pagination::safe_cursor_from_timestamps(&timestamps),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// The shared network phase, as every feed runs it.
async fn run_feed_network_phase(current_feed_type: &FeedType, ctx: &FeedPhaseCtx) {
    let fetched = fetch_feed_page(current_feed_type, ctx).await;
    if ctx.stale.is_stale(ctx.token) {
        return;
    }
    match fetched {
        Ok(fetched) => {
            let preserve_dvm_rank =
                current_feed_type.preserves_dvm_rank() && !fetched.fell_back;
            let rest = if preserve_dvm_rank {
                fetched.items
            } else {
                park_newer(ctx, fetched.items)
            };
            let merged = merge_for_feed(
                fetched.streamed,
                rest,
                current_feed_type.sort_order(),
                preserve_dvm_rank,
            );
            finalize_feed_network_phase(
                current_feed_type,
                ctx,
                merged,
                fetched.cache_key,
                fetched.fell_back,
            )
            .await;
        }
        Err(e) => {
            if rendered_feed_snapshot(ctx.feed_state).is_empty() {
                let mut feed_state = ctx.feed_state;
                feed_state.set(DataState::Error(e.to_string()));
            } else {
                log::warn!("Network error but showing cached data: {}", e);
            }
        }
    }
}

/// Follow-up work once a feed's page is in hand: metadata prefetch, paint,
/// deferred disk-cache store, interaction count stream / settle delta flush,
/// author write-relay coverage, and follow-set sync.
async fn finalize_feed_network_phase(
    current_feed_type: &FeedType,
    ctx: &FeedPhaseCtx,
    merged: Vec<FeedItem>,
    mut cache_key: FeedCacheKey,
    fell_back: bool,
) {
    let stale = ctx.stale;
    let token = ctx.token;
    let is_stale = || stale.is_stale(token);
    let FeedPhaseCtx {
        feed_type: mut feed_type_sig,
        last_loaded_key: mut last_loaded_key_sig,
        feed_state: mut feed_state_sig,
        buffered_older: mut buffered_older_sig,
        oldest_timestamp: mut oldest_timestamp_sig,
        ..
    } = *ctx;

    if fell_back {
        log::info!("No contacts, switching in-place to Global feed (no double-fetch)");
        last_loaded_key_sig.write().feed_type = FeedType::Global;
        feed_type_sig.set(FeedType::Global);
        let pubkey_for_key = auth_store::get_pubkey().unwrap_or_default();
        cache_key = cache_key_for_feed(
            &FeedType::Global,
            &pubkey_for_key,
            ctx.home_content_types,
            ctx.open_wot_only,
        );
    }
    let sort_order = if fell_back {
        FeedSortOrder::Chronological
    } else {
        current_feed_type.sort_order()
    };
    let preserve_dvm_rank = !fell_back && current_feed_type.preserves_dvm_rank();
    let rendered_before = rendered_feed_snapshot(ctx.feed_state);
    let scrolled_past_top = current_scroll_y(ctx.scroll_y) > 120.0;
    let (rendered_final, overflow) = if scrolled_past_top && !rendered_before.is_empty() {
        // Never shrink `feed_state` or silently insert above the viewport when
        // the user already started scrolling during Page 1. Route strictly
        // newer items to the pending banner and park older overflow in
        // `buffered_older`.
        let rendered_top = if preserve_dvm_rank {
            None
        } else {
            rendered_before.first().map(|i| i.sort_timestamp().as_secs())
        };
        let (strictly_newer, older_or_equal) =
            crate::feeds::list::partition_by_cache_top(merged.clone(), rendered_top);
        if !strictly_newer.is_empty() {
            buffer_pending_items(ctx.pending_posts, ctx.feed_state, strictly_newer);
        }
        let rendered_ids: HashSet<EventId> =
            rendered_before.iter().map(|i| i.event().id).collect();
        let unrendered_older: Vec<FeedItem> = older_or_equal
            .into_iter()
            .filter(|i| !rendered_ids.contains(&i.event().id))
            .collect();
        (rendered_before, unrendered_older)
    } else {
        let all_sorted = merge_for_feed(
            rendered_before,
            merged.clone(),
            sort_order,
            preserve_dvm_rank,
        );
        split_initial_visible_and_buffer(all_sorted, ctx.initial_visible_target, false)
    };

    // Merge overflow into `buffered_older` (deduping against `rendered_final`).
    let rendered_ids: HashSet<EventId> = rendered_final.iter().map(|i| i.event().id).collect();
    let existing_buffer = buffered_older_sig.peek().clone();
    let combined_buffer: Vec<FeedItem> =
        merge_for_feed(existing_buffer, overflow, sort_order, preserve_dvm_rank)
            .into_iter()
            .filter(|i| !rendered_ids.contains(&i.event().id))
            .collect();
    buffered_older_sig.set(combined_buffer.clone());

    // Advance `oldest_timestamp` across `rendered_final ∪ buffered_older` so
    // the next network pagination page resumes strictly below everything
    // already buffered (no duplicate re-fetch of `buffered_older`).
    let mut all_known = Vec::with_capacity(rendered_final.len() + combined_buffer.len());
    all_known.extend(rendered_final.iter().cloned());
    all_known.extend(combined_buffer.iter().cloned());
    let next = deepest_cursor(*oldest_timestamp_sig.peek(), &all_known);
    if next != *oldest_timestamp_sig.peek() {
        oldest_timestamp_sig.set(next);
    }

    let delta_ids: Vec<EventId> = rendered_final.iter().map(|i| i.event().id).collect();
    let with_pending = merge_for_feed(
        ctx.pending_posts.peek().clone(),
        rendered_final.clone(),
        sort_order,
        preserve_dvm_rank,
    );
    // Paint immediately without blocking on profile metadata fetches — cards
    // already seed from `PROFILE_CACHE` and update O(1) via `PROFILE_REGISTRY`.
    if is_stale() {
        return;
    }
    let already_matching = match &*feed_state_sig.peek() {
        DataState::Loaded(current) => visible_ids_match(current, &rendered_final),
        _ => false,
    };
    if !already_matching {
        set_loaded_with_probe(
            &mut feed_state_sig,
            ctx.feed_reset_generation,
            rendered_final.clone(),
        );
    }
    spawn(async move {
        prefetch_author_metadata(&with_pending).await;
    });
    if !is_stale() {
        let store_fs = ctx.feed_state;
        let store_pending = ctx.pending_posts;
        let store_buffered = ctx.buffered_older;
        let store_stale = stale;
        let store_token = token;
        spawn(async move {
            crate::platform::timer::sleep_ms(1500).await;
            if store_stale.is_stale(store_token) {
                return;
            }
            let snapshot = cache_store_snapshot_for_feed(
                store_fs,
                store_pending,
                store_buffered,
                merged,
                sort_order,
                preserve_dvm_rank,
            );
            if let Err(e) = feed_cache::store_feed_items(&cache_key, &snapshot).await {
                log::warn!("Failed to store feed to cache: {}", e);
            }
        });
    }
    if !is_stale() {
        if ctx.interaction_stream_handle.peek().is_none() {
            let is_engagement = sort_order == FeedSortOrder::Engagement;
            // For Engagement feeds, hydrate the wider Page-1 candidate pool
            // (`rendered_final ∪ buffered_older`) so high-engagement items that
            // started in `buffered_older` promote into the visible top once counts land.
            let items_for_counts = if is_engagement {
                all_known.clone()
            } else {
                rendered_final.clone()
            };
            let il = ctx.interactions_loaded;
            let ish = ctx.interaction_stream_handle;
            let rerank_cb: Option<Rc<dyn Fn()>> = is_engagement.then(|| {
                let fs = ctx.feed_state;
                let bo = ctx.buffered_older;
                let ft = ctx.feed_type;
                let sy = ctx.scroll_y;
                let visible_cap = ctx.initial_visible_target.max(INITIAL_FEED_TARGET);
                let cb: Rc<dyn Fn()> = Rc::new(move || {
                    let mut fs = fs;
                    let mut bo = bo;
                    if stale.is_stale(token) {
                        return;
                    }
                    if ft.peek().sort_order() != FeedSortOrder::Engagement {
                        return;
                    }
                    if current_scroll_y(sy) > 120.0 {
                        return;
                    }
                    let current = match &*fs.peek() {
                        DataState::Loaded(items) => items.to_vec(),
                        _ => return,
                    };
                    if current.is_empty() {
                        return;
                    }
                    let target_len = current.len().max(visible_cap);
                    let buffered = bo.peek().clone();
                    let combined = feed_cache::merge_feed_items_ordered(
                        buffered,
                        current.clone(),
                        FeedSortOrder::Engagement,
                    );
                    let (next_visible, next_overflow) =
                        split_initial_visible_and_buffer(combined, target_len, false);
                    let order_changed = !visible_ids_match(&current, &next_visible);
                    bo.set(next_overflow);
                    if order_changed {
                        fs.set(DataState::Loaded(Rc::new(next_visible)));
                    }
                });
                cb
            });
            spawn(async move {
                fetch_and_stream_interactions(
                    &items_for_counts,
                    stale,
                    token,
                    il,
                    ish,
                    is_engagement,
                    rerank_cb,
                )
                .await
            });
        } else if !ctx.is_first_load {
            let mut flush_queue = ctx.pending_count_flush;
            let flush_nonce = ctx.count_flush_nonce;
            enqueue_count_anchors(&mut flush_queue, delta_ids);
            flush_nonce.bump();
        }
    }
    let follows_authors = matches!(
        current_feed_type,
        FeedType::Following | FeedType::FollowingWithReplies
    );
    if !is_stale() && !fell_back && follows_authors {
        let pk_for_sync = auth_store::get_pubkey().unwrap_or_default();
        spawn(async move {
            // Defer background negentropy sync so boot paint, profile
            // hydration, and signature verification never contend.
            crate::platform::timer::sleep_ms(8_000).await;
            if stale.is_stale(token) {
                return;
            }
            if let Ok(contacts) = nostr_client::fetch_contacts(pk_for_sync).await {
                if stale.is_stale(token) {
                    return;
                }
                let authors: Vec<PublicKey> = contacts
                    .iter()
                    .filter_map(|c| PublicKey::parse(c).ok())
                    .collect();
                if !authors.is_empty() {
                    sync_following_feed_page(authors, None).await;
                }
            }
        });
    }
}

/// Run the shared network phase (the redundant 15s full re-stream settle pass
/// has been retired now that the cursored realtime subscription catches
/// late-connecting relays incrementally).
pub(super) async fn phase_with_settle(current_feed_type: &FeedType, ctx: &FeedPhaseCtx) {
    run_feed_network_phase(current_feed_type, ctx).await;
}

#[cfg(test)]
mod wot_cache_key_tests {
    use super::cache_key_for_feed;
    use crate::feeds::definition::HomeContentTypes;
    use crate::routes::home::FeedType;

    #[test]
    fn wot_filtered_global_and_relay_cache_keys_isolate_viewer_pubkeys() {
        let ht = HomeContentTypes::default();
        let g_a = cache_key_for_feed(&FeedType::Global, "pubkey_a", ht, true);
        let g_b = cache_key_for_feed(&FeedType::Global, "pubkey_b", ht, true);
        let g_anon = cache_key_for_feed(&FeedType::Global, "", ht, true);
        assert_ne!(g_a.to_string_key(), g_b.to_string_key());
        assert_ne!(g_a.to_string_key(), g_anon.to_string_key());
        assert!(g_anon.to_string_key().ends_with(":anon"));

        let relay = FeedType::RelayFeed {
            url: "wss://relay.example".to_string(),
            name: "Example".to_string(),
        };
        let r_a = cache_key_for_feed(&relay, "pubkey_a", ht, true);
        let r_b = cache_key_for_feed(&relay, "pubkey_b", ht, true);
        assert_ne!(r_a.to_string_key(), r_b.to_string_key());

        // Unfiltered open feeds stay viewer-agnostic.
        assert_eq!(
            cache_key_for_feed(&FeedType::Global, "pubkey_a", ht, false),
            cache_key_for_feed(&FeedType::Global, "pubkey_b", ht, false),
        );
    }
}
