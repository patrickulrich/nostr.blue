use crate::components::{ClientInitializing, LoadMoreNotice, MiniLiveStreamCard};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::routes::Route;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, Timestamp};
use std::time::Duration;

/// How many live streams a page holds.
const PAGE_SIZE: usize = 50;

#[component]
pub fn VideosLiveTag(tag: String) -> Element {
    // The live streams tagged `#tag`, newest first; the next page starts at
    // the last one's time. The reader reaching the end of the list asks for
    // it, on every platform.
    let feed = use_paginated_feed(
        tag.clone(),
        || true,
        |tag: String, until: Option<u64>, _paint: Paint<Event>| async move {
            let events = load_streams_by_tag(&tag, until).await?;
            Ok(FeedPage::sized(
                events,
                |event: &Event| event.created_at.as_secs(),
                PAGE_SIZE,
            ))
        },
        |event: &Event| event.id,
    );

    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "px-6 py-4 flex items-center justify-between max-w-[1600px] mx-auto",
                    div { class: "flex items-center gap-3",
                        Link {
                            to: Route::VideosLive {},
                            class: "hover:bg-accent p-2 rounded-full transition",
                            crate::components::icons::ArrowLeftIcon { class: "w-5 h-5" }
                        }
                        h1 { class: "text-2xl font-bold", "#{tag}" }
                    }
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *feed.loading.read() || *feed.loading_more.read(),
                        onclick: move |_| feed.refresh.call(()),
                        title: "Refresh",
                        if *feed.loading.read() || *feed.loading_more.read() {
                            span { class: "inline-block w-5 h-5 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                        } else {
                            crate::components::icons::RefreshIcon { class: "w-5 h-5" }
                        }
                    }
                }
            }
            div { class: "max-w-[1600px] mx-auto px-6 py-6",
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else if let Some(err) = feed.error.read().as_ref() {
                    div { class: "text-center py-20 text-muted-foreground",
                        "Error loading streams: {err}"
                    }
                } else if (*feed.loading.read() || !*feed.settled.read()) && feed.items.read().is_empty() {
                    div { class: "flex items-center justify-center py-20",
                        div { class: "w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                    }
                } else if feed.items.read().is_empty() {
                    div { class: "text-center py-20 text-muted-foreground",
                        "No streams found with tag #{tag}"
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                        for event in feed.items.read().iter() {
                            MiniLiveStreamCard { key: "{event.id}", event: event.clone() }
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
                    if *feed.loading.read() || *feed.loading_more.read() {
                        div { class: "flex items-center justify-center py-8",
                            div { class: "w-6 h-6 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                        }
                    }
                    if !*feed.has_more.read() && !*feed.loading.read() && !*feed.loading_more.read() {
                        div { class: "text-center py-8 text-muted-foreground",
                            "No more streams to load"
                        }
                    }
                }
            }
        }
    }
}

/// One page of the live streams tagged `#tag`: the `PAGE_SIZE` before
/// `until`, newest first.
async fn load_streams_by_tag(tag: &str, until: Option<u64>) -> Result<Vec<Event>, String> {
    let mut filter = Filter::new()
        .kind(Kind::from(30311))
        .custom_tag(
            nostr::filter::SingleLetterTag::LOWERCASE_T,
            tag,
        )
        .limit(PAGE_SIZE);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch streams: {}", e))?;
    let mut page: Vec<Event> = events.into_iter().collect();
    page.sort_by_key(|event| std::cmp::Reverse(event.created_at));
    Ok(page)
}
