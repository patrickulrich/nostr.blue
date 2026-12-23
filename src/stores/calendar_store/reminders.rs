//! Calendar Event OS Reminder Planner & Deduplicated Dispatcher.
//!
//! Pure `plan_due_reminders` selects upcoming non-cancelled timed events within
//! the user's configured lead time (`CalendarSettings.reminder_lead_minutes`),
//! deduplicates by `(event_id, start_timestamp)` persisted in `platform::storage`,
//! and redacts private Marmot MLS event titles before dispatching via
//! `platform::os_notify::send(NotifyKind::Calendar, ...)`.

use super::{EventSource, UnifiedEvent};
use crate::platform::os_notify::NotifyKind;
use crate::platform::storage;
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use dioxus::signals::ReadableExt;
use std::collections::HashSet;

const FIRED_REMINDERS_KEY: &str = "calendar_reminders_fired_v1";
const MAX_STORED_REMINDER_KEYS: usize = 500;

/// A due reminder ready to be sent to the OS notification system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueReminder {
    pub dedup_key: String,
    pub title: String,
    pub body: String,
    pub target_path: String,
}

/// Pure reminder planner (easily unit-tested without clocks or OS APIs).
///
/// Selects non-cancelled, non-all-day events whose `start_timestamp` lies in
/// `(now_secs, now_secs + lead_minutes * 60]` and whose `(event_id, start_ts)`
/// key is not already present in `already_fired`.
pub fn plan_due_reminders(
    events: &[UnifiedEvent],
    lead_minutes: u32,
    now_secs: u64,
    already_fired: &HashSet<String>,
) -> Vec<DueReminder> {
    if lead_minutes == 0 {
        return Vec::new();
    }
    let window_secs = u64::from(lead_minutes).saturating_mul(60);
    let horizon = now_secs.saturating_add(window_secs);
    let mut due = Vec::new();
    let mut seen_this_pass = HashSet::new();

    for ev in events {
        if ev.is_cancelled() || ev.is_all_day() {
            continue;
        }
        let start_ts = ev.start_timestamp();
        if start_ts <= now_secs || start_ts > horizon {
            continue;
        }
        let id_part = if !ev.event_id().is_empty() {
            ev.event_id()
        } else {
            ev.coordinate()
        };
        let dedup_key = format!("{id_part}:{start_ts}");
        if already_fired.contains(&dedup_key) || !seen_this_pass.insert(dedup_key.clone()) {
            continue;
        }
        let mins_left = start_ts.saturating_sub(now_secs).div_ceil(60).max(1);
        let is_marmot = matches!(ev.source(), EventSource::MarmotGroup { .. });
        let (title, body, target_path) = if is_marmot {
            (
                "Private group event soon".to_string(),
                format!("Starts in {mins_left} min"),
                "/dms".to_string(),
            )
        } else {
            let clean_title = if ev.title().trim().is_empty() {
                "Upcoming event"
            } else {
                ev.title().trim()
            };
            let loc_suffix = ev
                .venue_name()
                .or_else(|| ev.location())
                .filter(|s| !s.trim().is_empty())
                .map(|l| format!(" · {}", l.trim()))
                .unwrap_or_default();
            let path = if !ev.naddr().is_empty() {
                format!("/calendar/{}", ev.naddr())
            } else {
                "/calendar".to_string()
            };
            (
                format!("Starts in {mins_left} min"),
                format!("{clean_title}{loc_suffix}"),
                path,
            )
        };
        due.push(DueReminder {
            dedup_key,
            title,
            body,
            target_path,
        });
    }
    due
}

/// Clear persisted fired reminder keys (called on account reset).
pub fn clear_fired_reminders() {
    let _ = storage::delete(FIRED_REMINDERS_KEY);
}

/// Inspect `events` against `CalendarSettings.reminder_lead_minutes`, fire OS
/// notifications for newly due items, and persist their dedup keys.
pub fn check_and_fire_due_reminders(events: &[UnifiedEvent]) -> usize {
    let Some(lead_minutes) = SETTINGS.resolve().calendar().peek().reminder_lead_minutes else {
        return 0;
    };
    if lead_minutes == 0 || events.is_empty() {
        return 0;
    }
    let mut stored_keys: Vec<String> =
        storage::get::<Vec<String>>(FIRED_REMINDERS_KEY).unwrap_or_default();
    let fired_set: HashSet<String> = stored_keys.iter().cloned().collect();
    let now_secs = crate::platform::timestamp::now_secs();
    let due = plan_due_reminders(events, lead_minutes, now_secs, &fired_set);
    if due.is_empty() {
        return 0;
    }
    let count = due.len();
    for item in due {
        crate::stores::ui::notifications::dispatch_category_os_alert(
            nostrblue_protocol::notification_policy::AlertCategory::Calendar,
            NotifyKind::Calendar,
            &item.dedup_key,
            None,
            Some(&item.dedup_key),
            now_secs,
            None,
            &item.title,
            &item.body,
            Some(&item.target_path),
            true,
            true,
            false,
        );
        stored_keys.push(item.dedup_key);
    }
    if stored_keys.len() > MAX_STORED_REMINDER_KEYS {
        let excess = stored_keys.len() - MAX_STORED_REMINDER_KEYS;
        stored_keys.drain(0..excess);
    }
    let _ = storage::set(FIRED_REMINDERS_KEY, &stored_keys);
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip52::{CalendarEvent, CalendarEventStatus, CalendarEventType, EventTime};

    fn mk_timed_event(id: &str, title: &str, start_ts: u64, cancelled: bool, marmot: bool) -> UnifiedEvent {
        UnifiedEvent::Calendar(CalendarEvent {
            d_tag: id.to_string(),
            event_id: id.to_string(),
            pubkey: "aa".repeat(32),
            naddr: if marmot { String::new() } else { format!("naddr1{id}") },
            coordinate: format!("31923:{}:{id}", "aa".repeat(32)),
            kind: 31923,
            event_type: CalendarEventType::TimeBased,
            created_at: 1,
            title: title.to_string(),
            start: EventTime::Timestamp(start_ts),
            end: Some(EventTime::Timestamp(start_ts + 3600)),
            start_tzid: None,
            end_tzid: None,
            summary: None,
            content: String::new(),
            image: None,
            locations: vec!["Coffee Shop".to_string()],
            geohash: None,
            participants: Vec::new(),
            hashtags: Vec::new(),
            references: Vec::new(),
            calendar_refs: Vec::new(),
            color: None,
            source: if marmot {
                EventSource::MarmotGroup {
                    mls_group_id: "g1".to_string(),
                    group_name: "Secret Team".to_string(),
                }
            } else {
                EventSource::Public
            },
            status: if cancelled {
                CalendarEventStatus::Cancelled
            } else {
                CalendarEventStatus::Active
            },
            venue_name: None,
            external_url: None,
            map_uri: None,
            location_clarification: None,
            rsvp_limit: None,
            group_ref: None,
            place_ref: None,
            live_ref: None,
            zap_goal_ref: None,
        })
    }

    #[test]
    fn reminder_planner_dedups_suppresses_cancelled_and_redacts_marmot() {
        let now = 1_750_000_000;
        let events = vec![
            mk_timed_event("ev1", "Rust Meetup", now + 600, false, false),
            mk_timed_event("ev2", "Cancelled Call", now + 300, true, false),
            mk_timed_event("ev3", "Top Secret Party", now + 480, false, true),
            mk_timed_event("ev4", "Tomorrow", now + 86_400, false, false),
            mk_timed_event("ev5", "Already Fired", now + 400, false, false),
        ];
        let mut fired = HashSet::new();
        fired.insert(format!("ev5:{}", now + 400));

        let due = plan_due_reminders(&events, 15, now, &fired);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].title, "Starts in 10 min");
        assert!(due[0].body.contains("Rust Meetup"));
        assert_eq!(due[0].target_path, "/calendar/naddr1ev1");

        // Marmot MLS event must NEVER leak its plaintext title onto OS notifications.
        assert_eq!(due[1].title, "Private group event soon");
        assert!(!due[1].body.contains("Top Secret"));
        assert_eq!(due[1].target_path, "/dms");
    }
}
