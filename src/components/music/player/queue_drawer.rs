//! Reusable Up Next Queue list & bottom sheet (used by both `PlayerBar` and
//! `PlayerExpanded`'s lower tabbed drawer).

use crate::components::icons;
use crate::components::music::FALLBACK_ART_URL;
use crate::components::sheet::{Sheet, SheetContent, SheetSide};
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, MUSIC_PLAYER,
};
use dioxus::prelude::*;

/// Inline queue body rendered inside `QueueSheet` or `PlayerExpanded`.
#[component]
pub fn QueueListBody() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let playlist = store.playlist().cloned();
    let current_index = *store.current_index().read();

    let upcoming_count = playlist.len().saturating_sub(current_index + 1);

    rsx! {
        div { class: "space-y-3",
            if playlist.is_empty() {
                p { class: "text-sm text-muted-foreground text-center py-6",
                    "Your queue is empty."
                }
            } else {
                div { class: "flex items-center justify-between",
                    span { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                        "Up Next ({upcoming_count})"
                    }
                    if upcoming_count > 0 {
                        button {
                            r#type: "button",
                            class: "text-xs text-muted-foreground hover:text-destructive transition",
                            onclick: move |_| music_player::clear_upcoming_queue(),
                            "Clear upcoming"
                        }
                    }
                }
                div { class: "space-y-1.5",
                    for (idx, item) in playlist.iter().enumerate() {
                        {
                            let is_current = idx == current_index;
                            let art = item
                                .album_art_url
                                .clone()
                                .filter(|u| !u.is_empty())
                                .unwrap_or_else(|| FALLBACK_ART_URL.to_string());
                            let total_len = playlist.len();
                            rsx! {
                                div {
                                    key: "q-{idx}-{item.id}",
                                    class: if is_current {
                                        "flex items-center gap-2.5 p-2 rounded-xl bg-primary/10 border border-primary/25"
                                    } else {
                                        "flex items-center gap-2.5 p-2 rounded-xl hover:bg-muted/60 transition"
                                    },
                                    button {
                                        r#type: "button",
                                        class: "flex items-center gap-2.5 flex-1 min-w-0 text-left",
                                        onclick: move |_| {
                                            if !is_current {
                                                music_player::play_queue_index(idx);
                                            }
                                        },
                                        img {
                                            src: "{art}",
                                            alt: "{item.title}",
                                            class: "w-9 h-9 rounded-lg object-cover bg-muted shrink-0",
                                            referrerpolicy: "no-referrer",
                                        }
                                        div { class: "min-w-0 flex-1",
                                            p { class: if is_current { "text-xs font-semibold text-primary truncate" } else { "text-xs font-medium truncate" },
                                                "{item.title}"
                                            }
                                            p { class: "text-[11px] text-muted-foreground truncate",
                                                if is_current { "Now Playing · {item.artist}" } else { "{item.artist}" }
                                            }
                                        }
                                    }
                                    if !is_current {
                                        div { class: "flex items-center gap-0.5 shrink-0",
                                            if idx > 0 && idx - 1 != current_index {
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground",
                                                    title: "Move up",
                                                    onclick: move |_| music_player::reorder_queue(idx, idx - 1),
                                                    icons::ChevronUpIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }
                                            if idx + 1 < total_len && idx + 1 != current_index {
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground",
                                                    title: "Move down",
                                                    onclick: move |_| music_player::reorder_queue(idx, idx + 1),
                                                    icons::ChevronDownIcon { class: "w-3.5 h-3.5" }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "p-1 rounded hover:bg-destructive/15 text-muted-foreground hover:text-destructive",
                                                title: "Remove from queue",
                                                onclick: move |_| music_player::remove_from_queue(idx),
                                                icons::XIcon { class: "w-3.5 h-3.5" }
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

/// Modal bottom sheet wrapper around `QueueListBody` (opened from `PlayerBar`).
#[component]
pub fn QueueSheet() -> Element {
    let close = move || music_player::set_active_sheet(ActivePlayerSheet::None);
    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    close();
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "max-h-[75vh] rounded-t-2xl p-0 bg-background border-t border-border flex flex-col".to_string(),
                style: "gap: 0;",
                aria_label: "Up next queue",
                div { class: "flex items-center justify-between px-5 py-4 border-b border-border shrink-0",
                    div { class: "flex items-center gap-2",
                        icons::ListIcon { class: "w-5 h-5 text-primary" }
                        h3 { class: "text-base font-semibold nb-font-editorial", "Up Next Queue" }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-muted transition",
                        aria_label: "Close queue",
                        onclick: move |_| close(),
                        icons::XIcon { class: "w-4 h-4" }
                    }
                }
                div { class: "p-5 overflow-y-auto scrollbar-minimal",
                    QueueListBody {}
                }
            }
        }
    }
}
