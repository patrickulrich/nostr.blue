//! `/photos` — Path-inspired Visual Moments Journal + Contact Sheet Grid.
//!
//! Features:
//! - Unified single-row `PhotosHeader` (Circle selector, Journal/Grid toggle, SVG refresh)
//! - Edge-to-edge `StoriesRail` (refreshed in parallel with the photo feed)
//! - Path-inspired **Timeline Spine + Day Chapters** (`sm:`+ left rail & day divider pills)
//! - Adaptive **Contact Sheet Grid** (`PHOTOS_WIDE_MODE` synced cleanly)
//! - Viewport `onvisible` engagement micro-batching (`<= 20` IDs/batch — fixes the
//!   `LARGE_INTERACTION_BATCH_SKIP` zero-counts bug) + live `stream_interaction_counts_global`
//! - `PhotoCommentsSheet` + `CloseFriendsModal` mounted at route root

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::{Event, EventId, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::nip68::{day_bucket_key, day_bucket_label, PhotoPost, KIND_PICTURE};

use super::grid::{PhotoGrid, PhotoGridSkeleton};
use super::header::PhotosHeader;
use super::loader::{
    load_photos_page, local_tz_offset_secs, PhotosFeedSource, PHOTOS_OPEN_FEED_WOT_ONLY,
};
use crate::components::icons::{
    AlertTriangleIcon, CameraIcon, RefreshIcon, ShieldIcon, StarFilledIcon, XIcon,
};
use crate::components::{
    CloseFriendsModal, LoadMoreNotice, MomentCard, NewItemsNotice, PhotoCardSkeleton,
    PhotoCommentsSheet, StoriesRail,
};
use crate::hooks::{
    merge_global_interactions_batch, use_new_feed_items_typed, use_paginated_feed,
    use_stale_guard, use_user_lists, use_windowed_list_scoped, LiveSubscriptionFilter, Paint,
    WindowConfig,
};
use crate::services::aggregation::{
    fetch_interaction_counts_batch_micro, stream_interaction_counts_global, InteractionStreamHandle,
};
use crate::stores::close_friends_store::{
    list::ensure_close_friends_loaded, CLOSE_FRIENDS_MEMBERS, CLOSE_FRIENDS_REVISION,
};
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::stores::ui::back_navigation::PHOTOS_WIDE_MODE;
use crate::stores::ui::settings_store::{PhotosViewMode, SETTINGS};

/// Micro-batch size for viewport engagement fetches (strictly `< LARGE_INTERACTION_BATCH_SKIP = 30`).
const VIEWPORT_COUNT_BATCH_SIZE: usize = 20;

#[component]
pub fn Photos() -> Element {
    let mut requested_source = use_signal(|| PhotosFeedSource::Following);
    let effective_source = use_signal(|| PhotosFeedSource::Following);
    let followed_authors: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);
    let mut open_feed_wot_only = PHOTOS_OPEN_FEED_WOT_ONLY.signal();

    let initial_mode = SETTINGS.peek().photos_view_mode;
    let mut view_mode = use_signal(move || initial_mode);
    let mut comments_post = use_signal(|| Option::<PhotoPost>::None);
    let mut show_close_friends_modal = use_signal(|| false);

    // Hydrate NIP-51 People Lists ("Your Circles") + Close Friends list lazily
    let (user_lists, _lists_loading, _lists_error, _refresh_lists) = use_user_lists();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    use_effect(use_reactive!(|has_signer| {
        if has_signer {
            spawn(async {
                let _ = ensure_close_friends_loaded().await;
            });
        }
    }));

    // Sync PHOTOS_WIDE_MODE for Contact Sheet Grid & clean up on unmount
    let current_mode = *view_mode.read();
    use_effect(use_reactive!(|current_mode| {
        *PHOTOS_WIDE_MODE.write() = current_mode == PhotosViewMode::Grid;
    }));
    use_drop(move || {
        *PHOTOS_WIDE_MODE.write() = false;
    });

    // Reactively re-run Close Friends feed when new private gifts arrive and
    // re-run open feeds when the 1-tap WoT filter or WoT index changes.
    let cf_rev = *CLOSE_FRIENDS_REVISION.read();
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let wot_pref = *open_feed_wot_only.read();
    let current_source = requested_source.read().clone();
    let effective_wot = current_source.is_open_feed() && wot_pref && wot_active;
    let feed_key = (
        current_source.clone(),
        if matches!(current_source, PhotosFeedSource::CloseFriends) {
            cf_rev
        } else {
            0
        },
        effective_wot,
    );

    let feed = use_paginated_feed(
        feed_key,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        move |(src, _rev, wot_only): (PhotosFeedSource, u64, bool),
              until: Option<u64>,
              paint: Paint<Arc<PhotoPost>>| {
            let effective_source = effective_source;
            let followed_authors = followed_authors;
            async move {
                load_photos_page(src, wot_only, until, paint, effective_source, followed_authors)
                    .await
            }
        },
        |post: &Arc<PhotoPost>| post.id.clone(),
    );

    // Live subscription for public new-items notice
    let eff_snapshot = effective_source.read().clone();
    let live_filter = match &eff_snapshot {
        PhotosFeedSource::Following | PhotosFeedSource::PeopleList(_) => {
            match followed_authors.read().as_ref() {
                Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                    base: Filter::new().kind(Kind::Custom(KIND_PICTURE)),
                    authors: authors.clone(),
                }),
                _ => None,
            }
        }
        PhotosFeedSource::Discover => Some(LiveSubscriptionFilter::Global(
            Filter::new().kind(Kind::Custom(KIND_PICTURE)),
        )),
        PhotosFeedSource::Hashtag(tag) => Some(LiveSubscriptionFilter::Global(
            Filter::new()
                .kind(Kind::Custom(KIND_PICTURE))
                .hashtag(tag.clone()),
        )),
        PhotosFeedSource::AroundMe { geohash, .. } => Some(LiveSubscriptionFilter::Global(
            Filter::new()
                .kind(Kind::Custom(KIND_PICTURE))
                .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_G, geohash.clone()),
        )),
        PhotosFeedSource::CloseFriends | PhotosFeedSource::Relay(_) => None,
    };

    let new_items = use_new_feed_items_typed(
        &feed,
        live_filter,
        (eff_snapshot.clone(), effective_wot),
        |post: &Arc<PhotoPost>| post.id.clone(),
        |event: &Event| event.id.to_hex(),
        move |event: &Event| {
            if PhotoPost::parse_public(event).is_none() {
                return false;
            }
            let cur = effective_source.peek().clone();
            match &cur {
                PhotosFeedSource::Following | PhotosFeedSource::PeopleList(_) => followed_authors
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey)),
                PhotosFeedSource::CloseFriends | PhotosFeedSource::Relay(_) => false,
                _ => {
                    let pk_hex = event.pubkey.to_hex();
                    let trusted = wot_store::is_known_or_trusted(&pk_hex);
                    if *open_feed_wot_only.peek() && wot_store::is_wot_active() && !trusted {
                        return false;
                    }
                    crate::stores::social::content_policy::check_broadcast_spam_readonly(
                        event, trusted,
                    )
                    .is_clean()
                }
            }
        },
    );

    // Viewport engagement micro-batcher (`<= 20` IDs/batch) + live interaction stream
    let mut visible_queue = use_signal(Vec::<EventId>::new);
    let mut fetched_ids = use_signal(HashSet::<String>::new);
    let flush_guard = use_stale_guard();
    let mut interaction_stream = use_signal(|| Option::<InteractionStreamHandle>::None);
    let stream_guard = use_stale_guard();

    // Debounced micro-batch flush whenever `visible_queue` receives newly visible cards
    use_effect(move || {
        let queue_len = visible_queue.read().len();
        if queue_len == 0 {
            return;
        }
        let token = flush_guard.bump();
        spawn(async move {
            crate::platform::timer::sleep_ms(220).await;
            if flush_guard.is_stale(token) {
                return;
            }
            loop {
                if flush_guard.is_stale(token) {
                    return;
                }
                let batch: Vec<EventId> = {
                    let mut q = visible_queue.write();
                    if q.is_empty() {
                        break;
                    }
                    let take = q.len().min(VIEWPORT_COUNT_BATCH_SIZE);
                    q.drain(0..take).collect()
                };
                if batch.is_empty() {
                    break;
                }
                if let Ok(counts) =
                    fetch_interaction_counts_batch_micro(batch, Duration::from_secs(6)).await
                    && !counts.is_empty()
                {
                    merge_global_interactions_batch(&counts);
                }
            }
        });
    });

    // Keep ONE live interaction stream subscribed to the top visible public photos
    let items_signal = feed.items;
    let stream_ids_memo = use_memo(move || {
        items_signal
            .read()
            .iter()
            .filter(|p| !p.is_private)
            .take(30)
            .filter_map(|p| EventId::from_hex(&p.id).ok())
            .collect::<Vec<_>>()
    });
    use_effect(move || {
        let ids = stream_ids_memo.read().clone();
        if ids.is_empty() {
            return;
        }
        let token = stream_guard.bump();
        spawn(async move {
            let prev = interaction_stream.take();
            if let Some(prev) = prev {
                prev.unsubscribe().await;
            }
            if stream_guard.is_stale(token) {
                return;
            }
            if let Ok(handle) = stream_interaction_counts_global(ids, None).await {
                if !stream_guard.is_stale(token) {
                    interaction_stream.set(Some(handle));
                } else {
                    handle.unsubscribe().await;
                }
            }
        });
    });
    use_drop(move || {
        if let Some(handle) = interaction_stream.write().take() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "photos_interaction_stream_drop",
                async move {
                    handle.unsubscribe().await;
                },
            );
        }
    });

    // Seed initial top 16 visible photos into micro-batch queue so above-the-fold
    // cards receive counts immediately even before scroll events fire.
    use_effect(move || {
        let initial_public: Vec<(String, EventId)> = items_signal
            .read()
            .iter()
            .filter(|p| !p.is_private)
            .take(16)
            .filter_map(|p| EventId::from_hex(&p.id).ok().map(|eid| (p.id.clone(), eid)))
            .collect();
        if initial_public.is_empty() {
            return;
        }
        let mut to_add = Vec::new();
        {
            let mut seen = fetched_ids.write();
            for (hex, eid) in initial_public {
                if seen.insert(hex) {
                    to_add.push(eid);
                }
            }
        }
        if !to_add.is_empty() {
            let mut q = visible_queue.write();
            for eid in to_add {
                if !q.contains(&eid) {
                    q.push(eid);
                }
            }
        }
    });

    let refresh = feed.refresh;
    let retry_load_more = feed.retry_load_more;
    let loading = feed.loading;
    let loading_more = feed.loading_more;
    let ready = feed.ready;
    let settled = feed.settled;
    let error = feed.error;
    let load_more_error = feed.load_more_error;
    let has_more = feed.has_more;
    let sentinel_id = feed.sentinel_id.clone();

    let photos_list_id = use_hook(|| format!("nb-photos-list-{}", uuid::Uuid::new_v4()));
    let items_guard = items_signal.read();
    let total_items = items_guard.len();
    let photos_head_key = items_guard.first().map(|p| p.id.clone());
    let photos_window = use_windowed_list_scoped(
        total_items,
        photos_head_key,
        Some(photos_list_id.clone()),
        WindowConfig::PHOTOS,
    );
    let visible_slice: Vec<Arc<PhotoPost>> = items_guard[photos_window.range()].to_vec();
    let grid_snapshot: Vec<Arc<PhotoPost>> = if current_mode == PhotosViewMode::Grid {
        items_guard.clone()
    } else {
        Vec::new()
    };
    drop(items_guard);

    let now_secs = crate::platform::timestamp::now_secs();
    let tz_offset = use_hook(local_tz_offset_secs);

    let on_refresh_all = Callback::new(move |_: ()| {
        refresh.call(());
        spawn(crate::stores::stories_store::loader::refresh_stories());
    });

    let on_hashtag_select = move |tag: String| {
        let clean = tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() {
            requested_source.set(PhotosFeedSource::Hashtag(clean));
        }
    };

    let on_location_select = move |(loc, geohash_opt): (String, Option<String>)| {
        if let Some(gh) = geohash_opt {
            let prefix: String = gh.chars().take(4).collect();
            if !prefix.is_empty() {
                requested_source.set(PhotosFeedSource::AroundMe {
                    geohash: prefix,
                    label: loc,
                });
            }
        }
    };

    let is_initial_loading = !*ready.read()
        || ((*loading.read() || (!*settled.read() && error.read().is_none())) && total_items == 0);

    let container_max_w = if current_mode == PhotosViewMode::Grid {
        "max-w-[1040px] mx-auto px-2 sm:px-4"
    } else {
        "max-w-[660px] mx-auto px-2.5 sm:px-4"
    };

    let cf_members_empty = CLOSE_FRIENDS_MEMBERS.read().is_empty();
    let is_open_source = eff_snapshot.is_open_feed();
    let show_wot_chip = is_open_source && wot_pref;

    rsx! {
        div { class: "min-h-screen pb-16",
            PhotosHeader {
                active_source: eff_snapshot.clone(),
                view_mode: current_mode,
                loading: *loading.read() || *loading_more.read(),
                wot_only: wot_pref,
                people_lists: user_lists.read().clone(),
                on_select_source: move |next: PhotosFeedSource| {
                    requested_source.set(next);
                },
                on_change_view_mode: move |mode: PhotosViewMode| {
                    view_mode.set(mode);
                },
                on_toggle_wot: move |_| {
                    let next = !*open_feed_wot_only.peek();
                    open_feed_wot_only.set(next);
                },
                on_refresh: move |_| on_refresh_all.call(()),
                on_open_close_friends: move |_| show_close_friends_modal.set(true),
            }

            // Edge-to-edge Stories rail
            div { class: "border-b border-border/50 bg-background/60",
                div { class: "{container_max_w} py-3",
                    StoriesRail {}
                }
            }

            // Active filter chip strip (for #hashtag, Around Me, Circle, Relay, and WoT only)
            if eff_snapshot.is_filtered() || show_wot_chip {
                div { class: "{container_max_w} pt-3 flex items-center flex-wrap gap-2",
                    if eff_snapshot.is_filtered() {
                        div { class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-primary/10 text-primary text-xs font-medium",
                            span { "Showing: {eff_snapshot.label()}" }
                            button {
                                r#type: "button",
                                class: "p-0.5 rounded-full hover:bg-primary/20 transition cursor-pointer",
                                aria_label: "Clear filter",
                                onclick: move |_| requested_source.set(PhotosFeedSource::Following),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    if show_wot_chip {
                        div { class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 text-xs font-medium",
                            ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { "Web of Trust only" }
                            button {
                                r#type: "button",
                                class: "p-0.5 rounded-full hover:bg-emerald-500/20 transition cursor-pointer",
                                aria_label: "Show all photos",
                                onclick: move |_| open_feed_wot_only.set(false),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }

            // Close Friends quick management banner when in Close Friends view
            if matches!(eff_snapshot, PhotosFeedSource::CloseFriends) {
                div { class: "{container_max_w} pt-3",
                    div { class: "flex items-center justify-between gap-3 px-4 py-3 rounded-2xl bg-emerald-500/10 border border-emerald-500/25",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            div { class: "w-8 h-8 rounded-full bg-emerald-500 text-white flex items-center justify-center shrink-0",
                                StarFilledIcon { class: "w-4 h-4".to_string() }
                            }
                            div { class: "min-w-0",
                                p { class: "text-sm font-semibold text-foreground truncate",
                                    "Close Friends Circle"
                                }
                                p { class: "text-xs text-muted-foreground truncate",
                                    if cf_members_empty {
                                        "Add trusted people to share encrypted private moments"
                                    } else {
                                        "{CLOSE_FRIENDS_MEMBERS.read().len()} people · End-to-end encrypted"
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-full bg-emerald-600 text-white text-xs font-semibold hover:bg-emerald-700 transition shrink-0 cursor-pointer",
                            onclick: move |_| show_close_friends_modal.set(true),
                            if cf_members_empty { "Set up" } else { "Manage" }
                        }
                    }
                }
            }

            // Main content area
            div { class: "{container_max_w} pt-4",
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "moment",
                    plural: "moments",
                    sticky_top_class: Some("top-[57px]"),
                    on_show: move |_| new_items.show.call(()),
                }

                if is_initial_loading {
                    if current_mode == PhotosViewMode::Grid {
                        PhotoGridSkeleton {}
                    } else {
                        div { class: "space-y-4",
                            PhotoCardSkeleton {}
                            PhotoCardSkeleton {}
                            PhotoCardSkeleton {}
                        }
                    }
                } else if let Some(err) = error.read().as_ref()
                    && !*loading.read()
                    && total_items == 0
                {
                    div { class: "py-14 px-6 text-center max-w-md mx-auto space-y-3",
                        div { class: "w-12 h-12 rounded-2xl bg-destructive/10 text-destructive flex items-center justify-center mx-auto",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold text-foreground",
                            "Unable to load photos"
                        }
                        p { class: "text-sm text-muted-foreground", "{err}" }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:opacity-90 transition cursor-pointer",
                            onclick: move |_| on_refresh_all.call(()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            "Try again"
                        }
                    }
                } else if total_items == 0 {
                    div { class: "py-16 px-6 text-center max-w-md mx-auto space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-muted-foreground flex items-center justify-center mx-auto",
                            if matches!(eff_snapshot, PhotosFeedSource::CloseFriends) {
                                StarFilledIcon { class: "w-7 h-7 text-emerald-500".to_string() }
                            } else if show_wot_chip {
                                ShieldIcon { class: "w-7 h-7 text-emerald-500".to_string() }
                            } else {
                                CameraIcon { class: "w-7 h-7".to_string() }
                            }
                        }
                        h3 { class: "text-lg font-semibold text-foreground",
                            if matches!(eff_snapshot, PhotosFeedSource::CloseFriends) {
                                "No private moments yet"
                            } else if show_wot_chip {
                                "No photos from your Web of Trust yet"
                            } else {
                                "No photos here yet"
                            }
                        }
                        p { class: "text-sm text-muted-foreground leading-relaxed",
                            if matches!(eff_snapshot, PhotosFeedSource::CloseFriends) {
                                "Share an encrypted photo from + → New Photo, or wait for friends who have added you to their Close Friends circle."
                            } else if show_wot_chip {
                                "No recent moments in this feed match your Web of Trust. Disable WoT filtering to browse everyone."
                            } else {
                                "Visual moments shared in this circle will appear along your journal timeline."
                            }
                        }
                        if matches!(eff_snapshot, PhotosFeedSource::CloseFriends) {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-emerald-600 text-white text-sm font-medium hover:bg-emerald-700 transition cursor-pointer",
                                onclick: move |_| show_close_friends_modal.set(true),
                                StarFilledIcon { class: "w-4 h-4".to_string() }
                                "Manage Close Friends"
                            }
                        } else if show_wot_chip {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:opacity-90 transition cursor-pointer",
                                onclick: move |_| open_feed_wot_only.set(false),
                                "Show all photos"
                            }
                        } else if !matches!(eff_snapshot, PhotosFeedSource::Discover) {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-muted hover:bg-accent text-foreground text-sm font-medium transition cursor-pointer",
                                onclick: move |_| requested_source.set(PhotosFeedSource::Discover),
                                "Explore Discover"
                            }
                        }
                    }
                } else if current_mode == PhotosViewMode::Grid {
                    PhotoGrid {
                        posts: grid_snapshot,
                        show_wot_cue: is_open_source,
                        on_open_comments: move |p| comments_post.set(Some(p)),
                        on_hashtag_click: on_hashtag_select,
                        on_location_click: on_location_select,
                    }
                } else {
                    // Path-inspired Visual Moments Journal with Timeline Spine + Day Chapters
                    div { id: "{photos_list_id}", class: "relative sm:pl-7",
                        // Subtle continuous vertical spine on sm+ viewports
                        div {
                            aria_hidden: "true",
                            class: "hidden sm:block absolute left-2.5 top-3 bottom-4 w-0.5 bg-gradient-to-b from-border via-border/70 to-transparent rounded-full pointer-events-none",
                        }

                        if photos_window.top_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {photos_window.top_spacer_px:.0}px;",
                            }
                        }

                        {
                            let mut prev_bucket: Option<i64> = None;
                            rsx! {
                                for (offset, post) in visible_slice.iter().enumerate() {
                                    {
                                        let bucket = day_bucket_key(post.created_at, tz_offset);
                                        let show_day_header = prev_bucket != Some(bucket);
                                        prev_bucket = Some(bucket);
                                        let day_label = if show_day_header {
                                            Some(day_bucket_label(post.created_at, now_secs, tz_offset))
                                        } else {
                                            None
                                        };
                                        let dot_class = if post.is_private {
                                            "bg-emerald-500 ring-emerald-500/20"
                                        } else if post.location.is_some() {
                                            "bg-amber-500 ring-amber-500/20"
                                        } else {
                                            "bg-primary ring-primary/20"
                                        };
                                        let post_id_vis = post.id.clone();
                                        let is_priv_vis = post.is_private;
                                        rsx! {
                                            div {
                                                key: "{post.id}",
                                                class: "nb-virtual-item relative pb-5",
                                                "data-virtual-index": "{photos_window.start + offset}",
                                                onvisible: move |evt: VisibleEvent| {
                                                    if !is_priv_vis
                                                        && evt.is_intersecting().unwrap_or(false)
                                                        && !fetched_ids.peek().contains(&post_id_vis)
                                                        && let Ok(eid) = EventId::from_hex(&post_id_vis)
                                                    {
                                                        fetched_ids.write().insert(post_id_vis.clone());
                                                        let mut q = visible_queue.write();
                                                        if !q.contains(&eid) {
                                                            q.push(eid);
                                                        }
                                                    }
                                                },

                                                if let Some(label) = day_label {
                                                    div { class: "relative flex items-center gap-2.5 mb-3 pt-1",
                                                        // Spine chapter ring on sm+
                                                        div {
                                                            aria_hidden: "true",
                                                            class: "hidden sm:flex absolute -left-[22px] w-3 h-3 rounded-full bg-background border-2 border-foreground/40 items-center justify-center",
                                                        }
                                                        span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-semibold tracking-tight bg-muted/80 text-foreground/85 border border-border/50",
                                                            "{label}"
                                                        }
                                                        div { class: "flex-1 h-px bg-border/50" }
                                                    }
                                                }

                                                // Semantic moment dot on the timeline spine (sm+)
                                                div {
                                                    aria_hidden: "true",
                                                    class: "hidden sm:block absolute -left-[20px] top-[22px] w-2 h-2 rounded-full ring-4 {dot_class}",
                                                }

                                                MomentCard {
                                                    post: (**post).clone(),
                                                    enable_global_interaction: false,
                                                    show_wot_cue: is_open_source,
                                                    on_open_comments: move |p| comments_post.set(Some(p)),
                                                    on_hashtag_click: on_hashtag_select,
                                                    on_location_click: on_location_select,
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if photos_window.bottom_spacer_px > 0.0 {
                            div {
                                aria_hidden: "true",
                                style: "height: {photos_window.bottom_spacer_px:.0}px;",
                            }
                        }
                    }
                }

                // Infinite scroll sentinel & end state
                if total_items > 0 {
                    if *has_more.read() {
                        if load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| retry_load_more.call(()),
                            }
                        }
                        div {
                            id: "{sentinel_id}",
                            class: "py-8 flex justify-center",
                            if *loading.read() || *loading_more.read() {
                                span { class: "inline-flex items-center gap-2 text-sm text-muted-foreground",
                                    span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                    "Loading earlier moments..."
                                }
                            }
                        }
                    } else {
                        div { class: "py-10 text-center text-xs text-muted-foreground",
                            "You've reached the beginning of this journal."
                        }
                    }
                }
                // Quiet below-the-fold Moodboards "feeds-out" rail (Design Guide §15)
                if total_items > 0 {
                    div { class: "mt-4 pt-4 border-t border-border/50",
                        crate::components::DomainBoardsRail {
                            domain: crate::stores::pin_boards_store::BoardDomainId::Moodboard,
                            heading: Some("Moodboards".to_string()),
                            subtitle: Some("Visual collections curated from photography and design".to_string()),
                            limit: 10,
                            hide_when_empty: true,
                        }
                    }
                }
            }

            // Slide-over Comments Sheet & Close Friends Modal
            PhotoCommentsSheet {
                post: comments_post.read().clone(),
                on_close: move |_| comments_post.set(None),
            }
            CloseFriendsModal { show: show_close_friends_modal }
        }
    }
}
