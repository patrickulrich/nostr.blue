//! Live Streaming Discovery Hub (`/videos/live`).
//!
//! - Single coordinated fetch (no duplicate Following/Global REQs) + instant DB first paint.
//! - Real-time Kind-30311 updates on both connected READ relays and the Livelier specialty bridge
//!   relay ingested directly into `event_cache::ADDRESSABLES` for O(1) live viewer/status updates.
//! - Featured Spotlight Hero carousel, dynamic `#tag` category rail, live search & sort bar,
//!   `Live Now` / `Upcoming` / `Replays` / `All` tabs, and a pinned Following Live rail.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    CheckCircleSolidIcon, ChevronLeftAltIcon, ChevronRightAltIcon, MiniStreamCardIcon,
    PlaySolidIcon, RefreshIcon, SearchIcon, SpinnerIcon, VideoCameraAlt2Icon, XIcon,
};
use crate::components::live::stream_card::format_stream_duration;
use crate::components::{
    ClientInitializing, LiveStreamPlayer, LoadMoreNotice, MiniLiveStreamCard, NewItemsNotice,
    PublishQueueIndicator, SensitiveGuard, UserAvatar, WotTogglePill,
};
use crate::hooks::{
    use_author_metadata, use_paginated_feed_with_local_cache, use_relay_subscription,
    use_relay_subscription_to, FeedPage, PagingMode, Paint,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::video::live_discovery::{
    filter_live_streams_by_status, load_live_directory_page, load_local_db_live_streams,
    sort_live_streams, LiveStreamSortOrder, LiveStreamStatusFilter,
};
use crate::stores::social::wot_store;
use crate::stores::video_store::VIDEO_OPEN_FEED_WOT_ONLY;
use crate::stores::{live_store, profiles};
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey};
use nostrblue_protocol::nips::nip53::{parse_live_stream, LiveStatus};
use std::collections::{HashMap, HashSet};

const CURATED_CATEGORIES: &[&str] = &[
    "bitcoin", "nostr", "music", "gaming", "podcast", "irl", "tech", "dev", "art",
];

/// Deduplication identity for addressable kind-30311 live streams.
pub(crate) fn stream_feed_key(event: &Event) -> (PublicKey, String) {
    (
        event.pubkey,
        crate::utils::event::tag_value(event, "d").unwrap_or_else(|| event.id.to_hex()),
    )
}

/// Convert a Following live-streams loader result into `(FeedPage, following_hidden)`.
#[cfg(test)]
pub(crate) fn finalize_following_live_page(
    until: Option<u64>,
    events: Vec<Event>,
    next_until: Option<u64>,
    hit_limit: bool,
    did_fallback: bool,
) -> Result<(FeedPage<Event>, bool), String> {
    if did_fallback && until.is_none() {
        return Ok((FeedPage::ending_at(Vec::new(), |_| 0, Some(false)), true));
    }
    if did_fallback && until.is_some() {
        return Err(
            "Could not read the next page of live streams from people you follow".to_string(),
        );
    }
    Ok((
        FeedPage::ending_at(events, |e| e.created_at.as_secs(), Some(hit_limit))
            .with_next(next_until),
        false,
    ))
}

#[component]
pub fn VideosLive() -> Element {
    let mut status_filter = use_signal(|| LiveStreamStatusFilter::Live);
    let mut sort_order = use_signal(|| LiveStreamSortOrder::Recommended);
    let mut selected_tag = use_signal(|| Option::<String>::None);
    let mut search_query = use_signal(String::new);
    let mut mobile_search_open = use_signal(|| false);
    let mut hero_index = use_signal(|| 0usize);
    let wot_only = *VIDEO_OPEN_FEED_WOT_ONLY.read();
    let _wot_ver = *wot_store::WOT_VERSION.read();

    let following_items = use_signal(Vec::<Event>::new);
    let following_visible = use_signal(|| false);
    let friends_by_coord = use_signal(HashMap::<String, Vec<String>>::new);
    let mut unseen_new_coords = use_signal(HashSet::<(PublicKey, String)>::new);

    let current_status = *status_filter.read();
    let feed = use_paginated_feed_with_local_cache(
        current_status,
        || true,
        |status: LiveStreamStatusFilter| async move {
            load_local_db_live_streams(status, None).await
        },
        move |status: LiveStreamStatusFilter, until: Option<u64>, paint: Paint<Event>| {
            let mut following_items = following_items;
            let mut following_visible = following_visible;
            let mut friends_by_coord = friends_by_coord;
            let mut unseen_new_coords = unseen_new_coords;
            async move {
                let dir = load_live_directory_page(until, status).await?;
                paint.if_current(|| {
                    if until.is_none() {
                        following_items.set(dir.following_events);
                        following_visible.set(dir.has_following_section);
                        friends_by_coord.set(dir.friends_by_coord);
                        unseen_new_coords.write().clear();
                    } else {
                        // Append new following items without duplicates
                        let mut cur = following_items.write();
                        let mut seen: HashSet<_> = cur.iter().map(stream_feed_key).collect();
                        for ev in dir.following_events {
                            if seen.insert(stream_feed_key(&ev)) {
                                cur.push(ev);
                            }
                        }
                        let mut fmap = friends_by_coord.write();
                        for (k, v) in dir.friends_by_coord {
                            let entry = fmap.entry(k).or_default();
                            for pk in v {
                                if !entry.contains(&pk) {
                                    entry.push(pk);
                                }
                            }
                        }
                    }
                });
                Ok(
                    FeedPage::ending_at(
                        dir.global_events,
                        |e| e.created_at.as_secs().saturating_sub(1),
                        Some(dir.hit_limit),
                    )
                    .with_next(dir.next_until),
                )
            }
        },
        stream_feed_key,
        PagingMode::Sentinel,
    );

    // Real-time subscription across BOTH connected READ relays AND the Livelier specialty bridge
    // relay: updates existing streams O(1) in place via `event_cache::ADDRESSABLES` and increments
    // `NewItemsNotice` only for genuinely new live stream coordinates.
    {
        let feed_settled = *feed.settled.read();
        let feed_items = feed.items;
        let pinned_since = crate::hooks::use_pinned_since(current_status);
        let sub_filter = feed_settled.then(|| {
            Filter::new()
                .kind(Kind::LiveEvent)
                .since(pinned_since)
        });

        let mut handle_live_arrival = move |event: &Event| {
            if event.kind != Kind::LiveEvent {
                return;
            }
            live_store::record_observed_live_streams(std::slice::from_ref(event));
            let active_status = *status_filter.peek();
            if filter_live_streams_by_status(vec![event.clone()], active_status).is_empty() {
                return;
            }
            let key = stream_feed_key(event);
            let already_listed = feed_items
                .peek()
                .iter()
                .any(|existing| stream_feed_key(existing) == key);
            if !already_listed {
                let mut unseen = unseen_new_coords.write();
                if unseen.len() < 99 {
                    unseen.insert(key);
                }
            }
        };

        use_relay_subscription(sub_filter.clone(), move |ev| {
            handle_live_arrival(ev);
        });

        let livelier_targets = if crate::stores::relay::e2e_override::active_e2e_relay().is_none()
            && !crate::stores::relay::is_relay_blocked(
                crate::stores::relay::specialty::urls::LIVELIER,
            )
        {
            vec![crate::stores::relay::specialty::urls::LIVELIER.to_string()]
        } else {
            Vec::new()
        };
        let livelier_filter = if livelier_targets.is_empty() {
            None
        } else {
            sub_filter
        };
        use_relay_subscription_to(livelier_filter, None, livelier_targets, move |ev| {
            handle_live_arrival(ev);
        });
    }

    let now_secs = crate::platform::timestamp::now_secs();
    let current_sort = *sort_order.read();
    let active_tag = selected_tag.read().clone();
    let query_lower = search_query.read().trim().to_ascii_lowercase();
    let friends_map = friends_by_coord.read().clone();

    // Compute dynamic categories (tags from active streams + curated fallback)
    let category_chips: Vec<(String, usize)> = {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for ev in feed.items.read().iter() {
            if let Some(parsed) = parse_live_stream(ev) {
                for t in parsed.tags {
                    if t.len() <= 24 {
                        *counts.entry(t).or_insert(0) += 1;
                    }
                }
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(12);
        for &curated in CURATED_CATEGORIES {
            if !ranked.iter().any(|(t, _)| t == curated) {
                ranked.push((curated.to_string(), 0));
            }
        }
        ranked
    };

    // Filter + sort helper for search/tag/sort controls
    let matches_local_filters = |ev: &Event| -> bool {
        let Some(parsed) = parse_live_stream(ev) else {
            return false;
        };
        if let Some(ref tag_filter) = active_tag
            && !parsed
                .tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tag_filter))
        {
            return false;
        }
        if !query_lower.is_empty() {
            let title_match = parsed
                .title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(&query_lower));
            let summary_match = parsed
                .summary
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(&query_lower));
            let tag_match = parsed
                .tags
                .iter()
                .any(|t| t.to_ascii_lowercase().contains(&query_lower));
            let host_pk = parsed.primary_author_pubkey();
            let host_match = profiles::get_profile(host_pk)
                .and_then(|m| profiles::display_name_or_name(&m))
                .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
            if !title_match && !summary_match && !tag_match && !host_match {
                return false;
            }
        }
        true
    };

    let mut visible_following: Vec<Event> = following_items
        .read()
        .iter()
        .filter(|ev| matches_local_filters(ev))
        .cloned()
        .collect();
    sort_live_streams(&mut visible_following, current_sort, &friends_map, now_secs);

    let apply_wot = wot_only && wot_store::is_wot_active();
    let mut visible_global: Vec<Event> = feed
        .items
        .read()
        .iter()
        .filter(|ev| {
            if !matches_local_filters(ev) {
                return false;
            }
            if apply_wot {
                let host_pk = parse_live_stream(ev)
                    .map(|p| p.primary_author_pubkey().to_string())
                    .unwrap_or_else(|| ev.pubkey.to_hex());
                if !wot_store::is_known_or_trusted(&host_pk) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();
    sort_live_streams(&mut visible_global, current_sort, &friends_map, now_secs);

    // Featured spotlight candidates (top 5 truly live streams on Live tab when unfiltered)
    let hero_candidates: Vec<Event> =
        if current_status == LiveStreamStatusFilter::Live
            && active_tag.is_none()
            && query_lower.is_empty()
        {
            let mut combined: Vec<Event> = Vec::new();
            let mut seen = HashSet::new();
            for ev in visible_following.iter().chain(visible_global.iter()) {
                if seen.insert(stream_feed_key(ev)) {
                    combined.push(ev.clone());
                }
                if combined.len() >= 5 {
                    break;
                }
            }
            combined
        } else {
            Vec::new()
        };

    let hero_len = hero_candidates.len();
    let safe_hero_idx = if hero_len == 0 {
        0
    } else {
        (*hero_index.read()).min(hero_len - 1)
    };
    let live_count = feed.items.read().len();
    let unseen_count = unseen_new_coords.read().len();

    rsx! {
        div { class: "min-h-screen bg-background",
            // Unified 52px Frosted Sticky Header (matches `docs/ui-design-system.md`)
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        h1 { class: "text-base sm:text-lg font-bold flex items-center gap-2 truncate",
                            VideoCameraAlt2Icon { class: "w-5 h-5 text-red-500 shrink-0".to_string() }
                            span { class: "truncate", "Live Streams" }
                        }
                        if current_status == LiveStreamStatusFilter::Live && live_count > 0 {
                            span { class: "hidden sm:inline-flex px-2 py-0.5 rounded-full bg-red-500/15 text-red-500 text-xs font-bold items-center gap-1.5 shrink-0 tabular-nums",
                                span { class: "w-1.5 h-1.5 rounded-full bg-red-500 animate-pulse" }
                                "{live_count} live"
                            }
                        }
                    }

                    // Search + WoT Pill + PublishQueue + SVG Refresh
                    div { class: "flex items-center gap-1.5 sm:gap-2 shrink-0",
                        div { class: "relative hidden md:block w-56 lg:w-64",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-3 py-1.5 text-sm bg-muted/60 border border-border/70 rounded-full focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "Filter streams, hosts, #tags...",
                                value: "{search_query.read()}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Filter streams",
                            class: "md:hidden p-2 rounded-full hover:bg-accent transition cursor-pointer",
                            onclick: move |_| mobile_search_open.with_mut(|v| *v = !*v),
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        WotTogglePill {
                            active: wot_only,
                            compact: true,
                            on_toggle: move |_| {
                                VIDEO_OPEN_FEED_WOT_ONLY.with_mut(|v| *v = !*v);
                            },
                        }
                        PublishQueueIndicator {}
                        button {
                            r#type: "button",
                            aria_label: "Refresh streams",
                            class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50 shrink-0 cursor-pointer",
                            disabled: *feed.loading.read(),
                            onclick: move |_| {
                                unseen_new_coords.write().clear();
                                feed.refresh.call(());
                            },
                            title: "Refresh",
                            if *feed.loading.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            } else {
                                RefreshIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
                if *mobile_search_open.read() {
                    div { class: "md:hidden px-3 pb-2.5 flex items-center gap-2",
                        div { class: "relative flex-1",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-8 py-1.5 text-sm bg-muted/60 border border-border/70 rounded-full focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "Filter streams, hosts, #tags...",
                                value: "{search_query.read()}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 text-muted-foreground hover:text-foreground",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-[1600px] mx-auto px-4 sm:px-6 py-5 space-y-6",
                NewItemsNotice {
                    count: unseen_count,
                    singular: "new live stream",
                    plural: "new live streams",
                    sticky_top_class: Some("top-[65px]"),
                    on_show: move |_| {
                        unseen_new_coords.write().clear();
                        feed.refresh.call(());
                    },
                }

                if !*feed.ready.read() {
                    ClientInitializing {}
                } else {
                    // Status Tabs + Sort Selector
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        div { class: "flex flex-wrap items-center gap-2",
                            button {
                                r#type: "button",
                                class: if current_status == LiveStreamStatusFilter::Live {
                                    "px-4 py-1.5 bg-red-600 text-white text-sm font-semibold rounded-full shadow-xs flex items-center gap-1.5"
                                } else {
                                    "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-full transition flex items-center gap-1.5"
                                },
                                onclick: move |_| {
                                    status_filter.set(LiveStreamStatusFilter::Live);
                                    hero_index.set(0);
                                },
                                span { class: "w-2 h-2 rounded-full bg-current" }
                                "Live Now"
                            }
                            button {
                                r#type: "button",
                                class: if current_status == LiveStreamStatusFilter::Upcoming {
                                    "px-4 py-1.5 bg-blue-600 text-white text-sm font-semibold rounded-full shadow-xs"
                                } else {
                                    "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-full transition"
                                },
                                onclick: move |_| status_filter.set(LiveStreamStatusFilter::Upcoming),
                                "Upcoming"
                            }
                            button {
                                r#type: "button",
                                class: if current_status == LiveStreamStatusFilter::Replays {
                                    "px-4 py-1.5 bg-emerald-600 text-white text-sm font-semibold rounded-full shadow-xs"
                                } else {
                                    "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-full transition"
                                },
                                onclick: move |_| status_filter.set(LiveStreamStatusFilter::Replays),
                                "Replays"
                            }
                            button {
                                r#type: "button",
                                class: if current_status == LiveStreamStatusFilter::All {
                                    "px-4 py-1.5 bg-primary text-primary-foreground text-sm font-semibold rounded-full shadow-xs"
                                } else {
                                    "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-full transition"
                                },
                                onclick: move |_| status_filter.set(LiveStreamStatusFilter::All),
                                "All"
                            }
                        }

                        div { class: "flex items-center gap-2 text-xs",
                            span { class: "text-muted-foreground hidden sm:inline", "Sort:" }
                            select {
                                class: "px-3 py-1.5 bg-card border border-border rounded-lg text-xs font-medium focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                value: match current_sort {
                                    LiveStreamSortOrder::Recommended => "recommended",
                                    LiveStreamSortOrder::MostViewers => "viewers",
                                    LiveStreamSortOrder::RecentlyStarted => "recent",
                                },
                                onchange: move |e| {
                                    sort_order.set(match e.value().as_str() {
                                        "viewers" => LiveStreamSortOrder::MostViewers,
                                        "recent" => LiveStreamSortOrder::RecentlyStarted,
                                        _ => LiveStreamSortOrder::Recommended,
                                    });
                                },
                                option { value: "recommended", "Recommended" }
                                option { value: "viewers", "Most Viewers" }
                                option { value: "recent", "Recently Started" }
                            }
                        }
                    }

                    // Dynamic Category / Tag Discovery Rail
                    div { class: "flex items-center gap-2 overflow-x-auto scrollbar-hide pb-1",
                        button {
                            r#type: "button",
                            class: if active_tag.is_none() {
                                "shrink-0 px-3 py-1 rounded-full bg-foreground text-background text-xs font-semibold"
                            } else {
                                "shrink-0 px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition"
                            },
                            onclick: move |_| selected_tag.set(None),
                            "All Categories"
                        }
                        for (tag, count) in category_chips.iter() {
                            {
                                let is_sel = active_tag.as_deref() == Some(tag.as_str());
                                let tag_click = tag.clone();
                                rsx! {
                                    button {
                                        key: "{tag}",
                                        r#type: "button",
                                        class: if is_sel {
                                            "shrink-0 px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold flex items-center gap-1"
                                        } else {
                                            "shrink-0 px-3 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition flex items-center gap-1"
                                        },
                                        onclick: move |_| {
                                            if selected_tag.peek().as_deref() == Some(tag_click.as_str()) {
                                                selected_tag.set(None);
                                            } else {
                                                selected_tag.set(Some(tag_click.clone()));
                                            }
                                        },
                                        "#{tag}"
                                        if *count > 0 {
                                            span { class: "opacity-70 text-[10px]", "{count}" }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Featured Live Spotlight Hero Carousel
                    if hero_len > 0 {
                        FeaturedStreamHero {
                            event: hero_candidates[safe_hero_idx].clone(),
                            index: safe_hero_idx,
                            total: hero_len,
                            on_prev: move |_| {
                                if hero_len > 1 {
                                    let cur = *hero_index.peek();
                                    let prev = if cur == 0 { hero_len - 1 } else { cur - 1 };
                                    hero_index.set(prev);
                                }
                            },
                            on_next: move |_| {
                                if hero_len > 1 {
                                    let next = (*hero_index.peek() + 1) % hero_len;
                                    hero_index.set(next);
                                }
                            },
                        }
                    }

                    // Following Live Section
                    if *following_visible.read() && !visible_following.is_empty() {
                        section { class: "space-y-3",
                            div { class: "flex items-center justify-between",
                                h2 { class: "text-lg font-bold flex items-center gap-2",
                                    span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                                    "Following"
                                    span { class: "text-xs font-normal text-muted-foreground",
                                        "({visible_following.len()})"
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for event in visible_following.iter() {
                                    {
                                        let coord = parse_live_stream(event)
                                            .map(|p| p.coordinate)
                                            .unwrap_or_default();
                                        let friends = friends_map
                                            .get(&coord)
                                            .cloned()
                                            .unwrap_or_default();
                                        rsx! {
                                            MiniLiveStreamCard {
                                                key: "fol-{event.id}",
                                                event: event.clone(),
                                                friends_watching: friends,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Global Discovery Grid
                    section { class: "space-y-4",
                        div { class: "flex items-center justify-between gap-2",
                            h2 { class: "text-lg font-bold",
                                if let Some(ref tag) = active_tag {
                                    "#{tag} Streams"
                                } else {
                                    match current_status {
                                        LiveStreamStatusFilter::Live => "Discover Live",
                                        LiveStreamStatusFilter::Upcoming => "Upcoming Broadcasts",
                                        LiveStreamStatusFilter::Replays => "Recorded Replays",
                                        LiveStreamStatusFilter::All => "All Streams",
                                    }
                                }
                            }
                            if let Some(ref tag) = active_tag {
                                Link {
                                    to: crate::route_paths::videos_live_tag(&(tag.clone())),
                                    class: "text-xs font-semibold text-primary hover:underline",
                                    "View full #{tag} archive →"
                                }
                            }
                        }

                        if (*feed.loading.read()
                            || (!*feed.settled.read() && feed.error.read().is_none()))
                            && visible_global.is_empty()
                        {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for i in 0..10 {
                                    LiveStreamGridSkeleton { key: "skel-{i}" }
                                }
                            }
                        } else if let Some(err) = feed.error.read().as_ref() {
                            div { class: "text-center py-16 space-y-3",
                                p { class: "text-muted-foreground", "Error loading streams: {err}" }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground text-sm font-medium rounded-lg hover:bg-primary/90 transition",
                                    onclick: move |_| feed.refresh.call(()),
                                    "Try Again"
                                }
                            }
                        } else if visible_global.is_empty() {
                            div { class: "text-center py-16 space-y-3 bg-card border border-border rounded-xl",
                                VideoCameraAlt2Icon { class: "w-12 h-12 mx-auto text-muted-foreground/50".to_string() }
                                p { class: "text-muted-foreground font-medium",
                                    if active_tag.is_some() || !query_lower.is_empty() {
                                        "No streams match your current filter"
                                    } else {
                                        match current_status {
                                            LiveStreamStatusFilter::Live => "No live streams active right now",
                                            LiveStreamStatusFilter::Upcoming => "No upcoming streams scheduled",
                                            LiveStreamStatusFilter::Replays => "No recorded replays found yet",
                                            LiveStreamStatusFilter::All => "No streams found",
                                        }
                                    }
                                }
                                if active_tag.is_some() || !query_lower.is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-lg transition",
                                        onclick: move |_| {
                                            selected_tag.set(None);
                                            search_query.set(String::new());
                                        },
                                        "Clear Filters"
                                    }
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for event in visible_global.iter() {
                                    {
                                        let coord = parse_live_stream(event)
                                            .map(|p| p.coordinate)
                                            .unwrap_or_default();
                                        let friends = friends_map
                                            .get(&coord)
                                            .cloned()
                                            .unwrap_or_default();
                                        rsx! {
                                            MiniLiveStreamCard {
                                                key: "glob-{event.id}",
                                                event: event.clone(),
                                                friends_watching: friends,
                                                show_wot_cue: true,
                                            }
                                        }
                                    }
                                }
                            }
                            if feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| feed.retry_load_more.call(()),
                                }
                            }
                            if *feed.has_more.read() {
                                div { id: "{feed.sentinel_id}", class: "h-8" }
                            }
                            if *feed.loading_more.read() {
                                div { class: "flex items-center justify-center py-6",
                                    div { class: "w-6 h-6 border-4 border-primary border-t-transparent rounded-full animate-spin" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn FeaturedStreamHero(
    event: Event,
    index: usize,
    total: usize,
    on_prev: EventHandler<()>,
    on_next: EventHandler<()>,
) -> Element {
    let mut preview_active = use_signal(|| false);
    let event_id = event.id;
    use_effect(use_reactive(&event_id, move |_| {
        preview_active.set(false);
    }));

    let parsed_meta = parse_live_stream(&event);
    let host_pk = parsed_meta
        .as_ref()
        .map(|meta| meta.primary_author_pubkey().to_string())
        .unwrap_or_default();
    let author_meta = use_author_metadata(host_pk.clone());

    let Some(meta) = parsed_meta else {
        return rsx! {};
    };
    let host_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&host_pk));
    let host_pic = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.as_ref().map(|u| u.to_string()));
    let host_banner = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.banner.as_ref().map(|u| u.to_string()))
        .filter(|u| is_valid_http_url(u));
    let cover_url = meta
        .image
        .as_deref()
        .filter(|u| is_valid_http_url(u))
        .map(str::to_string)
        .or(host_banner);
    let naddr = meta.naddr();
    let now_secs = crate::platform::timestamp::now_secs();
    let is_live = meta.effective_status(now_secs) == LiveStatus::Live;
    let uptime = meta
        .starts
        .filter(|&s| s > 0 && now_secs >= s)
        .map(|s| format_stream_duration(now_secs - s));

    rsx! {
        div { class: "relative rounded-2xl overflow-hidden bg-card border border-border shadow-sm",
            div { class: "grid grid-cols-1 lg:grid-cols-12",
                // Left 16:9 Stage
                div { class: "lg:col-span-7 xl:col-span-8 relative bg-black",
                    SensitiveGuard {
                        reason: meta.content_warning.clone().map(Some),
                        if *preview_active.read()
                            && let Some(ref url) = meta.streaming_url
                        {
                            LiveStreamPlayer {
                                stream_url: url.clone(),
                                poster: cover_url.clone(),
                                autoplay: true,
                                is_live,
                            }
                        } else {
                            div { class: "relative aspect-video w-full group",
                                Link {
                                    to: crate::route_paths::address(&(naddr.clone())),
                                    class: "block w-full h-full",
                                    if let Some(ref img_url) = cover_url {
                                        img {
                                            src: "{img_url}",
                                            alt: "{meta.title.as_deref().unwrap_or(\"Featured Live Stream\")}",
                                            class: "w-full h-full object-cover group-hover:opacity-90 transition",
                                        }
                                    } else {
                                        div { class: "w-full h-full bg-gradient-to-br from-slate-900 via-zinc-900 to-slate-800 flex items-center justify-center",
                                            VideoCameraAlt2Icon { class: "w-20 h-20 text-zinc-600".to_string() }
                                        }
                                    }
                                }
                                div { class: "absolute top-3 left-3 flex items-center gap-2",
                                    span { class: "bg-red-600 text-white text-xs font-bold px-2.5 py-1 rounded-md flex items-center gap-1.5 shadow",
                                        span { class: "w-2 h-2 rounded-full bg-white animate-pulse" }
                                        "LIVE"
                                        if let Some(ref u) = uptime {
                                            span { class: "font-normal opacity-90", "· {u}" }
                                        }
                                    }
                                    if let Some(viewers) = meta.current_participants {
                                        span { class: "bg-black/75 text-white text-xs font-semibold px-2.5 py-1 rounded-md flex items-center gap-1 backdrop-blur-xs",
                                            MiniStreamCardIcon { class: "w-3.5 h-3.5".to_string() }
                                            "{viewers} watching"
                                        }
                                    }
                                }
                                if meta.streaming_url.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "absolute bottom-3 right-3 px-3.5 py-2 rounded-full bg-black/75 hover:bg-black/90 text-white text-xs font-semibold flex items-center gap-1.5 backdrop-blur-xs transition cursor-pointer shadow",
                                        onclick: move |_| preview_active.set(true),
                                        PlaySolidIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Quick Preview"
                                    }
                                }
                            }
                        }
                    }
                }

                // Right Metadata Panel
                div { class: "lg:col-span-5 xl:col-span-4 p-5 flex flex-col justify-between gap-4",
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-[11px] font-bold uppercase tracking-wider text-primary",
                                "Featured Stream"
                            }
                            if total > 1 {
                                div { class: "flex items-center gap-1",
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-md hover:bg-accent transition",
                                        aria_label: "Previous featured stream",
                                        onclick: move |_| on_prev.call(()),
                                        ChevronLeftAltIcon { class: "w-4 h-4".to_string() }
                                    }
                                    span { class: "text-xs text-muted-foreground tabular-nums",
                                        "{index + 1} / {total}"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1 rounded-md hover:bg-accent transition",
                                        aria_label: "Next featured stream",
                                        onclick: move |_| on_next.call(()),
                                        ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                            }
                        }

                        Link {
                            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&host_pk))),
                            class: "flex items-center gap-2.5 group",
                            div { class: "p-0.5 rounded-full ring-2 ring-red-500 shrink-0",
                                UserAvatar {
                                    picture: host_pic,
                                    name: host_name.clone(),
                                    class: "w-10 h-10 rounded-full".to_string(),
                                }
                            }
                            div { class: "min-w-0",
                                div { class: "font-semibold text-sm flex items-center gap-1 group-hover:text-primary transition truncate",
                                    span { class: "truncate", "{host_name}" }
                                    if meta.host_verified {
                                        CheckCircleSolidIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                    }
                                }
                                if let Some(viewers) = meta.current_participants {
                                    div { class: "text-xs text-muted-foreground", "{viewers} watching now" }
                                }
                            }
                        }

                        Link {
                            to: crate::route_paths::address(&(naddr.clone())),
                            class: "block",
                            h2 { class: "text-lg sm:text-xl font-bold leading-snug line-clamp-2 hover:text-primary transition",
                                "{meta.title.as_deref().unwrap_or(\"Live Stream\")}"
                            }
                        }

                        if let Some(ref summary) = meta.summary
                            && !summary.is_empty()
                        {
                            p { class: "text-sm text-muted-foreground line-clamp-3",
                                "{summary}"
                            }
                        }

                        if !meta.tags.is_empty() {
                            div { class: "flex flex-wrap gap-1.5",
                                for tag in meta.tags.iter().take(5) {
                                    Link {
                                        key: "{tag}",
                                        to: crate::route_paths::videos_live_tag(&(tag.clone())),
                                        class: "text-xs px-2.5 py-0.5 rounded-full bg-accent hover:bg-accent/80 text-primary transition",
                                        "#{tag}"
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 pt-2",
                        Link {
                            to: crate::route_paths::address(&(naddr)),
                            class: "flex-1 py-2.5 px-4 rounded-xl bg-red-600 hover:bg-red-700 text-white text-sm font-semibold text-center transition shadow-xs",
                            "Watch Stream & Chat →"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn LiveStreamGridSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-2.5",
            div { class: "aspect-video rounded-xl bg-muted" }
            div { class: "flex gap-2.5",
                div { class: "w-8 h-8 rounded-full bg-muted shrink-0" }
                div { class: "flex-1 space-y-1.5",
                    div { class: "h-3.5 bg-muted rounded w-4/5" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind, Tag, Timestamp};

    fn make_stream(keys: &Keys, d_tag: Option<&str>, created_at: u64) -> Event {
        let mut builder =
            EventBuilder::new(Kind::LiveEvent, "").custom_created_at(Timestamp::from(created_at));
        if let Some(d) = d_tag {
            builder = builder.tag(Tag::identifier(d));
        }
        builder.finalize(keys).unwrap()
    }

    #[test]
    fn l1_stream_feed_key_uses_d_tag_or_event_id() {
        let keys = Keys::generate();
        let with_d = make_stream(&keys, Some("room-1"), 100);
        assert_eq!(stream_feed_key(&with_d), (keys.public_key(), "room-1".to_string()));

        let without_d = make_stream(&keys, None, 100);
        assert_eq!(
            stream_feed_key(&without_d),
            (keys.public_key(), without_d.id.to_hex())
        );
    }

    #[test]
    fn l2_finalize_following_live_page_cases() {
        let keys = Keys::generate();
        let ev = make_stream(&keys, Some("room-1"), 200);

        let (page, hidden) =
            finalize_following_live_page(None, Vec::new(), None, false, true).unwrap();
        assert!(hidden);
        assert!(page.items.is_empty());
        assert_eq!(page.more, Some(false));

        let later_err =
            finalize_following_live_page(Some(100), Vec::new(), None, false, true);
        assert!(later_err.is_err());

        let (page, hidden) =
            finalize_following_live_page(None, vec![ev.clone()], Some(150), true, false).unwrap();
        assert!(!hidden);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, ev.id);
        assert_eq!(page.next, Some(150));
        assert_eq!(page.more, Some(true));
    }
}
