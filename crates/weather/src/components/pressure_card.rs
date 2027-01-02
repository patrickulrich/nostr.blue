use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::ArcProgress;
use crate::components::WeatherMetricCard;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrendDir {
    Rising,
    Falling,
    Steady,
}

fn compute_trend_dir(hourly_pressure: &[f64]) -> Option<TrendDir> {
    if hourly_pressure.len() < 2 {
        return None;
    }
    let first = *hourly_pressure.first()?;
    let last = *hourly_pressure.last()?;
    let diff = last - first;
    if diff > 0.6 {
        Some(TrendDir::Rising)
    } else if diff < -0.6 {
        Some(TrendDir::Falling)
    } else {
        Some(TrendDir::Steady)
    }
}

#[component]
pub fn PressureCard(pressure: f64, hourly_pressure: Vec<f64>) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let trend = compute_trend_dir(&hourly_pressure);

    let (display_val, decimals, unit_label) = match settings.pressure_unit {
        PressureUnit::Hpa => (pressure, 0, "hPa".to_string()),
        PressureUnit::Mmhg => (hpa_to_mmhg(pressure), 0, "mmHg".to_string()),
        PressureUnit::Inhg => (hpa_to_inhg(pressure), 2, "inHg".to_string()),
    };
    let center = if decimals == 0 {
        format!("{:.0}", display_val)
    } else {
        format!("{:.2}", display_val)
    };
    // Map realistic atmospheric range (950..=1050 hPa) cleanly across the arc
    let normalized = (pressure - 950.0).clamp(0.0, 100.0);

    rsx! {
        WeatherMetricCard {
            title: "Pressure",
            icon: rsx! { nostrblue_icons::GaugeIcon { class: "w-4 h-4".to_string() } },
            footer: rsx! {
                div { class: "flex items-center justify-center gap-1.5 text-xs font-medium text-muted-foreground pt-2 border-t border-border/60",
                    match trend {
                        Some(TrendDir::Rising) => rsx! {
                            nostrblue_icons::ChevronUpIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                            span { class: "text-foreground", "Rising (3h)" }
                        },
                        Some(TrendDir::Falling) => rsx! {
                            nostrblue_icons::ChevronDownIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                            span { class: "text-foreground", "Falling (3h)" }
                        },
                        Some(TrendDir::Steady) => rsx! {
                            span { class: "w-2 h-0.5 rounded-full bg-muted-foreground" }
                            span { "Steady (3h)" }
                        },
                        None => rsx! {
                            span { "Sea-level pressure" }
                        },
                    }
                }
            },
            div { class: "w-24 h-24",
                ArcProgress {
                    value: normalized,
                    max: 100.0,
                    arc_angle: 280.0,
                    color: "#38bdf8".to_string(),
                    size: 100.0,
                    center_text: center,
                    sublabel: unit_label,
                }
            }
        }
    }
}
