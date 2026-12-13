use crate::components::{ClientInitializing, LoadMoreNotice, MiniLiveStreamCard};
use crate::hooks::{use_paginated_feed_with_mode, FeedPage, PagingMode, Paint};
use crate::routes::video::live_discovery::{
    load_following_live_streams, load_global_live_streams, LiveStreamStatusFilter,
};
use crate::routes::Route;
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, PublicKey};

/// Deduplication identity for addressable kind-30311 live streams.
pub(crate) fn stream_feed_key(event: &Event) -> (PublicKey, String) {
    (
        event.pubkey,
        crate::utils::event::tag_value(event, "d").unwrap_or_else(|| event.id.to_hex()),
    )
}

/// Convert a Following live-streams loader result into `(FeedPage, following_hidden)`.
///
/// A first-page fallback hides the Following section; a later-page fallback
/// returns an error so the loaded list is preserved and `LoadMoreNotice` offers
/// a retry.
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
    let following_hidden = use_signal(|| false);

    let current_status = *status_filter.read();
    let following_feed = use_paginated_feed_with_mode(
        current_status,
        || true,
        move |status: LiveStreamStatusFilter, until: Option<u64>, paint: Paint<Event>| {
            let mut following_hidden = following_hidden;
            async move {
                let (events, next_until, hit_limit, did_fallback) =
                    if auth_store::get_pubkey().is_none() {
                        (Vec::new(), None, false, true)
                    } else {
                        let (events, next_until, hit_limit, did_fallback, _followed) =
                            load_following_live_streams(until, status).await?;
                        (events, next_until, hit_limit, did_fallback)
                    };
                let (page, hidden) = finalize_following_live_page(
                    until,
                    events,
                    next_until,
                    hit_limit,
                    did_fallback,
                )?;
                paint.if_current(|| following_hidden.set(hidden));
                Ok(page)
            }
        },
        stream_feed_key,
        PagingMode::Manual,
    );

    let global_feed = use_paginated_feed_with_mode(
        current_status,
        || true,
        move |status: LiveStreamStatusFilter, until: Option<u64>, _paint: Paint<Event>| async move {
            let (events, next_until, hit_limit) = load_global_live_streams(until, status).await?;
            Ok(
                FeedPage::ending_at(events, |e| e.created_at.as_secs(), Some(hit_limit))
                    .with_next(next_until),
            )
        },
        stream_feed_key,
        PagingMode::Manual,
    );

    let show_following = !*following_hidden.read()
        && (*following_feed.loading.read()
            || !*following_feed.settled.read()
            || !following_feed.items.read().is_empty()
            || following_feed.error.read().is_some());

    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "px-6 py-4 flex items-center justify-between max-w-[1600px] mx-auto",
                    h1 { class: "text-2xl font-bold flex items-center gap-3",
                        crate::components::icons::VideoCameraAlt2Icon { class: "w-7 h-7".to_string() }
                        "Live Streams"
                    }
                    div { class: "flex items-center gap-3",
                        if auth_store::AUTH_STATE.read().is_authenticated {
                            Link {
                                to: Route::LiveStreamNew {},
                                class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white font-medium rounded-lg transition",
                                "Create Stream"
                            }
                        }
                        button {
                            class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                            disabled: *following_feed.loading.read() || *global_feed.loading.read(),
                            onclick: move |_| {
                                following_feed.refresh.call(());
                                global_feed.refresh.call(());
                            },
                            title: "Refresh",
                            if *following_feed.loading.read() || *global_feed.loading.read() {
                                span { class: "inline-block w-5 h-5 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                            } else {
                                crate::components::icons::RefreshIcon { class: "w-5 h-5" }
                            }
                        }
                    }
                }
            }
            div { class: "max-w-[1600px] mx-auto px-6 py-6",
                if !*following_feed.ready.read() || !*global_feed.ready.read() {
                    ClientInitializing {}
                } else {
                    div { class: "flex gap-2 mb-6",
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::Live { "px-4 py-2 bg-red-600 text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::Live),
                            "🔴 Live"
                        }
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::Upcoming { "px-4 py-2 bg-blue-600 text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::Upcoming),
                            "Upcoming"
                        }
                        button {
                            class: if *status_filter.read() == LiveStreamStatusFilter::All { "px-4 py-2 bg-primary text-white font-medium rounded-lg" } else { "px-4 py-2 bg-accent hover:bg-accent/80 font-medium rounded-lg transition" },
                            onclick: move |_| status_filter.set(LiveStreamStatusFilter::All),
                            "All"
                        }
                    }
                    if show_following {
                        div { class: "mb-12",
                            h2 { class: "text-xl font-bold mb-4", "Following" }
                            if (*following_feed.loading.read()
                                || (!*following_feed.settled.read()
                                    && following_feed.error.read().is_none()))
                                && following_feed.items.read().is_empty()
                            {
                                div { class: "flex items-center justify-center py-20",
                                    div { class: "w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                }
                            } else if let Some(err) = following_feed.error.read().as_ref() {
                                div { class: "text-center py-20 text-muted-foreground",
                                    "Error loading streams: {err}"
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                    for event in following_feed.items.read().iter() {
                                        MiniLiveStreamCard {
                                            key: "{event.id}",
                                            event: event.clone(),
                                        }
                                    }
                                }
                                if *following_feed.loading_more.read() {
                                    div { class: "flex items-center justify-center py-8",
                                        div { class: "w-6 h-6 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                    }
                                }
                                if following_feed.load_more_error.read().is_some() {
                                    LoadMoreNotice {
                                        on_retry: move |_| following_feed.retry_load_more.call(()),
                                    }
                                }
                                if *following_feed.has_more.read()
                                    && !*following_feed.loading_more.read()
                                    && following_feed.load_more_error.read().is_none()
                                {
                                    div { class: "flex justify-center mt-6",
                                        button {
                                            class: "px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                            onclick: move |_| following_feed.load_more.call(()),
                                            "Load More"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div {
                        h2 { class: "text-xl font-bold mb-4", "Global" }
                        if (*global_feed.loading.read()
                            || (!*global_feed.settled.read() && global_feed.error.read().is_none()))
                            && global_feed.items.read().is_empty()
                        {
                            div { class: "flex items-center justify-center py-20",
                                div { class: "w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                            }
                        } else if let Some(err) = global_feed.error.read().as_ref() {
                            div { class: "text-center py-20 text-muted-foreground",
                                "Error loading streams: {err}"
                            }
                        } else if global_feed.items.read().is_empty() {
                            div { class: "text-center py-20 text-muted-foreground",
                                "No global streams found"
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for event in global_feed.items.read().iter() {
                                    MiniLiveStreamCard {
                                        key: "{event.id}",
                                        event: event.clone(),
                                    }
                                }
                            }
                            if *global_feed.loading_more.read() {
                                div { class: "flex items-center justify-center py-8",
                                    div { class: "w-6 h-6 border-4 border-blue-500 border-t-transparent rounded-full animate-spin" }
                                }
                            }
                            if global_feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| global_feed.retry_load_more.call(()),
                                }
                            }
                            if *global_feed.has_more.read()
                                && !*global_feed.loading_more.read()
                                && global_feed.load_more_error.read().is_none()
                            {
                                div { class: "flex justify-center mt-6",
                                    button {
                                        class: "px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                        onclick: move |_| global_feed.load_more.call(()),
                                        "Load More"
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

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind, Tag, Timestamp};

    fn make_stream(keys: &Keys, d_tag: Option<&str>, created_at: u64) -> Event {
        let mut builder =
            EventBuilder::new(Kind::Custom(30311), "").custom_created_at(Timestamp::from(created_at));
        if let Some(d) = d_tag {
            builder = builder.tag(Tag::identifier(d));
        }
        builder.finalize(keys).unwrap()
    }

    /// L1: `stream_feed_key` uses `(pubkey, d_tag)` and falls back to `(pubkey, event.id.to_hex())`.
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

    /// L2: `finalize_following_live_page` handles first-page fallback, later-page
    /// fallback, and normal pages.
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
