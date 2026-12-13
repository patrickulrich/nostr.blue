use crate::components::{ClientInitializing, LoadMoreNotice, NoteCard};
use crate::hooks::{use_mute_block_cache, use_paginated_feed, FeedPage, Paint};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, Timestamp};
use std::time::Duration;

#[component]
pub fn Hashtag(tag: String) -> Element {
    let tag_display = tag.clone();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    // The feed of `#tag`: the next page starts at the last post's time.
    let feed = use_paginated_feed(
        tag.clone(),
        || true,
        |tag: String, until: Option<u64>, _paint: Paint<Event>| async move {
            Ok(FeedPage::until_empty(
                load_hashtag_feed(&tag, until).await?,
                |event: &Event| event.created_at.as_secs(),
            ))
        },
        |event: &Event| event.id,
    );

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
                div { class: "divide-y divide-border",
                    for event in feed.items.read().iter() {
                        NoteCard {
                            key: "{event.id}",
                            event: event.clone(),
                            collapsible: true,
                            cached_muted_posts: cached_muted_posts.read().clone(),
                            cached_blocked_users: cached_blocked_users.read().clone(),
                            cached_muted_words: cached_muted_words.read().clone(),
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
    match nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await {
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
