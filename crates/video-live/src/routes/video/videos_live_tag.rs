//! Tag-scoped Live Streams archive & live view (`/videos/live/tag/:tag`).
//!
//! Queries both connected READ relays and the persistent Livelier specialty bridge relay,
//! supports Live / Upcoming / Replays / All status tabs, and updates cards live in place.

use crate::components::icons::{ArrowLeftIcon, RefreshIcon};
use crate::components::{ClientInitializing, LoadMoreNotice, MiniLiveStreamCard, NewItemsNotice};
use crate::hooks::{
    use_paginated_feed_with_local_cache, use_pinned_since, use_relay_subscription,
    use_relay_subscription_to, FeedPage, PagingMode, Paint,
};
use crate::routes::video::live_discovery::{
    filter_live_streams_by_status, load_live_streams_by_tag, load_local_db_live_streams,
    LiveStreamStatusFilter,
};
use crate::routes::video::videos_live::stream_feed_key;
use crate::stores::live_store;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag};
use std::collections::HashSet;

#[component]
pub fn VideosLiveTag(tag: String) -> Element {
    let mut status_filter = use_signal(|| LiveStreamStatusFilter::All);
    let mut unseen_new_coords = use_signal(HashSet::<(PublicKey, String)>::new);

    let current_status = *status_filter.read();
    let params = (tag.clone(), current_status);
    let feed = use_paginated_feed_with_local_cache(
        params,
        || true,
        |(tag, status): (String, LiveStreamStatusFilter)| async move {
            load_local_db_live_streams(status, Some(&tag)).await
        },
        move |(tag, status): (String, LiveStreamStatusFilter),
              until: Option<u64>,
              paint: Paint<Event>| {
            let mut unseen_new_coords = unseen_new_coords;
            async move {
                let (events, next_until, hit_limit) =
                    load_live_streams_by_tag(&tag, until, status).await?;
                if until.is_none() {
                    paint.if_current(|| unseen_new_coords.write().clear());
                }
                Ok(
                    FeedPage::ending_at(
                        events,
                        |event: &Event| event.created_at.as_secs().saturating_sub(1),
                        Some(hit_limit),
                    )
                    .with_next(next_until),
                )
            }
        },
        stream_feed_key,
        PagingMode::Sentinel,
    );

    // Live subscription across both connected READ relays AND Livelier specialty relay.
    {
        let feed_settled = *feed.settled.read();
        let feed_items = feed.items;
        let normalized_tag = tag.trim().trim_start_matches('#').to_ascii_lowercase();
        let pinned_since = use_pinned_since((normalized_tag.clone(), current_status));
        let sub_filter = feed_settled.then(|| {
            Filter::new()
                .kind(Kind::LiveEvent)
                .custom_tag(SingleLetterTag::LOWERCASE_T, normalized_tag.clone())
                .since(pinned_since)
        });

        let tag_for_pool = normalized_tag.clone();
        use_relay_subscription(sub_filter.clone(), move |ev| {
            record_tag_arrival(ev, &tag_for_pool, status_filter, feed_items, unseen_new_coords);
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
        let tag_for_livelier = normalized_tag;
        use_relay_subscription_to(livelier_filter, None, livelier_targets, move |ev| {
            record_tag_arrival(
                ev,
                &tag_for_livelier,
                status_filter,
                feed_items,
                unseen_new_coords,
            );
        });
    }

    let unseen_count = unseen_new_coords.read().len();

    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "px-4 sm:px-6 py-4 flex items-center justify-between max-w-[1600px] mx-auto",
                    div { class: "flex items-center gap-3",
                        Link {
                            to: crate::route_paths::videos_live(),
                            class: "hover:bg-accent p-2 rounded-full transition",
                            ArrowLeftIcon { class: "w-5 h-5" }
                        }
                        h1 { class: "text-xl sm:text-2xl font-bold", "#{tag}" }
                    }
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *feed.loading.read() || *feed.loading_more.read(),
                        onclick: move |_| {
                            unseen_new_coords.write().clear();
                            feed.refresh.call(());
                        },
                        title: "Refresh",
                        if *feed.loading.read() || *feed.loading_more.read() {
                            span { class: "inline-block w-5 h-5 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                        } else {
                            RefreshIcon { class: "w-5 h-5" }
                        }
                    }
                }
            }
            div { class: "max-w-[1600px] mx-auto px-4 sm:px-6 py-6 space-y-6",
                NewItemsNotice {
                    count: unseen_count,
                    singular: "stream",
                    plural: "streams",
                    sticky_top_class: Some("top-[73px]"),
                    on_show: move |_| {
                        unseen_new_coords.write().clear();
                        feed.refresh.call(());
                    },
                }
                if !*feed.ready.read() {
                    ClientInitializing {}
                } else {
                    div { class: "flex flex-wrap gap-2",
                        for (filter_val, label) in [
                            (LiveStreamStatusFilter::All, "All"),
                            (LiveStreamStatusFilter::Live, "Live Now"),
                            (LiveStreamStatusFilter::Upcoming, "Upcoming"),
                            (LiveStreamStatusFilter::Replays, "Replays"),
                        ] {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if current_status == filter_val {
                                    "px-4 py-1.5 bg-primary text-primary-foreground text-sm font-semibold rounded-full"
                                } else {
                                    "px-4 py-1.5 bg-accent hover:bg-accent/80 text-sm font-medium rounded-full transition"
                                },
                                onclick: move |_| status_filter.set(filter_val),
                                "{label}"
                            }
                        }
                    }

                    if let Some(err) = feed.error.read().as_ref() {
                        div { class: "text-center py-20 text-muted-foreground",
                            "Error loading streams: {err}"
                        }
                    } else if (*feed.loading.read() || !*feed.settled.read()) && feed.items.read().is_empty() {
                        div { class: "flex items-center justify-center py-20",
                            div { class: "w-8 h-8 border-4 border-primary border-t-transparent rounded-full animate-spin" }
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
                                div { class: "w-6 h-6 border-4 border-primary border-t-transparent rounded-full animate-spin" }
                            }
                        }
                        if !*feed.has_more.read() && !*feed.loading.read() && !*feed.loading_more.read() {
                            div { class: "text-center py-8 text-muted-foreground text-sm",
                                "No more streams to load"
                            }
                        }
                    }
                }
            }
        }
    }
}

fn record_tag_arrival(
    event: &Event,
    normalized_tag: &str,
    status_filter: Signal<LiveStreamStatusFilter>,
    feed_items: Signal<Vec<Event>>,
    mut unseen_new_coords: Signal<HashSet<(PublicKey, String)>>,
) {
    if event.kind != Kind::LiveEvent {
        return;
    }
    live_store::record_observed_live_streams(std::slice::from_ref(event));
    let has_tag = event.tags.iter().any(|t| {
        t.kind() == "t"
            && t.content()
                .is_some_and(|v| v.trim_start_matches('#').eq_ignore_ascii_case(normalized_tag))
    });
    if !has_tag {
        return;
    }
    if filter_live_streams_by_status(vec![event.clone()], *status_filter.peek()).is_empty() {
        return;
    }
    let key = stream_feed_key(event);
    if !feed_items
        .peek()
        .iter()
        .any(|existing| stream_feed_key(existing) == key)
    {
        let mut unseen = unseen_new_coords.write();
        if unseen.len() < 99 {
            unseen.insert(key);
        }
    }
}
