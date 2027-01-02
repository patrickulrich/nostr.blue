use chrono::Datelike;
use dioxus::prelude::*;
use nostrblue_services_api::weather::types::WeatherData;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::{color_scales, SvgLineChart};
use crate::components::weather_illustrations::{
    hero_gradient_classes, WeatherConditionIcon, WeatherIllustration,
};
use crate::stores::weather_settings::{format_iso_clock, format_iso_hour, WEATHER_SETTINGS};
use crate::stores::weather_store;

#[component]
pub fn WeatherDetail(
    date: String,
    #[props(default)] on_back: Option<EventHandler<()>>,
    #[props(default)] on_select_day: Option<EventHandler<String>>,
) -> Element {
    let settings = WEATHER_SETTINGS.read();

    let weather_data: Option<WeatherData> = {
        let loc = crate::stores::location_store::get_selected();
        loc.and_then(|l| weather_store::get_weather_for_location(&l.id))
    };

    let data = match weather_data {
        Some(d) => d,
        None => {
            return rsx! {
                div { class: "min-h-dynamic-screen flex flex-col items-center justify-center gap-3 p-6 text-center",
                    p { class: "text-muted-foreground text-sm", "No forecast data loaded for this location yet." }
                    if let Some(back) = on_back {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer",
                            onclick: move |_| back.call(()),
                            "Back to Weather"
                        }
                    }
                }
            };
        }
    };

    let now_secs = nostrblue_platform::timestamp::now_secs();
    let t_idx = weather_store::today_index(&data, now_secs);
    let selectable_days = data.daily.get(t_idx..).unwrap_or(&data.daily);
    let selected_daily = data.daily.iter().find(|d| d.date == date).cloned();

    let day_data: Vec<&nostrblue_services_api::weather::HourlyForecast> = data
        .hourly
        .iter()
        .filter(|h| h.time.starts_with(&date))
        .collect();

    let convert_temp = |c: f64| -> f64 {
        match settings.temperature_unit {
            TemperatureUnit::Celsius => c,
            TemperatureUnit::Fahrenheit => celsius_to_fahrenheit(c),
        }
    };
    let convert_wind = |ms: f64| -> f64 {
        match settings.wind_speed_unit {
            WindSpeedUnit::Ms => ms,
            WindSpeedUnit::Kmh => ms_to_kmh(ms),
            WindSpeedUnit::Mph => ms_to_mph(ms),
            WindSpeedUnit::Knots => ms_to_knots(ms),
        }
    };
    let convert_precip = |mm: f64| -> f64 {
        match settings.precipitation_unit {
            PrecipitationUnit::Mm => mm,
            PrecipitationUnit::Inch => mm_to_inches(mm),
        }
    };

    let formatted_date = format_display_date(&date);

    rsx! {
        div { class: "min-h-dynamic-screen",
            // Sticky frosted header with day carousel
            div { class: "sticky top-0 z-20 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                div { class: "px-3 sm:px-4 py-2.5 max-w-5xl mx-auto space-y-2.5",
                    div { class: "flex items-center gap-2",
                        if let Some(back) = on_back {
                            button {
                                r#type: "button",
                                aria_label: "Back to Weather",
                                class: "p-2 -ml-1 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| back.call(()),
                                nostrblue_icons::ArrowLeftIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "{formatted_date}" }
                            if let Some(ref day) = selected_daily {
                                p { class: "text-xs text-muted-foreground", "{day.weather_code.description()}" }
                            }
                        }
                    }

                    // Forecast Day Carousel
                    if !selectable_days.is_empty() && on_select_day.is_some() {
                        div { class: "flex gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                            for (idx, d) in selectable_days.iter().take(10).enumerate() {
                                {
                                    let is_active = d.date == date;
                                    let d_str = d.date.clone();
                                    let label = if idx == 0 {
                                        "Today".to_string()
                                    } else {
                                        format_short_day(&d.date)
                                    };
                                    let hi = format_temperature_brief(d.temperature_max, settings.temperature_unit);
                                    rsx! {
                                        button {
                                            key: "{d.date}",
                                            r#type: "button",
                                            class: if is_active {
                                                "shrink-0 flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer"
                                            } else {
                                                "shrink-0 flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if let Some(ref handler) = on_select_day {
                                                    handler.call(d_str.clone());
                                                }
                                            },
                                            span { "{label}" }
                                            WeatherConditionIcon {
                                                code: d.weather_code,
                                                is_day: true,
                                                class: "w-4 h-4".to_string(),
                                            }
                                            span { class: "tabular-nums", "{hi}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "p-4 space-y-4 max-w-5xl mx-auto",
                // Day summary hero card
                if let Some(ref day) = selected_daily {
                    {
                        let gradient = hero_gradient_classes(day.weather_code, true);
                        let hi = format_temperature_brief(day.temperature_max, settings.temperature_unit);
                        let lo = format_temperature_brief(day.temperature_min, settings.temperature_unit);
                        let precip = format_precipitation(day.precipitation_sum, settings.precipitation_unit);
                        let wind = format_wind_speed(day.wind_speed_max, settings.wind_speed_unit);
                        let gusts = format_wind_speed(day.wind_gusts_max, settings.wind_speed_unit);
                        let rise = format_iso_clock(&day.sunrise, settings.time_format);
                        let set = format_iso_clock(&day.sunset, settings.time_format);
                        rsx! {
                            div { class: "rounded-3xl bg-gradient-to-br {gradient} p-5 text-white shadow-md",
                                div { class: "flex items-center justify-between gap-4",
                                    div {
                                        div { class: "text-xs uppercase tracking-wide text-white/80 font-medium",
                                            "{day.weather_code.description()}"
                                        }
                                        div { class: "mt-1 flex items-baseline gap-2.5",
                                            span { class: "nb-font-editorial text-5xl font-bold tabular-nums", "{hi}" }
                                            span { class: "text-2xl text-white/75 tabular-nums", "/ {lo}" }
                                        }
                                    }
                                    WeatherIllustration {
                                        code: day.weather_code,
                                        is_day: true,
                                        size: 76,
                                    }
                                }
                                div { class: "mt-4 pt-3.5 border-t border-white/15 grid grid-cols-2 sm:grid-cols-4 gap-3 text-xs",
                                    div {
                                        div { class: "text-white/70", "Precipitation" }
                                        div { class: "font-semibold tabular-nums mt-0.5",
                                            "{precip} ({day.precipitation_probability_max}%)"
                                        }
                                    }
                                    div {
                                        div { class: "text-white/70", "Wind / Gusts" }
                                        div { class: "font-semibold tabular-nums mt-0.5", "{wind} · {gusts}" }
                                    }
                                    div {
                                        div { class: "text-white/70", "Max UV" }
                                        div { class: "font-semibold tabular-nums mt-0.5",
                                            "{day.uv_index_max:.1} ({UvLevel::from_index(day.uv_index_max).label()})"
                                        }
                                    }
                                    div {
                                        div { class: "text-white/70", "Sunrise / Sunset" }
                                        div { class: "font-semibold tabular-nums mt-0.5", "{rise} · {set}" }
                                    }
                                }
                            }
                        }
                    }
                }

                if day_data.is_empty() {
                    div { class: "bg-card border border-border rounded-2xl p-8 text-center text-sm text-muted-foreground",
                        "Hourly breakdown is not available for {formatted_date}."
                    }
                } else {
                    {
                        let temp_data: Vec<(usize, f64)> = day_data
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, convert_temp(h.temperature)))
                            .collect();
                        let temp_min = temp_data
                            .iter()
                            .map(|(_, v)| *v)
                            .fold(f64::INFINITY, f64::min)
                            .floor()
                            - 2.0;
                        let temp_max = temp_data
                            .iter()
                            .map(|(_, v)| *v)
                            .fold(f64::NEG_INFINITY, f64::max)
                            .ceil()
                            + 2.0;
                        let labels: Vec<String> = day_data
                            .iter()
                            .map(|h| format_iso_hour(&h.time, settings.time_format))
                            .collect();

                        let precip_data: Vec<(usize, f64)> = day_data
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, convert_precip(h.precipitation)))
                            .collect();
                        let wind_data: Vec<(usize, f64)> = day_data
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, convert_wind(h.wind_speed)))
                            .collect();
                        let uv_data: Vec<(usize, f64)> = day_data
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.uv_index))
                            .collect();
                        let hum_data: Vec<(usize, f64)> = day_data
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.relative_humidity as f64))
                            .collect();

                        let wind_max =
                            wind_data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil() + 2.0;
                        let uv_max =
                            uv_data.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max).ceil().max(5.0);
                        let precip_max = precip_data
                            .iter()
                            .map(|(_, v)| *v)
                            .fold(0.0_f64, f64::max)
                            .ceil()
                            .max(0.5);

                        let chart_width = (day_data.len() as f64 * 48.0).max(460.0);
                        let small_width = (day_data.len() as f64 * 38.0).max(340.0);

                        rsx! {
                            div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
                                div { class: "flex items-center gap-2 mb-3",
                                    nostrblue_icons::ThermometerIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                    span { class: "text-sm font-semibold", "Temperature" }
                                }
                                div { class: "overflow-x-auto scrollbar-hide",
                                    div { style: "min-width: {chart_width}px;",
                                        SvgLineChart {
                                            chart_id: format!("detail-temp-{date}"),
                                            data: temp_data,
                                            x_labels: labels.clone(),
                                            y_min: temp_min,
                                            y_max: temp_max,
                                            color_scale: color_scales::temperature_scale(),
                                            show_area_fill: true,
                                            width: chart_width,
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

                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
                                    div { class: "flex items-center gap-2 mb-3",
                                        nostrblue_icons::DropletIcon { class: "w-4 h-4 text-sky-500".to_string() }
                                        span { class: "text-sm font-semibold", "Precipitation" }
                                    }
                                    div { class: "overflow-x-auto scrollbar-hide",
                                        div { style: "min-width: {small_width}px;",
                                            SvgLineChart {
                                                chart_id: format!("detail-precip-{date}"),
                                                data: precip_data,
                                                x_labels: labels.clone(),
                                                y_min: 0.0,
                                                y_max: precip_max,
                                                color_scale: color_scales::precipitation_scale(),
                                                show_area_fill: true,
                                                width: small_width,
                                                height: 180.0,
                                                padding_left: 42.0,
                                                padding_right: 22.0,
                                                padding_top: 8.0,
                                                padding_bottom: 22.0,
                                                horizontal_lines: vec![],
                                            }
                                        }
                                    }
                                }

                                div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
                                    div { class: "flex items-center gap-2 mb-3",
                                        nostrblue_icons::WindIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { class: "text-sm font-semibold", "Wind speed" }
                                    }
                                    div { class: "overflow-x-auto scrollbar-hide",
                                        div { style: "min-width: {small_width}px;",
                                            SvgLineChart {
                                                chart_id: format!("detail-wind-{date}"),
                                                data: wind_data,
                                                x_labels: labels.clone(),
                                                y_min: 0.0,
                                                y_max: wind_max,
                                                color_scale: color_scales::wind_scale(),
                                                show_area_fill: true,
                                                width: small_width,
                                                height: 180.0,
                                                padding_left: 42.0,
                                                padding_right: 22.0,
                                                padding_top: 8.0,
                                                padding_bottom: 22.0,
                                                horizontal_lines: vec![],
                                            }
                                        }
                                    }
                                }

                                div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
                                    div { class: "flex items-center gap-2 mb-3",
                                        nostrblue_icons::SunIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                        span { class: "text-sm font-semibold", "UV index" }
                                    }
                                    div { class: "overflow-x-auto scrollbar-hide",
                                        div { style: "min-width: {small_width}px;",
                                            SvgLineChart {
                                                chart_id: format!("detail-uv-{date}"),
                                                data: uv_data,
                                                x_labels: labels.clone(),
                                                y_min: 0.0,
                                                y_max: uv_max,
                                                color_scale: color_scales::uv_scale(),
                                                show_area_fill: true,
                                                width: small_width,
                                                height: 170.0,
                                                padding_left: 42.0,
                                                padding_right: 22.0,
                                                padding_top: 8.0,
                                                padding_bottom: 22.0,
                                                horizontal_lines: vec![],
                                            }
                                        }
                                    }
                                }

                                div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
                                    div { class: "flex items-center gap-2 mb-3",
                                        nostrblue_icons::DropletIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { class: "text-sm font-semibold", "Humidity" }
                                    }
                                    div { class: "overflow-x-auto scrollbar-hide",
                                        div { style: "min-width: {small_width}px;",
                                            SvgLineChart {
                                                chart_id: format!("detail-hum-{date}"),
                                                data: hum_data,
                                                x_labels: labels,
                                                y_min: 0.0,
                                                y_max: 105.0,
                                                color_scale: color_scales::humidity_scale(),
                                                show_area_fill: true,
                                                width: small_width,
                                                height: 170.0,
                                                padding_left: 42.0,
                                                padding_right: 22.0,
                                                padding_top: 8.0,
                                                padding_bottom: 22.0,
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
        }
    }
}

fn format_display_date(date: &str) -> String {
    if let Ok(d) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        let wd = match d.weekday() {
            chrono::Weekday::Mon => "Monday",
            chrono::Weekday::Tue => "Tuesday",
            chrono::Weekday::Wed => "Wednesday",
            chrono::Weekday::Thu => "Thursday",
            chrono::Weekday::Fri => "Friday",
            chrono::Weekday::Sat => "Saturday",
            chrono::Weekday::Sun => "Sunday",
        };
        format!("{wd}, {} {}", long_month(d.month()), d.day())
    } else {
        date.to_string()
    }
}

fn format_short_day(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| {
            let wd = match d.weekday() {
                chrono::Weekday::Mon => "Mon",
                chrono::Weekday::Tue => "Tue",
                chrono::Weekday::Wed => "Wed",
                chrono::Weekday::Thu => "Thu",
                chrono::Weekday::Fri => "Fri",
                chrono::Weekday::Sat => "Sat",
                chrono::Weekday::Sun => "Sun",
            };
            format!("{wd} {}", d.day())
        })
        .unwrap_or_else(|_| date.to_string())
}

fn long_month(m: u32) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}
