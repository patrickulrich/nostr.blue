//! Podcast Home Route
//!
//! Discovery page for podcasts featuring:
//! - Platform filtering (All, RSS/Podcast 2.0, Nostr Native)
//! - Search for Nostr and RSS podcasts
//! - Trending/recent podcasts from both sources
//! - NIP-51 subscription management
use nostrblue_protocol::CompactSortExt;
use crate::components::{
    icons, DisplayEpisode, OpmlModal, PodcastAddFeedModal, PodcastEpisodeCard,
    PodcastEpisodeCardSkeleton, PodcastShow, PublishQueueIndicator, WotTogglePill,
};
use crate::routes::MobileMenuAvatarTrigger;
use crate::routes::podcast::discovery::{
    BoostedEpisodesRail, BoostedShowsRail, FollowsBoostsRail, LanguageRails, NewValueFeedsRail,
    NostrShowsRail, TopBoostersRail, TrendingRail,
};
use crate::components::PodcastIndexInitializingState;
use crate::services::podcast_index;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MUSIC_PLAYER};
use crate::stores::{auth_store, nostr_client, podcast_subscription, relay};
use crate::utils::podcast;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostr::prelude::SingleLetterTag;
use nostr_sdk::prelude::{Filter, Kind};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use universal_time::Instant;

const NOSTR_SHOWS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
static NOSTR_SHOWS_CACHE: Mutex<Option<(Instant, Vec<PodcastShow>)>> = Mutex::new(None);
/// Podcast home page
#[component]
pub fn PodcastHome() -> Element {
    let mut search_query = use_signal(String::new);
    let mut submitted_query = use_signal(String::new);
    let mut active_tab = use_signal(|| PodcastTab::Discover);
    let mut selected_platform = use_signal(|| String::from("all"));
    let mut wot_only = use_signal(|| false);
    let mut show_add_feed_modal = use_signal(|| false);
    let mut show_opml_modal = use_signal(|| false);
    let wot_active = crate::stores::social::wot_store::is_wot_active();
    use_effect(move || {
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *relay::USER_RELAYS_APPLIED.read();
        if client_ready && has_signer && relays_applied {
            let already_loading = podcast_subscription::PODCAST_SUBS.peek().loading;
            if !already_loading {
                spawn(async move {
                    if let Err(e) = podcast_subscription::fetch_subscriptions().await {
                        log::error!("Failed to fetch podcast subscriptions: {}", e);
                    }
                });
            }
        }
    });
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 nb-audio-header border-b border-border",
                div { class: "max-w-6xl mx-auto px-4 pt-3 pb-2 space-y-2.5",
                    div { class: "flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2.5 shrink-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            h1 { class: "text-xl sm:text-2xl font-bold nb-font-editorial tracking-tight shrink-0",
                                "Podcasts"
                            }
                        }
                        div { class: "flex-1 max-w-md relative hidden sm:block",
                            input {
                                class: "w-full px-4 py-1.5 pl-9 pr-9 bg-muted/60 border border-border rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                r#type: "text",
                                placeholder: "Search shows, episodes, guests...",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                                onkeydown: move |evt| {
                                    if evt.key() == Key::Enter {
                                        evt.prevent_default();
                                        let q = search_query.read().clone();
                                        submitted_query.set(q);
                                    }
                                },
                            }
                            div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                                icons::SearchIcon { class: "w-4 h-4" }
                            }
                            if !search_query.read().is_empty() || !submitted_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 text-muted-foreground hover:text-foreground rounded-full transition",
                                    title: "Clear search",
                                    onclick: move |_| {
                                        search_query.set(String::new());
                                        submitted_query.set(String::new());
                                    },
                                    icons::XMarkAlt3Icon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if *selected_platform.read() != "nostr" {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/80 text-muted-foreground hover:text-foreground hover:bg-accent transition inline-flex items-center gap-1.5 cursor-pointer",
                                    onclick: move |_| show_opml_modal.set(true),
                                    icons::DownloadIcon { class: "w-3.5 h-3.5" }
                                    "OPML"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-full text-xs font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 transition inline-flex items-center gap-1.5 cursor-pointer",
                                    onclick: move |_| show_add_feed_modal.set(true),
                                    icons::PlusIcon { class: "w-3.5 h-3.5" }
                                    "Add Feed"
                                }
                            }
                            PublishQueueIndicator {}
                        }
                    }
                    // Mobile search pill
                    div { class: "relative sm:hidden",
                        input {
                            class: "w-full px-4 py-2 pl-9 pr-9 bg-muted/60 border border-border rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "Search podcasts...",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                            onkeydown: move |evt| {
                                if evt.key() == Key::Enter {
                                    evt.prevent_default();
                                    let q = search_query.read().clone();
                                    submitted_query.set(q);
                                }
                            },
                        }
                        div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                            icons::SearchIcon { class: "w-4 h-4" }
                        }
                        if !search_query.read().is_empty() || !submitted_query.read().is_empty() {
                            button {
                                r#type: "button",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 text-muted-foreground hover:text-foreground rounded-full transition",
                                title: "Clear search",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    submitted_query.set(String::new());
                                },
                                icons::XMarkAlt3Icon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex gap-1.5",
                            for (value , label) in [("all", "All"), ("rss", "RSS / PC 2.0"), ("nostr", "Nostr Native")] {
                                button {
                                    r#type: "button",
                                    class: if *selected_platform.read() == value {
                                        "px-3 py-1 rounded-full text-xs font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 font-semibold transition"
                                    } else {
                                        "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 hover:bg-muted text-muted-foreground transition"
                                    },
                                    onclick: move |_| selected_platform.set(value.to_string()),
                                    "{label}"
                                }
                            }
                        }
                        if wot_active && *selected_platform.read() != "rss" {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| wot_only.toggle(),
                            }
                        }
                    }
                }
                div { class: "max-w-6xl mx-auto px-4 flex border-t border-border/50",
                    TabButton {
                        label: "Discover".to_string(),
                        active: *active_tab.read() == PodcastTab::Discover,
                        onclick: move |_| active_tab.set(PodcastTab::Discover),
                    }
                    TabButton {
                        label: tr("audio.inbox"),
                        active: *active_tab.read() == PodcastTab::Recent,
                        onclick: move |_| active_tab.set(PodcastTab::Recent),
                    }
                    TabButton {
                        label: tr("audio.library"),
                        active: *active_tab.read() == PodcastTab::Library,
                        onclick: move |_| active_tab.set(PodcastTab::Library),
                    }
                    TabButton {
                        label: "Offline".to_string(),
                        active: *active_tab.read() == PodcastTab::Offline,
                        onclick: move |_| active_tab.set(PodcastTab::Offline),
                    }
                }
            }
            div { class: "max-w-6xl mx-auto px-4 py-5",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    PodcastIndexInitializingState { item_label: "podcasts" }
                } else if !submitted_query.read().is_empty() {
                    PodcastSearchResults {
                        query: submitted_query.read().clone(),
                        platform: selected_platform.read().clone(),
                    }
                } else {
                    match *active_tab.read() {
                        PodcastTab::Discover => rsx! {
                            DiscoverTab {
                                platform: selected_platform.read().clone(),
                                wot_only: wot_active && *wot_only.read(),
                            }
                        },
                        PodcastTab::Recent => rsx! {
                            RecentFromSubscriptions { platform: selected_platform.read().clone() }
                        },
                        PodcastTab::Library => rsx! {
                            LibraryTab { platform: selected_platform.read().clone() }
                        },
                        PodcastTab::Offline => rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center justify-between",
                                    h2 { class: "text-lg font-bold nb-font-editorial", "Offline Episodes" }
                                    Link {
                                        to: crate::route_paths::settings_downloads(),
                                        class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline",
                                        "Manage Storage"
                                    }
                                }
                                crate::components::downloads::DownloadedShowsList {}
                            }
                        },
                    }
                }
            }
        }
        if *show_add_feed_modal.read() {
            PodcastAddFeedModal {
                on_close: move |_| show_add_feed_modal.set(false),
                on_added: move |_url| {
                    show_add_feed_modal.set(false);
                },
            }
        }
        if *show_opml_modal.read() {
            OpmlModal {
                on_close: move |_| show_opml_modal.set(false),
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum PodcastTab {
    Discover,
    Recent,
    Library,
    Offline,
}
#[derive(Props, Clone, PartialEq)]
struct TabButtonProps {
    label: String,
    active: bool,
    onclick: EventHandler<MouseEvent>,
}
#[component]
fn TabButton(props: TabButtonProps) -> Element {
    let class = if props.active {
        "flex-1 py-3 text-sm font-medium text-primary border-b-2 border-primary"
    } else {
        "flex-1 py-3 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent"
    };
    rsx! {
        button { class: "{class}", onclick: move |e| props.onclick.call(e), "{props.label}" }
    }
}
/// Discover tab - rail-based discovery
#[derive(Props, Clone, PartialEq)]
struct DiscoverTabProps {
    platform: String,
    #[props(default = false)]
    wot_only: bool,
}
#[component]
fn DiscoverTab(props: DiscoverTabProps) -> Element {
    let mut selected_category = use_signal(|| None::<String>);
    let mut surprise_loading = use_signal(|| false);
    let show_rss = props.platform != "nostr";
    let show_nostr = props.platform != "rss";
    let trending_days: u64 = 7;
    let has_signer = nostr_client::has_signer();
    // Subscribe ONLY to `current_track` and `is_playing` lenses so 250ms
    // `current_time` ticks never re-render the Discover page or its rails.
    let player_store = MUSIC_PLAYER.resolve();
    let active_podcast = player_store
        .current_track()
        .cloned()
        .filter(|t| {
            matches!(
                t.source,
                crate::stores::nostr_music::TrackSource::RssPodcast { .. }
                    | crate::stores::nostr_music::TrackSource::NostrPodcast { .. }
            )
        })
        .map(|t| (t, player_store.is_playing().cloned()));

    let trigger_surprise = move |_| {
        if *surprise_loading.read() || !nostr_client::has_signer() {
            return;
        }
        surprise_loading.set(true);
        spawn(async move {
            if let Ok(episodes) = podcast_index::get_random_episodes(Some(1), None, None).await
                && let Some(ep) = episodes.into_iter().next()
            {
                let feed = podcast_index::PodcastFeed {
                    id: ep.feed_id.unwrap_or(0),
                    title: ep.feed_title.clone().unwrap_or_else(|| "Podcast".into()),
                    url: ep.feed_url.clone().unwrap_or_default(),
                    image: ep.feed_image.clone(),
                    podcast_guid: ep.podcast_guid.clone(),
                    ..Default::default()
                };
                let track = DisplayEpisode::from_podcast_index_episode(&ep, &feed).to_music_track();
                crate::stores::music_player::play_track(track, None, None);
            }
            surprise_loading.set(false);
        });
    };

    rsx! {
        div { class: "space-y-8",
            // Continue Listening / Surprise Me Lounge Strip
            if let Some((ref track, playing)) = active_podcast {
                div { class: "rounded-2xl border border-border bg-card p-4 flex items-center gap-4 shadow-xs",
                    if let Some(ref art) = track.album_art_url {
                        img {
                            src: "{art}",
                            alt: "{track.title}",
                            class: "w-14 h-14 rounded-xl object-cover shrink-0 shadow-xs",
                            referrerpolicy: "no-referrer",
                        }
                    } else {
                        div { class: "w-14 h-14 rounded-xl bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                            icons::PodcastIcon { class: "w-6 h-6" }
                        }
                    }
                    div { class: "flex-1 min-w-0 space-y-1",
                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-blue-600 dark:text-blue-400",
                            "Continue Listening"
                        }
                        div { class: "font-semibold text-sm text-foreground truncate", "{track.title}" }
                        div { class: "text-xs text-muted-foreground truncate", "{track.artist}" }
                        ContinueListeningProgressBar {}
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold hover:from-blue-600 hover:to-blue-700 transition inline-flex items-center gap-1.5 shrink-0",
                        onclick: move |_| music_player::toggle_play(),
                        if playing {
                            icons::PauseIcon { class: "w-4 h-4" }
                            "Pause"
                        } else {
                            icons::PlayIcon { class: "w-4 h-4" }
                            "Resume"
                        }
                    }
                }
            }
            if has_signer && show_rss {
                div { class: "flex flex-wrap items-center justify-between gap-3 px-4 py-3 rounded-2xl border border-border bg-card/70",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center text-blue-500 shrink-0",
                            icons::ShuffleIcon { class: "w-4 h-4" }
                        }
                        div { class: "min-w-0",
                            div { class: "text-sm font-semibold text-foreground", "Not sure what to listen to?" }
                            div { class: "text-xs text-muted-foreground truncate", "Jump straight into a curated Podcasting 2.0 episode" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 text-xs font-semibold transition disabled:opacity-50 shrink-0",
                        disabled: *surprise_loading.read(),
                        onclick: trigger_surprise,
                        if *surprise_loading.read() { "Finding..." } else { "Surprise Me" }
                    }
                }
            }
            // Trending chart on top (NIP-98 authenticated), with the category
            // browse directly under it.
            if show_rss {
                TrendingRail { days: trending_days }
            }
            ApiCategoryTiles {
                selected: selected_category.read().clone(),
                on_select: move |cat: Option<String>| selected_category.set(cat),
            }
            BrowsePodcastsByCategory {
                platform: props.platform.clone(),
                category: selected_category.read().clone(),
            }
            // Boost charts and Podcast Index discovery.
            if show_rss {
                BoostedShowsRail {}
                BoostedEpisodesRail {}
                NewValueFeedsRail {}
                LanguageRails {}
            }
            // Nostr-native rails (work signed-out unless they enrich from
            // Podcast Index); boosters close the page.
            if show_nostr {
                FollowsBoostsRail {}
                NostrShowsRail { wot_only: props.wot_only }
                TopBoostersRail {}
            }
        }
    }
}
/// Isolated leaf progress bar for the Continue Listening banner so 250ms
/// `current_time` updates only re-render this 2-div bar, never `DiscoverTab`.
#[component]
fn ContinueListeningProgressBar() -> Element {
    let player_store = MUSIC_PLAYER.resolve();
    let pos = player_store.current_time().cloned();
    let dur = player_store.duration().cloned();
    if dur <= 0.0 {
        return rsx! {};
    }
    let pct = ((pos / dur) * 100.0).clamp(0.0, 100.0);
    rsx! {
        div { class: "h-1 bg-muted rounded-full overflow-hidden mt-1.5 max-w-xs",
            div { class: "h-full bg-blue-500 rounded-full", style: "width: {pct:.1}%" }
        }
    }
}

/// Browse podcasts by category - shows both RSS and Nostr podcasts
#[derive(Props, Clone, PartialEq)]
struct BrowsePodcastsByCategoryProps {
    platform: String,
    category: Option<String>,
}
#[component]
fn BrowsePodcastsByCategory(props: BrowsePodcastsByCategoryProps) -> Element {
    let show_rss = props.platform == "all" || props.platform == "rss";
    let show_nostr = props.platform == "all" || props.platform == "nostr";
    let mut category_signal = use_signal(|| props.category.clone());
    let mut platform_signal = use_signal(|| props.platform.clone());
    if *category_signal.read() != props.category {
        category_signal.set(props.category.clone());
    }
    if *platform_signal.read() != props.platform {
        platform_signal.set(props.platform.clone());
    }
    let category_for_label = props.category.clone();
    let rss_podcasts = use_resource(move || {
        let cat = category_signal.read().clone();
        let plat = platform_signal.read().clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = nostr_client::has_signer();
        async move {
            let should_fetch = plat == "all" || plat == "rss";
            if !should_fetch || !client_initialized || !has_signer {
                return Ok::<_, String>(Vec::new());
            }
            log::info!("Fetching trending podcasts with category: {:?}", cat);
            if let Some(ref category) = cat {
                podcast_index::get_trending(Some(25), Some(category)).await
            } else {
                podcast_index::get_trending(Some(25), None).await
            }
        }
    });
    let nostr_podcasts = use_resource(move || {
        let cat = category_signal.read().clone();
        let plat = platform_signal.read().clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        async move {
            let should_fetch = plat == "all" || plat == "nostr";
            if !should_fetch || !client_initialized {
                return Ok::<_, String>(Vec::new());
            }
            match fetch_nostr_podcast_shows().await {
                Ok(shows) => {
                    if let Some(ref category) = cat {
                        let cat_lower = category.to_lowercase();
                        let filtered: Vec<_> = shows
                            .into_iter()
                            .filter(|s| {
                                s.categories
                                    .iter()
                                    .any(|c| c.to_lowercase().contains(&cat_lower))
                            })
                            .collect();
                        Ok(filtered)
                    } else {
                        Ok(shows)
                    }
                }
                Err(e) => Err(e),
            }
        }
    });
    let rss_result = rss_podcasts.read();
    let rss_feeds = if show_rss {
        rss_result.as_ref().and_then(|r| r.as_ref().ok())
    } else {
        None
    };
    let nostr_result = nostr_podcasts.read();
    let nostr_shows = if show_nostr {
        nostr_result.as_ref().and_then(|r| r.as_ref().ok())
    } else {
        None
    };
    let rss_loading = show_rss && rss_result.is_none();
    let nostr_loading = show_nostr && nostr_result.is_none();
    let is_loading = rss_loading || nostr_loading;
    let rss_count = rss_feeds.map(|f| f.len()).unwrap_or(0);
    let nostr_count = nostr_shows.map(|s| s.len()).unwrap_or(0);
    let total_count = rss_count + nostr_count;
    let category_label = category_for_label.unwrap_or_else(|| "All".to_string());
    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center justify-between",
                h3 { class: "font-semibold",
                    "Browse Podcasts"
                    span { class: "text-xs text-muted-foreground font-normal ml-2", "({category_label})" }
                }
                if !is_loading && total_count > 0 {
                    span { class: "text-xs text-muted-foreground", "{total_count} podcast(s)" }
                }
            }
            if is_loading {
                div { class: "space-y-2",
                    for i in 0..8 {
                        BrowsePodcastRowSkeleton { key: "{i}" }
                    }
                }
            } else if total_count == 0 {
                div { class: "text-center py-8 text-muted-foreground",
                    "No podcasts found for this category."
                }
            } else {
                div { class: "space-y-2",
                    if let Some(feeds) = rss_feeds {
                        for feed in feeds.iter() {
                            BrowsePodcastRow {
                                key: "rss-{feed.id}",
                                title: feed.title.clone(),
                                author: feed.author.clone(),
                                image: feed.get_image().map(String::from),
                                is_nostr: false,
                                has_v4v: feed.has_v4v(),
                                route: crate::route_paths::podcast_rss_feed_detail(&(feed.id.to_string())),
                            }
                        }
                    }
                    if let Some(shows) = nostr_shows {
                        for show in shows.iter() {
                            BrowsePodcastRow {
                                key: "nostr-{show.id}",
                                title: show.title.clone(),
                                author: show.author.clone(),
                                image: show.image.clone(),
                                is_nostr: true,
                                has_v4v: true,
                                route: get_show_route(show),
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Row for a podcast in the browse list
#[derive(Props, Clone, PartialEq)]
struct BrowsePodcastRowProps {
    title: String,
    author: Option<String>,
    image: Option<String>,
    is_nostr: bool,
    has_v4v: bool,
    route: crate::route_paths::RoutePath,
}
#[component]
fn BrowsePodcastRow(props: BrowsePodcastRowProps) -> Element {
    let image = props.image.clone().unwrap_or_else(|| {
        nostrblue_protocol::identicon::shapes_data_url(&props.title)
    });
    rsx! {
        Link {
            to: props.route.clone(),
            class: "flex items-center gap-3 p-2 rounded-lg hover:bg-muted transition",
            img {
                src: "{image}",
                alt: "{props.title}",
                class: "w-14 h-14 rounded-lg object-cover shrink-0",
                referrerpolicy: "no-referrer",
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-medium truncate", "{props.title}" }
                div { class: "text-sm text-muted-foreground truncate",
                    if let Some(ref author) = props.author {
                        "{author}"
                    } else if props.is_nostr {
                        "Nostr Podcast"
                    } else {
                        "RSS Podcast"
                    }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                if props.has_v4v {
                    span { class: "px-1.5 py-0.5 text-[10px] font-medium bg-amber-500/20 text-amber-500 rounded",
                        "V4V"
                    }
                }
                if props.is_nostr {
                    span { class: "px-1.5 py-0.5 text-[10px] font-medium bg-purple-500/20 text-purple-400 rounded",
                        "Nostr"
                    }
                } else {
                    span { class: "px-1.5 py-0.5 text-[10px] font-medium bg-green-500/20 text-green-400 rounded",
                        "RSS"
                    }
                }
            }
        }
    }
}
#[component]
fn BrowsePodcastRowSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-2 animate-pulse",
            div { class: "w-14 h-14 rounded-lg bg-muted shrink-0" }
            div { class: "flex-1 min-w-0 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
            div { class: "flex gap-1.5",
                div { class: "w-8 h-4 bg-muted rounded" }
                div { class: "w-8 h-4 bg-muted rounded" }
            }
        }
    }
}
#[component]
fn TrendingPodcastCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card border border-border rounded-lg overflow-hidden animate-pulse",
            div { class: "aspect-square bg-muted" }
            div { class: "p-2 space-y-1",
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "h-2 bg-muted rounded w-2/3" }
            }
        }
    }
}
/// Category tiles from Podcast Index API
#[derive(Props, Clone, PartialEq)]
struct ApiCategoryTilesProps {
    selected: Option<String>,
    on_select: EventHandler<Option<String>>,
}
#[component]
fn ApiCategoryTiles(props: ApiCategoryTilesProps) -> Element {
    let mut categories = use_signal(|| None::<Vec<podcast_index::Category>>);
    let mut loading = use_signal(|| true);
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = nostr_client::has_signer();
        if !client_initialized || !has_signer {
            loading.set(false);
            return;
        }
        spawn(async move {
            match podcast_index::get_categories().await {
                Ok(cats) => {
                    log::info!("Fetched {} categories from Podcast Index", cats.len());
                    categories.set(Some(cats));
                }
                Err(e) => {
                    log::error!("Failed to fetch categories: {}", e);
                }
            }
            loading.set(false);
        });
    });
    let popular_cats = [
        "Technology",
        "Business",
        "Comedy",
        "News",
        "Science",
        "Education",
        "Sports",
        "Health & Fitness",
        "True Crime",
        "Music",
    ];
    let is_loading = *loading.read();
    let cats_data = categories.read();
    let category_buttons: Vec<(String, String, bool)> = if let Some(ref cats) = *cats_data {
        popular_cats
            .iter()
            .filter_map(|display_name| {
                cats.iter()
                    .find(|c| c.name.to_lowercase().contains(&display_name.to_lowercase()))
                    .map(|api_cat| {
                        let api_name = api_cat.name.clone();
                        let is_selected = props
                            .selected
                            .as_ref()
                            .map(|s| s == &api_name)
                            .unwrap_or(false);
                        (display_name.to_string(), api_name, is_selected)
                    })
            })
            .collect()
    } else {
        Vec::new()
    };
    let has_categories = !category_buttons.is_empty();
    rsx! {
        div { class: "space-y-2",
            h3 { class: "font-semibold text-sm", "Browse by Category" }
            if is_loading {
                div { class: "flex gap-2 overflow-x-auto pb-2",
                    for i in 0..8 {
                        div {
                            key: "{i}",
                            class: "px-3 py-1.5 rounded-full bg-muted animate-pulse w-20 h-7",
                        }
                    }
                }
            } else if has_categories {
                div { class: "flex gap-2 overflow-x-auto pb-2 scrollbar-thin scrollbar-thumb-muted",
                    button {
                        class: if props.selected.is_none() { "px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground whitespace-nowrap shrink-0" } else { "px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 text-foreground whitespace-nowrap shrink-0" },
                        onclick: move |_| props.on_select.call(None),
                        "All"
                    }
                    for (display_name , api_name , is_selected) in category_buttons.iter() {
                        button {
                            key: "{api_name}",
                            class: if *is_selected { "px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground whitespace-nowrap shrink-0" } else { "px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 text-foreground whitespace-nowrap shrink-0" },
                            onclick: {
                                let api_name = api_name.clone();
                                move |_| props.on_select.call(Some(api_name.clone()))
                            },
                            "{display_name}"
                        }
                    }
                }
            }
        }
    }
}
/// Recent tab props
#[derive(Props, Clone, PartialEq)]
struct RecentFromSubscriptionsProps {
    platform: String,
}
/// Recent tab - shows recent episodes from subscribed podcasts only
#[component]
fn RecentFromSubscriptions(props: RecentFromSubscriptionsProps) -> Element {
    let is_authenticated = auth_store::is_authenticated();
    let show_rss = props.platform == "all" || props.platform == "rss";
    let show_nostr = props.platform == "all" || props.platform == "nostr";
    let mut rss_episodes = use_signal(|| None::<Vec<DisplayEpisode>>);
    let mut nostr_episodes = use_signal(|| None::<Vec<DisplayEpisode>>);
    let mut rss_loading = use_signal(|| true);
    let mut nostr_loading = use_signal(|| true);
    let mut rss_error = use_signal(|| None::<String>);
    let mut rss_retry = use_signal(|| 0u32);
    let rss_guard = crate::hooks::use_stale_guard();
    let nostr_guard = crate::hooks::use_stale_guard();
    // Memoize stable subscription identities so background metadata hydration
    // (`podcast_id`/`title`/`image`/`feed_url`) does not re-trigger fetches,
    // while newly added/merged (`kind 10333`) subscriptions DO refresh Inbox.
    let rss_lookup_keys = use_memo(move || {
        let state = podcast_subscription::PODCAST_SUBS.read();
        let mut numeric_only: Vec<u64> = Vec::new();
        let mut guids: Vec<String> = Vec::new();
        for sub in state.subscriptions.iter().filter(|s| s.is_rss()).take(50) {
            if let Some(ref guid) = sub.podcast_guid {
                guids.push(guid.clone());
            } else if let Some(id) = sub.numeric_id() {
                numeric_only.push(id);
            }
        }
        (numeric_only, guids)
    });
    let nostr_coords_memo = use_memo(podcast_subscription::get_nostr_podcasts);
    use_effect(move || {
        let _retry = *rss_retry.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let subs_loaded = podcast_subscription::PODCAST_SUBS.read().loaded;
        let (numeric_ids, guid_only) = rss_lookup_keys();
        if !client_initialized || !has_signer || !subs_loaded {
            return;
        }
        let token = rss_guard.bump();
        rss_loading.set(true);
        rss_error.set(None);
        spawn(async move {
            if numeric_ids.is_empty() && guid_only.is_empty() {
                if !rss_guard.is_stale(token) {
                    rss_episodes.set(Some(Vec::new()));
                    rss_loading.set(false);
                }
                return;
            }
            let mut feeds_by_id: HashMap<u64, podcast_index::PodcastFeed> = HashMap::new();
            let mut fetch_err: Option<String> = None;
            let (id_feeds, guid_feeds) = futures::future::join(
                futures::future::join_all(
                    numeric_ids
                        .iter()
                        .copied()
                        .map(podcast_index::get_podcast_by_id),
                ),
                async {
                    if guid_only.is_empty() {
                        Ok(HashMap::new())
                    } else {
                        podcast_index::get_podcasts_batch_by_guid(&guid_only).await
                    }
                },
            )
            .await;
            for res in id_feeds {
                match res {
                    Ok(feed) => {
                        feeds_by_id.insert(feed.id, feed);
                    }
                    Err(e) if fetch_err.is_none() => fetch_err = Some(e),
                    Err(_) => {}
                }
            }
            match guid_feeds {
                Ok(resolved) => {
                    podcast_subscription::cache_resolved_rss_feeds(&resolved);
                    for feed in resolved.into_values() {
                        feeds_by_id.insert(feed.id, feed);
                    }
                }
                Err(e) => {
                    log::warn!("Inbox batch GUID lookup failed: {}", e);
                    if fetch_err.is_none() {
                        fetch_err = Some(e);
                    }
                }
            }
            let feed_ids: Vec<u64> = feeds_by_id.keys().copied().collect();
            let mut all_episodes = Vec::new();
            let (live_res, batch_eps_res) = futures::future::join(
                podcast_index::get_live_episodes(Some(50)),
                async {
                    if feed_ids.is_empty() {
                        Ok(Vec::new())
                    } else {
                        podcast_index::get_episodes_by_feed_ids(&feed_ids, None, Some(60), false)
                            .await
                    }
                },
            )
            .await;
            let mut seen_episode_ids: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            if let Ok(live_episodes) = live_res {
                for ep in live_episodes {
                    if let Some(feed_id) = ep.feed_id
                        && let Some(feed) = feeds_by_id.get(&feed_id)
                    {
                        let display = DisplayEpisode::from_podcast_index_live_episode(&ep, feed);
                        if seen_episode_ids.insert(display.id.clone()) {
                            all_episodes.push(display);
                        }
                    }
                }
            }
            match batch_eps_res {
                Ok(episodes) => {
                    for ep in &episodes {
                        if let Some(feed_id) = ep.feed_id
                            && let Some(feed) = feeds_by_id.get(&feed_id)
                        {
                            let display = DisplayEpisode::from_podcast_index_episode(ep, feed);
                            if seen_episode_ids.insert(display.id.clone()) {
                                all_episodes.push(display);
                            }
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Inbox episode batch fetch failed: {}", e);
                    if fetch_err.is_none() {
                        fetch_err = Some(e);
                    }
                }
            }
            if !rss_guard.is_stale(token) {
                if all_episodes.is_empty() {
                    rss_error.set(fetch_err);
                } else {
                    rss_error.set(None);
                }
                rss_episodes.set(Some(all_episodes));
                rss_loading.set(false);
            }
        });
    });
    use_effect(move || {
        let _retry = *rss_retry.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let subs_loaded = podcast_subscription::PODCAST_SUBS.read().loaded;
        let nostr_coords = nostr_coords_memo();
        if !client_initialized || !has_signer || !subs_loaded {
            return;
        }
        let token = nostr_guard.bump();
        nostr_loading.set(true);
        spawn(async move {
            let mut all_episodes = Vec::new();
            let subscribed_pubkeys: Vec<String> = nostr_coords
                .iter()
                .filter_map(|coord| {
                    let parts: Vec<&str> = coord.split(':').collect();
                    if parts.len() >= 2 {
                        Some(parts[1].to_lowercase())
                    } else {
                        None
                    }
                })
                .collect();
            if subscribed_pubkeys.is_empty() {
                if !nostr_guard.is_stale(token) {
                    nostr_episodes.set(Some(Vec::new()));
                    nostr_loading.set(false);
                }
                return;
            }
            if let Ok(episodes) = fetch_recent_nostr_episodes().await {
                for ep in episodes {
                    let is_subscribed = match &ep.source {
                        crate::stores::nostr_music::TrackSource::NostrPodcast {
                            pubkey, ..
                        } => subscribed_pubkeys
                            .iter()
                            .any(|sub_pk| sub_pk == &pubkey.to_lowercase()),
                        _ => false,
                    };
                    if is_subscribed {
                        all_episodes.push(ep);
                    }
                }
            }
            if !nostr_guard.is_stale(token) {
                nostr_episodes.set(Some(all_episodes));
                nostr_loading.set(false);
            }
        });
    });
    if !is_authenticated {
        return rsx! {
            div { class: "text-center py-16 space-y-4",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::PodcastIcon { class: "w-6 h-6" }
                }
                h3 { class: "text-lg font-semibold", "Sign in to see recent episodes" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Subscribe to podcasts and see their latest episodes here."
                }
            }
        };
    }
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    if client_ready && !has_signer {
        return rsx! {
            div { class: "text-center py-16 space-y-4",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::LockIcon { class: "w-6 h-6".to_string() }
                }
                h3 { class: "text-lg font-semibold", "Signer required for Podcast Inbox" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Connect a signer to sync your Nostr subscriptions and fetch latest episodes from Podcast Index."
                }
            }
        };
    }
    let merged_episodes = {
        let mut all = Vec::new();
        if show_rss
            && let Some(ref eps) = *rss_episodes.read() {
                all.extend(eps.clone());
            }
        if show_nostr
            && let Some(ref eps) = *nostr_episodes.read() {
                all.extend(eps.clone());
            }
        all.sort_compact_by(|a, b| match (a.is_live, b.is_live) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => b.created_at.cmp(&a.created_at),
        });
        all
    };
    let has_any_data = !merged_episodes.is_empty();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let subs_state = podcast_subscription::PODCAST_SUBS.read();
    let subs_loading = subs_state.loading;
    let subs_loaded = subs_state.loaded;
    let subs_error = subs_state.error.clone();
    let subs_empty = subs_state.subscriptions.is_empty();
    drop(subs_state);
    if subs_loaded && subs_empty && let Some(err) = subs_error {
        return rsx! {
            div { class: "text-center py-14 space-y-3 rounded-2xl border border-border bg-card/60 px-4",
                div { class: "w-12 h-12 rounded-full bg-destructive/10 text-destructive flex items-center justify-center mx-auto",
                    icons::AlertTriangleIcon { class: "w-6 h-6".to_string() }
                }
                h3 { class: "text-base font-semibold", "Could not load podcast subscriptions" }
                p { class: "text-muted-foreground text-xs max-w-md mx-auto", "{err}" }
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| {
                        spawn(async move {
                            let _ = podcast_subscription::fetch_subscriptions().await;
                        });
                    },
                    {tr("common.retry")}
                }
            }
        };
    }
    let has_rss_subs = {
        let (numeric_ids, guid_only) = rss_lookup_keys();
        !numeric_ids.is_empty() || !guid_only.is_empty()
    };
    let has_nostr_subs = !nostr_coords_memo().is_empty();
    let rss_still_loading =
        show_rss && has_rss_subs && (*rss_loading.read() || rss_episodes.read().is_none());
    let nostr_still_loading = show_nostr
        && has_nostr_subs
        && (!client_ready || *nostr_loading.read() || nostr_episodes.read().is_none());
    let is_initial_loading = !client_ready
        || !relays_applied
        || !subs_loaded
        || (subs_loading && subs_empty)
        || rss_still_loading
        || nostr_still_loading;
    if is_initial_loading && !has_any_data {
        return rsx! {
            div { class: "space-y-1",
                for i in 0..5 {
                    PodcastEpisodeCardSkeleton { key: "{i}" }
                }
            }
        };
    }
    if merged_episodes.is_empty() {
        if show_rss && let Some(err) = rss_error.read().clone() {
            return rsx! {
                div { class: "text-center py-14 space-y-3 rounded-2xl border border-border bg-card/60 px-4",
                    div { class: "w-12 h-12 rounded-full bg-destructive/10 text-destructive flex items-center justify-center mx-auto",
                        icons::AlertTriangleIcon { class: "w-6 h-6".to_string() }
                    }
                    h3 { class: "text-base font-semibold", "Could not load episodes from Podcast Index" }
                    p { class: "text-muted-foreground text-xs max-w-md mx-auto", "{err}" }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            rss_episodes.set(None);
                            rss_error.set(None);
                            rss_loading.set(true);
                            let next = rss_retry.peek().wrapping_add(1);
                            rss_retry.set(next);
                        },
                        {tr("common.retry")}
                    }
                }
            };
        }
        let platform_msg = match props.platform.as_str() {
            "rss" => "RSS/Podcast 2.0",
            "nostr" => "Nostr",
            _ => "any",
        };
        return rsx! {
            div { class: "text-center py-16 space-y-4",
                div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center mx-auto text-muted-foreground",
                    icons::PodcastIcon { class: "w-7 h-7" }
                }
                h3 { class: "text-lg font-semibold nb-font-editorial", "Your inbox is quiet" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Subscribe to {platform_msg} podcasts in Discover or import an OPML file to populate your listening timeline."
                }
            }
        };
    }
    rsx! {
        div { class: "nb-path-timeline space-y-3",
            for ep in merged_episodes.iter().take(50) {
                div { key: "{ep.id}", class: "relative",
                    div { class: "nb-path-timeline-node",
                        if let Some(ref img) = ep.image.as_ref().or(ep.podcast_image.as_ref()) {
                            img {
                                src: "{img}",
                                alt: "",
                                class: "w-full h-full object-cover",
                                loading: "lazy",
                                referrerpolicy: "no-referrer",
                            }
                        } else {
                            div { class: "w-full h-full flex items-center justify-center text-blue-500",
                                icons::PodcastIcon { class: "w-3 h-3" }
                            }
                        }
                    }
                    div { class: "rounded-xl border border-border/70 bg-card/80 hover:border-border transition",
                        PodcastEpisodeCard {
                            episode: ep.clone(),
                            show_podcast_title: true,
                        }
                    }
                }
            }
            if rss_still_loading {
                div { class: "text-xs text-muted-foreground text-center py-2",
                    "Loading RSS episodes..."
                }
            }
            if nostr_still_loading {
                div { class: "text-xs text-muted-foreground text-center py-2",
                    "Loading Nostr episodes..."
                }
            }
        }
    }
}
/// Library tab props
#[derive(Props, Clone, PartialEq)]
struct LibraryTabProps {
    platform: String,
}
/// Library tab - shows subscribed podcasts
#[component]
fn LibraryTab(props: LibraryTabProps) -> Element {
    let is_authenticated = auth_store::is_authenticated();
    let show_rss = props.platform == "all" || props.platform == "rss";
    let show_nostr = props.platform == "all" || props.platform == "nostr";
    let mut show_downloads = use_signal(|| false);
    let mut library_retry = use_signal(|| 0u32);
    // Stable RSS identity memo so hydrating metadata (`podcast_id`/`title`/`image`/`feed_url`)
    // never re-triggers the batched Podcast Index request.
    let rss_lookup_keys = use_memo(move || {
        let state = podcast_subscription::PODCAST_SUBS.read();
        let mut numeric_only: Vec<u64> = Vec::new();
        let mut guids: Vec<String> = Vec::new();
        for sub in state.subscriptions.iter().filter(|s| s.is_rss()) {
            if let Some(ref guid) = sub.podcast_guid {
                guids.push(guid.clone());
            } else if let Some(id) = sub.numeric_id() {
                numeric_only.push(id);
            }
        }
        (numeric_only, guids)
    });
    // Single batched Podcast Index resolution for ALL RSS subscriptions in Library
    // (avoids N+1 concurrent NIP-98 signing calls on Android NIP-55 signers).
    let resolved_rss_feeds = use_resource(move || {
        let _retry = *library_retry.read();
        let authenticated = auth_store::is_authenticated();
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let subs_loaded = podcast_subscription::PODCAST_SUBS.read().loaded;
        let (numeric_ids, guids) = rss_lookup_keys();
        async move {
            if !authenticated
                || !client_ready
                || !has_signer
                || !subs_loaded
                || (numeric_ids.is_empty() && guids.is_empty())
            {
                return Ok::<
                    (
                        HashMap<u64, podcast_index::PodcastFeed>,
                        HashMap<String, podcast_index::PodcastFeed>,
                    ),
                    String,
                >((HashMap::new(), HashMap::new()));
            }
            let mut by_id: HashMap<u64, podcast_index::PodcastFeed> = HashMap::new();
            let mut by_guid: HashMap<String, podcast_index::PodcastFeed> = HashMap::new();
            let mut first_err: Option<String> = None;

            let (id_results, guid_result) = futures::future::join(
                futures::future::join_all(numeric_ids.into_iter().map(|id| async move {
                    (id, podcast_index::get_podcast_by_id(id).await)
                })),
                async {
                    if guids.is_empty() {
                        Ok(HashMap::new())
                    } else {
                        podcast_index::get_podcasts_batch_by_guid(&guids).await
                    }
                },
            )
            .await;

            for (id, res) in id_results {
                match res {
                    Ok(feed) => {
                        if let Some(ref g) = feed.podcast_guid {
                            by_guid.insert(g.to_lowercase(), feed.clone());
                        }
                        by_id.insert(id, feed);
                    }
                    Err(e) if first_err.is_none() => first_err = Some(e),
                    Err(_) => {}
                }
            }
            match guid_result {
                Ok(map) => {
                    podcast_subscription::cache_resolved_rss_feeds(&map);
                    for (g, feed) in map {
                        if feed.id != 0 {
                            by_id.insert(feed.id, feed.clone());
                        }
                        by_guid.insert(g.to_lowercase(), feed);
                    }
                }
                Err(e) => {
                    log::warn!("Library batch GUID lookup failed: {}", e);
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
            if by_id.is_empty()
                && by_guid.is_empty()
                && let Some(err) = first_err
            {
                return Err(err);
            }
            Ok((by_id, by_guid))
        }
    });

    let downloads_active = *show_downloads.read();
    if !is_authenticated {
        return rsx! {
            div { class: "space-y-6",
                div { class: "text-center py-12 rounded-2xl border border-border bg-card/60 space-y-3",
                    div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center mx-auto text-blue-500",
                        icons::PodcastIcon { class: "w-6 h-6" }
                    }
                    h3 { class: "text-lg font-semibold nb-font-editorial", "Sign in to sync your subscriptions" }
                    p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                        "Sync follows across apps via Nostr (kind 30003 & kind 10333), or add local RSS feeds and view offline downloads below."
                    }
                }
                crate::components::downloads::DownloadedShowsList {}
            }
        };
    }
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let subs_state = podcast_subscription::PODCAST_SUBS.read();
    let all_subscriptions = subs_state.subscriptions.clone();
    let is_loading = subs_state.loading;
    let subs_loaded = subs_state.loaded;
    let subs_error = subs_state.error.clone();
    drop(subs_state);
    let subscriptions: Vec<_> = all_subscriptions
        .into_iter()
        .filter(|sub| {
            if sub.is_rss() {
                show_rss
            } else if sub.is_nostr() {
                show_nostr
            } else {
                true
            }
        })
        .collect();
    let waiting_for_subs = has_signer
        && (!client_ready
            || !relays_applied
            || !subs_loaded
            || (is_loading && subscriptions.is_empty()));
    if waiting_for_subs && !downloads_active {
        return rsx! {
            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-3",
                for i in 0..8 {
                    TrendingPodcastCardSkeleton { key: "{i}" }
                }
            }
        };
    }
    if subscriptions.is_empty() && !downloads_active {
        if let Some(err) = subs_error {
            return rsx! {
                div { class: "space-y-4",
                    div { class: "flex items-center justify-end",
                        crate::components::downloads::DownloadedFilterChip {
                            active: downloads_active,
                            ontoggle: move |_| show_downloads.toggle(),
                        }
                    }
                    div { class: "text-center py-14 space-y-3 rounded-2xl border border-border bg-card/60 px-4",
                        div { class: "w-12 h-12 rounded-full bg-destructive/10 text-destructive flex items-center justify-center mx-auto",
                            icons::AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold", "Could not load your podcast library" }
                        p { class: "text-muted-foreground text-xs max-w-md mx-auto", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    let _ = podcast_subscription::fetch_subscriptions().await;
                                });
                            },
                            {tr("common.retry")}
                        }
                    }
                }
            };
        }
        let platform_msg = match props.platform.as_str() {
            "rss" => "RSS/Podcast 2.0",
            "nostr" => "Nostr",
            _ => "",
        };
        return rsx! {
            div { class: "space-y-4",
                div { class: "flex items-center justify-end",
                    crate::components::downloads::DownloadedFilterChip {
                        active: downloads_active,
                        ontoggle: move |_| show_downloads.toggle(),
                    }
                }
                div { class: "text-center py-16 space-y-4",
                    div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                        icons::PodcastIcon { class: "w-6 h-6" }
                    }
                    h3 { class: "text-lg font-semibold",
                        if platform_msg.is_empty() {
                            "Your library is empty"
                        } else {
                            "No {platform_msg} subscriptions"
                        }
                    }
                    p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                        "Subscribe to podcasts from the Discover tab to build your library."
                    }
                }
            }
        };
    }
    let rss_batch_snapshot = resolved_rss_feeds.read();
    let rss_batch_loading = rss_batch_snapshot.is_none();
    let (rss_by_id, rss_by_guid, rss_batch_error) = match rss_batch_snapshot.as_ref() {
        Some(Ok((by_id, by_guid))) => (Some(by_id), Some(by_guid), None),
        Some(Err(err)) => (None, None, Some(err.clone())),
        None => (None, None, None),
    };
    rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center justify-between gap-2",
                div { class: "text-sm text-muted-foreground", "{subscriptions.len()} subscribed podcast(s)" }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1 rounded-full text-xs font-medium border border-border bg-card hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            let next = library_retry.peek().wrapping_add(1);
                            library_retry.set(next);
                            spawn(async move {
                                let _ = podcast_subscription::fetch_subscriptions().await;
                            });
                        },
                        {tr("common.refresh")}
                    }
                    crate::components::downloads::DownloadedFilterChip {
                        active: downloads_active,
                        ontoggle: move |_| show_downloads.toggle(),
                    }
                }
            }
            if !downloads_active && let Some(err) = rss_batch_error {
                div { class: "p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 flex items-center justify-between gap-3 text-xs",
                    div { class: "min-w-0",
                        div { class: "font-medium text-foreground",
                            "Podcast Index metadata lookup failed"
                        }
                        div { class: "text-muted-foreground truncate", "{err}" }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-secondary hover:bg-accent text-foreground font-medium shrink-0 cursor-pointer",
                        onclick: move |_| {
                            let next = library_retry.peek().wrapping_add(1);
                            library_retry.set(next);
                        },
                        {tr("common.retry")}
                    }
                }
            }
            if downloads_active {
                crate::components::downloads::DownloadedShowsList {}
            } else {
                div { class: "space-y-2",
                    for sub in subscriptions {
                        {
                            let sub_key = sub
                                .podcast_guid
                                .clone()
                                .or_else(|| sub.podcast_id.map(|id| format!("id:{}", id)))
                                .or_else(|| sub.nostr_coordinate.clone())
                                .unwrap_or_else(|| sub.title.clone().unwrap_or_default());
                            let prefetched_rss = sub
                                .podcast_guid
                                .as_deref()
                                .and_then(|g| rss_by_guid.and_then(|m| m.get(&g.to_lowercase())))
                                .or_else(|| {
                                    sub.podcast_id
                                        .and_then(|id| rss_by_id.and_then(|m| m.get(&id)))
                                })
                                .cloned();
                            rsx! {
                                SubscribedPodcastRow {
                                    key: "{sub_key}",
                                    subscription: sub.clone(),
                                    prefetched_rss,
                                    rss_batch_loading,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Row component for subscribed podcast in Library
#[derive(Props, Clone, PartialEq)]
struct SubscribedPodcastRowProps {
    subscription: podcast_subscription::PodcastSubscription,
    #[props(default)]
    prefetched_rss: Option<podcast_index::PodcastFeed>,
    #[props(default = false)]
    rss_batch_loading: bool,
}
/// Metadata loaded for a subscribed podcast (unified for RSS and Nostr)
#[derive(Clone, Debug)]
enum SubscriptionMetadata {
    Rss(Box<podcast_index::PodcastFeed>),
    Nostr {
        title: String,
        image: Option<String>,
        author: Option<String>,
    },
}
#[component]
fn SubscribedPodcastRow(props: SubscribedPodcastRowProps) -> Element {
    let sub = props.subscription.clone();
    let is_nostr = sub.nostr_coordinate.is_some();
    let nostr_coord_for_fetch = sub.nostr_coordinate.clone();
    // Only Nostr-native podcast rows query relays per row; RSS subscriptions are
    // resolved in a single batched `get_podcasts_batch_by_guid` call in `LibraryTab`.
    let nostr_data = use_resource(move || {
        let nostr_coord = nostr_coord_for_fetch.clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        async move {
            let coord = nostr_coord?;
            if !client_initialized {
                return None;
            }
            let Some(filter) = parse_podcast_coordinate_filter(&coord) else {
                log::warn!("Invalid Nostr podcast coordinate '{}'", coord);
                return None;
            };
            if let Ok(events) =
                nostr_client::fetch_events_aggregated(filter, Duration::from_secs(5)).await
                && let Some(event) = events.into_iter().next()
                && let Ok(metadata) = podcast::parse_any_podcast_metadata(&event)
            {
                return Some(SubscriptionMetadata::Nostr {
                    title: metadata.title,
                    image: metadata.image,
                    author: metadata.author,
                });
            }
            None
        }
    });
    let nostr_snapshot = nostr_data.read();
    let metadata: Option<SubscriptionMetadata> = if let Some(ref feed) = props.prefetched_rss {
        Some(SubscriptionMetadata::Rss(Box::new(feed.clone())))
    } else if is_nostr {
        nostr_snapshot.as_ref().and_then(|r| r.clone())
    } else {
        None
    };
    let (title, image, author) = match metadata.as_ref() {
        Some(SubscriptionMetadata::Rss(feed)) => (
            feed.title.clone(),
            feed.get_image()
                .map(String::from)
                .or_else(|| props.subscription.image.clone())
                .unwrap_or_else(|| {
                    nostrblue_protocol::identicon::shapes_data_url(&feed.title)
                }),
            feed.author.clone(),
        ),
        Some(SubscriptionMetadata::Nostr {
            title,
            image,
            author,
        }) => (
            title.clone(),
            image
                .clone()
                .or_else(|| props.subscription.image.clone())
                .unwrap_or_else(|| {
                    nostrblue_protocol::identicon::shapes_data_url(title)
                }),
            author.clone(),
        ),
        None => {
            let fallback_title = props
                .subscription
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| props.subscription.feed_url.clone().filter(|u| !u.trim().is_empty()))
                .unwrap_or_else(|| {
                    if let Some(id) = props.subscription.podcast_id {
                        format!("Podcast #{}", id)
                    } else if props.subscription.podcast_guid.is_some() {
                        "Loading podcast...".to_string()
                    } else {
                        "Nostr Podcast".to_string()
                    }
                });
            let fallback_image = props.subscription.image.clone().unwrap_or_else(|| {
                nostrblue_protocol::identicon::shapes_data_url(&fallback_title)
            });
            (fallback_title, fallback_image, None)
        }
    };
    let route = props
        .subscription
        .podcast_id
        .map(|podcast_id| crate::route_paths::podcast_rss_feed_detail(&(podcast_id.to_string())))
        .or_else(|| {
            if let Some(SubscriptionMetadata::Rss(feed)) = metadata.as_ref()
                && feed.id != 0
            {
                Some(crate::route_paths::podcast_rss_feed_detail(&(feed.id.to_string())))
            } else {
                None
            }
        })
        .or_else(|| {
            props.subscription.nostr_coordinate.as_ref().map(|coord| {
                crate::route_paths::podcast_nostr_detail(&(coord.clone()))
            })
        });
    let is_loading = if is_nostr {
        nostr_snapshot.is_none()
    } else {
        props.rss_batch_loading && metadata.is_none() && props.subscription.title.is_none()
    };
    if let Some(route) = route {
        rsx! {
            Link {
                to: route,
                class: "flex items-center gap-3 p-2 rounded-lg hover:bg-muted transition",
                if is_loading {
                    div { class: "w-12 h-12 rounded bg-muted animate-pulse" }
                    div { class: "flex-1 min-w-0 space-y-1",
                        div { class: "h-4 bg-muted rounded w-32 animate-pulse" }
                        div { class: "h-3 bg-muted rounded w-20 animate-pulse" }
                    }
                } else {
                    img {
                        src: "{image}",
                        alt: "{title}",
                        class: "w-12 h-12 rounded object-cover",
                        referrerpolicy: "no-referrer",
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "font-medium truncate", "{title}" }
                        div { class: "text-xs text-muted-foreground truncate",
                            if let Some(ref auth) = author {
                                "{auth}"
                            } else if is_nostr {
                                "Nostr Podcast"
                            } else {
                                "RSS Feed"
                            }
                        }
                    }
                }
            }
        }
    } else if props.subscription.title.as_deref().is_some_and(|t| !t.trim().is_empty())
        || props.subscription.feed_url.as_deref().is_some_and(|u| !u.trim().is_empty())
    {
        // Unlisted/offline RSS subscription with cached metadata (e.g. from OPML,
        // Add Feed, or native SQLite show_cache): display gracefully instead of
        // mislabeling as "Invalid subscription".
        let subtitle = props
            .subscription
            .feed_url
            .clone()
            .unwrap_or_else(|| "RSS Feed".to_string());
        rsx! {
            div { class: "flex items-center gap-3 p-2 rounded-lg border border-border/50 bg-card/50",
                img {
                    src: "{image}",
                    alt: "{title}",
                    class: "w-12 h-12 rounded object-cover shrink-0",
                    referrerpolicy: "no-referrer",
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium truncate", "{title}" }
                    div { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
                }
            }
        }
    } else {
        let has_guid = props.subscription.podcast_guid.is_some();
        let has_signer = nostr_client::has_signer();
        let needs_auth = has_guid && !has_signer;
        let message = if needs_auth {
            "Sign in to load podcast"
        } else if has_guid && is_loading {
            "Loading podcast..."
        } else if has_guid {
            "Podcast metadata unavailable"
        } else {
            "Invalid subscription"
        };
        let guid_hint = props.subscription.podcast_guid.as_deref().unwrap_or("");
        rsx! {
            div { class: "flex items-center gap-3 p-2 rounded-lg opacity-70",
                div { class: "w-12 h-12 rounded bg-muted flex items-center justify-center text-muted-foreground shrink-0",
                    if needs_auth {
                        icons::LockIcon { class: "w-5 h-5".to_string() }
                    } else if has_guid && is_loading {
                        icons::ClockIcon { class: "w-5 h-5 animate-pulse".to_string() }
                    } else {
                        icons::PodcastIcon { class: "w-5 h-5" }
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium truncate", "{message}" }
                    if !guid_hint.is_empty() && !needs_auth && !is_loading {
                        div { class: "text-xs text-muted-foreground truncate", "{guid_hint}" }
                    }
                }
            }
        }
    }
}
/// Search results component
#[derive(Props, Clone, PartialEq)]
struct PodcastSearchResultsProps {
    query: String,
    platform: String,
}
#[component]
fn PodcastSearchResults(props: PodcastSearchResultsProps) -> Element {
    let query_display = props.query.clone();
    let platform_display = props.platform.clone();
    let mut query_signal = use_signal(|| props.query.clone());
    let mut platform_signal = use_signal(|| props.platform.clone());
    if *query_signal.read() != props.query {
        query_signal.set(props.query.clone());
    }
    if *platform_signal.read() != props.platform {
        platform_signal.set(props.platform.clone());
    }
    let api_search = use_resource(move || {
        let q = query_signal.read().clone();
        let plat = platform_signal.read().clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = nostr_client::has_signer();
        async move {
            let should_search_api = plat == "all" || plat == "rss";
            if !should_search_api {
                return Ok::<_, String>(Vec::new());
            }
            if !client_initialized || !has_signer {
                return Err("__waiting_auth__".to_string());
            }
            match podcast_index::search_podcasts(&q, Some(20)).await {
                Ok(feeds) => {
                    log::info!("API search for '{}' returned {} results", q, feeds.len());
                    Ok(feeds)
                }
                Err(e) => {
                    log::warn!("API search failed: {}", e);
                    Err(e)
                }
            }
        }
    });
    let nostr_search = use_resource(move || {
        let q = query_signal.read().clone();
        let plat = platform_signal.read().clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        async move {
            let should_search_nostr = plat == "all" || plat == "nostr";
            if !should_search_nostr {
                return Ok::<_, String>(Vec::new());
            }
            if !client_initialized {
                return Err("__waiting_client__".to_string());
            }
            match search_nostr_podcasts(&q).await {
                Ok(shows) => {
                    log::info!("Nostr search returned {} results", shows.len());
                    Ok(shows)
                }
                Err(e) => {
                    log::warn!("Nostr search failed: {}", e);
                    Err(e)
                }
            }
        }
    });
    let api_result = api_search.read();
    let api_feeds = api_result.as_ref().and_then(|r| r.as_ref().ok());
    let api_waiting = api_result
        .as_ref()
        .is_some_and(|r| r.as_ref().err().is_some_and(|e| e.starts_with("__waiting")));
    let api_loading = api_result.is_none() || api_waiting;
    let nostr_result = nostr_search.read();
    let nostr_shows = nostr_result.as_ref().and_then(|r| r.as_ref().ok());
    let nostr_waiting = nostr_result
        .as_ref()
        .is_some_and(|r| r.as_ref().err().is_some_and(|e| e.starts_with("__waiting")));
    let nostr_loading = nostr_result.is_none() || nostr_waiting;
    let api_count = api_feeds.map(|r| r.len()).unwrap_or(0);
    let nostr_count = nostr_shows.map(|r| r.len()).unwrap_or(0);
    let total_count = api_count + nostr_count;
    let has_any_data = api_feeds.is_some() || nostr_shows.is_some();
    let is_initial_loading = (api_loading || nostr_loading) && !has_any_data;
    let nostr_still_loading = !*nostr_client::CLIENT_INITIALIZED.read() || nostr_loading;
    rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center justify-between",
                h3 { class: "font-semibold", "Search Results" }
                if has_any_data {
                    span { class: "text-sm text-muted-foreground",
                        "{total_count} result(s)"
                        if nostr_still_loading && platform_display != "rss" {
                            " (searching Nostr...)"
                        }
                    }
                }
            }
            if is_initial_loading {
                div { class: "space-y-2",
                    for i in 0..5 {
                        SearchResultRowSkeleton { key: "{i}" }
                    }
                }
                if api_waiting && (platform_display == "all" || platform_display == "rss") {
                    div { class: "text-center py-4 text-sm text-muted-foreground",
                        "Sign in to search RSS/Podcast Index (requires NIP-98 auth)"
                    }
                }
            } else if total_count == 0 && has_any_data {
                div { class: "text-center py-8 text-muted-foreground",
                    "No podcasts found for \"{query_display}\""
                }
            } else {
                div { class: "divide-y divide-border",
                    if let Some(feeds) = api_feeds {
                        for feed in feeds.iter() {
                            SearchResultRow {
                                key: "rss-{feed.id}",
                                title: feed.title.clone(),
                                author: feed.author.clone(),
                                image: feed.get_image().map(|s| s.to_string()),
                                has_v4v: feed.has_v4v(),
                                source: SearchResultSource::Rss,
                                route: crate::route_paths::podcast_rss_feed_detail(&(feed.id.to_string())),
                            }
                        }
                    }
                    if let Some(shows) = nostr_shows {
                        for show in shows.iter() {
                            SearchResultRow {
                                key: "nostr-{show.id}",
                                title: show.title.clone(),
                                author: show.author.clone(),
                                image: show.image.clone(),
                                has_v4v: show.value.is_some(),
                                source: SearchResultSource::Nostr,
                                route: get_show_route(show),
                            }
                        }
                    }
                }
                if nostr_still_loading && platform_display != "rss" {
                    div { class: "text-xs text-muted-foreground text-center py-2", "Searching Nostr..." }
                }
            }
        }
    }
}
/// Source type for search results
#[derive(Clone, Copy, PartialEq)]
enum SearchResultSource {
    Rss,
    Nostr,
}
/// Helper to get route from a PodcastShow
pub(crate) fn get_show_route(show: &PodcastShow) -> crate::route_paths::RoutePath {
    match &show.source {
        crate::utils::podcast::PodcastSource::Nostr { coordinate, .. } => {
            crate::route_paths::podcast_nostr_detail(&(coordinate.clone()))
        }
        crate::utils::podcast::PodcastSource::Rss { podcast_id, .. } => {
            if let Some(id) = podcast_id {
                crate::route_paths::podcast_rss_feed_detail(&(id.to_string()))
            } else {
                crate::route_paths::podcast_home()
            }
        }
    }
}
/// Unified search result row
#[derive(Props, Clone, PartialEq)]
struct SearchResultRowProps {
    title: String,
    author: Option<String>,
    image: Option<String>,
    has_v4v: bool,
    source: SearchResultSource,
    route: crate::route_paths::RoutePath,
}
#[component]
fn SearchResultRow(props: SearchResultRowProps) -> Element {
    let image = props.image.clone().unwrap_or_else(|| {
        nostrblue_protocol::identicon::shapes_data_url(&props.title)
    });
    rsx! {
        Link {
            to: props.route.clone(),
            class: "flex items-center gap-3 p-3 hover:bg-muted/50 transition",
            img {
                src: "{image}",
                alt: "{props.title}",
                class: "w-12 h-12 rounded object-cover shrink-0",
                referrerpolicy: "no-referrer",
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-medium truncate", "{props.title}" }
                if let Some(ref author) = props.author {
                    div { class: "text-sm text-muted-foreground truncate", "{author}" }
                }
            }
            div { class: "flex items-center gap-2 shrink-0",
                if props.has_v4v {
                    span { class: "px-1.5 py-0.5 text-[10px] font-semibold bg-amber-500/20 text-amber-500 rounded",
                        "V4V"
                    }
                }
                match props.source {
                    SearchResultSource::Rss => rsx! {
                        span { class: "px-1.5 py-0.5 text-[10px] font-semibold bg-green-500/20 text-green-500 rounded",
                            "RSS"
                        }
                    },
                    SearchResultSource::Nostr => rsx! {
                        span { class: "px-1.5 py-0.5 text-[10px] font-semibold bg-purple-500/20 text-purple-500 rounded",
                            "Nostr"
                        }
                    },
                }
            }
        }
    }
}
#[component]
fn SearchResultRowSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-3 animate-pulse",
            div { class: "w-12 h-12 rounded bg-muted shrink-0" }
            div { class: "flex-1 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}
/// Fetch Nostr podcast shows (NIP-F4 10154 + legacy 30078 metadata), TTL-cached for 5 minutes.
/// Falls back to inferring shows from episode events if no metadata is found.
///
/// The two kinds travel as two filters in one REQ: kind 30078 is overloaded
/// NIP-78 app-data, so it is constrained to `d=podcast-metadata` server-side
/// while kind 10154 stays unconstrained — merging them into one filter would
/// either waste the limit on unrelated app-data events or match nothing.
pub(crate) async fn fetch_nostr_podcast_shows() -> std::result::Result<Vec<PodcastShow>, String> {
    {
        let cache = NOSTR_SHOWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ref cached)) = *cache
            && at.elapsed() < NOSTR_SHOWS_CACHE_TTL
        {
            return Ok(cached.clone());
        }
    }
    let meta_filter = Filter::new()
        .kind(Kind::from(podcast::KIND_F4_PODCAST_META))
        .limit(100);
    let app_data_filter = Filter::new()
        .kind(Kind::from(podcast::KIND_APP_DATA))
        .custom_tag(
            SingleLetterTag::from_char('d').expect("valid single-letter tag"),
            "podcast-metadata",
        )
        .limit(100);
    log::info!("Fetching podcast metadata events (NIP-F4 10154 + legacy 30078)...");
    let events = nostr_client::fetch(
        vec![meta_filter, app_data_filter],
        nostr_client::FetchProfile::Slow,
    )
    .await
    .map_err(|e| e.to_string())?;
    log::info!("Received {} podcast metadata events", events.len());
    let mut shows = Vec::new();
    for event in events.iter() {
        if podcast::is_any_podcast_metadata(event) {
            log::debug!("Found podcast metadata: {:?}", event.id);
            match podcast::parse_any_podcast_metadata(event) {
                Ok(metadata) => {
                    log::info!("Parsed podcast: {}", metadata.title);
                    shows.push(PodcastShow::from_nostr_metadata(&metadata));
                }
                Err(e) => {
                    log::warn!("Failed to parse podcast metadata: {}", e);
                }
            }
        }
    }
    log::info!("Found {} podcast shows from metadata", shows.len());
    if shows.is_empty() {
        log::info!("No metadata found, trying to infer shows from episodes...");
        shows = infer_shows_from_episodes().await?;
    }
    shows.sort_compact_by(|a, b| b.id.cmp(&a.id));
    if !shows.is_empty() {
        let mut cache = NOSTR_SHOWS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *cache = Some((Instant::now(), shows.clone()));
    }
    Ok(shows)
}
/// Infer podcast shows from episode events when no metadata is available.
/// Groups episodes by pubkey and creates synthetic show entries. Supports both
/// legacy (kind 30054) and NIP-F4 (kind 54) episodes.
async fn infer_shows_from_episodes() -> std::result::Result<Vec<PodcastShow>, String> {
    use std::collections::HashMap;
    let filter = Filter::new()
        .kinds([
            Kind::from(podcast::KIND_F4_EPISODE),
            Kind::from(podcast::KIND_PODCAST_EPISODE),
        ])
        .limit(100);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    log::info!("Inferring shows from {} episode events", events.len());
    // Per-pubkey: (title, created_at, image, is_f4)
    let mut shows_by_pubkey: HashMap<String, (String, u64, Option<String>, bool)> = HashMap::new();
    for event in events.iter() {
        if let Ok(episode) = podcast::parse_any_episode(event) {
            let pubkey = episode.pubkey.clone();
            let is_f4 = episode.source_kind == podcast::KIND_F4_EPISODE;
            let entry = shows_by_pubkey
                .entry(pubkey.clone())
                .or_insert_with(|| {
                    (episode.title.clone(), episode.created_at, episode.image.clone(), is_f4)
                });
            if episode.created_at > entry.1 {
                entry.0 = episode.title.clone();
                entry.1 = episode.created_at;
                if episode.image.is_some() {
                    entry.2 = episode.image.clone();
                }
                entry.3 = is_f4;
            }
        }
    }
    log::info!("Found {} unique podcast publishers", shows_by_pubkey.len());
    let shows: Vec<PodcastShow> = shows_by_pubkey
        .into_iter()
        .filter_map(|(pubkey, (_title, _created_at, image, is_f4))| {
            use nostr::prelude::*;
            let pk = PublicKey::from_hex(&pubkey).ok()?;
            // Show coordinate: NIP-F4 (10154, no d-tag) or legacy (30078, d="podcast-metadata").
            let coord = if is_f4 {
                Coordinate::new(Kind::from(podcast::KIND_F4_PODCAST_META), pk)
            } else {
                Coordinate::new(Kind::from(30078), pk).identifier("podcast-metadata")
            };
            let nip19_coord = Nip19Coordinate::new(coord, vec![]);
            let naddr = nip19_coord.to_bech32().ok()?;
            Some(PodcastShow {
                id: format!("inferred:{}", pubkey),
                title: format!("Podcast by {}", truncate_pubkey(&pubkey)),
                description: Some(
                    "Podcast discovered from episodes. Metadata not yet published.".to_string(),
                ),
                author: Some(pubkey.clone()),
                image,
                categories: vec![],
                value: None,
                explicit: false,
                source: crate::utils::podcast::PodcastSource::Nostr {
                    pubkey: pubkey.clone(),
                    d_tag: if is_f4 {
                        String::new()
                    } else {
                        "podcast-metadata".to_string()
                    },
                    coordinate: naddr,
                },
                episode_count: None,
            })
        })
        .collect();
    Ok(shows)
}
/// Fetch recent Nostr podcast episodes (NIP-F4 54 + legacy 30054)
async fn fetch_recent_nostr_episodes() -> std::result::Result<Vec<DisplayEpisode>, String> {
    let filter = Filter::new()
        .kinds([
            Kind::from(podcast::KIND_F4_EPISODE),
            Kind::from(podcast::KIND_PODCAST_EPISODE),
        ])
        .limit(50);
    log::info!("Fetching podcast episodes (NIP-F4 54 + legacy 30054)...");
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    log::info!("Received {} podcast episode events", events.len());
    let mut episodes = Vec::new();
    let mut parse_errors = 0;
    for event in events.iter() {
        match podcast::parse_any_episode(event) {
            Ok(episode) => {
                log::debug!("Parsed episode: {}", episode.title);
                let display = DisplayEpisode::from_nostr_episode(&episode, "Nostr Podcast", None);
                episodes.push(display);
            }
            Err(e) => {
                parse_errors += 1;
                log::debug!("Failed to parse episode event {}: {}", event.id, e);
            }
        }
    }
    if parse_errors > 0 {
        log::info!(
            "Parsed {} episodes, {} parse failures",
            episodes.len(),
            parse_errors
        );
    } else {
        log::info!("Parsed {} episodes", episodes.len());
    }
    episodes.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(episodes)
}
/// Search Nostr podcasts by query using NIP-50 relay-side search
async fn search_nostr_podcasts(query: &str) -> std::result::Result<Vec<PodcastShow>, String> {
    let filter = Filter::new()
        .kinds([
            Kind::from(podcast::KIND_F4_PODCAST_META),
            Kind::from(podcast::KIND_APP_DATA),
        ])
        .search(query)
        .limit(50);
    log::info!("NIP-50 search for podcasts: '{}'", query);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    log::info!("NIP-50 search returned {} events", events.len());
    let mut shows = Vec::new();
    for event in events.iter() {
        if podcast::is_any_podcast_metadata(event) {
            match podcast::parse_any_podcast_metadata(event) {
                Ok(metadata) => {
                    shows.push(PodcastShow::from_nostr_metadata(&metadata));
                }
                Err(e) => {
                    log::warn!("Failed to parse podcast metadata: {}", e);
                }
            }
        }
    }
    if shows.is_empty() {
        log::info!("NIP-50 returned no results, falling back to client-side search");
        let all_shows = fetch_nostr_podcast_shows().await?;
        let query_lower = query.to_lowercase();
        shows = all_shows
            .into_iter()
            .filter(|show| {
                show.title.to_lowercase().contains(&query_lower)
                    || show
                        .author
                        .as_ref()
                        .map(|a| a.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
                    || show
                        .categories
                        .iter()
                        .any(|c| c.to_lowercase().contains(&query_lower))
            })
            .collect();
    }
    Ok(shows)
}

/// Build a relay `Filter` for a Nostr podcast subscription coordinate.
///
/// Accepts `Coordinate::parse` formats (3-segment `kind:pubkey:d`, `naddr1...`)
/// as well as 2-segment replaceable coordinates (`10154:<pubkey>`), and omits
/// `#d` for replaceable kinds (`10000..20000`, including NIP-F4 `kind:10154`)
/// because relays do not index d-tag-less replaceable events under `#d=[""]`.
fn parse_podcast_coordinate_filter(coord: &str) -> Option<Filter> {
    let trimmed = coord.trim();
    let parsed = nostr::nips::nip01::Coordinate::parse(trimmed).ok().or_else(|| {
        let mut parts = trimmed.splitn(3, ':');
        let kind_str = parts.next()?;
        let pubkey_str = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let kind = Kind::from(kind_str.parse::<u16>().ok()?);
        let pubkey = nostr::key::PublicKey::from_hex(pubkey_str).ok()?;
        Some(nostr::nips::nip01::Coordinate::new(kind, pubkey))
    })?;
    let filter = if parsed.kind.is_replaceable()
        || parsed.kind == Kind::from(podcast::KIND_F4_PODCAST_META)
    {
        Filter::new().kind(parsed.kind).author(parsed.public_key)
    } else {
        Filter::from(&parsed)
    };
    Some(filter.limit(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PK: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    #[test]
    fn f4_replaceable_coordinate_omits_d_tag_for_both_2_and_3_segments() {
        let d_tag = nostr::filter::SingleLetterTag::LOWERCASE_D;
        for coord in [format!("10154:{SAMPLE_PK}:"), format!("10154:{SAMPLE_PK}")] {
            let filter = parse_podcast_coordinate_filter(&coord).expect("valid F4 coord");
            assert_eq!(filter.kinds.as_ref().map(|k| k.len()), Some(1));
            assert!(
                !filter.generic_tags.contains_key(&d_tag),
                "replaceable F4 filter must omit #d tag for {coord}"
            );
        }
    }

    #[test]
    fn addressable_podcast_coordinate_keeps_d_tag() {
        let d_tag = nostr::filter::SingleLetterTag::LOWERCASE_D;
        let coord = format!("30054:{SAMPLE_PK}:my-show");
        let filter = parse_podcast_coordinate_filter(&coord).expect("valid addressable coord");
        let values = filter
            .generic_tags
            .get(&d_tag)
            .expect("addressable filter keeps #d");
        assert!(values.contains("my-show"));
    }
}
