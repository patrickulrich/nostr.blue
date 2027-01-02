//! Cross-platform download button for podcast episodes, music tracks, and scripture audio.
//!
//! Works on Native (Android + Linux desktop via SQLite WAL v2) and Web WASM
//! (manual direct-CORS OPFS downloads when supported by the browser).
//! Hidden on live radio streams and on browsers without OPFS support.

use crate::components::icons;
use crate::stores::audio::music_player::MusicTrack;
use crate::stores::downloads::model::DownloadStatus;
use crate::stores::downloads::store as downloads_store;
use dioxus::prelude::*;

#[component]
pub fn DownloadButton(track: MusicTrack, #[props(default)] class: String) -> Element {
    if track.is_live_stream || track.media_url.is_empty() {
        return rsx! {};
    }
    #[cfg(feature = "web")]
    {
        if !downloads_store::DOWNLOADS.read().web_opfs_supported {
            return rsx! {};
        }
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = (track, class);
        return rsx! {};
    }
    #[cfg(any(feature = "native", feature = "web"))]
    {
        let item = downloads_store::find_item_for_track(&track);
        let btn_class = format!("p-2 hover:bg-muted rounded-full transition {class}");
        match item.as_ref().map(|i| i.status) {
            None => rsx! {
                button {
                    r#type: "button",
                    class: "{btn_class}",
                    title: "Download for offline",
                    onclick: {
                        let track = track.clone();
                        move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::enqueue_manual(&track);
                        }
                    },
                    icons::DownloadIcon { class: "w-5 h-5".to_string() }
                }
            },
            Some(DownloadStatus::Queued) => {
                let id = item.as_ref().map(|i| i.id.clone()).unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        class: "{btn_class}",
                        title: "Queued — click to cancel",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                        },
                        span { class: "animate-pulse inline-flex",
                            icons::DownloadIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
            }
            Some(DownloadStatus::Downloading) => {
                let id = item.as_ref().map(|i| i.id.clone()).unwrap_or_else(|| track.id.clone());
                let progress = item
                    .as_ref()
                    .and_then(|i| i.progress())
                    .map(|p| format!("{}%", (p * 100.0) as u32))
                    .unwrap_or_else(|| "...".to_string());
                let title_text = if cfg!(feature = "native") {
                    "Downloading — click to pause"
                } else {
                    "Downloading — click to cancel"
                };
                rsx! {
                    button {
                        r#type: "button",
                        class: "{btn_class} text-xs font-medium tabular-nums min-w-10",
                        title: "{title_text}",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::pause_download(&id);
                        },
                        "{progress}"
                    }
                }
            }
            Some(DownloadStatus::Paused) => {
                let id = item.as_ref().map(|i| i.id.clone()).unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        class: "{btn_class}",
                        title: "Paused — click to resume",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::resume_download(&id);
                        },
                        icons::DownloadIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            Some(DownloadStatus::Completed) => {
                let id = item.as_ref().map(|i| i.id.clone()).unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        class: "{btn_class} text-primary",
                        title: "Downloaded — click to remove",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                        },
                        icons::CheckCircleIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
            Some(DownloadStatus::Failed) => {
                let id = item.as_ref().map(|i| i.id.clone()).unwrap_or_else(|| track.id.clone());
                let tooltip = item
                    .and_then(|i| i.error)
                    .map(|e| format!("Failed: {e} — click to retry"))
                    .unwrap_or_else(|| "Failed — click to retry".to_string());
                rsx! {
                    button {
                        r#type: "button",
                        class: "{btn_class} text-red-500",
                        title: "{tooltip}",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            downloads_store::retry_download(&id);
                        },
                        icons::RotateCwIcon { class: "w-5 h-5".to_string() }
                    }
                }
            }
        }
    }
}

/// Offline download action rendered inside a row overflow menu (`ActionMenuPanel`),
/// mirroring [`DownloadButton`]'s cross-platform state machine.
#[component]
pub fn DownloadMenuItem(track: MusicTrack, menu_open: Signal<bool>) -> Element {
    if track.is_live_stream || track.media_url.is_empty() {
        return rsx! {};
    }
    #[cfg(feature = "web")]
    {
        if !downloads_store::DOWNLOADS.read().web_opfs_supported {
            return rsx! {};
        }
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = (track, menu_open);
        return rsx! {};
    }
    #[cfg(any(feature = "native", feature = "web"))]
    {
        use nostrblue_ui::action_menu::MENU_ITEM_CLASS;

        let item = downloads_store::find_item_for_track(&track);
        match item.as_ref().map(|i| i.status) {
            None => rsx! {
                button {
                    r#type: "button",
                    role: "menuitem",
                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                    onclick: {
                        let track = track.clone();
                        move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::enqueue_manual(&track);
                            menu_open.set(false);
                        }
                    },
                    icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Download for offline" }
                }
            },
            Some(DownloadStatus::Queued) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0 animate-pulse".to_string() }
                        span { "Cancel queued download" }
                    }
                }
            }
            Some(DownloadStatus::Downloading) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                let progress = item
                    .as_ref()
                    .and_then(|i| i.progress())
                    .map(|p| format!("{}%", (p * 100.0) as u32))
                    .unwrap_or_else(|| "...".to_string());
                let action_label = if cfg!(feature = "native") {
                    format!("Pause download ({progress})")
                } else {
                    format!("Cancel download ({progress})")
                };
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer tabular-nums",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::pause_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{action_label}" }
                    }
                }
            }
            Some(DownloadStatus::Paused) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::resume_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Resume download" }
                    }
                }
            }
            Some(DownloadStatus::Completed) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} text-primary cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                            menu_open.set(false);
                        },
                        icons::CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Remove offline download" }
                    }
                }
            }
            Some(DownloadStatus::Failed) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} text-destructive cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::retry_download(&id);
                            menu_open.set(false);
                        },
                        icons::RotateCwIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Retry download" }
                    }
                }
            }
        }
    }
}
