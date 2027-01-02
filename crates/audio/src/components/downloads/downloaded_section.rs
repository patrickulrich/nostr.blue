//! Offline library lists: downloaded podcast episodes grouped by show,
//! downloaded music tracks, and downloaded scripture audio collections.
//! Works across both Native (SQLite WAL v2) and Web WASM (OPFS).

use crate::components::icons;
#[cfg(feature = "podcasts")]
use crate::components::{ActionMenuPanel, ActionMenuTrigger};
#[cfg(feature = "podcasts")]
use crate::components::downloads::DownloadMenuItem;
use crate::stores::audio::music_player;
#[cfg(feature = "podcasts")]
use crate::stores::audio::music_player::{MusicPlayerStateStoreExt, MusicTrack};
#[cfg(any(feature = "podcasts", feature = "scripture"))]
use crate::stores::downloads::model::MediaKind;
use crate::stores::downloads::store as downloads_store;
use dioxus::prelude::*;
#[cfg(feature = "podcasts")]
use nostrblue_ui::action_menu::MENU_ITEM_CLASS;
#[cfg(feature = "podcasts")]
use nostrblue_ui::{ToastOptions, Toasts};

fn downloads_available() -> bool {
    #[cfg(feature = "native")]
    {
        true
    }
    #[cfg(feature = "web")]
    {
        downloads_store::DOWNLOADS.read().web_opfs_supported
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        false
    }
}

/// Chip toggle for the "Downloaded" library filter.
#[component]
pub fn DownloadedFilterChip(
    active: bool,
    ontoggle: EventHandler<()>,
    #[props(default)] label: String,
) -> Element {
    if !downloads_available() {
        return rsx! {};
    }
    let class = if active {
        "px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground transition"
    } else {
        "px-3 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:bg-accent transition"
    };
    rsx! {
        button {
            r#type: "button",
            class: "{class}",
            onclick: move |_| ontoggle.call(()),
            span { class: "inline-flex items-center gap-1.5",
                icons::DownloadIcon { class: "w-4 h-4 inline-flex" }
                if label.is_empty() { "Downloaded" } else { "{label}" }
            }
        }
    }
}

/// Downloaded podcast episodes grouped by show, with expandable track lists.
#[cfg(feature = "podcasts")]
#[component]
pub fn DownloadedShowsList() -> Element {
    let mut expanded = use_signal(String::new);
    if !downloads_available() {
        return rsx! {};
    }
    let shows = downloads_store::downloaded_collections(MediaKind::Podcast);
    rsx! {
        if shows.is_empty() {
            div { class: "text-center py-12 space-y-3",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::DownloadIcon { class: "w-6 h-6" }
                }
                h3 { class: "text-lg font-semibold", "No downloaded episodes" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Open the menu on any episode to save it for offline listening."
                }
            }
        } else {
            div { class: "space-y-2",
                for show in &shows {
                    {
                        let is_expanded = *expanded.read() == show.collection_key;
                        let header_round = if is_expanded {
                            "rounded-t-lg"
                        } else {
                            "rounded-lg"
                        };
                        let track_count = show.tracks.len();
                        rsx! {
                            div {
                                key: "{show.collection_key}",
                                class: "bg-card border border-border rounded-lg",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-3 p-3 hover:bg-accent/50 transition text-left {header_round}",
                                    onclick: {
                                        let key = show.collection_key.clone();
                                        move |_| {
                                            let current = expanded.peek().clone();
                                            expanded.set(if current == key {
                                                String::new()
                                            } else {
                                                key.clone()
                                            });
                                        }
                                    },
                                    if let Some(ref image) = show.image {
                                        img {
                                            src: "{image}",
                                            alt: "",
                                            class: "w-10 h-10 rounded object-cover shrink-0",
                                            loading: "lazy",
                                            referrerpolicy: "no-referrer",
                                        }
                                    }
                                    div { class: "flex-1 min-w-0",
                                        div { class: "font-medium text-sm truncate", "{show.title}" }
                                        div { class: "text-xs text-muted-foreground",
                                            "{show.downloaded_count} downloaded · {format_bytes(show.bytes)}"
                                        }
                                    }
                                    span {
                                        class: "text-muted-foreground shrink-0 transition",
                                        if is_expanded {
                                            icons::ChevronUpIcon { class: "w-4 h-4" }
                                        } else {
                                            icons::ChevronDownIcon { class: "w-4 h-4" }
                                        }
                                    }
                                }
                                if is_expanded {
                                    div { class: "divide-y divide-border border-t border-border",
                                        for (idx, track) in show.tracks.iter().enumerate() {
                                            DownloadedPodcastEpisodeRow {
                                                key: "{track.id}",
                                                track: track.clone(),
                                                playlist: show.tracks.clone(),
                                                is_last: idx + 1 == track_count,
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
}

/// Single offline podcast episode row inside [`DownloadedShowsList`], using
/// the shared `ActionMenuTrigger` + `ActionMenuPanel` overflow pattern.
#[cfg(feature = "podcasts")]
#[component]
fn DownloadedPodcastEpisodeRow(
    track: MusicTrack,
    playlist: Vec<MusicTrack>,
    is_last: bool,
) -> Element {
    let mut menu_open = use_signal(|| false);
    let is_playing = use_memo(use_reactive((&track.id,), move |(track_id,)| {
        let store = music_player::MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == track_id && store.is_playing().cloned()
        } else {
            false
        }
    }));
    let play_track = {
        let track = track.clone();
        let playlist = playlist.clone();
        use_callback(move |(): ()| {
            music_player::play_or_toggle_track(track.clone(), Some(playlist.clone()), None);
        })
    };
    let download_item = downloads_store::find_item_for_track(&track);
    let is_played = download_item.as_ref().is_some_and(|i| i.play_completed);
    let episode_route = track.get_episode_route();
    let row_round = if is_last { "rounded-b-lg" } else { "" };

    rsx! {
        div {
            class: "flex items-center gap-2 p-2.5 hover:bg-accent/50 transition {row_round}",
            button {
                r#type: "button",
                class: "flex-1 min-w-0 text-left",
                onclick: move |_| play_track.call(()),
                span {
                    class: if *is_playing.read() {
                        "text-sm truncate block text-primary font-medium"
                    } else {
                        "text-sm truncate block"
                    },
                    "{track.title}"
                }
                span { class: "flex items-center gap-2 text-xs text-muted-foreground mt-0.5",
                    span { "{episode_duration_label(&track)}" }
                    span {
                        class: "inline-flex items-center text-primary",
                        title: "Downloaded for offline listening",
                        icons::CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                    if is_played {
                        span {
                            class: "inline-flex items-center gap-0.5 text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                            title: "Episode played",
                            icons::CheckIcon { class: "w-3 h-3 text-primary".to_string() }
                            "Played"
                        }
                    }
                }
            }
            div { class: "relative shrink-0",
                ActionMenuTrigger {
                    label: format!("Actions for {}", track.title),
                    is_open: menu_open,
                    class: Some("p-1.5 sm:p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground cursor-pointer".to_string()),
                    icon_class: "w-4 h-4 sm:w-5 sm:h-5".to_string(),
                }
                if *menu_open.read() {
                    ActionMenuPanel {
                        label: format!("Actions for {}", track.title),
                        is_open: menu_open,
                        class: Some("absolute end-0 top-full mt-1.5 w-52 bg-background border border-border rounded-lg shadow-lg z-50 py-1 text-xs font-medium text-foreground max-h-[70vh] overflow-y-auto".to_string()),
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: "{MENU_ITEM_CLASS} cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                menu_open.set(false);
                                play_track.call(());
                            },
                            if *is_playing.read() {
                                icons::PauseIcon { class: "w-4 h-4 shrink-0" }
                                span { "Pause" }
                            } else {
                                icons::PlayIcon { class: "w-4 h-4 shrink-0" }
                                span { "Play" }
                            }
                        }
                        if !track.is_live_stream {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: {
                                    let t = track.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        music_player::play_next(t.clone());
                                        menu_open.set(false);
                                    }
                                },
                                icons::ListIcon { class: "w-4 h-4 shrink-0" }
                                span { "Play Next" }
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: {
                                    let t = track.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        music_player::add_to_queue(t.clone());
                                        menu_open.set(false);
                                    }
                                },
                                icons::PlusIcon { class: "w-4 h-4 shrink-0" }
                                span { "Add to Queue" }
                            }
                        }
                        if let Some(route) = episode_route.clone() {
                            Link {
                                to: route,
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    menu_open.set(false);
                                },
                                icons::PodcastIcon { class: "w-4 h-4 shrink-0" }
                                span { "View Episode" }
                            }
                        }
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: "{MENU_ITEM_CLASS} cursor-pointer",
                            onclick: {
                                let share_url = track.share_url();
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    menu_open.set(false);
                                    let url = share_url.clone();
                                    let toast = try_consume_context::<Toasts>();
                                    spawn(async move {
                                        match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                            Ok(()) => {
                                                if let Some(t) = toast {
                                                    t.success(
                                                        "Episode link copied".to_string(),
                                                        ToastOptions::new()
                                                            .duration(std::time::Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                            Err(_) => {
                                                if let Some(t) = toast {
                                                    t.error(
                                                        "Could not copy link".to_string(),
                                                        ToastOptions::new()
                                                            .duration(std::time::Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                        }
                                    });
                                }
                            },
                            icons::ShareIcon { class: "w-4 h-4 shrink-0" }
                            span { "Share Episode" }
                        }
                        if !track.is_live_stream {
                            DownloadMenuItem {
                                track: track.clone(),
                                menu_open,
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Downloaded music tracks list.
#[component]
pub fn DownloadedMusicList() -> Element {
    if !downloads_available() {
        return rsx! {};
    }
    let tracks = downloads_store::downloaded_music_tracks();
    rsx! {
        if tracks.is_empty() {
            div { class: "text-center py-12 space-y-3",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::MusicIcon { class: "w-6 h-6" }
                }
                h3 { class: "text-lg font-semibold", "No downloaded tracks" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Tap the download icon on any track to save it for offline listening."
                }
            }
        } else {
            div { class: "space-y-2",
                for track in &tracks {
                    {
                        let track = track.clone();
                        let playlist = tracks.clone();
                        rsx! {
                            div {
                                key: "{track.id}",
                                class: "flex items-center gap-3 p-2.5 bg-card border border-border rounded-lg hover:bg-accent/50 transition",
                                button {
                                    r#type: "button",
                                    class: "flex-1 min-w-0 text-left flex items-center gap-3",
                                    onclick: {
                                        let track = track.clone();
                                        let playlist = playlist.clone();
                                        move |_| {
                                            music_player::play_or_toggle_track(
                                                track.clone(),
                                                Some(playlist.clone()),
                                                None,
                                            );
                                        }
                                    },
                                    if let Some(ref art) = track.album_art_url {
                                        img {
                                            src: "{art}",
                                            alt: "",
                                            class: "w-10 h-10 rounded object-cover shrink-0",
                                            loading: "lazy",
                                            referrerpolicy: "no-referrer",
                                        }
                                    }
                                    div { class: "min-w-0",
                                        span { class: "text-sm font-medium truncate block", "{track.title}" }
                                        span { class: "text-xs text-muted-foreground truncate block", "{track.artist}" }
                                    }
                                }
                                crate::components::downloads::DownloadButton {
                                    track: track.clone(),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "podcasts")]
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

#[cfg(feature = "podcasts")]
fn episode_duration_label(track: &crate::stores::audio::music_player::MusicTrack) -> String {
    track
        .duration
        .map(|d| format!("{} min", d / 60))
        .unwrap_or_else(|| "Episode".to_string())
}
