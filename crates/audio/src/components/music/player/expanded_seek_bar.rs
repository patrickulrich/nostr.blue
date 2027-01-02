//! Isolated leaf scrubber for `PlayerExpanded`.
//!
//! Subscribes directly to `MUSIC_PLAYER.resolve().current_time()` so 4 Hz ticks
//! never re-render the parent expanded sheet. Renders chapter/verse tick dividers,
//! active scrub tooltip, and tap-to-toggle speed-adjusted `-remaining` readout.

use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MUSIC_PLAYER};
use dioxus::prelude::*;

use super::format_time;

#[component]
pub fn ExpandedSeekBar() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_time = *store.current_time().read();
    let duration = *store.duration().read();
    let markers = store.active_markers().read().clone();
    let track = store.current_track().cloned();
    let speed = music_player::effective_playback_speed(track.as_ref(), *store.playback_speed().read());

    let mut is_scrubbing = use_signal(|| false);
    let mut scrub_position = use_signal(|| None::<f64>);
    let mut seek_bar_left = use_signal(|| 0.0f64);
    let mut seek_bar_width = use_signal(|| 1.0f64);
    let mut gesture_id = use_signal(|| 0u32);
    let mut show_remaining = use_signal(|| false);

    let progress = if duration > 0.0 {
        (current_time / duration * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    let display_progress = scrub_position().unwrap_or(progress);
    let display_time = if let Some(pos) = scrub_position() {
        if duration > 0.0 {
            pos / 100.0 * duration
        } else {
            0.0
        }
    } else {
        current_time
    };
    let active_scrub_marker = if *is_scrubbing.read() {
        music_player::active_marker_at(&markers, display_time).cloned()
    } else {
        None
    };

    let right_label = if *show_remaining.read() && duration > 0.0 {
        let rem = ((duration - display_time).max(0.0)) / speed.max(0.5);
        format!("-{}", format_time(rem))
    } else {
        format_time(duration)
    };

    let duration_for_seek = duration;

    rsx! {
        div { class: "w-full mb-4",
            div {
                id: "expanded-seek-bar",
                class: "relative h-8 flex items-center cursor-pointer touch-none select-none",
                onpointerdown: move |evt: Event<PointerData>| {
                    let client_x = evt.client_coordinates().x;
                    gesture_id.set(gesture_id().wrapping_add(1));
                    let current_gesture = gesture_id();
                    spawn(async move {
                        let result = document::eval(&format!(
                            r#"
                            let el = document.getElementById('expanded-seek-bar');
                            if (!el) return [0, 1, 0];
                            let r = el.getBoundingClientRect();
                            let w = r.width || 1;
                            let p = Math.max(0, Math.min(100, (({client_x} - r.left) / w) * 100));
                            return [r.left, w, p];
                            "#,
                        ))
                        .await;
                        if gesture_id() != current_gesture {
                            return;
                        }
                        if let Ok(val) = result
                            && let Some(arr) = val.as_array()
                        {
                            let left = arr.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let width = arr.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0).max(1.0);
                            let percent = arr.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0);
                            seek_bar_left.set(left);
                            seek_bar_width.set(width);
                            scrub_position.set(Some(percent));
                            is_scrubbing.set(true);
                        }
                    });
                },
                onpointermove: move |evt: Event<PointerData>| {
                    if *is_scrubbing.read() && *seek_bar_width.read() > 1.0 {
                        let client_x = evt.client_coordinates().x;
                        let left = *seek_bar_left.read();
                        let width = *seek_bar_width.read();
                        let percent = ((client_x - left) / width * 100.0).clamp(0.0, 100.0);
                        scrub_position.set(Some(percent));
                    }
                },
                onpointerup: move |_| {
                    gesture_id.set(gesture_id().wrapping_add(1));
                    if let Some(pos) = scrub_position() {
                        let new_time = pos / 100.0 * duration_for_seek;
                        if new_time.is_finite() && new_time >= 0.0 {
                            music_player::seek_to(new_time);
                        }
                    }
                    is_scrubbing.set(false);
                    scrub_position.set(None);
                },
                onpointerleave: move |_| {
                    if *is_scrubbing.read() {
                        gesture_id.set(gesture_id().wrapping_add(1));
                        if let Some(pos) = scrub_position() {
                            let new_time = pos / 100.0 * duration_for_seek;
                            if new_time.is_finite() && new_time >= 0.0 {
                                music_player::seek_to(new_time);
                            }
                        }
                        is_scrubbing.set(false);
                        scrub_position.set(None);
                    }
                },

                // Scrub tooltip showing timestamp & active chapter/verse
                if *is_scrubbing.read() {
                    div {
                        class: "absolute -top-7 -translate-x-1/2 px-2 py-0.5 rounded-full bg-popover text-popover-foreground border border-border shadow-md text-[11px] font-mono whitespace-nowrap pointer-events-none z-20",
                        style: "left: {display_progress.clamp(8.0, 92.0)}%;",
                        if let Some(ref m) = active_scrub_marker {
                            "{format_time(display_time)} · {m.title}"
                        } else {
                            "{format_time(display_time)}"
                        }
                    }
                }

                // Track rail + segmented chapter/verse tick dividers
                div { class: "absolute inset-x-0 top-1/2 -translate-y-1/2 h-1.5 bg-secondary rounded-full overflow-hidden",
                    div {
                        class: "absolute h-full bg-primary rounded-full transition-[width] duration-75",
                        style: "width: {display_progress}%",
                    }
                    if duration > 0.0 && !markers.is_empty() {
                        for (idx, m) in markers.iter().enumerate() {
                            if m.toc && m.start_time > 0.5 && m.start_time < duration {
                                div {
                                    key: "tick-{idx}",
                                    class: if m.is_verse {
                                        "absolute top-0 bottom-0 w-px bg-background/50"
                                    } else {
                                        "absolute top-0 bottom-0 w-0.5 bg-background/85"
                                    },
                                    style: "left: {(m.start_time / duration * 100.0).clamp(0.0, 100.0)}%;",
                                }
                            }
                        }
                    }
                }

                // Draggable thumb
                div {
                    class: "absolute top-1/2 -translate-y-1/2 w-4 h-4 bg-primary rounded-full shadow-md transition-[left] duration-75",
                    style: "left: calc({display_progress}% - 8px);",
                }
            }
            div { class: "flex justify-between items-center mt-0.5",
                span { class: "text-xs font-mono text-muted-foreground",
                    "{format_time(display_time)}"
                }
                button {
                    r#type: "button",
                    class: "text-xs font-mono text-muted-foreground hover:text-foreground transition",
                    title: "Toggle remaining time (speed-adjusted)",
                    onclick: move |_| {
                        let cur = *show_remaining.peek();
                        show_remaining.set(!cur);
                    },
                    "{right_label}"
                }
            }
        }
    }
}
