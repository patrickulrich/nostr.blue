use crate::utils::video_kinds::video_event_meta;
use crate::components::{ClientInitializing, LoadMoreNotice, MiniLiveStreamCard, NewItemsNotice};
use crate::hooks::{
    use_new_feed_items, use_paginated_feed_with_mode, LiveSubscriptionFilter, PagingMode, Paint,
};
use crate::routes::video::live_discovery::{
    load_following_live_streams, load_global_live_streams, LiveStreamStatusFilter,
};
use crate::routes::video::video_feed::{self, FeedType, VideoFeedParams, VideoFeedSide};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::{format_relative_time_or, truncate_pubkey};
use crate::utils::video_kinds::{
    dedupe_videos_by_url, horizontal_kinds, is_horizontal_video, vertical_kinds,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, PublicKey};
use std::time::Duration;

#[component]
pub fn Videos() -> Element {
    let mut featured_landscape = use_signal(Vec::<Event>::new);
    let mut loading_featured = use_signal(|| false);
    let mut recent_verts = use_signal(Vec::<Event>::new);
    let mut loading_recent_verts = use_signal(|| false);
    let mut recent_live_streams = use_signal(Vec::<Event>::new);
    let mut loading_recent_live_streams = use_signal(|| false);
    let mut requested_feed = use_signal(|| FeedType::Following);
    let mut effective_feed = use_signal(|| FeedType::Following);
    let followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);
    let side = VideoFeedSide {
        effective_feed,
        followed,
    };
    let mut show_dropdown = use_signal(|| false);
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        loading_featured.set(true);
        spawn(async move {
            match load_featured_content().await {
                Ok(landscape) => {
                    featured_landscape.set(landscape);
                    loading_featured.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load featured landscape videos: {}", e);
                    loading_featured.set(false);
                }
            }
        });
    });
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        // Signer + relay readiness gate (canonical pattern, ref
        // routes/dms.rs): load_recent_live_streams streams via
        // stream_events_immediate and fetches contacts — firing before
        // NIP-65 relays land targets DEFAULT relays and can fall back to
        // the global feed on a transient contacts-fetch failure.
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        loading_recent_live_streams.set(true);
        spawn(async move {
            match load_recent_live_streams().await {
                Ok(streams) => {
                    recent_live_streams.set(streams);
                    loading_recent_live_streams.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load recent live streams: {}", e);
                    loading_recent_live_streams.set(false);
                }
            }
        });
    });
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        loading_recent_verts.set(true);
        spawn(async move {
            match load_recent_verts().await {
                Ok(verts) => {
                    recent_verts.set(verts);
                    loading_recent_verts.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load recent verts: {}", e);
                    loading_recent_verts.set(false);
                }
            }
        });
    });

    let params = VideoFeedParams {
        feed_type: *requested_feed.read(),
    };
    let feed = use_paginated_feed_with_mode(
        params,
        || true,
        move |params: VideoFeedParams, until: Option<u64>, paint: Paint<Event>| async move {
            video_feed::page(params, until, paint, side).await
        },
        video_feed::feed_key,
        PagingMode::Manual,
    );

    let live_filter = match *effective_feed.read() {
        FeedType::Following => match side.followed.read().as_ref() {
            Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                base: Filter::new().kinds(horizontal_kinds()),
                authors: authors.clone(),
            }),
            _ => None,
        },
        FeedType::Global => Some(LiveSubscriptionFilter::Global(
            Filter::new().kinds(horizontal_kinds()),
        )),
    };
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        *requested_feed.read(),
        video_feed::feed_key,
        move |event: &Event| {
            if !is_horizontal_video(event.kind.as_u16()) {
                return false;
            }
            if *effective_feed.peek() == FeedType::Following {
                side.followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey))
            } else {
                true
            }
        },
    );

    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur-sm border-b border-border",
                div { class: "px-6 py-4 flex items-center justify-between max-w-[1600px] mx-auto",
                    h1 { class: "text-2xl font-bold flex items-center gap-3",
                        crate::components::icons::VideoIcon { class: "w-7 h-7" }
                        "Videos"
                    }
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *loading_featured.read()
                            || *loading_recent_verts.read()
                            || *loading_recent_live_streams.read()
                            || *feed.loading.read()
                            || *feed.loading_more.read(),
                        onclick: move |_| {
                            feed.refresh.call(());
                        },
                        title: "Refresh",
                        if *loading_featured.read()
                            || *loading_recent_verts.read()
                            || *loading_recent_live_streams.read()
                            || *feed.loading.read()
                            || *feed.loading_more.read()
                        {
                            span { class: "inline-block w-5 h-5 border-2 border-foreground border-t-transparent rounded-full animate-spin" }
                        } else {
                            crate::components::icons::RefreshIcon { class: "w-5 h-5" }
                        }
                    }
                }
            }
            div { class: "max-w-[1600px] mx-auto px-6 py-6",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else {
                    if !featured_landscape.read().is_empty() {
                        div { class: "mb-8",
                            h2 { class: "text-xl font-semibold mb-4", "Featured Videos" }
                            div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                                for event in featured_landscape.read().iter().take(3) {
                                    LandscapeVideoCard {
                                        key: "{event.id}",
                                        event: event.clone(),
                                        feed_type: *effective_feed.read(),
                                    }
                                }
                            }
                        }
                    }
                    if !recent_verts.read().is_empty() {
                        div { class: "mb-8",
                            div { class: "mb-4 flex items-center justify-between gap-4",
                                h2 { class: "text-xl font-semibold", "Recent Verts" }
                                Link {
                                    to: crate::routes::Route::VideosVerts {},
                                    class: "text-sm font-medium text-primary hover:text-primary/80 transition",
                                    "More ->"
                                }
                            }
                            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                                for event in recent_verts.read().iter().take(5) {
                                    VertsVideoCard {
                                        key: "{event.id}",
                                        event: event.clone(),
                                        feed_type: FeedType::Following,
                                    }
                                }
                            }
                        }
                    }
                    if !recent_live_streams.read().is_empty() {
                        div { class: "mb-8",
                            div { class: "mb-4 flex items-center justify-between gap-4",
                                h2 { class: "text-xl font-semibold", "Live Now" }
                                Link {
                                    to: crate::routes::Route::VideosLive {},
                                    class: "text-sm font-medium text-primary hover:text-primary/80 transition",
                                    "More ->"
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                for event in recent_live_streams.read().iter().take(4) {
                                    MiniLiveStreamCard { key: "{event.id}", event: event.clone() }
                                }
                            }
                        }
                    }
                    div { class: "mt-8",
                        div { class: "flex items-center justify-between mb-4",
                            h2 { class: "text-xl font-semibold", "More Videos" }
                            div { class: "relative",
                                button {
                                    class: "flex items-center gap-2 px-4 py-2 bg-accent hover:bg-accent/80 rounded-lg transition",
                                    onclick: move |_| {
                                        let current = *show_dropdown.read();
                                        show_dropdown.set(!current);
                                    },
                                    span { "{effective_feed.read().label()}" }
                                    if *show_dropdown.read() {
                                        crate::components::icons::ChevronUpIcon { class: "w-4 h-4" }
                                    } else {
                                        crate::components::icons::ChevronDownIcon { class: "w-4 h-4" }
                                    }
                                }
                                if *show_dropdown.read() {
                                    div { class: "absolute top-full right-0 mt-2 bg-card border border-border rounded-lg shadow-lg min-w-[200px] overflow-hidden z-50",
                                        button {
                                            class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                            onclick: move |_| {
                                                requested_feed.set(FeedType::Following);
                                                effective_feed.set(FeedType::Following);
                                                show_dropdown.set(false);
                                            },
                                            div {
                                                div { class: "font-medium", "Following" }
                                                div { class: "text-xs text-muted-foreground",
                                                    "Videos from people you follow"
                                                }
                                            }
                                            if *effective_feed.read() == FeedType::Following {
                                                crate::components::icons::CheckIcon { class: "w-5 h-5" }
                                            }
                                        }
                                        div { class: "border-t border-border" }
                                        button {
                                            class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                            onclick: move |_| {
                                                requested_feed.set(FeedType::Global);
                                                effective_feed.set(FeedType::Global);
                                                show_dropdown.set(false);
                                            },
                                            div {
                                                div { class: "font-medium", "Global" }
                                                div { class: "text-xs text-muted-foreground",
                                                    "Videos from everyone"
                                                }
                                            }
                                            if *effective_feed.read() == FeedType::Global {
                                                crate::components::icons::CheckIcon { class: "w-5 h-5" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        NewItemsNotice {
                            count: *new_items.count.read(),
                            singular: "video",
                            plural: "videos",
                            sticky_top_class: None,
                            on_show: move |_| new_items.show.call(()),
                        }
                        if let Some(err) = feed.error.read().as_ref() {
                            div { class: "text-center py-12",
                                div { class: "text-destructive mb-2", "Error: {err}" }
                            }
                        } else if (!*feed.ready.read() || *feed.loading.read() || !*feed.settled.read())
                            && feed.items.read().is_empty()
                        {
                            div { class: "flex items-center justify-center py-12",
                                div { class: "w-8 h-8 border-4 border-primary border-t-transparent rounded-full animate-spin" }
                            }
                        } else if feed.items.read().is_empty() && !*feed.loading.read() {
                            div { class: "text-center py-12",
                                div { class: "mb-4 flex justify-center",
                                    crate::components::icons::VideoIcon { class: "w-24 h-24 text-muted-foreground" }
                                }
                                h3 { class: "text-xl font-semibold mb-2", "No horizontal videos yet" }
                                p { class: "text-muted-foreground", "Landscape videos will appear here" }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 gap-4",
                                for event in feed.items.read().iter() {
                                    if is_horizontal_video(event.kind.as_u16()) {
                                        LandscapeVideoCard {
                                            key: "{event.id}",
                                            event: event.clone(),
                                            feed_type: *effective_feed.read(),
                                        }
                                    }
                                }
                            }
                            if feed.load_more_error.read().is_some() {
                                LoadMoreNotice {
                                    on_retry: move |_| feed.retry_load_more.call(()),
                                }
                            }
                            if *feed.has_more.read() && feed.load_more_error.read().is_none() {
                                div { class: "flex justify-center mt-8",
                                    button {
                                        class: "px-6 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50",
                                        disabled: *feed.loading_more.read(),
                                        onclick: move |_| feed.load_more.call(()),
                                        if *feed.loading_more.read() {
                                            span { class: "inline-block w-5 h-5 border-2 border-primary-foreground border-t-transparent rounded-full animate-spin mr-2" }
                                            "Loading..."
                                        } else {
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
}
#[component]
fn LandscapeVideoCard(event: Event, feed_type: FeedType) -> Element {
    let video_meta = video_event_meta(&event);
    let author_metadata = crate::hooks::use_author_metadata(event.pubkey.to_string());
    let mut is_hovering = use_signal(|| false);
    let video_element_id = format!("preview-{}", &event.id.to_hex()[..12]);
    let video_element_id_for_effect = video_element_id.clone();
    use_effect(move || {
        let hovering = *is_hovering.read();
        let id = video_element_id_for_effect.clone();
        spawn(async move {
            let action = if hovering { "play" } else { "pause" };
            let js = format!(
                r#"(function() {{ var v = document.getElementById({id}); if (v) {{ if ({action} === "play") {{ v.play().catch(function(){{}}); }} else {{ v.pause(); v.currentTime = 0; }} }} }})()"#,
                id = crate::platform::editor_dom::js_string_literal(&id),
                action = crate::platform::editor_dom::js_string_literal(action),
            );
            let _ = document::eval(&js).await;
        });
    });
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            let pk = event.pubkey.to_string();
            truncate_pubkey(&pk)
        });
    let video_id = event.id.to_hex();
    let video_kind = event.kind;
    let video_src = if video_meta.thumbnail.is_none() {
        video_meta.url.as_ref().map(|u| format!("{}#t=0.1", u))
    } else {
        video_meta.url.clone()
    };

    rsx! {
        div {
            class: "group cursor-pointer",
            onmouseenter: move |_| is_hovering.set(true),
            onmouseleave: move |_| is_hovering.set(false),
            Link {
                to: crate::routes::Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id_with_kind(&video_id, None, Some(video_kind)),
                },
                div { class: "relative aspect-video bg-muted rounded-lg overflow-hidden mb-3",
                    if let Some(thumbnail) = &video_meta.thumbnail {
                        img {
                            src: "{thumbnail}",
                            alt: "{video_meta.title.as_deref().unwrap_or(\"Video\")}",
                            class: if *is_hovering.read() && video_meta.url.is_some() {
                                "w-full h-full object-cover absolute inset-0 opacity-0"
                            } else {
                                "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200"
                            },
                        }
                    }
                    if let Some(url) = &video_src {
                        video {
                            id: "{video_element_id}",
                            class: if video_meta.thumbnail.is_some() && !*is_hovering.read() {
                                "w-full h-full object-cover absolute inset-0 opacity-0"
                            } else {
                                "w-full h-full object-cover"
                            },
                            src: "{url}",
                            muted: true,
                            r#loop: true,
                            playsinline: true,
                            preload: "metadata",
                        }
                    }
                    if video_meta.thumbnail.is_none() && video_meta.url.is_none() {
                        div { class: "w-full h-full flex items-center justify-center bg-muted",
                            crate::components::icons::VideoIcon { class: "w-12 h-12 text-muted-foreground" }
                        }
                    }
                    if let Some(duration) = &video_meta.duration {
                        div { class: "absolute bottom-2 right-2 bg-black/80 text-white text-xs px-2 py-1 rounded",
                            "{duration}"
                        }
                    }
                }
                div {
                    if let Some(title) = &video_meta.title {
                        h3 { class: "font-semibold line-clamp-2 mb-1 group-hover:text-primary transition",
                            "{title}"
                        }
                    }
                    p { class: "text-sm text-muted-foreground mb-1", "{display_name}" }
                    p { class: "text-xs text-muted-foreground",
                        {format_relative_time_or(event.created_at.as_secs(), "just now")}
                    }
                }
            }
        }
    }
}
#[component]
fn VertsVideoCard(event: Event, feed_type: FeedType) -> Element {
    let video_meta = video_event_meta(&event);
    let mut is_hovering = use_signal(|| false);
    let video_element_id = format!("preview-vert-{}", &event.id.to_hex()[..12]);
    let video_element_id_for_effect = video_element_id.clone();
    use_effect(move || {
        let hovering = *is_hovering.read();
        let id = video_element_id_for_effect.clone();
        spawn(async move {
            let action = if hovering { "play" } else { "pause" };
            let js = format!(
                r#"(function() {{ var v = document.getElementById({id}); if (v) {{ if ({action} === "play") {{ v.play().catch(function(){{}}); }} else {{ v.pause(); v.currentTime = 0; }} }} }})()"#,
                id = crate::platform::editor_dom::js_string_literal(&id),
                action = crate::platform::editor_dom::js_string_literal(action),
            );
            let _ = document::eval(&js).await;
        });
    });
    let video_id = event.id.to_hex();
    let video_kind = event.kind;
    let video_src = if video_meta.thumbnail.is_none() {
        video_meta.url.as_ref().map(|u| format!("{}#t=0.1", u))
    } else {
        video_meta.url.clone()
    };

    rsx! {
        div {
            class: "group cursor-pointer",
            onmouseenter: move |_| is_hovering.set(true),
            onmouseleave: move |_| is_hovering.set(false),
            Link {
                to: crate::routes::Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id_with_kind(&video_id, None, Some(video_kind)),
                },
                div { class: "relative aspect-[9/16] bg-muted rounded-lg overflow-hidden mb-2",
                    if let Some(thumbnail) = &video_meta.thumbnail {
                        img {
                            src: "{thumbnail}",
                            alt: "{video_meta.title.as_deref().unwrap_or(\"Vert\")}",
                            class: if *is_hovering.read() && video_meta.url.is_some() {
                                "w-full h-full object-cover absolute inset-0 opacity-0"
                            } else {
                                "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200"
                            },
                        }
                    }
                    if let Some(url) = &video_src {
                        video {
                            id: "{video_element_id}",
                            class: if video_meta.thumbnail.is_some() && !*is_hovering.read() {
                                "w-full h-full object-cover absolute inset-0 opacity-0"
                            } else {
                                "w-full h-full object-cover"
                            },
                            src: "{url}",
                            muted: true,
                            r#loop: true,
                            playsinline: true,
                            preload: "metadata",
                        }
                    }
                    if video_meta.thumbnail.is_none() && video_meta.url.is_none() {
                        div { class: "w-full h-full flex items-center justify-center bg-muted",
                            crate::components::icons::VideoIcon { class: "w-8 h-8 text-muted-foreground" }
                        }
                    }
                    div { class: "absolute bottom-2 left-2 bg-black/80 text-white text-xs px-2 py-1 rounded flex items-center gap-1",
                        crate::components::icons::VideoIcon { class: "w-3 h-3" }
                        "Vert"
                    }
                }
                if let Some(title) = &video_meta.title {
                    p { class: "text-sm font-medium line-clamp-2 group-hover:text-primary transition",
                        "{title}"
                    }
                }
            }
        }
    }
}
async fn load_featured_content() -> Result<Vec<Event>, String> {
    log::info!("Loading featured landscape videos...");
    if let Some(pubkey_str) = auth_store::get_pubkey() {
        match nostr_client::fetch_contacts(pubkey_str).await {
            Ok(contacts) if !contacts.is_empty() => {
                let mut authors = Vec::new();
                for contact in contacts.iter() {
                    if let Ok(pk) = PublicKey::parse(contact) {
                        authors.push(pk);
                    }
                }
                if !authors.is_empty() {
                    let filter = Filter::new()
                        .kinds(horizontal_kinds())
                        .authors(authors)
                        .limit(20);
                    let mut all_events = Vec::new();
                    nostr_client::stream_video_events_from_connected_relays_batched(
                        filter,
                        Duration::from_secs(10),
                        20,
                        |batch| {
                            all_events.extend(batch);
                        },
                    )
                    .await
                    .unwrap_or(0);
                    all_events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                    let deduped = dedupe_videos_by_url(all_events);
                    let landscape_vec: Vec<Event> = deduped.into_iter().take(3).collect();
                    if !landscape_vec.is_empty() {
                        return Ok(landscape_vec);
                    }
                }
            }
            _ => {}
        }
    }
    log::info!("Falling back to global feed for featured landscape videos");
    let filter = Filter::new().kinds(horizontal_kinds()).limit(20);
    let mut all_events = Vec::new();
    nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        20,
        |batch| {
            all_events.extend(batch);
        },
    )
    .await
    .unwrap_or(0);
    all_events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    let deduped = dedupe_videos_by_url(all_events);
    let landscape_vec: Vec<Event> = deduped.into_iter().take(3).collect();
    Ok(landscape_vec)
}
async fn load_recent_verts() -> Result<Vec<Event>, String> {
    log::info!("Loading recent verts videos from Following feed...");
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return Ok(Vec::new());
    };
    match nostr_client::fetch_contacts(pubkey_str).await {
        Ok(contacts) if !contacts.is_empty() => {
            let mut authors = Vec::new();
            for contact in contacts.iter() {
                if let Ok(pk) = PublicKey::parse(contact) {
                    authors.push(pk);
                }
            }
            if !authors.is_empty() {
                let filter = Filter::new()
                    .kinds(vertical_kinds())
                    .authors(authors)
                    .limit(20);
                let mut all_events = Vec::new();
                nostr_client::stream_video_events_from_connected_relays_batched(
                    filter,
                    Duration::from_secs(10),
                    20,
                    |batch| {
                        all_events.extend(batch);
                    },
                )
                .await
                .unwrap_or(0);
                // Stories live in the rail, not on the verts shelf.
                crate::utils::stories::without_stories(&mut all_events);
                all_events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                let deduped = dedupe_videos_by_url(all_events);
                let verts_vec: Vec<Event> = deduped.into_iter().take(5).collect();
                return Ok(verts_vec);
            }
        }
        Ok(_) => {
            log::info!("User doesn't follow anyone, returning empty verts");
            return Ok(Vec::new());
        }
        Err(e) => {
            log::warn!("Failed to fetch contacts: {}", e);
            return Ok(Vec::new());
        }
    }
    Ok(Vec::new())
}
async fn load_recent_live_streams() -> Result<Vec<Event>, String> {
    let following_live = load_following_live_streams(None, LiveStreamStatusFilter::Live)
        .await
        .map(|(events, _, _, _, _)| events)
        .unwrap_or_default();
    if !following_live.is_empty() {
        return Ok(following_live.into_iter().take(4).collect());
    }

    let (global_live, _, _) = load_global_live_streams(None, LiveStreamStatusFilter::Live).await?;
    Ok(global_live.into_iter().take(4).collect())
}
