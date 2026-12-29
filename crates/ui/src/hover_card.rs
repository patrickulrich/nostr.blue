//! Lightweight accessible hover card primitive (local replacement for `nostrblue-ui::hover_card`).

use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentSide {
    #[default]
    Top,
    Right,
    Bottom,
    Left,
}

impl ContentSide {
    fn position_class(self) -> &'static str {
        match self {
            Self::Top => "bottom-full right-0 mb-2",
            Self::Bottom => "top-full right-0 mt-2",
            Self::Left => "right-full top-0 mr-2",
            Self::Right => "left-full top-0 ml-2",
        }
    }
}

#[derive(Clone, Copy)]
struct HoverCardContext {
    is_open: Signal<bool>,
}

#[component]
pub fn HoverCard(
    #[props(default)] open: Option<Signal<Option<bool>>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let mut is_open = use_signal(|| false);
    if let Some(controlled) = open
        && let Some(val) = *controlled.read()
    {
        let current = *is_open.peek();
        if current != val {
            is_open.set(val);
        }
    }

    use_context_provider(|| HoverCardContext { is_open });

    rsx! {
        div {
            class: "relative inline-flex",
            onmouseenter: move |_| is_open.set(true),
            onmouseleave: move |_| is_open.set(false),
            onfocusin: move |_| is_open.set(true),
            onfocusout: move |_| is_open.set(false),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn HoverCardTrigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    rsx! {
        div {
            class: "inline-flex items-center cursor-pointer",
            tabindex: "0",
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn HoverCardContent(
    #[props(default)] side: ContentSide,
    #[props(default)] class: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<HoverCardContext>();
    if !*ctx.is_open.read() {
        return rsx! {};
    }
    let pos = side.position_class();
    let extra = class.unwrap_or_default();
    rsx! {
        div {
            role: "tooltip",
            class: "absolute {pos} z-50 {extra}",
            ..attributes,
            {children}
        }
    }
}
