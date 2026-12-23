//! Make Clip / Share Timestamp sheet (`-10s/-1s/+1s/+30s` fine start adjust,
//! clip duration selector, preview auto-pause, and timestamped link copy).

use crate::components::icons;
use crate::components::sheet::{Sheet, SheetContent, SheetSide};
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, MUSIC_PLAYER,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

use super::format_time;

#[component]
pub fn ClipMakerSheet() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let Some(track) = store.current_track().cloned() else {
        return rsx! {};
    };
    let duration = *store.duration().peek();
    let initial_start = (*store.current_time().peek()).max(0.0);
    let mut start_secs = use_signal(move || initial_start.floor());
    let mut clip_len = use_signal(|| 30.0f64);
    let toast = consume_toast();

    let close = move || music_player::set_active_sheet(ActivePlayerSheet::None);

    let max_start = if duration.is_finite() && duration > 1.0 {
        duration
    } else {
        86_400.0
    };
    let start_val = *start_secs.read();
    let len_val = *clip_len.read();
    let end_val = (start_val + len_val).min(max_start);

    let clip_url = {
        let base = track.share_url();
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{base}{sep}t={}", start_val.floor() as u64)
    };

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
                class: "max-h-[78vh] rounded-t-2xl p-0 bg-background border-t border-border flex flex-col".to_string(),
                style: "gap: 0;",
                aria_label: "Share clip and timestamp",
                div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                    div { class: "flex items-center gap-2",
                        icons::SparklesIcon { class: "w-5 h-5 text-primary" }
                        h3 { class: "text-base font-semibold nb-font-editorial", "Clip & Timestamp" }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-muted transition",
                        aria_label: "Close clip maker",
                        onclick: move |_| close(),
                        icons::XIcon { class: "w-4 h-4" }
                    }
                }
                div { class: "p-5 space-y-5 overflow-y-auto scrollbar-styled",
                    div { class: "p-3.5 rounded-xl bg-muted/40 border border-border/70 flex items-center justify-between",
                        div {
                            p { class: "text-xs text-muted-foreground", "Clip window" }
                            p { class: "text-lg font-bold font-mono",
                                "{format_time(start_val)} – {format_time(end_val)}"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition inline-flex items-center gap-1.5",
                            onclick: {
                                let t_prev = track.clone();
                                move |_| {
                                    music_player::play_clip_preview(t_prev.clone(), start_val, len_val);
                                }
                            },
                            icons::PlayIcon { class: "w-3.5 h-3.5" }
                            "Preview"
                        }
                    }

                    // Fine start-time adjustment
                    div { class: "space-y-2",
                        p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            "Adjust Start"
                        }
                        div { class: "grid grid-cols-4 gap-2",
                            for (label, delta) in [("-10s", -10.0), ("-1s", -1.0), ("+1s", 1.0), ("+30s", 30.0)] {
                                button {
                                    key: "adj-{label}",
                                    r#type: "button",
                                    class: "py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-mono font-medium transition",
                                    onclick: move |_| {
                                        let next = (*start_secs.peek() + delta).clamp(0.0, max_start);
                                        start_secs.set(next);
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }

                    // Clip duration selector
                    div { class: "space-y-2",
                        p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            "Clip Length"
                        }
                        div { class: "grid grid-cols-4 gap-2",
                            for secs in [15.0f64, 30.0, 45.0, 60.0] {
                                {
                                    let active = (len_val - secs).abs() < 0.5;
                                    rsx! {
                                        button {
                                            key: "len-{secs}",
                                            r#type: "button",
                                            class: if active {
                                                "py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold transition"
                                            } else {
                                                "py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium transition"
                                            },
                                            onclick: move |_| clip_len.set(secs),
                                            "{secs as u32}s"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Copy timestamped link
                    div { class: "space-y-2 pt-1",
                        div { class: "text-[11px] font-mono text-muted-foreground truncate px-3 py-2 rounded-lg bg-muted/50 border border-border/60",
                            "{clip_url}"
                        }
                        button {
                            r#type: "button",
                            class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition inline-flex items-center justify-center gap-2",
                            onclick: {
                                let url_copy = clip_url.clone();
                                let title_copy = track.title.clone();
                                let toast_api = toast;
                                move |_| {
                                    let text = format!(
                                        "{title_copy} @ {}\n{url_copy}",
                                        format_time(start_val)
                                    );
                                    spawn(async move {
                                        if crate::platform::clipboard::copy_to_clipboard(&text).await.is_ok() {
                                            toast_api.success(
                                                "Timestamp link copied".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            );
                                        }
                                    });
                                    close();
                                }
                            },
                            icons::ShareIcon { class: "w-4 h-4" }
                            "Copy Timestamped Link"
                        }
                    }
                }
            }
        }
    }
}
