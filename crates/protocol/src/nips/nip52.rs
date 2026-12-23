//! NIP-52 Calendar Event Parsing Utilities
//!
//! Handles parsing of calendar events:
//! - Kind 31922: Date-based calendar event (addressable)
//! - Kind 31923: Time-based calendar event (addressable)
//! - Kind 31924: Calendar collection (addressable)
//! - Kind 31925: Calendar Event RSVP (addressable)
//! - Kind 31926: Availability template (addressable)
//! - Kind 31927: Availability block (addressable)
//!
//! NIP-52 defines a standard for calendar events on Nostr.
use crate::event::{tag_value, tag_values, build_naddr};
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
/// Date-based calendar event (all-day events)
pub const KIND_DATE_CALENDAR_EVENT: u16 = 31922;
/// Time-based calendar event (events with specific times)
pub const KIND_TIME_CALENDAR_EVENT: u16 = 31923;
/// Calendar collection (grouping of events)
pub const KIND_CALENDAR: u16 = 31924;
/// Calendar event RSVP
pub const KIND_CALENDAR_RSVP: u16 = 31925;
/// Availability template (recurring availability)
pub const KIND_AVAILABILITY_TEMPLATE: u16 = 31926;
/// Availability block (busy time)
pub const KIND_AVAILABILITY_BLOCK: u16 = 31927;
/// Calendar event type discriminator
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CalendarEventType {
    /// Date-based event (kind 31922) - all-day events
    #[default]
    DateBased,
    /// Time-based event (kind 31923) - events with specific times
    TimeBased,
}
impl CalendarEventType {
    pub fn from_kind(kind: u16) -> Option<Self> {
        match kind {
            KIND_DATE_CALENDAR_EVENT => Some(CalendarEventType::DateBased),
            KIND_TIME_CALENDAR_EVENT => Some(CalendarEventType::TimeBased),
            _ => None,
        }
    }
    pub fn as_kind(&self) -> u16 {
        match self {
            CalendarEventType::DateBased => KIND_DATE_CALENDAR_EVENT,
            CalendarEventType::TimeBased => KIND_TIME_CALENDAR_EVENT,
        }
    }
}
/// RSVP status values
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RsvpStatus {
    #[default]
    Tentative,
    Accepted,
    Declined,
}
impl RsvpStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RsvpStatus::Tentative => "tentative",
            RsvpStatus::Accepted => "accepted",
            RsvpStatus::Declined => "declined",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "tentative" | "maybe" => Some(RsvpStatus::Tentative),
            "accepted" => Some(RsvpStatus::Accepted),
            "declined" => Some(RsvpStatus::Declined),
            _ => None,
        }
    }
}
impl RsvpStatus {
    pub fn display_name(self) -> &'static str {
        match self {
            RsvpStatus::Accepted => "Going",
            RsvpStatus::Tentative => "Maybe",
            RsvpStatus::Declined => "Can't go",
        }
    }
}
impl std::fmt::Display for RsvpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Free/busy indicator for RSVPs
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FreeBusy {
    #[default]
    Free,
    Busy,
}
impl FreeBusy {
    pub fn as_str(&self) -> &'static str {
        match self {
            FreeBusy::Free => "free",
            FreeBusy::Busy => "busy",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "free" => Some(FreeBusy::Free),
            "busy" => Some(FreeBusy::Busy),
            _ => None,
        }
    }
    /// Get free/busy based on RSVP status
    pub fn from_rsvp_status(status: RsvpStatus) -> Self {
        match status {
            RsvpStatus::Accepted => FreeBusy::Busy,
            RsvpStatus::Declined | RsvpStatus::Tentative => FreeBusy::Free,
        }
    }
}
impl std::fmt::Display for FreeBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Calendar event lifecycle status (`status` tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CalendarEventStatus {
    #[default]
    Active,
    Cancelled,
}
impl CalendarEventStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CalendarEventStatus::Active => "active",
            CalendarEventStatus::Cancelled => "cancelled",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "cancelled" | "canceled" => Some(CalendarEventStatus::Cancelled),
            "active" | "confirmed" => Some(CalendarEventStatus::Active),
            _ => None,
        }
    }
}
/// Event source (public, calendar collection, NIP-29 group, Marmot MLS group, or external ICS)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EventSource {
    #[default]
    Public,
    Calendar {
        calendar_id: String,
    },
    Nip29Group {
        relay_url: String,
        group_id: String,
    },
    MarmotGroup {
        mls_group_id: String,
        group_name: String,
    },
    ExternalIcs {
        feed_id: String,
        feed_name: String,
    },
}
/// Participant in a calendar event
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventParticipant {
    /// Participant pubkey (hex)
    pub pubkey: String,
    /// Relay hint for the participant
    pub relay_hint: Option<String>,
    /// Role: organizer, required, optional, speaker, moderator, participant
    pub role: Option<String>,
}
/// Event time - either ISO date string or Unix timestamp
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventTime {
    /// Date string in YYYY-MM-DD format (for kind 31922)
    Date(String),
    /// Unix timestamp in seconds (for kind 31923)
    Timestamp(u64),
    /// Local datetime with timezone (preserves TZID info).
    ///
    /// The `timestamp` field is a Unix epoch in **UTC** seconds.
    /// The `timezone` field is only used for presentation/display purposes
    /// (e.g., converting to local time for UI display), not for storage.
    /// When serializing to a tag, only the UTC timestamp is used.
    LocalDateTime {
        /// Unix epoch seconds in UTC
        timestamp: u64,
        /// Timezone identifier for display (e.g., "America/New_York")
        timezone: String,
    },
}
impl EventTime {
    /// Parse from string based on event type
    pub fn parse(s: &str, event_type: CalendarEventType) -> Option<Self> {
        match event_type {
            CalendarEventType::DateBased => {
                if s.len() == 10 && s.chars().nth(4) == Some('-') && s.chars().nth(7) == Some('-') {
                    let parts: Vec<&str> = s.split('-').collect();
                    if parts.len() != 3 {
                        return None;
                    }
                    let year = parts[0].parse::<i32>().ok()?;
                    let month = parts[1].parse::<i32>().ok()?;
                    let day = parts[2].parse::<i32>().ok()?;
                    if year < 1970 || !(1..=12).contains(&month) {
                        return None;
                    }
                    let _is_leap = is_leap_year(year);
                    let max_day = crate::date_math::days_in_month(year, month);
                    if max_day == 0 || !(1..=max_day).contains(&day) {
                        return None;
                    }
                    Some(EventTime::Date(s.to_string()))
                } else {
                    None
                }
            }
            CalendarEventType::TimeBased => s.parse::<u64>().ok().map(EventTime::Timestamp),
        }
    }
    /// Get as string for tag value
    pub fn as_tag_value(&self) -> String {
        match self {
            EventTime::Date(d) => d.clone(),
            EventTime::Timestamp(t) => t.to_string(),
            EventTime::LocalDateTime { timestamp, .. } => timestamp.to_string(),
        }
    }
    /// Get timestamp (for sorting/comparison)
    pub fn to_timestamp(&self) -> Option<u64> {
        match self {
            EventTime::Timestamp(t) => Some(*t),
            EventTime::LocalDateTime { timestamp, .. } => Some(*timestamp),
            EventTime::Date(d) => {
                let parts: Vec<&str> = d.split('-').collect();
                if parts.len() == 3 {
                    let year: i32 = parts[0].parse().ok()?;
                    let month: u32 = parts[1].parse().ok()?;
                    let day: u32 = parts[2].parse().ok()?;
                    let days = days_since_epoch(year, month, day)?;
                    Some((days as u64) * 86400)
                } else {
                    None
                }
            }
        }
    }
}
/// Calendar Event parsed from Kind 31922 or 31923 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalendarEvent {
    /// Unique event identifier (d-tag)
    pub d_tag: String,
    /// Nostr event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr for this event
    pub naddr: String,
    /// Coordinate string: "kind:pubkey:d-tag"
    pub coordinate: String,
    /// Event kind (31922 or 31923)
    pub kind: u16,
    /// Event type
    pub event_type: CalendarEventType,
    /// Created timestamp
    pub created_at: u64,
    /// Event title
    pub title: String,
    /// Start time (date or timestamp)
    pub start: EventTime,
    /// End time (date or timestamp)
    pub end: Option<EventTime>,
    /// Start timezone (IANA format, e.g., "America/New_York")
    pub start_tzid: Option<String>,
    /// End timezone (for events crossing timezones)
    pub end_tzid: Option<String>,
    /// Event summary/description
    pub summary: Option<String>,
    /// Full description (from event content)
    pub content: String,
    /// Event image URL
    pub image: Option<String>,
    /// Event locations (can have multiple)
    pub locations: Vec<String>,
    /// Geohash for physical location
    pub geohash: Option<String>,
    /// Event participants with roles
    pub participants: Vec<EventParticipant>,
    /// Hashtags
    pub hashtags: Vec<String>,
    /// Reference URLs
    pub references: Vec<String>,
    /// Calendar references (a-tags to kind 31924)
    pub calendar_refs: Vec<String>,
    /// Display color (hex)
    pub color: Option<String>,
    /// Event source (public, calendar, group, or external feed)
    pub source: EventSource,
    /// Lifecycle status (`active` or `cancelled`)
    #[serde(default)]
    pub status: CalendarEventStatus,
    /// Optional venue name (`venue_name` tag)
    #[serde(default)]
    pub venue_name: Option<String>,
    /// Optional external website URL (`url` / `website` tag)
    #[serde(default)]
    pub external_url: Option<String>,
    /// Optional external map link (`googleMapsUri` tag)
    #[serde(default)]
    pub map_uri: Option<String>,
    /// Optional extra venue clarification (`location_clarification` tag)
    #[serde(default)]
    pub location_clarification: Option<String>,
    /// Optional attendee capacity limit (`rsvp_limit` tag)
    #[serde(default)]
    pub rsvp_limit: Option<u32>,
    /// Optional NIP-29 group scope (`h` tag)
    #[serde(default)]
    pub group_ref: Option<String>,
    /// Optional linked Place coordinate (`a` tag targeting kind `37515`)
    #[serde(default)]
    pub place_ref: Option<String>,
    /// Optional linked live activity / Nest coordinate (`a` tag targeting `30311`/`30312`/`30313`)
    #[serde(default)]
    pub live_ref: Option<String>,
    /// Optional linked NIP-75 Zap Goal (`e` or `a` tag / `goal` tag)
    #[serde(default)]
    pub zap_goal_ref: Option<String>,
}
impl CalendarEvent {
    /// Check if event is an all-day event
    pub fn is_all_day(&self) -> bool {
        matches!(self.start, EventTime::Date(_))
    }
    /// Check if event has been cancelled by the organizer
    pub fn is_cancelled(&self) -> bool {
        self.status == CalendarEventStatus::Cancelled
    }
    /// Get start timestamp for sorting
    pub fn start_timestamp(&self) -> u64 {
        self.start.to_timestamp().unwrap_or(0)
    }
    /// Get end timestamp
    pub fn end_timestamp(&self) -> Option<u64> {
        self.end.as_ref().and_then(|e| e.to_timestamp())
    }
    /// Inclusive end date (`YYYY-MM-DD`) for kind `31922` date-based events.
    ///
    /// Per NIP-52 and RFC 5545 (`DTEND;VALUE=DATE`), kind `31922` `end` is
    /// exclusive: a single-day event on `2026-05-10` has `end = None` or
    /// `end = "2026-05-11"`. Returns the inclusive final day.
    pub fn inclusive_end_date(&self) -> Option<String> {
        let EventTime::Date(start_str) = &self.start else {
            return None;
        };
        let end_str = match &self.end {
            Some(EventTime::Date(e)) => Some(e.as_str()),
            _ => None,
        };
        date_event_inclusive_end(start_str, end_str)
    }
}
/// Calendar RSVP parsed from Kind 31925 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalendarRsvp {
    /// RSVP identifier (d-tag)
    pub d_tag: String,
    /// Nostr event ID (hex)
    pub event_id: String,
    /// Responder pubkey (hex)
    pub pubkey: String,
    /// Coordinate string
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
    /// RSVP status
    pub status: RsvpStatus,
    /// Free/busy indicator
    pub free_busy: FreeBusy,
    /// Referenced event coordinate (a-tag)
    pub event_coordinate: String,
    /// Optional relay hint from the `a` tag
    #[serde(default)]
    pub relay_hint: Option<String>,
    /// Optional event ID revision pin (`e` tag)
    #[serde(default)]
    pub event_id_ref: Option<String>,
    /// Event author pubkey (p-tag)
    pub event_author: Option<String>,
    /// Optional note (content)
    pub note: String,
}
/// Calendar collection parsed from Kind 31924 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calendar {
    /// Calendar identifier (d-tag)
    pub d_tag: String,
    /// Nostr event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr
    pub naddr: String,
    /// Coordinate string
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
    /// Calendar title
    pub title: String,
    /// Calendar description (content)
    pub content: String,
    /// Event references (a-tags to calendar events)
    pub event_refs: Vec<String>,
    /// Optional banner/cover image (`image` tag)
    #[serde(default)]
    pub image: Option<String>,
    /// Optional short summary (`summary` tag)
    #[serde(default)]
    pub summary: Option<String>,
    /// Hashtags (`t` tags)
    #[serde(default)]
    pub hashtags: Vec<String>,
    /// Most-precise geohash (`g` tag)
    #[serde(default)]
    pub geohash: Option<String>,
    /// Contributor / co-curator pubkeys (`p` tags)
    #[serde(default)]
    pub contributors: Vec<EventParticipant>,
    /// Reference URLs (`r` tags)
    #[serde(default)]
    pub references: Vec<String>,
}
/// Availability template parsed from Kind 31926 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityTemplate {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    /// Template title
    pub title: String,
    /// Slot duration in minutes
    pub duration_minutes: u32,
    /// Interval between slot starts in minutes
    pub interval_minutes: Option<u32>,
    /// Buffer before each slot in minutes
    pub buffer_before: Option<u32>,
    /// Buffer after each slot in minutes
    pub buffer_after: Option<u32>,
    /// Timezone
    pub timezone: Option<String>,
    /// Minimum notice period in days
    pub min_notice_days: Option<u32>,
    /// Maximum advance booking in days
    pub max_advance_days: Option<u32>,
    /// Payment amount in satoshis
    pub amount_sats: Option<u64>,
    /// Schedule entries: (day, start_time, end_time)
    pub schedule: Vec<ScheduleEntry>,
}
/// Schedule entry for availability template
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScheduleEntry {
    /// Day of week: MO, TU, WE, TH, FR, SA, SU
    pub day: String,
    /// Start time: HH:MM
    pub start_time: String,
    /// End time: HH:MM
    pub end_time: String,
}
/// Availability block parsed from Kind 31927 events
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityBlock {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub coordinate: String,
    pub created_at: u64,
    /// Start timestamp
    pub start: u64,
    /// End timestamp
    pub end: u64,
    /// Optional title
    pub title: Option<String>,
}
/// A bookable time slot computed from an [`AvailabilityTemplate`] minus busy intervals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableSlot {
    /// UTC start timestamp in seconds
    pub start: u64,
    /// UTC end timestamp in seconds
    pub end: u64,
}

/// Filter candidate slots against busy intervals (availability blocks + busy RSVPs),
/// applying `buffer_before_secs`, `buffer_after_secs`, `min_start_ts`, and `max_start_ts`.
pub fn filter_busy_slots(
    candidates: Vec<AvailableSlot>,
    busy_intervals: &[(u64, u64)],
    buffer_before_secs: u64,
    buffer_after_secs: u64,
    min_start_ts: u64,
    max_start_ts: Option<u64>,
) -> Vec<AvailableSlot> {
    candidates
        .into_iter()
        .filter(|slot| {
            if slot.end <= slot.start || slot.start < min_start_ts {
                return false;
            }
            if let Some(max_ts) = max_start_ts
                && slot.start > max_ts
            {
                return false;
            }
            let padded_start = slot.start.saturating_sub(buffer_before_secs);
            let padded_end = slot.end.saturating_add(buffer_after_secs);
            !busy_intervals
                .iter()
                .any(|&(b_start, b_end)| b_end > b_start && padded_start < b_end && b_start < padded_end)
        })
        .collect()
}
/// Parse a Kind 31922 or 31923 event into a CalendarEvent
pub fn parse_calendar_event(event: &Event) -> Result<CalendarEvent, String> {
    let kind = event.kind.as_u16();
    let event_type = CalendarEventType::from_kind(kind)
        .ok_or_else(|| format!("Expected kind 31922 or 31923, got {}", kind))?;
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", kind, pubkey, d_tag);
    let naddr = build_naddr(kind, &pubkey, &d_tag).unwrap_or_default();
    let title = tag_value(event, "title")
        .or_else(|| tag_value(event, "name"))
        .ok_or("Missing required 'title' tag")?;
    let start_str = tag_value(event, "start").ok_or("Missing required 'start' tag")?;
    let start = EventTime::parse(&start_str, event_type)
        .ok_or_else(|| format!("Invalid start time format: {}", start_str))?;
    let end = tag_value(event, "end").and_then(|s| EventTime::parse(&s, event_type));
    let start_tzid =
        tag_value(event, "start_tzid").or_else(|| tag_value(event, "timezone"));
    let end_tzid = tag_value(event, "end_tzid");
    let summary = tag_value(event, "summary");
    let content = event.content.clone();
    let image = tag_value(event, "image");
    let locations = tag_values(event, "location");
    // Pick the longest (most precise) valid geohash tag when multiple cascading
    // `g` tags are present (some clients emit shortest-first, others longest-first).
    let geohash = longest_geohash_tag(event);
    let participants = parse_participants(event);
    let hashtags = tag_values(event, "t");
    let references = tag_values(event, "r");
    let a_tags = tag_values(event, "a");
    let calendar_refs = a_tags
        .iter()
        .filter(|c| c.starts_with("31924:"))
        .cloned()
        .collect();
    let place_ref = a_tags
        .iter()
        .find(|c| c.starts_with("37515:"))
        .cloned();
    let live_ref = a_tags
        .iter()
        .find(|c| c.starts_with("30311:") || c.starts_with("30312:") || c.starts_with("30313:"))
        .cloned();
    let zap_goal_ref = tag_value(event, "goal")
        .or_else(|| a_tags.iter().find(|c| c.starts_with("9041:")).cloned());
    let status = tag_value(event, "status")
        .and_then(|s| CalendarEventStatus::from_str(&s))
        .unwrap_or(CalendarEventStatus::Active);
    let venue_name = tag_value(event, "venue_name");
    let external_url = tag_value(event, "url").or_else(|| tag_value(event, "website"));
    let map_uri = tag_value(event, "googleMapsUri");
    let location_clarification = tag_value(event, "location_clarification");
    let rsvp_limit = tag_value(event, "rsvp_limit").and_then(|s| s.parse::<u32>().ok());
    let group_ref = tag_value(event, "h");
    Ok(CalendarEvent {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        kind,
        event_type,
        created_at: event.created_at.as_secs(),
        title,
        start,
        end,
        start_tzid,
        end_tzid,
        summary,
        content,
        image,
        locations,
        geohash,
        participants,
        hashtags,
        references,
        calendar_refs,
        color: None,
        source: EventSource::Public,
        status,
        venue_name,
        external_url,
        map_uri,
        location_clarification,
        rsvp_limit,
        group_ref,
        place_ref,
        live_ref,
        zap_goal_ref,
    })
}
/// Parse a Kind 31925 event into a CalendarRsvp
pub fn parse_calendar_rsvp(event: &Event) -> Result<CalendarRsvp, String> {
    if event.kind.as_u16() != KIND_CALENDAR_RSVP {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_CALENDAR_RSVP,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_CALENDAR_RSVP, pubkey, d_tag);
    let status = tag_value(event, "status")
        .and_then(|s| RsvpStatus::from_str(&s))
        .ok_or("Missing or invalid 'status' tag")?;
    let free_busy = tag_value(event, "fb")
        .and_then(|s| FreeBusy::from_str(&s))
        .unwrap_or_else(|| FreeBusy::from_rsvp_status(status));
    let (event_coordinate, relay_hint) = event
        .tags
        .iter()
        .find_map(|t| {
            let slice = t.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("a") {
                let coord = slice.get(1)?.trim();
                if coord.is_empty() {
                    return None;
                }
                let hint = slice
                    .get(2)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                Some((coord.to_string(), hint))
            } else {
                None
            }
        })
        .ok_or("Missing required 'a' tag (event coordinate)")?;
    let event_id_ref = tag_value(event, "e").filter(|s| !s.trim().is_empty());
    let event_author = tag_value(event, "p");
    Ok(CalendarRsvp {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        coordinate,
        created_at: event.created_at.as_secs(),
        status,
        free_busy,
        event_coordinate,
        relay_hint,
        event_id_ref,
        event_author,
        note: event.content.clone(),
    })
}
/// Parse a Kind 31924 event into a Calendar
pub fn parse_calendar(event: &Event) -> Result<Calendar, String> {
    if event.kind.as_u16() != KIND_CALENDAR {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_CALENDAR,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_CALENDAR, pubkey, d_tag);
    let naddr = build_naddr(KIND_CALENDAR, &pubkey, &d_tag).unwrap_or_default();
    let title = tag_value(event, "title")
        .or_else(|| tag_value(event, "name"))
        .ok_or("Missing required 'title' tag")?;
    let event_refs = tag_values(event, "a")
        .into_iter()
        .filter(|c| c.starts_with("31922:") || c.starts_with("31923:"))
        .collect();
    Ok(Calendar {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        content: event.content.clone(),
        event_refs,
        image: tag_value(event, "image"),
        summary: tag_value(event, "summary"),
        hashtags: tag_values(event, "t"),
        geohash: longest_geohash_tag(event),
        contributors: parse_participants(event),
        references: tag_values(event, "r"),
    })
}
/// Parse a Kind 31926 event into an AvailabilityTemplate
pub fn parse_availability_template(event: &Event) -> Result<AvailabilityTemplate, String> {
    if event.kind.as_u16() != KIND_AVAILABILITY_TEMPLATE {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_AVAILABILITY_TEMPLATE,
            event.kind.as_u16(),
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_AVAILABILITY_TEMPLATE, pubkey, d_tag);
    let naddr = build_naddr(KIND_AVAILABILITY_TEMPLATE, &pubkey, &d_tag).unwrap_or_default();
    let title = tag_value(event, "title").unwrap_or_default();
    let duration_minutes = tag_value(event, "duration")
        .and_then(|s| parse_iso_duration_minutes(&s))
        .ok_or("Missing or invalid 'duration' tag")?;
    let interval_minutes =
        tag_value(event, "interval").and_then(|s| parse_iso_duration_minutes(&s));
    let buffer_before =
        tag_value(event, "buffer_before").and_then(|s| parse_iso_duration_minutes(&s));
    let buffer_after =
        tag_value(event, "buffer_after").and_then(|s| parse_iso_duration_minutes(&s));
    let timezone = tag_value(event, "tzid");
    let min_notice_days =
        tag_value(event, "min_notice").and_then(|s| parse_iso_duration_days(&s));
    let max_advance_days =
        tag_value(event, "max_advance").and_then(|s| parse_iso_duration_days(&s));
    let amount_sats = tag_value(event, "amount").and_then(|s| s.parse::<u64>().ok());
    let schedule = parse_schedule_entries(event);
    Ok(AvailabilityTemplate {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        duration_minutes,
        interval_minutes,
        buffer_before,
        buffer_after,
        timezone,
        min_notice_days,
        max_advance_days,
        amount_sats,
        schedule,
    })
}
/// Parse a Kind 31927 event into an AvailabilityBlock
pub fn parse_availability_block(event: &Event) -> Result<AvailabilityBlock, String> {
    if event.kind.as_u16() != KIND_AVAILABILITY_BLOCK {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_AVAILABILITY_BLOCK,
            event.kind.as_u16(),
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let coordinate = format!("{}:{}:{}", KIND_AVAILABILITY_BLOCK, pubkey, d_tag);
    let start = tag_value(event, "start")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or("Missing or invalid 'start' tag")?;
    let end = tag_value(event, "end")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or("Missing or invalid 'end' tag")?;
    if start >= end {
        return Err("Start time must be before end time".to_string());
    }
    let title = tag_value(event, "title");
    Ok(AvailabilityBlock {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        coordinate,
        created_at: event.created_at.as_secs(),
        start,
        end,
        title,
    })
}
/// Parse participants from p-tags: ["p", pubkey, relay_hint?, role?]
fn parse_participants(event: &Event) -> Vec<EventParticipant> {
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let pubkey = slice.get(1)?.to_string();
            let relay_hint = slice
                .get(2)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            let role = slice
                .get(3)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            Some(EventParticipant {
                pubkey,
                relay_hint,
                role,
            })
        })
        .collect()
}
/// Parse schedule entries from sch tags: ["sch", day, start, end]
/// Parse schedule entries from sch tags: ["sch", day, start_time, end_time].
/// Accepts both canonical RFC 5545 `MO..SU` and legacy full day names (`monday..sunday`),
/// normalizing every entry to canonical `MO..SU`.
fn parse_schedule_entries(event: &Event) -> Vec<ScheduleEntry> {
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("sch"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let raw_day = slice.get(1)?;
            let day = crate::ics_rrule::parse_rfc5545_weekday(raw_day)
                .map(crate::ics_rrule::weekday_to_rfc5545)?
                .to_string();
            let start_time = slice.get(2)?.trim().to_string();
            let end_time = slice.get(3)?.trim().to_string();
            if start_time.is_empty() || end_time.is_empty() {
                return None;
            }
            Some(ScheduleEntry {
                day,
                start_time,
                end_time,
            })
        })
        .collect()
}
/// Parse ISO-8601 duration in minutes (`PT{m}M`, `PT{h}H`, or `PT{h}H{m}M`).
fn parse_iso_duration_minutes(s: &str) -> Option<u32> {
    let rest = s.trim().strip_prefix("PT")?;
    if rest.is_empty() {
        return None;
    }
    let mut total_minutes: u32 = 0;
    let mut current = String::new();
    let mut parsed_any = false;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if (ch == 'H' || ch == 'h') && !current.is_empty() {
            let hours = current.parse::<u32>().ok()?;
            total_minutes = total_minutes.checked_add(hours.checked_mul(60)?)?;
            current.clear();
            parsed_any = true;
        } else if (ch == 'M' || ch == 'm') && !current.is_empty() {
            let mins = current.parse::<u32>().ok()?;
            total_minutes = total_minutes.checked_add(mins)?;
            current.clear();
            parsed_any = true;
        } else {
            return None;
        }
    }
    if parsed_any && current.is_empty() && total_minutes > 0 {
        Some(total_minutes)
    } else {
        None
    }
}
/// Parse ISO-8601 duration in days (P{d}D format)
fn parse_iso_duration_days(s: &str) -> Option<u32> {
    if s.starts_with("P") && s.ends_with("D") {
        let num_str = &s[1..s.len() - 1];
        num_str.parse::<u32>().ok()
    } else {
        None
    }
}
/// Calculate days since Unix epoch (simple implementation)
fn days_since_epoch(year: i32, month: u32, day: u32) -> Option<i64> {
    if year < 1970 || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = crate::date_math::days_in_month(year, month as i32);
    if day == 0 || day > max_day as u32 {
        return None;
    }
    Some(i64::from(crate::date_math::unix_days_from_civil(
        year,
        month as i32,
        day as i32,
    )))
}
fn is_leap_year(year: i32) -> bool {
    crate::date_math::is_leap_year(year)
}
/// Extract the longest valid geohash from an event's `g` tags.
fn longest_geohash_tag(event: &Event) -> Option<String> {
    tag_values(event, "g")
        .into_iter()
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty() && crate::places::Bounds::decode(g).is_some())
        .max_by_key(|g| g.len())
}

/// Maximum number of days expanded for a single multi-day event in calendar grids.
pub const MAX_MULTI_DAY_SPAN: usize = 366;

/// Compute the inclusive final date (`YYYY-MM-DD`) of a NIP-52 kind `31922`
/// date-based event.
///
/// Per NIP-52 / RFC 5545, `end` is exclusive (`start = 2026-05-10`,
/// `end = 2026-05-12` spans May 10 and May 11). If `end` is absent or equal to
/// `start`, returns `start`.
pub fn date_event_inclusive_end(start: &str, exclusive_end: Option<&str>) -> Option<String> {
    let start_d = chrono::NaiveDate::parse_from_str(start, "%Y-%m-%d").ok()?;
    let Some(end_str) = exclusive_end else {
        return Some(start_d.format("%Y-%m-%d").to_string());
    };
    let end_d = chrono::NaiveDate::parse_from_str(end_str, "%Y-%m-%d").ok()?;
    if end_d <= start_d {
        return Some(start_d.format("%Y-%m-%d").to_string());
    }
    let inclusive = end_d.pred_opt().unwrap_or(start_d).max(start_d);
    Some(inclusive.format("%Y-%m-%d").to_string())
}

/// Convert an inclusive UI end date (`YYYY-MM-DD`) into a NIP-52 exclusive
/// `end` tag value for kind `31922`.
///
/// Returns `Ok(None)` for a single-day event (`inclusive_end == start`) or
/// `Ok(Some(next_day))` for multi-day events; errors if `inclusive_end < start`.
pub fn date_event_exclusive_end_from_inclusive(
    start: &str,
    inclusive_end: Option<&str>,
) -> Result<Option<String>, String> {
    let start_d = chrono::NaiveDate::parse_from_str(start, "%Y-%m-%d")
        .map_err(|_| format!("Invalid start date '{start}', expected YYYY-MM-DD"))?;
    let Some(end_str) = inclusive_end.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let end_d = chrono::NaiveDate::parse_from_str(end_str, "%Y-%m-%d")
        .map_err(|_| format!("Invalid end date '{end_str}', expected YYYY-MM-DD"))?;
    if end_d < start_d {
        return Err("End date must be on or after start date".to_string());
    }
    if end_d == start_d {
        return Ok(None);
    }
    let exclusive = end_d
        .succ_opt()
        .ok_or_else(|| "End date out of range".to_string())?;
    Ok(Some(exclusive.format("%Y-%m-%d").to_string()))
}

/// Expand an inclusive `[start_date, inclusive_end_date]` pair (`YYYY-MM-DD`)
/// into all covered `YYYY-MM-DD` day keys, capped at [`MAX_MULTI_DAY_SPAN`].
pub fn expand_date_range_capped(start_date: &str, inclusive_end_date: &str) -> Vec<String> {
    let Ok(start_d) = chrono::NaiveDate::parse_from_str(start_date, "%Y-%m-%d") else {
        return Vec::new();
    };
    let end_d = chrono::NaiveDate::parse_from_str(inclusive_end_date, "%Y-%m-%d")
        .ok()
        .filter(|&d| d >= start_d)
        .unwrap_or(start_d);
    let mut days = Vec::new();
    let mut cur = start_d;
    while cur <= end_d && days.len() < MAX_MULTI_DAY_SPAN {
        days.push(cur.format("%Y-%m-%d").to_string());
        let Some(next) = cur.succ_opt() else {
            break;
        };
        cur = next;
    }
    days
}

/// Raw decrypted inner application event from an MLS encrypted group stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MlsRawAppEvent {
    pub event_id: String,
    pub sender_pubkey_hex: String,
    pub kind: u16,
    pub created_at: u64,
    pub content: String,
    pub tags: Vec<Vec<String>>,
}

/// Folded NIP-52 calendar event + its per-sender RSVP map inside an MLS group.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldedMlsCalendarEvent {
    pub event: CalendarEvent,
    pub rsvps: Vec<CalendarRsvp>,
}

/// Fold an append-only MLS group message list into active/cancelled NIP-52
/// calendar events and their latest per-sender RSVPs.
///
/// Rules enforced:
/// - `31922` / `31923` revisions fold by `(kind, sender_pubkey_hex, d_tag)`
///   keeping the newest `(created_at, Reverse(event_id))` (sender-only edits).
/// - Author-only `kind 5` deletes referencing an event's `event_id` (via `e`
///   tag) or coordinate (via `a` tag) mark the event `Cancelled` (keeping it
///   visible as cancelled in the group timeline rather than silently vanishing).
/// - `31925` RSVPs fold per `(event_coordinate, sender_pubkey_hex)` keeping
///   newest `(created_at, Reverse(event_id))`.
pub fn fold_mls_calendar_events(
    mls_group_id: &str,
    group_name: &str,
    messages: &[MlsRawAppEvent],
) -> Vec<FoldedMlsCalendarEvent> {
    use std::cmp::Reverse;
    use std::collections::{HashMap, HashSet};

    fn tag_first<'a>(tags: &'a [Vec<String>], key: &str) -> Option<&'a str> {
        tags.iter()
            .find(|t| t.first().map(String::as_str) == Some(key))
            .and_then(|t| t.get(1).map(String::as_str))
            .filter(|v| !v.is_empty())
    }
    fn tag_all(tags: &[Vec<String>], key: &str) -> Vec<String> {
        tags.iter()
            .filter(|t| t.first().map(String::as_str) == Some(key))
            .filter_map(|t| t.get(1).cloned())
            .filter(|v| !v.is_empty())
            .collect()
    }

    // Collect author-scoped kind-5 deletions (`e` IDs and `a` coordinates).
    let mut deleted_ids_by_sender: HashMap<String, HashSet<String>> = HashMap::new();
    let mut deleted_coords_by_sender: HashMap<String, HashSet<String>> = HashMap::new();
    for msg in messages {
        if msg.kind == 5 {
            let sender = msg.sender_pubkey_hex.to_ascii_lowercase();
            for eid in tag_all(&msg.tags, "e") {
                deleted_ids_by_sender
                    .entry(sender.clone())
                    .or_default()
                    .insert(eid);
            }
            for coord in tag_all(&msg.tags, "a") {
                deleted_coords_by_sender
                    .entry(sender.clone())
                    .or_default()
                    .insert(coord);
            }
        }
    }

    // Fold 31922 / 31923 events by `(kind, sender_lc, d_tag)`.
    let mut latest_events: HashMap<String, CalendarEvent> = HashMap::new();
    let mut rsvps_by_coord: HashMap<String, HashMap<String, CalendarRsvp>> = HashMap::new();

    for msg in messages {
        match msg.kind {
            KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT => {
                let Some(event_type) = CalendarEventType::from_kind(msg.kind) else {
                    continue;
                };
                let sender_lc = msg.sender_pubkey_hex.to_ascii_lowercase();
                let d_tag = tag_first(&msg.tags, "d")
                    .map(String::from)
                    .unwrap_or_else(|| msg.event_id.clone());
                let Some(title) = tag_first(&msg.tags, "title")
                    .or_else(|| tag_first(&msg.tags, "name"))
                    .map(String::from)
                else {
                    continue;
                };
                let Some(start) = tag_first(&msg.tags, "start")
                    .and_then(|s| EventTime::parse(s, event_type))
                else {
                    continue;
                };
                let end = tag_first(&msg.tags, "end").and_then(|s| EventTime::parse(s, event_type));
                let coordinate = format!("{}:{}:{}", msg.kind, sender_lc, d_tag);
                let mut status = tag_first(&msg.tags, "status")
                    .and_then(CalendarEventStatus::from_str)
                    .unwrap_or(CalendarEventStatus::Active);
                if deleted_ids_by_sender
                    .get(&sender_lc)
                    .is_some_and(|ids| ids.contains(&msg.event_id))
                    || deleted_coords_by_sender
                        .get(&sender_lc)
                        .is_some_and(|coords| coords.contains(&coordinate))
                {
                    status = CalendarEventStatus::Cancelled;
                }
                let geohash = tag_all(&msg.tags, "g")
                    .into_iter()
                    .filter(|g| crate::places::Bounds::decode(g).is_some())
                    .max_by_key(|g| g.len());
                let candidate = CalendarEvent {
                    d_tag,
                    event_id: msg.event_id.clone(),
                    pubkey: sender_lc.clone(),
                    // Never mint a public `naddr` for E2EE MLS group events.
                    naddr: String::new(),
                    coordinate: coordinate.clone(),
                    kind: msg.kind,
                    event_type,
                    created_at: msg.created_at,
                    title,
                    start,
                    end,
                    start_tzid: tag_first(&msg.tags, "start_tzid")
                        .or_else(|| tag_first(&msg.tags, "timezone"))
                        .map(String::from),
                    end_tzid: tag_first(&msg.tags, "end_tzid").map(String::from),
                    summary: tag_first(&msg.tags, "summary").map(String::from),
                    content: msg.content.clone(),
                    image: tag_first(&msg.tags, "image").map(String::from),
                    locations: tag_all(&msg.tags, "location"),
                    geohash,
                    participants: msg
                        .tags
                        .iter()
                        .filter(|t| t.first().map(String::as_str) == Some("p"))
                        .filter_map(|t| {
                            let pk = t.get(1)?.clone();
                            Some(EventParticipant {
                                pubkey: pk,
                                relay_hint: t.get(2).cloned().filter(|s| !s.is_empty()),
                                role: t.get(3).cloned().filter(|s| !s.is_empty()),
                            })
                        })
                        .collect(),
                    hashtags: tag_all(&msg.tags, "t"),
                    references: tag_all(&msg.tags, "r"),
                    calendar_refs: Vec::new(),
                    color: None,
                    source: EventSource::MarmotGroup {
                        mls_group_id: mls_group_id.to_string(),
                        group_name: group_name.to_string(),
                    },
                    status,
                    venue_name: tag_first(&msg.tags, "venue_name").map(String::from),
                    external_url: tag_first(&msg.tags, "url")
                        .or_else(|| tag_first(&msg.tags, "website"))
                        .map(String::from),
                    map_uri: tag_first(&msg.tags, "googleMapsUri").map(String::from),
                    location_clarification: tag_first(&msg.tags, "location_clarification")
                        .map(String::from),
                    rsvp_limit: tag_first(&msg.tags, "rsvp_limit")
                        .and_then(|s| s.parse::<u32>().ok()),
                    group_ref: Some(mls_group_id.to_string()),
                    place_ref: None,
                    live_ref: None,
                    zap_goal_ref: None,
                };
                match latest_events.entry(coordinate) {
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        let cur = entry.get();
                        let is_newer = (candidate.created_at, Reverse(candidate.event_id.as_str()))
                            > (cur.created_at, Reverse(cur.event_id.as_str()));
                        if is_newer {
                            entry.insert(candidate);
                        }
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(candidate);
                    }
                }
            }
            KIND_CALENDAR_RSVP => {
                let Some(coord) = tag_first(&msg.tags, "a").map(String::from) else {
                    continue;
                };
                let Some(status) = tag_first(&msg.tags, "status").and_then(RsvpStatus::from_str)
                else {
                    continue;
                };
                let sender_lc = msg.sender_pubkey_hex.to_ascii_lowercase();
                let d_tag = tag_first(&msg.tags, "d")
                    .map(String::from)
                    .unwrap_or_else(|| format!("rsvp-{coord}"));
                let free_busy = tag_first(&msg.tags, "fb")
                    .and_then(FreeBusy::from_str)
                    .unwrap_or_else(|| FreeBusy::from_rsvp_status(status));
                let rsvp = CalendarRsvp {
                    d_tag: d_tag.clone(),
                    event_id: msg.event_id.clone(),
                    pubkey: sender_lc.clone(),
                    coordinate: format!("{}:{}:{}", KIND_CALENDAR_RSVP, sender_lc, d_tag),
                    created_at: msg.created_at,
                    status,
                    free_busy,
                    event_coordinate: coord.clone(),
                    relay_hint: None,
                    event_id_ref: tag_first(&msg.tags, "e").map(String::from),
                    event_author: tag_first(&msg.tags, "p").map(String::from),
                    note: msg.content.clone(),
                };
                let per_event = rsvps_by_coord.entry(coord).or_default();
                match per_event.entry(sender_lc) {
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        let cur = entry.get();
                        let is_newer = (rsvp.created_at, Reverse(rsvp.event_id.as_str()))
                            > (cur.created_at, Reverse(cur.event_id.as_str()));
                        if is_newer {
                            entry.insert(rsvp);
                        }
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(rsvp);
                    }
                }
            }
            _ => {}
        }
    }

    let mut folded: Vec<FoldedMlsCalendarEvent> = latest_events
        .into_iter()
        .map(|(coord, event)| {
            let mut rsvps: Vec<CalendarRsvp> = rsvps_by_coord
                .remove(&coord)
                .map(|m| m.into_values().collect())
                .unwrap_or_default();
            rsvps.sort_by_key(|r| Reverse(r.created_at));
            FoldedMlsCalendarEvent { event, rsvps }
        })
        .collect();
    folded.sort_by(|a, b| {
        a.event
            .start_timestamp()
            .cmp(&b.event.start_timestamp())
            .then_with(|| a.event.coordinate.cmp(&b.event.coordinate))
    });
    folded
}

/// Online location patterns for detection
const ONLINE_PATTERNS: &[&str] = &[
    "http://",
    "https://",
    "www.",
    "zoom.us",
    "meet.google",
    "meet.",
    "teams.microsoft",
    "discord",
    "jitsi",
    "webex",
    "gotomeeting",
    "whereby",
    "gather.town",
    "meet.jit.si",
    "nostr.blue/nests",
    "nostrnests",
    "hivetalk",
    "zap.stream",
    "youtube.com",
    "youtu.be",
    "twitch.tv",
    "x.com/i/spaces",
    "cal.com",
    "online",
    "virtual",
    "remote",
];
/// Check if a location string represents an online/virtual location
pub fn is_online_location(location: &str) -> bool {
    let lower = location.to_lowercase();
    ONLINE_PATTERNS.iter().any(|p| lower.contains(p))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_rsvp_status_from_str() {
        assert_eq!(RsvpStatus::from_str("accepted"), Some(RsvpStatus::Accepted));
        assert_eq!(RsvpStatus::from_str("DECLINED"), Some(RsvpStatus::Declined));
        assert_eq!(
            RsvpStatus::from_str("tentative"),
            Some(RsvpStatus::Tentative)
        );
        assert_eq!(RsvpStatus::from_str("invalid"), None);
    }
    #[test]
    fn test_free_busy_from_rsvp_status() {
        assert_eq!(
            FreeBusy::from_rsvp_status(RsvpStatus::Accepted),
            FreeBusy::Busy
        );
        assert_eq!(
            FreeBusy::from_rsvp_status(RsvpStatus::Declined),
            FreeBusy::Free
        );
        assert_eq!(
            FreeBusy::from_rsvp_status(RsvpStatus::Tentative),
            FreeBusy::Free
        );
    }
    #[test]
    fn test_event_time_date() {
        let time = EventTime::parse("2024-12-25", CalendarEventType::DateBased);
        assert!(matches!(time, Some(EventTime::Date(_))));
        let time = EventTime::parse("invalid", CalendarEventType::DateBased);
        assert!(time.is_none());
        let impossible = EventTime::parse("2024-02-30", CalendarEventType::DateBased);
        assert!(impossible.is_none());
        let pre_epoch = EventTime::parse("1969-12-31", CalendarEventType::DateBased);
        assert!(pre_epoch.is_none());
    }
    #[test]
    fn test_event_time_timestamp() {
        let time = EventTime::parse("1735123200", CalendarEventType::TimeBased);
        assert!(matches!(time, Some(EventTime::Timestamp(1735123200))));
        let time = EventTime::parse("invalid", CalendarEventType::TimeBased);
        assert!(time.is_none());
    }
    #[test]
    fn test_event_time_local_datetime_tag_value() {
        let time = EventTime::LocalDateTime {
            timestamp: 1735123200,
            timezone: "America/New_York".to_string(),
        };
        assert_eq!(time.as_tag_value(), "1735123200");
        let time = EventTime::LocalDateTime {
            timestamp: 0,
            timezone: "UTC".to_string(),
        };
        assert_eq!(time.as_tag_value(), "0");
        let time = EventTime::LocalDateTime {
            timestamp: 9999999999,
            timezone: "Europe/London".to_string(),
        };
        assert_eq!(time.as_tag_value(), "9999999999");
    }
    #[test]
    fn test_event_time_local_datetime_to_timestamp() {
        let time = EventTime::LocalDateTime {
            timestamp: 1735123200,
            timezone: "America/New_York".to_string(),
        };
        assert_eq!(time.to_timestamp(), Some(1735123200));
        let time = EventTime::LocalDateTime {
            timestamp: 0,
            timezone: "UTC".to_string(),
        };
        assert_eq!(time.to_timestamp(), Some(0));
    }
    #[test]
    fn test_iso_duration_minutes() {
        assert_eq!(parse_iso_duration_minutes("PT30M"), Some(30));
        assert_eq!(parse_iso_duration_minutes("PT60M"), Some(60));
        assert_eq!(parse_iso_duration_minutes("invalid"), None);
    }
    #[test]
    fn test_iso_duration_days() {
        assert_eq!(parse_iso_duration_days("P1D"), Some(1));
        assert_eq!(parse_iso_duration_days("P30D"), Some(30));
        assert_eq!(parse_iso_duration_days("invalid"), None);
    }
    #[test]
    fn test_is_online_location() {
        assert!(is_online_location("https://zoom.us/j/123456"));
        assert!(is_online_location("meet.google.com/abc-def"));
        assert!(is_online_location("Online meeting"));
        assert!(is_online_location("Virtual event"));
        assert!(!is_online_location("123 Main Street, NYC"));
        assert!(!is_online_location("Conference Room A"));
    }
    #[test]
    fn test_calendar_event_type() {
        assert_eq!(
            CalendarEventType::from_kind(31922),
            Some(CalendarEventType::DateBased),
        );
        assert_eq!(
            CalendarEventType::from_kind(31923),
            Some(CalendarEventType::TimeBased),
        );
        assert_eq!(CalendarEventType::from_kind(12345), None);
    }
    #[test]
    fn test_days_since_epoch() {
        assert_eq!(days_since_epoch(1970, 1, 1), Some(0));
        assert_eq!(days_since_epoch(1970, 1, 2), Some(1));
    }
    #[test]
    fn test_parse_invalid_dates() {
        use super::CalendarEventType;
        use super::EventTime;
        assert_eq!(
            EventTime::parse("2024-02-30", CalendarEventType::DateBased),
            None,
            "Invalid day 30 in February should return None"
        );
        assert_eq!(
            EventTime::parse("2024-00-00", CalendarEventType::DateBased),
            None,
            "Invalid month 0 and day 0 should return None"
        );
        assert_eq!(
            EventTime::parse("2024-13-01", CalendarEventType::DateBased),
            None,
            "Invalid month 13 should return None"
        );
        assert_eq!(
            EventTime::parse("0001-01-01", CalendarEventType::DateBased),
            None,
            "Pre-1970 date should return None"
        );
    }
    #[test]
    fn test_to_timestamp_pre_epoch() {
        use super::CalendarEventType;
        use super::EventTime;
        let result = EventTime::parse("1969-01-01", CalendarEventType::DateBased);
        assert_eq!(result, None, "Pre-1970 dates should not parse");
    }
    #[test]
    fn test_rsvp_maybe_alias_and_e_tag_and_hint() {
        assert_eq!(RsvpStatus::from_str("maybe"), Some(RsvpStatus::Tentative));
        let keys = Keys::generate();
        let host = Keys::generate().public_key().to_hex();
        let coord = format!("31923:{host}:meetup");
        let ev = EventBuilder::new(Kind::Custom(KIND_CALENDAR_RSVP), "See you there!")
            .tags([
                Tag::identifier("rsvp-1"),
                Tag::custom("a", [coord.as_str(), "wss://relay.example.com"]),
                Tag::custom("e", ["deadbeef"]),
                Tag::custom("p", [host.as_str()]),
                Tag::custom("status", ["maybe"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_calendar_rsvp(&ev).unwrap();
        assert_eq!(parsed.status, RsvpStatus::Tentative);
        assert_eq!(parsed.event_coordinate, coord);
        assert_eq!(parsed.relay_hint.as_deref(), Some("wss://relay.example.com"));
        assert_eq!(parsed.event_id_ref.as_deref(), Some("deadbeef"));
        assert_eq!(parsed.note, "See you there!");
    }
    #[test]
    fn test_longest_geohash_and_ecosystem_tags_and_cancelled() {
        let keys = Keys::generate();
        let place_coord = format!("37515:{}:cafe", keys.public_key().to_hex());
        let ev = EventBuilder::new(Kind::Custom(KIND_TIME_CALENDAR_EVENT), "Details")
            .tags([
                Tag::identifier("ev-1"),
                Tag::custom("title", ["Bitcoin Meetup"]),
                Tag::custom("start", ["1800000000"]),
                Tag::custom("g", ["u2"]),
                Tag::custom("g", ["u2fk"]),
                Tag::custom("g", ["u2fkbr89"]),
                Tag::custom("g", ["u2f"]),
                Tag::custom("status", ["cancelled"]),
                Tag::custom("venue_name", ["Satoshi Hall"]),
                Tag::custom("website", ["https://example.org"]),
                Tag::custom("rsvp_limit", ["50"]),
                Tag::custom("a", [place_coord.as_str()]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_calendar_event(&ev).unwrap();
        assert_eq!(parsed.geohash.as_deref(), Some("u2fkbr89"));
        assert!(parsed.is_cancelled());
        assert_eq!(parsed.venue_name.as_deref(), Some("Satoshi Hall"));
        assert_eq!(parsed.external_url.as_deref(), Some("https://example.org"));
        assert_eq!(parsed.rsvp_limit, Some(50));
        assert_eq!(parsed.place_ref.as_deref(), Some(place_coord.as_str()));
    }
    #[test]
    fn test_exclusive_date_roundtrip_and_multiday_cap() {
        assert_eq!(
            date_event_inclusive_end("2026-05-10", None),
            Some("2026-05-10".to_string())
        );
        assert_eq!(
            date_event_inclusive_end("2026-05-10", Some("2026-05-11")),
            Some("2026-05-10".to_string())
        );
        assert_eq!(
            date_event_inclusive_end("2026-05-10", Some("2026-05-13")),
            Some("2026-05-12".to_string())
        );
        assert_eq!(
            date_event_exclusive_end_from_inclusive("2026-05-10", Some("2026-05-10")).unwrap(),
            None
        );
        assert_eq!(
            date_event_exclusive_end_from_inclusive("2026-05-10", Some("2026-05-12")).unwrap(),
            Some("2026-05-13".to_string())
        );
        assert!(date_event_exclusive_end_from_inclusive("2026-05-10", Some("2026-05-09")).is_err());

        let days = expand_date_range_capped("2026-05-10", "2026-05-12");
        assert_eq!(days, vec!["2026-05-10", "2026-05-11", "2026-05-12"]);
        let capped = expand_date_range_capped("2026-01-01", "2030-01-01");
        assert_eq!(capped.len(), MAX_MULTI_DAY_SPAN);
    }
    #[test]
    fn test_fold_mls_calendar_events_enforces_authorship_and_privacy() {
        let alice = "aaaa";
        let bob = "bbbb";
        let coord = format!("31923:{alice}:standup");
        let msgs = vec![
            MlsRawAppEvent {
                event_id: "e1".into(),
                sender_pubkey_hex: alice.into(),
                kind: KIND_TIME_CALENDAR_EVENT,
                created_at: 100,
                content: "Initial".into(),
                tags: vec![
                    vec!["d".into(), "standup".into()],
                    vec!["title".into(), "Team Sync".into()],
                    vec!["start".into(), "1800000000".into()],
                ],
            },
            // Bob tries to spoof-delete Alice's event: ignored!
            MlsRawAppEvent {
                event_id: "d_bad".into(),
                sender_pubkey_hex: bob.into(),
                kind: 5,
                created_at: 110,
                content: String::new(),
                tags: vec![vec!["e".into(), "e1".into()]],
            },
            // Alice revises her event
            MlsRawAppEvent {
                event_id: "e2".into(),
                sender_pubkey_hex: alice.into(),
                kind: KIND_TIME_CALENDAR_EVENT,
                created_at: 120,
                content: "Moved".into(),
                tags: vec![
                    vec!["d".into(), "standup".into()],
                    vec!["title".into(), "Team Sync (Updated)".into()],
                    vec!["start".into(), "1800003600".into()],
                ],
            },
            // Bob RSVPs accepted then changes to tentative
            MlsRawAppEvent {
                event_id: "r1".into(),
                sender_pubkey_hex: bob.into(),
                kind: KIND_CALENDAR_RSVP,
                created_at: 130,
                content: String::new(),
                tags: vec![
                    vec!["a".into(), coord.clone()],
                    vec!["status".into(), "accepted".into()],
                ],
            },
            MlsRawAppEvent {
                event_id: "r2".into(),
                sender_pubkey_hex: bob.into(),
                kind: KIND_CALENDAR_RSVP,
                created_at: 140,
                content: "Might be late".into(),
                tags: vec![
                    vec!["a".into(), coord.clone()],
                    vec!["status".into(), "tentative".into()],
                ],
            },
        ];
        let folded = fold_mls_calendar_events("grp1", "Core Team", &msgs);
        assert_eq!(folded.len(), 1);
        let item = &folded[0];
        assert_eq!(item.event.title, "Team Sync (Updated)");
        assert!(!item.event.is_cancelled());
        assert!(item.event.naddr.is_empty(), "MLS events must never mint a public naddr");
        assert_eq!(item.rsvps.len(), 1);
        assert_eq!(item.rsvps[0].status, RsvpStatus::Tentative);

        // Now Alice cancels via kind 5 targeting her event
        let mut with_cancel = msgs;
        with_cancel.push(MlsRawAppEvent {
            event_id: "d_ok".into(),
            sender_pubkey_hex: alice.into(),
            kind: 5,
            created_at: 150,
            content: String::new(),
            tags: vec![vec!["a".into(), coord]],
        });
        let folded_cancelled = fold_mls_calendar_events("grp1", "Core Team", &with_cancel);
        assert!(folded_cancelled[0].event.is_cancelled());
    }
    #[test]
    fn test_availability_template_normalizes_legacy_days_and_iso_durations() {
        assert_eq!(parse_iso_duration_minutes("PT30M"), Some(30));
        assert_eq!(parse_iso_duration_minutes("PT1H"), Some(60));
        assert_eq!(parse_iso_duration_minutes("PT1H30M"), Some(90));
        assert_eq!(parse_iso_duration_minutes("PT0M"), None);

        use nostr::prelude::{EventBuilder, Keys, Kind, Tag};
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_AVAILABILITY_TEMPLATE), "")
            .tag(Tag::identifier("office-hours"))
            .tag(Tag::custom("title", vec!["Office Hours".to_string()]))
            .tag(Tag::custom("duration", vec!["PT1H".to_string()]))
            .tag(Tag::custom("sch", vec!["monday".to_string(), "09:00".to_string(), "12:00".to_string()]))
            .tag(Tag::custom("sch", vec!["WE".to_string(), "14:00".to_string(), "17:00".to_string()]))
            .finalize(&keys)
            .unwrap();
        let parsed = parse_availability_template(&ev).unwrap();
        assert_eq!(parsed.duration_minutes, 60);
        assert_eq!(parsed.schedule.len(), 2);
        assert_eq!(parsed.schedule[0].day, "MO");
        assert_eq!(parsed.schedule[1].day, "WE");

        // Filter busy slots respects buffers and min/max bounds
        let candidates = vec![
            AvailableSlot { start: 1000, end: 2800 },
            AvailableSlot { start: 3000, end: 4800 },
            AvailableSlot { start: 6000, end: 7800 },
        ];
        // Busy interval overlaps slot 2 via 300s buffer_after
        let free = filter_busy_slots(candidates, &[(5000, 5600)], 0, 300, 1500, Some(7000));
        assert_eq!(free, vec![AvailableSlot { start: 6000, end: 7800 }]);
    }
}
