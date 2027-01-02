//! Pure-Rust bounded RFC 5545 `RRULE` recurrence parser and expander.
//!
//! Expands common iCalendar recurrence rules (`DAILY`, `WEEKLY`, `MONTHLY`,
//! `YEARLY`) with `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY`, `BYMONTHDAY`, and
//! `EXDATE` exclusions, clipped to a caller-supplied `[window_start, window_end]`
//! range and capped at [`MAX_EXPANDED_OCCURRENCES`] so pathological feeds can
//! never exhaust memory or CPU.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};
use std::collections::HashSet;

/// Hard ceiling on expanded occurrences per single VEVENT to guard against
/// runaway rules (e.g., `FREQ=DAILY` from 1970 with no `UNTIL`).
pub const MAX_EXPANDED_OCCURRENCES: usize = 500;

/// Supported RFC 5545 recurrence frequencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RruleFreq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// Optional ordinal + weekday selector (e.g., `MO`, `2TU`, `-1FR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByDay {
    /// Optional nth weekday within month (`1..=5` or `-5..=-1`).
    pub ordinal: Option<i8>,
    pub weekday: Weekday,
}

/// Parsed RFC 5545 `RRULE` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rrule {
    pub freq: RruleFreq,
    pub interval: u32,
    pub count: Option<usize>,
    /// Inclusive UTC bound in Unix seconds (for date-only `UNTIL=YYYYMMDD`, set
    /// to end-of-day `23:59:59Z`).
    pub until: Option<i64>,
    pub by_day: Vec<ByDay>,
    pub by_month_day: Vec<i8>,
    pub wkst: Weekday,
}

/// Parse an RFC 5545 weekday token (`MO..SU`) with optional signed ordinal
/// prefix (`2TU`, `-1FR`).
pub fn parse_by_day(token: &str) -> Option<ByDay> {
    let trimmed = token.trim().to_ascii_uppercase();
    if !trimmed.is_ascii() || trimmed.len() < 2 {
        return None;
    }
    let split = trimmed.len() - 2;
    let (ord_str, day_str) = trimmed.split_at(split);
    let weekday = parse_rfc5545_weekday(day_str)?;
    let ordinal = if ord_str.is_empty() {
        None
    } else {
        let ord = ord_str.parse::<i8>().ok()?;
        if ord == 0 || !(-5..=5).contains(&ord) {
            return None;
        }
        Some(ord)
    };
    Some(ByDay { ordinal, weekday })
}

/// Parse a two-letter RFC 5545 weekday (`MO`, `TU`, `WE`, `TH`, `FR`, `SA`, `SU`).
pub fn parse_rfc5545_weekday(day: &str) -> Option<Weekday> {
    match day.trim().to_ascii_uppercase().as_str() {
        "MO" | "MONDAY" => Some(Weekday::Mon),
        "TU" | "TUESDAY" => Some(Weekday::Tue),
        "WE" | "WEDNESDAY" => Some(Weekday::Wed),
        "TH" | "THURSDAY" => Some(Weekday::Thu),
        "FR" | "FRIDAY" => Some(Weekday::Fri),
        "SA" | "SATURDAY" => Some(Weekday::Sat),
        "SU" | "SUNDAY" => Some(Weekday::Sun),
        _ => None,
    }
}

/// Format a [`Weekday`] as its canonical two-letter RFC 5545 code (`MO..SU`).
pub fn weekday_to_rfc5545(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

/// Parse an RFC 5545 `RRULE:` value string (without the leading `RRULE:` name).
pub fn parse_rrule(raw: &str) -> Option<Rrule> {
    let mut freq: Option<RruleFreq> = None;
    let mut interval: u32 = 1;
    let mut count: Option<usize> = None;
    let mut until: Option<i64> = None;
    let mut by_day: Vec<ByDay> = Vec::new();
    let mut by_month_day: Vec<i8> = Vec::new();
    let mut wkst = Weekday::Mon;

    for part in raw.trim().split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_uppercase();
        let val = v.trim();
        match key.as_str() {
            "FREQ" => {
                freq = match val.to_ascii_uppercase().as_str() {
                    "DAILY" => Some(RruleFreq::Daily),
                    "WEEKLY" => Some(RruleFreq::Weekly),
                    "MONTHLY" => Some(RruleFreq::Monthly),
                    "YEARLY" => Some(RruleFreq::Yearly),
                    _ => return None,
                };
            }
            "INTERVAL" => {
                if let Ok(n) = val.parse::<u32>()
                    && n >= 1
                {
                    interval = n;
                }
            }
            "COUNT" => {
                if let Ok(n) = val.parse::<usize>()
                    && n >= 1
                {
                    count = Some(n);
                }
            }
            "UNTIL" => {
                until = parse_ics_until(val);
            }
            "BYDAY" => {
                for tok in val.split(',') {
                    if let Some(bd) = parse_by_day(tok) {
                        by_day.push(bd);
                    }
                }
            }
            "BYMONTHDAY" => {
                for tok in val.split(',') {
                    if let Ok(d) = tok.trim().parse::<i8>()
                        && d != 0
                        && (-31..=31).contains(&d)
                    {
                        by_month_day.push(d);
                    }
                }
            }
            "WKST" => {
                if let Some(w) = parse_rfc5545_weekday(val) {
                    wkst = w;
                }
            }
            _ => {}
        }
    }

    Some(Rrule {
        freq: freq?,
        interval,
        count,
        until,
        by_day,
        by_month_day,
        wkst,
    })
}

fn parse_ics_until(val: &str) -> Option<i64> {
    let trimmed = val.trim();
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(trimmed, "%Y%m%d").ok()?;
        let end_of_day = date.and_hms_opt(23, 59, 59)?;
        return Some(end_of_day.and_utc().timestamp());
    }
    let clean = trimmed.trim_end_matches('Z');
    let naive = NaiveDateTime::parse_from_str(clean, "%Y%m%dT%H%M%S").ok()?;
    Some(naive.and_utc().timestamp())
}

/// Expand occurrence start timestamps (Unix seconds) for a recurring timed event
/// starting at `dtstart_ts` (Unix seconds, UTC), honoring `exdates` (excluded
/// start timestamps in Unix seconds) and clipping emitted occurrences to
/// `[window_start, window_end]` (with `duration_secs` used so an occurrence
/// that started before `window_start` but ends inside the window is kept).
pub fn expand_rrule_timestamps(
    dtstart_ts: i64,
    duration_secs: i64,
    rule: &Rrule,
    exdates: &HashSet<i64>,
    window_start: i64,
    window_end: i64,
) -> Vec<i64> {
    let Some(start_dt) = Utc.timestamp_opt(dtstart_ts, 0).single() else {
        return Vec::new();
    };
    let start_date = start_dt.date_naive();
    let start_time = start_dt.time();
    let effective_end = rule.until.map_or(window_end, |u| u.min(window_end));
    if effective_end < dtstart_ts {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut emitted_total = 0usize; // tracks COUNT across all occurrences from dtstart
    let max_iterations = 20_000usize;

    let push_candidate = |dt: NaiveDateTime, out: &mut Vec<i64>, count_seen: &mut usize| -> bool {
        let ts = dt.and_utc().timestamp();
        if ts < dtstart_ts {
            return true;
        }
        if let Some(until) = rule.until
            && ts > until
        {
            return false;
        }
        if ts > window_end {
            return false;
        }
        *count_seen += 1;
        if !exdates.contains(&ts) && ts.saturating_add(duration_secs.max(0)) >= window_start {
            out.push(ts);
        }
        if out.len() >= MAX_EXPANDED_OCCURRENCES {
            return false;
        }
        if let Some(max_count) = rule.count
            && *count_seen >= max_count
        {
            return false;
        }
        true
    };

    let interval = i64::from(rule.interval.max(1));

    match rule.freq {
        RruleFreq::Daily => {
            let mut day = start_date;
            for _ in 0..max_iterations {
                if !push_candidate(day.and_time(start_time), &mut out, &mut emitted_total) {
                    break;
                }
                let Some(delta) = Duration::try_days(interval) else {
                    break;
                };
                let Some(next) = day.checked_add_signed(delta) else {
                    break;
                };
                day = next;
            }
        }
        RruleFreq::Weekly => {
            let target_days: Vec<Weekday> = if rule.by_day.is_empty() {
                vec![start_date.weekday()]
            } else {
                rule.by_day.iter().map(|b| b.weekday).collect()
            };
            let week_step = interval.checked_mul(7);
            // Anchor to the start of `start_date`'s week based on `wkst`.
            let offset_from_wkst =
                (start_date.weekday().num_days_from_monday() as i64
                    - rule.wkst.num_days_from_monday() as i64)
                    .rem_euclid(7);
            let mut week_anchor = match start_date.checked_sub_signed(Duration::days(offset_from_wkst)) {
                Some(d) => d,
                None => return out,
            };

            'weeks: for _ in 0..max_iterations {
                let mut week_dates: Vec<NaiveDate> = Vec::with_capacity(7);
                for offset in 0..7i64 {
                    if let Some(d) = week_anchor.checked_add_signed(Duration::days(offset))
                        && target_days.contains(&d.weekday())
                    {
                        week_dates.push(d);
                    }
                }
                for d in week_dates {
                    if !push_candidate(d.and_time(start_time), &mut out, &mut emitted_total) {
                        break 'weeks;
                    }
                }
                let Some(delta) = week_step.and_then(Duration::try_days) else {
                    break;
                };
                let Some(next_week) = week_anchor.checked_add_signed(delta) else {
                    break;
                };
                week_anchor = next_week;
            }
        }
        RruleFreq::Monthly => {
            let mut year = start_date.year();
            let mut month = start_date.month() as i32;
            'months: for _ in 0..max_iterations {
                let candidates = monthly_candidate_dates(year, month, start_date.day(), rule);
                for d in candidates {
                    if !push_candidate(d.and_time(start_time), &mut out, &mut emitted_total) {
                        break 'months;
                    }
                }
                let Some(total_months) = i64::from(year)
                    .checked_mul(12)
                    .and_then(|m| m.checked_add(i64::from(month - 1)))
                    .and_then(|m| m.checked_add(interval))
                else {
                    break;
                };
                let next_year = total_months.div_euclid(12);
                if next_year > 9999 {
                    break;
                }
                let Ok(next_year_i32) = i32::try_from(next_year) else {
                    break;
                };
                year = next_year_i32;
                month = (total_months.rem_euclid(12) + 1) as i32;
            }
        }
        RruleFreq::Yearly => {
            let mut year = start_date.year();
            for _ in 0..max_iterations {
                if let Some(d) = NaiveDate::from_ymd_opt(year, start_date.month(), start_date.day())
                    && !push_candidate(d.and_time(start_time), &mut out, &mut emitted_total)
                {
                    break;
                }
                let Some(next_year) = i64::from(year).checked_add(interval) else {
                    break;
                };
                if next_year > 9999 {
                    break;
                }
                let Ok(next_year_i32) = i32::try_from(next_year) else {
                    break;
                };
                year = next_year_i32;
            }
        }
    }

    out
}

/// Expand occurrence start dates (`YYYY-MM-DD`) for a recurring date-only event
/// (`VALUE=DATE`), clipped to `[window_start_date, window_end_date]`.
pub fn expand_rrule_dates(
    start_date_str: &str,
    rule: &Rrule,
    excluded_dates: &HashSet<String>,
    window_start_date: &str,
    window_end_date: &str,
) -> Vec<String> {
    let Ok(start_d) = NaiveDate::parse_from_str(start_date_str, "%Y-%m-%d") else {
        return Vec::new();
    };
    let Ok(win_start) = NaiveDate::parse_from_str(window_start_date, "%Y-%m-%d") else {
        return Vec::new();
    };
    let Ok(win_end) = NaiveDate::parse_from_str(window_end_date, "%Y-%m-%d") else {
        return Vec::new();
    };
    let dtstart_ts = start_d.and_time(NaiveTime::MIN).and_utc().timestamp();
    let ex_ts: HashSet<i64> = excluded_dates
        .iter()
        .filter_map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .map(|d| d.and_time(NaiveTime::MIN).and_utc().timestamp())
        .collect();
    let w_start = win_start.and_time(NaiveTime::MIN).and_utc().timestamp();
    let w_end = win_end
        .and_hms_opt(23, 59, 59)
        .unwrap_or_else(|| win_end.and_time(NaiveTime::MIN))
        .and_utc()
        .timestamp();
    expand_rrule_timestamps(dtstart_ts, 0, rule, &ex_ts, w_start, w_end)
        .into_iter()
        .filter_map(|ts| Utc.timestamp_opt(ts, 0).single())
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .collect()
}

fn monthly_candidate_dates(
    year: i32,
    month: i32,
    default_day: u32,
    rule: &Rrule,
) -> Vec<NaiveDate> {
    let dim = crate::date_math::days_in_month(year, month);
    if dim <= 0 {
        return Vec::new();
    }
    let mut dates = Vec::new();
    if !rule.by_day.is_empty() {
        for bd in &rule.by_day {
            let matching: Vec<NaiveDate> = (1..=dim as u32)
                .filter_map(|d| NaiveDate::from_ymd_opt(year, month as u32, d))
                .filter(|dt| dt.weekday() == bd.weekday)
                .collect();
            match bd.ordinal {
                Some(n) if n > 0 => {
                    if let Some(&dt) = matching.get((n - 1) as usize) {
                        dates.push(dt);
                    }
                }
                Some(n) if n < 0 => {
                    let idx = matching.len().checked_sub(n.unsigned_abs() as usize);
                    if let Some(&dt) = idx.and_then(|i| matching.get(i)) {
                        dates.push(dt);
                    }
                }
                _ => dates.extend(matching),
            }
        }
    } else if !rule.by_month_day.is_empty() {
        for &md in &rule.by_month_day {
            let resolved = if md > 0 {
                i32::from(md)
            } else {
                dim + 1 + i32::from(md)
            };
            if resolved >= 1
                && resolved <= dim
                && let Some(dt) = NaiveDate::from_ymd_opt(year, month as u32, resolved as u32)
            {
                dates.push(dt);
            }
        }
    } else if let Some(dt) = NaiveDate::from_ymd_opt(year, month as u32, default_day) {
        dates.push(dt);
    }
    dates.sort_unstable();
    dates.dedup();
    dates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_weekly_byday_with_count() {
        let rule = parse_rrule("FREQ=WEEKLY;INTERVAL=1;BYDAY=MO,WE,FR;COUNT=5").unwrap();
        assert_eq!(rule.freq, RruleFreq::Weekly);
        assert_eq!(rule.interval, 1);
        assert_eq!(rule.count, Some(5));
        assert_eq!(rule.by_day.len(), 3);
        assert_eq!(rule.by_day[0].weekday, Weekday::Mon);
    }

    #[test]
    fn expands_weekly_byday_with_exdate() {
        // 2026-01-05 is a Monday.
        let start = NaiveDate::from_ymd_opt(2026, 1, 5)
            .unwrap()
            .and_hms_opt(14, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let ex_wed = NaiveDate::from_ymd_opt(2026, 1, 7)
            .unwrap()
            .and_hms_opt(14, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let rule = parse_rrule("FREQ=WEEKLY;BYDAY=MO,WE,FR;COUNT=4").unwrap();
        let exdates = HashSet::from([ex_wed]);
        let win_end = start + 30 * 86_400;
        let out = expand_rrule_timestamps(start, 3600, &rule, &exdates, start, win_end);
        // Count=4 covers Mon Jan 5, Wed Jan 7 (excluded), Fri Jan 9, Mon Jan 12 => 3 emitted.
        assert_eq!(out.len(), 3);
        let dates: Vec<String> = out
            .iter()
            .map(|&ts| Utc.timestamp_opt(ts, 0).single().unwrap().format("%Y-%m-%d").to_string())
            .collect();
        assert_eq!(dates, vec!["2026-01-05", "2026-01-09", "2026-01-12"]);
    }

    #[test]
    fn expands_monthly_nth_weekday() {
        let rule = parse_rrule("FREQ=MONTHLY;BYDAY=2TU;COUNT=3").unwrap();
        let dates = expand_rrule_dates(
            "2026-01-13",
            &rule,
            &HashSet::new(),
            "2026-01-01",
            "2026-04-30",
        );
        assert_eq!(dates, vec!["2026-01-13", "2026-02-10", "2026-03-10"]);
    }

    #[test]
    fn respects_until_and_occurrence_cap() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let rule = parse_rrule("FREQ=DAILY;UNTIL=20260105T235959Z").unwrap();
        let out = expand_rrule_timestamps(start, 0, &rule, &HashSet::new(), start, start + 60 * 86_400);
        assert_eq!(out.len(), 5);

        let unbounded = parse_rrule("FREQ=DAILY").unwrap();
        let capped = expand_rrule_timestamps(
            start,
            0,
            &unbounded,
            &HashSet::new(),
            start,
            start + 2000 * 86_400,
        );
        assert_eq!(capped.len(), MAX_EXPANDED_OCCURRENCES);
    }

    #[test]
    fn parse_by_day_handles_multibyte_utf8_without_panicking() {
        assert_eq!(parse_by_day("🔥"), None);
        assert_eq!(parse_by_day("1é"), None);
        assert_eq!(parse_by_day("日本"), None);
        assert_eq!(parse_by_day("🔥MO"), None);
        let rule = parse_rrule("FREQ=WEEKLY;BYDAY=🔥,1é,MO").unwrap();
        assert_eq!(rule.by_day.len(), 1);
        assert_eq!(rule.by_day[0].weekday, Weekday::Mon);
    }

    #[test]
    fn large_interval_never_wraps_i32_or_loops() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let win_end = start + 365 * 86_400;
        for freq in ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"] {
            for interval in [2_147_483_647u32, 2_147_483_648u32, u32::MAX] {
                let raw = format!("FREQ={freq};INTERVAL={interval}");
                let rule = parse_rrule(&raw).expect("valid rrule");
                let out = expand_rrule_timestamps(start, 0, &rule, &HashSet::new(), start, win_end);
                assert_eq!(out, vec![start], "failed for {raw}");
            }
        }
    }
}
