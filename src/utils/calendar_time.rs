//! Pure-Rust calendar timezone, formatting, and schedule math utilities.
//!
//! All wall-clock ↔ Unix timestamp conversions use `chrono` + `chrono-tz`,
//! avoiding `#[cfg(feature = "web")]` `js_sys::Date` hacks and giving identical
//! behavior across Web (WASM), Linux Desktop, Android, and `cargo test`.
//! All "now"-relative functions accept `now_secs: u64` from
//! [`crate::platform::timestamp::now_secs`].

use chrono::{
    DateTime, Datelike, Duration, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    TimeZone, Timelike, Utc, Weekday,
};
use nostrblue_protocol::nip52::{
    date_event_inclusive_end, expand_date_range_capped, CalendarEvent, EventTime,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Maximum Unix timestamp clamped to year 9999 for chrono safety.
const MAX_TIMESTAMP: i64 = 253_402_300_799;

/// First day of the week preference for `/calendar` Month/Week views & MiniCalendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WeekStart {
    #[default]
    Monday,
    Sunday,
    Saturday,
}

impl WeekStart {
    pub fn weekday(self) -> Weekday {
        match self {
            WeekStart::Monday => Weekday::Mon,
            WeekStart::Sunday => Weekday::Sun,
            WeekStart::Saturday => Weekday::Sat,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WeekStart::Monday => "Monday",
            WeekStart::Sunday => "Sunday",
            WeekStart::Saturday => "Saturday",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WeekStart::Monday => "monday",
            WeekStart::Sunday => "sunday",
            WeekStart::Saturday => "saturday",
        }
    }

    /// 7 short weekday labels starting from `self` (e.g. `["Mon", "Tue", ..., "Sun"]`).
    pub fn short_labels(self) -> [&'static str; 7] {
        match self {
            WeekStart::Monday => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
            WeekStart::Sunday => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
            WeekStart::Saturday => ["Sat", "Sun", "Mon", "Tue", "Wed", "Thu", "Fri"],
        }
    }

    /// Single-letter weekday headers for compact MiniCalendar grids.
    pub fn narrow_labels(self) -> [&'static str; 7] {
        match self {
            WeekStart::Monday => ["M", "T", "W", "T", "F", "S", "S"],
            WeekStart::Sunday => ["S", "M", "T", "W", "T", "F", "S"],
            WeekStart::Saturday => ["S", "S", "M", "T", "W", "T", "F"],
        }
    }
}

/// Detect the viewer's IANA timezone identifier once per session, when available.
pub fn local_iana_timezone() -> Option<&'static str> {
    static TZ: OnceLock<Option<String>> = OnceLock::new();
    TZ.get_or_init(detect_local_iana_timezone).as_deref()
}

#[cfg(target_arch = "wasm32")]
fn detect_local_iana_timezone() -> Option<String> {
    use wasm_bindgen::{JsCast, JsValue};
    let intl = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("Intl")).ok()?;
    let dtf_ctor = js_sys::Reflect::get(&intl, &JsValue::from_str("DateTimeFormat")).ok()?;
    let dtf_fn: js_sys::Function = dtf_ctor.dyn_into().ok()?;
    let dtf = dtf_fn.call0(&intl).ok()?;
    let resolved_fn: js_sys::Function =
        js_sys::Reflect::get(&dtf, &JsValue::from_str("resolvedOptions"))
            .ok()?
            .dyn_into()
            .ok()?;
    let opts = resolved_fn.call0(&dtf).ok()?;
    let tz = js_sys::Reflect::get(&opts, &JsValue::from_str("timeZone"))
        .ok()?
        .as_string()?;
    if tz.parse::<chrono_tz::Tz>().is_ok() {
        Some(tz)
    } else {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn detect_local_iana_timezone() -> Option<String> {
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

fn clamp_ts(ts: u64) -> i64 {
    i64::try_from(ts).unwrap_or(MAX_TIMESTAMP).min(MAX_TIMESTAMP)
}

/// Convert a Unix timestamp (seconds) into a `DateTime<Local>`.
pub fn local_datetime_from_ts(ts: u64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(clamp_ts(ts), 0).single()
}

/// Convert a Unix timestamp (seconds) into a local `NaiveDate`.
pub fn local_date_from_ts(ts: u64) -> Option<NaiveDate> {
    local_datetime_from_ts(ts).map(|dt| dt.date_naive())
}

/// Local `YYYY-MM-DD` date string for the given sanctioned clock `now_secs`.
pub fn today_local_date(now_secs: u64) -> String {
    local_date_from_ts(now_secs)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Resolve a local `NaiveDate` at `00:00:00` to its Unix epoch seconds, handling
/// DST transitions gracefully.
pub fn local_midnight_ts(date: NaiveDate) -> Option<u64> {
    let naive = date.and_time(NaiveTime::MIN);
    let dt = match Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(first, _) => first,
        LocalResult::None => {
            // Spring-forward gap at midnight: advance 1 hour.
            let shifted = naive + Duration::hours(1);
            match Local.from_local_datetime(&shifted) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => dt,
                LocalResult::None => return None,
            }
        }
    };
    u64::try_from(dt.timestamp()).ok()
}

/// Start and exclusive end timestamps `[start, end)` of today in the viewer's
/// local timezone.
pub fn local_day_bounds(now_secs: u64) -> (u64, u64) {
    let Some(today) = local_date_from_ts(now_secs) else {
        let start = now_secs - (now_secs % 86_400);
        return (start, start + 86_400);
    };
    let start = local_midnight_ts(today).unwrap_or(now_secs - (now_secs % 86_400));
    let end = today
        .succ_opt()
        .and_then(local_midnight_ts)
        .unwrap_or(start + 86_400);
    (start, end)
}

/// Start and exclusive end timestamps `[start, end)` of tomorrow in the viewer's
/// local timezone.
pub fn local_tomorrow_bounds(now_secs: u64) -> (u64, u64) {
    let Some(today) = local_date_from_ts(now_secs) else {
        let start = (now_secs - (now_secs % 86_400)) + 86_400;
        return (start, start + 86_400);
    };
    let Some(tomorrow) = today.succ_opt() else {
        return local_day_bounds(now_secs);
    };
    let start = local_midnight_ts(tomorrow).unwrap_or(now_secs + 86_400);
    let end = tomorrow
        .succ_opt()
        .and_then(local_midnight_ts)
        .unwrap_or(start + 86_400);
    (start, end)
}

/// Start and exclusive end timestamps `[start, end)` of "This Weekend" (local).
///
/// - Mon–Fri: upcoming Saturday 00:00 → Monday 00:00.
/// - Saturday or Sunday: today 00:00 → Monday 00:00.
pub fn this_weekend_bounds(now_secs: u64) -> (u64, u64) {
    let Some(today) = local_date_from_ts(now_secs) else {
        return local_day_bounds(now_secs);
    };
    let (sat_or_today, monday) = match today.weekday() {
        Weekday::Sat => (today, today + Duration::days(2)),
        Weekday::Sun => (today, today + Duration::days(1)),
        wd => {
            let days_to_sat = (5i64 - i64::from(wd.num_days_from_monday())).max(0);
            let sat = today + Duration::days(days_to_sat);
            (sat, sat + Duration::days(2))
        }
    };
    let start = local_midnight_ts(sat_or_today).unwrap_or(now_secs);
    let end = local_midnight_ts(monday).unwrap_or(start + 2 * 86_400);
    (start, end)
}

/// Start and exclusive end timestamps `[start, end)` of "This Week" (local,
/// today 00:00 through 7 days ahead).
pub fn local_this_week_bounds(now_secs: u64) -> (u64, u64) {
    let (start, _) = local_day_bounds(now_secs);
    let end = local_date_from_ts(now_secs)
        .and_then(|d| d.checked_add_signed(Duration::days(7)))
        .and_then(local_midnight_ts)
        .unwrap_or(start + 7 * 86_400);
    (start, end)
}

/// Start and exclusive end timestamps `[start, end)` of "This Month" (local,
/// today 00:00 through 30 days ahead).
pub fn local_this_month_bounds(now_secs: u64) -> (u64, u64) {
    let (start, _) = local_day_bounds(now_secs);
    let end = local_date_from_ts(now_secs)
        .and_then(|d| d.checked_add_signed(Duration::days(30)))
        .and_then(local_midnight_ts)
        .unwrap_or(start + 30 * 86_400);
    (start, end)
}

/// Convert a wall-clock `(YYYY-MM-DD, HH:MM)` pair in an optional IANA `tzid`
/// into a UTC Unix timestamp in seconds.
///
/// When `tzid` is `None` or blank, interprets wall-clock time in the viewer's
/// local timezone (`chrono::Local`). Handles DST folds (`earliest`) and spring
/// gaps (+1 hour) deterministically without panicking.
pub fn wall_clock_to_timestamp(date: &str, time: &str, tzid: Option<&str>) -> Option<u64> {
    let d = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()?;
    let t = NaiveTime::parse_from_str(time.trim(), "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(time.trim(), "%H:%M:%S"))
        .ok()?;
    let naive = d.and_time(t);
    let tz_clean = tzid.map(str::trim).filter(|s| !s.is_empty());
    if let Some(tz_str) = tz_clean {
        let tz: chrono_tz::Tz = tz_str.parse().ok()?;
        let dt = resolve_in_tz(tz, naive)?;
        u64::try_from(dt.timestamp()).ok()
    } else {
        let dt = resolve_in_tz(Local, naive)?;
        u64::try_from(dt.timestamp()).ok()
    }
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

/// Convert a UTC Unix timestamp into `(YYYY-MM-DD, HH:MM)` wall-clock strings
/// in `tzid` (or viewer local timezone when `tzid` is `None` / invalid).
pub fn timestamp_to_wall_clock(ts: u64, tzid: Option<&str>) -> Option<(String, String)> {
    let utc_dt = Utc.timestamp_opt(clamp_ts(ts), 0).single()?;
    if let Some(tz) = tzid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<chrono_tz::Tz>().ok())
    {
        let zoned = utc_dt.with_timezone(&tz);
        return Some((
            zoned.format("%Y-%m-%d").to_string(),
            zoned.format("%H:%M").to_string(),
        ));
    }
    let local = utc_dt.with_timezone(&Local);
    Some((
        local.format("%Y-%m-%d").to_string(),
        local.format("%H:%M").to_string(),
    ))
}

/// Return the 7 `YYYY-MM-DD` date strings of the week containing `date_str`,
/// starting on `week_start`.
pub fn week_dates(date_str: &str, week_start: WeekStart) -> Vec<String> {
    let Ok(date) = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d") else {
        return Vec::new();
    };
    let start_wd = week_start.weekday().num_days_from_monday() as i64;
    let cur_wd = date.weekday().num_days_from_monday() as i64;
    let back = (cur_wd - start_wd).rem_euclid(7);
    let Some(first) = date.checked_sub_signed(Duration::days(back)) else {
        return Vec::new();
    };
    (0..7i64)
        .filter_map(|i| first.checked_add_signed(Duration::days(i)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .collect()
}

/// Return a 6-week (42-cell) month grid of `YYYY-MM-DD` date strings for the
/// month containing `date_str`, starting each row on `week_start`.
pub fn month_grid_dates(date_str: &str, week_start: WeekStart) -> Vec<String> {
    let parts: Vec<&str> = date_str.split('-').collect();
    if parts.len() < 2 {
        return Vec::new();
    }
    let (Ok(year), Ok(month)) = (parts[0].parse::<i32>(), parts[1].parse::<u32>()) else {
        return Vec::new();
    };
    let Some(first_of_month) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Vec::new();
    };
    let start_wd = week_start.weekday().num_days_from_monday() as i64;
    let first_wd = first_of_month.weekday().num_days_from_monday() as i64;
    let back = (first_wd - start_wd).rem_euclid(7);
    let Some(grid_start) = first_of_month.checked_sub_signed(Duration::days(back)) else {
        return Vec::new();
    };
    (0..42i64)
        .filter_map(|i| grid_start.checked_add_signed(Duration::days(i)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .collect()
}

/// Return all local `YYYY-MM-DD` day keys covered by a [`CalendarEvent`]
/// (capped at 366 days).
///
/// - Kind `31922`: interprets `end` as NIP-52 exclusive (a single-day event on
///   `2026-05-10` with `end = 2026-05-11` returns `["2026-05-10"]`).
/// - Kind `31923`: converts `start` and `end` into viewer local dates; if `end`
///   lands exactly at local `00:00:00` after `start`, subtracts 1 second so the
///   event does not spill onto the next day.
pub fn event_local_day_range(event: &CalendarEvent) -> Vec<String> {
    match &event.start {
        EventTime::Date(start_str) => {
            let end_str = match &event.end {
                Some(EventTime::Date(e)) => Some(e.as_str()),
                _ => None,
            };
            let inclusive_end = date_event_inclusive_end(start_str, end_str)
                .unwrap_or_else(|| start_str.clone());
            expand_date_range_capped(start_str, &inclusive_end)
        }
        EventTime::Timestamp(start_ts) | EventTime::LocalDateTime { timestamp: start_ts, .. } => {
            let Some(start_dt) = local_datetime_from_ts(*start_ts) else {
                return Vec::new();
            };
            let start_day = start_dt.date_naive();
            let end_day = event
                .end_timestamp()
                .filter(|&end_ts| end_ts > *start_ts)
                .and_then(|end_ts| {
                    let end_dt = local_datetime_from_ts(end_ts)?;
                    if end_dt.hour() == 0 && end_dt.minute() == 0 && end_dt.second() == 0 {
                        local_date_from_ts(end_ts.saturating_sub(1))
                    } else {
                        Some(end_dt.date_naive())
                    }
                })
                .unwrap_or(start_day)
                .max(start_day);
            expand_date_range_capped(
                &start_day.format("%Y-%m-%d").to_string(),
                &end_day.format("%Y-%m-%d").to_string(),
            )
        }
    }
}

/// Format an `(hour, minute)` wall-clock time as `"2:30 PM"` (12h) or `"14:30"` (24h).
pub fn format_time_of_day(hour: u32, minute: u32, use_24h: bool) -> String {
    if use_24h {
        format!("{hour:02}:{minute:02}")
    } else {
        let (h12, suffix) = match hour % 24 {
            0 => (12, "AM"),
            1..=11 => (hour, "AM"),
            12 => (12, "PM"),
            h => (h - 12, "PM"),
        };
        if minute == 0 {
            format!("{h12} {suffix}")
        } else {
            format!("{h12}:{minute:02} {suffix}")
        }
    }
}

/// Format a `DateTime` time-of-day respecting `use_24h`.
pub fn format_dt_time<T: TimeZone>(dt: &DateTime<T>, use_24h: bool) -> String {
    format_time_of_day(dt.hour(), dt.minute(), use_24h)
}

/// Format a calendar event's start (and optional end) in the viewer's local
/// timezone (or exact civil dates for kind `31922`).
pub fn format_event_range_local(
    start: &EventTime,
    end: Option<&EventTime>,
    use_24h: bool,
) -> String {
    match start {
        EventTime::Date(start_str) => {
            let Some(sd) = NaiveDate::parse_from_str(start_str, "%Y-%m-%d").ok() else {
                return start_str.clone();
            };
            let end_str = match end {
                Some(EventTime::Date(e)) => Some(e.as_str()),
                _ => None,
            };
            let inc_end = date_event_inclusive_end(start_str, end_str)
                .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
                .unwrap_or(sd);
            if inc_end == sd {
                format!("{} · All day", sd.format("%a, %b %-d, %Y"))
            } else if inc_end.year() == sd.year() && inc_end.month() == sd.month() {
                format!(
                    "{}–{}, {} · All day",
                    sd.format("%b %-d"),
                    inc_end.day(),
                    sd.year()
                )
            } else if inc_end.year() == sd.year() {
                format!(
                    "{} – {}, {} · All day",
                    sd.format("%b %-d"),
                    inc_end.format("%b %-d"),
                    sd.year()
                )
            } else {
                format!(
                    "{} – {} · All day",
                    sd.format("%b %-d, %Y"),
                    inc_end.format("%b %-d, %Y")
                )
            }
        }
        EventTime::Timestamp(start_ts) | EventTime::LocalDateTime { timestamp: start_ts, .. } => {
            let Some(s_dt) = local_datetime_from_ts(*start_ts) else {
                return "TBD".to_string();
            };
            let s_time = format_dt_time(&s_dt, use_24h);
            let end_ts = end.and_then(EventTime::to_timestamp);
            if let Some(e_ts) = end_ts.filter(|&e| e > *start_ts)
                && let Some(e_dt) = local_datetime_from_ts(e_ts)
            {
                let e_time = format_dt_time(&e_dt, use_24h);
                if e_dt.date_naive() == s_dt.date_naive() {
                    return format!("{} · {s_time} – {e_time}", s_dt.format("%a, %b %-d"));
                }
                return format!(
                    "{}, {s_time} – {}, {e_time}",
                    s_dt.format("%b %-d"),
                    e_dt.format("%b %-d")
                );
            }
            format!("{} · {s_time}", s_dt.format("%a, %b %-d"))
        }
    }
}

/// Format the smart dual-clock venue timezone line for timed events.
///
/// Returns `None` when `start_tzid` is missing/invalid OR when the venue
/// timezone has the exact same UTC offset as the viewer's local clock at
/// `start_ts` (avoiding redundant clutter).
pub fn format_venue_tz_line(
    start_ts: u64,
    end_ts: Option<u64>,
    start_tzid: Option<&str>,
    end_tzid: Option<&str>,
    use_24h: bool,
) -> Option<String> {
    let tz_str = start_tzid.map(str::trim).filter(|s| !s.is_empty())?;
    let venue_tz: chrono_tz::Tz = tz_str.parse().ok()?;
    let utc_start = Utc.timestamp_opt(clamp_ts(start_ts), 0).single()?;
    let local_start = utc_start.with_timezone(&Local);
    let venue_start = utc_start.with_timezone(&venue_tz);

    if venue_start.offset().fix().local_minus_utc() == local_start.offset().fix().local_minus_utc()
    {
        return None;
    }

    let tz_abbr = venue_start.format("%Z").to_string();
    let s_time = format_dt_time(&venue_start, use_24h);
    if let Some(e_ts) = end_ts.filter(|&e| e > start_ts)
        && let Some(utc_end) = Utc.timestamp_opt(clamp_ts(e_ts), 0).single()
    {
        let end_tz = end_tzid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<chrono_tz::Tz>().ok())
            .unwrap_or(venue_tz);
        let venue_end = utc_end.with_timezone(&end_tz);
        let e_time = format_dt_time(&venue_end, use_24h);
        if venue_end.date_naive() == venue_start.date_naive() {
            return Some(format!(
                "{s_time} – {e_time} {tz_abbr} ({tz_str})"
            ));
        }
        return Some(format!(
            "{} {s_time} – {} {e_time} {tz_abbr}",
            venue_start.format("%b %-d"),
            venue_end.format("%b %-d")
        ));
    }
    Some(format!("{s_time} {tz_abbr} ({tz_str})"))
}

/// Format a concise relative status/countdown pill for an event.
pub fn format_relative_countdown(start_ts: u64, end_ts: u64, now_secs: u64) -> Option<String> {
    if start_ts == 0 {
        return None;
    }
    if now_secs >= start_ts && now_secs < end_ts {
        return Some("Happening now".to_string());
    }
    if now_secs >= end_ts {
        return Some("Ended".to_string());
    }
    let delta = start_ts.saturating_sub(now_secs);
    if delta < 3_600 {
        let mins = (delta / 60).max(1);
        Some(format!("In {mins}m"))
    } else if delta < 86_400 {
        let hours = delta / 3_600;
        let mins = (delta % 3_600) / 60;
        if mins >= 10 {
            Some(format!("In {hours}h {mins}m"))
        } else {
            Some(format!("In {hours}h"))
        }
    } else if delta < 7 * 86_400 {
        let days = delta / 86_400;
        if days == 1 {
            Some("Tomorrow".to_string())
        } else {
            Some(format!("In {days} days"))
        }
    } else {
        None
    }
}

/// Return `(MONTH_ABBR, DAY_NUM)` for the scannable `DEC / 18` calendar date tile.
pub fn date_tile_parts(start: &EventTime) -> (String, String) {
    match start {
        EventTime::Date(d) => NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .map(|nd| {
                (
                    nd.format("%b").to_string().to_uppercase(),
                    nd.day().to_string(),
                )
            })
            .unwrap_or_else(|_| ("TBD".to_string(), "—".to_string())),
        EventTime::Timestamp(ts) | EventTime::LocalDateTime { timestamp: ts, .. } => {
            local_date_from_ts(*ts)
                .map(|nd| {
                    (
                        nd.format("%b").to_string().to_uppercase(),
                        nd.day().to_string(),
                    )
                })
                .unwrap_or_else(|| ("TBD".to_string(), "—".to_string()))
        }
    }
}

/// Compute bookable UTC time slots from an [`nostrblue_protocol::nips::nip52::AvailabilityTemplate`]
/// over `days` calendar days starting from `start_date` (`YYYY-MM-DD`, interpreted in the
/// template's IANA timezone or UTC if absent), subtracting `busy_intervals` and respecting
/// `duration_minutes`, `interval_minutes`, `buffer_before`, `buffer_after`, `min_notice_days`,
/// and `max_advance_days`.
pub fn compute_available_slots(
    template: &nostrblue_protocol::nips::nip52::AvailabilityTemplate,
    busy_intervals: &[(u64, u64)],
    start_date: &str,
    days: usize,
    now_secs: u64,
) -> Vec<nostrblue_protocol::nips::nip52::AvailableSlot> {
    use nostrblue_protocol::ics_rrule::{parse_rfc5545_weekday, weekday_to_rfc5545};
    use nostrblue_protocol::nips::nip52::{filter_busy_slots, AvailableSlot};

    let duration_secs = u64::from(template.duration_minutes) * 60;
    if duration_secs == 0 || template.schedule.is_empty() || days == 0 {
        return Vec::new();
    }
    let step_secs = u64::from(
        template
            .interval_minutes
            .filter(|&m| m > 0)
            .unwrap_or(template.duration_minutes),
    ) * 60;
    let Ok(base_date) = NaiveDate::parse_from_str(start_date.trim(), "%Y-%m-%d") else {
        return Vec::new();
    };
    let tz_str = template
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UTC");

    let mut candidates = Vec::new();
    for day_offset in 0..days.min(60) {
        let Some(date) = base_date.checked_add_signed(Duration::days(day_offset as i64)) else {
            break;
        };
        let day_code = weekday_to_rfc5545(date.weekday());
        let date_str = date.format("%Y-%m-%d").to_string();
        for entry in &template.schedule {
            let entry_code = parse_rfc5545_weekday(&entry.day).map(weekday_to_rfc5545);
            if entry_code != Some(day_code) {
                continue;
            }
            let Some(win_start) = wall_clock_to_timestamp(&date_str, &entry.start_time, Some(tz_str))
            else {
                continue;
            };
            let Some(win_end) = wall_clock_to_timestamp(&date_str, &entry.end_time, Some(tz_str))
            else {
                continue;
            };
            if win_end < win_start.saturating_add(duration_secs) {
                continue;
            }
            let mut cursor = win_start;
            while cursor.saturating_add(duration_secs) <= win_end {
                candidates.push(AvailableSlot {
                    start: cursor,
                    end: cursor + duration_secs,
                });
                cursor = cursor.saturating_add(step_secs);
            }
        }
    }

    candidates.sort_by_key(|s| s.start);
    candidates.dedup();

    let min_start = now_secs
        .saturating_add(u64::from(template.min_notice_days.unwrap_or(0)) * 86_400)
        .max(now_secs.saturating_add(300));
    let max_start = template
        .max_advance_days
        .filter(|&d| d > 0)
        .map(|d| now_secs.saturating_add(u64::from(d) * 86_400));

    filter_busy_slots(
        candidates,
        busy_intervals,
        u64::from(template.buffer_before.unwrap_or(0)) * 60,
        u64::from(template.buffer_after.unwrap_or(0)) * 60,
        min_start,
        max_start,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_respects_iana_timezone_and_dst() {
        // 2026-01-15 09:00 America/New_York is EST (UTC-5) => 14:00Z
        let winter = wall_clock_to_timestamp("2026-01-15", "09:00", Some("America/New_York"))
            .expect("winter");
        let winter_utc = Utc.timestamp_opt(winter as i64, 0).single().unwrap();
        assert_eq!(winter_utc.format("%Y-%m-%d %H:%M").to_string(), "2026-01-15 14:00");

        // 2026-07-15 09:00 America/New_York is EDT (UTC-4) => 13:00Z
        let summer = wall_clock_to_timestamp("2026-07-15", "09:00", Some("America/New_York"))
            .expect("summer");
        let summer_utc = Utc.timestamp_opt(summer as i64, 0).single().unwrap();
        assert_eq!(summer_utc.format("%Y-%m-%d %H:%M").to_string(), "2026-07-15 13:00");

        // Round-trip back into America/New_York wall clock
        assert_eq!(
            timestamp_to_wall_clock(summer, Some("America/New_York")),
            Some(("2026-07-15".to_string(), "09:00".to_string()))
        );
    }

    #[test]
    fn week_and_month_grids_respect_monday_and_sunday_start() {
        // 2026-12-16 is a Wednesday
        let mon_week = week_dates("2026-12-16", WeekStart::Monday);
        assert_eq!(mon_week.len(), 7);
        assert_eq!(mon_week[0], "2026-12-14"); // Monday
        assert_eq!(mon_week[6], "2026-12-20"); // Sunday

        let sun_week = week_dates("2026-12-16", WeekStart::Sunday);
        assert_eq!(sun_week[0], "2026-12-13"); // Sunday
        assert_eq!(sun_week[6], "2026-12-19"); // Saturday

        let mon_month = month_grid_dates("2026-12-16", WeekStart::Monday);
        assert_eq!(mon_month.len(), 42);
        // 2026-12-01 is Tuesday, so Monday-start grid begins on 2026-11-30
        assert_eq!(mon_month[0], "2026-11-30");
    }

    #[test]
    fn format_12h_and_24h_times() {
        assert_eq!(format_time_of_day(0, 0, false), "12 AM");
        assert_eq!(format_time_of_day(13, 30, false), "1:30 PM");
        assert_eq!(format_time_of_day(13, 30, true), "13:30");
        assert_eq!(format_time_of_day(9, 5, true), "09:05");
    }

    #[test]
    fn countdown_labels_cover_active_upcoming_and_ended() {
        assert_eq!(
            format_relative_countdown(1_000, 2_000, 1_500),
            Some("Happening now".to_string())
        );
        assert_eq!(
            format_relative_countdown(1_000, 2_000, 2_500),
            Some("Ended".to_string())
        );
        assert_eq!(
            format_relative_countdown(3_600, 7_200, 1_800),
            Some("In 30m".to_string())
        );
    }

    #[test]
    fn venue_tz_line_renders_for_different_offset_zone() {
        // Test against a fixed UTC timestamp in Pacific/Kiritimati (UTC+14) vs Pacific/Niue (UTC-11):
        // At least one of these two extreme offsets MUST differ from any host local timezone.
        let ts = 1_768_485_600u64; // 2026-01-15 14:00:00Z
        let east = format_venue_tz_line(ts, Some(ts + 3600), Some("Pacific/Kiritimati"), None, false);
        let west = format_venue_tz_line(ts, Some(ts + 3600), Some("Pacific/Niue"), None, false);
        assert!(east.is_some() || west.is_some());
    }

    #[test]
    fn compute_available_slots_respects_schedule_tz_buffers_and_busy_blocks() {
        use nostrblue_protocol::nips::nip52::{AvailabilityTemplate, ScheduleEntry};
        // 2026-01-12 is a Monday.
        let template = AvailabilityTemplate {
            d_tag: "consult".into(),
            event_id: "ev1".into(),
            pubkey: "aa".repeat(32),
            naddr: "naddr1test".into(),
            coordinate: format!("31926:{}:consult", "aa".repeat(32)),
            created_at: 1,
            title: "30m Chat".into(),
            duration_minutes: 30,
            interval_minutes: Some(30),
            buffer_before: Some(0),
            buffer_after: Some(15),
            timezone: Some("UTC".into()),
            min_notice_days: Some(0),
            max_advance_days: Some(7),
            amount_sats: None,
            schedule: vec![ScheduleEntry {
                day: "MO".into(),
                start_time: "09:00".into(),
                end_time: "11:00".into(),
            }],
        };
        let mon_09_00 = wall_clock_to_timestamp("2026-01-12", "09:00", Some("UTC")).unwrap();
        let mon_09_30 = mon_09_00 + 1800;
        let mon_10_00 = mon_09_00 + 3600;
        let mon_10_30 = mon_09_00 + 5400;
        // Block 09:40..10:00 => eliminates 09:30 slot (direct overlap) AND 09:00 slot (15m buffer_after => ends 09:45 > 09:40)!
        let busy = vec![(mon_09_00 + 2400, mon_10_00)];
        let slots = compute_available_slots(&template, &busy, "2026-01-12", 2, mon_09_00 - 3600);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].start, mon_10_00);
        assert_eq!(slots[1].start, mon_10_30);
        let _ = mon_09_30;
    }
}
