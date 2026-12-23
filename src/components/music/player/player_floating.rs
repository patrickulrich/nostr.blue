//! Floating Player Orb with isolated SVG circular progress ring, frosted glass
//! surface, and viewport-measured dismiss threshold.

use crate::components::icons;
use crate::components::music::FALLBACK_ART_URL;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MUSIC_PLAYER};
use dioxus::prelude::*;

/// Isolated leaf SVG ring subscribing to `current_time` so the draggable floating
/// shell does NOT re-render at 4 Hz.
#[component]
fn FloatingProgressRing(is_live: bool) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_time = *store.current_time().read();
    let duration = *store.duration().read();

    let radius = 20.0f64;
    let circumference = 2.0 * std::f64::consts::PI * radius;
    let ratio = if is_live {
        1.0
    } else if duration > 0.0 {
        (current_time / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dash_offset = circumference * (1.0 - ratio);

    rsx! {
        svg {
            class: "absolute inset-0 w-full h-full -rotate-90 pointer-events-none",
            view_box: "0 0 44 44",
            circle {
                cx: "22",
                cy: "22",
                r: "20",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2.5",
                class: "text-border/50",
            }
            circle {
                cx: "22",
                cy: "22",
                r: "20",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2.5",
                stroke_linecap: "round",
                stroke_dasharray: "{circumference:.2}",
                stroke_dashoffset: "{dash_offset:.2}",
                class: if is_live { "text-red-500" } else { "text-primary transition-all duration-150" },
            }
        }
    }
}

#[component]
pub fn PlayerFloating() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let Some(track) = store.current_track().cloned() else {
        return rsx! {};
    };
    let floating_pos = store.floating_pos().cloned();
    let is_playing = store.is_playing().cloned();

    let mut is_dragging = use_signal(|| false);
    let mut pos = use_signal(|| floating_pos);
    let mut drag_offset = use_signal(|| (0.0_f64, 0.0_f64));
    let mut total_drag_distance = use_signal(|| 0.0_f64);
    let mut drag_start_pos = use_signal(|| (0.0_f64, 0.0_f64));
    let mut viewport_h = use_signal(|| 800.0_f64);

    // Measure live viewport height once on mount so the dismiss threshold is accurate on all screens.
    use_effect(move || {
        spawn(async move {
            if let Ok(val) = document::eval("return window.innerHeight || 800;").await
                && let Some(h) = val.as_f64()
                && h > 200.0
            {
                viewport_h.set(h);
            }
        });
    });

    let current_pos = pos();
    let (px, py) = current_pos;
    let dragging = *is_dragging.read();
    let dismiss_threshold = (*viewport_h.read() - 120.0).max(260.0);

    let transition_style = if dragging {
        "none".to_string()
    } else {
        "left 200ms ease-out, top 200ms ease-out, transform 200ms ease-out, opacity 200ms ease-out"
            .to_string()
    };
    let pill_style = format!(
        "left: {}px; top: max({}px, var(--safe-area-top)); transition: {};",
        px, py, transition_style
    );

    let in_dismiss_zone = py > dismiss_threshold;
    let dismiss_scale = if in_dismiss_zone {
        "transform: scale(1.2); border-color: rgba(239, 68, 68, 0.85);"
    } else {
        ""
    };

    let art_url = track
        .album_art_url
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| FALLBACK_ART_URL.to_string());

    rsx! {
        if dragging {
            div {
                class: "fixed bottom-8 left-1/2 -translate-x-1/2 z-[61] flex flex-col items-center gap-1 transition-opacity duration-200",
                div {
                    class: "w-16 h-16 rounded-full bg-destructive/20 border-2 border-destructive/50 flex items-center justify-center transition-all duration-200",
                    style: "{dismiss_scale}",
                    div {
                        class: "text-destructive",
                        icons::DismissIcon { class: "w-6 h-6" }
                    }
                }
                span { class: "text-xs text-muted-foreground", "Drag here to close" }
            }
        }

        div {
            class: "fixed z-[59] cursor-grab active:cursor-grabbing touch-none",
            style: "{pill_style}",
            onpointerdown: move |evt: Event<PointerData>| {
                let (cx, cy) = (evt.client_coordinates().x, evt.client_coordinates().y);
                let (cur_x, cur_y) = pos();
                is_dragging.set(true);
                drag_offset.set((cur_x - cx, cur_y - cy));
                drag_start_pos.set((cur_x, cur_y));
                total_drag_distance.set(0.0);
            },
            onpointermove: move |evt: Event<PointerData>| {
                if *is_dragging.read() {
                    let (cx, cy) = (evt.client_coordinates().x, evt.client_coordinates().y);
                    let (ox, oy) = *drag_offset.read();
                    let new_x = cx + ox;
                    let new_y = cy + oy;

                    let (sx, sy) = *drag_start_pos.read();
                    let dist = ((new_x - sx).powi(2) + (new_y - sy).powi(2)).sqrt();
                    total_drag_distance.set(dist);

                    pos.set((new_x, new_y));
                }
            },
            onpointerup: move |_| {
                is_dragging.set(false);

                let distance = *total_drag_distance.read();
                if distance < 5.0 {
                    music_player::restore_from_floating();
                    return;
                }

                let (cx, cy) = pos();
                if cy > dismiss_threshold {
                    music_player::close_player();
                    return;
                }

                let final_y = cy.max(12.0);
                let final_x = cx.max(16.0);

                pos.set((final_x, final_y));
                music_player::set_floating_pos(final_x, final_y);
            },
            onpointercancel: move |_| {
                is_dragging.set(false);
            },

            div {
                class: "nb-orb-surface flex items-center gap-2 border border-border/70 rounded-full shadow-xl px-1.5 py-1.5",
                div { class: "relative w-11 h-11 shrink-0 flex items-center justify-center",
                    FloatingProgressRing { is_live: track.is_live_stream }
                    div { class: "w-9 h-9 rounded-full overflow-hidden bg-muted",
                        img {
                            src: "{art_url}",
                            alt: "{track.title}",
                            class: "w-full h-full object-cover",
                            referrerpolicy: "no-referrer",
                        }
                    }
                }

                button {
                    r#type: "button",
                    class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors shrink-0",
                    aria_label: if is_playing { "Pause" } else { "Play" },
                    onclick: move |evt| {
                        evt.stop_propagation();
                        music_player::toggle_play();
                    },
                    if is_playing {
                        icons::PauseIcon { class: "w-5 h-5" }
                    } else {
                        icons::PlayIcon { class: "w-5 h-5" }
                    }
                }

                button {
                    r#type: "button",
                    class: "h-6 w-6 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors shrink-0 mr-1",
                    aria_label: "Close player",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        music_player::close_player();
                    },
                    icons::XIcon { class: "w-4 h-4" }
                }
            }
        }
    }
}
