use crate::error::NostrBlueError;
use crate::feeds::classify::classify_event;
use crate::hooks::use_stale_guard::StaleGuard;
use crate::routes::home::engagement::fetch_and_stream_interactions;
use crate::routes::home::feed_loaders::{
    load_following_feed_streaming, load_following_with_replies, load_global_feed,
    load_people_list_feed, load_relay_feed, prefetch_author_metadata,
    prefetch_author_metadata_with_relays, sync_following_feed_page, FEED_LIMIT,
};
use crate::routes::home::progressive_paint::{
    enqueue_count_anchors, rendered_feed_snapshot, set_loaded_with_probe,
};
use crate::routes::home::types::FeedType;
use crate::services::aggregation::InteractionStreamHandle;
use crate::stores::feed_cache::{self, FeedCacheKey};
use crate::stores::{auth_store, nostr_client};
use crate::utils::debounced_collector::DebouncedCollector;
use crate::utils::{DataState, FeedItem};
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, PublicKey};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// Delay before the one-shot **settle pass** re-runs the feed fetch.
pub(super) const SETTLE_PASS_DELAY_MS: u32 = 15_000;

/// Everything the shared feed network phase needs. `Copy` so the initial
/// load and its settle pass can each hold one; `token` is the epoch's
/// stale token so a superseded epoch's phase (and settle pass) discards
/// before touching any signal.
#[derive(Clone, Copy)]
pub(super) struct FeedPhaseCtx {
    pub(super) feed_type: Signal<FeedType>,
    pub(super) feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pub(super) pending_posts: Signal<Vec<FeedItem>>,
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

/// Session-wide duplicate-spam window for untrusted broadcast live arrivals
/// (Global / Relay short-note feeds).
static LIVE_BROADCAST_SPAM_WINDOW: std::sync::LazyLock<
    std::sync::Mutex<nostrblue_protocol::anti_spam::DuplicateSpamWindow>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(nostrblue_protocol::anti_spam::DuplicateSpamWindow::default())
});

/// What a live event means for the feed on screen, under the feed's rules:
/// a feed item goes to the banner ([`buffer_new_item`]); a NIP-18 repost
/// that names only its original is hydrated to get there
/// ([`spawn_repost_hydration_buffer`]); anything else is not this feed's.
pub(super) fn buffer_live_event(
    event: &nostr::event::Event,
    rules: crate::feeds::classify::FeedRules,
    pending_posts: Signal<Vec<FeedItem>>,
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    stale: StaleGuard,
    token: u64,
) {
    if rules == crate::feeds::classify::FeedRules::BROADCAST {
        let pk = event.pubkey.to_hex();
        let trusted = nostr_client::is_following_cached(&pk)
            || crate::stores::social::wot_store::is_known_or_trusted(&pk);
        let is_spam = {
            let mut window = LIVE_BROADCAST_SPAM_WINDOW
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            nostrblue_protocol::anti_spam::classify_spam(event, trusted, &mut window).is_spam()
        };
        if is_spam {
            return;
        }
    }
    if let Some(feed_item) = classify_event(event, rules) {
        buffer_new_item(feed_item, pending_posts, feed_state);
    } else if let Some(original_ref) = crate::utils::repost::repost_original_ref(event)
        && crate::feeds::repost_hydration::hydration_eligible(&original_ref) {
            spawn_repost_hydration_buffer(
                event.clone(),
                original_ref,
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

/// The full known feed state for the disk cache: rendered ∪ accumulated ∪
/// buffered.
pub(super) fn cache_store_snapshot(
    feed_state: Signal<DataState<Rc<Vec<FeedItem>>>>,
    pending_posts: Signal<Vec<FeedItem>>,
    accumulated: Vec<FeedItem>,
) -> Vec<FeedItem> {
    let merged = feed_cache::merge_feed_items(rendered_feed_snapshot(feed_state), accumulated);
    feed_cache::merge_feed_items(merged, pending_posts.read().clone())
}

/// Disk-cache key for a feed surface + viewer pubkey.
pub(super) fn cache_key_for_feed(feed_type: &FeedType, pubkey: &str) -> FeedCacheKey {
    match feed_type {
        FeedType::Following => FeedCacheKey::Following {
            pubkey: pubkey.to_string(),
        },
        FeedType::FollowingWithReplies => FeedCacheKey::FollowingWithReplies {
            pubkey: pubkey.to_string(),
        },
        FeedType::Global => FeedCacheKey::Global,
        FeedType::PeopleList(list) => FeedCacheKey::PeopleList {
            pubkey: pubkey.to_string(),
            list_id: list.identifier.clone(),
        },
        FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. } => FeedCacheKey::RelayFeed {
            urls: feed_type.relay_urls().join(","),
        },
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

/// Union of the disk-cache paint and the rendered feed — desc-sorted,
/// deduped by visible event id (rendered wins), capped to the live feed cap.
pub(super) fn merge_and_cap(cached: Vec<FeedItem>, rendered: Vec<FeedItem>) -> Vec<FeedItem> {
    merge_and_cap_with(cached, rendered, crate::feeds::list::DEFAULT_FEED_CAP)
}

/// [`merge_and_cap`] with an explicit cap, so tests can exercise the
/// trim without building a thousand signed events.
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

/// Read the feed's disk cache. A store that cannot be read is no cache.
pub(super) async fn read_cached_feed(cache_key: &FeedCacheKey) -> CachedFeed {
    CachedFeed {
        items: feed_cache::load_cached_feed(cache_key, FEED_LIMIT)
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
    matches!(
        feed_type,
        FeedType::Following | FeedType::FollowingWithReplies | FeedType::PeopleList(_)
    )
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
    let cache_top = if epoch.buffer_new_items {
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
            merge_and_cap(cached.items.to_vec(), rendered_before)
        } else {
            cached.items.to_vec()
        };
        let mut feed_state = ctx.feed_state;
        set_loaded_with_probe(&mut feed_state, ctx.feed_reset_generation, items);
    }
    cache_top
}

/// Realtime fallback for NIP-18 reposts whose `content` does not embed the
/// original event.
fn spawn_repost_hydration_buffer(
    repost: nostr::event::Event,
    original_ref: EventId,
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
                buffer_new_item(
                    FeedItem::Repost {
                        original,
                        reposted_by: repost.pubkey,
                        repost_timestamp: repost.created_at,
                    },
                    pending,
                    feed_state,
                );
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
    let cache_key = cache_key_for_feed(feed_type, &pubkey);
    let streamed = Vec::new();
    match feed_type {
        FeedType::Following => {
            let accumulated: Rc<RefCell<Vec<FeedItem>>> =
                Rc::new(RefCell::new(rendered_feed_snapshot(ctx.feed_state)));
            let collector = DebouncedCollector::<FeedItem>::new(50);
            let cache_top = ctx.cache_top;
            let pending = ctx.pending_posts;
            let stale = ctx.stale;
            let token = ctx.token;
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
                            let mut accumulated = accumulated.borrow_mut();
                            *accumulated =
                                feed_cache::merge_feed_items(accumulated.clone(), items);
                            let rendered = match &*feed_state.peek() {
                                DataState::Loaded(current) => feed_cache::merge_feed_items(
                                    current.to_vec(),
                                    accumulated.clone(),
                                ),
                                _ => accumulated.clone(),
                            };
                            feed_state.set(DataState::Loaded(Rc::new(rendered)));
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
            let page = load_global_feed(None, ctx.cached_cursor, ctx.cached_count).await?;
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
            )
            .await?;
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
            let rest = park_newer(ctx, fetched.items);
            let merged = feed_cache::merge_feed_items(fetched.streamed, rest);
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
        feed_state: mut feed_state_sig,
        oldest_timestamp: mut oldest_timestamp_sig,
        ..
    } = *ctx;

    if fell_back {
        log::info!("No contacts, switched to Global feed");
        feed_type_sig.set(FeedType::Global);
        cache_key = FeedCacheKey::Global;
    }
    let delta_ids: Vec<EventId> = merged.iter().map(|i| i.event().id).collect();
    let rendered_final =
        feed_cache::merge_feed_items(rendered_feed_snapshot(ctx.feed_state), merged.clone());
    let next = deepest_cursor(*oldest_timestamp_sig.read(), &rendered_final);
    if next != *oldest_timestamp_sig.read() {
        oldest_timestamp_sig.set(next);
    }
    let with_pending = feed_cache::merge_feed_items(
        rendered_final.clone(),
        ctx.pending_posts.read().clone(),
    );
    prefetch_author_metadata(&with_pending).await;
    if is_stale() {
        return;
    }
    set_loaded_with_probe(
        &mut feed_state_sig,
        ctx.feed_reset_generation,
        rendered_final.clone(),
    );
    if !is_stale() {
        let store_fs = ctx.feed_state;
        let store_pending = ctx.pending_posts;
        let store_stale = stale;
        let store_token = token;
        spawn(async move {
            crate::platform::timer::sleep_ms(1500).await;
            if store_stale.is_stale(store_token) {
                return;
            }
            let snapshot = cache_store_snapshot(store_fs, store_pending, merged);
            if let Err(e) = feed_cache::store_feed_items(&cache_key, &snapshot).await {
                log::warn!("Failed to store feed to cache: {}", e);
            }
            if let Err(e) = feed_cache::run_eviction_if_needed().await {
                log::warn!("Failed to run cache eviction: {}", e);
            }
        });
    }
    if !is_stale() {
        if ctx.interaction_stream_handle.peek().is_none() {
            let items_for_counts = rendered_final.clone();
            let il = ctx.interactions_loaded;
            let ish = ctx.interaction_stream_handle;
            spawn(async move {
                fetch_and_stream_interactions(&items_for_counts, stale, token, il, ish).await
            });
        } else if !ctx.is_first_load {
            let mut flush_queue = ctx.pending_count_flush;
            let flush_nonce = ctx.count_flush_nonce;
            enqueue_count_anchors(&mut flush_queue, delta_ids);
            flush_nonce.bump();
        }
    }
    if !is_stale() && ctx.is_first_load && matches!(current_feed_type, FeedType::Following) {
        let items_for_relays = with_pending;
        spawn(async move {
            prefetch_author_metadata_with_relays(&items_for_relays).await;
        });
    }
    let follows_authors = matches!(
        current_feed_type,
        FeedType::Following | FeedType::FollowingWithReplies
    );
    if !is_stale() && !fell_back && follows_authors {
        let pk_for_sync = auth_store::get_pubkey().unwrap_or_default();
        spawn(async move {
            if let Ok(contacts) = nostr_client::fetch_contacts(pk_for_sync).await {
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

/// Run the shared network phase and — for cache-painted (stale-cache)
/// epochs — schedule the one-shot settle pass.
pub(super) async fn phase_with_settle(current_feed_type: &FeedType, ctx: &FeedPhaseCtx) {
    run_feed_network_phase(current_feed_type, ctx).await;
    if ctx.cache_top.is_none() {
        return;
    }
    let settle_type = current_feed_type.clone();
    let settle_ctx = FeedPhaseCtx {
        is_first_load: false,
        ..*ctx
    };
    let settle_stale = ctx.stale;
    let settle_token = ctx.token;
    crate::platform::spawn::spawn_catch_unwind("feed_settle_pass", async move {
        crate::platform::timer::sleep_ms(SETTLE_PASS_DELAY_MS).await;
        if settle_stale.is_stale(settle_token) {
            log::debug!("Settle pass skipped: epoch superseded");
            return;
        }
        log::info!("Settle pass: re-fetching feed against the warmed relay pool");
        run_feed_network_phase(&settle_type, &settle_ctx).await;
    });
}
