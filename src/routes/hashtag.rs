use crate::components::{ClientInitializing, LoadMoreNotice, NewItemsNotice, NoteCard};
use crate::hooks::{
    use_mute_block_cache, use_new_feed_items, use_paginated_feed_with_local_cache, FeedPage,
    LiveSubscriptionFilter, PagingMode, Paint,
};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, Timestamp};
use std::time::Duration;

#[component]
pub fn Hashtag(tag: String) -> Element {
    let tag_display = tag.clone();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    // The feed of `#tag`: instant local DB paint + quorum relay refresh.
    let feed = use_paginated_feed_with_local_cache(
        tag.clone(),
        || true,
        |tag: String| async move {
            let filter = Filter::new()
                .kind(Kind::TextNote)
                .hashtag(tag.to_lowercase())
                .limit(50);
            let mut events = nostr_client::query_db(filter).await.unwrap_or_default();
            events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            events
        },
        |tag: String, until: Option<u64>, _paint: Paint<Event>| async move {
            Ok(FeedPage::until_empty(
                load_hashtag_feed(&tag, until).await?,
                |event: &Event| event.created_at.as_secs(),
            ))
        },
        |event: &Event| event.id,
        PagingMode::Sentinel,
    );
    let normalized_tag_live = tag.to_lowercase();
    let tag_for_accept = normalized_tag_live.clone();
    let live_filter = Some(LiveSubscriptionFilter::Global(
        Filter::new()
            .kind(Kind::TextNote)
            .hashtag(normalized_tag_live),
    ));
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        tag.to_lowercase(),
        |event: &Event| event.id,
        move |event: &Event| {
            event.kind == Kind::TextNote
                && event.tags.iter().any(|t| {
                    t.kind() == "t"
                        && t.content()
                            .is_some_and(|v| v.eq_ignore_ascii_case(&tag_for_accept))
                })
        },
    );

    let tag_list_id = use_hook(|| format!("nb-hashtag-list-{}", uuid::Uuid::new_v4()));
    let tag_snapshot = feed.items.read().clone();
    let tag_head_key = tag_snapshot.first().map(|e| e.id.to_hex());
    let tag_window = crate::hooks::use_windowed_list_scoped(
        tag_snapshot.len(),
        tag_head_key,
        Some(tag_list_id.clone()),
        crate::hooks::WindowConfig::FEED,
    );
    let visible_tag_events = &tag_snapshot[tag_window.range()];
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div { class: "flex items-center gap-2",
                        span { class: "text-2xl", "#" }
                        h2 { class: "text-xl font-bold", "{tag_display}" }
                    }
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *feed.loading.read() || *feed.loading_more.read(),
                        onclick: move |_| feed.refresh.call(()),
                        title: "Refresh feed",
                        if (*feed.loading.read() || *feed.loading_more.read()) && feed.items.read().is_empty() {
                            span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        } else {
                            "🔄"
                        }
                    }
                }
                div { class: "px-4 pb-3",
                    p { class: "text-sm text-muted-foreground",
                        if !feed.items.read().is_empty() {
                            "{feed.items.read().len()} posts"
                        } else if *feed.loading.read() {
                            "Loading posts..."
                        } else {
                            "Posts tagged with #{tag_display}"
                        }
                    }
                }
            }
            if let Some(err) = feed.error.read().as_ref() {
                div { class: "p-4",
                    div { class: "p-4 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg",
                        "❌ {err}"
                    }
                }
            }
            if !*feed.ready.read()
                || ((*feed.loading.read() || (!*feed.settled.read() && feed.error.read().is_none()))
                    && feed.items.read().is_empty())
            {
                ClientInitializing {}
            }
            if !feed.items.read().is_empty() {
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "post",
                    plural: "posts",
                    sticky_top_class: Some("top-[88px]"),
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
                                show_reply_context: true,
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
                            span { class: "flex items-center gap-2 text-muted-foreground",
                                span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more..."
                            }
                        }
                    }
                } else if !feed.items.read().is_empty() {
                    div { class: "p-8 text-center text-muted-foreground", "You've reached the end" }
                }
            }
            if *feed.ready.read()
                && *feed.settled.read()
                && !*feed.loading.read()
                && feed.items.read().is_empty()
                && feed.error.read().is_none()
            {
                div { class: "text-center py-12",
                    div { class: "text-6xl mb-4", "#️⃣" }
                    h3 { class: "text-xl font-semibold mb-2", "No posts found" }
                    p { class: "text-muted-foreground", "Be the first to post with #{tag_display}" }
                }
            }
        }
    }
}

/// One page of the posts tagged `#tag`: the 50 before `until`, newest first.
async fn load_hashtag_feed(tag: &str, until: Option<u64>) -> Result<Vec<Event>, String> {
    log::info!("Loading hashtag feed for #{} (until: {:?})...", tag, until);
    let normalized_tag = tag.to_lowercase();
    let mut filter = Filter::new()
        .kind(Kind::TextNote)
        .hashtag(normalized_tag)
        .limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    log::info!("Fetching events with filter: {:?}", filter);
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(events) => {
            log::info!("Loaded {} events for #{}", events.len(), tag);
            let mut event_vec: Vec<Event> = events.into_iter().collect();
            event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            Ok(event_vec)
        }
        Err(e) => {
            log::error!("Failed to fetch hashtag events: {}", e);
            Err(format!("Failed to fetch posts: {}", e))
        }
    }
}
