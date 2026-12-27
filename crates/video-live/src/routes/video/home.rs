//! YouTube-style `/videos` discovery hub:
//! - Single `52px` frosted sticky bar + `40px` view/topic pill rail (`VideoHubHeader`)
//! - Predictable YouTube rhythm on `All` tab:
//!   Featured 3-up → Shorts Strip (0ms `/videos/verts` playlist handoff) →
//!   Live Now Shelf (followed-live hosts pinned first) → More Videos Grid
//! - Full WoT hub roll-out (`WotTogglePill`, `WotAuthorCue`, `NoteFollowReportBanner`,
//!   fingerprint-partitioned cache)
//! - Viewport-batched engagement (`use_viewport_engagement_observer` +
//!   `spawn_coalesced_count_flush(..., 20)`) and virtualized `More Videos` grid
//!   (`use_windowed_list_scoped` + `PagingMode::Sentinel` + `LoadMoreNotice`).

use crate::components::icons::{ArrowRightLineIcon, FilmIcon, VideoIcon};
use crate::components::video::{LandscapeVideoCard, VertsGridCard, VideoGridSkeleton};
use crate::components::{ClientInitializing, LoadMoreNotice, MiniLiveStreamCard, NewItemsNotice};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    use_new_feed_items, use_paginated_feed_with_mode, use_stale_guard, use_user_lists,
    LiveSubscriptionFilter, PagingMode, Paint,
};
use crate::routes::video::header::{VideoHubHeader, VideoHubTab};
use crate::routes::video::live_discovery::{
    load_global_live_streams, load_live_directory_page, LiveStreamStatusFilter,
};
use crate::routes::video::video_feed::{
    self, extract_top_hashtags, load_shorts_for_source, VideoFeedParams, VideoFeedSide,
    VideoHubSource,
};
use crate::stores::social::{live_store, wot_store};
use crate::stores::video_store::{
    fetch_user_video_lists, set_verts_playlist_handoff, VideoCurationSet, VertsPlaylistHandoff,
    VertsSessionSource, VIDEO_OPEN_FEED_WOT_ONLY,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::video_kinds::{
    horizontal_kinds, is_horizontal_video, parse_video_event, PlaybackPreference,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, PublicKey};
use std::collections::HashSet;

fn matches_query(event: &Event, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let parsed = parse_video_event(event, PlaybackPreference::Adaptive);
    if parsed
        .title
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().contains(query_lower))
    {
        return true;
    }
    if parsed
        .description
        .to_ascii_lowercase()
        .contains(query_lower)
    {
        return true;
    }
    if parsed
        .hashtags
        .iter()
        .any(|h| h.to_ascii_lowercase().contains(query_lower))
    {
        return true;
    }
    let pk_hex = event.pubkey.to_hex();
    if let Some(profile) = crate::stores::profiles::get_cached_profile(&pk_hex) {
        if profile
            .display_name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(query_lower))
        {
            return true;
        }
        if profile
            .name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(query_lower))
        {
            return true;
        }
    }
    false
}

fn hub_source_to_verts_source(source: &VideoHubSource, wot_only: bool) -> VertsSessionSource {
    match source {
        VideoHubSource::Following => VertsSessionSource::Following,
        VideoHubSource::Discover => VertsSessionSource::HubShelf {
            label: "Shorts".to_string(),
            wot_only,
        },
        VideoHubSource::PeopleList { id, name, authors } => VertsSessionSource::PeopleList {
            id: id.clone(),
            name: name.clone(),
            authors: authors.clone(),
        },
        VideoHubSource::VideoList {
            naddr,
            title,
            coords,
            event_ids,
        } => VertsSessionSource::VideoList {
            naddr: naddr.clone(),
            title: title.clone(),
            coords: coords.clone(),
            event_ids: event_ids.clone(),
        },
        VideoHubSource::Relay { url, label } => VertsSessionSource::Relay {
            url: url.clone(),
            label: label.clone(),
        },
        VideoHubSource::Hashtag(tag) => VertsSessionSource::Hashtag { tag: tag.clone() },
    }
}

#[component]
pub fn Videos() -> Element {
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let default_source = if is_authenticated {
        VideoHubSource::Following
    } else {
        VideoHubSource::Discover
    };
    let mut requested_source = use_signal(|| default_source.clone());
    let mut effective_source = use_signal(|| default_source);
    let mut active_tab = use_signal(|| VideoHubTab::All);
    let mut shelf_refresh = use_signal(|| 0u32);
    let search_query = use_signal(String::new);
    let followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);

    let mut recent_verts = use_signal(Vec::<Event>::new);
    let mut loading_verts = use_signal(|| true);
    let verts_stale = use_stale_guard();

    let mut recent_live_streams = use_signal(Vec::<Event>::new);
    let mut loading_live = use_signal(|| true);
    let live_stale = use_stale_guard();

    let mut user_video_lists: Signal<Vec<VideoCurationSet>> = use_signal(Vec::new);
    let (people_lists, _lists_loading, _lists_err, _lists_refresh) = use_user_lists();

    let wot_only = *VIDEO_OPEN_FEED_WOT_ONLY.read();
    let _wot_ver = *wot_store::WOT_VERSION.read();

    // Load user's NIP-51 Kind 30005 Video Lists once signed-in relays are ready.
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    use_effect(use_reactive(
        (&has_signer, &relays_applied),
        move |(signed_in, ready)| {
            if !signed_in || !ready {
                if !signed_in {
                    user_video_lists.set(Vec::new());
                }
                return;
            }
            spawn(async move {
                let lists = fetch_user_video_lists().await;
                user_video_lists.set(lists);
            });
        },
    ));

    let side = VideoFeedSide {
        effective_source,
        followed,
    };

    let params = VideoFeedParams {
        source: requested_source.read().clone(),
        wot_only,
    };
    let feed = use_paginated_feed_with_mode(
        params,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        move |params: VideoFeedParams, until: Option<u64>, paint: Paint<Event>| async move {
            video_feed::page(params, until, paint, side).await
        },
        video_feed::feed_key,
        PagingMode::Sentinel,
    );

    // Viewport-batched engagement observer (`<= 20` IDs per flush).
    let hub_container_id = use_hook(|| format!("nb-videos-hub-{}", uuid::Uuid::new_v4()));
    let pending_engagement: Signal<Vec<EventId>> = use_signal(Vec::new);
    let flush_nonce = use_stale_guard();
    let engagement_handle = use_viewport_engagement_observer(
        Some(hub_container_id.clone()),
        pending_engagement,
        flush_nonce,
    );
    let tracked_flush = flush_nonce.track();
    use_effect(use_reactive(&tracked_flush, move |nonce| {
        spawn_coalesced_count_flush(nonce, flush_nonce, pending_engagement, 20);
    }));

    // Shorts shelf: coordinated with the active source & WoT toggle.
    use_effect(move || {
        let _refresh = *shelf_refresh.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !relays_applied {
            return;
        }
        let scope = effective_source.read().clone();
        let wot = *VIDEO_OPEN_FEED_WOT_ONLY.read();
        let known_followed = followed.read().clone();
        let token = verts_stale.bump();
        loading_verts.set(true);
        spawn(async move {
            let result = load_shorts_for_source(&scope, known_followed, wot).await;
            if verts_stale.is_stale(token) {
                return;
            }
            match result {
                Ok(verts) => recent_verts.set(verts),
                Err(e) => log::warn!("Failed to load shorts shelf: {e}"),
            }
            loading_verts.set(false);
        });
    });

    // Live Now shelf: pins followed-live hosts first, respects WoT toggle on open feeds.
    use_effect(move || {
        let _refresh = *shelf_refresh.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !relays_applied {
            return;
        }
        let scope = effective_source.read().clone();
        let wot = *VIDEO_OPEN_FEED_WOT_ONLY.read();
        let token = live_stale.bump();
        loading_live.set(true);
        spawn(async move {
            let result = load_live_shelf(&scope, wot).await;
            if live_stale.is_stale(token) {
                return;
            }
            match result {
                Ok(streams) => recent_live_streams.set(streams),
                Err(e) => log::warn!("Failed to load live streams shelf: {e}"),
            }
            loading_live.set(false);
        });
    });

    let current_scope = effective_source.read().clone();
    let live_filter = match &current_scope {
        VideoHubSource::Following => match side.followed.read().as_ref() {
            Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                base: Filter::new().kinds(horizontal_kinds()),
                authors: authors.clone(),
            }),
            _ => None,
        },
        VideoHubSource::Discover => Some(LiveSubscriptionFilter::Global(
            Filter::new().kinds(horizontal_kinds()),
        )),
        _ => None,
    };
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        current_scope.as_feed_type(),
        video_feed::feed_key,
        move |event: &Event| {
            if !is_horizontal_video(event.kind.as_u16()) {
                return false;
            }
            let scope = effective_source.peek().clone();
            match scope {
                VideoHubSource::Following => side
                    .followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey)),
                VideoHubSource::Discover => {
                    let apply_wot =
                        *VIDEO_OPEN_FEED_WOT_ONLY.peek() && wot_store::is_wot_active();
                    !apply_wot || wot_store::is_known_or_trusted(&event.pubkey.to_hex())
                }
                _ => false,
            }
        },
    );

    let query_lower = search_query.read().trim().to_ascii_lowercase();
    let raw_horizontal: Vec<Event> = feed
        .items
        .read()
        .iter()
        .filter(|e| is_horizontal_video(e.kind.as_u16()))
        .cloned()
        .collect();
    let raw_verts = recent_verts.read().clone();
    let raw_live = recent_live_streams.read().clone();

    // Dynamic #hashtag topic chips extracted from loaded videos + shorts.
    let mut topic_pool = raw_horizontal.clone();
    topic_pool.extend(raw_verts.iter().cloned());
    let topic_tags = extract_top_hashtags(&topic_pool, 12);

    let horizontal_items: Vec<Event> = raw_horizontal
        .into_iter()
        .filter(|e| matches_query(e, &query_lower))
        .collect();
    let filtered_verts: Vec<Event> = raw_verts
        .into_iter()
        .filter(|e| matches_query(e, &query_lower))
        .collect();
    let filtered_live: Vec<Event> = raw_live
        .into_iter()
        .filter(|e| {
            if query_lower.is_empty() {
                return true;
            }
            nostrblue_protocol::nips::nip53::parse_live_stream(e).is_some_and(|p| {
                p.title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(&query_lower))
                    || p.summary
                        .as_deref()
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&query_lower))
                    || p.tags
                        .iter()
                        .any(|h| h.to_ascii_lowercase().contains(&query_lower))
            })
        })
        .collect();

    let any_loading = *loading_verts.read()
        || *loading_live.read()
        || *feed.loading.read()
        || *feed.loading_more.read();
    let initial_videos_loading = (!*feed.ready.read()
        || *feed.loading.read()
        || !*feed.settled.read())
        && horizontal_items.is_empty();
    let tab = *active_tab.read();
    let show_wot_cue = current_scope.is_open_feed();

    // Zero duplicate cards: Featured takes items[0..3], More Videos takes items[3..].
    let (featured_slice, more_slice): (&[Event], &[Event]) =
        if tab == VideoHubTab::All && horizontal_items.len() > 3 && query_lower.is_empty() {
            horizontal_items.split_at(3)
        } else if tab == VideoHubTab::All && query_lower.is_empty() {
            (horizontal_items.as_slice(), &[])
        } else {
            (&[], horizontal_items.as_slice())
        };

    let videos_list_id = use_hook(|| format!("nb-videos-grid-{}", uuid::Uuid::new_v4()));
    let videos_head_key = more_slice.first().map(|e| e.id.to_hex());
    let videos_window = crate::hooks::use_windowed_list_scoped(
        more_slice.len(),
        videos_head_key,
        Some(videos_list_id.clone()),
        crate::hooks::WindowConfig {
            estimated_item_height_px: 120.0,
            ..crate::hooks::WindowConfig::FEED
        },
    );
    let visible_more_videos = &more_slice[videos_window.range()];
    let nav = navigator();

    rsx! {
        div { id: "{hub_container_id}", class: "min-h-screen bg-background",
            VideoHubHeader {
                active_source: current_scope.clone(),
                active_tab: tab,
                live_count: filtered_live.len(),
                loading: any_loading,
                wot_only,
                search_query,
                people_lists: people_lists.read().clone(),
                video_lists: user_video_lists.read().clone(),
                topic_tags,
                on_select_source: move |next: VideoHubSource| {
                    requested_source.set(next.clone());
                    effective_source.set(next);
                    engagement_handle.reset();
                },
                on_select_tab: move |next: VideoHubTab| {
                    active_tab.set(next);
                    engagement_handle.reset();
                },
                on_toggle_wot: move |_| {
                    VIDEO_OPEN_FEED_WOT_ONLY.with_mut(|v| *v = !*v);
                    engagement_handle.reset();
                },
                on_refresh: move |_| {
                    feed.refresh.call(());
                    shelf_refresh.with_mut(|n| *n = n.wrapping_add(1));
                    engagement_handle.reset();
                },
            }

            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 py-5 space-y-8",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else {
                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "video",
                        plural: "videos",
                        sticky_top_class: Some("top-[96px]"),
                        on_show: move |_| {
                            new_items.show.call(());
                            shelf_refresh.with_mut(|n| *n = n.wrapping_add(1));
                        },
                    }

                    // 1. Featured 3-up Hero Row (All tab only; never duplicated in More Videos)
                    if tab == VideoHubTab::All && query_lower.is_empty() {
                        if initial_videos_loading {
                            section {
                                h2 { class: "text-base sm:text-lg font-semibold mb-3.5", "Featured" }
                                div { class: "grid grid-cols-1 md:grid-cols-3 gap-5",
                                    for i in 0..3 {
                                        VideoGridSkeleton { key: "feat-skel-{i}", tall: false }
                                    }
                                }
                            }
                        } else if !featured_slice.is_empty() {
                            section {
                                h2 { class: "text-base sm:text-lg font-semibold mb-3.5", "Featured" }
                                div { class: "grid grid-cols-1 md:grid-cols-3 gap-5",
                                    for event in featured_slice.iter() {
                                        LandscapeVideoCard {
                                            key: "feat-{event.id}",
                                            event: event.clone(),
                                            featured: true,
                                            show_wot_cue,
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // 2. Shorts / Verts Shelf (0ms playlist handoff to `/videos/verts`)
                    if tab == VideoHubTab::All || tab == VideoHubTab::Shorts {
                        section {
                            div { class: "mb-3.5 flex items-center justify-between gap-4",
                                h2 { class: "text-base sm:text-lg font-semibold flex items-center gap-2",
                                    FilmIcon { class: "w-4 h-4 text-primary".to_string() }
                                    span { "Shorts" }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs sm:text-sm font-medium text-primary hover:text-primary/80 transition cursor-pointer",
                                    onclick: {
                                        let all_shorts = filtered_verts.clone();
                                        let src = current_scope.clone();
                                        move |_| {
                                            if !all_shorts.is_empty() {
                                                set_verts_playlist_handoff(VertsPlaylistHandoff {
                                                    source: hub_source_to_verts_source(&src, wot_only),
                                                    events: all_shorts.clone(),
                                                    initial_index: 0,
                                                    has_more: true,
                                                    oldest_timestamp: all_shorts
                                                        .iter()
                                                        .map(|e| e.created_at.as_secs())
                                                        .min(),
                                                    back_route: Some(crate::route_paths::videos().into()),
                                                });
                                            }
                                            nav.push(crate::route_paths::videos_verts());
                                        }
                                    },
                                    span { "Open Verts player" }
                                    ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if *loading_verts.read() && filtered_verts.is_empty() {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6 gap-3",
                                    for i in 0..6 {
                                        VideoGridSkeleton { key: "short-skel-{i}", tall: true }
                                    }
                                }
                            } else if filtered_verts.is_empty() {
                                if tab == VideoHubTab::Shorts {
                                    div { class: "text-center py-12 text-sm text-muted-foreground",
                                        "No shorts found in {current_scope.label()} right now."
                                    }
                                }
                            } else {
                                {
                                    let limit = if tab == VideoHubTab::All { 6 } else { 36 };
                                    let container_cls = if tab == VideoHubTab::All {
                                        "flex gap-3 overflow-x-auto snap-x snap-mandatory pb-1 scrollbar-hide md:grid md:grid-cols-4 lg:grid-cols-6 md:overflow-visible"
                                    } else {
                                        "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6 gap-3"
                                    };
                                    let item_cls = if tab == VideoHubTab::All {
                                        "w-[42vw] sm:w-[28vw] md:w-auto shrink-0 snap-start"
                                    } else {
                                        ""
                                    };
                                    let playlist_events = filtered_verts.clone();
                                    let src_for_cards = current_scope.clone();
                                    rsx! {
                                        div { class: "{container_cls}",
                                            for (idx, event) in filtered_verts.iter().take(limit).enumerate() {
                                                {
                                                    let events_clone = playlist_events.clone();
                                                    let src_clone = src_for_cards.clone();
                                                    rsx! {
                                                        div { key: "short-{event.id}", class: "{item_cls}",
                                                            VertsGridCard {
                                                                event: event.clone(),
                                                                show_wot_cue,
                                                                on_open: move |_| {
                                                                    set_verts_playlist_handoff(VertsPlaylistHandoff {
                                                                        source: hub_source_to_verts_source(&src_clone, wot_only),
                                                                        events: events_clone.clone(),
                                                                        initial_index: idx,
                                                                        has_more: true,
                                                                        oldest_timestamp: events_clone
                                                                            .iter()
                                                                            .map(|e| e.created_at.as_secs())
                                                                            .min(),
                                                                        back_route: Some(crate::route_paths::videos().into()),
                                                                    });
                                                                    nav.push(crate::route_paths::videos_verts());
                                                                },
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // 3. Live Now Shelf (followed-live hosts pinned first)
                    if tab == VideoHubTab::All || tab == VideoHubTab::Live {
                        section {
                            div { class: "mb-3.5 flex items-center justify-between gap-4",
                                h2 { class: "text-base sm:text-lg font-semibold flex items-center gap-2",
                                    span { class: "w-2.5 h-2.5 rounded-full bg-red-500 animate-pulse" }
                                    span { "Live Now" }
                                    if !filtered_live.is_empty() {
                                        span { class: "text-xs font-medium text-muted-foreground tabular-nums",
                                            "({filtered_live.len()})"
                                        }
                                    }
                                }
                                Link {
                                    to: crate::route_paths::videos_live(),
                                    class: "inline-flex items-center gap-1 text-xs sm:text-sm font-medium text-primary hover:text-primary/80 transition",
                                    span { "All live streams" }
                                    ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if *loading_live.read() && filtered_live.is_empty() {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4",
                                    for i in 0..4 {
                                        VideoGridSkeleton { key: "live-skel-{i}", tall: false }
                                    }
                                }
                            } else if filtered_live.is_empty() {
                                if tab == VideoHubTab::Live {
                                    div { class: "text-center py-12 text-sm text-muted-foreground",
                                        "No live streams currently active."
                                    }
                                }
                            } else {
                                {
                                    let limit = if tab == VideoHubTab::All { 4 } else { 24 };
                                    rsx! {
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4",
                                            for event in filtered_live.iter().take(limit) {
                                                MiniLiveStreamCard {
                                                    key: "live-{event.id}",
                                                    event: event.clone(),
                                                    show_wot_cue,
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // 4. More Videos / Latest Videos virtualized grid + sentinel pagination
                    if tab == VideoHubTab::All || tab == VideoHubTab::Videos {
                        section {
                            if tab == VideoHubTab::All && !more_slice.is_empty() {
                                h2 { class: "text-base sm:text-lg font-semibold mb-3.5", "More Videos" }
                            } else if tab == VideoHubTab::Videos {
                                h2 { class: "text-base sm:text-lg font-semibold mb-3.5", "Latest Videos" }
                            }
                            if let Some(err) = feed.error.read().as_ref() {
                                div { class: "text-center py-12 space-y-3",
                                    p { class: "text-sm text-destructive", "Error: {err}" }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| feed.refresh.call(()),
                                        "Try Again"
                                    }
                                }
                            } else if initial_videos_loading {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for i in 0..8 {
                                        VideoGridSkeleton { key: "grid-skel-{i}", tall: false }
                                    }
                                }
                            } else if horizontal_items.is_empty() && !*feed.loading.read() {
                                div { class: "text-center py-12 space-y-2",
                                    div { class: "flex justify-center",
                                        VideoIcon { class: "w-12 h-12 text-muted-foreground/60".to_string() }
                                    }
                                    h3 { class: "text-base font-semibold", "No videos found" }
                                    p { class: "text-sm text-muted-foreground",
                                        "Videos from {current_scope.label()} will appear here."
                                    }
                                }
                            } else {
                                if !more_slice.is_empty() {
                                    div { id: "{videos_list_id}",
                                        if videos_window.top_spacer_px > 0.0 {
                                            div {
                                                aria_hidden: "true",
                                                style: "height: {videos_window.top_spacer_px:.0}px;",
                                            }
                                        }
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-4",
                                            for (offset, event) in visible_more_videos.iter().enumerate() {
                                                div {
                                                    key: "vid-{event.id}",
                                                    class: "nb-virtual-item",
                                                    "data-virtual-index": "{videos_window.start + offset}",
                                                    LandscapeVideoCard {
                                                        event: event.clone(),
                                                        featured: false,
                                                        show_wot_cue,
                                                    }
                                                }
                                            }
                                        }
                                        if videos_window.bottom_spacer_px > 0.0 {
                                            div {
                                                aria_hidden: "true",
                                                style: "height: {videos_window.bottom_spacer_px:.0}px;",
                                            }
                                        }
                                    }
                                }

                                // Infinite-scroll sentinel + manual retry fallback
                                if feed.load_more_error.read().is_some() {
                                    LoadMoreNotice {
                                        on_retry: move |_| feed.retry_load_more.call(()),
                                    }
                                }
                                if *feed.has_more.read() && feed.load_more_error.read().is_none() {
                                    div {
                                        id: "{feed.sentinel_id}",
                                        class: "flex justify-center mt-8",
                                        button {
                                            r#type: "button",
                                            class: "px-5 py-2 rounded-full bg-muted hover:bg-accent text-sm font-medium transition disabled:opacity-50 cursor-pointer",
                                            disabled: *feed.loading_more.read(),
                                            onclick: move |_| feed.load_more.call(()),
                                            if *feed.loading_more.read() {
                                                "Loading more videos..."
                                            } else {
                                                "Load More Videos"
                                            }
                                        }
                                    }
                                } else if !horizontal_items.is_empty() {
                                    div { class: "text-center py-6 text-xs text-muted-foreground",
                                        "You've reached the end"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Load live streams for the `/videos` Live Now shelf, pinning followed-live
/// broadcasts first and filtering by WoT when open-feed WoT mode is enabled.
async fn load_live_shelf(scope: &VideoHubSource, wot_only: bool) -> Result<Vec<Event>, String> {
    let apply_wot = scope.is_open_feed() && wot_only && wot_store::is_wot_active();
    let mut combined = Vec::new();
    let mut seen_ids: HashSet<EventId> = HashSet::new();

    match scope {
        VideoHubSource::Following => {
            let dir = load_live_directory_page(None, LiveStreamStatusFilter::Live).await?;
            for ev in dir.following_events {
                if seen_ids.insert(ev.id) {
                    combined.push(ev);
                }
            }
            if combined.is_empty() {
                for ev in dir.global_events {
                    if seen_ids.insert(ev.id) {
                        combined.push(ev);
                    }
                }
            }
        }
        _ => {
            // Pin any currently live followed hosts ahead of global streams.
            for ev in live_store::FOLLOWING_LIVE_STREAMS.peek().iter() {
                if seen_ids.insert(ev.id) {
                    combined.push(ev.clone());
                }
            }
            let (global_streams, _, _) =
                load_global_live_streams(None, LiveStreamStatusFilter::Live).await?;
            for ev in global_streams {
                if apply_wot && !wot_store::is_known_or_trusted(&ev.pubkey.to_hex()) {
                    continue;
                }
                if seen_ids.insert(ev.id) {
                    combined.push(ev);
                }
            }
        }
    }

    Ok(combined)
}
