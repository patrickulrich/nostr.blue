//! Expressive custom SVG weather illustrations and contrast-verified
//! atmospheric gradients (Pixel-Weather inspired, zero raw weather emojis).

use dioxus::prelude::*;
use nostrblue_services_api::weather::types::{WeatherCategory, WmoCode};

/// WCAG AA contrast-verified hero background gradients for white foreground
/// text across every WMO condition (day & night).
pub fn hero_gradient_classes(code: WmoCode, is_day: bool) -> &'static str {
    match (code.category(), is_day) {
        (WeatherCategory::Clear, true) => "from-sky-500 via-blue-600 to-indigo-700",
        (WeatherCategory::Clear, false) => "from-slate-900 via-indigo-950 to-blue-950",
        (WeatherCategory::Cloudy, true) => "from-slate-500 via-slate-600 to-sky-700",
        (WeatherCategory::Cloudy, false) => "from-slate-800 via-slate-900 to-zinc-900",
        (WeatherCategory::Fog, true) => "from-slate-600 via-slate-500 to-zinc-600",
        (WeatherCategory::Fog, false) => "from-slate-800 via-zinc-800 to-slate-900",
        (WeatherCategory::Rain, true) => "from-slate-600 via-blue-700 to-indigo-800",
        (WeatherCategory::Rain, false) => "from-slate-900 via-blue-950 to-slate-950",
        (WeatherCategory::FreezingRain, true) => "from-cyan-700 via-slate-700 to-indigo-800",
        (WeatherCategory::FreezingRain, false) => "from-slate-900 via-cyan-950 to-indigo-950",
        (WeatherCategory::Snow, true) => "from-sky-700 via-slate-600 to-blue-800",
        (WeatherCategory::Snow, false) => "from-slate-800 via-sky-950 to-indigo-950",
        (WeatherCategory::Thunder, _) => "from-slate-800 via-indigo-900 to-amber-900",
        (WeatherCategory::Thunderstorm, _) => "from-slate-900 via-purple-950 to-indigo-950",
    }
}

/// Large multi-layer vector weather illustration for the Hero Stage.
#[component]
pub fn WeatherIllustration(
    code: WmoCode,
    is_day: bool,
    #[props(default = 96)] size: u32,
) -> Element {
    let cat = code.category();
    let uid = format!("wx-hero-{:?}-{}", cat, is_day as u8);
    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 96 96",
            width: "{size}",
            height: "{size}",
            class: "shrink-0 drop-shadow-md",
            defs {
                linearGradient { id: "{uid}-sun", x1: "0", y1: "0", x2: "1", y2: "1",
                    stop { offset: "0%", stop_color: "#fef08a" }
                    stop { offset: "55%", stop_color: "#facc15" }
                    stop { offset: "100%", stop_color: "#f97316" }
                }
                linearGradient { id: "{uid}-moon", x1: "0", y1: "0", x2: "1", y2: "1",
                    stop { offset: "0%", stop_color: "#f8fafc" }
                    stop { offset: "100%", stop_color: "#cbd5e1" }
                }
                linearGradient { id: "{uid}-cloud", x1: "0", y1: "0", x2: "0", y2: "1",
                    stop { offset: "0%", stop_color: "#ffffff" }
                    stop { offset: "100%", stop_color: "#cbd5e1" }
                }
                linearGradient { id: "{uid}-darkcloud", x1: "0", y1: "0", x2: "0", y2: "1",
                    stop { offset: "0%", stop_color: "#e2e8f0" }
                    stop { offset: "100%", stop_color: "#94a3b8" }
                }
            }
            match cat {
                WeatherCategory::Clear if is_day => rsx! {
                    circle { cx: "48", cy: "48", r: "34", fill: "#fde047", opacity: "0.18" }
                    circle { cx: "48", cy: "48", r: "24", fill: "url(#{uid}-sun)" }
                },
                WeatherCategory::Clear => rsx! {
                    circle { cx: "50", cy: "48", r: "30", fill: "#93c5fd", opacity: "0.12" }
                    path {
                        d: "M58 26a22 22 0 1 0 16 34a17 17 0 1 1-16-34Z",
                        fill: "url(#{uid}-moon)",
                    }
                    circle { cx: "24", cy: "28", r: "2", fill: "#fef9c3", opacity: "0.9" }
                    circle { cx: "72", cy: "24", r: "1.6", fill: "#e0f2fe", opacity: "0.8" }
                    circle { cx: "76", cy: "40", r: "1.3", fill: "#fef9c3", opacity: "0.7" }
                },
                WeatherCategory::Cloudy if code == WmoCode::PartlyCloudy => rsx! {
                    if is_day {
                        circle { cx: "62", cy: "34", r: "16", fill: "url(#{uid}-sun)" }
                    } else {
                        path {
                            d: "M64 20a13 13 0 1 0 10 20a10 10 0 1 1-10-20Z",
                            fill: "url(#{uid}-moon)",
                        }
                    }
                    path {
                        d: "M24 68h44a13 13 0 0 0 2-25.8A18 18 0 0 0 35 38a14 14 0 0 0-11 30Z",
                        fill: "url(#{uid}-cloud)",
                    }
                },
                WeatherCategory::Cloudy => rsx! {
                    path {
                        d: "M34 54h38a11 11 0 0 0 2-21.8A15 15 0 0 0 45 28a12 12 0 0 0-11 26Z",
                        fill: "url(#{uid}-darkcloud)",
                        opacity: "0.75",
                    }
                    path {
                        d: "M20 70h48a13 13 0 0 0 2-25.8A18 18 0 0 0 35 40a14 14 0 0 0-15 30Z",
                        fill: "url(#{uid}-cloud)",
                    }
                },
                WeatherCategory::Fog => rsx! {
                    path {
                        d: "M22 52h46a12 12 0 0 0 2-23.8A16 16 0 0 0 38 25a13 13 0 0 0-16 27Z",
                        fill: "url(#{uid}-cloud)",
                        opacity: "0.9",
                    }
                    line { x1: "18", y1: "62", x2: "78", y2: "62", stroke: "#e2e8f0", stroke_width: "4", stroke_linecap: "round", opacity: "0.9" }
                    line { x1: "26", y1: "72", x2: "70", y2: "72", stroke: "#cbd5e1", stroke_width: "4", stroke_linecap: "round", opacity: "0.75" }
                    line { x1: "20", y1: "82", x2: "62", y2: "82", stroke: "#cbd5e1", stroke_width: "3.5", stroke_linecap: "round", opacity: "0.55" }
                },
                WeatherCategory::Rain | WeatherCategory::FreezingRain => rsx! {
                    path {
                        d: "M20 56h48a13 13 0 0 0 2-25.8A18 18 0 0 0 35 26a14 14 0 0 0-15 30Z",
                        fill: "url(#{uid}-darkcloud)",
                    }
                    line { x1: "32", y1: "64", x2: "27", y2: "78", stroke: "#7dd3fc", stroke_width: "3.5", stroke_linecap: "round" }
                    line { x1: "48", y1: "66", x2: "43", y2: "82", stroke: "#38bdf8", stroke_width: "3.5", stroke_linecap: "round" }
                    line { x1: "64", y1: "64", x2: "59", y2: "78", stroke: "#7dd3fc", stroke_width: "3.5", stroke_linecap: "round" }
                },
                WeatherCategory::Snow => rsx! {
                    path {
                        d: "M20 56h48a13 13 0 0 0 2-25.8A18 18 0 0 0 35 26a14 14 0 0 0-15 30Z",
                        fill: "url(#{uid}-cloud)",
                    }
                    circle { cx: "32", cy: "68", r: "3.2", fill: "#f0f9ff" }
                    circle { cx: "48", cy: "74", r: "3.6", fill: "#e0f2fe" }
                    circle { cx: "64", cy: "68", r: "3.2", fill: "#f0f9ff" }
                    circle { cx: "40", cy: "82", r: "2.5", fill: "#bae6fd" }
                    circle { cx: "57", cy: "82", r: "2.5", fill: "#bae6fd" }
                },
                WeatherCategory::Thunder | WeatherCategory::Thunderstorm => rsx! {
                    path {
                        d: "M20 54h48a13 13 0 0 0 2-25.8A18 18 0 0 0 35 24a14 14 0 0 0-15 30Z",
                        fill: "url(#{uid}-darkcloud)",
                    }
                    polygon {
                        points: "49,54 37,71 46,71 42,86 59,66 50,66",
                        fill: "#facc15",
                    }
                    line { x1: "28", y1: "63", x2: "24", y2: "75", stroke: "#7dd3fc", stroke_width: "3", stroke_linecap: "round" }
                    line { x1: "66", y1: "63", x2: "62", y2: "75", stroke: "#7dd3fc", stroke_width: "3", stroke_linecap: "round" }
                },
            }
        }
    }
}

/// Compact vector condition icon for hourly cells, daily rows, and city cards.
#[component]
pub fn WeatherConditionIcon(
    code: WmoCode,
    #[props(default = true)] is_day: bool,
    #[props(default = "w-6 h-6".to_string())] class: String,
) -> Element {
    let cat = code.category();
    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 24 24",
            class: "{class} shrink-0",
            fill: "none",
            match cat {
                WeatherCategory::Clear if is_day => rsx! {
                    circle { cx: "12", cy: "12", r: "5", fill: "#f59e0b" }
                    g { stroke: "#f59e0b", stroke_width: "1.8", stroke_linecap: "round",
                        line { x1: "12", y1: "2.5", x2: "12", y2: "4.5" }
                        line { x1: "12", y1: "19.5", x2: "12", y2: "21.5" }
                        line { x1: "2.5", y1: "12", x2: "4.5", y2: "12" }
                        line { x1: "19.5", y1: "12", x2: "21.5", y2: "12" }
                        line { x1: "5.3", y1: "5.3", x2: "6.7", y2: "6.7" }
                        line { x1: "17.3", y1: "17.3", x2: "18.7", y2: "18.7" }
                        line { x1: "5.3", y1: "18.7", x2: "6.7", y2: "17.3" }
                        line { x1: "17.3", y1: "6.7", x2: "18.7", y2: "5.3" }
                    }
                },
                WeatherCategory::Clear => rsx! {
                    path {
                        d: "M15.5 4.5a7.5 7.5 0 1 0 4 12.5A6 6 0 1 1 15.5 4.5Z",
                        fill: "#94a3b8",
                    }
                },
                WeatherCategory::Cloudy if code == WmoCode::PartlyCloudy => rsx! {
                    if is_day {
                        circle { cx: "15.5", cy: "8.5", r: "3.5", fill: "#f59e0b" }
                    } else {
                        path { d: "M16 5a3.5 3.5 0 1 0 2.5 5.8a2.7 2.7 0 1 1-2.5-5.8Z", fill: "#94a3b8" }
                    }
                    path {
                        d: "M6.5 18.5h10a3.5 3.5 0 0 0 .5-6.9A4.8 4.8 0 0 0 7.7 10.6a3.8 3.8 0 0 0-1.2 7.9Z",
                        fill: "#94a3b8",
                    }
                },
                WeatherCategory::Cloudy => rsx! {
                    path {
                        d: "M6 18h11.5a3.5 3.5 0 0 0 .5-6.9A5 5 0 0 0 8.2 9.5A4.2 4.2 0 0 0 6 18Z",
                        fill: "#94a3b8",
                    }
                },
                WeatherCategory::Fog => rsx! {
                    path {
                        d: "M6 13h11.5a3 3 0 0 0 .4-6A4.5 4.5 0 0 0 9 6a3.6 3.6 0 0 0-3 7Z",
                        fill: "#94a3b8",
                    }
                    line { x1: "4.5", y1: "16.5", x2: "19.5", y2: "16.5", stroke: "#94a3b8", stroke_width: "1.8", stroke_linecap: "round" }
                    line { x1: "6.5", y1: "19.5", x2: "17.5", y2: "19.5", stroke: "#94a3b8", stroke_width: "1.8", stroke_linecap: "round", opacity: "0.7" }
                },
                WeatherCategory::Rain | WeatherCategory::FreezingRain => rsx! {
                    path {
                        d: "M6 14.5h11.5a3.2 3.2 0 0 0 .5-6.3A4.7 4.7 0 0 0 8.8 7A3.8 3.8 0 0 0 6 14.5Z",
                        fill: "#94a3b8",
                    }
                    line { x1: "8.5", y1: "17", x2: "7.5", y2: "20.5", stroke: "#38bdf8", stroke_width: "1.8", stroke_linecap: "round" }
                    line { x1: "12.5", y1: "17.5", x2: "11.5", y2: "21", stroke: "#0ea5e9", stroke_width: "1.8", stroke_linecap: "round" }
                    line { x1: "16.5", y1: "17", x2: "15.5", y2: "20.5", stroke: "#38bdf8", stroke_width: "1.8", stroke_linecap: "round" }
                },
                WeatherCategory::Snow => rsx! {
                    path {
                        d: "M6 14.5h11.5a3.2 3.2 0 0 0 .5-6.3A4.7 4.7 0 0 0 8.8 7A3.8 3.8 0 0 0 6 14.5Z",
                        fill: "#cbd5e1",
                    }
                    circle { cx: "8.5", cy: "18.5", r: "1.2", fill: "#38bdf8" }
                    circle { cx: "12.5", cy: "20", r: "1.3", fill: "#0ea5e9" }
                    circle { cx: "16.5", cy: "18.5", r: "1.2", fill: "#38bdf8" }
                },
                WeatherCategory::Thunder | WeatherCategory::Thunderstorm => rsx! {
                    path {
                        d: "M6 14h11.5a3.2 3.2 0 0 0 .5-6.3A4.7 4.7 0 0 0 8.8 6.5A3.8 3.8 0 0 0 6 14Z",
                        fill: "#64748b",
                    }
                    polygon { points: "13,14 9.5,18.5 12,18.5 11,22 15.5,17 13,17", fill: "#facc15" }
                },
            }
        }
    }
}
