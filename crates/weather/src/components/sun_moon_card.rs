use chrono::Timelike;
use dioxus::prelude::*;
use nostrblue_services_api::weather::units::moon_phase_name;

use crate::components::charts::{MoonPhaseSvg, SunArc};
use crate::stores::weather_settings::{format_clock_hm, WEATHER_SETTINGS};

#[component]
pub fn SunMoonCard(
    sunrise: String,
    sunset: String,
    utc_offset_seconds: i32,
    #[props(default)] daylight_duration_secs: Option<f64>,
    #[props(default)] yesterday_daylight_secs: Option<f64>,
) -> Element {
    let settings = WEATHER_SETTINGS.read();

    let now_secs = nostrblue_platform::timestamp::now_secs();
    let local_secs = (now_secs as i64) + (utc_offset_seconds as i64);
    let now_local = chrono::DateTime::from_timestamp(local_secs, 0).unwrap_or_default();
    let is_day = is_daytime(&sunrise, &sunset, &now_local);

    let rise_hours = parse_iso_to_hours(&sunrise);
    let set_hours = parse_iso_to_hours(&sunset);
    let current_hours = now_local.time().num_seconds_from_midnight() as f64 / 3600.0;

    let moon_phase = {
        let synodic_month = 29.53058867;
        let known_new_moon = chrono::NaiveDate::from_ymd_opt(2000, 1, 6).unwrap_or_default();
        let today = now_local.date_naive();
        let days_since = (today - known_new_moon).num_days() as f64;
        let phase_fraction = (days_since % synodic_month) / synodic_month;
        phase_fraction * 360.0
    };
    let moon_name = moon_phase_name(moon_phase);

    let rise_time = format_hours(rise_hours, settings.time_format);
    let set_time = format_hours(set_hours, settings.time_format);

    let daylight_label = daylight_duration_secs
        .filter(|d| *d > 0.0)
        .map(|d| {
            let total_mins = (d / 60.0).round() as u32;
            format!("{}h {}m daylight", total_mins / 60, total_mins % 60)
        });
    let delta_label = match (daylight_duration_secs, yesterday_daylight_secs) {
        (Some(t), Some(y)) if t > 0.0 && y > 0.0 => {
            let diff_secs = (t - y).round() as i64;
            if diff_secs.abs() >= 30 {
                let mins = diff_secs.abs() / 60;
                let secs = diff_secs.abs() % 60;
                let dir = if diff_secs > 0 { "longer" } else { "shorter" };
                if mins > 0 {
                    Some(format!("{mins}m {secs}s {dir} than yesterday"))
                } else {
                    Some(format!("{secs}s {dir} than yesterday"))
                }
            } else {
                None
            }
        }
        _ => None,
    };

    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 flex flex-col justify-between shadow-xs",
            div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                nostrblue_icons::SunIcon { class: "w-4 h-4".to_string() }
                span { class: "truncate", "Sun & moon" }
            }

            div { class: "my-2 flex flex-col items-center",
                div { class: "w-full max-w-[140px] max-h-[72px] flex items-center justify-center",
                    SunArc {
                        sunrise_hour: rise_hours,
                        sunset_hour: set_hours,
                        current_hour: current_hours,
                        is_day,
                        size: 110.0,
                    }
                }
                div { class: "w-full flex items-center justify-between text-xs mt-1.5 px-1",
                    div { class: "flex items-center gap-1 text-foreground font-medium tabular-nums",
                        nostrblue_icons::SunriseIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                        span { "{rise_time}" }
                    }
                    div { class: "flex items-center gap-1 text-foreground font-medium tabular-nums",
                        nostrblue_icons::SunsetIcon { class: "w-3.5 h-3.5 text-orange-500".to_string() }
                        span { "{set_time}" }
                    }
                }
            }

            div { class: "pt-2 border-t border-border/60 space-y-1",
                if let Some(dl) = daylight_label {
                    div { class: "text-xs font-medium text-foreground tabular-nums", "{dl}" }
                }
                if let Some(delta) = delta_label {
                    div { class: "text-[11px] text-muted-foreground", "{delta}" }
                }
                div { class: "flex items-center gap-1.5 text-xs text-muted-foreground pt-0.5",
                    MoonPhaseSvg { phase_degrees: moon_phase, size: 16.0 }
                    span { class: "truncate", "{moon_name}" }
                }
            }
        }
    }
}

fn parse_iso_to_hours(iso: &str) -> f64 {
    if let Some(time_part) = iso.split('T').nth(1) {
        let parts: Vec<&str> = time_part.split(':').collect();
        if parts.len() >= 2
            && let (Ok(h), Ok(m)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>())
        {
            return h + m / 60.0;
        }
    }
    12.0
}

fn format_hours(hours: f64, fmt: crate::stores::weather_settings::TimeFormat) -> String {
    let h = hours.floor() as u32;
    let m = ((hours - h as f64) * 60.0).round() as u32;
    let (h, m) = if m >= 60 { (h + 1, 0) } else { (h, m) };
    format_clock_hm(h, m, fmt)
}

fn is_daytime(sunrise: &str, sunset: &str, now: &chrono::DateTime<chrono::Utc>) -> bool {
    let parse_time = |s: &str| -> Option<chrono::NaiveTime> {
        let time_str = s.split('T').nth(1)?;
        chrono::NaiveTime::parse_from_str(time_str, "%H:%M").ok()
    };
    let rise = parse_time(sunrise);
    let set = parse_time(sunset);
    match (rise, set) {
        (Some(r), Some(s)) => {
            let now_time = now.time().with_second(0).unwrap_or(now.time());
            now_time >= r && now_time <= s
        }
        _ => true,
    }
}
