//! Calendar Store
//! Handles NIP-52 calendar events and NIP-53 meeting events
//! - Caching, filtering, and state management
//! - RSVPs and availability
//!
//! ## Submodules
//! - `filters`: Event filter types and filtering logic
//! - `fetch`: Async fetch/subscribe functions for events, RSVPs, availability
//! - `publish`: Event creation, publishing, and RSVP submission
#![allow(dead_code)]
#![allow(unused_imports)]

mod fetch;
mod filters;
mod publish;

pub use fetch::*;
pub use filters::*;
pub use publish::*;

use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
type StdResult<T, E> = std::result::Result<T, E>;
use crate::utils::nip52::{
    parse_calendar_event, parse_calendar_rsvp, AvailabilityBlock, AvailabilityTemplate,
    CalendarEvent, CalendarRsvp, EventTime, KIND_AVAILABILITY_BLOCK, KIND_AVAILABILITY_TEMPLATE,
    KIND_CALENDAR_RSVP, KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use crate::utils::nip53::{
    parse_meeting_room_event, parse_meeting_space, parse_room_presence, LiveActivityEvent,
    RoomPresence, KIND_MEETING_ROOM, KIND_MEETING_SPACE, KIND_ROOM_PRESENCE,
};

const EVENT_CACHE_SIZE: usize = 500;
const DEFAULT_CALENDAR_DURATION_SECS: u64 = 86_400;
const DEFAULT_LIVE_DURATION_SECS: u64 = 7_200;

/// Calendar events cache (keyed by coordinate string)
pub static CALENDAR_EVENTS_CACHE: LazyLock<Mutex<LruCache<String, CalendarEvent>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(EVENT_CACHE_SIZE).unwrap())));
/// Live activity events cache (meetings, streams) - keyed by coordinate
pub static LIVE_EVENTS_CACHE: LazyLock<Mutex<LruCache<String, LiveActivityEvent>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(EVENT_CACHE_SIZE).unwrap())));
/// RSVPs cache (keyed by event coordinate)
pub static RSVPS_CACHE: LazyLock<Mutex<HashMap<String, Vec<CalendarRsvp>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// User's own RSVPs (keyed by event coordinate -> status)
pub static MY_RSVPS_CACHE: LazyLock<Mutex<HashMap<String, CalendarRsvp>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Availability templates (keyed by coordinate)
pub static AVAILABILITY_TEMPLATES_CACHE: LazyLock<Mutex<LruCache<String, AvailabilityTemplate>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(50).unwrap())));
/// Availability blocks (keyed by coordinate)
pub static AVAILABILITY_BLOCKS_CACHE: LazyLock<Mutex<LruCache<String, AvailabilityBlock>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(100).unwrap())));
/// Events sorted by date for efficient calendar rendering
pub static EVENTS_BY_DATE: GlobalSignal<BTreeMap<String, Vec<String>>> =
    GlobalSignal::new(BTreeMap::new);
/// Whether the calendar store has been initialized
pub static CALENDAR_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Currently loading events (counter: > 0 means loading)
pub static LOADING_EVENTS: GlobalSignal<u32> = GlobalSignal::new(|| 0);
/// All unique hashtags from events
pub static ALL_EVENT_HASHTAGS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);
/// Calendars cache
pub static CALENDARS_CACHE: LazyLock<Mutex<LruCache<String, crate::utils::nip52::Calendar>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(50).unwrap())));

/// Get a calendar event from cache by coordinate
pub fn get_cached_event(coordinate: &str) -> Option<CalendarEvent> {
    CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}
/// Get a calendar event from cache by naddr
pub fn get_cached_event_by_naddr(naddr: &str) -> Option<CalendarEvent> {
    let cache = CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, event)| event.naddr == naddr)
        .map(|(_, event)| event.clone())
}
/// Cache a calendar event
pub fn cache_event(event: CalendarEvent) {
    let (old_date_key, new_date_key, hashtags_to_add, coord) = {
        let mut cache = CALENDAR_EVENTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache
            .peek(&event.coordinate)
            .is_some_and(|existing| existing.created_at >= event.created_at)
        {
            return;
        }
        let old_date_key = cache
            .peek(&event.coordinate)
            .map(|existing| get_date_key(&existing.start));
        let new_date_key = get_date_key(&event.start);
        let hashtags_to_add = event.hashtags.clone();
        let coord = event.coordinate.clone();
        cache.put(coord.clone(), event);
        (old_date_key, new_date_key, hashtags_to_add, coord)
    };
    {
        let mut hashtags = ALL_EVENT_HASHTAGS.write();
        for tag in hashtags_to_add {
            hashtags.insert(tag);
        }
    }
    {
        let mut by_date = EVENTS_BY_DATE.write();
        // Remove from old date bucket if event moved dates
        if let Some(old_date_key) = old_date_key
            && old_date_key != new_date_key
            && let Some(old_vec) = by_date.get_mut(&old_date_key)
        {
            old_vec.retain(|c| c != &coord);
        }
        let entry = by_date.entry(new_date_key).or_default();
        if !entry.contains(&coord) {
            entry.push(coord);
        }
    }
}
/// Get date key (YYYY-MM-DD) from EventTime
fn get_date_key(time: &EventTime) -> String {
    match time {
        EventTime::Date(d) => d.clone(),
        EventTime::Timestamp(ts) | EventTime::LocalDateTime { timestamp: ts, .. } => {
            use chrono::{Local, TimeZone};
            const MAX_TIMESTAMP: i64 = 253_402_300_799; // Year 9999
            let ts_i64 = i64::try_from(*ts)
                .unwrap_or(MAX_TIMESTAMP)
                .min(MAX_TIMESTAMP);
            let Some(dt) = Local.timestamp_opt(ts_i64, 0).single() else {
                return String::new();
            };
            dt.format("%Y-%m-%d").to_string()
        }
    }
}
/// Parse and cache calendar events from nostr events
/// Uses HashSet for O(1) deduplication lookups instead of O(n) Vec::contains
pub fn cache_calendar_events(events: &[NostrEvent]) {
    use std::collections::HashSet;
    let mut cache = CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut hashtags = ALL_EVENT_HASHTAGS.write();
    let mut by_date = EVENTS_BY_DATE.write();
    let mut existing_by_date: HashMap<String, HashSet<String>> = HashMap::new();
    for event in events {
        if let Ok(cal_event) = parse_calendar_event(event) {
            let is_newer = cache
                .peek(&cal_event.coordinate)
                .is_none_or(|existing| cal_event.created_at > existing.created_at);
            if !is_newer {
                continue;
            }
            for tag in &cal_event.hashtags {
                hashtags.insert(tag.clone());
            }
            let new_date_key = get_date_key(&cal_event.start);
            // Remove from old date bucket if event moved dates
            if let Some(existing_event) = cache.peek(&cal_event.coordinate) {
                let old_date_key = get_date_key(&existing_event.start);
                if old_date_key != new_date_key {
                    if let Some(old_vec) = by_date.get_mut(&old_date_key) {
                        old_vec.retain(|c| c != &cal_event.coordinate);
                    }
                    if let Some(old_set) = existing_by_date.get_mut(&old_date_key) {
                        old_set.remove(&cal_event.coordinate);
                    }
                }
            }
            let existing = existing_by_date
                .entry(new_date_key.clone())
                .or_insert_with(|| {
                    by_date
                        .get(&new_date_key)
                        .map(|v| v.iter().cloned().collect())
                        .unwrap_or_default()
                });
            if existing.insert(cal_event.coordinate.clone()) {
                by_date
                    .entry(new_date_key)
                    .or_default()
                    .push(cal_event.coordinate.clone());
            }
            cache.put(cal_event.coordinate.clone(), cal_event);
        }
    }
}
/// Cache live activity events
pub fn cache_live_events(events: &[NostrEvent]) {
    let mut cache = LIVE_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut hashtags = ALL_EVENT_HASHTAGS.write();
    for event in events {
        let kind = event.kind.as_u16();
        let activity = match kind {
            KIND_MEETING_ROOM => parse_meeting_room_event(event)
                .ok()
                .map(LiveActivityEvent::Meeting),
            KIND_MEETING_SPACE => parse_meeting_space(event)
                .ok()
                .map(LiveActivityEvent::Space),
            _ => None,
        };
        if let Some(activity) = activity {
            for tag in activity.hashtags() {
                hashtags.insert(tag.clone());
            }
            let coord = activity.coordinate().to_string();
            let new_created_at = match &activity {
                LiveActivityEvent::Meeting(m) => m.created_at,
                LiveActivityEvent::Space(s) => s.created_at,
            };
            let should_insert = cache.peek(&coord).is_none_or(|existing| {
                new_created_at
                    > match existing {
                        LiveActivityEvent::Meeting(m) => m.created_at,
                        LiveActivityEvent::Space(s) => s.created_at,
                    }
            });
            if should_insert {
                cache.put(coord, activity);
            }
        }
    }
}
/// Deduplicate events by coordinate, keeping the newest version by `created_at`.
/// Handles parameterized replaceable events (NIP-52 calendar, NIP-53 meetings)
/// where the same coordinate can have multiple event IDs from different relays.
pub fn dedupe_events_by_coordinate(events: Vec<UnifiedEvent>) -> Vec<UnifiedEvent> {
    let mut map: HashMap<String, UnifiedEvent> = HashMap::with_capacity(events.len());
    for event in events {
        let coord = event.coordinate().to_string();
        let created_at = event.created_at();
        match map.entry(coord) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if created_at > entry.get().created_at() {
                    entry.insert(event);
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(event);
            }
        }
    }
    map.into_values().collect()
}

/// Get all cached calendar events
pub fn get_all_cached_events() -> Vec<CalendarEvent> {
    let cache = CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, event)| event.clone()).collect()
}
/// Get all cached live activities
pub fn get_all_live_events() -> Vec<LiveActivityEvent> {
    let cache = LIVE_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, event)| event.clone()).collect()
}
/// Get all events (calendar + live) combined
pub fn get_all_events_combined() -> Vec<UnifiedEvent> {
    let mut all = Vec::new();
    {
        let calendar_cache = CALENDAR_EVENTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, event) in calendar_cache.iter() {
            all.push(UnifiedEvent::Calendar(event.clone()));
        }
    }
    {
        let live_cache = LIVE_EVENTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, event) in live_cache.iter() {
            all.push(UnifiedEvent::Live(event.clone()));
        }
    }
    all
}
/// Get events for a specific date
pub fn get_events_for_date(date: &str) -> Vec<CalendarEvent> {
    let by_date = EVENTS_BY_DATE.read();
    let cache = CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    by_date
        .get(date)
        .map(|coords| {
            coords
                .iter()
                .filter_map(|coord| cache.peek(coord).cloned())
                .collect()
        })
        .unwrap_or_default()
}
/// Get events for a date range
pub fn get_events_in_range(start_date: &str, end_date: &str) -> Vec<CalendarEvent> {
    let by_date = EVENTS_BY_DATE.read();
    let cache = CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    by_date
        .range(start_date.to_string()..=end_date.to_string())
        .flat_map(|(_, coords)| coords.iter().filter_map(|coord| cache.peek(coord).cloned()))
        .collect()
}

/// Unified event type for display (calendar events + live activities)
#[derive(Clone, Debug, PartialEq)]
pub enum UnifiedEvent {
    Calendar(CalendarEvent),
    Live(LiveActivityEvent),
}
impl UnifiedEvent {
    pub fn title(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.title,
            UnifiedEvent::Live(e) => e.title(),
        }
    }
    pub fn coordinate(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.coordinate,
            UnifiedEvent::Live(e) => e.coordinate(),
        }
    }
    pub fn created_at(&self) -> u64 {
        match self {
            UnifiedEvent::Calendar(e) => e.created_at,
            UnifiedEvent::Live(e) => match e {
                LiveActivityEvent::Meeting(m) => m.created_at,
                LiveActivityEvent::Space(s) => s.created_at,
            },
        }
    }
    pub fn naddr(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.naddr,
            UnifiedEvent::Live(e) => e.naddr(),
        }
    }
    pub fn pubkey(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.pubkey,
            UnifiedEvent::Live(e) => e.pubkey(),
        }
    }
    pub fn start_timestamp(&self) -> u64 {
        match self {
            UnifiedEvent::Calendar(e) => e.start_timestamp(),
            UnifiedEvent::Live(e) => e.start_timestamp(),
        }
    }
    pub fn end_timestamp(&self) -> Option<u64> {
        match self {
            UnifiedEvent::Calendar(e) => e.end_timestamp(),
            UnifiedEvent::Live(e) => e.end_timestamp(),
        }
    }
    /// Get the effective end timestamp for filtering purposes
    /// Uses end_timestamp if available, otherwise estimates from start
    pub fn effective_end_timestamp(&self) -> u64 {
        self.end_timestamp().unwrap_or_else(|| match self {
            UnifiedEvent::Calendar(_) => self.start_timestamp() + DEFAULT_CALENDAR_DURATION_SECS,
            UnifiedEvent::Live(_) => self.start_timestamp() + DEFAULT_LIVE_DURATION_SECS,
        })
    }
    pub fn image(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.image.as_deref(),
            UnifiedEvent::Live(e) => e.image(),
        }
    }
    pub fn hashtags(&self) -> Vec<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.hashtags.iter().map(|s| s.as_str()).collect(),
            UnifiedEvent::Live(e) => e.hashtags().iter().map(|s| s.as_str()).collect(),
        }
    }
    pub fn is_all_day(&self) -> bool {
        match self {
            UnifiedEvent::Calendar(e) => e.is_all_day(),
            UnifiedEvent::Live(_) => false,
        }
    }
    pub fn locations(&self) -> &[String] {
        match self {
            UnifiedEvent::Calendar(e) => &e.locations,
            UnifiedEvent::Live(_) => &[],
        }
    }
    pub fn is_live(&self) -> bool {
        match self {
            UnifiedEvent::Calendar(_) => false,
            UnifiedEvent::Live(e) => e.is_live(),
        }
    }
    /// Get the live activity status (for NIP-53 events)
    pub fn live_status(&self) -> Option<crate::utils::nip53::LiveStatus> {
        match self {
            UnifiedEvent::Calendar(_) => None,
            UnifiedEvent::Live(e) => Some(e.status()),
        }
    }
    /// Get the first location (if any)
    pub fn location(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.locations.first().map(|s| s.as_str()),
            UnifiedEvent::Live(e) => e.location(),
        }
    }
    /// Get geohash (if any)
    pub fn geohash(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.geohash.as_deref(),
            UnifiedEvent::Live(e) => e.geohash(),
        }
    }
    /// Check if this is a calendar event (NIP-52) vs live activity (NIP-53)
    pub fn is_calendar_event(&self) -> bool {
        matches!(self, UnifiedEvent::Calendar(_))
    }
    /// Check if this is a livestream event (kind 30311)
    /// Note: Livestreams are handled separately at /videos/live, not through UnifiedEvent
    pub fn is_livestream(&self) -> bool {
        false
    }
    /// Get URL to join this event (for meetings)
    pub fn join_url(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(_) => None,
            UnifiedEvent::Live(e) => e.join_url(),
        }
    }
    /// Get event summary/description
    pub fn summary(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.summary.as_deref(),
            UnifiedEvent::Live(e) => e.summary(),
        }
    }
    /// Get event content (full description)
    pub fn content(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.content,
            UnifiedEvent::Live(LiveActivityEvent::Meeting(e)) => &e.content,
            UnifiedEvent::Live(LiveActivityEvent::Space(_)) => "",
        }
    }
}

/// Determine whether `candidate` is strictly newer than `existing` per NIP-01
/// addressable replacement semantics: higher `created_at` wins, with
/// lexicographically smaller `event_id` breaking ties.
pub fn is_newer_rsvp(candidate: &CalendarRsvp, existing: &CalendarRsvp) -> bool {
    (
        candidate.created_at,
        std::cmp::Reverse(candidate.event_id.as_str()),
    ) > (
        existing.created_at,
        std::cmp::Reverse(existing.event_id.as_str()),
    )
}

/// Deduplicate RSVPs by responder pubkey, keeping only the newest RSVP per author.
pub fn dedupe_rsvps_by_pubkey(rsvps: Vec<CalendarRsvp>) -> Vec<CalendarRsvp> {
    let mut latest: HashMap<String, CalendarRsvp> = HashMap::with_capacity(rsvps.len());
    for rsvp in rsvps {
        match latest.entry(rsvp.pubkey.clone()) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if is_newer_rsvp(&rsvp, entry.get()) {
                    entry.insert(rsvp);
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(rsvp);
            }
        }
    }
    latest.into_values().collect()
}

/// Deduplicate RSVPs by target event coordinate, keeping only the newest RSVP per event.
pub fn dedupe_rsvps_by_coordinate(rsvps: Vec<CalendarRsvp>) -> Vec<CalendarRsvp> {
    let mut latest: HashMap<String, CalendarRsvp> = HashMap::with_capacity(rsvps.len());
    for rsvp in rsvps {
        if rsvp.event_coordinate.is_empty() {
            continue;
        }
        match latest.entry(rsvp.event_coordinate.clone()) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if is_newer_rsvp(&rsvp, entry.get()) {
                    entry.insert(rsvp);
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(rsvp);
            }
        }
    }
    latest.into_values().collect()
}

/// Cache RSVPs for an event (deduplicated to latest per responder pubkey)
pub fn cache_rsvps(event_coordinate: &str, rsvps: Vec<CalendarRsvp>) {
    let deduped = dedupe_rsvps_by_pubkey(rsvps);
    RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(event_coordinate.to_string(), deduped);
}
/// Get RSVPs for an event
pub fn get_rsvps(event_coordinate: &str) -> Vec<CalendarRsvp> {
    RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(event_coordinate)
        .cloned()
        .unwrap_or_default()
}
/// Get RSVP count for an event
pub fn get_rsvp_count(event_coordinate: &str) -> usize {
    RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(event_coordinate)
        .map(|r| {
            r.iter()
                .filter(|rsvp| rsvp.status == crate::utils::nip52::RsvpStatus::Accepted)
                .count()
        })
        .unwrap_or(0)
}
/// Cache user's own RSVP (newest-wins by `(created_at, Reverse(event_id))`)
pub fn cache_my_rsvp(rsvp: CalendarRsvp) {
    let mut cache = MY_RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match cache.entry(rsvp.event_coordinate.clone()) {
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            if is_newer_rsvp(&rsvp, entry.get()) {
                entry.insert(rsvp);
            }
        }
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(rsvp);
        }
    }
}
/// Get user's RSVP for an event
pub fn get_my_rsvp(event_coordinate: &str) -> Option<CalendarRsvp> {
    MY_RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(event_coordinate)
        .cloned()
}

/// Get cached availability template
pub fn get_cached_availability_template(coordinate: &str) -> Option<AvailabilityTemplate> {
    AVAILABILITY_TEMPLATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}
/// Get cached availability block
pub fn get_cached_availability_block(coordinate: &str) -> Option<AvailabilityBlock> {
    AVAILABILITY_BLOCKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}
/// Get all cached availability templates
pub fn get_all_cached_templates() -> Vec<AvailabilityTemplate> {
    AVAILABILITY_TEMPLATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, t)| t.clone())
        .collect()
}
/// Get all cached availability blocks
pub fn get_all_cached_blocks() -> Vec<AvailabilityBlock> {
    AVAILABILITY_BLOCKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, b)| b.clone())
        .collect()
}
/// Get cached calendar
pub fn get_cached_calendar(coordinate: &str) -> Option<crate::utils::nip52::Calendar> {
    CALENDARS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}
/// Get all cached calendars
pub fn get_all_cached_calendars() -> Vec<crate::utils::nip52::Calendar> {
    CALENDARS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, c)| c.clone())
        .collect()
}

/// Clear all calendar caches
pub fn clear_caches() {
    CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    LIVE_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    MY_RSVPS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    AVAILABILITY_TEMPLATES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    AVAILABILITY_BLOCKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CALENDARS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus_core::Runtime::try_current().is_some() {
        EVENTS_BY_DATE.write().clear();
        ALL_EVENT_HASHTAGS.write().clear();
        *CALENDAR_INITIALIZED.write() = false;
    }
}

/// Calendar statistics
pub struct CalendarStats {
    pub total_events: usize,
    pub calendar_events: usize,
    pub live_activities: usize,
    pub upcoming_events: usize,
    pub unique_hashtags: usize,
}
/// Get calendar statistics
pub fn get_calendar_stats() -> CalendarStats {
    let now_secs = crate::platform::timestamp::now_secs();
    let (calendar_events, cal_upcoming) = {
        let cal_cache = CALENDAR_EVENTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (
            cal_cache.len(),
            cal_cache
                .iter()
                .filter(|(_, e)| e.start_timestamp() >= now_secs)
                .count(),
        )
    };
    let (live_activities, live_upcoming) = {
        let live_cache = LIVE_EVENTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (
            live_cache.len(),
            live_cache
                .iter()
                .filter(|(_, e)| e.start_timestamp() >= now_secs)
                .count(),
        )
    };
    let hashtags = ALL_EVENT_HASHTAGS.read();
    CalendarStats {
        total_events: calendar_events + live_activities,
        calendar_events,
        live_activities,
        upcoming_events: cal_upcoming + live_upcoming,
        unique_hashtags: hashtags.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_runtime(f: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, f);
    }

    fn make_date_event(
        keys: &Keys,
        d_tag: &str,
        title: &str,
        date: &str,
        created_at: u64,
    ) -> NostrEvent {
        EventBuilder::new(Kind::Custom(KIND_DATE_CALENDAR_EVENT), "")
            .tags([
                Tag::identifier(d_tag),
                Tag::custom("title", [title]),
                Tag::custom("start", [date]),
            ])
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    fn date_bucket_contains(date: &str, coord: &str) -> bool {
        EVENTS_BY_DATE
            .read()
            .get(date)
            .is_some_and(|coords| coords.iter().any(|c| c == coord))
    }

    /// C2: a newer version on date B is not overwritten or re-bucketed by an
    /// older version on date A (tested on both `cache_event` and `cache_calendar_events`).
    #[test]
    fn c2_older_version_does_not_overwrite_newer_or_move_date_bucket() {
        with_runtime(|| {
            // cache_event path
            let keys1 = Keys::generate();
            let newer1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c2-single",
                "Newer",
                "2099-05-02",
                200,
            ))
            .unwrap();
            let older1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c2-single",
                "Older",
                "2099-05-01",
                100,
            ))
            .unwrap();
            let coord1 = newer1.coordinate.clone();

            cache_event(newer1.clone());
            cache_event(older1);

            let stored1 = get_cached_event(&coord1).unwrap();
            assert_eq!(stored1.title, "Newer");
            assert_eq!(stored1.created_at, 200);
            assert!(date_bucket_contains("2099-05-02", &coord1));
            assert!(!date_bucket_contains("2099-05-01", &coord1));

            // cache_calendar_events path
            let keys2 = Keys::generate();
            let newer2 = make_date_event(&keys2, "c2-batch", "Newer", "2099-06-02", 200);
            let older2 = make_date_event(&keys2, "c2-batch", "Older", "2099-06-01", 100);
            let coord2 = parse_calendar_event(&newer2).unwrap().coordinate;

            cache_calendar_events(&[newer2, older2]);

            let stored2 = get_cached_event(&coord2).unwrap();
            assert_eq!(stored2.title, "Newer");
            assert_eq!(stored2.created_at, 200);
            assert!(date_bucket_contains("2099-06-02", &coord2));
            assert!(!date_bucket_contains("2099-06-01", &coord2));
        });
    }

    /// C3: equal `created_at` does not overwrite the cached version.
    #[test]
    fn c3_equal_created_at_is_not_overwritten() {
        with_runtime(|| {
            let keys1 = Keys::generate();
            let first1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c3-single",
                "First",
                "2099-07-01",
                150,
            ))
            .unwrap();
            let second1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c3-single",
                "Second",
                "2099-07-02",
                150,
            ))
            .unwrap();
            let coord1 = first1.coordinate.clone();

            cache_event(first1);
            cache_event(second1);

            let stored1 = get_cached_event(&coord1).unwrap();
            assert_eq!(stored1.title, "First");
            assert!(date_bucket_contains("2099-07-01", &coord1));
            assert!(!date_bucket_contains("2099-07-02", &coord1));

            let keys2 = Keys::generate();
            let first2 = make_date_event(&keys2, "c3-batch", "First", "2099-08-01", 150);
            let second2 = make_date_event(&keys2, "c3-batch", "Second", "2099-08-02", 150);
            let coord2 = parse_calendar_event(&first2).unwrap().coordinate;

            cache_calendar_events(&[first2, second2]);

            let stored2 = get_cached_event(&coord2).unwrap();
            assert_eq!(stored2.title, "First");
            assert!(date_bucket_contains("2099-08-01", &coord2));
            assert!(!date_bucket_contains("2099-08-02", &coord2));
        });
    }

    /// C4: a newer version moving from date A to date B removes A's bucket entry;
    /// in `cache_calendar_events`, a third even newer version moving back to A in
    /// the same batch is re-indexed in A.
    #[test]
    fn c4_newer_version_moves_date_bucket_and_can_move_back_in_same_batch() {
        with_runtime(|| {
            let keys1 = Keys::generate();
            let old1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c4-single",
                "V1",
                "2099-09-01",
                100,
            ))
            .unwrap();
            let new1 = parse_calendar_event(&make_date_event(
                &keys1,
                "c4-single",
                "V2",
                "2099-09-02",
                200,
            ))
            .unwrap();
            let coord1 = old1.coordinate.clone();

            cache_event(old1);
            cache_event(new1);

            let stored1 = get_cached_event(&coord1).unwrap();
            assert_eq!(stored1.title, "V2");
            assert!(!date_bucket_contains("2099-09-01", &coord1));
            assert!(date_bucket_contains("2099-09-02", &coord1));

            let keys2 = Keys::generate();
            let v1 = make_date_event(&keys2, "c4-batch", "V1", "2099-10-01", 100);
            let v2 = make_date_event(&keys2, "c4-batch", "V2", "2099-10-02", 200);
            let v3 = make_date_event(&keys2, "c4-batch", "V3", "2099-10-01", 300);
            let coord2 = parse_calendar_event(&v1).unwrap().coordinate;

            cache_calendar_events(&[v1, v2, v3]);

            let stored2 = get_cached_event(&coord2).unwrap();
            assert_eq!(stored2.title, "V3");
            assert!(date_bucket_contains("2099-10-01", &coord2));
            assert!(!date_bucket_contains("2099-10-02", &coord2));
        });
    }
}
