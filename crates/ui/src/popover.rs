//! Lightweight backdrop primitives for floating non-modal popovers and
//! full-viewport route loading screens.

use dioxus::prelude::*;

/// Click-outside and Escape backdrop for floating non-modal popovers
/// (reaction quick-picker, emoji picker, radial menu).
///
/// Can be mounted either as a sibling scrim (empty `children`) or wrapping
/// a fixed floating popover panel.
#[component]
pub fn PopoverBackdrop(
    on_close: EventHandler<()>,
    #[props(default = "z-40".to_string())] z_class: String,
    #[props(default = true)] stop_propagation: bool,
    #[props(default)] class: Option<String>,
    children: Element,
) -> Element {
    let extra = class.unwrap_or_default();
    rsx! {
        div {
            class: "fixed inset-0 {z_class} {extra}",
            tabindex: "-1",
            onclick: move |e: MouseEvent| {
                if stop_propagation {
                    e.stop_propagation();
                }
                on_close.call(());
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    on_close.call(());
                }
            },
            {children}
        }
    }
}

/// Shared full-viewport loading screen for map and full-bleed media routes.
#[component]
pub fn FullScreenLoading(
    #[props(default = "Loading...".to_string())] message: String,
    #[props(default = "z-[100]".to_string())] z_class: String,
) -> Element {
    rsx! {
        div {
            class: "fixed inset-0 bg-black flex items-center justify-center {z_class}",
            role: "status",
            aria_live: "polite",
            div { class: "text-center",
                div { class: "mb-4 flex justify-center",
                    span { class: "inline-block h-10 w-10 rounded-full border-4 border-white/30 border-t-white animate-spin" }
                }
                p { class: "text-sm text-white/70", "{message}" }
            }
        }
    }
}
