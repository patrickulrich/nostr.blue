use dioxus::prelude::*;

use nostrblue_platform::storage;
use nostrblue_services_api::weather::units::*;

const SETTINGS_KEY: &str = "nostr_blue_weather_settings";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeFormat {
    #[default]
    H12,
    H24,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AqiScale {
    #[default]
    Us,
    European,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct WeatherSettings {
    #[serde(default)]
    pub temperature_unit: TemperatureUnit,
    #[serde(default)]
    pub wind_speed_unit: WindSpeedUnit,
    #[serde(default)]
    pub pressure_unit: PressureUnit,
    #[serde(default)]
    pub precipitation_unit: PrecipitationUnit,
    #[serde(default)]
    pub distance_unit: DistanceUnit,
    #[serde(default)]
    pub time_format: TimeFormat,
    #[serde(default)]
    pub aqi_scale: AqiScale,
}

pub static WEATHER_SETTINGS: GlobalSignal<WeatherSettings> =
    Signal::global(WeatherSettings::default);

pub fn init_settings() {
    if let Ok(settings) = storage::get::<WeatherSettings>(SETTINGS_KEY) {
        *WEATHER_SETTINGS.write() = settings;
    }
}

pub fn save_settings(settings: &WeatherSettings) {
    *WEATHER_SETTINGS.write() = settings.clone();
    let _ = storage::set(SETTINGS_KEY, settings);
    super::notify_prefs_changed();
}

pub(crate) fn apply_synced_settings(settings: &WeatherSettings) {
    if *WEATHER_SETTINGS.peek() != *settings {
        *WEATHER_SETTINGS.write() = settings.clone();
    }
    let _ = storage::set(SETTINGS_KEY, settings);
}

/// Format an hour (`0..=23`) according to the user's 12h/24h preference.
pub fn format_clock_hour(hour: u32, fmt: TimeFormat) -> String {
    let h = hour % 24;
    match fmt {
        TimeFormat::H24 => format!("{h:02}:00"),
        TimeFormat::H12 => match h {
            0 => "12 AM".to_string(),
            1..=11 => format!("{h} AM"),
            12 => "12 PM".to_string(),
            _ => format!("{} PM", h - 12),
        },
    }
}

/// Format hours & minutes according to the user's 12h/24h preference.
pub fn format_clock_hm(hour: u32, minute: u32, fmt: TimeFormat) -> String {
    let h = hour % 24;
    let m = minute.min(59);
    match fmt {
        TimeFormat::H24 => format!("{h:02}:{m:02}"),
        TimeFormat::H12 => {
            let (display_h, suffix) = match h {
                0 => (12, "AM"),
                1..=11 => (h, "AM"),
                12 => (12, "PM"),
                _ => (h - 12, "PM"),
            };
            format!("{display_h}:{m:02} {suffix}")
        }
    }
}

/// Format an ISO local timestamp (`YYYY-MM-DDTHH:MM`) as clock time.
pub fn format_iso_clock(iso: &str, fmt: TimeFormat) -> String {
    if let Some(time_part) = iso.split('T').nth(1) {
        let mut parts = time_part.split(':');
        if let (Some(hs), Some(ms)) = (parts.next(), parts.next())
            && let (Ok(h), Ok(m)) = (hs.parse::<u32>(), ms.parse::<u32>())
        {
            return format_clock_hm(h, m, fmt);
        }
    }
    iso.to_string()
}

/// Format an ISO local timestamp (`YYYY-MM-DDTHH:MM`) as a compact hour label.
pub fn format_iso_hour(iso: &str, fmt: TimeFormat) -> String {
    if let Some(time_part) = iso.split('T').nth(1)
        && let Some(hs) = time_part.split(':').next()
        && let Ok(h) = hs.parse::<u32>()
    {
        return format_clock_hour(h, fmt);
    }
    iso.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formatting_honors_12h_and_24h() {
        assert_eq!(format_clock_hour(0, TimeFormat::H12), "12 AM");
        assert_eq!(format_clock_hour(12, TimeFormat::H12), "12 PM");
        assert_eq!(format_clock_hour(15, TimeFormat::H12), "3 PM");
        assert_eq!(format_clock_hour(15, TimeFormat::H24), "15:00");
        assert_eq!(format_clock_hm(6, 5, TimeFormat::H12), "6:05 AM");
        assert_eq!(format_clock_hm(18, 42, TimeFormat::H24), "18:42");
        assert_eq!(
            format_iso_clock("2026-06-15T20:17", TimeFormat::H12),
            "8:17 PM"
        );
    }
}
