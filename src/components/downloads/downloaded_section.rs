//! Offline library lists: downloaded podcast episodes grouped by show,
//! downloaded music tracks, and downloaded scripture audio collections.
//! Works across both Native (SQLite WAL v2) and Web WASM (OPFS).

use crate::components::icons;
use crate::stores::audio::music_player;
#[cfg(any(feature = "podcasts", feature = "scripture"))]
use crate::stores::downloads::model::MediaKind;
use crate::stores::downloads::store as downloads_store;
use dioxus::prelude::*;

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
    if !downloads_available() {
        return rsx! {};
    }
    let shows = downloads_store::downloaded_collections(MediaKind::Podcast);
    let mut expanded = use_signal(String::new);
    rsx! {
        if shows.is_empty() {
            div { class: "text-center py-12 space-y-3",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::DownloadIcon { class: "w-6 h-6" }
                }
                h3 { class: "text-lg font-semibold", "No downloaded episodes" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Tap the download icon on any episode to save it for offline listening."
                }
            }
        } else {
            div { class: "space-y-2",
                for show in &shows {
                    div {
                        key: "{show.collection_key}",
                        class: "bg-card border border-border rounded-lg overflow-hidden",
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 p-3 hover:bg-accent/50 transition text-left",
                            onclick: {
                                let key = show.collection_key.clone();
                                move |_| {
                                    let current = expanded.read().clone();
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
                                if *expanded.read() == show.collection_key {
                                    icons::ChevronUpIcon { class: "w-4 h-4" }
                                } else {
                                    icons::ChevronDownIcon { class: "w-4 h-4" }
                                }
                            }
                        }
                        if *expanded.read() == show.collection_key {
                            div { class: "divide-y divide-border border-t border-border",
                                for track in &show.tracks {
                                    {
                                        let track = track.clone();
                                        let playlist = show.tracks.clone();
                                        rsx! {
                                            div {
                                                key: "{track.id}",
                                                class: "flex items-center gap-2 p-2.5 hover:bg-accent/50 transition",
                                                button {
                                                    r#type: "button",
                                                    class: "flex-1 min-w-0 text-left",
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
                                                    span { class: "text-sm truncate block", "{track.title}" }
                                                    span { class: "text-xs text-muted-foreground block",
                                                        "{episode_duration_label(&track)}"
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

/// Downloaded scripture audio grouped by book or surah.
#[cfg(feature = "scripture")]
#[allow(dead_code)]
#[component]
pub fn DownloadedScriptureList() -> Element {
    if !downloads_available() {
        return rsx! {};
    }
    let collections = downloads_store::downloaded_collections(MediaKind::Scripture);
    let mut expanded = use_signal(String::new);
    rsx! {
        if collections.is_empty() {
            div { class: "text-center py-12 space-y-3",
                div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center mx-auto text-muted-foreground",
                    icons::BookOpenIcon { class: "w-6 h-6" }
                }
                h3 { class: "text-lg font-semibold", "No downloaded scripture audio" }
                p { class: "text-muted-foreground text-sm max-w-sm mx-auto",
                    "Save Bible chapters or Quran surahs for offline listening."
                }
            }
        } else {
            div { class: "space-y-2",
                for col in &collections {
                    div {
                        key: "{col.collection_key}",
                        class: "bg-card border border-border rounded-lg overflow-hidden",
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 p-3 hover:bg-accent/50 transition text-left",
                            onclick: {
                                let key = col.collection_key.clone();
                                move |_| {
                                    let current = expanded.read().clone();
                                    expanded.set(if current == key {
                                        String::new()
                                    } else {
                                        key.clone()
                                    });
                                }
                            },
                            div { class: "flex-1 min-w-0",
                                div { class: "font-medium text-sm truncate", "{col.title}" }
                                div { class: "text-xs text-muted-foreground",
                                    "{col.downloaded_count} downloaded · {format_bytes(col.bytes)}"
                                }
                            }
                            span {
                                class: "text-muted-foreground shrink-0 transition",
                                if *expanded.read() == col.collection_key {
                                    icons::ChevronUpIcon { class: "w-4 h-4" }
                                } else {
                                    icons::ChevronDownIcon { class: "w-4 h-4" }
                                }
                            }
                        }
                        if *expanded.read() == col.collection_key {
                            div { class: "divide-y divide-border border-t border-border",
                                for track in &col.tracks {
                                    {
                                        let track = track.clone();
                                        let playlist = col.tracks.clone();
                                        rsx! {
                                            div {
                                                key: "{track.id}",
                                                class: "flex items-center gap-2 p-2.5 hover:bg-accent/50 transition",
                                                button {
                                                    r#type: "button",
                                                    class: "flex-1 min-w-0 text-left",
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
                                                    span { class: "text-sm truncate block", "{track.title}" }
                                                    span { class: "text-xs text-muted-foreground block", "{track.artist}" }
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
            }
        }
    }
}

#[cfg(any(feature = "podcasts", feature = "scripture"))]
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
