//! Calendar Event Creation & Editing Page (`/calendar/new`)
//!
//! Create, duplicate, or edit NIP-52 calendar events (kinds `31922`/`31923`),
//! optionally targeting public relays, a NIP-29 group relay, or an end-to-end
//! encrypted Marmot MLS group.

use crate::components::composer::{ComposerDraftBadge, ComposerShell, ComposerWidth};
use crate::components::icons::{
    CalendarIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon, GlobeIcon, LockIcon, MapPinIcon,
    UsersIcon, XIcon,
};
use crate::components::map::MapCanvas;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{DraftDiscardModal, MediaUploader, Modal};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_file_picker, use_unsaved_changes, FilePicked, FileSpec};
use crate::platform::map::{MapHandle, MapJsEvent};
use crate::services::geocoding::{self, GeoLocation};
use crate::stores::calendar_store::{
    self, Calendar as Nip52Calendar, CalendarEventExtras, CalendarEventStatus, EventTime,
    RsvpStatus, UnifiedEvent,
};
use crate::stores::content::calendar_draft_store;
use crate::stores::{auth_store, settings_store};
use crate::utils::calendar_time;
use crate::utils::format::safe_slice;
use crate::utils::ics::{self, IcsDateTime, IcsEvent};
use crate::utils::nips::nip19::parse_naddr;
use crate::utils::validation::is_valid_http_url;
use chrono::{Datelike, Duration, NaiveDate};
use dioxus::events::MouseData;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{PublicKey, ToBech32};
use nostrblue_protocol::nips::nip52::{
    date_event_exclusive_end_from_inclusive, date_event_inclusive_end, CalendarEventType,
    KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use nostrblue_protocol::places::{Bounds, Point};

/// Maximum ICS file size (1 MiB).
const ICS_FILE_SPEC: FileSpec = FileSpec {
    accept: ".ics,text/calendar",
    max_bytes: 1_048_576,
};

/// Valid participant roles per NIP-52.
const VALID_ROLES: &[&str] = &["participant", "speaker", "organizer", "moderator"];

/// Event type selection.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum EventType {
    #[default]
    TimeBased,
    DateBased,
}

/// Publishing destination for newly created events.
#[derive(Clone, PartialEq, Eq, Default)]
enum PublishDestination {
    #[default]
    Public,
    Nip29 {
        relay_url: String,
        group_id: String,
    },
    Marmot {
        mls_group_id: String,
    },
}

/// Optional repeat series cadence (Create mode).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum RepeatFrequency {
    #[default]
    None,
    Daily,
    Weekly,
    Monthly,
}

impl RepeatFrequency {
    fn as_str(self) -> &'static str {
        match self {
            RepeatFrequency::None => "none",
            RepeatFrequency::Daily => "daily",
            RepeatFrequency::Weekly => "weekly",
            RepeatFrequency::Monthly => "monthly",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "daily" => RepeatFrequency::Daily,
            "weekly" => RepeatFrequency::Weekly,
            "monthly" => RepeatFrequency::Monthly,
            _ => RepeatFrequency::None,
        }
    }
}

/// Snapshot of schedule/location values when editing an existing event so we
/// can detect changes and offer to notify RSVP'd attendees.
#[derive(Clone, Debug, Default, PartialEq)]
struct OriginalScheduleSnapshot {
    event_coordinate: String,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    timezone: String,
    locations_key: String,
}

fn shift_date_by_frequency(date_str: &str, freq: RepeatFrequency, step: u32) -> Option<String> {
    if step == 0 || freq == RepeatFrequency::None {
        return Some(date_str.to_string());
    }
    let d = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d").ok()?;
    let shifted = match freq {
        RepeatFrequency::None => d,
        RepeatFrequency::Daily => d.checked_add_signed(Duration::days(i64::from(step)))?,
        RepeatFrequency::Weekly => d.checked_add_signed(Duration::days(i64::from(step) * 7))?,
        RepeatFrequency::Monthly => {
            let total_months = d.year() * 12 + (d.month0() as i32) + (step as i32);
            let ny = total_months.div_euclid(12);
            let nm0 = total_months.rem_euclid(12) as u32;
            let nm = nm0 + 1;
            let max_day = days_in_calendar_month(ny, nm);
            NaiveDate::from_ymd_opt(ny, nm, d.day().min(max_day))?
        }
    };
    Some(shifted.format("%Y-%m-%d").to_string())
}

fn days_in_calendar_month(year: i32, month: u32) -> u32 {
    let next_first = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next_first
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

fn normalize_coord_or_naddr(input: &str, expected_kinds: &[u16]) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_prefix("nostr:").unwrap_or(trimmed);
    if stripped.starts_with("naddr1") {
        if let Ok(parsed) = parse_naddr(stripped)
            && (expected_kinds.is_empty() || expected_kinds.contains(&parsed.kind))
        {
            return Some(format!(
                "{}:{}:{}",
                parsed.kind, parsed.pubkey, parsed.identifier
            ));
        }
        return None;
    }
    let parts: Vec<&str> = stripped.splitn(3, ':').collect();
    if parts.len() == 3
        && let Ok(k) = parts[0].parse::<u16>()
        && (expected_kinds.is_empty() || expected_kinds.contains(&k))
        && PublicKey::parse(parts[1]).is_ok()
        && !parts[2].is_empty()
    {
        return Some(stripped.to_string());
    }
    None
}

fn compute_default_end(date: &str, time: &str, tz: Option<&str>) -> (String, String) {
    if let Some(start_ts) = calendar_time::wall_clock_to_timestamp(date, time, tz)
        && let Some(end_wc) = calendar_time::timestamp_to_wall_clock(start_ts + 3600, tz)
    {
        return end_wc;
    }
    (date.to_string(), "10:00".to_string())
}

fn format_ics_datetime_display(dt: &IcsDateTime, use_24h: bool) -> String {
    match dt {
        IcsDateTime::Date(d) => d.clone(),
        IcsDateTime::DateTime(ts) => {
            calendar_time::format_event_range_local(&EventTime::Timestamp(*ts), None, use_24h)
        }
        IcsDateTime::DateTimeWithTz {
            timestamp,
            timezone,
        } => {
            let local = calendar_time::format_event_range_local(
                &EventTime::Timestamp(*timestamp),
                None,
                use_24h,
            );
            format!("{local} ({timezone})")
        }
    }
}

fn filter_iana_timezones(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return crate::platform::timezone::COMMON_IANA_TIMEZONES.to_vec();
    }
    crate::platform::timezone::list_iana_timezones()
        .iter()
        .map(String::as_str)
        .filter(|name| name.to_lowercase().contains(&q))
        .take(30)
        .collect()
}

#[component]
pub fn CalendarEventNew(
    edit_naddr: Option<String>,
    g: Option<String>,
    date: Option<String>,
    time: Option<String>,
    duplicate: Option<String>,
) -> Element {
    let modal_open = use_signal(|| true);
    let nav = navigator();
    let toast = consume_toast();
    let use_24h = settings_store::SETTINGS
        .read()
        .calendar
        .use_24h_time;

    let initial_today =
        calendar_time::today_local_date(crate::platform::timestamp::now_secs());
    let initial_tz = calendar_time::local_iana_timezone()
        .unwrap_or("UTC")
        .to_string();
    let prefill_date = date
        .as_deref()
        .filter(|d| NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").is_ok())
        .map(str::to_string)
        .unwrap_or_else(|| initial_today.clone());
    let prefill_time = time
        .as_deref()
        .filter(|t| t.len() >= 4 && t.contains(':'))
        .map(|t| t.chars().take(5).collect::<String>())
        .unwrap_or_else(|| "09:00".to_string());
    let (init_end_date, init_end_time) =
        compute_default_end(&prefill_date, &prefill_time, Some(&initial_tz));

    let initial_point = g
        .as_deref()
        .and_then(Bounds::decode)
        .map(|b| b.center());

    let mut title = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut event_type = use_signal(|| EventType::TimeBased);
    let mut start_date = use_signal(move || prefill_date.clone());
    let mut start_time = use_signal(move || prefill_time.clone());
    let mut end_date = use_signal(move || init_end_date.clone());
    let mut end_time = use_signal(move || init_end_time.clone());
    let mut timezone = use_signal(move || initial_tz.clone());
    let mut tz_search = use_signal(String::new);
    let mut show_tz_dropdown = use_signal(|| false);
    let mut show_end_tz = use_signal(|| false);
    let mut end_timezone = use_signal(String::new);
    let mut end_tz_search = use_signal(String::new);
    let mut show_end_tz_dropdown = use_signal(|| false);

    // Location & map pin (decoupled from exact location text match!)
    let mut location = use_signal(move || {
        initial_point
            .map(|p| format!("{:.5}, {:.5}", p.lat, p.lon))
            .unwrap_or_default()
    });
    let mut selected_point = use_signal(move || initial_point);
    let mut show_map_picker = use_signal(move || initial_point.is_some());
    let map_handle = use_hook(MapHandle::default);
    let mut locations = use_signal(Vec::<String>::new);
    let mut venue_name = use_signal(String::new);
    let mut location_clarification = use_signal(String::new);
    let mut reverse_geo_busy = use_signal(|| false);

    let mut image_url = use_signal(String::new);
    let mut hashtags_input = use_signal(String::new);
    let mut external_url = use_signal(String::new);
    let mut references_input = use_signal(String::new);
    let mut rsvp_limit_input = use_signal(String::new);
    let mut place_ref_input = use_signal(String::new);
    let mut live_ref_input = use_signal(String::new);
    let mut zap_goal_input = use_signal(String::new);
    let mut preserved_map_uri = use_signal(|| None::<String>);
    let mut preserved_status = use_signal(|| None::<CalendarEventStatus>);
    let mut preserved_calendar_refs = use_signal(Vec::<String>::new);

    // Destination & optional calendar / repeat series
    let mut destination = use_signal(|| PublishDestination::Public);
    let mut my_calendars = use_signal(Vec::<Nip52Calendar>::new);
    let mut selected_calendar_d_tags = use_signal(Vec::<String>::new);
    let mut my_nip29_groups = use_signal(Vec::<crate::lifecycle::GroupSummary>::new);
    let mut repeat_freq = use_signal(|| RepeatFrequency::None);
    let mut repeat_count = use_signal(|| 4u32);
    let mut show_advanced = use_signal(|| false);

    // Nearby Places (feature-gated)
    #[cfg(feature = "places")]
    let mut nearby_places = use_signal(Vec::<crate::services::places::Place>::new);
    #[cfg(feature = "places")]
    let places_guard = use_stale_guard();

    // Form lifecycle state
    let mut is_publishing = use_signal(|| false);
    let mut publish_progress = use_signal(|| None::<String>);
    let mut error_message = use_signal(|| None::<String>);
    let ics_events = use_signal(Vec::<IcsEvent>::new);
    let mut show_ics_selector = use_signal(|| false);
    let ics_picker = use_file_picker();

    // Participants
    let mut participants = use_signal(Vec::<(String, String, String)>::new);
    let mut participant_input = use_signal(String::new);
    let mut show_participant_dropdown = use_signal(|| false);
    let participants_query_enabled = use_signal(|| true);
    let typeahead_participants = use_signal(Vec::<PublicKey>::new);
    let participant_typeahead = crate::hooks::use_profile_typeahead::use_profile_typeahead(
        participant_input,
        participants_query_enabled,
        typeahead_participants,
        crate::hooks::use_profile_typeahead::TypeaheadOptions {
            limit: 8,
            ..Default::default()
        },
    );
    let participant_results = participant_typeahead.results();

    // Auto-sync end date/time
    let mut end_manually_set = use_signal(|| false);

    // Location autocomplete with stale guard (proxy-safe)
    let mut location_suggestions = use_signal(Vec::<GeoLocation>::new);
    let mut show_location_dropdown = use_signal(|| false);
    let loc_guard = use_stale_guard();
    let load_guard = use_stale_guard();

    // Edit & duplicate state
    let mut edit_d_tag = use_signal(|| None::<String>);
    let mut show_discard = use_signal(|| false);
    let mut is_edit_mode = use_signal(|| false);
    let mut draft_checked = use_signal(|| false);
    let mut draft_restored = use_signal(|| false);
    let mut original_snapshot = use_signal(|| None::<OriginalScheduleSnapshot>);
    let mut notify_attendees = use_signal(|| true);
    let mut notify_message = use_signal(String::new);
    let mut rsvp_attendee_pubkeys = use_signal(Vec::<String>::new);

    let content_hash = use_memo(move || {
        let t = title.read();
        let s = summary.read();
        let c = content.read();
        let sd = start_date.read();
        let st = start_time.read();
        let ed = end_date.read();
        let et = end_time.read();
        let loc = location.read();
        let locs = locations.read().join("\0");
        let img = image_url.read();
        let tags = hashtags_input.read();
        let vn = venue_name.read();
        let eu = external_url.read();
        calculate_multi_hash(&[
            &t, &s, &c, &sd, &st, &ed, &et, &loc, &locs, &img, &tags, &vn, &eu,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let can_publish = use_memo(move || !title().trim().is_empty() && !is_publishing());

    // Fetch host's NIP-52 calendars and NIP-29 groups once client, signer, and user relays are ready.
    use_effect(move || {
        let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
        let relays_ready = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let auth = auth_store::AUTH_STATE.read().clone();
        if !client_ready || !has_signer || !relays_ready || !auth.is_authenticated {
            return;
        }
        if let Some(pk) = auth.pubkey {
            spawn(async move {
                let (cals_res, groups_res) = futures::join!(
                    calendar_store::fetch_calendars(&pk),
                    async {
                        match crate::lifecycle::group_query_port() {
                            Some(port) => port.fetch_user_groups().await,
                            None => Ok(Vec::new()),
                        }
                    },
                );
                if let Ok(cals) = cals_res {
                    my_calendars.set(cals);
                }
                if let Ok(groups) = groups_res {
                    my_nip29_groups.set(groups);
                }
            });
        }
    });

    // Nearby Places lookup around selected_point (only when `places` feature is enabled).
    #[cfg(feature = "places")]
    use_effect(move || {
        let pt_opt = *selected_point.read();
        let Some(pt) = pt_opt else {
            nearby_places.set(Vec::new());
            return;
        };
        let Some(cell5) = pt.hash(5) else {
            return;
        };
        let stamp = places_guard.bump();
        spawn(async move {
            if let Ok(found) = crate::services::places::fetch_places_for_cells(vec![cell5]).await {
                if places_guard.is_stale(stamp) {
                    return;
                }
                nearby_places.set(found.into_iter().take(8).collect());
            }
        });
    });

    // Edit OR Duplicate mode loader.
    use_effect(use_reactive(
        (&edit_naddr, &duplicate),
        move |(edit_opt, dup_opt)| {
            let (target_naddr, editing) = match (edit_opt, dup_opt) {
                (Some(n), _) => (n, true),
                (None, Some(n)) => (n, false),
                (None, None) => return,
            };
            is_edit_mode.set(editing);
            let stamp = load_guard.bump();
            spawn(async move {
                match calendar_store::fetch_unified_event_by_naddr(&target_naddr).await {
                    Ok(Some(UnifiedEvent::Calendar(ref cal))) => {
                        if load_guard.is_stale(stamp) {
                            return;
                        }
                        if editing {
                            let my_pk = auth_store::get_pubkey();
                            if my_pk.as_ref() != Some(&cal.pubkey) {
                                error_message
                                    .set(Some("You can only edit your own events".to_string()));
                                return;
                            }
                            edit_d_tag.set(Some(cal.d_tag.clone()));
                            preserved_status.set(Some(cal.status));
                        } else {
                            edit_d_tag.set(None);
                            preserved_status.set(None);
                        }

                        title.set(if editing {
                            cal.title.clone()
                        } else {
                            format!("{} (Copy)", cal.title)
                        });
                        summary.set(cal.summary.clone().unwrap_or_default());
                        content.set(cal.content.clone());
                        image_url.set(cal.image.clone().unwrap_or_default());
                        locations.set(cal.locations.clone());
                        location.set(String::new());
                        hashtags_input.set(cal.hashtags.join(", "));

                        let loaded_tz = cal
                            .start_tzid
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| {
                                calendar_time::local_iana_timezone()
                                    .unwrap_or("UTC")
                                    .to_string()
                            });
                        timezone.set(loaded_tz.clone());
                        if let Some(ref etz) = cal.end_tzid
                            && !etz.trim().is_empty()
                            && etz != &loaded_tz
                        {
                            show_end_tz.set(true);
                            end_timezone.set(etz.clone());
                        }

                        // Hydrate pin from geohash on edit/duplicate.
                        if let Some(ref gh) = cal.geohash
                            && let Some(pt) = Bounds::decode(gh).map(|b| b.center())
                        {
                            selected_point.set(Some(pt));
                        }

                        // Hydrate optional extended NIP-52 fields.
                        venue_name.set(cal.venue_name.clone().unwrap_or_default());
                        location_clarification
                            .set(cal.location_clarification.clone().unwrap_or_default());
                        external_url.set(cal.external_url.clone().unwrap_or_default());
                        references_input.set(cal.references.join("\n"));
                        rsvp_limit_input
                            .set(cal.rsvp_limit.map(|n| n.to_string()).unwrap_or_default());
                        place_ref_input.set(cal.place_ref.clone().unwrap_or_default());
                        live_ref_input.set(cal.live_ref.clone().unwrap_or_default());
                        zap_goal_input.set(cal.zap_goal_ref.clone().unwrap_or_default());
                        preserved_map_uri.set(cal.map_uri.clone());
                        preserved_calendar_refs.set(cal.calendar_refs.clone());
                        if cal.venue_name.is_some()
                            || cal.location_clarification.is_some()
                            || cal.external_url.is_some()
                            || !cal.references.is_empty()
                            || cal.rsvp_limit.is_some()
                            || cal.place_ref.is_some()
                            || cal.live_ref.is_some()
                            || cal.zap_goal_ref.is_some()
                        {
                            show_advanced.set(true);
                        }

                        end_manually_set.set(true);
                        let (snap_sd, snap_st, snap_ed, snap_et) = match cal.event_type {
                            CalendarEventType::DateBased => {
                                event_type.set(EventType::DateBased);
                                let sd = match &cal.start {
                                    EventTime::Date(d) => d.clone(),
                                    _ => calendar_time::today_local_date(
                                        crate::platform::timestamp::now_secs(),
                                    ),
                                };
                                let exclusive_end = match cal.end.as_ref() {
                                    Some(EventTime::Date(d)) => Some(d.as_str()),
                                    _ => None,
                                };
                                // Convert NIP-52 exclusive end date to inclusive UI end date!
                                let inclusive_ed = date_event_inclusive_end(&sd, exclusive_end)
                                    .unwrap_or_else(|| sd.clone());
                                start_date.set(sd.clone());
                                end_date.set(inclusive_ed.clone());
                                (sd, String::new(), inclusive_ed, String::new())
                            }
                            CalendarEventType::TimeBased => {
                                event_type.set(EventType::TimeBased);
                                let tz_opt = (!loaded_tz.is_empty()).then_some(loaded_tz.as_str());
                                let (sd, st) = calendar_time::timestamp_to_wall_clock(
                                    cal.start_timestamp(),
                                    tz_opt,
                                )
                                .unwrap_or_else(|| {
                                    (
                                        calendar_time::today_local_date(
                                            crate::platform::timestamp::now_secs(),
                                        ),
                                        "09:00".to_string(),
                                    )
                                });
                                start_date.set(sd.clone());
                                start_time.set(st.clone());
                                let end_tz_opt = cal
                                    .end_tzid
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .or(tz_opt);
                                let (ed, et) = cal
                                    .end_timestamp()
                                    .and_then(|ts| {
                                        calendar_time::timestamp_to_wall_clock(ts, end_tz_opt)
                                    })
                                    .unwrap_or_else(|| compute_default_end(&sd, &st, tz_opt));
                                end_date.set(ed.clone());
                                end_time.set(et.clone());
                                (sd, st, ed, et)
                            }
                        };

                        let parts: Vec<(String, String, String)> = cal
                            .participants
                            .iter()
                            .map(|p| {
                                let role =
                                    p.role.clone().unwrap_or_else(|| "participant".to_string());
                                let display = PublicKey::parse(&p.pubkey)
                                    .ok()
                                    .and_then(|pk| pk.to_bech32().ok())
                                    .map(|s| format!("{}...", safe_slice(&s, 12)))
                                    .unwrap_or_else(|| format!("{}...", safe_slice(&p.pubkey, 8)));
                                (p.pubkey.clone(), display, role)
                            })
                            .collect();
                        participants.set(parts);

                        if editing {
                            let coord = cal.coordinate.clone();
                            original_snapshot.set(Some(OriginalScheduleSnapshot {
                                event_coordinate: coord.clone(),
                                start_date: snap_sd,
                                start_time: snap_st,
                                end_date: snap_ed,
                                end_time: snap_et,
                                timezone: loaded_tz,
                                locations_key: cal.locations.join("|"),
                            }));
                            // Preload Going/Maybe attendees so "Notify attendees" shows exact count.
                            if let Ok(rsvps) = calendar_store::fetch_event_rsvps(&coord).await
                                && !load_guard.is_stale(stamp)
                            {
                                let pks: Vec<String> = rsvps
                                    .into_iter()
                                    .filter(|r| {
                                        matches!(
                                            r.status,
                                            RsvpStatus::Accepted | RsvpStatus::Tentative
                                        )
                                    })
                                    .map(|r| r.pubkey)
                                    .collect();
                                rsvp_attendee_pubkeys.set(pks);
                            }
                            unsaved.mark_saved(*content_hash.peek());
                        }
                    }
                    Ok(Some(_)) => {
                        if !load_guard.is_stale(stamp) {
                            error_message
                                .set(Some("Only calendar events can be edited".to_string()));
                        }
                    }
                    Ok(None) => {
                        if !load_guard.is_stale(stamp) {
                            error_message.set(Some("Event not found".to_string()));
                        }
                    }
                    Err(e) => {
                        if !load_guard.is_stale(stamp) {
                            error_message.set(Some(format!("Failed to load event: {e}")));
                        }
                    }
                }
            });
        },
    ));

    // Draft restore (only when creating fresh without edit_naddr or duplicate).
    let has_prefill_date = date.is_some();
    let has_prefill_time = time.is_some();
    let is_duplicate = duplicate.is_some();
    use_effect(move || {
        let pk_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        if edit_naddr.is_none()
            && duplicate.is_none()
            && !*draft_checked.read()
            && !*is_edit_mode.read()
            && let Some(pk) = pk_opt
        {
            draft_checked.set(true);
            if let Some(draft) = calendar_draft_store::read_calendar_draft(&pk)
                && !draft.title.is_empty()
            {
                draft_restored.set(true);
                title.set(draft.title);
                summary.set(draft.summary);
                content.set(draft.content);
                match draft.event_type.as_str() {
                    "DateBased" => event_type.set(EventType::DateBased),
                    _ => event_type.set(EventType::TimeBased),
                }
                if !has_prefill_date {
                    start_date.set(draft.start_date);
                    end_date.set(draft.end_date);
                }
                if !has_prefill_time {
                    start_time.set(draft.start_time);
                    end_time.set(draft.end_time);
                }
                if initial_point.is_none() {
                    location.set(draft.location);
                }
                locations.set(draft.locations);
                image_url.set(draft.image_url);
                hashtags_input.set(draft.hashtags_input);
                if !draft.timezone.trim().is_empty() {
                    timezone.set(draft.timezone);
                }
                participants.set(draft.participants);
            }
        }
    });

    // Draft auto-save (only when creating).
    use_effect(move || {
        if *is_edit_mode.read() {
            return;
        }
        let title_val = title.read().clone();
        if title_val.trim().is_empty() {
            return;
        }
        if let Some(pk) = auth_store::get_pubkey() {
            let draft = calendar_draft_store::CalendarEventDraft {
                title: title_val,
                summary: summary.read().clone(),
                content: content.read().clone(),
                event_type: if *event_type.read() == EventType::DateBased {
                    "DateBased".to_string()
                } else {
                    "TimeBased".to_string()
                },
                start_date: start_date.read().clone(),
                start_time: start_time.read().clone(),
                end_date: end_date.read().clone(),
                end_time: end_time.read().clone(),
                location: location.read().clone(),
                locations: locations.read().clone(),
                image_url: image_url.read().clone(),
                hashtags_input: hashtags_input.read().clone(),
                timezone: timezone.read().clone(),
                participants: participants.read().clone(),
                saved_at: crate::platform::timestamp::now_secs(),
            };
            calendar_draft_store::save_calendar_draft(&pk, &draft);
        }
    });

    // Auto-sync end date/time when start changes (respecting selected timezone!).
    use_effect(move || {
        let sd = start_date.read().clone();
        let st = start_time.read().clone();
        let tz = timezone.read().clone();
        let et = *event_type.read();
        if !*end_manually_set.peek() {
            match et {
                EventType::TimeBased => {
                    let tz_opt = (!tz.trim().is_empty()).then_some(tz.as_str());
                    let (new_date, new_time) = compute_default_end(&sd, &st, tz_opt);
                    end_date.set(new_date);
                    end_time.set(new_time);
                }
                EventType::DateBased => {
                    end_date.set(sd);
                }
            }
        }
    });

    // Detect schedule/location edits for the "Notify RSVP'd attendees" banner.
    let schedule_changed = use_memo(move || {
        let Some(ref snap) = *original_snapshot.read() else {
            return false;
        };
        let mut locs = locations.read().clone();
        let single = location.read().trim().to_string();
        if !single.is_empty() && !locs.contains(&single) {
            locs.push(single);
        }
        let cur_locs_key = locs.join("|");
        snap.start_date != *start_date.read()
            || snap.end_date != *end_date.read()
            || (*event_type.read() == EventType::TimeBased
                && (snap.start_time != *start_time.read()
                    || snap.end_time != *end_time.read()
                    || snap.timezone != *timezone.read()))
            || snap.locations_key != cur_locs_key
    });

    // Live local preview of chosen start/end time & timezone.
    let time_preview = use_memo(move || {
        if *event_type.read() != EventType::TimeBased {
            return None::<String>;
        }
        let sd = start_date.read();
        let st = start_time.read();
        let tz = timezone.read();
        let tz_opt = (!tz.trim().is_empty()).then_some(tz.as_str());
        let start_ts = calendar_time::wall_clock_to_timestamp(&sd, &st, tz_opt)?;
        let ed = end_date.read();
        let et = end_time.read();
        let etz = end_timezone.read();
        let end_tz_opt = if *show_end_tz.read() && !etz.trim().is_empty() {
            Some(etz.as_str())
        } else {
            tz_opt
        };
        let end_ts = calendar_time::wall_clock_to_timestamp(&ed, &et, end_tz_opt)
            .filter(|&e| e > start_ts);
        let local_str = calendar_time::format_event_range_local(
            &EventTime::Timestamp(start_ts),
            end_ts.map(EventTime::Timestamp).as_ref(),
            use_24h,
        );
        Some(local_str)
    });

    let add_location = move |_| {
        let loc = location.read().trim().to_string();
        if !loc.is_empty() {
            let mut locs = locations.read().clone();
            if !locs.contains(&loc) {
                locs.push(loc);
                locations.set(locs);
            }
            location.set(String::new());
        }
    };
    let mut remove_location = move |idx: usize| {
        let mut locs = locations.read().clone();
        if idx < locs.len() {
            locs.remove(idx);
            locations.set(locs);
        }
    };

    let mut do_add_participant = move || {
        let input = participant_input.read().trim().to_string();
        if input.is_empty() {
            return;
        }
        let pk = match PublicKey::parse(&input) {
            Ok(pk) => pk,
            Err(_) => {
                error_message.set(Some(
                    "Invalid pubkey. Use hex, npub, or nostr:npub format".to_string(),
                ));
                return;
            }
        };
        let pubkey_hex = pk.to_hex();
        let display = pk
            .to_bech32()
            .map(|s| format!("{}...", safe_slice(&s, 12)))
            .unwrap_or_else(|_| format!("{}...", safe_slice(&pubkey_hex, 8)));
        let mut parts = participants.read().clone();
        if parts.iter().any(|(pk, _, _)| pk == &pubkey_hex) {
            error_message.set(Some("Participant already added".to_string()));
            return;
        }
        parts.push((pubkey_hex, display, "participant".to_string()));
        participants.set(parts);
        participant_input.set(String::new());
        error_message.set(None);
    };
    let add_participant = move |_: Event<MouseData>| {
        do_add_participant();
    };
    let mut remove_participant = move |pubkey_to_remove: String| {
        let mut parts = participants.read().clone();
        parts.retain(|(pk, _, _)| pk != &pubkey_to_remove);
        participants.set(parts);
    };

    // Cross-platform .ics file picker callback (Web, Desktop, Android).
    let on_ics_picked = move |answer: FilePicked| {
        let mut error_message = error_message;
        let mut ics_events = ics_events;
        let mut show_ics_selector = show_ics_selector;
        match answer {
            Ok(file) => match String::from_utf8(file.bytes) {
                Ok(text) => {
                    let parsed = ics::parse_ics(&text);
                    if parsed.is_empty() {
                        error_message.set(Some("No events found in ICS file".to_string()));
                    } else {
                        error_message.set(None);
                        ics_events.set(parsed);
                        show_ics_selector.set(true);
                    }
                }
                Err(_) => {
                    error_message.set(Some("ICS file must be valid UTF-8 text".to_string()));
                }
            },
            Err(e) => {
                if !e.is_empty() && !e.to_lowercase().contains("cancel") {
                    error_message.set(Some(format!("Failed to read ICS file: {e}")));
                }
            }
        }
    };
    let on_ics_picked_btn = on_ics_picked;

    let mut apply_ics_event = move |evt: &IcsEvent| {
        title.set(evt.title.clone());
        content.set(evt.description.clone());
        let desc = &evt.description;
        if desc.len() > 200 {
            let safe_boundary = desc
                .char_indices()
                .take_while(|(i, _)| *i < 200)
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(desc.len().min(200));
            let truncate_at = desc[..safe_boundary].rfind(' ').unwrap_or(safe_boundary);
            summary.set(format!("{}...", &desc[..truncate_at]));
        } else {
            summary.set(desc.clone());
        }
        let mut active_tz: Option<String> = None;
        if let Some(ref start) = evt.start {
            match start {
                IcsDateTime::Date(date_str) => {
                    event_type.set(EventType::DateBased);
                    let canonical = ics::parse_canonical_ics_date(date_str)
                        .unwrap_or_else(|| date_str.clone());
                    start_date.set(canonical);
                }
                IcsDateTime::DateTime(ts) => {
                    event_type.set(EventType::TimeBased);
                    let local_tz = calendar_time::local_iana_timezone()
                        .unwrap_or("UTC")
                        .to_string();
                    if let Some((d, t)) = calendar_time::timestamp_to_wall_clock(*ts, Some(&local_tz))
                    {
                        start_date.set(d);
                        start_time.set(t);
                    }
                    timezone.set(local_tz.clone());
                    active_tz = Some(local_tz);
                }
                IcsDateTime::DateTimeWithTz {
                    timestamp: ts,
                    timezone: tz,
                } => {
                    event_type.set(EventType::TimeBased);
                    if let Some((d, t)) = calendar_time::timestamp_to_wall_clock(*ts, Some(tz)) {
                        start_date.set(d);
                        start_time.set(t);
                    }
                    timezone.set(tz.clone());
                    active_tz = Some(tz.clone());
                }
            }
        }
        if let Some(ref end_dt) = evt.end {
            end_manually_set.set(true);
            match end_dt {
                IcsDateTime::Date(date_str) => {
                    let sd = start_date.peek().clone();
                    let canonical = ics::parse_canonical_ics_date(date_str)
                        .unwrap_or_else(|| date_str.clone());
                    let inclusive = date_event_inclusive_end(&sd, Some(&canonical))
                        .unwrap_or(canonical);
                    end_date.set(inclusive);
                }
                IcsDateTime::DateTime(ts) => {
                    if let Some((d, t)) =
                        calendar_time::timestamp_to_wall_clock(*ts, active_tz.as_deref())
                    {
                        end_date.set(d);
                        end_time.set(t);
                    }
                }
                IcsDateTime::DateTimeWithTz {
                    timestamp: ts,
                    timezone: tz,
                } => {
                    if let Some((d, t)) = calendar_time::timestamp_to_wall_clock(*ts, Some(tz)) {
                        end_date.set(d);
                        end_time.set(t);
                    }
                    if active_tz.as_deref() != Some(tz.as_str()) {
                        show_end_tz.set(true);
                        end_timezone.set(tz.clone());
                    }
                }
            }
        }
        if !evt.location.is_empty() {
            location.set(evt.location.clone());
        }
        if let Some((lat, lon)) = evt.geo
            && let Some(pt) = Point::new(lat, lon)
        {
            selected_point.set(Some(pt));
        }
        if !evt.url.is_empty() {
            external_url.set(evt.url.clone());
            show_advanced.set(true);
        }
        if !evt.categories.is_empty() {
            hashtags_input.set(evt.categories.join(", "));
        }
        show_ics_selector.set(false);
    };

    let handle_close = move |_| {
        let has_content = !title.read().is_empty()
            || !summary.read().is_empty()
            || !content.read().is_empty()
            || !locations.read().is_empty()
            || !image_url.read().is_empty()
            || !hashtags_input.read().is_empty();
        if has_content && *unsaved.is_dirty.read() {
            show_discard.set(true);
        } else {
            nav.go_back();
        }
    };

    let handle_publish = move |_| {
        if !*can_publish.read() {
            return;
        }
        let title_val = title.read().trim().to_string();
        let summary_val = summary.read().trim().to_string();
        let content_val = content.read().clone();
        let event_type_val = *event_type.read();
        let start_date_val = start_date.read().clone();
        let start_time_val = start_time.read().clone();
        let end_date_val = end_date.read().clone();
        let end_time_val = end_time.read().clone();
        let tz_val = timezone.read().trim().to_string();
        let end_tz_val = if *show_end_tz.read() {
            end_timezone.read().trim().to_string()
        } else {
            String::new()
        };
        let point_val = *selected_point.peek();
        let locations_val = locations.read().clone();
        let single_location = location.read().trim().to_string();
        let venue_val = venue_name.read().trim().to_string();
        let clar_val = location_clarification.read().trim().to_string();
        let image_val = image_url.read().trim().to_string();
        let hashtags_val = hashtags_input.read().clone();
        let ext_url_val = external_url.read().trim().to_string();
        let refs_val = references_input.read().clone();
        let limit_str = rsvp_limit_input.read().trim().to_string();
        let place_str = place_ref_input.read().trim().to_string();
        let live_str = live_ref_input.read().trim().to_string();
        let goal_str = zap_goal_input.read().trim().to_string();
        let map_uri_val = preserved_map_uri.read().clone();
        let status_val = *preserved_status.read();
        let cal_refs_val = preserved_calendar_refs.read().clone();
        let selected_cals = selected_calendar_d_tags.read().clone();
        let edit_d_tag_val = edit_d_tag.read().clone();
        let dest_val = destination.read().clone();
        let rep_freq = if *is_edit_mode.read() {
            RepeatFrequency::None
        } else {
            *repeat_freq.read()
        };
        let rep_count = if rep_freq == RepeatFrequency::None {
            1
        } else {
            (*repeat_count.read()).clamp(2, 12)
        };
        let should_notify = *is_edit_mode.read()
            && *schedule_changed.read()
            && *notify_attendees.read()
            && !rsvp_attendee_pubkeys.read().is_empty();
        let notify_msg_val = notify_message.read().trim().to_string();
        let notify_pks = rsvp_attendee_pubkeys.read().clone();
        let edit_coord_opt = original_snapshot
            .read()
            .as_ref()
            .map(|s| s.event_coordinate.clone());

        // Validate optional fields early before starting async publish.
        let rsvp_limit = if limit_str.is_empty() {
            None
        } else {
            match limit_str.parse::<u32>() {
                Ok(n) if n > 0 => Some(n),
                _ => {
                    error_message.set(Some(
                        "Attendee capacity must be a positive whole number".to_string(),
                    ));
                    return;
                }
            }
        };
        if !ext_url_val.is_empty() && !is_valid_http_url(&ext_url_val) {
            error_message.set(Some(
                "External website / tickets URL must start with http:// or https://".to_string(),
            ));
            return;
        }
        let place_ref = if place_str.is_empty() {
            None
        } else {
            match normalize_coord_or_naddr(&place_str, &[37515]) {
                Some(c) => Some(c),
                None => {
                    error_message.set(Some(
                        "Linked Place must be a valid kind-37515 coordinate or naddr1..."
                            .to_string(),
                    ));
                    return;
                }
            }
        };
        let live_ref = if live_str.is_empty() {
            None
        } else {
            match normalize_coord_or_naddr(&live_str, &[30311, 30312, 30313]) {
                Some(c) => Some(c),
                None => {
                    error_message.set(Some(
                        "Linked Nest / Live Activity must be a valid kind 30311/30312/30313 coordinate or naddr1..."
                            .to_string(),
                    ));
                    return;
                }
            }
        };

        let participants_val: Vec<(String, String)> = participants
            .read()
            .iter()
            .filter_map(|(pk, _, role)| {
                if VALID_ROLES.contains(&role.as_str()) {
                    Some((pk.clone(), role.clone()))
                } else {
                    None
                }
            })
            .collect();

        is_publishing.set(true);
        publish_progress.set(None);
        error_message.set(None);
        let nav_handle = nav;
        let toast_api = toast;

        spawn(async move {
            let mut all_locations = locations_val;
            if !single_location.is_empty() && !all_locations.contains(&single_location) {
                all_locations.push(single_location);
            }
            let hashtags: Vec<String> = hashtags_val
                .split([',', ' ', '#'])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let references: Vec<String> = refs_val
                .split(['\n', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty() && is_valid_http_url(s))
                .map(str::to_string)
                .collect();

            // Marmot MLS private group destination: strictly encrypted inside MLS,
            // never published to public relays, never added to public 31924 calendars.
            if let PublishDestination::Marmot { mls_group_id } = dest_val {
                let kind = match event_type_val {
                    EventType::DateBased => KIND_DATE_CALENDAR_EVENT,
                    EventType::TimeBased => KIND_TIME_CALENDAR_EVENT,
                };
                let first_loc = all_locations.first().map(String::as_str);
                let mut published_count = 0u32;
                for idx in 0..rep_count {
                    if rep_count > 1 {
                        publish_progress.set(Some(format!(
                            "Sending encrypted event {}/{}…",
                            idx + 1,
                            rep_count
                        )));
                    }
                    let Some(occ_start_date) =
                        shift_date_by_frequency(&start_date_val, rep_freq, idx)
                    else {
                        error_message.set(Some("Invalid start date".to_string()));
                        is_publishing.set(false);
                        publish_progress.set(None);
                        return;
                    };
                    let occ_end_date = shift_date_by_frequency(&end_date_val, rep_freq, idx)
                        .unwrap_or_else(|| occ_start_date.clone());
                    let (start_str, end_opt, tz_opt) = match event_type_val {
                        EventType::DateBased => {
                            let excl = match date_event_exclusive_end_from_inclusive(
                                &occ_start_date,
                                Some(&occ_end_date),
                            ) {
                                Ok(v) => v,
                                Err(e) => {
                                    error_message.set(Some(e));
                                    is_publishing.set(false);
                                    publish_progress.set(None);
                                    return;
                                }
                            };
                            (occ_start_date, excl, None)
                        }
                        EventType::TimeBased => {
                            let tz_ref = (!tz_val.is_empty()).then_some(tz_val.as_str());
                            let Some(sts) = calendar_time::wall_clock_to_timestamp(
                                &occ_start_date,
                                &start_time_val,
                                tz_ref,
                            ) else {
                                error_message.set(Some("Invalid start date/time or timezone".to_string()));
                                is_publishing.set(false);
                                publish_progress.set(None);
                                return;
                            };
                            let end_tz_ref = (!end_tz_val.is_empty())
                                .then_some(end_tz_val.as_str())
                                .or(tz_ref);
                            let ets = calendar_time::wall_clock_to_timestamp(
                                &occ_end_date,
                                &end_time_val,
                                end_tz_ref,
                            )
                            .filter(|&e| e > sts);
                            (
                                sts.to_string(),
                                ets.map(|e| e.to_string()),
                                tz_ref.map(str::to_string),
                            )
                        }
                    };
                    let desc_body = if !content_val.trim().is_empty() {
                        content_val.trim().to_string()
                    } else {
                        summary_val.clone()
                    };
                    if let Err(e) = calendar_store::publish_marmot_calendar_event(
                        &mls_group_id,
                        kind,
                        None,
                        &title_val,
                        &start_str,
                        end_opt.as_deref(),
                        tz_opt.as_deref(),
                        first_loc,
                        &desc_body,
                    )
                    .await
                    {
                        error_message.set(Some(format!(
                            "Failed to publish encrypted group event: {e}"
                        )));
                        is_publishing.set(false);
                        publish_progress.set(None);
                        return;
                    }
                    published_count += 1;
                }
                if let Some(pk) = auth_store::get_pubkey() {
                    calendar_draft_store::clear_calendar_draft(&pk);
                }
                unsaved.mark_saved(*content_hash.peek());
                toast_api.success(
                    if published_count > 1 {
                        format!("Shared {published_count} encrypted events in MLS group")
                    } else {
                        "Shared encrypted event in MLS group".to_string()
                    },
                    ToastOptions::new(),
                );
                nav_handle.push(crate::route_paths::calendar());
                return;
            }

            let nip29_group = match dest_val {
                PublishDestination::Nip29 {
                    relay_url,
                    group_id,
                } => Some((relay_url, group_id)),
                _ => None,
            };

            let extras = CalendarEventExtras {
                end_tzid: (!end_tz_val.is_empty()).then_some(end_tz_val.clone()),
                references,
                calendar_refs: cal_refs_val,
                place_ref,
                live_ref,
                zap_goal_ref: (!goal_str.is_empty()).then_some(goal_str),
                venue_name: (!venue_val.is_empty()).then_some(venue_val),
                location_clarification: (!clar_val.is_empty()).then_some(clar_val),
                map_uri: map_uri_val,
                external_url: (!ext_url_val.is_empty()).then_some(ext_url_val),
                rsvp_limit,
                status: status_val,
                nip29_group,
                preserved_extra_tags: Vec::new(),
            };

            let mut first_naddr: Option<String> = None;
            let mut published_coords: Vec<String> = Vec::new();
            let my_pk = auth_store::get_pubkey().unwrap_or_default();

            for idx in 0..rep_count {
                if rep_count > 1 {
                    publish_progress.set(Some(format!(
                        "Publishing occurrence {}/{}…",
                        idx + 1,
                        rep_count
                    )));
                }
                let Some(occ_start_date) =
                    shift_date_by_frequency(&start_date_val, rep_freq, idx)
                else {
                    error_message.set(Some("Invalid start date".to_string()));
                    is_publishing.set(false);
                    publish_progress.set(None);
                    return;
                };
                let occ_end_date = shift_date_by_frequency(&end_date_val, rep_freq, idx)
                    .unwrap_or_else(|| occ_start_date.clone());
                let d_tag_for_occ = if idx == 0 {
                    edit_d_tag_val.as_deref()
                } else {
                    None
                };

                let res = match event_type_val {
                    EventType::DateBased => {
                        // Convert inclusive UI end date to NIP-52 exclusive end date!
                        let exclusive_end = match date_event_exclusive_end_from_inclusive(
                            &occ_start_date,
                            Some(&occ_end_date),
                        ) {
                            Ok(v) => v,
                            Err(e) => {
                                error_message.set(Some(e));
                                is_publishing.set(false);
                                publish_progress.set(None);
                                return;
                            }
                        };
                        calendar_store::publish_date_event_with_extras(
                            &title_val,
                            &occ_start_date,
                            exclusive_end.as_deref(),
                            (!summary_val.is_empty()).then_some(summary_val.as_str()),
                            (!content_val.trim().is_empty()).then_some(content_val.as_str()),
                            (!image_val.is_empty()).then_some(image_val.as_str()),
                            &all_locations,
                            point_val,
                            &hashtags,
                            &participants_val,
                            d_tag_for_occ,
                            &extras,
                        )
                        .await
                    }
                    EventType::TimeBased => {
                        let tz_ref = (!tz_val.is_empty()).then_some(tz_val.as_str());
                        let Some(start_ts) = calendar_time::wall_clock_to_timestamp(
                            &occ_start_date,
                            &start_time_val,
                            tz_ref,
                        ) else {
                            error_message.set(Some(
                                "Invalid start date/time or unrecognized IANA timezone"
                                    .to_string(),
                            ));
                            is_publishing.set(false);
                            publish_progress.set(None);
                            return;
                        };
                        let end_tz_ref = (!end_tz_val.is_empty())
                            .then_some(end_tz_val.as_str())
                            .or(tz_ref);
                        let end_ts = calendar_time::wall_clock_to_timestamp(
                            &occ_end_date,
                            &end_time_val,
                            end_tz_ref,
                        );
                        if let Some(et) = end_ts
                            && et < start_ts
                        {
                            error_message.set(Some(
                                "End date/time must be after start date/time".to_string(),
                            ));
                            is_publishing.set(false);
                            publish_progress.set(None);
                            return;
                        }
                        calendar_store::publish_time_event_with_extras(
                            &title_val,
                            start_ts,
                            end_ts.filter(|&e| e > start_ts),
                            (!summary_val.is_empty()).then_some(summary_val.as_str()),
                            (!content_val.trim().is_empty()).then_some(content_val.as_str()),
                            (!image_val.is_empty()).then_some(image_val.as_str()),
                            &all_locations,
                            point_val,
                            &hashtags,
                            &participants_val,
                            tz_ref,
                            d_tag_for_occ,
                            &extras,
                        )
                        .await
                    }
                };

                match res {
                    Ok(naddr) => {
                        if let Ok(parsed) = parse_naddr(&naddr) {
                            published_coords.push(format!(
                                "{}:{}:{}",
                                parsed.kind, parsed.pubkey, parsed.identifier
                            ));
                        } else if !my_pk.is_empty()
                            && let Some(d) = d_tag_for_occ
                        {
                            let k = if event_type_val == EventType::DateBased {
                                KIND_DATE_CALENDAR_EVENT
                            } else {
                                KIND_TIME_CALENDAR_EVENT
                            };
                            published_coords.push(format!("{k}:{my_pk}:{d}"));
                        }
                        if first_naddr.is_none() {
                            first_naddr = Some(naddr);
                        }
                    }
                    Err(e) => {
                        error_message.set(Some(e));
                        is_publishing.set(false);
                        publish_progress.set(None);
                        return;
                    }
                }
            }

            // Add newly published event(s) to selected 31924 calendars.
            if !selected_cals.is_empty() && !published_coords.is_empty() {
                for cal_d in &selected_cals {
                    for coord in &published_coords {
                        let _ =
                            calendar_store::update_calendar_membership(cal_d, coord, true).await;
                    }
                }
            }

            // Notify RSVP'd attendees when editing changed schedule/location.
            if should_notify
                && let Some(coord) = edit_coord_opt.or_else(|| published_coords.first().cloned())
            {
                let msg = if notify_msg_val.is_empty() {
                    format!(
                        "Updated event details for \"{title_val}\" — please check the latest time and location."
                    )
                } else {
                    notify_msg_val
                };
                let _ =
                    calendar_store::publish_organizer_update(&coord, &msg, &notify_pks).await;
            }

            if let Some(pk) = auth_store::get_pubkey() {
                calendar_draft_store::clear_calendar_draft(&pk);
            }
            unsaved.mark_saved(*content_hash.peek());
            if rep_count > 1 {
                toast_api.success(
                    format!("Published {rep_count} events in series"),
                    ToastOptions::new(),
                );
            }
            if let Some(naddr) = first_naddr {
                nav_handle.push(crate::route_paths::calendar_event_detail(&naddr, Some("calendar")));
            } else {
                nav_handle.push(crate::route_paths::calendar());
            }
        });
    };

    let marmot_groups = crate::lifecycle::marmot_group_port()
        .map(|p| p.list_groups_reactive())
        .unwrap_or_default();
    let is_marmot_dest = matches!(*destination.read(), PublishDestination::Marmot { .. });
    let tz_matches = filter_iana_timezones(&tz_search.read());
    let end_tz_matches = filter_iana_timezones(&end_tz_search.read());
    let page_title = if *is_edit_mode.read() {
        "Edit Event".to_string()
    } else if is_duplicate {
        "Duplicate Event".to_string()
    } else {
        "Create Event".to_string()
    };
    let submit_label = if *is_edit_mode.read() {
        "Save Changes".to_string()
    } else if is_marmot_dest {
        "Send Encrypted".to_string()
    } else {
        "Publish".to_string()
    };
    let submitting_label = publish_progress
        .read()
        .clone()
        .unwrap_or_else(|| {
            if *is_edit_mode.read() {
                "Saving…".to_string()
            } else {
                "Publishing…".to_string()
            }
        });
    let draft_badge = if *draft_restored.read() && !*is_edit_mode.read() {
        Some(ComposerDraftBadge::Saved("Draft restored".to_string()))
    } else if *unsaved.is_dirty.read() {
        Some(ComposerDraftBadge::Dirty)
    } else {
        None
    };

    rsx! {
        // Hidden cross-platform .ics file input wired to use_file_picker
        input {
            id: "{ics_picker.input_id()}",
            r#type: "file",
            accept: ".ics,text/calendar",
            class: "hidden",
            onchange: move |_| ics_picker.take_input(ICS_FILE_SPEC, on_ics_picked),
        }

        ComposerShell {
            action_icon: Some(rsx! { CalendarIcon { class: "w-4 h-4".to_string() } }),
            action_accent: Some("from-emerald-500 to-teal-500"),
            title: page_title,
            subtitle: Some("NIP-52 · Public, NIP-29 group, or Marmot MLS event".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::calendar().into()),
            on_back: handle_close,
            submit_label,
            submitting_label,
            can_submit: *can_publish.read(),
            is_submitting: *is_publishing.read(),
            on_submit: handle_publish,
            draft_badge,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            div { class: "space-y-5",
                    // Edit-mode schedule change notification banner
                    if *is_edit_mode.read() && *schedule_changed.read() && !rsvp_attendee_pubkeys.read().is_empty() {
                        div { class: "p-4 rounded-2xl border border-amber-500/30 bg-amber-500/10 space-y-2.5",
                            label { class: "flex items-center gap-2 text-sm font-medium text-foreground cursor-pointer",
                                input {
                                    r#type: "checkbox",
                                    checked: *notify_attendees.read(),
                                    onchange: move |e| notify_attendees.set(e.checked()),
                                }
                                "Notify {rsvp_attendee_pubkeys.read().len()} RSVP'd attendees of this update"
                            }
                            if *notify_attendees.read() {
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 text-sm bg-background rounded-xl border border-border focus:border-blue-500 focus:outline-hidden",
                                    placeholder: "Optional message (e.g., Moved 30 minutes later due to room change)",
                                    value: "{notify_message}",
                                    oninput: move |e| notify_message.set(e.value()),
                                }
                            }
                        }
                    }

                    // Cross-platform .ics Import Strip (Create mode)
                    if !*is_edit_mode.read() {
                        div { class: "p-4 bg-card rounded-2xl border border-border flex flex-wrap items-center justify-between gap-3",
                            div {
                                div { class: "flex items-center gap-2 font-semibold text-sm",
                                    CalendarIcon { class: "w-4 h-4 text-blue-500".to_string() }
                                    span { "Import from .ics File" }
                                }
                                p { class: "text-xs text-muted-foreground mt-0.5",
                                    "Pre-fill title, time, timezone, location, and map coordinates from an iCalendar file."
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-3.5 py-2 text-xs font-semibold bg-secondary hover:bg-secondary/80 text-secondary-foreground rounded-full transition cursor-pointer",
                                onclick: move |_| ics_picker.pick(ICS_FILE_SPEC, on_ics_picked_btn),
                                "Choose .ics File"
                            }
                        }
                    }

                    // ICS Event Selector Modal
                    if *show_ics_selector.read() && !ics_events.read().is_empty() {
                        Modal {
                            open: modal_open,
                            size: ModalSize::Lg,
                            class: "bg-background mx-4 max-h-[80vh] overflow-hidden".to_string(),
                            on_close: move |_| {
                                show_ics_selector.set(false);
                            },
                            div { class: "p-4 border-b border-border flex items-center justify-between",
                                DialogTitle { class: "font-bold text-lg", "Select Event to Import" }
                                button {
                                    r#type: "button",
                                    aria_label: "Close",
                                    class: "p-1.5 hover:bg-muted rounded-full transition cursor-pointer",
                                    onclick: move |_| show_ics_selector.set(false),
                                    XIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            div { class: "p-4 overflow-y-auto scrollbar-styled max-h-[60vh] space-y-2",
                                for (idx, evt) in ics_events.read().iter().enumerate() {
                                    {
                                        let evt_clone = evt.clone();
                                        let key_str = format!("{idx}-{}", evt.title);
                                        rsx! {
                                            button {
                                                key: "{key_str}",
                                                r#type: "button",
                                                class: "w-full p-3 text-left bg-muted/50 hover:bg-muted rounded-lg transition",
                                                onclick: move |_| apply_ics_event(&evt_clone),
                                                div { class: "font-medium text-sm", "{evt.title}" }
                                                if let Some(ref start) = evt.start {
                                                    div { class: "text-xs text-muted-foreground mt-0.5",
                                                        {format_ics_datetime_display(start, use_24h)}
                                                    }
                                                }
                                                if !evt.location.is_empty() {
                                                    div { class: "text-xs text-muted-foreground flex items-center gap-1 mt-0.5",
                                                        MapPinIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                        span { "{evt.location}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Destination Selector (Create mode only)
                    if !*is_edit_mode.read() {
                        div { class: "space-y-2",
                            label { class: "block text-sm font-medium", "Destination" }
                            div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                                button {
                                    r#type: "button",
                                    class: if matches!(*destination.read(), PublishDestination::Public) {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-primary text-primary-foreground text-left transition"
                                    } else {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-muted hover:bg-accent text-left transition"
                                    },
                                    onclick: move |_| destination.set(PublishDestination::Public),
                                    div { class: "inline-flex items-center gap-1.5",
                                        GlobeIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        "Public Relays"
                                    }
                                    div { class: "text-[11px] opacity-80 font-normal", "Discoverable on Nostr" }
                                }
                                button {
                                    r#type: "button",
                                    class: if matches!(*destination.read(), PublishDestination::Nip29 { .. }) {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-primary text-primary-foreground text-left transition"
                                    } else {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-muted hover:bg-accent text-left transition disabled:opacity-50"
                                    },
                                    disabled: my_nip29_groups.read().is_empty(),
                                    onclick: move |_| {
                                        if let Some(first) = my_nip29_groups.read().first() {
                                            destination.set(PublishDestination::Nip29 {
                                                relay_url: first.relay_url.clone(),
                                                group_id: first.id.clone(),
                                            });
                                        }
                                    },
                                    div { class: "inline-flex items-center gap-1.5",
                                        UsersIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        "NIP-29 Group"
                                    }
                                    div { class: "text-[11px] opacity-80 font-normal",
                                        if my_nip29_groups.read().is_empty() {
                                            "No joined groups"
                                        } else {
                                            "Relay-scoped group"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: if is_marmot_dest {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-primary text-primary-foreground text-left transition"
                                    } else {
                                        "px-3 py-2 text-xs font-medium rounded-lg bg-muted hover:bg-accent text-left transition disabled:opacity-50"
                                    },
                                    disabled: marmot_groups.is_empty(),
                                    onclick: move |_| {
                                        if let Some(first) = marmot_groups.first() {
                                            destination.set(PublishDestination::Marmot {
                                                mls_group_id: first.mls_group_id_hex.clone(),
                                            });
                                        }
                                    },
                                    div { class: "inline-flex items-center gap-1.5",
                                        LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        "Marmot MLS Group"
                                    }
                                    div { class: "text-[11px] opacity-80 font-normal",
                                        if marmot_groups.is_empty() {
                                            "No MLS groups yet"
                                        } else {
                                            "End-to-end encrypted"
                                        }
                                    }
                                }
                            }

                            if let PublishDestination::Nip29 {
                                ref relay_url,
                                ref group_id,
                            } = *destination.read()
                            {
                                {
                                    let current_key = format!("{relay_url}|{group_id}");
                                    rsx! {
                                        select {
                                            class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                            value: "{current_key}",
                                            onchange: move |e| {
                                                let val = e.value();
                                                if let Some((r, g)) = val.split_once('|') {
                                                    destination.set(PublishDestination::Nip29 {
                                                        relay_url: r.to_string(),
                                                        group_id: g.to_string(),
                                                    });
                                                }
                                            },
                                            for grp in my_nip29_groups.read().iter() {
                                                {
                                                    let val = format!("{}|{}", grp.relay_url, grp.id);
                                                    let label = grp.name.as_deref().unwrap_or(&grp.id);
                                                    rsx! {
                                                        option { key: "{val}", value: "{val}", "{label} ({grp.relay_url})" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if let PublishDestination::Marmot { ref mls_group_id } = *destination.read() {
                                div { class: "space-y-1.5",
                                    select {
                                        class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                        value: "{mls_group_id}",
                                        onchange: move |e| {
                                            destination.set(PublishDestination::Marmot {
                                                mls_group_id: e.value(),
                                            });
                                        },
                                        for grp in marmot_groups.iter() {
                                            option {
                                                key: "{grp.mls_group_id_hex}",
                                                value: "{grp.mls_group_id_hex}",
                                                "[Encrypted] {grp.name} ({grp.member_count} members)"
                                            }
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        "Encrypted with MLS (RFC 9420). Only group members can read or RSVP to this event — it is never published to public relays."
                                    }
                                }
                            }
                        }
                    }

                    // Event Type (Time-based vs All-Day)
                    div {
                        label { class: "block text-sm font-medium mb-2", "Event Type" }
                        div { class: "flex gap-2",
                            button {
                                r#type: "button",
                                class: if *event_type.read() == EventType::TimeBased {
                                    "flex-1 py-2 px-4 bg-primary text-primary-foreground rounded-lg font-medium disabled:opacity-50"
                                } else {
                                    "flex-1 py-2 px-4 bg-muted hover:bg-accent rounded-lg font-medium transition disabled:opacity-50"
                                },
                                disabled: *is_edit_mode.read(),
                                onclick: move |_| event_type.set(EventType::TimeBased),
                                "Specific Time (31923)"
                            }
                            button {
                                r#type: "button",
                                class: if *event_type.read() == EventType::DateBased {
                                    "flex-1 py-2 px-4 bg-primary text-primary-foreground rounded-lg font-medium disabled:opacity-50"
                                } else {
                                    "flex-1 py-2 px-4 bg-muted hover:bg-accent rounded-lg font-medium transition disabled:opacity-50"
                                },
                                disabled: *is_edit_mode.read(),
                                onclick: move |_| event_type.set(EventType::DateBased),
                                "All Day / Multi-Day (31922)"
                            }
                        }
                        if *is_edit_mode.read() {
                            p { class: "text-xs text-muted-foreground mt-1",
                                "Event kind cannot be changed when editing an existing event."
                            }
                        }
                    }

                    // Title
                    div {
                        label { class: "block text-sm font-medium mb-2", "Event Title *" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-3 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden transition",
                            placeholder: "What's happening?",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    // Schedule (Start/End Dates & Times + Searchable IANA Timezone)
                    div { class: "space-y-3 p-4 rounded-xl border border-border bg-card/50",
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            div {
                                label { class: "block text-xs font-medium text-muted-foreground mb-1", "Start Date" }
                                input {
                                    r#type: "date",
                                    class: "w-full px-3 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                    value: "{start_date}",
                                    oninput: move |e| start_date.set(e.value()),
                                }
                            }
                            if *event_type.read() == EventType::TimeBased {
                                div {
                                    label { class: "block text-xs font-medium text-muted-foreground mb-1", "Start Time" }
                                    input {
                                        r#type: "time",
                                        class: "w-full px-3 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                        value: "{start_time}",
                                        oninput: move |e| start_time.set(e.value()),
                                    }
                                }
                            }
                            div {
                                label { class: "block text-xs font-medium text-muted-foreground mb-1",
                                    if *event_type.read() == EventType::DateBased {
                                        "End Date (inclusive)"
                                    } else {
                                        "End Date"
                                    }
                                }
                                input {
                                    r#type: "date",
                                    class: "w-full px-3 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                    value: "{end_date}",
                                    oninput: move |e| {
                                        end_manually_set.set(true);
                                        end_date.set(e.value());
                                    },
                                }
                            }
                            if *event_type.read() == EventType::TimeBased {
                                div {
                                    label { class: "block text-xs font-medium text-muted-foreground mb-1", "End Time" }
                                    input {
                                        r#type: "time",
                                        class: "w-full px-3 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                        value: "{end_time}",
                                        oninput: move |e| {
                                            end_manually_set.set(true);
                                            end_time.set(e.value());
                                        },
                                    }
                                }
                            }
                        }

                        // Searchable IANA Timezone Picker
                        if *event_type.read() == EventType::TimeBased {
                            div { class: "space-y-2 pt-1",
                                div { class: "flex items-center justify-between",
                                    label { class: "text-xs font-medium text-muted-foreground", "Timezone (IANA)" }
                                    button {
                                        r#type: "button",
                                        class: "text-xs text-primary hover:underline",
                                        onclick: move |_| {
                                            let next = !*show_end_tz.read();
                                            show_end_tz.set(next);
                                            if !next {
                                                end_timezone.set(String::new());
                                            }
                                        },
                                        if *show_end_tz.read() {
                                            "Same end timezone"
                                        } else {
                                            "+ Different end timezone"
                                        }
                                    }
                                }
                                div { class: "relative",
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                        placeholder: "Search timezone (e.g., America/New_York, Europe/Berlin)",
                                        value: "{timezone}",
                                        onfocus: move |_| show_tz_dropdown.set(true),
                                        oninput: move |e| {
                                            let v = e.value();
                                            timezone.set(v.clone());
                                            tz_search.set(v);
                                            show_tz_dropdown.set(true);
                                        },
                                        onfocusout: move |_| {
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(180).await;
                                                show_tz_dropdown.set(false);
                                            });
                                        },
                                    }
                                    if *show_tz_dropdown.read() && !tz_matches.is_empty() {
                                        div { class: "absolute left-0 right-0 top-full mt-1 z-50 bg-background border border-border rounded-lg shadow-lg max-h-48 overflow-y-auto scrollbar-styled",
                                            for tz_name in tz_matches {
                                                button {
                                                    key: "tz-{tz_name}",
                                                    r#type: "button",
                                                    class: "w-full text-left px-3 py-2 text-xs hover:bg-accent border-b border-border/50 last:border-b-0",
                                                    onmousedown: move |e| e.prevent_default(),
                                                    onclick: move |_| {
                                                        timezone.set(tz_name.to_string());
                                                        tz_search.set(String::new());
                                                        show_tz_dropdown.set(false);
                                                    },
                                                    "{tz_name}"
                                                }
                                            }
                                        }
                                    }
                                }
                                if *show_end_tz.read() {
                                    div { class: "relative",
                                        label { class: "block text-xs font-medium text-muted-foreground mb-1", "End Timezone (end_tzid)" }
                                        input {
                                            r#type: "text",
                                            class: "w-full px-3 py-2 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                            placeholder: "e.g., Europe/London",
                                            value: "{end_timezone}",
                                            onfocus: move |_| show_end_tz_dropdown.set(true),
                                            oninput: move |e| {
                                                let v = e.value();
                                                end_timezone.set(v.clone());
                                                end_tz_search.set(v);
                                                show_end_tz_dropdown.set(true);
                                            },
                                            onfocusout: move |_| {
                                                spawn(async move {
                                                    crate::platform::timer::sleep_ms(180).await;
                                                    show_end_tz_dropdown.set(false);
                                                });
                                            },
                                        }
                                        if *show_end_tz_dropdown.read() && !end_tz_matches.is_empty() {
                                            div { class: "absolute left-0 right-0 top-full mt-1 z-50 bg-background border border-border rounded-lg shadow-lg max-h-48 overflow-y-auto scrollbar-styled",
                                                for tz_name in end_tz_matches {
                                                    button {
                                                        key: "etz-{tz_name}",
                                                        r#type: "button",
                                                        class: "w-full text-left px-3 py-2 text-xs hover:bg-accent border-b border-border/50 last:border-b-0",
                                                        onmousedown: move |e| e.prevent_default(),
                                                        onclick: move |_| {
                                                            end_timezone.set(tz_name.to_string());
                                                            end_tz_search.set(String::new());
                                                            show_end_tz_dropdown.set(false);
                                                        },
                                                        "{tz_name}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(ref preview) = *time_preview.read() {
                                    p { class: "text-xs text-muted-foreground",
                                        "Your local time preview: "
                                        span { class: "font-medium text-foreground", "{preview}" }
                                    }
                                }
                            }
                        }

                        // Optional Repeat Series (Create mode only)
                        if !*is_edit_mode.read() {
                            div { class: "pt-2 border-t border-border/60 flex flex-wrap items-center gap-3",
                                label { class: "text-xs font-medium text-muted-foreground", "Repeat series" }
                                select {
                                    class: "px-2.5 py-1.5 text-xs bg-muted rounded-lg border border-border",
                                    value: "{repeat_freq.read().as_str()}",
                                    onchange: move |e| repeat_freq.set(RepeatFrequency::from_str(&e.value())),
                                    option { value: "none", "Does not repeat" }
                                    option { value: "daily", "Daily" }
                                    option { value: "weekly", "Weekly" }
                                    option { value: "monthly", "Monthly" }
                                }
                                if *repeat_freq.read() != RepeatFrequency::None {
                                    div { class: "flex items-center gap-1.5 text-xs",
                                        span { class: "text-muted-foreground", "Occurrences:" }
                                        input {
                                            r#type: "number",
                                            min: "2",
                                            max: "12",
                                            class: "w-16 px-2 py-1 text-xs bg-muted rounded-lg border border-border",
                                            value: "{repeat_count}",
                                            oninput: move |e| {
                                                if let Ok(v) = e.value().parse::<u32>() {
                                                    repeat_count.set(v.clamp(2, 12));
                                                }
                                            },
                                        }
                                        span { class: "text-[11px] text-muted-foreground", "(max 12)" }
                                    }
                                }
                            }
                        }
                    }

                    // Location + Interactive MapCanvas Pin Picker
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between",
                            label { class: "block text-sm font-medium", "Location" }
                            button {
                                r#type: "button",
                                class: "text-xs text-primary hover:underline",
                                onclick: move |_| {
                                    let next = !*show_map_picker.read();
                                    show_map_picker.set(next);
                                },
                                if *show_map_picker.read() {
                                    "Hide Map Pin"
                                } else if selected_point.read().is_some() {
                                    "Edit Map Pin"
                                } else {
                                    span { class: "inline-flex items-center gap-1",
                                        MapPinIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Pin on Map"
                                    }
                                }
                            }
                        }
                        div { class: "relative",
                            div { class: "flex gap-2",
                                input {
                                    r#type: "text",
                                    class: "flex-1 px-4 py-3 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden transition",
                                    placeholder: "Address, venue, or online meeting link",
                                    value: "{location}",
                                    oninput: move |e| {
                                        let val = e.value();
                                        location.set(val.clone());
                                        if val.trim().len() >= 3
                                            && !val.trim().starts_with("http")
                                            && !crate::platform::http::is_full_proxy_active()
                                        {
                                            show_location_dropdown.set(true);
                                            let stamp = loc_guard.bump();
                                            let query = val.trim().to_string();
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(300).await;
                                                if loc_guard.is_stale(stamp) {
                                                    return;
                                                }
                                                match geocoding::geocode_suggestions(&query, 8).await {
                                                    Ok(results) if !loc_guard.is_stale(stamp) => {
                                                        location_suggestions.set(results);
                                                    }
                                                    _ if !loc_guard.is_stale(stamp) => {
                                                        location_suggestions.set(Vec::new());
                                                    }
                                                    _ => {}
                                                }
                                            });
                                        } else {
                                            show_location_dropdown.set(false);
                                            location_suggestions.set(Vec::new());
                                        }
                                    },
                                    onfocusout: move |_| {
                                        spawn(async move {
                                            crate::platform::timer::sleep_ms(200).await;
                                            show_location_dropdown.set(false);
                                        });
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-3 bg-muted hover:bg-accent rounded-lg transition font-medium",
                                    title: "Add another location",
                                    onclick: add_location,
                                    "+"
                                }
                            }
                            if *show_location_dropdown.read() && !location_suggestions.read().is_empty() {
                                div { class: "absolute left-0 right-0 top-full mt-1 z-50 bg-background border border-border rounded-lg shadow-lg max-h-60 overflow-y-auto scrollbar-styled",
                                    for (idx, suggestion) in location_suggestions.read().iter().enumerate() {
                                        {
                                            let display = suggestion.display_name.clone();
                                            let point = Point::new(suggestion.lat, suggestion.lon);
                                            rsx! {
                                                button {
                                                    key: "{idx}-{display}",
                                                    r#type: "button",
                                                    class: "w-full text-left px-4 py-2.5 hover:bg-accent transition text-sm border-b border-border last:border-b-0",
                                                    onmousedown: move |e| e.prevent_default(),
                                                    onclick: {
                                                        let display = display.clone();
                                                        move |_| {
                                                            if let Some(pt) = point {
                                                                selected_point.set(Some(pt));
                                                                map_handle.set_pin(Some(pt));
                                                            }
                                                            location.set(display.clone());
                                                            show_location_dropdown.set(false);
                                                            location_suggestions.set(Vec::new());
                                                        }
                                                    },
                                                    "{display}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if !locations.read().is_empty() {
                            div { class: "flex flex-wrap gap-2",
                                for (idx, loc) in locations.read().iter().enumerate() {
                                    div {
                                        key: "{idx}-{loc}",
                                        class: "flex items-center gap-2 px-3 py-1 bg-muted rounded-full text-xs",
                                        span { "{loc}" }
                                        button {
                                            r#type: "button",
                                            class: "hover:text-red-500 transition",
                                            onclick: move |_| remove_location(idx),
                                            "×"
                                        }
                                    }
                                }
                            }
                        }

                        // Selected coordinate badge & quick actions
                        if let Some(pt) = *selected_point.read() {
                            div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded bg-muted font-mono",
                                    MapPinIcon { class: "w-3 h-3 text-primary".to_string() }
                                    "{pt.lat:.5}, {pt.lon:.5}"
                                }
                                if !crate::platform::http::is_full_proxy_active() {
                                    button {
                                        r#type: "button",
                                        class: "text-primary hover:underline disabled:opacity-50",
                                        disabled: *reverse_geo_busy.read(),
                                        onclick: move |_| {
                                            reverse_geo_busy.set(true);
                                            spawn(async move {
                                                if let Ok(Some(addr)) =
                                                    geocoding::reverse_geocode_city(pt.lat, pt.lon).await
                                                {
                                                    let label = [addr.city, addr.state, addr.country]
                                                        .into_iter()
                                                        .flatten()
                                                        .filter(|s| !s.is_empty())
                                                        .collect::<Vec<_>>()
                                                        .join(", ");
                                                    if !label.is_empty() {
                                                        location.set(label);
                                                    }
                                                }
                                                reverse_geo_busy.set(false);
                                            });
                                        },
                                        if *reverse_geo_busy.read() {
                                            "Looking up…"
                                        } else {
                                            "Fill city from pin"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "text-destructive hover:underline",
                                    onclick: move |_| {
                                        selected_point.set(None);
                                        map_handle.set_pin(None);
                                    },
                                    "Clear pin"
                                }
                            }
                        }

                        // Interactive MapCanvas Click-to-Pin Picker
                        if *show_map_picker.read() {
                            {
                                let center = selected_point
                                    .read()
                                    .unwrap_or_else(|| Point::new(20.0, 0.0).unwrap());
                                let zoom = if selected_point.read().is_some() { 14 } else { 2 };
                                rsx! {
                                    div { class: "space-y-1.5",
                                        p { class: "text-xs text-muted-foreground",
                                            "Click anywhere on the map to set the event's geographic pin (NIP-52 geohash tags)."
                                        }
                                        div { class: "relative isolate h-56 rounded-xl overflow-hidden border border-border",
                                            MapCanvas {
                                                handle: map_handle,
                                                center,
                                                zoom,
                                                interactive: true,
                                                on_event: move |e| match e {
                                                    MapJsEvent::Ready { .. } => {
                                                        map_handle.set_pin(*selected_point.peek());
                                                    }
                                                    MapJsEvent::Click(pt) => {
                                                        selected_point.set(Some(pt));
                                                        map_handle.set_pin(Some(pt));
                                                    }
                                                    _ => {}
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Summary & Details
                    div {
                        label { class: "block text-sm font-medium mb-2", "Summary" }
                        textarea {
                            class: "w-full px-4 py-3 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden transition resize-none",
                            rows: "2",
                            placeholder: "Short tagline shown on event cards",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Details" }
                        textarea {
                            class: "w-full px-4 py-3 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden transition resize-none",
                            rows: "5",
                            placeholder: "Full event description (markdown supported)",
                            value: "{content}",
                            oninput: move |e| content.set(e.value()),
                        }
                    }

                    // Cover Image (Public & NIP-29 events)
                    if !is_marmot_dest {
                        div {
                            label { class: "block text-sm font-medium mb-2", "Cover Image" }
                            MediaUploader {
                                accept: "image/*",
                                on_upload: move |url: String| {
                                    image_url.set(url);
                                },
                                button_label: "Upload Event Image".to_string(),
                                show_server_selector: true,
                            }
                            if !image_url.read().is_empty() {
                                div { class: "mt-3 relative inline-block",
                                    img {
                                        src: "{image_url}",
                                        alt: "Event cover",
                                        class: "max-h-40 rounded-lg object-cover",
                                    }
                                    button {
                                        r#type: "button",
                                        class: "absolute top-2 right-2 px-2 py-1 bg-red-500/80 text-white text-xs rounded hover:bg-red-600 transition",
                                        onclick: move |_| image_url.set(String::new()),
                                        "Remove"
                                    }
                                }
                            }
                        }

                        // Participants
                        div {
                            label { class: "block text-sm font-medium mb-1", "Participants & Speakers" }
                            p { class: "text-xs text-muted-foreground mb-2",
                                "Tag co-hosts, speakers, or invited guests — they'll see an invite in their Notifications."
                            }
                            div { class: "relative mb-2",
                                div { class: "flex gap-2",
                                    input {
                                        r#type: "text",
                                        class: "flex-1 px-4 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden transition text-sm",
                                        placeholder: "Search by name or paste npub",
                                        value: "{participant_input}",
                                        oninput: move |e| {
                                            let val = e.value();
                                            participant_input.set(val.clone());
                                            show_participant_dropdown.set(val.trim().chars().count() >= 2);
                                        },
                                        onkeydown: move |e| {
                                            if e.key() == Key::Enter {
                                                e.prevent_default();
                                                show_participant_dropdown.set(false);
                                                do_add_participant();
                                            }
                                        },
                                        onfocusout: move |_| {
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(200).await;
                                                show_participant_dropdown.set(false);
                                            });
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 bg-accent hover:bg-accent/80 rounded-lg text-sm font-medium transition",
                                        onclick: add_participant,
                                        "Add"
                                    }
                                }
                                if *show_participant_dropdown.read() && !participant_results.is_empty() {
                                    div { class: "absolute left-0 right-0 top-full mt-1 z-50 bg-background border border-border rounded-lg shadow-lg max-h-60 overflow-y-auto scrollbar-styled",
                                        for result in participant_results.iter() {
                                            {
                                                let pubkey_hex = result.pubkey.to_hex();
                                                let display = result.get_display_name();
                                                let username = result.get_username();
                                                let picture = result.picture.clone();
                                                let is_contact = result.is_contact;
                                                let initial = display
                                                    .chars()
                                                    .next()
                                                    .unwrap_or('?')
                                                    .to_uppercase()
                                                    .to_string();
                                                rsx! {
                                                    button {
                                                        key: "{pubkey_hex}",
                                                        r#type: "button",
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition flex items-center gap-3 border-b border-border last:border-b-0",
                                                        onmousedown: move |e| e.prevent_default(),
                                                        onclick: {
                                                            let pubkey_hex = pubkey_hex.clone();
                                                            let display = display.clone();
                                                            move |_| {
                                                                let mut parts = participants.read().clone();
                                                                if parts.iter().any(|(pk, _, _)| pk == &pubkey_hex) {
                                                                    error_message.set(Some("Participant already added".to_string()));
                                                                } else {
                                                                    parts.push((pubkey_hex.clone(), display.clone(), "participant".to_string()));
                                                                    participants.set(parts);
                                                                    error_message.set(None);
                                                                }
                                                                participant_input.set(String::new());
                                                                show_participant_dropdown.set(false);
                                                            }
                                                        },
                                                        if let Some(ref pic) = picture.as_ref().filter(|u| is_valid_http_url(u)) {
                                                            img {
                                                                src: "{pic}",
                                                                alt: "{display}",
                                                                class: "w-8 h-8 rounded-full object-cover",
                                                            }
                                                        } else {
                                                            div { class: "w-8 h-8 rounded-full bg-primary/20 flex items-center justify-center text-sm font-medium",
                                                                "{initial}"
                                                            }
                                                        }
                                                        div { class: "flex-1 min-w-0",
                                                            div { class: "text-sm font-medium truncate", "{display}" }
                                                            if let Some(ref uname) = username {
                                                                div { class: "text-xs text-muted-foreground truncate", "@{uname}" }
                                                            }
                                                        }
                                                        if is_contact {
                                                            span { class: "text-xs bg-primary/10 text-primary px-2 py-0.5 rounded-full", "Following" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !participants.read().is_empty() {
                                div { class: "space-y-2",
                                    for (pubkey, display, role) in participants.read().iter() {
                                        div {
                                            class: "flex items-center gap-2 p-2 bg-muted/50 rounded-lg",
                                            key: "{pubkey}",
                                            div { class: "flex-1 min-w-0",
                                                div { class: "text-sm font-medium truncate", "{display}" }
                                                div { class: "text-xs text-muted-foreground", "{role}" }
                                            }
                                            select {
                                                class: "px-2 py-1 text-xs bg-background border border-border rounded",
                                                value: "{role}",
                                                onchange: {
                                                    let pubkey = pubkey.clone();
                                                    move |e: Event<FormData>| {
                                                        let new_role = e.value();
                                                        if !VALID_ROLES.contains(&new_role.as_str()) {
                                                            return;
                                                        }
                                                        let mut parts = participants.read().clone();
                                                        if let Some(p) = parts.iter_mut().find(|(pk, _, _)| pk == &pubkey) {
                                                            p.2 = new_role;
                                                        }
                                                        participants.set(parts);
                                                    }
                                                },
                                                option { value: "participant", "Participant" }
                                                option { value: "speaker", "Speaker" }
                                                option { value: "organizer", "Organizer" }
                                                option { value: "moderator", "Moderator" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "p-1 text-red-500 hover:text-red-600 inline-flex items-center justify-center",
                                                aria_label: "Remove participant",
                                                onclick: {
                                                    let pubkey_for_remove = pubkey.clone();
                                                    move |_| remove_participant(pubkey_for_remove.clone())
                                                },
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Hashtags
                        div {
                            label { class: "block text-sm font-medium mb-2", "Hashtags" }
                            input {
                                r#type: "text",
                                class: "w-full px-4 py-2.5 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm",
                                placeholder: "conference, meetup, bitcoin (comma or space separated)",
                                value: "{hashtags_input}",
                                oninput: move |e| hashtags_input.set(e.value()),
                            }
                        }

                        // Add to My 31924 Calendars (when user owns calendars)
                        if !my_calendars.read().is_empty() && !*is_edit_mode.read() {
                            div { class: "space-y-2",
                                label { class: "block text-sm font-medium", "Add to Calendar Collections (31924)" }
                                div { class: "flex flex-wrap gap-2",
                                    for cal in my_calendars.read().iter() {
                                        {
                                            let d_tag = cal.d_tag.clone();
                                            let checked = selected_calendar_d_tags.read().contains(&d_tag);
                                            rsx! {
                                                button {
                                                    key: "mycal-{d_tag}",
                                                    r#type: "button",
                                                    class: if checked {
                                                        "px-3 py-1.5 text-xs rounded-full bg-primary text-primary-foreground font-medium"
                                                    } else {
                                                        "px-3 py-1.5 text-xs rounded-full bg-muted hover:bg-accent text-foreground"
                                                    },
                                                    onclick: move |_| {
                                                        let mut cur = selected_calendar_d_tags.read().clone();
                                                        if let Some(pos) = cur.iter().position(|x| x == &d_tag) {
                                                            cur.remove(pos);
                                                        } else {
                                                            cur.push(d_tag.clone());
                                                        }
                                                        selected_calendar_d_tags.set(cur);
                                                    },
                                                    if checked {
                                                        span { class: "inline-flex items-center gap-1",
                                                            CheckIcon { class: "w-3 h-3".to_string() }
                                                            "{cal.title}"
                                                        }
                                                    } else {
                                                        "+ {cal.title}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Collapsible Advanced & Ecosystem Links
                        div { class: "rounded-2xl border border-border bg-card overflow-hidden",
                            button {
                                r#type: "button",
                                class: "w-full px-4 py-3.5 flex items-center justify-between text-sm font-semibold hover:bg-accent/50 transition cursor-pointer",
                                onclick: move |_| {
                                    let next = !*show_advanced.read();
                                    show_advanced.set(next);
                                },
                                span { "Venue Details, Capacity & Ecosystem Links" }
                                if *show_advanced.read() {
                                    ChevronUpIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                }
                            }
                            if *show_advanced.read() {
                                div { class: "p-4 pt-2 border-t border-border space-y-4",
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                        div {
                                            label { class: "block text-xs font-medium text-muted-foreground mb-1", "Venue Name" }
                                            input {
                                                r#type: "text",
                                                class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                                placeholder: "e.g., Bitcoin Park",
                                                value: "{venue_name}",
                                                oninput: move |e| venue_name.set(e.value()),
                                            }
                                        }
                                        div {
                                            label { class: "block text-xs font-medium text-muted-foreground mb-1", "Attendee Capacity (rsvp_limit)" }
                                            input {
                                                r#type: "number",
                                                min: "1",
                                                class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                                placeholder: "Unlimited",
                                                value: "{rsvp_limit_input}",
                                                oninput: move |e| rsvp_limit_input.set(e.value()),
                                            }
                                        }
                                    }
                                    div {
                                        label { class: "block text-xs font-medium text-muted-foreground mb-1", "Location Notes / Access Info" }
                                        input {
                                            r#type: "text",
                                            class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                            placeholder: "e.g., Ring bell #4, 2nd floor studio",
                                            value: "{location_clarification}",
                                            oninput: move |e| location_clarification.set(e.value()),
                                        }
                                    }
                                    div {
                                        label { class: "block text-xs font-medium text-muted-foreground mb-1", "External Website / Registration URL" }
                                        input {
                                            r#type: "url",
                                            class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                            placeholder: "https://...",
                                            value: "{external_url}",
                                            oninput: move |e| external_url.set(e.value()),
                                        }
                                    }
                                    div {
                                        label { class: "block text-xs font-medium text-muted-foreground mb-1", "Reference Links (r tags, one per line)" }
                                        textarea {
                                            class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border resize-none",
                                            rows: "2",
                                            placeholder: "https://slides.example.com\nhttps://schedule.example.com",
                                            value: "{references_input}",
                                            oninput: move |e| references_input.set(e.value()),
                                        }
                                    }

                                    // Place (37515) link — only surfaced when `places` feature is enabled
                                    {
                                        #[cfg(feature = "places")]
                                        {
                                            rsx! {
                                                div { class: "space-y-1.5",
                                                    label { class: "block text-xs font-medium text-muted-foreground", "Link a Nostr Place (Kind 37515)" }
                                                    input {
                                                        r#type: "text",
                                                        class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                                        placeholder: "Paste naddr1... or 37515:<pubkey>:<d-tag>",
                                                        value: "{place_ref_input}",
                                                        oninput: move |e| place_ref_input.set(e.value()),
                                                    }
                                                    if !nearby_places.read().is_empty() {
                                                        div { class: "flex flex-wrap gap-1.5 pt-1",
                                                            span { class: "text-[11px] text-muted-foreground self-center", "Nearby:" }
                                                            for pl in nearby_places.read().iter() {
                                                                {
                                                                    let coord = format!("37515:{}:{}", pl.pubkey, pl.d_tag);
                                                                    let pl_name = pl.name.clone();
                                                                    let pt = pl.point();
                                                                    rsx! {
                                                                        button {
                                                                            key: "npl-{pl.id}",
                                                                            r#type: "button",
                                                                            class: "px-2 py-0.5 text-[11px] rounded-full bg-muted hover:bg-accent border border-border",
                                                                            onclick: move |_| {
                                                                                place_ref_input.set(coord.clone());
                                                                                if venue_name.peek().is_empty() {
                                                                                    venue_name.set(pl_name.clone());
                                                                                }
                                                                                selected_point.set(Some(pt));
                                                                            },
                                                                            span { class: "inline-flex items-center gap-1",
                                                                                MapPinIcon { class: "w-3 h-3 text-primary".to_string() }
                                                                                "{pl.name}"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "places"))]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    // Live Nest / Meeting Space (30312/30313) — only surfaced when `nests` feature is enabled
                                    {
                                        #[cfg(feature = "nests")]
                                        {
                                            rsx! {
                                                div {
                                                    label { class: "block text-xs font-medium text-muted-foreground mb-1", "Link a Live Nest / Meeting (30312 / 30313)" }
                                                    input {
                                                        r#type: "text",
                                                        class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                                        placeholder: "Paste naddr1... or 30312:<pubkey>:<d-tag>",
                                                        value: "{live_ref_input}",
                                                        oninput: move |e| live_ref_input.set(e.value()),
                                                    }
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "nests"))]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    // NIP-75 Zap Goal
                                    div {
                                        label { class: "block text-xs font-medium text-muted-foreground mb-1", "Link a NIP-75 Zap Goal (event ID or coordinate)" }
                                        input {
                                            r#type: "text",
                                            class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border",
                                            placeholder: "Optional Zap Goal event ID",
                                            value: "{zap_goal_input}",
                                            oninput: move |e| zap_goal_input.set(e.value()),
                                        }
                                    }
                                }
                            }
                        }
                    }
            }
        }
        if *show_discard.read() {
            DraftDiscardModal {
                on_save: move |_| {
                    show_discard.set(false);
                    nav.go_back();
                },
                on_discard: move |_| {
                    if let Some(pk) = auth_store::get_pubkey() {
                        calendar_draft_store::clear_calendar_draft(&pk);
                    }
                    show_discard.set(false);
                    nav.go_back();
                },
                on_continue: move |_| {
                    show_discard.set(false);
                },
            }
        }
    }
}
