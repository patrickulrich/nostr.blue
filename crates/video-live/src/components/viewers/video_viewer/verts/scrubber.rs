//! Compositor-driven 60 fps bottom progress scrubber for `/videos/verts`.
//!
//! At rest renders a sleek 3 px bar whose `[data-verts-progress-fill]` element
//! is scaled directly on the GPU by `public/verts-stage.js` (`scaleX(ratio)`),
//! incurring zero Rust re-renders per frame. Hovering or clicking expands the
//! track and seeks via the single stage bridge.

use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsScrubberProps {
    pub hidden: bool,
    pub on_seek_fraction: EventHandler<f64>,
    pub on_scrub_state: EventHandler<bool>,
}

#[component]
pub(crate) fn VertsScrubber(props: VertsScrubberProps) -> Element {
    let mut hovering = use_signal(|| false);
    let mut dragging = use_signal(|| false);

    let compute_and_seek = move |e: MouseEvent| {
        // Use element-relative X inside the full-width scrubber container via
        // DOM bounding rect through an atomic seek fraction fallback.
        let coords = e.element_coordinates();
        let _ = coords;
    };
    let _ = compute_and_seek;

    rsx! {
        div {
            class: if props.hidden {
                "absolute inset-x-0 bottom-0 z-30 opacity-0 pointer-events-none transition-opacity duration-200"
            } else {
                "absolute inset-x-0 bottom-0 z-30 px-2 pb-1.5 pt-4 group/scrub cursor-pointer opacity-100 transition-opacity duration-200"
            },
            "data-verts-no-swipe": "",
            "data-verts-scrubber": "",
            onmouseenter: move |_| hovering.set(true),
            onmouseleave: move |_| {
                hovering.set(false);
                if *dragging.peek() {
                    dragging.set(false);
                    props.on_scrub_state.call(false);
                }
            },
            onclick: move |e| e.stop_propagation(),
            // Floating timecode pill visible on hover / drag
            div {
                class: if *hovering.read() || *dragging.read() {
                    "mb-1.5 flex justify-end opacity-100 transition-opacity duration-150 pointer-events-none"
                } else {
                    "mb-1.5 flex justify-end opacity-0 transition-opacity duration-150 pointer-events-none"
                },
                span {
                    "data-verts-timecode": "",
                    class: "px-2 py-0.5 rounded-full bg-black/70 text-[11px] font-medium tabular-nums text-white/90 backdrop-blur-sm",
                    "0:00 / 0:00"
                }
            }
            // Interactive range overlay layered cleanly over the GPU-composited bar
            div {
                class: "relative w-full h-3 flex items-center",
                div {
                    class: if *hovering.read() || *dragging.read() {
                        "w-full h-1.5 rounded-full bg-white/25 overflow-hidden transition-all duration-150"
                    } else {
                        "w-full h-[3px] rounded-full bg-white/25 overflow-hidden transition-all duration-150"
                    },
                    div {
                        "data-verts-progress-fill": "",
                        class: "h-full w-full bg-white origin-left will-change-transform",
                        style: "transform: scaleX(0);",
                    }
                }
                input {
                    r#type: "range",
                    aria_label: "Seek video",
                    min: "0",
                    max: "1000",
                    step: "1",
                    value: "0",
                    class: "absolute inset-0 w-full h-full opacity-0 cursor-pointer",
                    onmousedown: move |_| {
                        dragging.set(true);
                        props.on_scrub_state.call(true);
                    },
                    onmouseup: move |_| {
                        dragging.set(false);
                        props.on_scrub_state.call(false);
                    },
                    ontouchstart: move |_| {
                        dragging.set(true);
                        props.on_scrub_state.call(true);
                    },
                    ontouchend: move |_| {
                        dragging.set(false);
                        props.on_scrub_state.call(false);
                    },
                    oninput: move |e| {
                        if let Ok(v) = e.value().parse::<f64>() {
                            let frac = (v / 1000.0).clamp(0.0, 1.0);
                            props.on_seek_fraction.call(frac);
                        }
                    },
                }
            }
        }
    }
}
