use super::IconProps;
use dioxus::prelude::*;

#[component]
pub fn VideoIcon(props: IconProps) -> Element {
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
            path { d: "m16 13 5.223 3.482a.5.5 0 0 0 .777-.416V7.87a.5.5 0 0 0-.752-.432L16 10.5" }
            rect {
                x: "2",
                y: "6",
                width: "14",
                height: "12",
                rx: "2",
            }
        }
    }
}

#[component]
pub fn MusicIcon(props: IconProps) -> Element {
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
            path { d: "M9 18V5l12-2v13" }
            circle { cx: "6", cy: "18", r: "3" }
            circle { cx: "18", cy: "16", r: "3" }
        }
    }
}

#[component]
pub fn CameraIcon(props: IconProps) -> Element {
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
            path { d: "M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3z" }
            circle { cx: "12", cy: "13", r: "3" }
        }
    }
}

#[component]
pub fn Repeat2Icon(props: IconProps) -> Element {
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
            path { d: "m2 9 3-3 3 3" }
            path { d: "M13 18H7a2 2 0 0 1-2-2V6" }
            path { d: "m22 15-3 3-3-3" }
            path { d: "M11 6h6a2 2 0 0 1 2 2v10" }
        }
    }
}

#[component]
pub fn VolumeIcon(props: IconProps) -> Element {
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
            polygon { points: "11 5 6 9 2 9 2 15 6 15 11 19 11 5" }
            path { d: "M15.54 8.46a5 5 0 0 1 0 7.07" }
            path { d: "M19.07 4.93a10 10 0 0 1 0 14.14" }
        }
    }
}

#[component]
pub fn PlayIcon(props: IconProps) -> Element {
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
            polygon { points: "5 3 19 12 5 21 5 3" }
        }
    }
}

#[component]
pub fn DiscIcon(props: IconProps) -> Element {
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
            circle { cx: "12", cy: "12", r: "3" }
        }
    }
}

#[component]
pub fn FileVideoIcon(props: IconProps) -> Element {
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
            path { d: "M14.5 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7.5L14.5 2z" }
            polyline { points: "14 2 14 8 20 8" }
            path { d: "m10 15.5 4 2.5v-6l-4 2.5" }
        }
    }
}

/// Written inline at 5 sites before it had a name
/// (`components/music/album_card.rs`, the cover card, first).
#[component]
pub fn PlayTriangleAltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "currentColor",
            view_box: "0 0 24 24",
            path { d: "M8 5v14l11-7z" }
        }
    }
}

/// Written inline at 3 sites before it had a name
/// (`components/calendar/event_card.rs` first).
#[component]
pub fn VideoCameraAltIcon(props: IconProps) -> Element {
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
                d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z",
            }
    }
    }
}

/// Written inline at 3 sites before it had a name
/// (`components/live/mini_stream_card.rs` first).
#[component]
pub fn VideoCameraAlt2Icon(props: IconProps) -> Element {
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
                d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z",
            }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/markdown_toolbar.rs` first).
#[component]
pub fn ImageAltIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            view_box: "0 0 24 24",
            rect {
                x: "3",
                y: "3",
                width: "18",
                height: "18",
                rx: "2",
                ry: "2",
            }
        circle { cx: "8.5", cy: "8.5", r: "1.5" }
        polyline { points: "21 15 16 10 5 21" }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/music/playlist_card.rs` first).
#[component]
pub fn MusicNotesAltIcon(props: IconProps) -> Element {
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
                d: "M9 19V6l12-3v13M9 19c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zm12-3c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zM9 10l12-3",
            }
    }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/rich_content/embeds.rs` first).
#[component]
pub fn PlayTriangleAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            fill: "currentColor",
            view_box: "0 0 24 24",
            path { d: "M8 5v14l11-7z" }
        }
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/threaded_comment.rs` first).
#[component]
pub fn PauseBarsIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            view_box: "0 0 24 24",
            fill: "currentColor",
            rect {
                x: "6",
                y: "4",
                width: "4",
                height: "16",
            }
        rect {
            x: "14",
            y: "4",
            width: "4",
            height: "16",
        }
}
    }
}

/// Written inline at 2 sites before it had a name
/// (`components/threaded_comment.rs` first).
#[component]
pub fn PlaySolidIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            view_box: "0 0 24 24",
            fill: "currentColor",
            polygon { points: "8,5 19,12 8,19" }
        }
    }
}

/// Written inline at 2 sites before it had a name
/// (`routes/blossom/blossom_home.rs` first).
#[component]
pub fn ImageAlt2Icon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            fill: "none",
            view_box: "0 0 24 24",
            stroke: "currentColor",
            stroke_width: "2",
            path { d: "M4 16l4.586-4.586a2 2 0 012.828 0L16 16m-2-2l1.586-1.586a2 2 0 012.828 0L20 14m-6-6h.01M6 20h12a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v12a2 2 0 002 2z" }
        }
    }
}

/// Written inline at 2 sites before it had a name
/// (`routes/music/music_home.rs` first).
#[component]
pub fn MusicNotesAlt2Icon(props: IconProps) -> Element {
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
                d: "M9 19V6l12-3v13M9 19c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zm12-3c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zM9 10l12-3",
            }
    }
    }
}

#[component]
pub fn PauseIcon(props: IconProps) -> Element {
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
            rect { x: "6", y: "4", width: "4", height: "16" }
            rect { x: "14", y: "4", width: "4", height: "16" }
        }
    }
}

#[component]
pub fn RepeatOneIcon(props: IconProps) -> Element {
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
            polyline { points: "17 1 21 5 17 9" }
            path { d: "M3 11V9a4 4 0 0 1 4-4h14" }
            polyline { points: "7 23 3 19 7 15" }
            path { d: "M21 13v2a4 4 0 0 1-4 4H3" }
            text {
                x: "12",
                y: "16",
                text_anchor: "middle",
                font_size: "10",
                fill: "currentColor",
                stroke: "none",
                "1"
            }
        }
    }
}

#[component]
pub fn ShuffleIcon(props: IconProps) -> Element {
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
            polyline { points: "16 3 21 3 21 8" }
            line { x1: "4", y1: "20", x2: "21", y2: "3" }
            polyline { points: "21 16 21 21 16 21" }
            line { x1: "15", y1: "15", x2: "21", y2: "21" }
            line { x1: "4", y1: "4", x2: "9", y2: "9" }
        }
    }
}

#[component]
pub fn PodcastIcon(props: IconProps) -> Element {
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
            circle { cx: "12", cy: "11", r: "1" }
            path { d: "M11 17a1 1 0 0 1 2 0c0 .5-.34 3-.5 4.5a.5.5 0 0 1-1 0c-.16-1.5-.5-4-.5-4.5Z" }
            path { d: "M8 14a5 5 0 1 1 8 0" }
            path { d: "M17 18.5a9 9 0 1 0-10 0" }
        }
    }
}

#[component]
pub fn FilmIcon(props: IconProps) -> Element {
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
            rect { x: "2", y: "2", width: "20", height: "20", rx: "2.18", ry: "2.18" }
            line { x1: "7", y1: "2", x2: "7", y2: "22" }
            line { x1: "17", y1: "2", x2: "17", y2: "22" }
            line { x1: "2", y1: "12", x2: "22", y2: "12" }
            line { x1: "2", y1: "7", x2: "7", y2: "7" }
            line { x1: "2", y1: "17", x2: "7", y2: "17" }
            line { x1: "17", y1: "17", x2: "22", y2: "17" }
            line { x1: "17", y1: "7", x2: "22", y2: "7" }
        }
    }
}

/// Live video icon (video camera with recording indicator)
#[component]
pub fn LiveVideoIcon(props: IconProps) -> Element {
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
            path { d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z" }
        }
    }
}

/// Microphone icon (for voice messages and podcasts)
#[component]
pub fn MicrophoneIcon(props: IconProps) -> Element {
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
            path { d: "M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" }
            path { d: "M19 10v2a7 7 0 0 1-14 0v-2" }
            line {
                x1: "12",
                x2: "12",
                y1: "19",
                y2: "22",
            }
        }
    }
}

/// Radio/broadcast icon (signal waves)
#[component]
pub fn RadioIcon(props: IconProps) -> Element {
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
            path { d: "M4.9 19.1C1 15.2 1 8.8 4.9 4.9" }
            path { d: "M7.8 16.2c-2.3-2.3-2.3-6.1 0-8.5" }
            circle { cx: "12", cy: "12", r: "2" }
            path { d: "M16.2 7.8c2.3 2.3 2.3 6.1 0 8.5" }
            path { d: "M19.1 4.9C23 8.8 23 15.1 19.1 19" }
        }
    }
}

#[component]
pub fn TelegramIcon(props: IconProps) -> Element {
    rsx! {
        svg {
            class: "{props.class}",
            "aria-hidden": "true",
            xmlns: "http://www.w3.org/2000/svg",
            width: "24",
            height: "24",
            view_box: "0 0 24 24",
            fill: "currentColor",
            path { d: "M11.944 0A12 12 0 0 0 0 12a12 12 0 0 0 12 12 12 12 0 0 0 12-12A12 12 0 0 0 12 0a12 12 0 0 0-.056 0zm4.962 7.224c.1-.002.321.023.465.14a.506.506 0 0 1 .171.325c.016.093.036.306.02.472-.18 1.898-.962 6.502-1.36 8.627-.168.9-.499 1.201-.82 1.23-.696.065-1.225-.46-1.9-.902-1.056-.693-1.653-1.124-2.678-1.8-1.185-.78-.417-1.21.258-1.91.177-.184 3.247-2.977 3.307-3.23.007-.032.014-.15-.056-.212s-.174-.041-.249-.024c-.106.024-1.793 1.14-5.061 3.345-.479.33-.913.49-1.302.48-.428-.008-1.252-.241-1.865-.44-.752-.245-1.349-.374-1.297-.789.027-.216.325-.437.893-.663 3.498-1.524 5.83-2.529 6.998-3.014 3.332-1.386 4.025-1.627 4.476-1.635z" }
        }
    }
}

#[component]
pub fn MicrophoneOffIcon(props: IconProps) -> Element {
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
            line { x1: "2", y1: "2", x2: "22", y2: "22" }
            path { d: "M18.89 13.23A7.12 7.12 0 0 0 19 12v-2" }
            path { d: "M5 10v2a7 7 0 0 0 12 5" }
            path { d: "M15 9.34V5a3 3 0 0 0-5.94-.6" }
            path { d: "M12 19v3" }
        }
    }
}

#[component]
pub fn WavesIcon(props: IconProps) -> Element {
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
            path { d: "M2 6c.6.5 1.2 1 2.5 1C7 7 7 5 9.5 5c2.6 0 2.4 2 5 2 2.5 0 2.5-2 5-2 1.3 0 1.9.5 2.5 1" }
            path { d: "M2 12c.6.5 1.2 1 2.5 1 2.5 0 2.5-2 5-2 2.6 0 2.4 2 5 2 2.5 0 2.5-2 5-2 1.3 0 1.9.5 2.5 1" }
            path { d: "M2 18c.6.5 1.2 1 2.5 1 2.5 0 2.5-2 5-2 2.6 0 2.4 2 5 2 2.5 0 2.5-2 5-2 1.3 0 1.9.5 2.5 1" }
        }
    }
}
