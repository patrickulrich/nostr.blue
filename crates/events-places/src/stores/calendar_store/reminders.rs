//! Calendar Event OS Reminder Planner & Deduplicated Dispatcher.
//!
//! Pure `plan_due_reminders` selects upcoming non-cancelled timed events within
//! the user's configured lead time (`CalendarSettings.reminder_lead_minutes`),
//! deduplicates by `(event_id, start_timestamp)` persisted in `platform::storage`,
//! and redacts private Marmot MLS event titles before dispatching via
//! `platform::os_notify::send(NotifyKind::Calendar, ...)`.

use super::{EventSource, UnifiedEvent};
use crate::platform::storage;
use crate::stores::auth_store;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::nostr_client;
use crate::stores::relay;
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use dioxus::signals::ReadableExt;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const FIRED_REMINDERS_KEY: &str = "calendar_reminders_fired_v1";
const HAS_ANY_CALENDAR_EVENTS_KEY: &str = "nb_has_any_calendar_events_v1";
const MAX_STORED_REMINDER_KEYS: usize = 500;
const PERSONAL_SNAPSHOT_TTL_SECS: u64 = 10 * 60;

#[derive(Default)]
struct PersonalReminderSnapshot {
    events: Vec<UnifiedEvent>,
    fetched_at: u64,
    session_gen: u64,
}

static PERSONAL_REMINDER_SNAPSHOT: LazyLock<Mutex<PersonalReminderSnapshot>> =
    LazyLock::new(|| Mutex::new(PersonalReminderSnapshot::default()));

/// Update the in-memory personal-events snapshot used by the global background
/// calendar reminder watcher (called by `/calendar` after fetching or mutating events).
pub fn cache_personal_events_for_reminders(events: Vec<UnifiedEvent>) {
    if !events.is_empty() {
        let _ = storage::set(HAS_ANY_CALENDAR_EVENTS_KEY, &true);
    }
    let mut snap = PERSONAL_REMINDER_SNAPSHOT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    snap.events = events;
    snap.fetched_at = crate::platform::timestamp::now_secs();
    snap.session_gen = auth_store::session_generation();
}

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

/// Clear persisted fired reminder keys and cached personal reminder snapshot
/// (called on account reset).
pub fn clear_fired_reminders() {
    let _ = storage::delete(FIRED_REMINDERS_KEY);
    let _ = storage::delete(HAS_ANY_CALENDAR_EVENTS_KEY);
    let mut snap = PERSONAL_REMINDER_SNAPSHOT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *snap = PersonalReminderSnapshot::default();
}

/// Offline-safe local DB fallback: hydrate personal calendar events directly
/// from the local Nostr database when the device is offline or relays are not
/// yet connected, so reminders continue firing without network access.
async fn load_personal_calendar_events_from_db() -> Vec<UnifiedEvent> {
    let Some(pk_hex) = auth_store::get_pubkey() else {
        return Vec::new();
    };
    let Ok(pk) = nostr::key::PublicKey::parse(&pk_hex) else {
        return Vec::new();
    };
    let filter = nostr::filter::Filter::new()
        .kinds([
            nostr::event::Kind::Custom(31922),
            nostr::event::Kind::Custom(31923),
        ])
        .author(pk)
        .limit(200);
    let Ok(events) = nostr_client::query_db(filter).await else {
        return Vec::new();
    };
    events
        .iter()
        .filter_map(|ev| super::parse_calendar_event(ev).ok().map(UnifiedEvent::Calendar))
        .collect()
}

/// Global background reminder tick invoked every 60 seconds by `watchers.rs`
/// via `lifecycle::CalendarRemindersTickHook`.
///
/// Refreshes personal calendar events at most once every 10 minutes (or on
/// session change) when online and user relays are applied, falls back to the
/// local DB / cached snapshot when offline (never clobbering a non-empty
/// snapshot with an empty offline result), merges Marmot MLS encrypted group
/// events + cached external `.ics` feed events, and fires due OS reminders.
pub async fn tick_background_reminders() {
    if !auth_store::is_authenticated() || !*nostr_client::CLIENT_INITIALIZED.peek() {
        return;
    }
    let cal_settings = SETTINGS.resolve().calendar().peek().clone();
    if cal_settings.reminder_lead_minutes.unwrap_or(0) == 0 {
        return;
    }

    let now = crate::platform::timestamp::now_secs();
    let session_gen = auth_store::session_generation();
    let (mut check_list, needs_refresh, had_non_empty_snap) = {
        let snap = PERSONAL_REMINDER_SNAPSHOT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let same_session = snap.session_gen == session_gen;
        let fresh = same_session
            && snap.fetched_at > 0
            && now.saturating_sub(snap.fetched_at) < PERSONAL_SNAPSHOT_TTL_SECS;
        if fresh {
            (snap.events.clone(), false, !snap.events.is_empty())
        } else if same_session {
            (snap.events.clone(), true, !snap.events.is_empty())
        } else {
            (Vec::new(), true, false)
        }
    };

    if needs_refresh {
        let is_online = *crate::stores::ui::online_status::ONLINE_STATUS.peek();
        let relays_ready = *relay::USER_RELAYS_APPLIED.peek();
        if is_online && relays_ready {
            relay::wait_for_user_relays(
                Duration::from_secs(5),
                "calendar_store::tick_background_reminders",
            )
            .await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            match super::fetch_personal_calendar_events().await {
                Ok(fetched) => {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    let still_online = *crate::stores::ui::online_status::ONLINE_STATUS.peek();
                    // Never overwrite a non-empty snapshot with an empty result if
                    // we went offline mid-fetch.
                    if !fetched.is_empty() || (still_online && !had_non_empty_snap) {
                        cache_personal_events_for_reminders(fetched.clone());
                        check_list = fetched;
                    } else if fetched.is_empty() && still_online {
                        cache_personal_events_for_reminders(Vec::new());
                        check_list = Vec::new();
                    }
                }
                Err(e) => {
                    log::debug!("Background calendar reminder refresh skipped: {e}");
                    if check_list.is_empty() {
                        let db_events = load_personal_calendar_events_from_db().await;
                        if !db_events.is_empty() {
                            check_list = db_events;
                        }
                    }
                }
            }
        } else if check_list.is_empty() {
            // Offline or relays not yet applied: fall back to local DB so reminders still fire.
            let db_events = load_personal_calendar_events_from_db().await;
            if !db_events.is_empty() {
                cache_personal_events_for_reminders(db_events.clone());
                check_list = db_events;
            }
        }
    }

    if cal_settings.layer_visibility.marmot_groups {
        check_list.extend(super::collect_marmot_group_events().0);
    }
    if cal_settings.external_ics_feeds.iter().any(|f| f.enabled) {
        let ics_map = super::EXTERNAL_ICS_EVENTS_REGISTRY
            .resolve()
            .snapshot_entries();
        for feed in cal_settings.external_ics_feeds.iter().filter(|f| f.enabled) {
            if let Some(feed_events) = ics_map.get(&feed.id) {
                for ev in feed_events {
                    check_list.push(UnifiedEvent::Calendar(ev.clone()));
                }
            }
        }
    }

    if !check_list.is_empty() {
        check_and_fire_due_reminders(&check_list);
    }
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
        crate::lifecycle::dispatch_calendar_os_alert(
            &item.dedup_key,
            now_secs,
            &item.title,
            &item.body,
            &item.target_path,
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
