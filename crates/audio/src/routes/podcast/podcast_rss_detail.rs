//! RSS Podcast Detail Route
//!
//! Shows an RSS podcast fetched via Podcast Index ID:
//! - Podcast metadata (cover, title, description)
//! - Episode list with Podcasting 2.0 features
//! - V4V payment support (if available)
//! - Chapters, transcripts, soundbites
use crate::components::{icons, DisplayEpisode, PodcastEpisodeList};
use crate::hooks::{use_infinite_scroll_with_generation, use_stale_guard};
use crate::components::{podcast_index_auth_required, PodcastIndexInitializingState};
use crate::services::podcast_index::{self, PodcastFeed};
use crate::stores::{auth_store, nostr_client, podcast_subscription};
use crate::utils::markdown::sanitize_html;
use dioxus::prelude::*;
use crate::components::{ShareKind, ShareModal, ShareTarget};

enum RssPodcastDetailState {
    Initializing,
    Loaded(Box<PodcastFeed>, u64),
    AuthRequired,
    Error(String),
}

#[derive(Props, Clone, PartialEq)]
pub struct PodcastRssFeedDetailProps {
    pub podcast_id: String,
}
/// RSS podcast detail page (loaded via Podcast Index ID)
#[component]
pub fn PodcastRssFeedDetail(props: PodcastRssFeedDetailProps) -> Element {
    // Only fetch feed metadata, episodes are loaded incrementally
    let podcast_data = use_resource(use_reactive(&props.podcast_id, move |id_str| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        async move {
            if !client_initialized {
                return RssPodcastDetailState::Initializing;
            }
            let id: u64 = match id_str.parse() {
                Ok(id) => id,
                Err(_) => {
                    return RssPodcastDetailState::Error(format!("Invalid podcast ID: {}", id_str))
                }
            };
            if !has_signer {
                return RssPodcastDetailState::AuthRequired;
            }
            if !relays_applied {
                return RssPodcastDetailState::Initializing;
            }
            log::info!("Fetching podcast metadata for ID: {}", id);
            match podcast_index::get_podcast_by_id(id).await {
                Ok(feed) => {
                    log::info!("Successfully loaded podcast: {}", feed.title);
                    RssPodcastDetailState::Loaded(Box::new(feed), id)
                }
                Err(error) => RssPodcastDetailState::Error(error),
            }
        }
    }));
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "p-4 flex items-center gap-4",
                    Link {
                        to: crate::route_paths::podcast_home(),
                        class: "p-2 hover:bg-muted rounded-full transition",
                        icons::ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h1 { class: "text-xl font-bold", "Podcast" }
                }
            }
            match &*podcast_data.read() {
                Some(RssPodcastDetailState::Initializing) => rsx! {
                    PodcastIndexInitializingState {
                        item_label: "podcast",
}
                },
                Some(RssPodcastDetailState::Loaded(feed, id)) => rsx! {
                    for _ in std::iter::once(()) {
                        RssPodcastDetailContent {
                            key: "{id}",
                            feed: (**feed).clone(),
                            podcast_id: *id,
                        }
                    }
                },
                Some(RssPodcastDetailState::AuthRequired) => rsx! {
                    {podcast_index_auth_required("podcast", crate::route_paths::podcast_home().into(), "Back To Podcasts")}
                },
                Some(RssPodcastDetailState::Error(e)) => rsx! {
                    div { class: "p-4 text-center",
                        div { class: "text-destructive mb-2", "Failed to load podcast" }
                        div { class: "text-sm text-muted-foreground", "{e}" }
                    }
                },
                None => rsx! {
                    RssPodcastDetailSkeleton {}
                },
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct RssPodcastDetailContentProps {
    feed: PodcastFeed,
    podcast_id: u64,
}
#[component]
fn RssPodcastDetailContent(props: RssPodcastDetailContentProps) -> Element {
    let feed = props.feed.clone();
    let podcast_id = props.podcast_id;
    let auth = auth_store::AUTH_STATE.read();
    let mut show_share_modal = use_signal(|| false);

    // Infinite scroll state
    let mut episodes = use_signal(Vec::<DisplayEpisode>::new);
    let mut loading_more = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut initial_load_complete = use_signal(|| false);
    let load_guard = use_stale_guard();
    let list_generation = use_stale_guard();

    // Initial episode load (reacts to changing podcast_id/feed props)
    use_effect(use_reactive((&podcast_id, &feed), move |(pid, feed)| {
        let stamp = load_guard.bump();
        episodes.set(Vec::new());
        loading_more.set(false);
        has_more.set(true);
        initial_load_complete.set(false);
        spawn(async move {
            log::info!("Loading initial episodes for podcast {}", pid);
            match podcast_index::get_episodes_with_live_by_feed_id(pid, Some(30), None).await {
                Ok((eps, live_items)) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    log::info!(
                        "Loaded {} initial episodes ({} live items)",
                        eps.len(),
                        live_items.len()
                    );
                    has_more.set(eps.len() >= 30);
                    let mut display_eps: Vec<DisplayEpisode> = Vec::with_capacity(
                        eps.len() + live_items.len(),
                    );
                    let mut seen_live_ids: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    for live in &live_items {
                        if live
                            .status
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case("ended"))
                        {
                            continue;
                        }
                        let de = DisplayEpisode::from_podcast_index_live_episode(live, &feed);
                        if seen_live_ids.insert(de.id.clone()) {
                            display_eps.push(de);
                        }
                    }
                    for ep in &eps {
                        let de = DisplayEpisode::from_podcast_index_episode(ep, &feed);
                        if !seen_live_ids.contains(&de.id) {
                            display_eps.push(de);
                        }
                    }
                    #[cfg(feature = "android_auto")]
                    {
                        let mut music_tracks: Vec<crate::stores::music_player::MusicTrack> =
                            display_eps.iter().map(|de| de.to_music_track()).collect();
                        crate::stores::downloads::resolver::rewrite_playlist(&mut music_tracks);
                        if let Ok(json) = serde_json::to_string(&music_tracks) {
                            let cache_key = if let Some(ref guid) = feed.podcast_guid
                                && !guid.is_empty()
                            {
                                format!("episodes:rss:{}", guid)
                            } else {
                                format!("episodes:rss:{}", pid)
                            };
                            std::mem::drop(tokio::task::spawn_blocking(move || {
                                let _ = crate::platform::android_media::save_browse_cache(
                                    &cache_key, &json,
                                );
                            }));
                        }
                    }
                    episodes.set(display_eps);
                    list_generation.bump();
                }
                Err(e) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    log::error!("Failed to load episodes: {}", e);
                }
            }
            if !load_guard.is_stale(stamp) {
                initial_load_complete.set(true);
            }
        });
    }));

    // Load more callback - only runs after initial load is complete
    let load_more =
        {
            let feed = feed.clone();
            move || {
                // Don't load more until initial load is complete
                if !*initial_load_complete.peek() || *loading_more.peek() || !*has_more.peek() {
                    return;
                }
                let stamp = load_guard.current();
                let current_count = episodes.peek().len();
                let feed = feed.clone();
                loading_more.set(true);
                spawn(async move {
                    log::info!("Loading more episodes, skip: {}", current_count);
                    match podcast_index::get_episodes_by_feed_id(
                        podcast_id,
                        Some(30),
                        Some(current_count),
                    )
                    .await
                    {
                        Ok(new_eps) => {
                            if load_guard.is_stale(stamp) {
                                return;
                            }
                            log::info!("Loaded {} more episodes", new_eps.len());
                            if new_eps.is_empty() {
                                has_more.set(false);
                            } else {
                                has_more.set(new_eps.len() >= 30);
                                episodes.write().extend(new_eps.iter().map(|ep| {
                                    DisplayEpisode::from_podcast_index_episode(ep, &feed)
                                }));
                            }
                        }
                        Err(e) => {
                            if load_guard.is_stale(stamp) {
                                return;
                            }
                            has_more.set(false);
                            log::error!("Load more failed: {}", e);
                        }
                    }
                    if !load_guard.is_stale(stamp) {
                        loading_more.set(false);
                    }
                });
            }
        };

    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading_more, list_generation);

    let image_url = feed.get_image().map(|s| s.to_string()).unwrap_or_else(|| {
        nostrblue_protocol::identicon::shapes_data_url(&feed.title)
    });
    let has_v4v = feed.has_v4v();
    let podcast_guid = feed.podcast_guid.clone();
    let feed_url = feed.url.clone();
    let is_subscribed = use_memo(use_reactive(
        (&podcast_guid, &podcast_id),
        move |(guid_opt, pid)| {
            if let Some(ref guid) = guid_opt {
                podcast_subscription::is_subscribed(guid)
            } else {
                podcast_subscription::is_subscribed(&pid.to_string())
            }
        },
    ));
    let mut subscribing = use_signal(|| false);
    let category_names: Vec<String> = feed
        .categories
        .as_ref()
        .map(|cats| cats.values().cloned().collect())
        .unwrap_or_default();
    let safe_description = feed.description.as_ref().map(|d| sanitize_html(d));

    let episode_count = episodes.read().len();
    let safe_bg = nostrblue_protocol::css_safe_url(&image_url);

    rsx! {
        div { class: "pb-mobile-shell sm:pb-safe-player",
            div { class: "nb-audio-ambient-halo border-b border-border/60 bg-card/50",
                if let Some(bg_url) = safe_bg {
                    div {
                        class: "nb-audio-ambient-halo-bg",
                        style: "background-image: url('{bg_url}');",
                    }
                }
                div { class: "relative z-10 max-w-5xl mx-auto p-6",
                    div { class: "flex flex-col sm:flex-row gap-6",
                        img {
                            src: "{image_url}",
                            alt: "{feed.title}",
                            class: "w-32 h-32 md:w-40 md:h-40 rounded-2xl object-cover shadow-lg border border-border/60 shrink-0",
                            referrerpolicy: "no-referrer",
                        }
                        div { class: "flex-1 min-w-0",
                            h1 { class: "text-2xl sm:text-3xl font-bold nb-font-editorial", "{feed.title}" }
                            if let Some(ref author) = feed.author {
                                p { class: "text-muted-foreground mt-1", "{author}" }
                            }
                            div { class: "flex items-center gap-2 mt-2 flex-wrap",
                                span { class: "px-2 py-1 text-xs bg-green-500/20 text-green-400 rounded-full font-medium",
                                    "RSS"
                                }
                                if has_v4v {
                                    span {
                                        class: "px-2 py-1 text-xs bg-amber-500/20 text-amber-400 rounded-full font-medium flex items-center gap-1",
                                        icons::ZapIcon { class: "w-5 h-5" }
                                        "V4V Enabled"
                                    }
                                }
                            }
                            if !category_names.is_empty() {
                                div { class: "flex items-center gap-1 mt-2 flex-wrap",
                                    for cat in category_names.iter().take(4) {
                                        span {
                                            key: "{cat}",
                                            class: "px-2 py-0.5 text-xs bg-muted text-muted-foreground rounded",
                                            "{cat}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-3 mt-4",
                        if auth.is_authenticated {
                            button {
                                class: if *is_subscribed.read() || *subscribing.read() { "px-4 py-2 text-sm font-medium border border-border rounded-full hover:bg-muted transition" } else { "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition" },
                                disabled: *subscribing.read(),
                                onclick: {
                                    let url = feed_url.clone();
                                    let guid = podcast_guid.clone();
                                    let id = podcast_id;
                                    move |_| {
                                        if *subscribing.read() {
                                            return;
                                        }
                                        let url = url.clone();
                                        let guid = guid.clone();
                                        let sub_id = guid.clone().unwrap_or_else(|| id.to_string());
                                        let currently_subscribed = podcast_subscription::is_subscribed(&sub_id);
                                        subscribing.set(true);
                                        spawn(async move {
                                            if currently_subscribed {
                                                match podcast_subscription::remove_subscription(&sub_id).await {
                                                    Ok(()) => log::info!("Unsubscribed from podcast: {}", sub_id),
                                                    Err(e) => log::error!("Failed to unsubscribe: {}", e),
                                                }
                                            } else if let Some(ref guid) = guid {
                                                match podcast_subscription::add_rss_subscription(
                                                        guid,
                                                        Some(id),
                                                        Some(&url),
                                                    )
                                                    .await
                                                {
                                                    Ok(()) => {
                                                        log::info!(
                                                            "Subscribed to podcast: {} (guid: {})", url, guid
                                                        )
                                                    }
                                                    Err(e) => log::error!("Failed to subscribe: {}", e),
                                                }
                                            } else {
                                                log::error!("Cannot subscribe: podcast does not have a GUID");
                                            }
                                            subscribing.set(false);
                                        });
                                    }
                                },
                                if *subscribing.read() {
                                    "..."
                                } else if *is_subscribed.read() {
                                    "Subscribed"
                                } else {
                                    "Subscribe"
                                }
                            }
                        }
                        if has_v4v && auth.is_authenticated {
                            button {
                                class: "px-4 py-2 text-sm font-medium bg-amber-500 text-white rounded-full hover:bg-amber-600 transition flex items-center gap-2",
                                title: "Send sats",
                                onclick: {
                                    let show_track = crate::stores::music_player::MusicTrack {
                                        id: format!("rss-podcast-show:{}", feed.id),
                                        title: feed.title.clone(),
                                        artist: feed
                                            .author
                                            .clone()
                                            .or(feed.owner_name.clone())
                                            .unwrap_or_else(|| feed.title.clone()),
                                        album: None,
                                        media_url: String::new(),
                                        album_art_url: feed.get_image().map(String::from),
                                        artist_art_url: None,
                                        duration: None,
                                        artist_id: None,
                                        album_id: None,
                                        artist_npub: None,
                                        source: crate::stores::nostr_music::TrackSource::RssPodcast {
                                            feed_url: feed.url.clone(),
                                            podcast_id: Some(feed.id),
                                            episode_guid: feed
                                                .podcast_guid
                                                .clone()
                                                .unwrap_or_else(|| feed.id.to_string()),
                                            podcast_title: feed.title.clone(),
                                        },
                                        msat_total: None,
                                        created_at: None,
                                        is_podcast: true,
                                        is_live_stream: false,
                                        value_block: feed.value.as_ref().map(|v| {
                                            let model = v.model.as_ref();
                                            crate::utils::podcast::ValueBlock {
                                                value_type: model
                                                    .and_then(|m| m.model_type.clone())
                                                    .unwrap_or_else(|| "lightning".to_string()),
                                                method: model
                                                    .and_then(|m| m.method.clone())
                                                    .unwrap_or_else(|| "keysend".to_string()),
                                                suggested: model
                                                    .and_then(|m| m.suggested.as_ref())
                                                    .and_then(|s| s.parse().ok()),
                                                recipients: v
                                                    .destinations
                                                    .iter()
                                                    .map(|d| crate::utils::podcast::ValueRecipient {
                                                        name: d.name.clone(),
                                                        recipient_type: d
                                                            .dest_type
                                                            .clone()
                                                            .unwrap_or_else(|| "node".to_string()),
                                                        address: d
                                                            .address
                                                            .clone()
                                                            .unwrap_or_default(),
                                                        custom_key: d.custom_key.clone(),
                                                        custom_value: d.custom_value.clone(),
                                                        split: d.split.unwrap_or(100),
                                                        fee: d.fee,
                                                    })
                                                    .collect(),
                                                time_splits: Vec::new(),
                                            }
                                        }),
                                        chapters_url: None,
                                        transcripts: Vec::new(),
                                        description: feed.description.clone(),
                                        alternate_enclosures: Vec::new(),
                                    };
                                    move |_| {
                                        crate::stores::music_player::show_zap_dialog_for_track(
                                            Some(show_track.clone()),
                                        );
                                    }
                                },
                                icons::ZapIcon { class: "w-5 h-5" }
                                "Boost"
                            }
                        }
                        if let Some(href) = crate::utils::validation::safe_external_href(&feed.url) {
                            a {
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "px-4 py-2 text-sm font-medium border border-border rounded-full hover:bg-muted transition",
                                "RSS Feed"
                            }
                        }
                        if let Some(ref link) = feed.link {
                            if let Some(href) = crate::utils::validation::safe_external_href(link) {
                                a {
                                    href: "{href}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "p-2 hover:bg-muted rounded-full transition",
                                    title: "Visit website",
                                    icons::ExternalLinkIcon { class: "w-4 h-4" }
                                }
                            }
                        }
                        button {
                            class: "p-2 hover:bg-muted rounded-full transition",
                            title: "Share",
                            onclick: move |_| show_share_modal.set(true),
                            icons::ShareIcon { class: "w-5 h-5" }
                        }
                        crate::components::downloads::ShowAutoDownloadButton {
                            feed_url: feed_url.clone(),
                            title: Some(feed.title.clone()),
                            image: feed.get_image().map(String::from),
                        }
                    }
                }
            }
            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::content(
                        feed.title.clone(),
                        format!("https://nostr.blue/podcast/rss/{}", podcast_id),
                        ShareKind::Podcast,
                        feed.get_image().map(String::from),
                        None,
                    ),
                    on_close: move |_| show_share_modal.set(false),
                }
            }
            if let Some(ref desc) = safe_description {
                div { class: "px-6 py-4 border-b border-border",
                    div {
                        class: "text-sm text-muted-foreground prose prose-sm dark:prose-invert max-w-none",
                        dangerous_inner_html: "{desc}",
                    }
                }
            }
            div { class: "p-6",
                div { class: "flex items-center justify-between mb-4",
                    h2 { class: "font-semibold text-lg", "Episodes" }
                    span { class: "text-sm text-muted-foreground",
                        "{episode_count} episodes"
                        if *has_more.read() { "+" } else { "" }
                    }
                }
                PodcastEpisodeList {
                    episodes: episodes.read().clone(),
                    show_podcast_title: false,
                    enable_playlist: true,
                }
                // Sentinel element for infinite scroll
                if *has_more.read() {
                    div {
                        id: "{sentinel_id}",
                        class: "h-20 flex items-center justify-center",
                        if *loading_more.read() {
                            div { class: "flex items-center gap-3 text-muted-foreground",
                                span { class: "w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more episodes..."
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Skeleton loader for RSS podcast detail
#[component]
fn RssPodcastDetailSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse",
            div { class: "p-6",
                div { class: "flex gap-6",
                    div { class: "w-32 h-32 md:w-40 md:h-40 bg-muted rounded-lg" }
                    div { class: "flex-1 space-y-3",
                        div { class: "h-8 bg-muted rounded w-3/4" }
                        div { class: "h-4 bg-muted rounded w-1/2" }
                        div { class: "flex gap-2",
                            div { class: "h-6 bg-muted rounded-full w-12" }
                            div { class: "h-6 bg-muted rounded-full w-20" }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-b border-border space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
                div { class: "h-4 bg-muted rounded w-4/6" }
            }
            div { class: "p-6 space-y-4",
                div { class: "h-6 bg-muted rounded w-24" }
                for i in 0..5 {
                    div { key: "{i}", class: "flex gap-4 p-3",
                        div { class: "w-16 h-16 bg-muted rounded-lg" }
                        div { class: "flex-1 space-y-2",
                            div { class: "h-4 bg-muted rounded w-3/4" }
                            div { class: "h-3 bg-muted rounded w-full" }
                            div { class: "h-3 bg-muted rounded w-1/4" }
                        }
                    }
                }
            }
        }
    }
}
