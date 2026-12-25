//! Date Helper Utilities
//!
//! Re-exports pure date math from `nostrblue_protocol::date_math` and adds
//! `UnifiedEvent` calendar helpers.
pub use nostrblue_protocol::date_math::*;
use crate::stores::calendar_store::UnifiedEvent;
use crate::utils::calendar_time;
use nostrblue_protocol::nip52::EventTime;

/// Get local start date string (`YYYY-MM-DD`) from a [`UnifiedEvent`].
///
/// For kind `31922` date-based events, returns the exact civil date verbatim;
/// for timed events and live meetings, converts the Unix timestamp into the
/// viewer's local timezone.
pub fn get_event_date(event: &UnifiedEvent) -> String {
    if let UnifiedEvent::Calendar(cal) = event
        && let EventTime::Date(d) = &cal.start
    {
        return d.clone();
    }
    let ts = event.start_timestamp();
    if ts == 0 {
        return String::new();
    }
    calendar_time::local_date_from_ts(ts)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}
