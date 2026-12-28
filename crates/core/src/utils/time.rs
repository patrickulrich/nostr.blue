use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use nostr::types::time::Timestamp;

/// Format a commit date string (typically RFC 3339) to a relative time.
/// Falls back to the date portion if parsing fails.
#[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
pub fn format_commit_date(date_str: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(date_str) {
        let ts = dt.timestamp();
        if ts >= 0 {
            return format_time_ago(ts as u64);
        }
        // Pre-1970 timestamps would wrap when cast to u64; return the date part instead
        if let Some(date_part) = date_str.split('T').next() {
            return date_part.to_string();
        }
        return date_str.to_string();
    }
    // Fallback: try extracting date-only portion
    if let Some(date_part) = date_str.split('T').next() {
        return date_part.to_string();
    }
    date_str.to_string()
}
/// The unit a span of seconds reads best in: under a minute is [`Self::Now`];
/// then minutes, hours, days to a week, weeks to a month, months to a year,
/// and years.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanUnit {
    Now,
    Minutes(u64),
    Hours(u64),
    Days(u64),
    Weeks(u64),
    Months(u64),
    Years(u64),
}

impl SpanUnit {
    /// How many of the unit; none for [`Self::Now`].
    pub fn count(self) -> Option<u64> {
        match self {
            Self::Now => None,
            Self::Minutes(count)
            | Self::Hours(count)
            | Self::Days(count)
            | Self::Weeks(count)
            | Self::Months(count)
            | Self::Years(count) => Some(count),
        }
    }

    /// The unit as the apps write it after the number: "m", "h", "d", "w",
    /// "mo", "y".
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Now => "",
            Self::Minutes(_) => "m",
            Self::Hours(_) => "h",
            Self::Days(_) => "d",
            Self::Weeks(_) => "w",
            Self::Months(_) => "mo",
            Self::Years(_) => "y",
        }
    }
}

/// The unit a past span of `seconds` reads in.
pub fn span_unit(seconds: u64) -> SpanUnit {
    match seconds {
        0..=59 => SpanUnit::Now,
        60..=3599 => SpanUnit::Minutes(seconds / 60),
        3600..=86399 => SpanUnit::Hours(seconds / 3600),
        86400..=604799 => SpanUnit::Days(seconds / 86400),
        604800..=2591999 => SpanUnit::Weeks(seconds / 604800),
        2592000..=31535999 => SpanUnit::Months(seconds / 2592000),
        _ => SpanUnit::Years(seconds / 31536000),
    }
}

/// How long ago a span of `seconds` was: "just now", or the count with its
/// unit — "5m", "3d", "2w" — and " ago" after it when `include_ago`.
pub fn elapsed_phrase(seconds: u64, include_ago: bool) -> String {
    match span_unit(seconds) {
        SpanUnit::Now => "just now".to_string(),
        unit => format!(
            "{}{}{}",
            unit.count().unwrap_or(0),
            unit.suffix(),
            if include_ago { " ago" } else { "" }
        ),
    }
}

/// How long ago a Unix timestamp was, in the short words with "ago":
/// "just now", "5m ago", "2h ago", "3d ago", "2w ago", "3mo ago", "2y ago".
///
/// Read on the app's clock ([`crate::platform::timestamp::now_secs`]).
pub fn format_time_ago(timestamp: u64) -> String {
    let now = crate::platform::timestamp::now_secs();
    elapsed_phrase(now.saturating_sub(timestamp), true)
}
/// Convert a duration in seconds (f64) to milliseconds (u32) with overflow protection.
///
/// Uses saturating arithmetic to prevent overflow/underflow when converting
/// potentially large or negative durations to milliseconds for use with timers.
///
/// # Arguments
/// * `seconds` - Duration in seconds as f64
///
/// # Returns
/// * `u32` - Milliseconds, clamped to valid range [0, u32::MAX]
///
/// # Examples
/// ```
/// use nostrblue_core::utils::time::safe_duration_millis;
/// assert_eq!(safe_duration_millis(1.5), 1500);
/// assert_eq!(safe_duration_millis(-1.0), 0);
/// assert_eq!(safe_duration_millis(5_000_000.0), u32::MAX); // Clamped
/// ```
#[cfg_attr(not(feature = "full"), allow(dead_code))]
pub fn safe_duration_millis(seconds: f64) -> u32 {
    if seconds <= 0.0 {
        return 0;
    }
    let millis = seconds * 1000.0;
    if millis > u32::MAX as f64 {
        u32::MAX
    } else {
        millis as u32
    }
}
/// Format a timestamp as relative time
///
/// # Arguments
/// * `timestamp` - The timestamp to format
/// * `include_ago` - Whether to include " ago" suffix (e.g., "5m ago" vs "5m")
/// * `use_long_format` - Whether to include months/years for old timestamps instead of dates
///
/// # Examples
/// - `format_relative_time(ts, false, false)` returns "5m", "2h", "3d" or "Jan 15"
/// - `format_relative_time(ts, true, true)` returns "5m ago", "2h ago", "3mo ago", "2y ago"
/// - Future timestamps return "in Xm", "in Xh", "in Xd", etc.
pub fn format_relative_time_ex(
    timestamp: Timestamp,
    include_ago: bool,
    use_long_format: bool,
) -> String {
    let now = crate::platform::timestamp::now_secs();
    let ts = timestamp.as_secs();
    if ts > now {
        let diff = ts - now;
        return format_future_time(diff, use_long_format);
    }
    let diff = now - ts;
    match span_unit(diff) {
        SpanUnit::Now => "just now".to_string(),
        // Past a week the short form names the day instead of counting.
        SpanUnit::Weeks(_) | SpanUnit::Months(_) | SpanUnit::Years(_) if !use_long_format => {
            let dt = DateTime::from_timestamp(ts as i64, 0)
                .unwrap_or_else(|| DateTime::from_timestamp(now as i64, 0).unwrap_or(DateTime::UNIX_EPOCH));
            dt.format("%b %d").to_string()
        }
        _ => elapsed_phrase(diff, include_ago),
    }
}
/// Format a future time difference
fn format_future_time(diff: u64, use_long: bool) -> String {
    if diff < 60 {
        return "in a moment".to_string();
    }
    if diff < 3600 {
        let mins = diff / 60;
        return if use_long {
            format!("in {} minute{}", mins, if mins == 1 { "" } else { "s" })
        } else {
            format!("in {}m", mins)
        };
    }
    if diff < 86400 {
        let hours = diff / 3600;
        return if use_long {
            format!("in {} hour{}", hours, if hours == 1 { "" } else { "s" })
        } else {
            format!("in {}h", hours)
        };
    }
    let days = diff / 86400;
    if use_long {
        format!("in {} day{}", days, if days == 1 { "" } else { "s" })
    } else {
        format!("in {}d", days)
    }
}
/// Format a timestamp as relative time (e.g., "5m", "2h", "3d")
/// This is a convenience wrapper around format_relative_time_ex with default parameters
pub fn format_relative_time(timestamp: Timestamp) -> String {
    format_relative_time_ex(timestamp, false, false)
}
/// Format a [`Timestamp`] as an RFC 3339 datetime string.
///
/// Replacement for the `Timestamp::to_human_datetime` helper removed in
/// nostr-sdk 0.45. Used for display strings (AI tools JSON, logs).
pub fn to_human_datetime(timestamp: Timestamp) -> String {
    DateTime::from_timestamp(timestamp.as_secs() as i64, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default()
}
/// Calculate end timestamp based on preset or custom time
///
/// Supported presets:
/// - "1hour": 1 hour from now
/// - "1day": 1 day from now
/// - "3days": 3 days from now
/// - "1week": 1 week from now
/// - "custom": parse datetime-local format (YYYY-MM-DDTHH:MM)
/// - Any other value defaults to 1 day
///
/// Uses `.earliest()` for DST-safe local time conversion.
pub fn calculate_end_time(preset: &str, custom_time: &str) -> Option<Timestamp> {
    let now_secs = crate::platform::timestamp::now_secs();
    match preset {
        "1hour" => Some(Timestamp::from(now_secs + 3600)),
        "1day" => Some(Timestamp::from(now_secs + 86400)),
        "3days" => Some(Timestamp::from(now_secs + 259200)),
        "1week" => Some(Timestamp::from(now_secs + 604800)),
        "custom" => {
            if custom_time.is_empty() {
                return None;
            }
            if let Ok(naive_dt) = NaiveDateTime::parse_from_str(custom_time, "%Y-%m-%dT%H:%M") {
                if let Some(local_dt) = Local.from_local_datetime(&naive_dt).earliest() {
                    let utc_dt = local_dt.with_timezone(&Utc);
                    let timestamp = utc_dt.timestamp();
                    if timestamp >= 0 && timestamp > crate::platform::timestamp::now_secs() as i64 {
                        Some(Timestamp::from(timestamp as u64))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => Some(Timestamp::from(now_secs + 86400)),
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    /// The scale: under a minute, minutes, hours, days to a week, weeks to
    /// a month, months to a year, then years.
    #[test]
    fn a_span_reads_in_its_largest_unit() {
        assert_eq!(span_unit(59), SpanUnit::Now);
        assert_eq!(span_unit(60), SpanUnit::Minutes(1));
        assert_eq!(span_unit(3599), SpanUnit::Minutes(59));
        assert_eq!(span_unit(3600), SpanUnit::Hours(1));
        assert_eq!(span_unit(86399), SpanUnit::Hours(23));
        assert_eq!(span_unit(86400), SpanUnit::Days(1));
        assert_eq!(span_unit(604799), SpanUnit::Days(6));
        assert_eq!(span_unit(604800), SpanUnit::Weeks(1));
        assert_eq!(span_unit(2591999), SpanUnit::Weeks(4));
        assert_eq!(span_unit(2592000), SpanUnit::Months(1));
        // Just under a year is still its twelfth month, as both formatters always said.
        assert_eq!(span_unit(31535999), SpanUnit::Months(12));
        assert_eq!(span_unit(31536000), SpanUnit::Years(1));
        assert_eq!(span_unit(u64::MAX), SpanUnit::Years(u64::MAX / 31536000));
    }

    /// " ago" is added when asked for, and never to "just now".
    #[test]
    fn the_phrase_carries_its_unit_and_the_ago() {
        assert_eq!(elapsed_phrase(0, true), "just now");
        assert_eq!(elapsed_phrase(300, false), "5m");
        assert_eq!(elapsed_phrase(300, true), "5m ago");
        assert_eq!(elapsed_phrase(14 * 86400, true), "2w ago");
        assert_eq!(elapsed_phrase(90 * 86400, false), "3mo");
        assert_eq!(elapsed_phrase(2 * 31536000, true), "2y ago");
    }

    /// A timestamp in the future reads as "now", not as a negative span.
    #[test]
    fn a_future_timestamp_is_now() {
        assert_eq!(format_time_ago(crate::platform::timestamp::now_secs() + 3600), "just now");
    }
}
