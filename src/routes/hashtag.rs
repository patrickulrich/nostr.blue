use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{AlertTriangleIcon, HashIcon, RefreshIcon, ShieldIcon};
use crate::components::{
    ClientInitializing, LoadMoreNotice, NewItemsNotice, NoteCard, NoteCardSkeleton,
    PublishQueueIndicator, WotTogglePill,
};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    use_mute_block_cache, use_new_feed_items, use_paginated_feed_with_local_cache, use_stale_guard,
    use_windowed_list_scoped, FeedPage, LiveSubscriptionFilter, PagingMode, Paint, WindowConfig,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, Timestamp};
use std::time::Duration;

const SPARSE_WOT_MAX_WALKS: usize = 3;

#[component]
pub fn Hashtag(tag: String) -> Element {
    let tag_display = tag.clone();
    let mut wot_only = use_signal(|| false);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let feed_key = (tag.clone(), *wot_only.read());
    let feed = use_paginated_feed_with_local_cache(
        feed_key,
        || true,
        |(tag, filter_wot): (String, bool)| async move {
            let filter = Filter::new()
                .kind(Kind::TextNote)
                .hashtag(tag.to_lowercase())
                .limit(50);
            let mut events = nostr_client::query_db(filter).await.unwrap_or_default();
            if filter_wot && wot_store::is_wot_active() {
                events.retain(|ev| wot_store::is_known_or_trusted(&ev.pubkey.to_hex()));
            }
            events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            events
        },
        |(tag, filter_wot): (String, bool), until: Option<u64>, _paint: Paint<Event>| async move {
            load_hashtag_feed_page(&tag, until, filter_wot).await
        },
        |event: &Event| event.id,
        PagingMode::Sentinel,
    );

    let normalized_tag_live = tag.to_lowercase();
    let tag_for_accept = normalized_tag_live.clone();
    let live_wot = *wot_only.read();
    let live_filter = Some(LiveSubscriptionFilter::Global(
        Filter::new()
            .kind(Kind::TextNote)
            .hashtag(normalized_tag_live),
    ));
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        (tag.to_lowercase(), live_wot),
        |event: &Event| event.id,
        move |event: &Event| {
            let matches_tag = event.kind == Kind::TextNote
                && event.tags.iter().any(|t| {
                    t.kind() == "t"
                        && t.content()
                            .is_some_and(|v| v.eq_ignore_ascii_case(&tag_for_accept))
                });
            if !matches_tag {
                return false;
            }
            if live_wot && wot_store::is_wot_active() {
                wot_store::is_known_or_trusted(&event.pubkey.to_hex())
            } else {
                true
            }
        },
    );

    let tag_list_id = use_hook(|| format!("nb-hashtag-list-{}", uuid::Uuid::new_v4()));
    let pending_count_flush = use_signal(Vec::<EventId>::new);
    let count_flush_nonce = use_stale_guard();
    let engagement_observer = use_viewport_engagement_observer(
        Some(tag_list_id.clone()),
        pending_count_flush,
        count_flush_nonce,
    );
    use_effect(move || {
        let nonce = count_flush_nonce.track();
        spawn_coalesced_count_flush(nonce, count_flush_nonce, pending_count_flush, 20);
    });
    let tag_reset_key = (tag.clone(), *wot_only.read());
    use_effect(use_reactive(&tag_reset_key, move |_| {
        engagement_observer.reset();
    }));

    let tag_snapshot = feed.items.read().clone();
    let tag_head_key = tag_snapshot.first().map(|e| e.id.to_hex());
    let tag_window = use_windowed_list_scoped(
        tag_snapshot.len(),
        tag_head_key,
        Some(tag_list_id.clone()),
        WindowConfig::FEED,
    );
    let visible_tag_events = &tag_snapshot[tag_window.range()];
    let is_busy = *feed.loading.read() || *feed.loading_more.read();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center shrink-0",
                            HashIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate leading-tight",
                                "{tag_display}"
                            }
                            if !tag_snapshot.is_empty() {
                                p { class: "text-[11px] text-muted-foreground leading-tight",
                                    "{tag_snapshot.len()} posts"
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        WotTogglePill {
                            active: *wot_only.read(),
                            compact: true,
                            on_toggle: move |_| {
                                let cur = *wot_only.peek();
                                wot_only.set(!cur);
                            },
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh hashtag feed",
                            title: "Refresh feed",
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            disabled: is_busy,
                            onclick: move |_| feed.refresh.call(()),
                            RefreshIcon {
                                class: if is_busy {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
            }

            if let Some(err) = feed.error.read().as_ref() {
                div { class: "p-4",
                    div { class: "p-4 rounded-2xl bg-destructive/10 border border-destructive/30 text-destructive text-sm flex items-start gap-2.5",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span { "{err}" }
                    }
                }
            }

            if !client_ready {
                ClientInitializing {}
            } else if (!*feed.ready.read()
                || (*feed.loading.read() || (!*feed.settled.read() && feed.error.read().is_none())))
                && tag_snapshot.is_empty()
            {
                div { class: "divide-y divide-border",
                    for idx in 0..5 {
                        NoteCardSkeleton { key: "tag-sk-{idx}" }
                    }
                }
            }

            if !tag_snapshot.is_empty() {
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "post",
                    plural: "posts",
                    sticky_top_class: Some("top-[calc(var(--safe-area-top)+56px)] lg:top-[56px]"),
                    on_show: move |_| new_items.show.call(()),
                }
                div { id: "{tag_list_id}", class: "divide-y divide-border",
                    if tag_window.top_spacer_px > 0.0 {
                        div {
                            aria_hidden: "true",
                            style: "height: {tag_window.top_spacer_px:.0}px;",
                        }
                    }
                    for (offset, event) in visible_tag_events.iter().enumerate() {
                        div {
                            key: "{event.id}",
                            class: "nb-virtual-item",
                            "data-virtual-index": "{tag_window.start + offset}",
                            NoteCard {
                                event: event.clone(),
                                collapsible: true,
                                managed_counts: true,
                                show_reply_context: true,
                                show_wot_cue: true,
                                cached_muted_posts: cached_muted_posts.read().clone(),
                                cached_blocked_users: cached_blocked_users.read().clone(),
                                cached_muted_words: cached_muted_words.read().clone(),
                            }
                        }
                    }
                    if tag_window.bottom_spacer_px > 0.0 {
                        div {
                            aria_hidden: "true",
                            style: "height: {tag_window.bottom_spacer_px:.0}px;",
                        }
                    }
                }
                if *feed.has_more.read() {
                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    div { id: "{feed.sentinel_id}", class: "p-8 flex justify-center",
                        if *feed.loading_more.read() || *feed.loading.read() {
                            span { class: "flex items-center gap-2 text-sm text-muted-foreground",
                                span { class: "inline-block w-4 h-4 border-2 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                "Loading more…"
                            }
                        }
                    }
                } else {
                    div { class: "p-8 text-center text-sm text-muted-foreground",
                        "You've reached the end"
                    }
                }
            }

            if client_ready
                && *feed.ready.read()
                && *feed.settled.read()
                && !*feed.loading.read()
                && tag_snapshot.is_empty()
                && feed.error.read().is_none()
            {
                if *wot_only.read() && wot_store::is_wot_active() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mb-4",
                            ShieldIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold text-foreground mb-1",
                            "No #{tag_display} posts in your Web of Trust"
                        }
                        p { class: "text-sm text-muted-foreground max-w-sm mb-4",
                            "Switch off WoT filtering to browse posts from everyone on the network."
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                            onclick: move |_| wot_only.set(false),
                            "Show all posts"
                        }
                    }
                } else {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mb-4",
                            HashIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold text-foreground mb-1",
                            "No posts found"
                        }
                        p { class: "text-sm text-muted-foreground",
                            "Be the first to post with #{tag_display}"
                        }
                    }
                }
            }
        }
    }
}

/// Fetch one page of `#tag` posts with pre-filter cursor advancement and
/// sparse-page walking when Web of Trust filtering is active.
async fn load_hashtag_feed_page(
    tag: &str,
    until: Option<u64>,
    wot_only: bool,
) -> Result<FeedPage<Event>, String> {
    let apply_wot = wot_only && wot_store::is_wot_active();
    let max_walks = if apply_wot { SPARSE_WOT_MAX_WALKS } else { 1 };
    let mut cursor = until;
    let mut collected: Vec<Event> = Vec::new();
    let mut last_raw_oldest: Option<u64> = None;
    let mut raw_has_more = false;

    for _ in 0..max_walks {
        let raw_events = load_hashtag_feed_raw(tag, cursor).await?;
        let raw_len = raw_events.len();
        let raw_oldest = raw_events.last().map(|e| e.created_at.as_secs());
        raw_has_more = raw_len > 0;
        last_raw_oldest = raw_oldest;

        if apply_wot {
            collected.extend(
                raw_events
                    .into_iter()
                    .filter(|ev| wot_store::is_known_or_trusted(&ev.pubkey.to_hex())),
            );
        } else {
            collected.extend(raw_events);
        }

        if !collected.is_empty() || !raw_has_more {
            break;
        }
        match raw_oldest {
            Some(ts) if cursor.is_none_or(|prev| ts < prev) => {
                cursor = Some(ts);
            }
            _ => {
                raw_has_more = false;
                break;
            }
        }
    }

    Ok(FeedPage {
        items: collected,
        next: last_raw_oldest,
        more: Some(raw_has_more),
        keep_painted: false,
    })
}

async fn load_hashtag_feed_raw(tag: &str, until: Option<u64>) -> Result<Vec<Event>, String> {
    let normalized_tag = tag.to_lowercase();
    let mut filter = Filter::new()
        .kind(Kind::TextNote)
        .hashtag(normalized_tag)
        .limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(events) => {
            let mut event_vec: Vec<Event> = events.into_iter().collect();
            event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            Ok(event_vec)
        }
        Err(e) => {
            log::error!("Failed to fetch hashtag events: {}", e);
            Err(format!("Failed to fetch posts: {e}"))
        }
    }
}
