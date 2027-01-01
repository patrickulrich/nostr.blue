//! High-contrast frosted WebVTT subtitle pill for `/videos/verts`.
//!
//! Driven exclusively by Rust-parsed WebVTT cues streamed on cue-boundary
//! transitions from `public/verts-stage.js` (never mounts native `<track>`
//! elements or sets `crossorigin="anonymous"` on `<video>`).

use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsSubtitlePillProps {
    pub cue_text: String,
    pub hidden: bool,
    pub top_comment_visible: bool,
}

#[component]
pub(crate) fn VertsSubtitlePill(props: VertsSubtitlePillProps) -> Element {
    let text = props.cue_text.trim();
    if props.hidden || props.top_comment_visible || text.is_empty() {
        return rsx! {};
    }

    rsx! {
        div {
            class: "absolute inset-x-4 bottom-44 sm:bottom-36 z-25 flex justify-center pointer-events-none transition-opacity duration-150",
            aria_live: "polite",
            div { class: "max-w-[92%] px-3.5 py-1.5 rounded-xl bg-black/75 backdrop-blur-md border border-white/10 text-white text-xs sm:text-sm font-medium text-center leading-snug shadow-lg whitespace-pre-line break-words",
                "{text}"
            }
        }
    }
}
