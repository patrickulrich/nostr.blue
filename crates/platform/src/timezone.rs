//! Cross-platform IANA timezone validation, listing, and wall-clock ↔ UTC conversion.
//!
//! - On native targets (`desktop`, `mobile`, `playstore`, host `cargo test`): backed by
//!   `chrono-tz` for deterministic offline IANA timezone database lookups.
//! - On Web WASM (`wasm32`): backed by the browser's built-in `Intl.DateTimeFormat` and
//!   `Intl.supportedValuesOf('timeZone')` APIs, avoiding ~768 KiB raw (~250 KiB gzip) of
//!   embedded `chrono-tz` transition tables in the WASM bundle.

use chrono::{NaiveDate, NaiveDateTime};

/// Wall-clock date/time components and UTC offset for an instant in an IANA timezone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZonedDateTimeParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Offset from UTC in seconds (`local - utc`, e.g., `-18000` for UTC-5, `+32400` for UTC+9).
    pub utc_offset_secs: i32,
    /// Short human-readable timezone abbreviation (e.g., `"EST"`, `"EDT"`, `"JST"`, `"UTC"`).
    pub tz_abbr: String,
}

impl ZonedDateTimeParts {
    /// Convert wall-clock date/time fields into a `chrono::NaiveDateTime`.
    pub fn naive_datetime(&self) -> Option<NaiveDateTime> {
        NaiveDate::from_ymd_opt(self.year, self.month, self.day)?
            .and_hms_opt(self.hour, self.minute, self.second)
    }

    /// Convert wall-clock date fields into a `chrono::NaiveDate`.
    pub fn naive_date(&self) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(self.year, self.month, self.day)
    }
}

/// Curated fallback list of common IANA timezones (used if a browser lacks
/// `Intl.supportedValuesOf('timeZone')` or when query is empty).
pub const COMMON_IANA_TIMEZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Sao_Paulo",
    "Europe/London",
    "Europe/Berlin",
    "Europe/Paris",
    "Europe/Zurich",
    "Asia/Tokyo",
    "Asia/Singapore",
    "Asia/Kolkata",
    "Australia/Sydney",
    "Pacific/Auckland",
];

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::ZonedDateTimeParts;
    use chrono::{DateTime, Duration, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
    use chrono::{Datelike, Timelike};
    use std::sync::OnceLock;

    pub fn is_valid_iana_tz(tz: &str) -> bool {
        tz.trim().parse::<chrono_tz::Tz>().is_ok()
    }

    pub fn list_iana_timezones() -> &'static [String] {
        static ALL: OnceLock<Vec<String>> = OnceLock::new();
        ALL.get_or_init(|| {
            chrono_tz::TZ_VARIANTS
                .iter()
                .map(|tz| tz.name().to_string())
                .collect()
        })
    }

    pub fn detect_local_iana_timezone() -> Option<String> {
        if let Ok(tz) = std::env::var("TZ") {
            let cleaned = tz.trim().trim_start_matches(':');
            if cleaned.parse::<chrono_tz::Tz>().is_ok() {
                return Some(cleaned.to_string());
            }
        }
        if let Ok(raw) = std::fs::read_to_string("/etc/timezone") {
            let trimmed = raw.trim();
            if trimmed.parse::<chrono_tz::Tz>().is_ok() {
                return Some(trimmed.to_string());
            }
        }
        if let Ok(link) = std::fs::read_link("/etc/localtime") {
            let path = link.to_string_lossy();
            if let Some((_, zone)) = path.split_once("zoneinfo/")
                && zone.parse::<chrono_tz::Tz>().is_ok()
            {
                return Some(zone.to_string());
            }
        }
        None
    }

    pub fn zoned_parts_from_utc(ts_secs: i64, tz: &str) -> Option<ZonedDateTimeParts> {
        let parsed: chrono_tz::Tz = tz.trim().parse().ok()?;
        let utc_dt = Utc.timestamp_opt(ts_secs, 0).single()?;
        let zoned = utc_dt.with_timezone(&parsed);
        Some(ZonedDateTimeParts {
            year: zoned.year(),
            month: zoned.month(),
            day: zoned.day(),
            hour: zoned.hour(),
            minute: zoned.minute(),
            second: zoned.second(),
            utc_offset_secs: zoned.offset().fix().local_minus_utc(),
            tz_abbr: zoned.format("%Z").to_string(),
        })
    }

    fn resolve_in_tz<T: TimeZone>(tz: T, naive: NaiveDateTime) -> Option<DateTime<T>> {
        match tz.from_local_datetime(&naive) {
            LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt),
            LocalResult::None => {
                let shifted = naive + Duration::hours(1);
                match tz.from_local_datetime(&shifted) {
                    LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt),
                    LocalResult::None => None,
                }
            }
        }
    }

    pub fn wall_clock_to_utc_secs(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        tz: &str,
    ) -> Option<i64> {
        let parsed: chrono_tz::Tz = tz.trim().parse().ok()?;
        let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)?;
        let dt = resolve_in_tz(parsed, naive)?;
        Some(dt.timestamp())
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{ZonedDateTimeParts, COMMON_IANA_TIMEZONES};
    use chrono::NaiveDate;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use wasm_bindgen::{JsCast, JsValue};

    thread_local! {
        static VALID_TZ_CACHE: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    }

    fn intl_object() -> Option<JsValue> {
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("Intl")).ok()
    }

    fn make_formatter(tz: &str, with_tz_name: bool) -> Option<JsValue> {
        let intl = intl_object()?;
        let dtf_ctor: js_sys::Function =
            js_sys::Reflect::get(&intl, &JsValue::from_str("DateTimeFormat"))
                .ok()?
                .dyn_into()
                .ok()?;
        let opts = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("timeZone"), &JsValue::from_str(tz));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("year"), &JsValue::from_str("numeric"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("month"), &JsValue::from_str("2-digit"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("day"), &JsValue::from_str("2-digit"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("hour"), &JsValue::from_str("2-digit"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("minute"), &JsValue::from_str("2-digit"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("second"), &JsValue::from_str("2-digit"));
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("hourCycle"), &JsValue::from_str("h23"));
        if with_tz_name {
            let _ = js_sys::Reflect::set(
                &opts,
                &JsValue::from_str("timeZoneName"),
                &JsValue::from_str("short"),
            );
        }
        let args = js_sys::Array::of2(&JsValue::from_str("en-US"), &opts);
        js_sys::Reflect::construct(&dtf_ctor, &args).ok()
    }

    pub fn is_valid_iana_tz(tz: &str) -> bool {
        let trimmed = tz.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return false;
        }
        VALID_TZ_CACHE.with(|cache| {
            if let Some(&cached) = cache.borrow().get(trimmed) {
                return cached;
            }
            // Reject pure numeric/offset shorthands like "+02:00" that modern Intl accepts
            // but are not canonical IANA timezone identifiers (matching chrono-tz).
            let valid = if trimmed.starts_with('+') || trimmed.starts_with('-') {
                false
            } else {
                make_formatter(trimmed, false).is_some()
            };
            let mut map = cache.borrow_mut();
            if map.len() >= 1024 {
                map.clear();
            }
            map.insert(trimmed.to_string(), valid);
            valid
        })
    }

    pub fn list_iana_timezones() -> &'static [String] {
        static ALL: OnceLock<Vec<String>> = OnceLock::new();
        ALL.get_or_init(|| {
            let mut zones = Vec::new();
            if let Some(intl) = intl_object()
                && let Ok(func_val) =
                    js_sys::Reflect::get(&intl, &JsValue::from_str("supportedValuesOf"))
                && let Ok(func) = func_val.dyn_into::<js_sys::Function>()
                && let Ok(arr_val) = func.call1(&intl, &JsValue::from_str("timeZone"))
                && let Ok(arr) = arr_val.dyn_into::<js_sys::Array>()
            {
                zones.reserve(arr.length() as usize + 1);
                for item in arr.iter() {
                    if let Some(s) = item.as_string() {
                        zones.push(s);
                    }
                }
            }
            if !zones.iter().any(|z| z == "UTC") {
                zones.insert(0, "UTC".to_string());
            }
            if zones.len() <= 1 {
                zones = COMMON_IANA_TIMEZONES.iter().map(|s| (*s).to_string()).collect();
            }
            zones
        })
    }

    pub fn detect_local_iana_timezone() -> Option<String> {
        let intl = intl_object()?;
        let dtf_ctor: js_sys::Function =
            js_sys::Reflect::get(&intl, &JsValue::from_str("DateTimeFormat"))
                .ok()?
                .dyn_into()
                .ok()?;
        let dtf = dtf_ctor.call0(&intl).ok()?;
        let resolved_fn: js_sys::Function =
            js_sys::Reflect::get(&dtf, &JsValue::from_str("resolvedOptions"))
                .ok()?
                .dyn_into()
                .ok()?;
        let opts = resolved_fn.call0(&dtf).ok()?;
        let tz = js_sys::Reflect::get(&opts, &JsValue::from_str("timeZone"))
            .ok()?
            .as_string()?;
        if is_valid_iana_tz(&tz) {
            Some(tz)
        } else {
            None
        }
    }

    pub fn zoned_parts_from_utc(ts_secs: i64, tz: &str) -> Option<ZonedDateTimeParts> {
        let trimmed = tz.trim();
        if !is_valid_iana_tz(trimmed) {
            return None;
        }
        let dtf = make_formatter(trimmed, true)?;
        let ftp_fn: js_sys::Function =
            js_sys::Reflect::get(&dtf, &JsValue::from_str("formatToParts"))
                .ok()?
                .dyn_into()
                .ok()?;
        let js_date = js_sys::Date::new(&JsValue::from_f64((ts_secs as f64) * 1000.0));
        let parts_val = ftp_fn.call1(&dtf, &js_date).ok()?;
        let parts_arr: js_sys::Array = parts_val.dyn_into().ok()?;

        let mut year: Option<i32> = None;
        let mut month: Option<u32> = None;
        let mut day: Option<u32> = None;
        let mut hour: Option<u32> = None;
        let mut minute: Option<u32> = None;
        let mut second: Option<u32> = None;
        let mut tz_abbr = String::new();

        for part in parts_arr.iter() {
            let ptype = js_sys::Reflect::get(&part, &JsValue::from_str("type"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let pval = js_sys::Reflect::get(&part, &JsValue::from_str("value"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            match ptype.as_str() {
                "year" => year = pval.parse().ok(),
                "month" => month = pval.parse().ok(),
                "day" => day = pval.parse().ok(),
                "hour" => {
                    hour = pval.parse::<u32>().ok().map(|h| if h == 24 { 0 } else { h });
                }
                "minute" => minute = pval.parse().ok(),
                "second" => second = pval.parse().ok(),
                "timeZoneName" => tz_abbr = pval,
                _ => {}
            }
        }

        let (y, mo, d, h, mi, s) = (year?, month?, day?, hour?, minute?, second?);
        let wall_as_utc = NaiveDate::from_ymd_opt(y, mo, d)?
            .and_hms_opt(h, mi, s)?
            .and_utc()
            .timestamp();
        let utc_offset_secs = i32::try_from(wall_as_utc.checked_sub(ts_secs)?).ok()?;
        if tz_abbr.is_empty() {
            tz_abbr = trimmed.to_string();
        }
        Some(ZonedDateTimeParts {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            second: s,
            utc_offset_secs,
            tz_abbr,
        })
    }

    fn wall_matches(
        p: &ZonedDateTimeParts,
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> bool {
        p.year == year
            && p.month == month
            && p.day == day
            && p.hour == hour
            && p.minute == minute
            && p.second == second
    }

    fn resolve_wall_exact(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        tz: &str,
    ) -> Option<(i64, bool)> {
        let t_wall = NaiveDate::from_ymd_opt(year, month, day)?
            .and_hms_opt(hour, minute, second)?
            .and_utc()
            .timestamp();
        // Pass 1: estimate offset near wall-as-UTC instant.
        let p1 = zoned_parts_from_utc(t_wall, tz)?;
        let t1 = t_wall - i64::from(p1.utc_offset_secs);
        // Pass 2: refine offset at the shifted UTC instant.
        let p2 = zoned_parts_from_utc(t1, tz)?;
        let t2 = t_wall - i64::from(p2.utc_offset_secs);
        let p_final = zoned_parts_from_utc(t2, tz)?;
        if wall_matches(&p_final, year, month, day, hour, minute, second) {
            // Fall-back DST fold check: if an earlier instant (-1h or -30m)
            // maps to the exact same wall clock, choose the earliest instant
            // (matching `LocalResult::Ambiguous(first, _)` in chrono-tz).
            for shift in [3600i64, 1800i64] {
                let earlier = t2 - shift;
                if let Some(pe) = zoned_parts_from_utc(earlier, tz)
                    && wall_matches(&pe, year, month, day, hour, minute, second)
                {
                    return Some((earlier, true));
                }
            }
            return Some((t2, true));
        }
        Some((t2, false))
    }

    pub fn wall_clock_to_utc_secs(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        tz: &str,
    ) -> Option<i64> {
        let trimmed = tz.trim();
        if !is_valid_iana_tz(trimmed) {
            return None;
        }
        let (ts, exact) = resolve_wall_exact(year, month, day, hour, minute, second, trimmed)?;
        if exact {
            return Some(ts);
        }
        // Spring-forward DST gap: shift wall clock +1 hour (matching `calendar_time.rs`).
        let shifted = NaiveDate::from_ymd_opt(year, month, day)?
            .and_hms_opt(hour, minute, second)?
            + chrono::Duration::hours(1);
        use chrono::{Datelike, Timelike};
        let (shifted_ts, _) = resolve_wall_exact(
            shifted.year(),
            shifted.month(),
            shifted.day(),
            shifted.hour(),
            shifted.minute(),
            shifted.second(),
            trimmed,
        )?;
        Some(shifted_ts)
    }
}

/// Returns `true` when `tz` is a recognized IANA timezone identifier (e.g. `"America/New_York"`).
pub fn is_valid_iana_tz(tz: &str) -> bool {
    imp::is_valid_iana_tz(tz)
}

/// Returns the full list of supported IANA timezone identifiers.
pub fn list_iana_timezones() -> &'static [String] {
    imp::list_iana_timezones()
}

/// Detect the runtime's local IANA timezone identifier once per session, when available.
pub fn local_iana_timezone() -> Option<&'static str> {
    static TZ: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TZ.get_or_init(imp::detect_local_iana_timezone).as_deref()
}

/// Convert a UTC Unix timestamp (seconds) into wall-clock parts, UTC offset, and abbreviation
/// for the given IANA timezone `tz`.
pub fn zoned_parts_from_utc(ts_secs: i64, tz: &str) -> Option<ZonedDateTimeParts> {
    imp::zoned_parts_from_utc(ts_secs, tz)
}

/// Convert a wall-clock date/time in IANA timezone `tz` into a UTC Unix timestamp (seconds).
///
/// Handles DST folds deterministically (earliest occurrence) and spring-forward gaps (+1 hour).
pub fn wall_clock_to_utc_secs(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    tz: &str,
) -> Option<i64> {
    imp::wall_clock_to_utc_secs(year, month, day, hour, minute, second, tz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_common_iana_timezones() {
        assert!(is_valid_iana_tz("UTC"));
        assert!(is_valid_iana_tz("America/New_York"));
        assert!(is_valid_iana_tz("Asia/Tokyo"));
        assert!(!is_valid_iana_tz(""));
        assert!(!is_valid_iana_tz("Not/A_Zone"));
    }

    #[test]
    fn converts_normal_and_dst_transitions_consistently() {
        // Summer EDT (-04:00): 2026-06-15 12:00 America/New_York == 2026-06-15 16:00 UTC
        let summer = wall_clock_to_utc_secs(2026, 6, 15, 12, 0, 0, "America/New_York").unwrap();
        let parts = zoned_parts_from_utc(summer, "America/New_York").unwrap();
        assert_eq!((parts.year, parts.month, parts.day, parts.hour, parts.minute), (2026, 6, 15, 12, 0));
        assert_eq!(parts.utc_offset_secs, -14_400);

        // Fall-back fold: 2026-11-01 01:30 America/New_York -> earliest (EDT, 05:30 UTC)
        let fold = wall_clock_to_utc_secs(2026, 11, 1, 1, 30, 0, "America/New_York").unwrap();
        let fold_parts = zoned_parts_from_utc(fold, "America/New_York").unwrap();
        assert_eq!((fold_parts.hour, fold_parts.minute, fold_parts.utc_offset_secs), (1, 30, -14_400));

        // Spring-forward gap: 2026-03-08 02:30 America/New_York -> shifted +1h (03:30 EDT, 07:30 UTC)
        let gap = wall_clock_to_utc_secs(2026, 3, 8, 2, 30, 0, "America/New_York").unwrap();
        let gap_parts = zoned_parts_from_utc(gap, "America/New_York").unwrap();
        assert_eq!((gap_parts.hour, gap_parts.minute, gap_parts.utc_offset_secs), (3, 30, -14_400));
    }
}
