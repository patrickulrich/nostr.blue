//! Calendar Store
//!
//! Handles NIP-52 calendar events (`31922`–`31925`), NIP-53 meeting events
//! (`30312`–`30313`), NIP-29 group-scoped events, Marmot MLS encrypted group
//! events, and external `.ics` feeds with O(1) per-key Dioxus 0.7
//! [`GlobalEntityStore`] reactivity.
//!
//! ## Submodules
//! - `filters`: Event filter types, local-timezone windowing, and sorting
//! - `fetch`: Async relay fetches (via `nostr_client::fetch`), NIP-50 search,
//!   batched RSVPs, follows-going, NIP-29, Marmot MLS folding, and `.ics` feeds
//! - `publish`: Event creation, lossless updates, RSVP submission, 2-mode
//!   cancel/delete, calendar collection management, and Marmot E2EE events
#![allow(dead_code)]
#![allow(unused_imports)]

mod fetch;
mod filters;
mod publish;
mod reminders;

pub use fetch::*;
pub use filters::*;
pub use publish::*;
pub use reminders::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::calendar_time;
pub use crate::utils::nip52::{
    AvailabilityBlock, AvailabilityTemplate, AvailableSlot, Calendar, CalendarEvent,
    CalendarEventStatus, CalendarRsvp, EventSource, EventTime, FreeBusy, RsvpStatus, ScheduleEntry,
};
use crate::utils::nip52::{
    parse_availability_block, parse_availability_template, parse_calendar, parse_calendar_event,
    parse_calendar_rsvp, KIND_AVAILABILITY_BLOCK, KIND_AVAILABILITY_TEMPLATE, KIND_CALENDAR,
    KIND_CALENDAR_RSVP, KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use crate::utils::nip53::{
    parse_meeting_room_event, parse_meeting_space, parse_room_presence, LiveActivityEvent,
    RoomPresence, KIND_MEETING_ROOM, KIND_MEETING_SPACE, KIND_ROOM_PRESENCE,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

const EVENT_CACHE_SIZE: usize = 1_024;
const DEFAULT_CALENDAR_DURATION_SECS: u64 = 86_400;
const DEFAULT_LIVE_DURATION_SECS: u64 = 7_200;

/// O(1) reactive calendar events registry (keyed by `kind:pubkey:d` coordinate).
pub static CALENDAR_EVENT_REGISTRY: GlobalEntityStore<String, CalendarEvent> =
    Global::new(|| EntityMap::new(EVENT_CACHE_SIZE));
/// O(1) reactive live activity events registry (meetings/spaces, keyed by coordinate).
pub static LIVE_EVENT_REGISTRY: GlobalEntityStore<String, LiveActivityEvent> =
    Global::new(|| EntityMap::new(512));
/// O(1) reactive per-event RSVPs registry (keyed by event coordinate).
pub static EVENT_RSVPS_REGISTRY: GlobalEntityStore<String, Vec<CalendarRsvp>> =
    Global::new(|| EntityMap::new(EVENT_CACHE_SIZE));
/// O(1) reactive signed-in user's RSVPs registry (keyed by event coordinate).
pub static MY_RSVP_REGISTRY: GlobalEntityStore<String, CalendarRsvp> =
    Global::new(|| EntityMap::new(512));
/// O(1) reactive Kind-31924 calendar collections registry (keyed by coordinate).
pub static CALENDAR_COLLECTION_REGISTRY: GlobalEntityStore<String, Calendar> =
    Global::new(|| EntityMap::new(256));
/// O(1) reactive external `.ics` feed events registry (keyed by `feed_id`).
pub static EXTERNAL_ICS_EVENTS_REGISTRY: GlobalEntityStore<String, Vec<CalendarEvent>> =
    Global::new(|| EntityMap::new(64));
/// Version counter bumped whenever collection-level calendar caches change
/// (used by coarse calendar grid / list memos without tracking every entity key).
pub static CALENDAR_DATA_VERSION: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// O(1) reactive Kind-31926 availability templates registry (keyed by coordinate).
pub static AVAILABILITY_TEMPLATE_REGISTRY: GlobalEntityStore<String, AvailabilityTemplate> =
    Global::new(|| EntityMap::new(128));
/// O(1) reactive Kind-31927 availability blocks registry (keyed by coordinate).
pub static AVAILABILITY_BLOCK_REGISTRY: GlobalEntityStore<String, AvailabilityBlock> =
    Global::new(|| EntityMap::new(256));
/// Events indexed by local `YYYY-MM-DD` date key (including all multi-day spans).
pub static EVENTS_BY_DATE: GlobalSignal<BTreeMap<String, Vec<String>>> =
    GlobalSignal::new(BTreeMap::new);
/// Whether the calendar store has been initialized.
pub static CALENDAR_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Currently loading events (counter: > 0 means loading).
pub static LOADING_EVENTS: GlobalSignal<u32> = GlobalSignal::new(|| 0);
/// All unique hashtags observed across cached events.
pub static ALL_EVENT_HASHTAGS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

fn bump_data_version() {
    if dioxus_core::Runtime::try_current().is_some() {
        let next = CALENDAR_DATA_VERSION.peek().wrapping_add(1);
        *CALENDAR_DATA_VERSION.write() = next;
    }
}

/// Get a calendar event reactively (O(1) per-key subscription).
pub fn get_event_tracked(coordinate: &str) -> Option<CalendarEvent> {
    dioxus_core::Runtime::try_current()?;
    CALENDAR_EVENT_REGISTRY.resolve().get_tracked(coordinate)
}

/// Get a calendar event from cache by coordinate (untracked).
pub fn get_cached_event(coordinate: &str) -> Option<CalendarEvent> {
    dioxus_core::Runtime::try_current()?;
    CALENDAR_EVENT_REGISTRY.resolve().peek_entry(coordinate)
}

/// Get a calendar event from cache by naddr (untracked).
pub fn get_cached_event_by_naddr(naddr: &str) -> Option<CalendarEvent> {
    dioxus_core::Runtime::try_current()?;
    CALENDAR_EVENT_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .find(|event| event.naddr == naddr)
}

/// Get a live activity event reactively (O(1) per-key subscription).
pub fn get_live_event_tracked(coordinate: &str) -> Option<LiveActivityEvent> {
    dioxus_core::Runtime::try_current()?;
    LIVE_EVENT_REGISTRY.resolve().get_tracked(coordinate)
}

/// Get a live activity event by naddr (untracked).
pub fn get_cached_live_event_by_naddr(naddr: &str) -> Option<LiveActivityEvent> {
    dioxus_core::Runtime::try_current()?;
    LIVE_EVENT_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .find(|e| e.naddr() == naddr)
}

fn remove_coord_from_dates(by_date: &mut BTreeMap<String, Vec<String>>, dates: &[String], coord: &str) {
    for d in dates {
        if let Some(vec) = by_date.get_mut(d) {
            vec.retain(|c| c != coord);
            if vec.is_empty() {
                by_date.remove(d);
            }
        }
    }
}

fn add_coord_to_dates(by_date: &mut BTreeMap<String, Vec<String>>, dates: &[String], coord: &str) {
    for d in dates {
        if d.is_empty() {
            continue;
        }
        let entry = by_date.entry(d.clone()).or_default();
        if !entry.iter().any(|c| c == coord) {
            entry.push(coord.to_string());
        }
    }
}

/// Cache a single calendar event (newest `created_at` wins; indexes all
/// multi-day dates in `EVENTS_BY_DATE`).
pub fn cache_event(event: CalendarEvent) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = CALENDAR_EVENT_REGISTRY.resolve();
    let existing = reg.peek_entry(event.coordinate.as_str());
    if existing
        .as_ref()
        .is_some_and(|cur| cur.created_at >= event.created_at)
    {
        return;
    }
    let old_dates = existing
        .as_ref()
        .map(calendar_time::event_local_day_range)
        .unwrap_or_default();
    let new_dates = calendar_time::event_local_day_range(&event);
    let hashtags_to_add = event.hashtags.clone();
    let coord = event.coordinate.clone();

    reg.insert_entry(coord.clone(), event);
    {
        let mut hashtags = ALL_EVENT_HASHTAGS.write();
        for tag in hashtags_to_add {
            hashtags.insert(tag);
        }
    }
    {
        let mut by_date = EVENTS_BY_DATE.write();
        if !old_dates.is_empty() && old_dates != new_dates {
            remove_coord_from_dates(&mut by_date, &old_dates, &coord);
        }
        add_coord_to_dates(&mut by_date, &new_dates, &coord);
    }
    bump_data_version();
}

/// Remove a deleted event coordinate from all in-memory registries and date buckets.
pub fn remove_cached_event(coordinate: &str) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let removed_cal = CALENDAR_EVENT_REGISTRY.resolve().remove_entry(coordinate);
    let removed_live = LIVE_EVENT_REGISTRY.resolve().remove_entry(coordinate);
    if let Some(ev) = removed_cal {
        let dates = calendar_time::event_local_day_range(&ev);
        let mut by_date = EVENTS_BY_DATE.write();
        remove_coord_from_dates(&mut by_date, &dates, coordinate);
    } else {
        // Fallback sweep in case date range changed or bucket had stale entry.
        let mut by_date = EVENTS_BY_DATE.write();
        by_date.retain(|_, coords| {
            coords.retain(|c| c != coordinate);
            !coords.is_empty()
        });
    }
    let _ = removed_live;
    bump_data_version();
}

/// Parse and cache a batch of NIP-52 calendar events.
pub fn cache_calendar_events(events: &[NostrEvent]) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = CALENDAR_EVENT_REGISTRY.resolve();
    let mut hashtags = ALL_EVENT_HASHTAGS.write();
    let mut by_date = EVENTS_BY_DATE.write();
    let mut changed = false;
    for event in events {
        if let Ok(cal_event) = parse_calendar_event(event) {
            let existing = reg.peek_entry(cal_event.coordinate.as_str());
            if existing
                .as_ref()
                .is_some_and(|cur| cur.created_at >= cal_event.created_at)
            {
                continue;
            }
            for tag in &cal_event.hashtags {
                hashtags.insert(tag.clone());
            }
            let new_dates = calendar_time::event_local_day_range(&cal_event);
            if let Some(old_ev) = existing.as_ref() {
                let old_dates = calendar_time::event_local_day_range(old_ev);
                if old_dates != new_dates {
                    remove_coord_from_dates(&mut by_date, &old_dates, &cal_event.coordinate);
                }
            }
            add_coord_to_dates(&mut by_date, &new_dates, &cal_event.coordinate);
            reg.insert_entry(cal_event.coordinate.clone(), cal_event);
            changed = true;
        }
    }
    drop(by_date);
    drop(hashtags);
    if changed {
        bump_data_version();
    }
}

/// Cache live activity events (NIP-53 meeting spaces & rooms).
pub fn cache_live_events(events: &[NostrEvent]) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = LIVE_EVENT_REGISTRY.resolve();
    let mut hashtags = ALL_EVENT_HASHTAGS.write();
    let mut changed = false;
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
            let should_insert = reg.peek_entry(coord.as_str()).is_none_or(|existing| {
                new_created_at
                    > match existing {
                        LiveActivityEvent::Meeting(m) => m.created_at,
                        LiveActivityEvent::Space(s) => s.created_at,
                    }
            });
            if should_insert {
                reg.insert_entry(coord, activity);
                changed = true;
            }
        }
    }
    drop(hashtags);
    if changed {
        bump_data_version();
    }
}

/// Cache a Kind-31924 calendar collection (newest `created_at` wins).
pub fn cache_calendar(calendar: Calendar) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = CALENDAR_COLLECTION_REGISTRY.resolve();
    if reg
        .peek_entry(calendar.coordinate.as_str())
        .is_some_and(|cur| cur.created_at >= calendar.created_at)
    {
        return;
    }
    reg.insert_entry(calendar.coordinate.clone(), calendar);
    bump_data_version();
}

/// Deduplicate events by coordinate, keeping the newest version by `created_at`.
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

/// Get all cached calendar events (untracked snapshot).
pub fn get_all_cached_events() -> Vec<CalendarEvent> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    CALENDAR_EVENT_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Get all cached live activities (untracked snapshot).
pub fn get_all_live_events() -> Vec<LiveActivityEvent> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    LIVE_EVENT_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Get all cached events (calendar + live) combined.
pub fn get_all_events_combined() -> Vec<UnifiedEvent> {
    let mut all = Vec::new();
    for event in get_all_cached_events() {
        all.push(UnifiedEvent::Calendar(event));
    }
    for event in get_all_live_events() {
        all.push(UnifiedEvent::Live(event));
    }
    all
}

/// Get events covering a specific local date (`YYYY-MM-DD`).
pub fn get_events_for_date(date: &str) -> Vec<CalendarEvent> {
    let by_date = EVENTS_BY_DATE.read();
    let reg = CALENDAR_EVENT_REGISTRY.resolve();
    by_date
        .get(date)
        .map(|coords| {
            coords
                .iter()
                .filter_map(|coord| reg.peek_entry(coord.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

/// Get unique events covering a local date range `[start_date, end_date]`.
pub fn get_events_in_range(start_date: &str, end_date: &str) -> Vec<CalendarEvent> {
    let by_date = EVENTS_BY_DATE.read();
    let reg = CALENDAR_EVENT_REGISTRY.resolve();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, coords) in by_date.range(start_date.to_string()..=end_date.to_string()) {
        for coord in coords {
            if seen.insert(coord.clone())
                && let Some(ev) = reg.peek_entry(coord.as_str())
            {
                out.push(ev);
            }
        }
    }
    out
}

/// Unified event type for display (calendar events + live activities).
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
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
    pub fn event_id(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.event_id,
            UnifiedEvent::Live(LiveActivityEvent::Meeting(m)) => &m.event_id,
            UnifiedEvent::Live(LiveActivityEvent::Space(s)) => &s.event_id,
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
    /// Effective end timestamp for filtering and conflict checks.
    pub fn effective_end_timestamp(&self) -> u64 {
        self.end_timestamp().unwrap_or_else(|| match self {
            UnifiedEvent::Calendar(e) if e.is_all_day() => {
                self.start_timestamp() + DEFAULT_CALENDAR_DURATION_SECS
            }
            UnifiedEvent::Calendar(_) => self.start_timestamp() + 3_600,
            UnifiedEvent::Live(_) => self.start_timestamp() + DEFAULT_LIVE_DURATION_SECS,
        })
    }
    pub fn start_tzid(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.start_tzid.as_deref(),
            UnifiedEvent::Live(_) => None,
        }
    }
    pub fn end_tzid(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.end_tzid.as_deref(),
            UnifiedEvent::Live(_) => None,
        }
    }
    pub fn is_cancelled(&self) -> bool {
        match self {
            UnifiedEvent::Calendar(e) => e.is_cancelled(),
            UnifiedEvent::Live(_) => false,
        }
    }
    pub fn venue_name(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.venue_name.as_deref(),
            UnifiedEvent::Live(_) => None,
        }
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
    /// Whether this event is online/virtual (properly includes NIP-53 meetings
    /// and calendar events with online URLs or linked live rooms).
    pub fn is_online(&self) -> bool {
        match self {
            UnifiedEvent::Live(_) => true,
            UnifiedEvent::Calendar(e) => {
                e.live_ref.is_some()
                    || e.locations
                        .iter()
                        .any(|l| crate::utils::nip52::is_online_location(l))
            }
        }
    }
    /// Whether this event has a physical venue or geohash.
    pub fn is_in_person(&self) -> bool {
        match self {
            UnifiedEvent::Live(_) => false,
            UnifiedEvent::Calendar(e) => {
                e.geohash.is_some()
                    || e.place_ref.is_some()
                    || e.venue_name.is_some()
                    || e.locations
                        .iter()
                        .any(|l| !l.trim().is_empty() && !crate::utils::nip52::is_online_location(l))
            }
        }
    }
    pub fn is_live(&self) -> bool {
        match self {
            UnifiedEvent::Calendar(_) => false,
            UnifiedEvent::Live(e) => e.is_live(),
        }
    }
    /// Get the live activity status (for NIP-53 events).
    pub fn live_status(&self) -> Option<crate::utils::nip53::LiveStatus> {
        match self {
            UnifiedEvent::Calendar(_) => None,
            UnifiedEvent::Live(e) => Some(e.status()),
        }
    }
    /// Get the first location (if any).
    pub fn location(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.locations.first().map(|s| s.as_str()),
            UnifiedEvent::Live(e) => e.location(),
        }
    }
    /// Get geohash (if any).
    pub fn geohash(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.geohash.as_deref(),
            UnifiedEvent::Live(e) => e.geohash(),
        }
    }
    /// Check if this is a calendar event (NIP-52) vs live activity (NIP-53).
    pub fn is_calendar_event(&self) -> bool {
        matches!(self, UnifiedEvent::Calendar(_))
    }
    /// Deprecated legacy predicate kept for compatibility until Phase 4 removes
    /// the dead checkbox.
    pub fn is_livestream(&self) -> bool {
        false
    }
    /// Get URL to join this event (for meetings or online calendar events).
    pub fn join_url(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e
                .locations
                .iter()
                .find(|l| l.starts_with("http://") || l.starts_with("https://"))
                .map(|s| s.as_str()),
            UnifiedEvent::Live(e) => e.join_url(),
        }
    }
    /// Get event summary/description.
    pub fn summary(&self) -> Option<&str> {
        match self {
            UnifiedEvent::Calendar(e) => e.summary.as_deref(),
            UnifiedEvent::Live(e) => e.summary(),
        }
    }
    /// Get event content (full description).
    pub fn content(&self) -> &str {
        match self {
            UnifiedEvent::Calendar(e) => &e.content,
            UnifiedEvent::Live(LiveActivityEvent::Meeting(e)) => &e.content,
            UnifiedEvent::Live(LiveActivityEvent::Space(_)) => "",
        }
    }
    /// Source descriptor (Public, Calendar, NIP-29 Group, Marmot Group, External ICS).
    pub fn source(&self) -> EventSource {
        match self {
            UnifiedEvent::Calendar(e) => e.source.clone(),
            UnifiedEvent::Live(_) => EventSource::Public,
        }
    }
    /// All local `YYYY-MM-DD` day keys covered by this event.
    pub fn local_day_keys(&self) -> Vec<String> {
        match self {
            UnifiedEvent::Calendar(e) => calendar_time::event_local_day_range(e),
            UnifiedEvent::Live(_) => {
                let d = crate::utils::date_helpers::get_event_date(self);
                if d.is_empty() {
                    Vec::new()
                } else {
                    vec![d]
                }
            }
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

/// Cache RSVPs for an event (merges with existing, newest per responder wins, O(1) reactive).
pub fn cache_rsvps(event_coordinate: &str, rsvps: Vec<CalendarRsvp>) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = EVENT_RSVPS_REGISTRY.resolve();
    let mut combined = reg.peek_entry(event_coordinate).unwrap_or_default();
    combined.extend(rsvps);
    let mut deduped = dedupe_rsvps_by_pubkey(combined);
    deduped.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.pubkey.cmp(&b.pubkey))
    });
    reg.insert_entry(event_coordinate.to_string(), deduped);
}

/// Upsert a single RSVP into `EVENT_RSVPS_REGISTRY` (e.g., optimistic update on submit).
pub fn upsert_event_rsvp(rsvp: CalendarRsvp) {
    let coord = rsvp.event_coordinate.clone();
    if !coord.is_empty() {
        cache_rsvps(&coord, vec![rsvp]);
    }
}

/// Reactive O(1) read of RSVPs for an event coordinate.
pub fn get_rsvps_tracked(event_coordinate: &str) -> Vec<CalendarRsvp> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    EVENT_RSVPS_REGISTRY
        .resolve()
        .get_tracked(event_coordinate)
        .unwrap_or_default()
}

/// Untracked read of RSVPs for an event coordinate.
pub fn get_rsvps(event_coordinate: &str) -> Vec<CalendarRsvp> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    EVENT_RSVPS_REGISTRY
        .resolve()
        .peek_entry(event_coordinate)
        .unwrap_or_default()
}

/// Reactive O(1) Accepted RSVP count for an event coordinate.
pub fn get_rsvp_count_tracked(event_coordinate: &str) -> usize {
    get_rsvps_tracked(event_coordinate)
        .iter()
        .filter(|r| r.status == RsvpStatus::Accepted)
        .count()
}

/// Untracked Accepted RSVP count for an event coordinate.
pub fn get_rsvp_count(event_coordinate: &str) -> usize {
    get_rsvps(event_coordinate)
        .iter()
        .filter(|r| r.status == RsvpStatus::Accepted)
        .count()
}

/// Cache signed-in user's own RSVP (newest-wins, O(1) reactive).
pub fn cache_my_rsvp(rsvp: CalendarRsvp) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = MY_RSVP_REGISTRY.resolve();
    if let Some(existing) = reg.peek_entry(rsvp.event_coordinate.as_str())
        && !is_newer_rsvp(&rsvp, &existing)
    {
        return;
    }
    reg.insert_entry(rsvp.event_coordinate.clone(), rsvp);
}

/// Reactive O(1) read of the signed-in user's RSVP for an event coordinate.
pub fn get_my_rsvp_tracked(event_coordinate: &str) -> Option<CalendarRsvp> {
    dioxus_core::Runtime::try_current()?;
    MY_RSVP_REGISTRY.resolve().get_tracked(event_coordinate)
}

/// Untracked read of the signed-in user's RSVP for an event coordinate.
pub fn get_my_rsvp(event_coordinate: &str) -> Option<CalendarRsvp> {
    dioxus_core::Runtime::try_current()?;
    MY_RSVP_REGISTRY.resolve().peek_entry(event_coordinate)
}

/// Untracked snapshot of all of the signed-in user's RSVPs.
pub fn get_all_my_rsvps() -> Vec<CalendarRsvp> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    MY_RSVP_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Reactive O(1) lookup of a Kind-31924 calendar collection.
pub fn get_calendar_tracked(coordinate: &str) -> Option<Calendar> {
    dioxus_core::Runtime::try_current()?;
    CALENDAR_COLLECTION_REGISTRY
        .resolve()
        .get_tracked(coordinate)
}

/// Get cached Kind-31924 calendar collection (untracked).
pub fn get_cached_calendar(coordinate: &str) -> Option<Calendar> {
    dioxus_core::Runtime::try_current()?;
    CALENDAR_COLLECTION_REGISTRY.resolve().peek_entry(coordinate)
}

/// Get all cached Kind-31924 calendar collections.
pub fn get_all_cached_calendars() -> Vec<Calendar> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    CALENDAR_COLLECTION_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Reactive O(1) lookup of cached external `.ics` feed events by `feed_id`.
pub fn get_external_ics_events_tracked(feed_id: &str) -> Vec<CalendarEvent> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    EXTERNAL_ICS_EVENTS_REGISTRY
        .resolve()
        .get_tracked(feed_id)
        .unwrap_or_default()
}

/// Store expanded events for an external `.ics` feed.
pub fn cache_external_ics_events(feed_id: &str, events: Vec<CalendarEvent>) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    EXTERNAL_ICS_EVENTS_REGISTRY
        .resolve()
        .insert_entry(feed_id.to_string(), events);
    bump_data_version();
}

/// Insert or update a Kind-31926 availability template in the O(1) registry.
pub fn cache_availability_template(template: AvailabilityTemplate) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    AVAILABILITY_TEMPLATE_REGISTRY
        .resolve()
        .insert_entry(template.coordinate.clone(), template);
    bump_data_version();
}

/// Insert or update a Kind-31927 availability block in the O(1) registry.
pub fn cache_availability_block(block: AvailabilityBlock) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    AVAILABILITY_BLOCK_REGISTRY
        .resolve()
        .insert_entry(block.coordinate.clone(), block);
    bump_data_version();
}

/// Remove an availability template from the local O(1) registry.
pub fn remove_availability_template(coordinate: &str) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    AVAILABILITY_TEMPLATE_REGISTRY
        .resolve()
        .remove_entry(coordinate);
    bump_data_version();
}

/// Remove an availability block from the local O(1) registry.
pub fn remove_availability_block(coordinate: &str) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    AVAILABILITY_BLOCK_REGISTRY
        .resolve()
        .remove_entry(coordinate);
    bump_data_version();
}

/// Get cached availability template (untracked).
pub fn get_cached_availability_template(coordinate: &str) -> Option<AvailabilityTemplate> {
    dioxus_core::Runtime::try_current()?;
    AVAILABILITY_TEMPLATE_REGISTRY
        .resolve()
        .peek_entry(coordinate)
}

/// Get cached availability block (untracked).
pub fn get_cached_availability_block(coordinate: &str) -> Option<AvailabilityBlock> {
    dioxus_core::Runtime::try_current()?;
    AVAILABILITY_BLOCK_REGISTRY
        .resolve()
        .peek_entry(coordinate)
}

/// Get all cached availability templates.
pub fn get_all_cached_templates() -> Vec<AvailabilityTemplate> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    AVAILABILITY_TEMPLATE_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Get all cached availability blocks.
pub fn get_all_cached_blocks() -> Vec<AvailabilityBlock> {
    if dioxus_core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    AVAILABILITY_BLOCK_REGISTRY
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect()
}

/// Summary of friends/follows going to an upcoming event coordinate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowsGoingEntry {
    pub event_coordinate: String,
    pub going_pubkeys: Vec<String>,
    pub maybe_pubkeys: Vec<String>,
}

/// Pure fold over follow-authored kind-31925 RSVPs returning coordinates with at
/// least one followed attendee (`Accepted` or `Tentative`), ordered by most
/// follows going then soonest known start time.
pub fn compute_follows_going(
    rsvps: &[CalendarRsvp],
    follows: &HashSet<String>,
    known_starts: &HashMap<String, u64>,
    now_secs: u64,
) -> Vec<FollowsGoingEntry> {
    // Deduplicate newest RSVP per (event_coordinate, responder_pubkey).
    let mut per_coord: HashMap<String, HashMap<String, CalendarRsvp>> = HashMap::new();
    for rsvp in rsvps {
        if rsvp.event_coordinate.is_empty() || !follows.contains(&rsvp.pubkey) {
            continue;
        }
        let map = per_coord.entry(rsvp.event_coordinate.clone()).or_default();
        match map.entry(rsvp.pubkey.clone()) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if is_newer_rsvp(rsvp, entry.get()) {
                    entry.insert(rsvp.clone());
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(rsvp.clone());
            }
        }
    }

    let mut out = Vec::new();
    for (coord, by_pk) in per_coord {
        // Drop events we already know ended in the past.
        if let Some(&start_ts) = known_starts.get(&coord)
            && start_ts > 0
            && start_ts + DEFAULT_CALENDAR_DURATION_SECS < now_secs
        {
            continue;
        }
        let mut going = Vec::new();
        let mut maybe = Vec::new();
        for rsvp in by_pk.into_values() {
            match rsvp.status {
                RsvpStatus::Accepted => going.push(rsvp.pubkey),
                RsvpStatus::Tentative => maybe.push(rsvp.pubkey),
                RsvpStatus::Declined => {}
            }
        }
        going.sort();
        maybe.sort();
        if !going.is_empty() || !maybe.is_empty() {
            out.push(FollowsGoingEntry {
                event_coordinate: coord,
                going_pubkeys: going,
                maybe_pubkeys: maybe,
            });
        }
    }

    out.sort_by(|a, b| {
        let a_start = known_starts.get(&a.event_coordinate).copied().unwrap_or(u64::MAX);
        let b_start = known_starts.get(&b.event_coordinate).copied().unwrap_or(u64::MAX);
        b.going_pubkeys
            .len()
            .cmp(&a.going_pubkeys.len())
            .then_with(|| a_start.cmp(&b_start))
            .then_with(|| a.event_coordinate.cmp(&b.event_coordinate))
    });
    out
}

/// Detect schedule conflicts between `target` and the user's committed events
/// (`Accepted` RSVPs + authored events).
///
/// Pure, deterministic, skips self (by coordinate), skips cancelled events, and
/// skips all-day events unless both are timed and overlap `[start, end)`.
pub fn find_schedule_conflicts(
    target: &UnifiedEvent,
    committed_events: &[UnifiedEvent],
) -> Vec<UnifiedEvent> {
    if target.is_cancelled() || target.is_all_day() {
        return Vec::new();
    }
    let t_start = target.start_timestamp();
    let t_end = target.effective_end_timestamp();
    if t_start == 0 || t_end <= t_start {
        return Vec::new();
    }
    let mut conflicts: Vec<UnifiedEvent> = committed_events
        .iter()
        .filter(|other| {
            if other.coordinate() == target.coordinate()
                || other.is_cancelled()
                || other.is_all_day()
            {
                return false;
            }
            let o_start = other.start_timestamp();
            let o_end = other.effective_end_timestamp();
            o_start > 0 && o_end > o_start && t_start < o_end && o_start < t_end
        })
        .cloned()
        .collect();
    conflicts.sort_by_key(|e| e.start_timestamp());
    conflicts
}

/// A positioned multi-day spanning bar within a single 7-day month week row.
#[derive(Clone, Debug, PartialEq)]
pub struct MonthGridBar {
    pub event: UnifiedEvent,
    /// 0-based start column (`0..=6`) within the week row.
    pub start_col: usize,
    /// Number of columns spanned (`1..=7 - start_col`).
    pub span: usize,
    /// 0-based vertical lane index packed greedily without collisions.
    pub lane: usize,
    /// True when the event began before this week's first column.
    pub continues_before: bool,
    /// True when the event continues after this week's last column.
    pub continues_after: bool,
}

/// Pack multi-day and single-day events into greedy non-overlapping horizontal
/// spanning bars for a 7-day week row (`week_dates.len() == 7`).
pub fn compute_month_grid_bars(
    week_dates: &[String],
    events: &[UnifiedEvent],
) -> Vec<MonthGridBar> {
    if week_dates.len() != 7 {
        return Vec::new();
    }
    let week_start = week_dates[0].as_str();
    let week_end = week_dates[6].as_str();

    let mut raw: Vec<(UnifiedEvent, usize, usize, bool, bool)> = Vec::new();
    for ev in events {
        let days = ev.local_day_keys();
        let (Some(first_day), Some(last_day)) = (days.first(), days.last()) else {
            continue;
        };
        if last_day.as_str() < week_start || first_day.as_str() > week_end {
            continue;
        }
        let continues_before = first_day.as_str() < week_start;
        let continues_after = last_day.as_str() > week_end;
        let start_col = if continues_before {
            0
        } else {
            week_dates
                .iter()
                .position(|d| d == first_day)
                .unwrap_or(0)
        };
        let end_col = if continues_after {
            6
        } else {
            week_dates
                .iter()
                .position(|d| d == last_day)
                .unwrap_or(start_col)
        };
        let span = end_col.saturating_sub(start_col) + 1;
        raw.push((ev.clone(), start_col, span, continues_before, continues_after));
    }

    // Sort longer spans first (Google/Apple Calendar aesthetic), then start column, then start time.
    raw.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.start_timestamp().cmp(&b.0.start_timestamp()))
            .then_with(|| a.0.coordinate().cmp(b.0.coordinate()))
    });

    // Greedy lane allocation: `lanes[lane][col]` tracks occupancy.
    let mut lanes: Vec<[bool; 7]> = Vec::new();
    let mut bars = Vec::with_capacity(raw.len());
    for (event, start_col, span, continues_before, continues_after) in raw {
        let end_col = (start_col + span).min(7);
        let lane_idx = lanes
            .iter()
            .position(|occ| (start_col..end_col).all(|c| !occ[c]))
            .unwrap_or_else(|| {
                lanes.push([false; 7]);
                lanes.len() - 1
            });
        for slot in lanes[lane_idx].iter_mut().take(end_col).skip(start_col) {
            *slot = true;
        }
        bars.push(MonthGridBar {
            event,
            start_col,
            span,
            lane: lane_idx,
            continues_before,
            continues_after,
        });
    }
    bars
}

/// Clear all calendar caches (called on logout via `stores::account_reset`).
pub fn clear_caches() {
    clear_ics_fetch_timestamps();
    reminders::clear_fired_reminders();
    if dioxus_core::Runtime::try_current().is_some() {
        CALENDAR_EVENT_REGISTRY.resolve().clear_entries();
        LIVE_EVENT_REGISTRY.resolve().clear_entries();
        EVENT_RSVPS_REGISTRY.resolve().clear_entries();
        MY_RSVP_REGISTRY.resolve().clear_entries();
        CALENDAR_COLLECTION_REGISTRY.resolve().clear_entries();
        EXTERNAL_ICS_EVENTS_REGISTRY.resolve().clear_entries();
        AVAILABILITY_TEMPLATE_REGISTRY.resolve().clear_entries();
        AVAILABILITY_BLOCK_REGISTRY.resolve().clear_entries();
        EVENTS_BY_DATE.write().clear();
        ALL_EVENT_HASHTAGS.write().clear();
        *CALENDAR_INITIALIZED.write() = false;
        *CALENDAR_DATA_VERSION.write() = 0;
    }
}

/// Calendar statistics.
pub struct CalendarStats {
    pub total_events: usize,
    pub calendar_events: usize,
    pub live_activities: usize,
    pub upcoming_events: usize,
    pub unique_hashtags: usize,
}

/// Get calendar statistics.
pub fn get_calendar_stats() -> CalendarStats {
    let now_secs = crate::platform::timestamp::now_secs();
    let cal_events = get_all_cached_events();
    let calendar_events = cal_events.len();
    let cal_upcoming = cal_events
        .iter()
        .filter(|e| !e.is_cancelled() && e.start_timestamp() >= now_secs)
        .count();
    let live_events = get_all_live_events();
    let live_activities = live_events.len();
    let live_upcoming = live_events
        .iter()
        .filter(|e| e.start_timestamp() >= now_secs)
        .count();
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

    fn make_multiday_date_event(
        keys: &Keys,
        d_tag: &str,
        title: &str,
        start: &str,
        exclusive_end: &str,
        created_at: u64,
    ) -> NostrEvent {
        EventBuilder::new(Kind::Custom(KIND_DATE_CALENDAR_EVENT), "")
            .tags([
                Tag::identifier(d_tag),
                Tag::custom("title", [title]),
                Tag::custom("start", [start]),
                Tag::custom("end", [exclusive_end]),
            ])
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    fn make_time_event(
        keys: &Keys,
        d_tag: &str,
        title: &str,
        start: u64,
        end: u64,
    ) -> UnifiedEvent {
        let ev = EventBuilder::new(Kind::Custom(KIND_TIME_CALENDAR_EVENT), "")
            .tags([
                Tag::identifier(d_tag),
                Tag::custom("title", [title]),
                Tag::custom("start", [start.to_string()]),
                Tag::custom("end", [end.to_string()]),
            ])
            .finalize(keys)
            .unwrap();
        UnifiedEvent::Calendar(parse_calendar_event(&ev).unwrap())
    }

    fn date_bucket_contains(date: &str, coord: &str) -> bool {
        EVENTS_BY_DATE
            .read()
            .get(date)
            .is_some_and(|coords| coords.iter().any(|c| c == coord))
    }

    #[test]
    fn c2_older_version_does_not_overwrite_newer_or_move_date_bucket() {
        with_runtime(|| {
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
        });
    }

    #[test]
    fn c4_newer_version_moves_date_bucket_and_indexes_multiday() {
        with_runtime(|| {
            let keys1 = Keys::generate();
            let old1 = parse_calendar_event(&make_multiday_date_event(
                &keys1,
                "c4-multi",
                "Conf V1",
                "2099-09-01",
                "2099-09-04", // inclusive Sep 1, 2, 3
                100,
            ))
            .unwrap();
            let coord1 = old1.coordinate.clone();
            cache_event(old1);
            assert!(date_bucket_contains("2099-09-01", &coord1));
            assert!(date_bucket_contains("2099-09-02", &coord1));
            assert!(date_bucket_contains("2099-09-03", &coord1));
            assert!(!date_bucket_contains("2099-09-04", &coord1));

            remove_cached_event(&coord1);
            assert!(!date_bucket_contains("2099-09-01", &coord1));
            assert!(!date_bucket_contains("2099-09-02", &coord1));
            assert!(get_cached_event(&coord1).is_none());
        });
    }

    #[test]
    fn finds_schedule_conflicts_and_skips_self_or_cancelled() {
        let keys = Keys::generate();
        let a = make_time_event(&keys, "a", "Call A", 1_800_000_000, 1_800_003_600);
        let b = make_time_event(&keys, "b", "Call B", 1_800_001_800, 1_800_005_400);
        let c = make_time_event(&keys, "c", "Call C", 1_800_003_600, 1_800_007_200); // adjacent, no overlap
        let conflicts = find_schedule_conflicts(&a, &[a.clone(), b.clone(), c]);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].coordinate(), b.coordinate());
    }

    #[test]
    fn month_grid_bars_pack_lanes_without_overlap() {
        let keys = Keys::generate();
        let week: Vec<String> = (14..=20).map(|d| format!("2026-12-{d:02}")).collect();
        let e1 = UnifiedEvent::Calendar(
            parse_calendar_event(&make_multiday_date_event(
                &keys,
                "e1",
                "Summit",
                "2026-12-14",
                "2026-12-17", // Mon..Wed (span 3)
                100,
            ))
            .unwrap(),
        );
        let e2 = UnifiedEvent::Calendar(
            parse_calendar_event(&make_multiday_date_event(
                &keys,
                "e2",
                "Hackathon",
                "2026-12-15",
                "2026-12-18", // Tue..Thu (overlaps e1 => lane 1)
                100,
            ))
            .unwrap(),
        );
        let e3 = UnifiedEvent::Calendar(
            parse_calendar_event(&make_date_event(
                &keys,
                "e3",
                "Dinner",
                "2026-12-18", // Fri => fits back in lane 0
                100,
            ))
            .unwrap(),
        );
        let bars = compute_month_grid_bars(&week, &[e1, e2, e3]);
        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0].span, 3);
        assert_eq!(bars[0].lane, 0);
        assert_eq!(bars[1].lane, 1);
        assert_eq!(bars[2].lane, 0);
    }

    #[test]
    fn computes_follows_going_ranked_by_count_then_soonest() {
        let follows = HashSet::from(["alice".to_string(), "bob".to_string()]);
        let mk_rsvp = |pk: &str, coord: &str, status: RsvpStatus, ts: u64| CalendarRsvp {
            d_tag: format!("r-{coord}"),
            event_id: format!("id-{pk}-{ts}"),
            pubkey: pk.to_string(),
            coordinate: format!("31925:{pk}:r-{coord}"),
            created_at: ts,
            status,
            free_busy: FreeBusy::from_rsvp_status(status),
            event_coordinate: coord.to_string(),
            relay_hint: None,
            event_id_ref: None,
            event_author: None,
            note: String::new(),
        };
        let rsvps = vec![
            mk_rsvp("alice", "31923:h:e1", RsvpStatus::Accepted, 10),
            mk_rsvp("bob", "31923:h:e1", RsvpStatus::Accepted, 11),
            mk_rsvp("alice", "31923:h:e2", RsvpStatus::Accepted, 12),
            // Stranger is ignored
            mk_rsvp("charlie", "31923:h:e2", RsvpStatus::Accepted, 13),
        ];
        let starts = HashMap::from([
            ("31923:h:e1".to_string(), 2_000_000_000u64),
            ("31923:h:e2".to_string(), 1_900_000_000u64),
        ]);
        let entries = compute_follows_going(&rsvps, &follows, &starts, 1_800_000_000);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].event_coordinate, "31923:h:e1");
        assert_eq!(entries[0].going_pubkeys.len(), 2);
        assert_eq!(entries[1].event_coordinate, "31923:h:e2");
        assert_eq!(entries[1].going_pubkeys.len(), 1);
    }

    #[test]
    fn fetch_events_paginated_updates_loading_counter_without_double_borrow() {
        with_runtime(|| {
            assert_eq!(*LOADING_EVENTS.peek(), 0);
            let res = futures::executor::block_on(fetch_events_paginated_with_source(
                10,
                None,
                &EventRelaySource::MyRelaysOnly,
            ));
            // Without an initialized Nostr client, the fetch returns Err cleanly,
            // and the loading counter must increment/decrement without panicking.
            assert!(res.is_err());
            assert_eq!(*LOADING_EVENTS.peek(), 0);

            let res_cal = futures::executor::block_on(fetch_calendar_events(10));
            assert!(res_cal.is_err());
            assert_eq!(*LOADING_EVENTS.peek(), 0);
        });
    }

    #[test]
    fn loading_events_guard_counts_nested_entries_and_decrements_on_drop() {
        with_runtime(|| {
            assert_eq!(*LOADING_EVENTS.peek(), 0);
            {
                let _g1 = fetch::LoadingEventsGuard::enter();
                assert_eq!(*LOADING_EVENTS.peek(), 1);
                {
                    let _g2 = fetch::LoadingEventsGuard::enter();
                    assert_eq!(*LOADING_EVENTS.peek(), 2);
                }
                assert_eq!(*LOADING_EVENTS.peek(), 1);
            }
            assert_eq!(*LOADING_EVENTS.peek(), 0);
        });
    }
}
