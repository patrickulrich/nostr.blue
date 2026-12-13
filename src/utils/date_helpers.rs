//! Date Helper Utilities
//!
//! Re-exports pure date math from `nostrblue_protocol::date_math` and adds
//! `UnifiedEvent` calendar helpers.
pub use nostrblue_protocol::date_math::*;
use crate::stores::calendar_store::UnifiedEvent;
use chrono::{TimeZone, Utc};

/// Get date string (YYYY-MM-DD) from a UnifiedEvent
pub fn get_event_date(event: &UnifiedEvent) -> String {
    let ts = event.start_timestamp();
    if ts == 0 {
        return String::new();
    }
    const MAX_TIMESTAMP: i64 = 253_402_300_799; // Year 9999
    let ts_i64 = i64::try_from(ts)
        .unwrap_or(MAX_TIMESTAMP)
        .min(MAX_TIMESTAMP);
    let Some(dt) = Utc.timestamp_opt(ts_i64, 0).single() else {
        return String::new();
    };
    dt.format("%Y-%m-%d").to_string()
}
