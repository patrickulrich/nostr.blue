use super::IconProps;
use dioxus::prelude::*;

#[component]
pub fn CalendarIcon(props: IconProps) -> Element {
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
            rect {
                width: "18",
                height: "18",
                x: "3",
                y: "4",
                rx: "2",
                ry: "2",
            }
            line {
                x1: "16",
                x2: "16",
                y1: "2",
                y2: "6",
            }
            line {
                x1: "8",
                x2: "8",
                y1: "2",
                y2: "6",
            }
            line {
                x1: "3",
                x2: "21",
                y1: "10",
                y2: "10",
            }
        }
    }
}

#[component]
pub fn BarChartIcon(props: IconProps) -> Element {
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
            line {
                x1: "12",
                y1: "20",
                x2: "12",
                y2: "10",
            }
            line {
                x1: "18",
                y1: "20",
                x2: "18",
                y2: "4",
            }
            line {
                x1: "6",
                y1: "20",
                x2: "6",
                y2: "16",
            }
        }
    }
}

#[component]
pub fn CheckIcon(props: IconProps) -> Element {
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
            polyline { points: "20 6 9 17 4 12" }
        }
    }
}

#[component]
pub fn AlertTriangleIcon(props: IconProps) -> Element {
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
            path { d: "m21.73 18-8-14a2 2 0 0 0-3.46 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z" }
            line {
                x1: "12",
                x2: "12",
                y1: "9",
                y2: "13",
            }
            line {
                x1: "12",
                x2: "12.01",
                y1: "17",
                y2: "17",
            }
        }
    }
}

#[component]
pub fn PlusIcon(props: IconProps) -> Element {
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
            line { x1: "12", y1: "5", x2: "12", y2: "19" }
            line { x1: "5", y1: "12", x2: "19", y2: "12" }
        }
    }
}

#[component]
pub fn CheckCircleIcon(props: IconProps) -> Element {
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
            path { d: "M22 11.08V12a10 10 0 1 1-5.93-9.14" }
            polyline { points: "22 4 12 14.01 9 11.01" }
        }
    }
}

#[component]
pub fn InfoIcon(props: IconProps) -> Element {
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
            path { d: "M12 16v-4" }
            path { d: "M12 8h.01" }
        }
    }
}

/// Written inline at 18 sites before it had a name
/// (`components/code/readme_viewer.rs` first).
#[component]
pub fn InfoCircleIcon(props: IconProps) -> Element {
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
            line {
                x1: "12",
                y1: "8",
                x2: "12",
                y2: "12",
            }
        line {
            x1: "12",
            y1: "16",
            x2: "12.01",
            y2: "16",
        }
}
    }
}

/// Written inline at 12 sites before it had a name
/// (`components/badge_detail_modal.rs` first).
#[component]
pub fn XMarkAltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M6 18L18 6M6 6l12 12",
            }
    }
    }
}

/// Written inline at 11 sites before it had a name
/// (`components/cashu/add_mint_modal.rs` first).
#[component]
pub fn XMarkAlt2Icon(props: IconProps) -> Element {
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
                d: "M6 18L18 6M6 6l12 12",
            }
    }
    }
}

/// Written inline at 7 sites before it had a name
/// (`components/article_cover_uploader.rs` first).
#[component]
pub fn XMarkAlt3Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                d: "M6 18L18 6M6 6l12 12",
            }
    }
    }
}

/// Written inline at 7 sites before it had a name
/// (`routes/chats/channels.rs` first).
#[component]
pub fn MagnifierAltIcon(props: IconProps) -> Element {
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
            circle { cx: "11", cy: "11", r: "8" }
            line {
                x1: "21",
                y1: "21",
                x2: "16.65",
                y2: "16.65",
            }
    }
    }
}

/// Written inline at 6 sites before it had a name
/// (`components/places/map_container.rs` first).
#[component]
pub fn PlusSignAltIcon(props: IconProps) -> Element {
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
                d: "M12 4.5v15m7.5-7.5h-15",
            }
    }
    }
}

/// Written inline at 6 sites before it had a name
/// (`components/recipe/detail_view.rs` first).
#[component]
pub fn PlusSignAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M12 4v16m8-8H4",
            }
    }
    }
}

/// Written inline at 5 sites before it had a name
/// (`components/recipe/add_to_cookbook_modal.rs` first).
#[component]
pub fn CheckMarkAltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M5 13l4 4L19 7",
            }
    }
    }
}

/// Written inline at 5 sites before it had a name
/// (`routes/blossom/blossom_home.rs` first).
#[component]
pub fn XMarkAlt4Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            stroke_width: "2",
            path { d: "M6 18L18 6M6 6l12 12" }
        }
    }
}

/// Written inline at 4 sites before it had a name
/// (`components/board/item_selector.rs` first).
#[component]
pub fn CheckMarkAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "3",
                d: "M5 13l4 4L19 7",
            }
    }
    }
}

/// Written inline at 4 sites before it had a name
/// (`components/cashu/add_mint_modal.rs` first).
#[component]
pub fn CheckMarkAlt3Icon(props: IconProps) -> Element {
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
                d: "M5 13l4 4L19 7",
            }
    }
    }
}

/// Written inline at 4 sites before it had a name
/// (`components/code/status_badge.rs` first).
#[component]
pub fn XCircleIcon(props: IconProps) -> Element {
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
            line {
                x1: "15",
                y1: "9",
                x2: "9",
                y2: "15",
            }
        line {
            x1: "9",
            y1: "9",
            x2: "15",
            y2: "15",
        }
}
    }
}

/// Written inline at 4 sites before it had a name
/// (`components/live/player.rs` first).
#[component]
pub fn WarningTriangleAltIcon(props: IconProps) -> Element {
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
                d: "M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z",
            }
    }
    }
}

/// Written inline at 3 sites before it had a name
/// (`components/calendar/event_card.rs` first).
#[component]
pub fn CalendarDaysIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            stroke_width: "1.5",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                d: "M6.75 3v2.25M17.25 3v2.25M3 18.75V7.5a2.25 2.25 0 012.25-2.25h13.5A2.25 2.25 0 0121 7.5v11.25m-18 0A2.25 2.25 0 005.25 21h13.5A2.25 2.25 0 0021 18.75m-18 0v-7.5A2.25 2.25 0 015.25 9h13.5A2.25 2.25 0 0121 11.25v7.5",
            }
    }
    }
}

/// Written inline at 3 sites before it had a name
/// (`components/live/mini_stream_card.rs` first).
#[component]
pub fn CheckCircleSolidIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "currentColor",
            view_box: "0 0 20 20",
            path {
                fill_rule: "evenodd",
                d: "M10 18a8 8 0 100-16 8 8 0 000 16zm3.707-9.293a1 1 0 00-1.414-1.414L9 10.586 7.707 9.293a1 1 0 00-1.414 1.414l2 2a1 1 0 001.414 0l4-4z",
                clip_rule: "evenodd",
            }
    }
    }
}

/// Written inline at 3 sites before it had a name
/// (`routes/pin/home.rs` first).
#[component]
pub fn MagnifierAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            circle { cx: "11", cy: "11", r: "8" }
            line {
                x1: "21",
                y1: "21",
                x2: "16.65",
                y2: "16.65",
            }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/board/pin_menu.rs` first).
#[component]
pub fn WarningTriangleAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            view_box: "0 0 24 24",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z",
            }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/live/mini_stream_card.rs` first).
#[component]
pub fn MiniStreamCardIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M15 12a3 3 0 11-6 0 3 3 0 016 0z",
            }
        path {
            stroke_linecap: "round",
            stroke_linejoin: "round",
            stroke_width: "2",
            d: "M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z",
        }
}
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/poll/timer.rs` first).
#[component]
pub fn TimerAltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            path {
                stroke_linecap: "round",
                stroke_linejoin: "round",
                stroke_width: "2",
                d: "M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z",
            }
    }
    }
}

#[component]
pub fn DismissIcon(props: IconProps) -> Element {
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
            line { x1: "15", y1: "9", x2: "9", y2: "15" }
            line { x1: "9", y1: "9", x2: "15", y2: "15" }
        }
    }
}

#[component]
pub fn Rewind15Icon(props: IconProps) -> Element {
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
            path { d: "M11 17a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1h3a1 1 0 0 1 1 1v1" }
            path { d: "m14 12 3-3v6" }
            path { d: "M9 6.8V2m-2 0v4.8" }
            path { d: "M4 7a8 8 0 0 1 8-1" }
            path { d: "M20 12a8 8 0 1 1-3-6.3" }
        }
    }
}

#[component]
pub fn LoaderIcon(props: IconProps) -> Element {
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
            line { x1: "12", y1: "2", x2: "12", y2: "6" }
            line { x1: "12", y1: "18", x2: "12", y2: "22" }
            line { x1: "4.93", y1: "4.93", x2: "7.76", y2: "7.76" }
            line { x1: "16.24", y1: "16.24", x2: "19.07", y2: "19.07" }
            line { x1: "2", y1: "12", x2: "6", y2: "12" }
            line { x1: "18", y1: "12", x2: "22", y2: "12" }
            line { x1: "4.93", y1: "19.07", x2: "7.76", y2: "16.24" }
            line { x1: "16.24", y1: "7.76", x2: "19.07", y2: "4.93" }
        }
    }
}

/// Mastodon/Fediverse icon (ActivityPub protocol)
#[component]
pub fn MastodonIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "currentColor",
            path { d: "M21.327 8.566c0-4.339-2.843-5.61-2.843-5.61-1.433-.658-3.894-.935-6.451-.956h-.063c-2.557.021-5.016.298-6.45.956 0 0-2.843 1.272-2.843 5.61 0 .993-.019 2.181.012 3.441.103 4.243.778 8.425 4.701 9.463 1.809.479 3.362.579 4.612.51 2.268-.126 3.541-.809 3.541-.809l-.075-1.646s-1.621.511-3.441.449c-1.804-.062-3.707-.194-3.999-2.409a4.523 4.523 0 0 1-.04-.621s1.77.433 4.014.536c1.372.063 2.658-.08 3.965-.236 2.506-.299 4.688-1.843 4.962-3.254.434-2.223.398-5.424.398-5.424zm-3.353 5.59h-2.081V9.057c0-1.075-.452-1.62-1.357-1.62-1 0-1.501.647-1.501 1.927v2.791h-2.069V9.364c0-1.28-.501-1.927-1.502-1.927-.905 0-1.357.546-1.357 1.62v5.099H6.026V8.903c0-1.074.273-1.927.823-2.558.566-.631 1.307-.955 2.228-.955 1.065 0 1.872.41 2.405 1.228l.518.869.519-.869c.533-.818 1.34-1.228 2.405-1.228.92 0 1.662.324 2.228.955.549.631.822 1.484.822 2.558v5.253z" }
        }
    }
}

/// Bluesky icon (AT Protocol)
#[component]
pub fn BlueskyIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "currentColor",
            path { d: "M12 10.8c-1.087-2.114-4.046-6.053-6.798-7.995C2.566.944 1.561 1.266.902 1.565.139 1.908 0 3.08 0 3.768c0 .69.378 5.65.624 6.479.815 2.736 3.713 3.66 6.383 3.364.136-.02.275-.039.415-.056-.138.022-.276.04-.415.056-3.912.58-7.387 2.005-2.83 7.078 5.013 5.19 6.87-1.113 7.823-4.308.953 3.195 2.05 9.271 7.733 4.308 4.267-4.308 1.172-6.498-2.74-7.078a8.741 8.741 0 0 1-.415-.056c.14.017.279.036.415.056 2.67.297 5.568-.628 6.383-3.364.246-.828.624-5.79.624-6.478 0-.69-.139-1.861-.902-2.206-.659-.298-1.664-.62-4.3 1.24C16.046 4.748 13.087 8.687 12 10.8Z" }
        }
    }
}

/// RSS feed icon
#[component]
pub fn RssIcon(props: IconProps) -> Element {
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
            path { d: "M4 11a9 9 0 0 1 9 9" }
            path { d: "M4 4a16 16 0 0 1 16 16" }
            circle { cx: "5", cy: "19", r: "1" }
        }
    }
}

/// Printer icon - for print to PDF
#[component]
pub fn PrinterIcon(props: IconProps) -> Element {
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
            polyline { points: "6 9 6 2 18 2 18 9" }
            path { d: "M6 18H4a2 2 0 0 1-2-2v-5a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2h-2" }
            rect {
                width: "12",
                height: "8",
                x: "6",
                y: "14",
            }
        }
    }
}

/// Nostr.blue mini logo - small "N" in blue circle for minicard previews
#[component]
pub fn NostrBlueMiniLogo(#[props(default = "w-3 h-3".to_string())] class: String) -> Element {
    rsx! {
        svg {
            class: "{class} opacity-50 hover:opacity-100 cursor-pointer transition-opacity",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            view_box: "0 0 100 100",
            circle {
                cx: "50",
                cy: "50",
                r: "50",
                fill: "#3b82f6",
            }
            text {
                x: "50",
                y: "70",
                font_family: "Arial, sans-serif",
                font_size: "60",
                font_weight: "bold",
                fill: "#fff",
                text_anchor: "middle",
                "N"
            }
        }
    }
}

/// Vertical video / verts icon (tall phone with play button)
#[component]
pub fn VertsIcon(props: IconProps) -> Element {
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
            rect { x: "6", y: "2", width: "12", height: "20", rx: "2", ry: "2" }
            polygon { points: "10,8 16,12 10,16", fill: "currentColor", stroke: "none" }
        }
    }
}

/// Poll icon (grid/table layout)
#[component]
pub fn PollIcon(props: IconProps) -> Element {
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
            rect {
                x: "3",
                y: "3",
                width: "18",
                height: "18",
                rx: "2",
            }
            line {
                x1: "3",
                y1: "9",
                x2: "21",
                y2: "9",
            }
            line {
                x1: "9",
                y1: "21",
                x2: "9",
                y2: "9",
            }
        }
    }
}

/// Trending up icon (chart with upward arrow)
#[component]
pub fn TrendingUpIcon(props: IconProps) -> Element {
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
            polyline { points: "23 6 13.5 15.5 8.5 10.5 1 18" }
            polyline { points: "17 6 23 6 23 12" }
        }
    }
}

/// Book icon (closed book with bookmark)
#[component]
pub fn BookIcon(props: IconProps) -> Element {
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
            path { d: "M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H20v20H6.5a2.5 2.5 0 0 1 0-5H20" }
            path { d: "M8 7h6" }
            path { d: "M8 11h8" }
        }
    }
}

/// Cloud icon (for Blossom storage)
#[component]
pub fn CloudIcon(props: IconProps) -> Element {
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
            path { d: "M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z" }
        }
    }
}

/// Bible icon (book with cross)
#[component]
pub fn BibleIcon(props: IconProps) -> Element {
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
            path { d: "M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H20v20H6.5a2.5 2.5 0 0 1 0-5H20" }
            path { d: "M12 7v6" }
            path { d: "M9 10h6" }
        }
    }
}

/// Quran icon (crescent moon and star)
#[component]
pub fn QuranIcon(props: IconProps) -> Element {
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
            path { d: "M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" }
            path { d: "M19 3l-1.5 2.5L20 7.5 17 8l1.5 3L16 10l1 3-3-1.5L15.5 14l-2.5-1.5" }
        }
    }
}

#[component]
pub fn TwitterIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "currentColor",
            path { d: "M18.244 2.25h3.308l-7.227 8.26 8.502 11.24H16.17l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z" }
        }
    }
}

#[component]
pub fn PhoneOffIcon(props: IconProps) -> Element {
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
            path { d: "M10.68 13.31a16 16 0 0 0 3.41 2.6l1.27-1.27a2 2 0 0 1 2.11-.45 12.84 12.84 0 0 0 2.81.7 2 2 0 0 1 1.72 2v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72 12.84 12.84 0 0 0 .7 2.81 2 2 0 0 1-.45 2.11L8.09 9.91" }
            line { x1: "1", y1: "1", x2: "23", y2: "23" }
        }
    }
}

#[component]
pub fn PhoneCallIcon(props: IconProps) -> Element {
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
            path { d: "M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72 12.84 12.84 0 0 0 .7 2.81 2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 2.31 2.51" }
            path { d: "M14.05 2a10 10 0 0 1 8 8" }
            path { d: "M14.05 6A6 6 0 0 1 18 10" }
        }
    }
}

#[component]
pub fn CloudSunIcon(props: IconProps) -> Element {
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
            path { d: "M12 2v2" }
            path { d: "m4.93 4.93 1.41 1.41" }
            path { d: "M20 12h2" }
            path { d: "M19.07 4.93l-1.41 1.41" }
            path { d: "M15.947 12.65a4 4 0 0 0-5.925-4.128" }
            path { d: "M13 22H7a5 5 0 1 1 4.9-6H13a3 3 0 0 1 0 6Z" }
        }
    }
}

#[component]
pub fn ThermometerIcon(props: IconProps) -> Element {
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
            path { d: "M14 4v10.54a4 4 0 1 1-4 0V4a2 2 0 0 1 4 0Z" }
        }
    }
}

#[component]
pub fn DropletIcon(props: IconProps) -> Element {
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
            path { d: "M12 22a7 7 0 0 0 7-7c0-2-1-3.9-3-5.5s-3.5-4-4-6.5c-.5 2.5-2 4.9-4 6.5C6 11.1 5 13 5 15a7 7 0 0 0 7 7z" }
        }
    }
}

#[component]
pub fn WindIcon(props: IconProps) -> Element {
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
            path { d: "M17.7 7.7a2.5 2.5 0 1 1 1.8 4.3H2" }
            path { d: "M9.6 4.6A2 2 0 1 1 11 8H2" }
            path { d: "M12.6 19.4A2 2 0 1 0 14 16H2" }
        }
    }
}

/// A nest — a live audio room: its levels, as an equalizer. (It used to be
/// a copy of the sun.)
#[component]
pub fn NestIcon(props: IconProps) -> Element {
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
            path { d: "M2 10v3" }
            path { d: "M6 6v11" }
            path { d: "M10 3v18" }
            path { d: "M14 8v7" }
            path { d: "M18 5v13" }
            path { d: "M22 10v3" }
        }
    }
}

#[component]
pub fn SunIcon(props: IconProps) -> Element {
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
            circle { cx: "12", cy: "12", r: "4" }
            path { d: "M12 2v2" }
            path { d: "M12 20v2" }
            path { d: "m4.93 4.93 1.41 1.41" }
            path { d: "m17.66 17.66 1.41 1.41" }
            path { d: "M2 12h2" }
            path { d: "M20 12h2" }
            path { d: "m6.34 17.66-1.41 1.41" }
            path { d: "m19.07 4.93-1.41 1.41" }
        }
    }
}

#[component]
pub fn SunriseIcon(props: IconProps) -> Element {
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
            path { d: "M12 2v8" }
            path { d: "m4.93 10.93 1.41 1.41" }
            path { d: "m19.07 10.93-1.41 1.41" }
            path { d: "M2 18h20" }
            path { d: "M5 15a7 7 0 0 1 14 0" }
        }
    }
}

#[component]
pub fn SunsetIcon(props: IconProps) -> Element {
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
            path { d: "M12 10V2" }
            path { d: "m4.93 10.93 1.41 1.41" }
            path { d: "m19.07 10.93-1.41 1.41" }
            path { d: "M2 18h20" }
            path { d: "M5 15a7 7 0 0 1 14 0" }
        }
    }
}

#[component]
pub fn MoonIcon(props: IconProps) -> Element {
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
            path { d: "M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" }
        }
    }
}

#[component]
pub fn GaugeIcon(props: IconProps) -> Element {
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
            path { d: "M12 12m-10 0a10 10 0 1 0 20 0a10 10 0 1 0-20 0" }
            path { d: "M12 12m-3 0a3 3 0 1 0 6 0a3 3 0 1 0-6 0" }
            path { d: "M12 9v-6" }
        }
    }
}

#[component]
pub fn GamepadIcon(props: IconProps) -> Element {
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
            line { x1: "6", y1: "12", x2: "10", y2: "12" }
            line { x1: "8", y1: "10", x2: "8", y2: "14" }
            line { x1: "15", y1: "13", x2: "15.01", y2: "13" }
            line { x1: "18", y1: "11", x2: "18.01", y2: "11" }
            path { d: "M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.544-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z" }
        }
    }
}

#[component]
pub fn RunIcon(props: IconProps) -> Element {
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
            circle { cx: "14", cy: "4.5", r: "2" }
            path { d: "m13.5 8-2.6 4.3 3.9 2.7-1.3 6" }
            path { d: "m10.9 12.3-3.6 3.2L4.5 20" }
            path { d: "m12.9 9.2 3.3 1.7 3-.4" }
            path { d: "m12.2 9.8-3.2.7-2.4-1.2" }
        }
    }
}

#[component]
pub fn WalkIcon(props: IconProps) -> Element {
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
            circle { cx: "13", cy: "4", r: "2" }
            path { d: "M13 7v5l2 3v6" }
            path { d: "m13 12-2.5 4-1 5" }
            path { d: "m13.6 8.4 3.1 2.6 2.1.3" }
            path { d: "m12.5 9-3 1.2-2.2-.9" }
        }
    }
}

#[component]
pub fn BikeIcon(props: IconProps) -> Element {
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
            circle { cx: "5.5", cy: "17.5", r: "3.5" }
            circle { cx: "18.5", cy: "17.5", r: "3.5" }
            circle { cx: "15.5", cy: "4.5", r: "1.5" }
            path { d: "m6.5 17.5 4-7h5l4 7" }
            path { d: "m10.5 10.5 4.8-4.9 3 .4" }
            path { d: "m12.5 17.5 3.2-7" }
        }
    }
}

#[component]
pub fn MountainIcon(props: IconProps) -> Element {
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
            path { d: "m8 3 4 8 5-5 5 15H2L8 3z" }
        }
    }
}

#[component]
pub fn FlowerIcon(props: IconProps) -> Element {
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
            circle { cx: "12", cy: "12", r: "2.5" }
            path { d: "M12 9.5C10.5 8 10.5 5 12 2c1.5 3 1.5 6 0 7.5z" }
            path { d: "M14.5 12c1.5-1.5 4.5-1.5 7.5 0-3 1.5-6 1.5-7.5 0z" }
            path { d: "M12 14.5c1.5 1.5 1.5 4.5 0 7.5-1.5-3-1.5-6 0-7.5z" }
            path { d: "M9.5 12c-1.5 1.5-4.5 1.5-7.5 0 3-1.5 6-1.5 7.5 0z" }
        }
    }
}

#[component]
pub fn UtensilsIcon(props: IconProps) -> Element {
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
            path { d: "M3 2v7c0 1.1.9 2 2 2h4a2 2 0 0 0 2-2V2" }
            path { d: "M7 2v20" }
            path { d: "M21 15V2a5 5 0 0 0-5 5v6c0 1.1.9 2 2 2h3zm0 0v7" }
        }
    }
}

#[component]
pub fn TimerIcon(props: IconProps) -> Element {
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
            line { x1: "10", y1: "2", x2: "14", y2: "2" }
            line { x1: "12", y1: "14", x2: "12", y2: "10" }
            circle { cx: "12", cy: "14", r: "8" }
        }
    }
}
