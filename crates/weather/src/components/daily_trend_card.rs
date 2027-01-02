use chrono::Datelike;
use dioxus::prelude::*;
use nostrblue_services_api::weather::types::DailyForecast;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::{color_scales, SvgLineChart, TempRangeBar};
use crate::components::weather_illustrations::WeatherConditionIcon;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DailyView {
    List,
    TemperatureChart,
    WindChart,
    PrecipitationChart,
    UvChart,
}

fn convert_temp(c: f64, unit: TemperatureUnit) -> f64 {
    match unit {
        TemperatureUnit::Celsius => c,
        TemperatureUnit::Fahrenheit => celsius_to_fahrenheit(c),
    }
}

fn convert_wind(ms: f64, unit: WindSpeedUnit) -> f64 {
    match unit {
        WindSpeedUnit::Ms => ms,
        WindSpeedUnit::Kmh => ms_to_kmh(ms),
        WindSpeedUnit::Mph => ms_to_mph(ms),
        WindSpeedUnit::Knots => ms_to_knots(ms),
    }
}

fn convert_precip(mm: f64, unit: PrecipitationUnit) -> f64 {
    match unit {
        PrecipitationUnit::Mm => mm,
        PrecipitationUnit::Inch => mm_to_inches(mm),
    }
}

#[component]
pub fn DailyTrendCard(
    daily: Vec<DailyForecast>,
    #[props(default)] current_temp: Option<f64>,
    #[props(default)] on_select_day: Option<EventHandler<String>>,
) -> Element {
    let mut active_view = use_signal(|| DailyView::List);
    let settings = WEATHER_SETTINGS.read();

    if daily.is_empty() {
        return rsx! {};
    }

    let ten_day: &[DailyForecast] = &daily[..daily.len().min(10)];
    let global_min = ten_day
        .iter()
        .map(|d| d.temperature_min)
        .fold(f64::INFINITY, f64::min);
    let global_max = ten_day
        .iter()
        .map(|d| d.temperature_max)
        .fold(f64::NEG_INFINITY, f64::max);

    let view = *active_view.read();

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
            div { class: "flex items-center justify-between gap-2 mb-3",
                div { class: "flex items-center gap-2",
                    nostrblue_icons::CalendarIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    span { class: "text-sm font-semibold text-foreground", "10-Day forecast" }
                }
                span { class: "text-xs text-muted-foreground", "Tap a day for hourly breakdown" }
            }

            div { class: "flex gap-1.5 mb-3 overflow-x-auto scrollbar-hide",
                for (v, label) in [
                    (DailyView::List, "10-Day"),
                    (DailyView::TemperatureChart, "Temp Trend"),
                    (DailyView::PrecipitationChart, "Precip"),
                    (DailyView::WindChart, "Wind"),
                    (DailyView::UvChart, "UV"),
                ] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        class: if v == view {
                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent whitespace-nowrap transition cursor-pointer"
                        },
                        onclick: move |_| active_view.set(v),
                        "{label}"
                    }
                }
            }

            if view == DailyView::List {
                div { class: "divide-y divide-border/60",
                    for (idx, day) in ten_day.iter().enumerate() {
                        {
                            let day_label = if idx == 0 {
                                "Today".to_string()
                            } else {
                                format_weekday_short(&day.date)
                            };
                            let date_sub = format_month_day(&day.date);
                            let low_str = format_temperature_brief(day.temperature_min, settings.temperature_unit);
                            let high_str = format_temperature_brief(day.temperature_max, settings.temperature_unit);
                            let date_for_click = day.date.clone();
                            let dot_temp = if idx == 0 { current_temp } else { None };
                            rsx! {
                                button {
                                    key: "{day.date}",
                                    r#type: "button",
                                    class: "w-full flex items-center gap-3 py-2.5 px-2 -mx-2 rounded-xl hover:bg-accent/60 transition text-left cursor-pointer",
                                    onclick: move |_| {
                                        if let Some(ref handler) = on_select_day {
                                            handler.call(date_for_click.clone());
                                        }
                                    },
                                    div { class: "w-16 shrink-0",
                                        div { class: "text-sm font-semibold text-foreground leading-tight",
                                            "{day_label}"
                                        }
                                        div { class: "text-[11px] text-muted-foreground", "{date_sub}" }
                                    }
                                    div { class: "w-14 shrink-0 flex items-center gap-1.5",
                                        WeatherConditionIcon {
                                            code: day.weather_code,
                                            is_day: true,
                                            class: "w-5 h-5".to_string(),
                                        }
                                        if day.precipitation_probability_max >= 15 {
                                            span { class: "text-[11px] font-semibold text-sky-600 dark:text-sky-400 tabular-nums",
                                                "{day.precipitation_probability_max}%"
                                            }
                                        }
                                    }
                                    span { class: "w-9 text-right text-sm text-muted-foreground tabular-nums shrink-0",
                                        "{low_str}"
                                    }
                                    TempRangeBar {
                                        day_min: day.temperature_min,
                                        day_max: day.temperature_max,
                                        global_min,
                                        global_max,
                                        current_temp: dot_temp,
                                    }
                                    span { class: "w-9 text-left text-sm font-semibold text-foreground tabular-nums shrink-0",
                                        "{high_str}"
                                    }
                                    nostrblue_icons::ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground/60 shrink-0".to_string() }
                                }
                            }
                        }
                    }
                }
            } else {
                {
                    let data: Vec<(usize, f64)> = match view {
                        DailyView::TemperatureChart => daily
                            .iter()
                            .enumerate()
                            .map(|(i, d)| (i, convert_temp(d.temperature_max, settings.temperature_unit)))
                            .collect(),
                        DailyView::WindChart => daily
                            .iter()
                            .enumerate()
                            .map(|(i, d)| (i, convert_wind(d.wind_speed_max, settings.wind_speed_unit)))
                            .collect(),
                        DailyView::PrecipitationChart => daily
                            .iter()
                            .enumerate()
                            .map(|(i, d)| (i, convert_precip(d.precipitation_sum, settings.precipitation_unit)))
                            .collect(),
                        DailyView::UvChart => daily
                            .iter()
                            .enumerate()
                            .map(|(i, d)| (i, d.uv_index_max))
                            .collect(),
                        DailyView::List => unreachable!(),
                    };
                    let (y_min, y_max, scale) = match view {
                        DailyView::TemperatureChart => {
                            let mn = daily
                                .iter()
                                .map(|d| convert_temp(d.temperature_min, settings.temperature_unit))
                                .fold(f64::INFINITY, f64::min);
                            let mx = daily
                                .iter()
                                .map(|d| convert_temp(d.temperature_max, settings.temperature_unit))
                                .fold(f64::NEG_INFINITY, f64::max);
                            (mn.floor() - 2.0, mx.ceil() + 2.0, color_scales::temperature_scale())
                        }
                        DailyView::WindChart => (
                            0.0,
                            data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil() + 2.0,
                            color_scales::wind_scale(),
                        ),
                        DailyView::PrecipitationChart => (
                            0.0,
                            data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil().max(0.5),
                            color_scales::precipitation_scale(),
                        ),
                        DailyView::UvChart => (
                            0.0,
                            data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil().max(5.0),
                            color_scales::uv_scale(),
                        ),
                        DailyView::List => unreachable!(),
                    };
                    let day_labels: Vec<String> = daily.iter().map(|d| format_month_day(&d.date)).collect();
                    let chart_w = (daily.len() as f64 * 62.0).max(480.0);
                    let chart_id = format!("daily-{:?}", view as u8);
                    rsx! {
                        div { class: "overflow-x-auto scrollbar-hide",
                            div { style: "min-width: {chart_w}px;",
                                SvgLineChart {
                                    chart_id,
                                    data,
                                    x_labels: day_labels,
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

fn format_weekday_short(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| match d.weekday() {
            chrono::Weekday::Mon => "Mon",
            chrono::Weekday::Tue => "Tue",
            chrono::Weekday::Wed => "Wed",
            chrono::Weekday::Thu => "Thu",
            chrono::Weekday::Fri => "Fri",
            chrono::Weekday::Sat => "Sat",
            chrono::Weekday::Sun => "Sun",
        })
        .unwrap_or(date)
        .to_string()
}

fn format_month_day(date: &str) -> String {
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() == 3 {
        let month = match parts[1].parse::<u32>().unwrap_or(1) {
            1 => "Jan",
            2 => "Feb",
            3 => "Mar",
            4 => "Apr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Aug",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            12 => "Dec",
            _ => "",
        };
        let day = parts[2].parse::<u32>().unwrap_or(1);
        format!("{month} {day}")
    } else {
        date.to_string()
    }
}
