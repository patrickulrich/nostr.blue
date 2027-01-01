//! ICS (iCalendar) Import/Export Utilities
//!
//! Pure-Rust RFC 5545 iCalendar import/export (including `TZID=` timezone
//! resolution, bounded `RRULE` + `EXDATE` expansion, collection export, and
//! external Google Calendar / Outlook URL builders) — works identically across
//! Web, Linux Desktop, and Android.

use crate::utils::calendar_time;
use crate::utils::nip52::{
    CalendarEvent, CalendarEventStatus, CalendarEventType, EventSource, EventTime,
    KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};
use nostrblue_protocol::ics_rrule::{expand_rrule_dates, expand_rrule_timestamps, parse_rrule};
use std::collections::HashSet;

/// Generate ICS content for a single calendar event.
pub fn export_event_to_ics(event: &CalendarEvent) -> String {
    let mut ics = String::new();
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//nostr.blue//Calendar//EN\r\n");
    ics.push_str("CALSCALE:GREGORIAN\r\n");
    ics.push_str("METHOD:PUBLISH\r\n");
    ics.push_str(&format_vevent(event));
    ics.push_str("END:VCALENDAR\r\n");
    ics
}

/// Generate ICS content for a named Kind-31924 calendar collection with
/// `X-WR-CALNAME` and optional `X-WR-CALDESC` headers.
pub fn export_calendar_collection_to_ics(
    calendar_name: Option<&str>,
    calendar_desc: Option<&str>,
    events: &[CalendarEvent],
) -> String {
    let mut ics = String::new();
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("PRODID:-//nostr.blue//Calendar//EN\r\n");
    ics.push_str("CALSCALE:GREGORIAN\r\n");
    ics.push_str("METHOD:PUBLISH\r\n");
    if let Some(name) = calendar_name.map(str::trim).filter(|s| !s.is_empty()) {
        ics.push_str(&format!("X-WR-CALNAME:{}\r\n", escape_ics_text(name)));
    }
    if let Some(desc) = calendar_desc.map(str::trim).filter(|s| !s.is_empty()) {
        ics.push_str(&format!("X-WR-CALDESC:{}\r\n", escape_ics_text(desc)));
    }
    for event in events {
        ics.push_str(&format_vevent(event));
    }
    ics.push_str("END:VCALENDAR\r\n");
    ics
}

/// Sanitize a calendar/event title into a safe `.ics` download filename.
pub fn safe_ics_filename(title: &str, fallback: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if slug.is_empty() {
        fallback.to_string()
    } else {
        slug.chars().take(64).collect()
    };
    format!("{base}.ics")
}

/// Build a "Add to Google Calendar" URL for a NIP-52 calendar event.
pub fn google_calendar_url(event: &CalendarEvent) -> String {
    let dates = match &event.start {
        EventTime::Date(start_d) => {
            let start_compact = start_d.replace('-', "");
            let end_compact = match &event.end {
                Some(EventTime::Date(end_d)) => end_d.replace('-', ""),
                _ => NaiveDate::parse_from_str(start_d, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.succ_opt())
                    .map(|d| d.format("%Y%m%d").to_string())
                    .unwrap_or_else(|| start_compact.clone()),
            };
            format!("{start_compact}/{end_compact}")
        }
        EventTime::Timestamp(start_ts) | EventTime::LocalDateTime { timestamp: start_ts, .. } => {
            let end_ts = event.end_timestamp().unwrap_or(start_ts + 3_600);
            format!("{}/{}", format_timestamp(*start_ts), format_timestamp(end_ts))
        }
    };
    let details = if !event.content.is_empty() {
        event.content.as_str()
    } else {
        event.summary.as_deref().unwrap_or("")
    };
    let location = event.locations.first().map(String::as_str).unwrap_or("");
    let mut url = format!(
        "https://calendar.google.com/calendar/render?action=TEMPLATE&text={}&dates={}",
        urlencoding::encode(&event.title),
        urlencoding::encode(&dates)
    );
    if !details.is_empty() {
        url.push_str("&details=");
        url.push_str(&urlencoding::encode(details));
    }
    if !location.is_empty() {
        url.push_str("&location=");
        url.push_str(&urlencoding::encode(location));
    }
    if let Some(tz) = &event.start_tzid
        && !tz.is_empty()
    {
        url.push_str("&ctz=");
        url.push_str(&urlencoding::encode(tz));
    }
    url
}

/// Build an "Add to Outlook Web Calendar" URL for a NIP-52 calendar event.
pub fn outlook_calendar_url(event: &CalendarEvent) -> String {
    let (start_param, end_param, all_day) = match &event.start {
        EventTime::Date(start_d) => {
            let end_d = match &event.end {
                Some(EventTime::Date(e)) => e.clone(),
                _ => NaiveDate::parse_from_str(start_d, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.succ_opt())
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| start_d.clone()),
            };
            (start_d.clone(), end_d, true)
        }
        EventTime::Timestamp(start_ts) | EventTime::LocalDateTime { timestamp: start_ts, .. } => {
            let end_ts = event.end_timestamp().unwrap_or(start_ts + 3_600);
            (format_iso8601_utc(*start_ts), format_iso8601_utc(end_ts), false)
        }
    };
    let body = if !event.content.is_empty() {
        event.content.as_str()
    } else {
        event.summary.as_deref().unwrap_or("")
    };
    let location = event.locations.first().map(String::as_str).unwrap_or("");
    let mut url = format!(
        "https://outlook.live.com/calendar/0/action/compose?subject={}&startdt={}&enddt={}&allday={}",
        urlencoding::encode(&event.title),
        urlencoding::encode(&start_param),
        urlencoding::encode(&end_param),
        if all_day { "true" } else { "false" }
    );
    if !body.is_empty() {
        url.push_str("&body=");
        url.push_str(&urlencoding::encode(body));
    }
    if !location.is_empty() {
        url.push_str("&location=");
        url.push_str(&urlencoding::encode(location));
    }
    url
}

fn format_iso8601_utc(ts: u64) -> String {
    const MAX_TIMESTAMP: i64 = 253_402_300_799;
    let ts_i64 = i64::try_from(ts).unwrap_or(MAX_TIMESTAMP).min(MAX_TIMESTAMP);
    Utc.timestamp_opt(ts_i64, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

/// Format a single VEVENT block.
fn format_vevent(event: &CalendarEvent) -> String {
    let mut vevent = String::new();
    vevent.push_str("BEGIN:VEVENT\r\n");
    vevent.push_str(&format!("UID:{}\r\n", escape_ics_text(&event.coordinate)));
    vevent.push_str(&format!(
        "DTSTAMP:{}\r\n",
        format_timestamp(event.created_at)
    ));
    if event.is_cancelled() {
        vevent.push_str("STATUS:CANCELLED\r\n");
    }
    match &event.start {
        EventTime::Date(d) => {
            vevent.push_str(&format!(
                "DTSTART;VALUE=DATE:{}\r\n",
                d.replace(['-', '\r', '\n'], "")
            ));
        }
        EventTime::Timestamp(ts) => {
            vevent.push_str(&format!("DTSTART:{}\r\n", format_timestamp(*ts)));
        }
        EventTime::LocalDateTime {
            timestamp: ts,
            timezone,
        } => {
            vevent.push_str(&format!(
                "DTSTART;TZID={}:{}\r\n",
                escape_ics_param_unquoted(timezone),
                format_local_timestamp(timezone, *ts)
            ));
        }
    }
    if let Some(end) = &event.end {
        match end {
            EventTime::Date(d) => {
                vevent.push_str(&format!(
                    "DTEND;VALUE=DATE:{}\r\n",
                    d.replace(['-', '\r', '\n'], "")
                ));
            }
            EventTime::Timestamp(ts) => {
                vevent.push_str(&format!("DTEND:{}\r\n", format_timestamp(*ts)));
            }
            EventTime::LocalDateTime {
                timestamp: ts,
                timezone,
            } => {
                vevent.push_str(&format!(
                    "DTEND;TZID={}:{}\r\n",
                    escape_ics_param_unquoted(timezone),
                    format_local_timestamp(timezone, *ts)
                ));
            }
        }
    }
    vevent.push_str(&format!("SUMMARY:{}\r\n", escape_ics_text(&event.title)));
    let description = if !event.content.is_empty() {
        &event.content
    } else if let Some(summary) = &event.summary {
        summary
    } else {
        ""
    };
    if !description.is_empty() {
        vevent.push_str(&format!("DESCRIPTION:{}\r\n", escape_ics_text(description)));
    }
    if let Some(location) = event.locations.first() {
        vevent.push_str(&format!("LOCATION:{}\r\n", escape_ics_text(location)));
    }
    if !event.naddr.is_empty() {
        vevent.push_str(&format!(
            "URL:https://nostr.blue/calendar/{}\r\n",
            escape_ics_text(&event.naddr)
        ));
    }
    if !event.hashtags.is_empty() {
        let escaped_tags: Vec<String> = event
            .hashtags
            .iter()
            .map(|t| escape_ics_text(t))
            .filter(|t| !t.is_empty())
            .collect();
        if !escaped_tags.is_empty() {
            vevent.push_str(&format!("CATEGORIES:{}\r\n", escaped_tags.join(",")));
        }
    }
    if let Some(geohash) = &event.geohash
        && let Some((lat, lon)) = decode_geohash(geohash)
    {
        vevent.push_str(&format!("GEO:{};{}\r\n", lat, lon));
    }
    vevent.push_str(&format!(
        "X-NOSTR-COORDINATE:{}\r\n",
        escape_ics_text(&event.coordinate)
    ));
    vevent.push_str(&format!(
        "X-NOSTR-PUBKEY:{}\r\n",
        escape_ics_text(&event.pubkey)
    ));
    vevent.push_str("END:VEVENT\r\n");
    vevent
}

/// Format Unix timestamp as ICS UTC datetime (`YYYYMMDDTHHmmssZ`).
fn format_timestamp(ts: u64) -> String {
    const MAX_TIMESTAMP: i64 = 253_402_300_799;
    let ts_i64 = i64::try_from(ts)
        .unwrap_or(MAX_TIMESTAMP)
        .min(MAX_TIMESTAMP);
    let Some(dt) = Utc.timestamp_opt(ts_i64, 0).single() else {
        return "19700101T000000Z".to_string();
    };
    dt.format("%Y%m%dT%H%M%SZ").to_string()
}

/// Format Unix timestamp as ICS local datetime with TZID (`YYYYMMDDTHHmmss`).
fn format_local_timestamp(tzid: &str, ts: u64) -> String {
    const MAX_TIMESTAMP: i64 = 253_402_300_799;
    let ts_i64 = i64::try_from(ts)
        .unwrap_or(MAX_TIMESTAMP)
        .min(MAX_TIMESTAMP);
    if let Some(parts) = crate::platform::timezone::zoned_parts_from_utc(ts_i64, tzid) {
        return format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}",
            parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.second
        );
    }
    let Some(dt) = Utc.timestamp_opt(ts_i64, 0).single() else {
        return "19700101T000000".to_string();
    };
    log::warn!("Invalid TZID '{}', falling back to UTC ICS timestamp", tzid);
    dt.format("%Y%m%dT%H%M%S").to_string()
}

/// Escape special characters in ICS text per RFC 5545 §3.3.11.
/// Escapes `\`, `;`, `,`, and all line breaks (`\r\n`, `\n`, `\r`) as `\n` so
/// exported values can never inject CRLF property boundaries.
fn escape_ics_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_ics_param_unquoted(text: &str) -> String {
    text.replace('\\', "\\5c")
        .replace(['\r', '\n'], "")
        .replace(';', "\\;")
        .replace(':', "\\:")
}

/// The centre of a geohash's cell: its latitude and longitude.
fn decode_geohash(geohash: &str) -> Option<(f64, f64)> {
    let decoded = geohash::decode(&geohash.to_lowercase()).ok()?;
    Some((decoded.0.y, decoded.0.x))
}

/// Parsed VEVENT from an ICS file or remote feed.
#[derive(Clone, Debug, Default)]
pub struct IcsEvent {
    pub uid: String,
    pub title: String,
    pub description: String,
    pub start: Option<IcsDateTime>,
    pub end: Option<IcsDateTime>,
    pub location: String,
    pub categories: Vec<String>,
    pub url: String,
    pub geo: Option<(f64, f64)>,
    pub rrule: Option<String>,
    pub exdates: Vec<IcsDateTime>,
    pub status: Option<String>,
}

/// ICS DateTime (either date-only or datetime).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IcsDateTime {
    Date(String),
    DateTime(u64),
    DateTimeWithTz { timestamp: u64, timezone: String },
}

impl IcsDateTime {
    /// Convert to [`EventTime`] for a Nostr calendar event.
    pub fn to_event_time(&self) -> EventTime {
        match self {
            IcsDateTime::Date(d) => EventTime::Date(normalize_ics_date_string(d)),
            IcsDateTime::DateTime(ts) => EventTime::Timestamp(*ts),
            IcsDateTime::DateTimeWithTz {
                timestamp,
                timezone,
            } => EventTime::LocalDateTime {
                timestamp: *timestamp,
                timezone: timezone.clone(),
            },
        }
    }

    /// Get timezone if present.
    pub fn timezone(&self) -> Option<&str> {
        match self {
            IcsDateTime::DateTimeWithTz { timezone, .. } => Some(timezone),
            _ => None,
        }
    }

    /// Get timestamp in Unix seconds when this is a timed value.
    pub fn timestamp(&self) -> Option<u64> {
        match self {
            IcsDateTime::DateTime(ts) | IcsDateTime::DateTimeWithTz { timestamp: ts, .. } => {
                Some(*ts)
            }
            IcsDateTime::Date(_) => None,
        }
    }
}

/// Parse and validate a date-only ICS value (`YYYYMMDD` or `YYYY-MM-DD`)
/// into canonical `YYYY-MM-DD`, rejecting invalid calendar dates.
pub(crate) fn parse_canonical_ics_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(trimmed, "%Y%m%d").ok()?;
        return Some(date.format("%Y-%m-%d").to_string());
    }
    if trimmed.len() == 10 {
        let date = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()?;
        return Some(date.format("%Y-%m-%d").to_string());
    }
    None
}

fn normalize_ics_date_string(d: &str) -> String {
    parse_canonical_ics_date(d).unwrap_or_else(|| d.to_string())
}

/// Parse ICS content and extract VEVENT entries (works on all platforms).
///
/// Tracks component nesting depth inside `VEVENT` so nested subcomponents
/// (such as `BEGIN:VALARM`..`END:VALARM`) never overwrite the parent
/// `VEVENT`'s `SUMMARY`, `DESCRIPTION`, or other properties.
pub fn parse_ics(content: &str) -> Vec<IcsEvent> {
    let mut events = Vec::new();
    let mut current_event: Option<IcsEvent> = None;
    let mut in_vevent = false;
    let mut subcomponent_depth: usize = 0;
    let unfolded = unfold_ics_lines(content);
    for line in unfolded.lines() {
        let line = line.trim_end();
        if !in_vevent {
            if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
                in_vevent = true;
                subcomponent_depth = 0;
                current_event = Some(IcsEvent::default());
            }
            continue;
        }
        if line.eq_ignore_ascii_case("END:VEVENT") {
            if let Some(event) = current_event.take()
                && (!event.title.is_empty() || event.start.is_some())
            {
                events.push(event);
            }
            in_vevent = false;
            subcomponent_depth = 0;
        } else if line
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("BEGIN:"))
        {
            subcomponent_depth = subcomponent_depth.saturating_add(1);
        } else if line
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("END:"))
        {
            subcomponent_depth = subcomponent_depth.saturating_sub(1);
        } else if subcomponent_depth == 0
            && let Some(ref mut event) = current_event
        {
            parse_ics_property(line, event);
        }
    }
    events
}

/// Expand parsed [`IcsEvent`]s (including `RRULE` + `EXDATE`) into displayable
/// [`CalendarEvent`]s clipped to `[window_start, window_end]` (Unix seconds) for
/// an external `.ics` feed overlay on `/calendar`.
pub fn expand_ics_feed_to_calendar_events(
    feed_id: &str,
    feed_name: &str,
    color: Option<&str>,
    ics_events: &[IcsEvent],
    window_start: i64,
    window_end: i64,
) -> Vec<CalendarEvent> {
    let win_start_date = Utc
        .timestamp_opt(window_start, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string());
    let win_end_date = Utc
        .timestamp_opt(window_end, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "2099-12-31".to_string());

    let mut out = Vec::new();
    for (idx, item) in ics_events.iter().enumerate() {
        let Some(start) = item.start.as_ref() else {
            continue;
        };
        let uid = if item.uid.is_empty() {
            format!("ics-{feed_id}-{idx}")
        } else {
            item.uid.clone()
        };
        let status = item
            .status
            .as_deref()
            .and_then(CalendarEventStatus::from_str)
            .unwrap_or(CalendarEventStatus::Active);
        let geohash = item
            .geo
            .and_then(|(lat, lon)| nostrblue_protocol::places::Point::new(lat, lon))
            .and_then(|p| p.hash(7));
        let locations = if item.location.is_empty() {
            Vec::new()
        } else {
            vec![item.location.clone()]
        };
        let references = if item.url.is_empty() {
            Vec::new()
        } else {
            vec![item.url.clone()]
        };

        let build_cal = |occ_suffix: &str,
                         occ_start: EventTime,
                         occ_end: Option<EventTime>,
                         is_date: bool| {
            let kind = if is_date {
                KIND_DATE_CALENDAR_EVENT
            } else {
                KIND_TIME_CALENDAR_EVENT
            };
            let d_tag = format!("ics-{feed_id}-{uid}{occ_suffix}");
            let coord = format!("ics:{feed_id}:{uid}{occ_suffix}");
            CalendarEvent {
                d_tag,
                event_id: coord.clone(),
                pubkey: String::new(),
                naddr: String::new(),
                coordinate: coord,
                kind,
                event_type: if is_date {
                    CalendarEventType::DateBased
                } else {
                    CalendarEventType::TimeBased
                },
                created_at: 0,
                title: if item.title.is_empty() {
                    "(Untitled)".to_string()
                } else {
                    item.title.clone()
                },
                start: occ_start,
                end: occ_end,
                start_tzid: start.timezone().map(String::from),
                end_tzid: item.end.as_ref().and_then(|e| e.timezone().map(String::from)),
                summary: None,
                content: item.description.clone(),
                image: None,
                locations: locations.clone(),
                geohash: geohash.clone(),
                participants: Vec::new(),
                hashtags: item.categories.clone(),
                references: references.clone(),
                calendar_refs: Vec::new(),
                color: color.map(String::from),
                source: EventSource::ExternalIcs {
                    feed_id: feed_id.to_string(),
                    feed_name: feed_name.to_string(),
                },
                status,
                venue_name: None,
                external_url: if item.url.is_empty() {
                    None
                } else {
                    Some(item.url.clone())
                },
                map_uri: None,
                location_clarification: None,
                rsvp_limit: None,
                group_ref: None,
                place_ref: None,
                live_ref: None,
                zap_goal_ref: None,
            }
        };

        if let Some(rule) = item.rrule.as_deref().and_then(parse_rrule) {
            match start {
                IcsDateTime::Date(raw_d) => {
                    let start_d = normalize_ics_date_string(raw_d);
                    let span_days: i64 = match item.end.as_ref() {
                        Some(IcsDateTime::Date(raw_end)) => {
                            let end_d = normalize_ics_date_string(raw_end);
                            match (
                                NaiveDate::parse_from_str(&start_d, "%Y-%m-%d"),
                                NaiveDate::parse_from_str(&end_d, "%Y-%m-%d"),
                            ) {
                                (Ok(s), Ok(e)) if e > s => (e - s).num_days(),
                                _ => 1,
                            }
                        }
                        _ => 1,
                    };
                    let ex_dates: HashSet<String> = item
                        .exdates
                        .iter()
                        .filter_map(|d| match d {
                            IcsDateTime::Date(s) => Some(normalize_ics_date_string(s)),
                            _ => None,
                        })
                        .collect();
                    for occ_date in expand_rrule_dates(
                        &start_d,
                        &rule,
                        &ex_dates,
                        &win_start_date,
                        &win_end_date,
                    ) {
                        let occ_end = NaiveDate::parse_from_str(&occ_date, "%Y-%m-%d")
                            .ok()
                            .and_then(|d| d.checked_add_signed(chrono::Duration::days(span_days)))
                            .map(|d| EventTime::Date(d.format("%Y-%m-%d").to_string()));
                        out.push(build_cal(
                            &format!("-{occ_date}"),
                            EventTime::Date(occ_date),
                            occ_end,
                            true,
                        ));
                    }
                }
                IcsDateTime::DateTime(ts) | IcsDateTime::DateTimeWithTz { timestamp: ts, .. } => {
                    let duration_secs = item
                        .end
                        .as_ref()
                        .and_then(IcsDateTime::timestamp)
                        .and_then(|e| e.checked_sub(*ts))
                        .unwrap_or(3_600) as i64;
                    let ex_ts: HashSet<i64> = item
                        .exdates
                        .iter()
                        .filter_map(IcsDateTime::timestamp)
                        .map(|t| t as i64)
                        .collect();
                    let tz = start.timezone().map(String::from);
                    for occ_ts in expand_rrule_timestamps(
                        *ts as i64,
                        duration_secs,
                        &rule,
                        &ex_ts,
                        window_start,
                        window_end,
                    ) {
                        let Ok(start_u64) = u64::try_from(occ_ts) else {
                            continue;
                        };
                        let end_u64 = start_u64.saturating_add(duration_secs.max(0) as u64);
                        let (occ_start, occ_end) = match &tz {
                            Some(tz_name) => (
                                EventTime::LocalDateTime {
                                    timestamp: start_u64,
                                    timezone: tz_name.clone(),
                                },
                                Some(EventTime::LocalDateTime {
                                    timestamp: end_u64,
                                    timezone: tz_name.clone(),
                                }),
                            ),
                            None => (
                                EventTime::Timestamp(start_u64),
                                Some(EventTime::Timestamp(end_u64)),
                            ),
                        };
                        out.push(build_cal(&format!("-{start_u64}"), occ_start, occ_end, false));
                    }
                }
            }
        } else {
            let occ_start = start.to_event_time();
            let occ_end = item.end.as_ref().map(IcsDateTime::to_event_time);
            let is_date = matches!(occ_start, EventTime::Date(_));
            out.push(build_cal("", occ_start, occ_end, is_date));
        }
    }
    out
}

/// Unfold ICS lines (handle RFC 5545 CRLF + space/tab continuations).
fn unfold_ics_lines(content: &str) -> String {
    let mut result = String::new();
    let mut prev_line = String::new();
    for line in content.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            prev_line.push_str(rest);
        } else {
            if !prev_line.is_empty() {
                result.push_str(&prev_line);
                result.push('\n');
            }
            prev_line = line.to_string();
        }
    }
    if !prev_line.is_empty() {
        result.push_str(&prev_line);
    }
    result
}

/// Split an unfolded RFC 5545 property line into `(name_and_params, value)`
/// on the first `:` that occurs outside double-quoted parameter values.
fn split_ics_property_line(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => return Some((&line[..idx], &line[idx + 1..])),
            _ => {}
        }
    }
    None
}

/// Split RFC 5545 property parameters on `;` outside double quotes.
fn split_ics_params(params: &str) -> Vec<&str> {
    if params.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    for (idx, ch) in params.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&params[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&params[start..]);
    parts
}

/// Parse a single ICS property line.
fn parse_ics_property(line: &str, event: &mut IcsEvent) {
    let Some((name_params, value)) = split_ics_property_line(line) else {
        return;
    };
    let (name, params) = match name_params.find(';') {
        Some(idx) => (&name_params[..idx], &name_params[idx + 1..]),
        None => (name_params, ""),
    };
    match name.to_uppercase().as_str() {
        "UID" => event.uid = unescape_ics_text(value),
        "SUMMARY" => event.title = unescape_ics_text(value),
        "DESCRIPTION" => event.description = unescape_ics_text(value),
        "LOCATION" => event.location = unescape_ics_text(value),
        "URL" => event.url = value.trim().to_string(),
        "STATUS" => event.status = Some(value.trim().to_string()),
        "RRULE" => event.rrule = Some(value.trim().to_string()),
        "EXDATE" => {
            for tok in value.split(',') {
                if let Some(dt) = parse_ics_datetime(tok.trim(), params) {
                    event.exdates.push(dt);
                }
            }
        }
        "CATEGORIES" => {
            event.categories = split_unescaped_commas(value)
                .into_iter()
                .map(|s| unescape_ics_text(s.trim()))
                .filter(|s| !s.is_empty())
                .collect();
        }
        "GEO" => {
            let parts: Vec<&str> = value.split(';').collect();
            if parts.len() == 2
                && let (Ok(lat), Ok(lon)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>())
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
            {
                event.geo = Some((lat, lon));
            }
        }
        "DTSTART" => {
            event.start = parse_ics_datetime(value, params);
        }
        "DTEND" => {
            event.end = parse_ics_datetime(value, params);
        }
        _ => {}
    }
}

/// Parse ICS datetime value with proper IANA `TZID=` resolution via `chrono-tz`.
fn parse_ics_datetime(value: &str, params: &str) -> Option<IcsDateTime> {
    let value = value.trim();
    let param_list = split_ics_params(params);
    let has_value_date = param_list.iter().any(|p| {
        p.split_once('=').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("VALUE")
                && v.trim().trim_matches('"').eq_ignore_ascii_case("DATE")
        })
    });
    let tzid = param_list.iter().find_map(|p| {
        let (k, v) = p.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("TZID") {
            let cleaned = v.trim().trim_matches('"').trim();
            (!cleaned.is_empty()).then(|| cleaned.to_string())
        } else {
            None
        }
    });
    if has_value_date {
        return parse_canonical_ics_date(value).map(IcsDateTime::Date);
    }
    if let Some(canonical_date) = parse_canonical_ics_date(value) {
        return Some(IcsDateTime::Date(canonical_date));
    }
    if value.ends_with('Z') {
        if let Some(ts) = parse_ics_wall_clock_utc(value) {
            return Some(IcsDateTime::DateTime(ts));
        }
    } else if let Some(tz) = tzid {
        if let Some(ts) = parse_ics_wall_clock_in_tz(value, Some(&tz)) {
            return Some(IcsDateTime::DateTimeWithTz {
                timestamp: ts,
                timezone: tz,
            });
        }
    } else if let Some(ts) = parse_ics_wall_clock_in_tz(value, None) {
        return Some(IcsDateTime::DateTime(ts));
    }
    None
}

/// Parse `YYYYMMDDTHHmmssZ` as UTC Unix seconds.
fn parse_ics_wall_clock_utc(value: &str) -> Option<u64> {
    if value.len() < 15 {
        return None;
    }
    let wall_clock = value.trim_end_matches('Z');
    let naive = NaiveDateTime::parse_from_str(wall_clock, "%Y%m%dT%H%M%S").ok()?;
    u64::try_from(naive.and_utc().timestamp()).ok()
}

/// Parse `YYYYMMDDTHHmmss` in the specified IANA timezone (or local time if
/// floating / unrecognized TZID falls back to UTC cleanly).
fn parse_ics_wall_clock_in_tz(value: &str, tzid: Option<&str>) -> Option<u64> {
    if value.len() < 15 {
        return None;
    }
    let wall_clock = value.trim_end_matches('Z');
    let naive = NaiveDateTime::parse_from_str(wall_clock, "%Y%m%dT%H%M%S").ok()?;
    let date_str = naive.format("%Y-%m-%d").to_string();
    let time_str = naive.format("%H:%M:%S").to_string();
    calendar_time::wall_clock_to_timestamp(&date_str, &time_str, tzid)
        .or_else(|| u64::try_from(naive.and_utc().timestamp()).ok())
}

/// Split an RFC 5545 comma-separated text list (such as `CATEGORIES`) on
/// unescaped commas only, keeping `\,` intact inside each item.
fn split_unescaped_commas(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            ',' => {
                parts.push(&value[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

/// Unescape ICS text per RFC 5545 §3.3.11 in a single left-to-right pass so
/// `\\n` unescapes to literal `\n` instead of a newline.
fn unescape_ics_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Convert parsed ICS event to data for creating a Nostr calendar event.
pub struct IcsImportData {
    pub title: String,
    pub summary: Option<String>,
    pub content: String,
    pub event_type: CalendarEventType,
    pub start: EventTime,
    pub end: Option<EventTime>,
    pub start_tzid: Option<String>,
    pub end_tzid: Option<String>,
    pub locations: Vec<String>,
    pub hashtags: Vec<String>,
    pub geo: Option<(f64, f64)>,
}

impl From<IcsEvent> for Option<IcsImportData> {
    fn from(event: IcsEvent) -> Self {
        let start = event.start.as_ref()?.to_event_time();
        let event_type = match &start {
            EventTime::Date(_) => CalendarEventType::DateBased,
            EventTime::Timestamp(_) | EventTime::LocalDateTime { .. } => {
                CalendarEventType::TimeBased
            }
        };
        let end = event.end.as_ref().map(|e| e.to_event_time());
        let start_tzid = event
            .start
            .as_ref()
            .and_then(|dt| dt.timezone().map(String::from));
        let end_tzid = event
            .end
            .as_ref()
            .and_then(|dt| dt.timezone().map(String::from));
        let locations = if event.location.is_empty() {
            vec![]
        } else {
            vec![event.location]
        };
        Some(IcsImportData {
            title: event.title,
            summary: None,
            content: event.description,
            event_type,
            start,
            end,
            start_tzid,
            end_tzid,
            locations,
            hashtags: event.categories,
            geo: event.geo,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_and_unescape_ics_text() {
        assert_eq!(escape_ics_text("Hello, World"), "Hello\\, World");
        assert_eq!(escape_ics_text("Line1\nLine2"), "Line1\\nLine2");
        assert_eq!(escape_ics_text("Test;value"), "Test\\;value");
        assert_eq!(unescape_ics_text("Hello\\, World"), "Hello, World");
        assert_eq!(unescape_ics_text("Line1\\nLine2"), "Line1\nLine2");
        assert_eq!(unescape_ics_text("Test\\;value"), "Test;value");
    }

    #[test]
    fn test_decode_geohash() {
        let result = decode_geohash("u4pruydqqvj");
        assert!(result.is_some());
        let (lat, lon) = result.unwrap();
        assert!((lat - 57.65).abs() < 0.1);
        assert!((lon - 10.41).abs() < 0.1);
    }

    #[test]
    fn test_parse_ics_with_tzid_and_rrule_cross_platform() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:tz-event-1\r\n\
SUMMARY:Weekly Standup\r\n\
DTSTART;TZID=America/New_York:20260115T090000\r\n\
DTEND;TZID=America/New_York:20260115T100000\r\n\
RRULE:FREQ=WEEKLY;COUNT=3\r\n\
GEO:40.7128;-74.0060\r\n\
LOCATION:NYC\r\n\
CATEGORIES:nostr,dev\r\n\
END:VEVENT\r\n\
END:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.title, "Weekly Standup");
        assert_eq!(ev.geo, Some((40.7128, -74.0060)));
        // 2026-01-15 09:00 EST (UTC-5) = 2026-01-15 14:00:00Z = 1768485600
        let expected_ts = NaiveDate::from_ymd_opt(2026, 1, 15)
            .unwrap()
            .and_hms_opt(14, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp() as u64;
        assert_eq!(
            ev.start,
            Some(IcsDateTime::DateTimeWithTz {
                timestamp: expected_ts,
                timezone: "America/New_York".to_string(),
            })
        );

        let expanded = expand_ics_feed_to_calendar_events(
            "work",
            "Work",
            Some("#2563eb"),
            &events,
            (expected_ts - 86_400) as i64,
            (expected_ts + 30 * 86_400) as i64,
        );
        assert_eq!(expanded.len(), 3);
        assert_eq!(expanded[0].start_timestamp(), expected_ts);
        assert_eq!(expanded[1].start_timestamp(), expected_ts + 7 * 86_400);
        assert_eq!(expanded[2].start_timestamp(), expected_ts + 14 * 86_400);
    }

    #[test]
    fn test_safe_ics_filename_and_collection_export() {
        assert_eq!(safe_ics_filename("Bitcoin Meetup #42!", "event"), "bitcoin-meetup-42.ics");
        assert_eq!(safe_ics_filename("!!!", "calendar"), "calendar.ics");
        let ics = export_calendar_collection_to_ics(Some("My Calendar"), Some("Desc"), &[]);
        assert!(ics.contains("X-WR-CALNAME:My Calendar\r\n"));
        assert!(ics.contains("X-WR-CALDESC:Desc\r\n"));
    }

    #[test]
    fn test_escape_unescape_backslash_n_roundtrip() {
        // Single-pass unescaping must turn `\\n` into literal `\n`, NOT a newline.
        assert_eq!(escape_ics_text(r"\n"), r"\\n");
        assert_eq!(unescape_ics_text(r"\\n"), r"\n");
        assert_eq!(unescape_ics_text(&escape_ics_text(r"C:\new\tab")), r"C:\new\tab");
        assert_eq!(unescape_ics_text(&escape_ics_text("a\nb")), "a\nb");
        assert_eq!(unescape_ics_text(&escape_ics_text("a\r\nb")), "a\nb");
        assert_eq!(unescape_ics_text(&escape_ics_text("a\rb")), "a\nb");
        assert_eq!(
            unescape_ics_text(&escape_ics_text(r"a,b;c\d\\n")),
            r"a,b;c\d\\n"
        );
    }

    #[test]
    fn test_ics_export_prevents_crlf_property_injection() {
        let ev = CalendarEvent {
            d_tag: "meetup-1".to_string(),
            event_id: "11".repeat(32),
            pubkey: "22".repeat(32),
            naddr: "naddr1example".to_string(),
            coordinate: format!("31923:{}:meetup-1", "22".repeat(32)),
            kind: KIND_TIME_CALENDAR_EVENT,
            event_type: CalendarEventType::TimeBased,
            created_at: 1_768_485_600,
            title: "Bitcoin Meetup".to_string(),
            start: EventTime::Timestamp(1_768_485_600),
            end: Some(EventTime::Timestamp(1_768_489_200)),
            start_tzid: None,
            end_tzid: None,
            summary: None,
            content: "Bring snacks".to_string(),
            image: None,
            locations: vec!["Austin, TX".to_string()],
            geohash: None,
            participants: Vec::new(),
            hashtags: vec![
                "nostr\r\nATTENDEE:mailto:evil@example.com".to_string(),
                "bit,coin;dev".to_string(),
            ],
            references: Vec::new(),
            calendar_refs: Vec::new(),
            color: None,
            source: EventSource::Public,
            status: CalendarEventStatus::Active,
            venue_name: None,
            external_url: None,
            map_uri: None,
            location_clarification: None,
            rsvp_limit: None,
            group_ref: None,
            place_ref: None,
            live_ref: None,
            zap_goal_ref: None,
        };

        let ics = export_event_to_ics(&ev);
        // No injected ATTENDEE line may appear at the start of any ICS line.
        assert!(
            !ics.lines().any(|line| line.starts_with("ATTENDEE:")),
            "CRLF injection produced a raw ATTENDEE property:\n{ics}"
        );
        assert!(ics.contains(r"CATEGORIES:nostr\nATTENDEE:mailto:evil@example.com,bit\,coin\;dev"));

        let parsed = parse_ics(&ics);
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].categories,
            vec![
                "nostr\nATTENDEE:mailto:evil@example.com".to_string(),
                "bit,coin;dev".to_string(),
            ]
        );
    }

    #[test]
    fn test_parse_ics_ignores_nested_valarm_properties() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:alarm-test-1\r\n\
SUMMARY:Bitcoin Builders Meetup\r\n\
DESCRIPTION:Main conference talk and Q&A\r\n\
DTSTART:20260315T180000Z\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
TRIGGER:-PT15M\r\n\
SUMMARY:Reminder: starts in 15 min\r\n\
DESCRIPTION:Alarm description that must not overwrite VEVENT\r\n\
END:VALARM\r\n\
LOCATION:Austin, TX\r\n\
END:VEVENT\r\n\
END:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.title, "Bitcoin Builders Meetup");
        assert_eq!(ev.description, "Main conference talk and Q&A");
        assert_eq!(ev.location, "Austin, TX");
    }

    #[test]
    fn test_parse_ics_honors_quoted_colons_in_parameters() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:quoted-param-1\r\n\
SUMMARY;ALTREP=\"https://example.com:8443/details\":Quarterly Review\r\n\
DTSTART;X-LABEL=\"Room: A; Floor: 2\";TZID=\"America/New_York\":20260115T090000\r\n\
END:VEVENT\r\n\
END:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.title, "Quarterly Review");
        let expected_ts = NaiveDate::from_ymd_opt(2026, 1, 15)
            .unwrap()
            .and_hms_opt(14, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp() as u64;
        assert_eq!(
            ev.start,
            Some(IcsDateTime::DateTimeWithTz {
                timestamp: expected_ts,
                timezone: "America/New_York".to_string(),
            })
        );
    }

    #[test]
    fn test_parse_ics_value_date_normalizes_to_iso_and_validates_calendar_dates() {
        let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:date-only-1\r\n\
SUMMARY:All-Day Retreat\r\n\
DTSTART;VALUE=DATE:20260115\r\n\
DTEND;VALUE=DATE:2026-01-18\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:invalid-date-1\r\n\
SUMMARY:Invalid Feb 30\r\n\
DTSTART;VALUE=DATE:20260230\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:datetime-param-1\r\n\
SUMMARY:Explicit DateTime Value\r\n\
DTSTART;VALUE=DATE-TIME:20260115T090000Z\r\n\
END:VEVENT\r\n\
END:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0].start,
            Some(IcsDateTime::Date("2026-01-15".to_string()))
        );
        assert_eq!(
            events[0].end,
            Some(IcsDateTime::Date("2026-01-18".to_string()))
        );
        // Invalid calendar date (Feb 30) must be rejected cleanly.
        assert_eq!(events[1].start, None);
        // VALUE=DATE-TIME must NOT be misclassified as VALUE=DATE.
        assert!(matches!(events[2].start, Some(IcsDateTime::DateTime(_))));
    }
}
