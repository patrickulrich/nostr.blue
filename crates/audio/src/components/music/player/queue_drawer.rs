//! Reusable Up Next Queue list & bottom sheet (used by both `PlayerBar` and
//! `PlayerExpanded`'s lower tabbed drawer).

use crate::components::icons;
use crate::components::music::FALLBACK_ART_URL;
use crate::components::sheet::{Sheet, SheetContent, SheetSide};
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, MUSIC_PLAYER,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

/// Inline queue body rendered inside `QueueSheet` or `PlayerExpanded`.
#[component]
pub fn QueueListBody() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let playlist = store.playlist().cloned();
    let current_index = *store.current_index().read();
    let shuffle_enabled = *store.shuffle_enabled().read();
    let shuffle_order = store.shuffle_order().cloned();

    let use_shuffle = shuffle_enabled && shuffle_order.len() == playlist.len() && !playlist.is_empty();
    let display_indices: Vec<usize> = if use_shuffle {
        shuffle_order
    } else {
        (0..playlist.len()).collect()
    };
    let current_display_pos = display_indices
        .iter()
        .position(|&idx| idx == current_index)
        .unwrap_or(0);
    let upcoming_count = display_indices.len().saturating_sub(current_display_pos + 1);

    rsx! {
        div { class: "space-y-3",
            if playlist.is_empty() {
                p { class: "text-sm text-muted-foreground text-center py-6",
                    "Your queue is empty."
                }
            } else {
                div { class: "flex items-center justify-between",
                    div { class: "flex items-center gap-2",
                        span { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            "Up Next ({upcoming_count})"
                        }
                        if use_shuffle {
                            span { class: "px-1.5 py-0.5 rounded bg-primary/10 text-primary text-[10px] font-medium uppercase tracking-wide",
                                "Shuffled"
                            }
                        }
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
                    for (display_pos, &playlist_idx) in display_indices.iter().enumerate() {
                        if let Some(item) = playlist.get(playlist_idx) {
                            {
                                let is_current = playlist_idx == current_index;
                                let art = item
                                    .album_art_url
                                    .clone()
                                    .filter(|u| !u.is_empty())
                                    .unwrap_or_else(|| FALLBACK_ART_URL.to_string());
                                let total_len = display_indices.len();
                                rsx! {
                                    div {
                                        key: "q-{display_pos}-{playlist_idx}-{item.id}",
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
                                                    music_player::play_queue_index(playlist_idx);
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
                                                if display_pos > 0 && display_pos - 1 != current_display_pos {
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground",
                                                        title: "Move up",
                                                        onclick: move |_| {
                                                            if use_shuffle {
                                                                music_player::reorder_shuffle_queue(display_pos, display_pos - 1);
                                                            } else {
                                                                music_player::reorder_queue(playlist_idx, playlist_idx - 1);
                                                            }
                                                        },
                                                        icons::ChevronUpIcon { class: "w-3.5 h-3.5" }
                                                    }
                                                }
                                                if display_pos + 1 < total_len && display_pos + 1 != current_display_pos {
                                                    button {
                                                        r#type: "button",
                                                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground",
                                                        title: "Move down",
                                                        onclick: move |_| {
                                                            if use_shuffle {
                                                                music_player::reorder_shuffle_queue(display_pos, display_pos + 1);
                                                            } else {
                                                                music_player::reorder_queue(playlist_idx, playlist_idx + 1);
                                                            }
                                                        },
                                                        icons::ChevronDownIcon { class: "w-3.5 h-3.5" }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1 rounded hover:bg-destructive/15 text-muted-foreground hover:text-destructive",
                                                    title: "Remove from queue",
                                                    onclick: move |_| music_player::remove_from_queue(playlist_idx),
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
                aria_label: "{tr(\"audio.queue\")}",
                div { class: "flex items-center justify-between px-5 py-4 border-b border-border shrink-0",
                    div { class: "flex items-center gap-2",
                        icons::ListIcon { class: "w-5 h-5 text-primary" }
                        h3 { class: "text-base font-semibold nb-font-editorial", {tr("audio.queue")} }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-muted transition",
                        aria_label: "{tr(\"common.close\")}",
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
