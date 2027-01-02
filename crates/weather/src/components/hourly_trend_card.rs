use std::rc::Rc;

use dioxus::html::geometry::PixelsVector2D;
use dioxus::html::ScrollBehavior;
use dioxus::prelude::*;
use nostrblue_services_api::weather::types::HourlyForecast;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::{color_scales, SvgLineChart};
use crate::components::weather_illustrations::WeatherConditionIcon;
use crate::stores::weather_settings::{format_iso_hour, WEATHER_SETTINGS};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HourlyTab {
    Ribbon,
    Temperature,
    Precipitation,
    Wind,
    Humidity,
    UV,
    Pressure,
}

#[component]
pub fn HourlyTrendCard(hourly: Vec<HourlyForecast>) -> Element {
    let mut active_tab = use_signal(|| HourlyTab::Ribbon);
    let mut ribbon_el: Signal<Option<Rc<MountedData>>> = use_signal(|| None);
    let settings = WEATHER_SETTINGS.read();

    let display: &[HourlyForecast] = &hourly[..hourly.len().min(36)];
    if display.is_empty() {
        return rsx! {};
    }

    let scroll_ribbon = move |delta_x: f64| {
        if let Some(el) = ribbon_el.peek().clone() {
            spawn(async move {
                if let Ok(offset) = el.get_scroll_offset().await {
                    let next_x = (offset.x + delta_x).max(0.0);
                    let _ = el
                        .scroll(PixelsVector2D::new(next_x, offset.y), ScrollBehavior::Smooth)
                        .await;
                }
            });
        }
    };

    let tab = *active_tab.read();

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
            div { class: "flex items-center justify-between gap-2 mb-3",
                div { class: "flex items-center gap-2",
                    nostrblue_icons::ClockOutlineIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    span { class: "text-sm font-semibold text-foreground", "Hourly forecast" }
                }
                if tab == HourlyTab::Ribbon {
                    div { class: "hidden sm:flex items-center gap-1",
                        button {
                            r#type: "button",
                            aria_label: "Scroll hourly left",
                            class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| scroll_ribbon(-260.0),
                            nostrblue_icons::ChevronLeftAltIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Scroll hourly right",
                            class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| scroll_ribbon(260.0),
                            nostrblue_icons::ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            div { class: "flex gap-1.5 mb-3 overflow-x-auto scrollbar-hide",
                for (t, label) in [
                    (HourlyTab::Ribbon, "Overview"),
                    (HourlyTab::Temperature, "Temp"),
                    (HourlyTab::Precipitation, "Precip"),
                    (HourlyTab::Wind, "Wind"),
                    (HourlyTab::Humidity, "Humidity"),
                    (HourlyTab::UV, "UV"),
                    (HourlyTab::Pressure, "Pressure"),
                ] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        class: if t == tab {
                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer"
                        },
                        onclick: move |_| active_tab.set(t),
                        "{label}"
                    }
                }
            }

            if tab == HourlyTab::Ribbon {
                div {
                    class: "flex gap-2 overflow-x-auto scrollbar-hide pb-1 snap-x",
                    onmounted: move |evt| ribbon_el.set(Some(evt.data())),
                    for (i, h) in display.iter().take(24).enumerate() {
                        {
                            let hour_label = if i == 0 {
                                "Now".to_string()
                            } else {
                                format_iso_hour(&h.time, settings.time_format)
                            };
                            let temp_str = format_temperature_brief(h.temperature, settings.temperature_unit);
                            let card_cls = if i == 0 {
                                "snap-start shrink-0 w-[68px] rounded-2xl px-2 py-3 flex flex-col items-center gap-1.5 bg-primary/10 border border-primary/25"
                            } else {
                                "snap-start shrink-0 w-[68px] rounded-2xl px-2 py-3 flex flex-col items-center gap-1.5 bg-muted/40 border border-transparent hover:border-border transition"
                            };
                            rsx! {
                                div {
                                    key: "{h.time}",
                                    class: "{card_cls}",
                                    span { class: "text-[11px] font-medium text-muted-foreground tabular-nums",
                                        "{hour_label}"
                                    }
                                    WeatherConditionIcon {
                                        code: h.weather_code,
                                        is_day: h.is_day,
                                        class: "w-6 h-6".to_string(),
                                    }
                                    span { class: "text-sm font-bold text-foreground tabular-nums",
                                        "{temp_str}"
                                    }
                                    if h.precipitation_probability >= 10 {
                                        span { class: "text-[10px] font-semibold text-sky-600 dark:text-sky-400 tabular-nums",
                                            "{h.precipitation_probability}%"
                                        }
                                    } else {
                                        span { class: "text-[10px] text-transparent select-none", "0%" }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                {
                    let count = display.len();
                    let data: Vec<(usize, f64)> = match tab {
                        HourlyTab::Temperature => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| {
                                (
                                    i,
                                    match settings.temperature_unit {
                                        TemperatureUnit::Celsius => h.temperature,
                                        TemperatureUnit::Fahrenheit => celsius_to_fahrenheit(h.temperature),
                                    },
                                )
                            })
                            .collect(),
                        HourlyTab::Precipitation => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| {
                                (
                                    i,
                                    match settings.precipitation_unit {
                                        PrecipitationUnit::Mm => h.precipitation,
                                        PrecipitationUnit::Inch => mm_to_inches(h.precipitation),
                                    },
                                )
                            })
                            .collect(),
                        HourlyTab::Wind => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| {
                                (
                                    i,
                                    match settings.wind_speed_unit {
                                        WindSpeedUnit::Ms => h.wind_speed,
                                        WindSpeedUnit::Kmh => ms_to_kmh(h.wind_speed),
                                        WindSpeedUnit::Mph => ms_to_mph(h.wind_speed),
                                        WindSpeedUnit::Knots => ms_to_knots(h.wind_speed),
                                    },
                                )
                            })
                            .collect(),
                        HourlyTab::Humidity => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.relative_humidity as f64))
                            .collect(),
                        HourlyTab::UV => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.uv_index))
                            .collect(),
                        HourlyTab::Pressure => display
                            .iter()
                            .enumerate()
                            .map(|(i, h)| {
                                (
                                    i,
                                    match settings.pressure_unit {
                                        PressureUnit::Hpa => h.pressure,
                                        PressureUnit::Mmhg => hpa_to_mmhg(h.pressure),
                                        PressureUnit::Inhg => hpa_to_inhg(h.pressure),
                                    },
                                )
                            })
                            .collect(),
                        HourlyTab::Ribbon => unreachable!(),
                    };
                    let (y_min, y_max, scale) = match tab {
                        HourlyTab::Temperature => {
                            let vals: Vec<f64> = data.iter().map(|(_, v)| *v).collect();
                            (
                                vals.iter().cloned().fold(f64::INFINITY, f64::min).floor() - 2.0,
                                vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max).ceil() + 2.0,
                                color_scales::temperature_scale(),
                            )
                        }
                        HourlyTab::Precipitation => (
                            0.0,
                            data.iter()
                                .map(|(_, v)| *v)
                                .fold(0.0_f64, f64::max)
                                .ceil()
                                .max(0.5),
                            color_scales::precipitation_scale(),
                        ),
                        HourlyTab::Wind => (
                            0.0,
                            data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil() + 2.0,
                            color_scales::wind_scale(),
                        ),
                        HourlyTab::Humidity => (0.0, 105.0, color_scales::humidity_scale()),
                        HourlyTab::UV => (
                            0.0,
                            data.iter()
                                .map(|(_, v)| *v)
                                .fold(0.0_f64, f64::max)
                                .ceil()
                                .max(5.0),
                            color_scales::uv_scale(),
                        ),
                        HourlyTab::Pressure => {
                            let vals: Vec<f64> = data.iter().map(|(_, v)| *v).collect();
                            (
                                vals.iter().cloned().fold(f64::INFINITY, f64::min).floor() - 2.0,
                                vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max).ceil() + 2.0,
                                color_scales::pressure_scale(),
                            )
                        }
                        HourlyTab::Ribbon => unreachable!(),
                    };
                    let labels: Vec<String> = display
                        .iter()
                        .map(|h| format_iso_hour(&h.time, settings.time_format))
                        .collect();
                    let chart_w = (count as f64 * 56.0).max(480.0);
                    let chart_id = format!("hourly-{:?}", tab as u8);
                    rsx! {
                        div { class: "overflow-x-auto scrollbar-hide",
                            div { style: "min-width: {chart_w}px;",
                                SvgLineChart {
                                    chart_id,
                                    data,
                                    x_labels: labels,
                                    y_min,
                                    y_max,
                                    color_scale: scale,
                                    show_area_fill: true,
                                    width: chart_w,
                                    height: 220.0,
                                    padding_left: 46.0,
                                    padding_right: 28.0,
                                    padding_top: 10.0,
                                    padding_bottom: 24.0,
                                    horizontal_lines: vec![],
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
