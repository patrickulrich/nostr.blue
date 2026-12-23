use dioxus::prelude::*;
use nostrblue_services_api::weather::types::HourlyForecast;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::AqiGradientBar;
use crate::stores::weather_settings::{AqiScale, WEATHER_SETTINGS};

/// Compute European EAQI (0..=100+ band scale) from hourly pollutant readings.
fn calculate_eu_aqi(pm25: f64, pm10: f64, no2: f64, o3: f64) -> f64 {
    let sub = |v: f64, bands: [f64; 5]| -> f64 {
        if v <= bands[0] {
            (v / bands[0]) * 20.0
        } else if v <= bands[1] {
            20.0 + ((v - bands[0]) / (bands[1] - bands[0])) * 20.0
        } else if v <= bands[2] {
            40.0 + ((v - bands[1]) / (bands[2] - bands[1])) * 20.0
        } else if v <= bands[3] {
            60.0 + ((v - bands[2]) / (bands[3] - bands[2])) * 20.0
        } else if v <= bands[4] {
            80.0 + ((v - bands[3]) / (bands[4] - bands[3])) * 20.0
        } else {
            100.0
        }
    };
    let s1 = sub(pm25, [10.0, 20.0, 25.0, 50.0, 75.0]);
    let s2 = sub(pm10, [20.0, 40.0, 50.0, 100.0, 150.0]);
    let s3 = sub(no2, [40.0, 90.0, 120.0, 230.0, 340.0]);
    let s4 = sub(o3, [50.0, 100.0, 130.0, 240.0, 380.0]);
    s1.max(s2).max(s3).max(s4)
}

fn eu_aqi_label(eu: f64) -> &'static str {
    if eu <= 20.0 {
        "Good"
    } else if eu <= 40.0 {
        "Fair"
    } else if eu <= 60.0 {
        "Moderate"
    } else if eu <= 80.0 {
        "Poor"
    } else if eu <= 95.0 {
        "Very poor"
    } else {
        "Extremely poor"
    }
}

fn pollen_risk(val: f64) -> (&'static str, &'static str) {
    if val >= 80.0 {
        ("High", "bg-rose-500/15 text-rose-700 dark:text-rose-300 border-rose-500/30")
    } else if val >= 20.0 {
        ("Mod", "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30")
    } else {
        ("Low", "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30")
    }
}

#[component]
pub fn AirQualityCard(hourly: Vec<HourlyForecast>) -> Element {
    let mut expanded = use_signal(|| false);
    let settings = WEATHER_SETTINGS.read();
    let current = hourly.first();

    let (pm25, pm10, no2, o3, so2, co) = match current {
        Some(h) => (
            h.pm2_5.unwrap_or(0.0),
            h.pm10.unwrap_or(0.0),
            h.nitrogen_dioxide.unwrap_or(0.0),
            h.ozone.unwrap_or(0.0),
            h.sulphur_dioxide.unwrap_or(0.0),
            h.carbon_monoxide.unwrap_or(0.0),
        ),
        None => (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
    };

    let (aqi, aqi_max, label, scale_tag) = match settings.aqi_scale {
        AqiScale::Us => {
            let v = calculate_aqi(pm25, pm10, no2, o3, so2, co);
            (v, 300.0, AqiLevel::from_aqi(v).label(), "US AQI")
        }
        AqiScale::European => {
            let v = calculate_eu_aqi(pm25, pm10, no2, o3);
            (v, 100.0, eu_aqi_label(v), "EU AQI")
        }
    };

    let active_pollens: Vec<(&'static str, f64)> = current
        .map(|h| {
            [
                ("Grass", h.grass_pollen),
                ("Birch", h.birch_pollen),
                ("Ragweed", h.ragweed_pollen),
                ("Alder", h.alder_pollen),
                ("Olive", h.olive_pollen),
                ("Mugwort", h.mugwort_pollen),
            ]
            .into_iter()
            .filter_map(|(name, opt)| opt.filter(|v| *v >= 1.0).map(|v| (name, v)))
            .collect()
        })
        .unwrap_or_default();

    let is_expanded = *expanded.read();

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 flex flex-col justify-between shadow-xs",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    nostrblue_icons::WindIcon { class: "w-4 h-4".to_string() }
                    span { "Air quality" }
                }
                span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                    "{scale_tag}"
                }
            }

            div { class: "my-3",
                div { class: "flex items-baseline gap-2",
                    span { class: "text-4xl font-bold text-foreground tabular-nums", "{aqi:.0}" }
                    span { class: "text-sm font-medium text-muted-foreground truncate", "{label}" }
                }
                div { class: "mt-2.5",
                    AqiGradientBar {
                        aqi,
                        max: aqi_max,
                        width: 160.0,
                        chart_id: "card-aqi".to_string(),
                    }
                }
            }

            if !active_pollens.is_empty() {
                div { class: "flex flex-wrap gap-1 mb-2",
                    for (name, val) in active_pollens.iter().take(4) {
                        {
                            let (risk, cls) = pollen_risk(*val);
                            rsx! {
                                span {
                                    key: "{name}",
                                    class: "text-[11px] font-medium px-2 py-0.5 rounded-full border {cls}",
                                    "{name}: {risk}"
                                }
                            }
                        }
                    }
                }
            }

            button {
                r#type: "button",
                class: "flex items-center justify-between text-xs font-medium text-muted-foreground hover:text-foreground pt-2 border-t border-border/60 transition cursor-pointer",
                onclick: move |_| expanded.set(!is_expanded),
                span {
                    if is_expanded {
                        "Hide pollutants"
                    } else {
                        "PM2.5 · PM10 · O₃ · NO₂"
                    }
                }
                if is_expanded {
                    nostrblue_icons::ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                } else {
                    nostrblue_icons::ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }

            if is_expanded {
                div { class: "grid grid-cols-2 gap-2 mt-2.5 pt-2 text-xs",
                    div { class: "rounded-xl bg-muted/50 px-2.5 py-1.5",
                        div { class: "text-[10px] text-muted-foreground", "PM2.5" }
                        div { class: "font-semibold tabular-nums", "{pm25:.1} µg/m³" }
                    }
                    div { class: "rounded-xl bg-muted/50 px-2.5 py-1.5",
                        div { class: "text-[10px] text-muted-foreground", "PM10" }
                        div { class: "font-semibold tabular-nums", "{pm10:.1} µg/m³" }
                    }
                    div { class: "rounded-xl bg-muted/50 px-2.5 py-1.5",
                        div { class: "text-[10px] text-muted-foreground", "Ozone (O₃)" }
                        div { class: "font-semibold tabular-nums", "{o3:.0} µg/m³" }
                    }
                    div { class: "rounded-xl bg-muted/50 px-2.5 py-1.5",
                        div { class: "text-[10px] text-muted-foreground", "NO₂" }
                        div { class: "font-semibold tabular-nums", "{no2:.1} µg/m³" }
                    }
                }
            }
        }
    }
}
