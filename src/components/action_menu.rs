//! The menu of actions on a note, a post, a pin: the three dots that open
//! it, and the panel that lists the actions.
//!
//! The parts are two components so a menu keeps its own shape — what it
//! lists, the modals it opens — while the trigger, the click-catcher behind
//! the panel, Escape, and the roles assistive technology reads are written
//! once. A row of the menu is a `button` with `role="menuitem"`.

use crate::components::icons::MoreHorizontalIcon;
use dioxus::prelude::*;

/// The class every row of a menu carries.
pub const MENU_ITEM_CLASS: &str =
    "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2";

/// The three dots. `is_open` is the menu's own signal: the trigger says
/// whether it is expanded, and Escape on it closes the menu.
#[component]
pub fn ActionMenuTrigger(
    /// What the menu acts on, for assistive technology: "Note actions".
    label: String,
    is_open: Signal<bool>,
    #[props(default)]
    class: Option<String>,
    #[props(default = "h-5 w-5".to_string())]
    icon_class: String,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: class.unwrap_or_else(|| {
                "p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
                    .to_string()
            }),
            aria_label: "{label}",
            "aria-haspopup": "menu",
            "aria-expanded": "{is_open}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                is_open.set(!is_open());
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape && *is_open.read() {
                    e.stop_propagation();
                    is_open.set(false);
                }
            },
            MoreHorizontalIcon { class: icon_class, filled: false }
        }
    }
}

/// The open menu: a click anywhere else closes it, Escape closes it, no
/// click inside it reaches the card it sits on, and its rows are the menu's
/// actions. The caller mounts it only while the menu is open.
#[component]
pub fn ActionMenuPanel(
    label: String,
    is_open: Signal<bool>,
    #[props(default)]
    class: Option<String>,
    children: Element,
) -> Element {
    rsx! {
        div {
            class: "fixed inset-0 z-40",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                is_open.set(false);
            },
        }
        div {
            class: class.unwrap_or_else(|| {
                "absolute right-0 mt-2 w-48 bg-background border border-border rounded-lg shadow-lg z-50 py-1"
                    .to_string()
            }),
            role: "menu",
            aria_label: "{label}",
            tabindex: "-1",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    is_open.set(false);
                }
            },
            {children}
        }
    }
}
