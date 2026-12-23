//! Shared accessible feed-type dropdown backed by `dioxus_primitives::dropdown_menu`.
//!
//! Provides keyboard navigation (`Escape`, `ArrowUp`/`ArrowDown`, `Home`/`End`,
//! `Enter`), ARIA attributes (`aria-expanded`, `aria-haspopup`, `role="listbox"` /
//! `role="option"`), checkmark indicator, and outside-click dismissal across
//! all Following/Global vertical feeds.

use dioxus::prelude::*;
use dioxus_primitives::dropdown_menu::{
    DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
};

#[derive(Clone, PartialEq)]
pub struct FeedTypeOption<T: Clone + PartialEq + 'static> {
    pub value: T,
    pub label: String,
    pub description: Option<String>,
}

impl<T: Clone + PartialEq + 'static> FeedTypeOption<T> {
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self {
            value,
            label: label.into(),
            description: None,
        }
    }

    #[allow(dead_code)]
    pub fn with_description(
        value: T,
        label: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            value,
            label: label.into(),
            description: Some(description.into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuAlign {
    #[default]
    Left,
    Right,
}

#[component]
pub fn FeedTypeDropdown<T: Clone + PartialEq + 'static>(
    selected: T,
    options: Vec<FeedTypeOption<T>>,
    #[props(default)] prefix_icon: Option<String>,
    #[props(default)] align: MenuAlign,
    #[props(default = "text-xl font-bold flex items-center gap-2 hover:bg-accent px-3 py-1 rounded-lg transition cursor-pointer".to_string())]
    trigger_class: String,
    on_select: EventHandler<T>,
) -> Element {
    let mut is_open = use_signal(|| false);
    let selected_label = options
        .iter()
        .find(|opt| opt.value == selected)
        .or_else(|| options.first())
        .map(|opt| opt.label.clone())
        .unwrap_or_default();

    let has_descriptions = options.iter().any(|opt| opt.description.is_some());
    let align_class = match align {
        MenuAlign::Left => "left-0",
        MenuAlign::Right => "right-0",
    };
    let width_class = if has_descriptions {
        "min-w-[200px]"
    } else {
        "min-w-[160px]"
    };
    let content_class = format!(
        "absolute top-full {align_class} mt-2 bg-card border border-border rounded-lg shadow-lg {width_class} overflow-hidden z-40"
    );

    rsx! {
        DropdownMenu {
            open: Some(*is_open.read()),
            on_open_change: move |open: bool| is_open.set(open),
            class: "relative",
            DropdownMenuTrigger {
                class: "{trigger_class}",
                if let Some(icon) = prefix_icon.as_ref() {
                    span { aria_hidden: "true", "{icon}" }
                }
                span { "{selected_label}" }
                span { class: "text-sm", aria_hidden: "true",
                    if *is_open.read() {
                        "▲"
                    } else {
                        "▼"
                    }
                }
            }
            DropdownMenuContent {
                class: "{content_class}",
                for (idx, opt) in options.into_iter().enumerate() {
                    {
                        let is_selected = opt.value == selected;
                        let val = opt.value.clone();
                        let label = opt.label.clone();
                        let desc = opt.description.clone();
                        let item_class = if idx > 0 {
                            "w-full px-4 py-2.5 text-left hover:bg-accent focus:bg-accent focus:outline-none transition flex items-center justify-between gap-3 cursor-pointer border-t border-border"
                        } else {
                            "w-full px-4 py-2.5 text-left hover:bg-accent focus:bg-accent focus:outline-none transition flex items-center justify-between gap-3 cursor-pointer"
                        };
                        rsx! {
                            DropdownMenuItem::<usize> {
                                key: "{idx}",
                                value: idx,
                                index: idx,
                                class: "{item_class}",
                                on_select: move |_| {
                                    on_select.call(val.clone());
                                    is_open.set(false);
                                },
                                div {
                                    div { class: "font-medium text-sm", "{label}" }
                                    if let Some(desc_text) = desc {
                                        div { class: "text-xs text-muted-foreground", "{desc_text}" }
                                    }
                                }
                                if is_selected {
                                    span { class: "text-primary font-semibold", aria_hidden: "true", "✓" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
