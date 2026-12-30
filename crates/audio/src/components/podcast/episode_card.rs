//! Podcast Episode Card Component
//!
//! Displays a single podcast episode with play controls,
//! supporting both Nostr and RSS podcast episodes.
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
/// Default episode artwork fallback URL (local asset)
const DEFAULT_EPISODE_ARTWORK: &str = "/icons/icon-512.svg";

use crate::components::icons;
use crate::services::podcast_rss::format_duration;
pub use crate::stores::audio::podcast_episode::DisplayEpisode;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack};
use crate::stores::nostr_music::TrackSource;

impl DisplayEpisode {
    /// Get route to the podcast show page
    pub fn get_show_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::show_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_detail(&(naddr)));
                }
                None
            }
            TrackSource::RssPodcast { podcast_id, .. } => {
                podcast_id.map(|id| crate::route_paths::podcast_rss_feed_detail(&(id.to_string())))
            }
            _ => None,
        }
    }
    /// Get route to the episode detail page
    pub fn get_episode_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::episode_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_episode_detail(&(naddr)));
                }
                None
            }
            TrackSource::RssPodcast {
                podcast_id,
                episode_guid,
                ..
            } => podcast_id.map(|id| {
                crate::route_paths::podcast_rss_episode_detail(
                    &id.to_string(),
                    urlencoding::encode(episode_guid).as_ref(),
                )
            }),
            _ => None,
        }
    }
}
#[derive(Props, Clone, PartialEq)]
pub struct PodcastEpisodeCardProps {
    /// The episode to display
    pub episode: DisplayEpisode,
    /// Show podcast title
    #[props(default = true)]
    pub show_podcast_title: bool,
    /// Show description preview
    #[props(default = true)]
    pub show_description: bool,
    /// Optional playlist for continuous playback
    /// Uses Rc to avoid O(n²) cloning when used in episode lists
    #[props(default)]
    pub playlist: Option<std::rc::Rc<Vec<MusicTrack>>>,
}
/// Podcast episode card component
#[component]
pub fn PodcastEpisodeCard(props: PodcastEpisodeCardProps) -> Element {
    let episode = &props.episode;
    let is_playing = use_memo(use_reactive((&episode.id,), move |(episode_id_for_memo,)| {
        let store = music_player::MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == episode_id_for_memo && store.is_playing().cloned()
        } else {
            false
        }
    }));
    let playlist = props.playlist.clone();
    let handle_play = {
        let episode = episode.clone();
        let playlist = playlist.clone();
        move |_e: Event<MouseData>| {
            // Guard against clicks on interactive elements inside the card
            #[cfg(feature = "web")]
            {
                let on_a_control = _e
                    .data
                    .try_as_web_event()
                    .is_some_and(|event| {
                        crate::platform::dom::target_matches(
                            event.as_ref(),
                            crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                        )
                    });
                if on_a_control {
                    return;
                }
            }
            let track = episode.to_music_track();
            let playlist_vec = playlist.as_ref().map(|rc| (**rc).clone());
            music_player::play_or_toggle_track(track, playlist_vec, None);
        }
    };
    let duration_str = episode
        .duration
        .map(format_duration)
        .unwrap_or_else(|| "--:--".to_string());
    let image_url = episode
        .image
        .clone()
        .or(episode.podcast_image.clone())
        .unwrap_or_else(|| DEFAULT_EPISODE_ARTWORK.to_string());
    let episode_label = match (episode.season, episode.episode_number) {
        (Some(s), Some(e)) => Some(format!("S{}E{}", s, e)),
        (None, Some(e)) => Some(format!("Ep. {}", e)),
        _ => None,
    };
    let source_badge = match &episode.source {
        TrackSource::NostrPodcast { .. } => ("N", "bg-purple-500/20 text-purple-400"),
        TrackSource::RssPodcast { .. } => ("R", "bg-green-500/20 text-green-400"),
        _ => ("?", "bg-muted text-muted-foreground"),
    };
    let has_v4v = episode.value.is_some();
    rsx! {
        div {
            class: "flex items-start gap-3 p-3 hover:bg-muted/50 rounded-lg transition group cursor-pointer",
            onclick: handle_play,
            div { class: "relative shrink-0",
                img {
                    src: "{image_url}",
                    alt: "{episode.title}",
                    class: "w-16 h-16 rounded-lg object-cover",
                    loading: "lazy",
                    referrerpolicy: "no-referrer",
                }
                div { class: "absolute -top-1 -right-1 w-4 h-4 rounded-full flex items-center justify-center text-[9px] font-bold {source_badge.1}",
                    "{source_badge.0}"
                }
                if episode.is_live {
                    div { class: "absolute -top-1 -left-1 px-1.5 py-0.5 rounded flex items-center gap-1 bg-red-600 text-white text-[9px] font-bold uppercase",
                        span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                        "Live"
                    }
                }
                button {
                    class: "absolute inset-0 flex items-center justify-center bg-black/40 opacity-0 group-hover:opacity-100 pointer-coarse:opacity-100 transition rounded-lg",
                    onclick: {
                        let episode = episode.clone();
                        let playlist = playlist.clone();
                        move |e: Event<MouseData>| {
                            e.stop_propagation();
                            let track = episode.to_music_track();
                            let playlist_vec = playlist.as_ref().map(|rc| (**rc).clone());
                            music_player::play_or_toggle_track(track, playlist_vec, None);
                        }
                    },
                    if *is_playing.read() {
                        icons::PauseIcon { class: "w-5 h-5" }
                    } else {
                        icons::PlayIcon { class: "w-5 h-5" }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-2",
                    if let Some(ref label) = episode_label {
                        span { class: "text-xs text-muted-foreground font-medium", "{label}" }
                    }
                    if let Some(episode_route) = episode.get_episode_route() {
                        Link {
                            to: episode_route,
                            class: if *is_playing.read() { "font-medium text-sm truncate text-primary hover:underline" } else { "font-medium text-sm truncate hover:text-primary hover:underline" },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            "{episode.title}"
                        }
                    } else {
                        span { class: if *is_playing.read() { "font-medium text-sm truncate text-primary" } else { "font-medium text-sm truncate" },
                            "{episode.title}"
                        }
                    }
                }
                if props.show_podcast_title {
                    if let Some(show_route) = episode.get_show_route() {
                        Link {
                            to: show_route,
                            class: "text-xs text-muted-foreground truncate hover:text-primary hover:underline transition block",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            "{episode.podcast_title}"
                        }
                    } else {
                        div { class: "text-xs text-muted-foreground truncate",
                            "{episode.podcast_title}"
                        }
                    }
                }
                if props.show_description {
                    if let Some(ref desc) = episode.description {
                        div { class: "text-xs text-muted-foreground line-clamp-2 mt-1",
                            {strip_html(desc)}
                        }
                    }
                }
                div { class: "flex items-center gap-3 mt-1",
                    span { class: "text-xs text-muted-foreground", "{duration_str}" }
                    if let Some(ref date) = episode.pub_date {
                        span { class: "text-xs text-muted-foreground", "{format_date(date)}" }
                    }
                    div { class: "flex items-center gap-1",
                        if episode.chapters_url.is_some() {
                            span {
                                class: "text-[10px] px-1.5 py-0.5 bg-muted rounded text-muted-foreground",
                                title: "Has chapters",
                                "Ch"
                            }
                        }
                        if episode.has_transcript {
                            span {
                                class: "text-[10px] px-1.5 py-0.5 bg-muted rounded text-muted-foreground",
                                title: "Has transcript",
                                "Tx"
                            }
                        }
                        if has_v4v {
                            span {
                                class: "text-amber-500",
                                title: "Supports Value4Value",
                                icons::ZapIcon { class: "w-5 h-5" }
                            }
                        }
                    }
                }
            }
            div { class: "flex items-center gap-1 shrink-0 opacity-0 group-hover:opacity-100 pointer-coarse:opacity-100 transition",
                button {
                    class: "p-2 hover:bg-muted rounded-full transition",
                    title: if *is_playing.read() { "Pause" } else { "Play" },
                    onclick: {
                        let episode = episode.clone();
                        let playlist = playlist.clone();
                        move |e: Event<MouseData>| {
                            e.stop_propagation();
                            let track = episode.to_music_track();
                            let playlist_vec = playlist.as_ref().map(|rc| (**rc).clone());
                            music_player::play_or_toggle_track(track, playlist_vec, None);
                        }
                    },
                    if *is_playing.read() {
                        icons::PauseIcon { class: "w-5 h-5" }
                    } else {
                        icons::PlayIcon { class: "w-5 h-5" }
                    }
                }
                if !episode.is_live {
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-full transition text-muted-foreground hover:text-foreground",
                        title: "Play Next",
                        onclick: {
                            let ep = episode.clone();
                            move |e: Event<MouseData>| {
                                e.stop_propagation();
                                music_player::play_next(ep.to_music_track());
                            }
                        },
                        icons::ListIcon { class: "w-4 h-4" }
                    }
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-full transition text-muted-foreground hover:text-foreground",
                        title: "Add to Queue",
                        onclick: {
                            let ep = episode.clone();
                            move |e: Event<MouseData>| {
                                e.stop_propagation();
                                music_player::add_to_queue(ep.to_music_track());
                            }
                        },
                        icons::PlusIcon { class: "w-4 h-4" }
                    }
                    crate::components::downloads::DownloadButton {
                        track: episode.to_music_track(),
                    }
                }
            }
        }
    }
}
/// Skeleton loader for podcast episode card
#[component]
pub fn PodcastEpisodeCardSkeleton() -> Element {
    rsx! {
        div { class: "flex items-start gap-3 p-3 rounded-lg animate-pulse",
            div { class: "w-16 h-16 bg-muted rounded-lg shrink-0" }
            div { class: "flex-1 min-w-0 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "flex gap-2",
                    div { class: "h-3 bg-muted rounded w-12" }
                    div { class: "h-3 bg-muted rounded w-16" }
                }
            }
        }
    }
}
/// Strip HTML tags from text using ammonia for secure sanitization
fn strip_html(html: &str) -> String {
    use ammonia::Builder;
    use std::collections::HashSet;
    Builder::new()
        .tags(HashSet::new())
        .clean(html)
        .to_string()
        .trim()
        .to_string()
}
/// Format date string for display
fn format_date(date_str: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(date_str) {
        return dt.format("%b %d, %Y").to_string();
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
        return dt.format("%b %d, %Y").to_string();
    }
    date_str.to_string()
}
