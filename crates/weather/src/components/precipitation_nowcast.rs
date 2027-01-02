use dioxus::prelude::*;
use nostrblue_services_api::weather::types::MinutelyForecast;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::color_scales::HorizontalLine;
use crate::components::charts::SvgBarChart;
use crate::stores::weather_settings::{format_iso_clock, WEATHER_SETTINGS};

#[component]
pub fn PrecipitationNowcast(minutely: Vec<MinutelyForecast>) -> Element {
    if minutely.is_empty() {
        return rsx! {};
    }
    let has_precip = minutely.iter().any(|m| m.precipitation > 0.05);
    if !has_precip {
        return rsx! {};
    }

    let settings = WEATHER_SETTINGS.read();
    let to_display = |mm: f64| -> f64 {
        match settings.precipitation_unit {
            PrecipitationUnit::Mm => mm,
            PrecipitationUnit::Inch => mm_to_inches(mm),
        }
    };
    let unit_label = match settings.precipitation_unit {
        PrecipitationUnit::Mm => "mm/h",
        PrecipitationUnit::Inch => "in/h",
    };

    let lead_copy = if let Some(first_wet) = minutely.iter().position(|m| m.precipitation > 0.05) {
        if first_wet == 0 {
            if let Some(dry_idx) = minutely.iter().position(|m| m.precipitation <= 0.05) {
                format!("Precipitation easing in about {} min", dry_idx * 15)
            } else {
                "Precipitation continuing over the next 2 hours".to_string()
            }
        } else {
            let at = format_iso_clock(&minutely[first_wet].time, settings.time_format);
            format!(
                "Precipitation starting in ~{} min ({at})",
                first_wet * 15
            )
        }
    } else {
        "Light precipitation expected shortly".to_string()
    };

    let data: Vec<f64> = minutely
        .iter()
        .map(|m| to_display(m.precipitation * 4.0))
        .collect();
    let labels: Vec<String> = minutely
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if i == 0 {
                "Now".to_string()
            } else {
                format_iso_clock(&m.time, settings.time_format)
            }
        })
        .collect();
    let y_max = data
        .iter()
        .cloned()
        .fold(0.0_f64, f64::max)
        .max(to_display(3.0))
        .ceil();
    let chart_width = (minutely.len() as f64 * 64.0).max(320.0);

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 shadow-xs",
            div { class: "flex items-center justify-between gap-2 mb-1",
                div { class: "flex items-center gap-2",
                    nostrblue_icons::DropletIcon { class: "w-4 h-4 text-sky-500".to_string() }
                    span { class: "text-sm font-semibold text-foreground", "Next 2 Hours" }
                }
                span { class: "text-xs text-muted-foreground tabular-nums", "{unit_label}" }
            }
            p { class: "text-sm text-muted-foreground mb-3", "{lead_copy}" }
            div { class: "overflow-x-auto scrollbar-hide",
                div { style: "min-width: {chart_width}px;",
                    SvgBarChart {
                        data,
                        x_labels: labels,
                        y_max,
                        bar_color: "#38bdf8".to_string(),
                        threshold_lines: vec![
                            HorizontalLine {
                                value: to_display(0.5),
                                label: "Light".to_string(),
                                color: "#34d399".to_string(),
                                dashed: true,
                            },
                            HorizontalLine {
                                value: to_display(2.5),
                                label: "Moderate".to_string(),
                                color: "#fbbf24".to_string(),
                                dashed: true,
                            },
                            HorizontalLine {
                                value: to_display(10.0),
                                label: "Heavy".to_string(),
                                color: "#f87171".to_string(),
                                dashed: true,
                            },
                        ],
                        width: chart_width,
                        height: 170.0,
                        padding_left: 42.0,
                        padding_right: 28.0,
                        padding_top: 10.0,
                        padding_bottom: 24.0,
                    }
                }
            }
        }
    }
}
