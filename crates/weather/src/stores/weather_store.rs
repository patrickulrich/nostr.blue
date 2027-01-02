use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};

use super::location_store::{self, SavedLocation};
use super::weather_settings::{format_iso_clock, format_iso_hour, TimeFormat};
use nostrblue_platform::storage;
use nostrblue_services_api::weather::types::{
    DailyForecast, HourlyForecast, MinutelyForecast, WeatherCategory,
};
use nostrblue_services_api::weather::units::{format_temperature_brief, TemperatureUnit};
use nostrblue_services_api::weather::{fetch_all_weather, WeatherData};

/// Shared storage namespace wiped on logout (`account_reset` deletes by this prefix).
const WEATHER_CACHE_STORAGE_NAMESPACE: &str = "nostr_blue_weather_data_";
/// Schema-versioned cache key prefix (`v2`: Open-Meteo `wind_speed_unit=ms` wind values).
/// Keeps the `nostr_blue_weather_data_` prefix so logout prefix-deletion wipes both v1 & v2.
const WEATHER_CACHE_KEY_PREFIX: &str = "nostr_blue_weather_data_v2_";
const WEATHER_CACHE_TTL_SECS: u64 = 3600;

/// Fine-grained reactive store of fetched weather payloads keyed by location ID.
#[derive(Clone, Debug, Default, Store)]
pub struct WeatherDataStore {
    pub entries: HashMap<String, WeatherData>,
}

pub static WEATHER_DATA: GlobalStore<WeatherDataStore> = Global::new(WeatherDataStore::default);
pub static WEATHER_LOADING: GlobalSignal<bool> = Signal::global(|| false);
pub static WEATHER_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Monotonic generation token guarding active-city loading & error updates so
/// stale responses from a previously selected city never overwrite the active city.
static WEATHER_FETCH_GEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn should_apply_current_fetch(
    fetch_gen: u64,
    latest_gen: u64,
    fetched_loc_id: &str,
    active_loc_id: Option<&str>,
) -> bool {
    fetch_gen == latest_gen && active_loc_id == Some(fetched_loc_id)
}

/// Invalidate any in-flight current-location fetch so its late completion
/// cannot overwrite loading or error state after switching cities or logging out.
/// Uses a runtime-free atomic counter so it is always safe outside a Dioxus runtime,
/// and clears `WEATHER_LOADING` when inside a Dioxus runtime so invalidated fetches
/// never leave the loading indicator stuck `true`.
pub fn invalidate_in_flight_fetches() {
    WEATHER_FETCH_GEN.fetch_add(1, Ordering::SeqCst);
    if dioxus::core::Runtime::try_current().is_some() {
        *WEATHER_LOADING.write() = false;
    }
}

/// Current monotonic weather fetch generation (runtime-free atomic).
pub(crate) fn current_fetch_gen() -> u64 {
    WEATHER_FETCH_GEN.load(Ordering::SeqCst)
}

/// Evict cached weather payload for a removed location from both memory and storage.
pub fn evict_weather_cache_for_location(id: &str) {
    let key = format!("{WEATHER_CACHE_KEY_PREFIX}{id}");
    let _ = storage::delete(&key);
    let legacy_key = format!("{WEATHER_CACHE_STORAGE_NAMESPACE}{id}");
    let _ = storage::delete(&legacy_key);
    if dioxus::core::Runtime::try_current().is_some() {
        WEATHER_DATA.resolve().entries().write().remove(id);
    }
}

/// Clear all cached weather payloads from both memory and persistent storage
/// and invalidate any in-flight weather fetches (used on logout / account switch).
pub fn clear_all_cached_weather() {
    invalidate_in_flight_fetches();
    let _ = storage::delete_by_prefix(WEATHER_CACHE_STORAGE_NAMESPACE);
    if dioxus::core::Runtime::try_current().is_some() {
        WEATHER_DATA.resolve().entries().write().clear();
        *WEATHER_ERROR.write() = None;
        *WEATHER_LOADING.write() = false;
    }
}

pub fn init_from_cache() {
    let locs = location_store::LOCATIONS.peek().clone();
    let mut entries_store = WEATHER_DATA.resolve().entries();
    let mut store_entries = entries_store.write();
    for loc in locs.iter() {
        let key = format!("{}{}", WEATHER_CACHE_KEY_PREFIX, loc.id);
        if let Ok(data) = storage::get::<WeatherData>(&key) {
            let age = nostrblue_platform::timestamp::now_secs().saturating_sub(data.fetched_at);
            if age < WEATHER_CACHE_TTL_SECS * 3 {
                store_entries.insert(loc.id.clone(), data);
            } else {
                let _ = storage::delete(&key);
            }
        }
    }
}

pub async fn fetch_weather_for_location(loc: &SavedLocation) -> Result<WeatherData, String> {
    let gen_before = current_fetch_gen();
    let data = fetch_all_weather(loc.lat, loc.lon).await?;
    // Do not resurrect cached payloads after a logout, account switch, city switch,
    // or location removal while the network request was in flight.
    if current_fetch_gen() != gen_before {
        return Ok(data);
    }
    if dioxus::core::Runtime::try_current().is_none() || !location_store::has_location(&loc.id) {
        return Ok(data);
    }
    let key = format!("{}{}", WEATHER_CACHE_KEY_PREFIX, loc.id);
    let _ = storage::set(&key, &data);
    WEATHER_DATA
        .resolve()
        .entries()
        .write()
        .insert(loc.id.clone(), data.clone());
    Ok(data)
}

pub async fn fetch_weather_for_current_location() -> Result<(), String> {
    let loc = location_store::get_selected_peek().ok_or("No location selected")?;
    let fetch_gen = WEATHER_FETCH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let target_id = loc.id.clone();
    *WEATHER_LOADING.write() = true;
    *WEATHER_ERROR.write() = None;

    match fetch_weather_for_location(&loc).await {
        Ok(_) => {
            if should_apply_current_fetch(
                fetch_gen,
                current_fetch_gen(),
                &target_id,
                location_store::get_selected_id().as_deref(),
            ) || current_fetch_gen() == fetch_gen
            {
                *WEATHER_LOADING.write() = false;
            }
            Ok(())
        }
        Err(e) => {
            if should_apply_current_fetch(
                fetch_gen,
                current_fetch_gen(),
                &target_id,
                location_store::get_selected_id().as_deref(),
            ) {
                *WEATHER_ERROR.write() = Some(e.clone());
                *WEATHER_LOADING.write() = false;
            } else if current_fetch_gen() == fetch_gen {
                *WEATHER_LOADING.write() = false;
            }
            Err(e)
        }
    }
}

pub fn get_current_weather() -> Option<WeatherData> {
    let loc = location_store::get_selected()?;
    WEATHER_DATA.resolve().entries().read().get(&loc.id).cloned()
}

pub fn get_weather_for_location(id: &str) -> Option<WeatherData> {
    WEATHER_DATA.resolve().entries().read().get(id).cloned()
}

pub fn has_any_weather_data() -> bool {
    !WEATHER_DATA.resolve().entries().read().is_empty()
}

/// Convert an Open-Meteo local wall-clock ISO timestamp (`YYYY-MM-DDTHH:MM`)
/// into a UTC Unix timestamp by **subtracting** `utc_offset_seconds`.
pub fn parse_local_iso_to_utc(iso: &str, utc_offset_seconds: i32) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(iso, "%Y-%m-%dT%H:%M")
        .ok()
        .map(|ndt| ndt.and_utc().timestamp() - utc_offset_seconds as i64)
}

/// Compute the location's current local calendar date (`YYYY-MM-DD`).
pub fn local_date_string(now_utc_secs: u64, utc_offset_seconds: i32) -> String {
    let local_ts = now_utc_secs as i64 + utc_offset_seconds as i64;
    chrono::DateTime::from_timestamp(local_ts, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Index of **today** inside `data.daily`.
///
/// Open-Meteo is fetched with `past_days=1`, so `data.daily[0]` is yesterday
/// and `data.daily[1]` is today. Matching against the location's local calendar
/// date (falling back to `data.current.time[..10]`, then index 1 when `len > 1`)
/// guarantees we never show yesterday's highs/lows, precipitation, or sunrise.
pub fn today_index(data: &WeatherData, now_utc_secs: u64) -> usize {
    if data.daily.is_empty() {
        return 0;
    }
    let local_date = local_date_string(now_utc_secs, data.utc_offset_seconds);
    if !local_date.is_empty()
        && let Some(idx) = data.daily.iter().position(|d| d.date == local_date)
    {
        return idx;
    }
    if let Some(curr_date) = data.current.time.get(..10)
        && let Some(idx) = data.daily.iter().position(|d| d.date == curr_date)
    {
        return idx;
    }
    usize::from(data.daily.len() > 1)
}

/// Yesterday's `DailyForecast` (when available from `past_days=1`), useful for
/// daylight-length comparison vs. today.
pub fn yesterday_day(data: &WeatherData, now_utc_secs: u64) -> Option<&DailyForecast> {
    let idx = today_index(data, now_utc_secs);
    idx.checked_sub(1).and_then(|prev| data.daily.get(prev))
}

/// Index of the current hour inside `data.hourly` (the most recent hour `<= now`).
pub fn current_hourly_index(data: &WeatherData, now_utc_secs: u64) -> usize {
    if data.hourly.is_empty() {
        return 0;
    }
    let now_utc = now_utc_secs as i64;
    let mut best = 0usize;
    for (idx, h) in data.hourly.iter().enumerate() {
        if let Some(ts) = parse_local_iso_to_utc(&h.time, data.utc_offset_seconds) {
            if ts <= now_utc {
                best = idx;
            } else {
                break;
            }
        }
    }
    best
}

/// Slice up to `limit` hourly forecast entries starting from the current hour.
pub fn upcoming_hourly(
    data: &WeatherData,
    now_utc_secs: u64,
    limit: usize,
) -> Vec<HourlyForecast> {
    if data.hourly.is_empty() {
        return Vec::new();
    }
    let start = current_hourly_index(data, now_utc_secs);
    data.hourly[start..].iter().take(limit).cloned().collect()
}

/// Past 3–4 hourly barometric pressure readings ending at the current hour, so
/// pressure trend reflects recent atmospheric change rather than future points.
pub fn recent_pressure_series(data: &WeatherData, now_utc_secs: u64) -> Vec<f64> {
    if data.hourly.is_empty() {
        return Vec::new();
    }
    let cur = current_hourly_index(data, now_utc_secs);
    let start = cur.saturating_sub(3);
    data.hourly[start..=cur.min(data.hourly.len() - 1)]
        .iter()
        .map(|h| h.pressure)
        .collect()
}

/// Upcoming 2 hours (8 × 15-minute intervals) of precipitation nowcast starting
/// at the current local interval (skipping `past_days=1` history).
pub fn upcoming_nowcast(data: &WeatherData, now_utc_secs: u64) -> Vec<MinutelyForecast> {
    if data.minutely.is_empty() {
        return Vec::new();
    }
    let cutoff = now_utc_secs as i64 - 900;
    data.minutely
        .iter()
        .filter(|m| {
            parse_local_iso_to_utc(&m.time, data.utc_offset_seconds)
                .map(|ts| ts >= cutoff)
                .unwrap_or(false)
        })
        .take(8)
        .cloned()
        .collect()
}

/// Compute a glanceable natural-language summary of imminent weather changes
/// (Pixel-Weather style).
pub fn natural_weather_summary(
    data: &WeatherData,
    now_utc_secs: u64,
    temp_unit: TemperatureUnit,
    time_format: TimeFormat,
) -> String {
    let nowcast = upcoming_nowcast(data, now_utc_secs);
    let is_snow = matches!(
        data.current.weather_code.category(),
        WeatherCategory::Snow | WeatherCategory::FreezingRain
    );
    let precip_word = if is_snow { "Snow" } else { "Rain" };

    if let Some(first_wet) = nowcast.iter().position(|m| m.precipitation > 0.05) {
        if first_wet == 0 {
            if let Some(dry_after) = nowcast.iter().position(|m| m.precipitation <= 0.05) {
                let mins = dry_after * 15;
                return format!("{precip_word} tapering off in about {mins} min");
            }
            return format!("{precip_word} continuing for the next 2 hours");
        } else {
            let mins = first_wet * 15;
            let at = format_iso_clock(&nowcast[first_wet].time, time_format);
            return format!("{precip_word} starting in ~{mins} min ({at})");
        }
    }

    let next_12h = upcoming_hourly(data, now_utc_secs, 12);
    if let Some(wet_hour) = next_12h
        .iter()
        .skip(1)
        .find(|h| h.precipitation_probability >= 50 || h.precipitation >= 0.3)
    {
        let when = format_iso_hour(&wet_hour.time, time_format);
        let word = if matches!(
            wet_hour.weather_code.category(),
            WeatherCategory::Snow | WeatherCategory::FreezingRain
        ) {
            "Snow"
        } else {
            "Rain"
        };
        return format!(
            "{word} likely around {when} ({}% chance)",
            wet_hour.precipitation_probability
        );
    }

    let today = data.daily.get(today_index(data, now_utc_secs));
    if let Some(day) = today {
        let high = format_temperature_brief(day.temperature_max, temp_unit);
        let low = format_temperature_brief(day.temperature_min, temp_unit);
        let desc = data.current.weather_code.description();
        return format!("{desc} ahead · High {high}, low {low}");
    }

    data.current.weather_code.description().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_services_api::weather::types::{CurrentWeather, WmoCode};

    fn sample_daily(date: &str, hi: f64, lo: f64) -> DailyForecast {
        DailyForecast {
            date: date.to_string(),
            weather_code: WmoCode::ClearSky,
            temperature_max: hi,
            temperature_min: lo,
            feels_like_max: hi,
            feels_like_min: lo,
            sunrise: format!("{date}T06:30"),
            sunset: format!("{date}T19:45"),
            sunshine_duration: 40000.0,
            daylight_duration: 47700.0,
            uv_index_max: 6.0,
            precipitation_sum: 0.0,
            rain_sum: 0.0,
            snowfall_sum: 0.0,
            precipitation_probability_max: 10,
            precipitation_hours: 0.0,
            wind_speed_max: 4.0,
            wind_gusts_max: 6.0,
            wind_direction_dominant: 180,
            relative_humidity_mean: 50,
            dew_point_mean: 10.0,
            pressure_mean: 1015.0,
            cloud_cover_mean: 20,
            visibility_mean: 20000.0,
        }
    }

    fn sample_hourly(time: &str, pressure: f64, precip: f64, prob: i32) -> HourlyForecast {
        HourlyForecast {
            time: time.to_string(),
            temperature: 20.0,
            feels_like: 20.0,
            weather_code: WmoCode::ClearSky,
            is_day: true,
            wind_speed: 3.0,
            wind_direction: 180,
            wind_gusts: 5.0,
            relative_humidity: 50,
            dew_point: 10.0,
            pressure,
            cloud_cover: 10,
            visibility: 20000.0,
            uv_index: 4.0,
            precipitation: precip,
            precipitation_probability: prob,
            rain: precip,
            snowfall: 0.0,
            pm10: Some(12.0),
            pm2_5: Some(6.0),
            carbon_monoxide: None,
            nitrogen_dioxide: None,
            sulphur_dioxide: None,
            ozone: None,
            alder_pollen: None,
            birch_pollen: None,
            grass_pollen: Some(25.0),
            mugwort_pollen: None,
            olive_pollen: None,
            ragweed_pollen: None,
        }
    }

    fn sample_weather(utc_offset: i32) -> WeatherData {
        WeatherData {
            current: CurrentWeather {
                time: "2026-06-15T14:00".to_string(),
                temperature: 22.0,
                feels_like: 21.0,
                weather_code: WmoCode::ClearSky,
                is_day: true,
                wind_speed: 3.5,
                wind_direction: 180,
                wind_gusts: 6.0,
                relative_humidity: 48,
                dew_point: 11.0,
                pressure: 1016.0,
                cloud_cover: 15,
                visibility: 24000.0,
                uv_index: 5.5,
                precipitation: 0.0,
                rain: 0.0,
                snowfall: 0.0,
            },
            hourly: vec![
                sample_hourly("2026-06-15T11:00", 1012.0, 0.0, 0),
                sample_hourly("2026-06-15T12:00", 1013.0, 0.0, 0),
                sample_hourly("2026-06-15T13:00", 1014.5, 0.0, 5),
                sample_hourly("2026-06-15T14:00", 1016.0, 0.0, 5),
                sample_hourly("2026-06-15T15:00", 1016.5, 0.0, 10),
                sample_hourly("2026-06-15T16:00", 1017.0, 1.2, 70),
            ],
            daily: vec![
                sample_daily("2026-06-14", 19.0, 11.0), // yesterday (past_days=1)
                sample_daily("2026-06-15", 26.0, 14.0), // today
                sample_daily("2026-06-16", 24.0, 13.0), // tomorrow
            ],
            minutely: vec![
                MinutelyForecast { time: "2026-06-15T13:00".to_string(), precipitation: 2.0 },
                MinutelyForecast { time: "2026-06-15T14:00".to_string(), precipitation: 0.0 },
                MinutelyForecast { time: "2026-06-15T14:15".to_string(), precipitation: 0.0 },
                MinutelyForecast { time: "2026-06-15T14:30".to_string(), precipitation: 0.5 },
            ],
            air_quality: None,
            alerts: vec![],
            fetched_at: 0,
            timezone: "America/New_York".to_string(),
            utc_offset_seconds: utc_offset,
        }
    }

    #[test]
    fn today_index_skips_past_days_yesterday() {
        // 2026-06-15 18:10 UTC = 2026-06-15 14:10 EDT (UTC-4 = -14400)
        let now_utc = chrono::NaiveDate::from_ymd_opt(2026, 6, 15)
            .unwrap()
            .and_hms_opt(18, 10, 0)
            .unwrap()
            .and_utc()
            .timestamp() as u64;
        let data = sample_weather(-14400);
        assert_eq!(today_index(&data, now_utc), 1);
        assert_eq!(yesterday_day(&data, now_utc).unwrap().date, "2026-06-14");
    }

    #[test]
    fn local_iso_timezone_math_works_for_negative_and_positive_offsets() {
        // 14:00 EDT (UTC-4) == 18:00 UTC
        let expected_est = chrono::NaiveDate::from_ymd_opt(2026, 6, 15)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(parse_local_iso_to_utc("2026-06-15T14:00", -14400), Some(expected_est));

        // 14:00 JST (UTC+9 = +32400) == 05:00 UTC
        let expected_jst = chrono::NaiveDate::from_ymd_opt(2026, 6, 15)
            .unwrap()
            .and_hms_opt(5, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(parse_local_iso_to_utc("2026-06-15T14:00", 32400), Some(expected_jst));

        let data = sample_weather(-14400);
        // At 18:10 UTC (14:10 local), current_hourly_index must land on index 3 ("14:00")
        let cur = current_hourly_index(&data, (expected_est + 600) as u64);
        assert_eq!(cur, 3);
        // Recent pressure series should contain past 3h ending at 14:00 (rising 1012 -> 1016)
        assert_eq!(
            recent_pressure_series(&data, (expected_est + 600) as u64),
            vec![1012.0, 1013.0, 1014.5, 1016.0]
        );
    }

    #[test]
    fn nowcast_slices_past_and_summary_reports_imminent_rain() {
        let now_utc = chrono::NaiveDate::from_ymd_opt(2026, 6, 15)
            .unwrap()
            .and_hms_opt(18, 5, 0)
            .unwrap()
            .and_utc()
            .timestamp() as u64;
        let data = sample_weather(-14400);
        let sliced = upcoming_nowcast(&data, now_utc);
        assert_eq!(sliced.len(), 3);
        assert_eq!(sliced[0].time, "2026-06-15T14:00");
        let summary = natural_weather_summary(&data, now_utc, TemperatureUnit::Fahrenheit, TimeFormat::H12);
        assert!(summary.contains("Rain starting"), "got: {summary}");
    }

    #[test]
    fn stale_city_fetch_guard_blocks_outdated_gen_and_wrong_active_city() {
        assert!(should_apply_current_fetch(5, 5, "nyc", Some("nyc")));
        assert!(!should_apply_current_fetch(4, 5, "nyc", Some("nyc")));
        assert!(!should_apply_current_fetch(5, 5, "nyc", Some("tokyo")));
        assert!(!should_apply_current_fetch(5, 5, "nyc", None));
    }

    #[test]
    fn evict_and_clear_weather_cache_removes_memory_entries() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        WEATHER_DATA
            .resolve()
            .entries()
            .write()
            .insert("nyc".to_string(), sample_weather(-14400));
        WEATHER_DATA
            .resolve()
            .entries()
            .write()
            .insert("tokyo".to_string(), sample_weather(32400));

        evict_weather_cache_for_location("nyc");
        assert!(get_weather_for_location("nyc").is_none());
        assert!(get_weather_for_location("tokyo").is_some());

        *WEATHER_ERROR.write() = Some("stale error".to_string());
        *WEATHER_LOADING.write() = true;
        let gen_before = WEATHER_FETCH_GEN.load(Ordering::SeqCst);
        clear_all_cached_weather();
        assert!(!has_any_weather_data());
        assert!(WEATHER_ERROR.peek().is_none());
        assert!(!*WEATHER_LOADING.peek());
        assert!(WEATHER_FETCH_GEN.load(Ordering::SeqCst) > gen_before);
    }

    #[test]
    fn weather_fetch_gen_invalidation_works_outside_dioxus_runtime() {
        assert!(dioxus::core::Runtime::try_current().is_none());
        let captured = current_fetch_gen();
        invalidate_in_flight_fetches();
        let after = current_fetch_gen();
        assert!(after > captured);
        assert!(!should_apply_current_fetch(
            captured,
            after,
            "gps",
            Some("gps"),
        ));
    }

    #[test]
    fn invalidate_in_flight_fetches_resets_loading_inside_runtime_and_preserves_cache_prefix() {
        assert!(WEATHER_CACHE_KEY_PREFIX.starts_with(WEATHER_CACHE_STORAGE_NAMESPACE));
        assert_ne!(WEATHER_CACHE_KEY_PREFIX, WEATHER_CACHE_STORAGE_NAMESPACE);

        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        *WEATHER_LOADING.write() = true;
        invalidate_in_flight_fetches();
        assert!(!*WEATHER_LOADING.peek());
    }
}
