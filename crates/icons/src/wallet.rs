use super::IconProps;
use dioxus::prelude::*;

#[component]
pub fn ClockIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            polyline { points: "12 6 12 12 16 14" }
        }
    }
}

/// Written inline at 5 sites before it had a name
/// (`components/board/card.rs` first).
#[component]
pub fn ZapOutlineIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "currentColor",
            view_box: "0 0 24 24",
            path { d: "M13 10V3L4 14h7v7l9-11h-7z" }
        }
    }
}

/// Written inline at 4 sites before it had a name
/// (`components/code/ssh_key_manager.rs` first).
#[component]
pub fn KeyIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 2l-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.778 7.778 5.5 5.5 0 0 1 7.777-7.777zm0 0L15.5 7.5m0 0l3 3L22 7l-3-3m-3.5 3.5L19 4" }
        }
    }
}

/// Written inline at 3 sites before it had a name
/// (`components/topic/post_card.rs` first).
#[component]
pub fn ZapFilledIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            polygon { points: "13 2 3 14 12 14 11 22 21 10 12 10 13 2" }
        }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/calendar/event_card.rs` first).
#[component]
pub fn ClockOutlineIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            stroke_width: "2",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                d: "M12 6v6h4.5m4.5 0a9 9 0 11-18 0 9 9 0 0118 0z",
            }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`routes/code/code_bounties.rs` first).
#[component]
pub fn BoltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M13 2L3 14h9l-1 8 10-12h-9l1-8z" }
        }
    }
}

/// Wallet icon
#[component]
pub fn WalletIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M21 12V7H5a2 2 0 0 1 0-4h14v4" }
            path { d: "M3 5v14a2 2 0 0 0 2 2h16v-5" }
            path { d: "M18 12a2 2 0 0 0 0 4h4v-4Z" }
        }
    }
}

/// Bitcoin coin icon
#[component]
pub fn BitcoinIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            path { d: "M9.5 7v10" }
            path { d: "M9.5 9h4a2 2 0 0 1 0 4h-4" }
            path { d: "M9.5 13h4.5a2 2 0 0 1 0 4h-4.5" }
        }
    }
}

/// Scruple (`℈` / `XSL`) post-quantum coin icon
#[component]
pub fn ScrupleIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            path { d: "M9 8.5c0-1.1 1.3-2 3-2s3 .9 3 2c0 1.3-1.4 2-3 2.5 1.7.5 3.2 1.3 3.2 2.8 0 1.4-1.4 2.4-3.2 2.4-1.7 0-3-.9-3-2.1" }
            path { d: "M8.5 11.2h6.8" }
        }
    }
}

/// Bitcoin Cash (`BCH`) tilted coin emblem icon
#[component]
pub fn BchIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            circle { cx: "12", cy: "12", r: "10" }
            g { transform: "rotate(-14 12 12)",
                path { d: "M9.5 7v10" }
                path { d: "M9.5 9h4a2 2 0 0 1 0 4h-4" }
                path { d: "M9.5 13h4.5a2 2 0 0 1 0 4h-4.5" }
                path { d: "M11.5 6.5V8" }
                path { d: "M11.5 16v1.5" }
            }
        }
    }
}

#[component]
pub fn LockIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            rect { x: "3", y: "11", width: "18", height: "11", rx: "2", ry: "2" }
            path { d: "M7 11V7a5 5 0 0 1 10 0v4" }
        }
    }
}

#[component]
pub fn ShieldIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            path { d: "M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10" }
        }
    }
}
