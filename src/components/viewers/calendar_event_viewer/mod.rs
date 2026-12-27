//! Event Detail Page (`CalendarEventViewer`)
//!
//! Comprehensive viewer for NIP-52 calendar events (`31922`/`31923`) and NIP-53
//! meeting spaces/rooms (`30312`/`30313`), built on `ViewerShell`, `ActionMenuPanel`,
//! `AuthorHeader`, `MiniMap`, `ExternalNavMenu`, and pure `calendar_time`.

use nostrblue_protocol::CompactSortExt;
mod details;
mod discussion;
mod modals;
mod rsvp;

use super::ViewerShell;
use crate::components::icons::{
    BookmarkIcon, CalendarDaysIcon, ClockOutlineIcon, Repeat2Icon, ZapIcon,
};
use crate::components::ZapModal;
use crate::hooks::use_relay_subscription_opts;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::calendar_store::{
    self, Calendar as Nip52Calendar, CalendarEventComment, CalendarRsvp, FreeBusy, RsvpStatus,
    UnifiedEvent,
};
use crate::stores::nostr_client::{self, is_following_cached, HAS_SIGNER};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, bookmarks, profiles};
use crate::utils::calendar_time;
use crate::utils::ics;
use crate::utils::nip52::{parse_calendar_rsvp, KIND_CALENDAR_RSVP};
use crate::utils::nip53::{RoomPresence, KIND_ROOM_PRESENCE};
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use details::{LinkedPlaceInfo, LocationAndAboutSection};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use discussion::{BottomTab, EventDiscussionTabs};
use modals::{
    fetch_parent_space_url, AddToCalendarModal, CancelOrDeleteModal, OrganizerUpdateModal,
    ShareInviteModal,
};
use nostr::nips::nip19::ToBech32;
use nostr::types::time::Timestamp;
use nostr_sdk::prelude::{Event as NostrEvent, Filter, Kind, PublicKey};
use nostrblue_protocol::places::{Bounds, Point};
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};
use rsvp::{AttendeeTab, AttendeesWall, RsvpCard};
use std::collections::{HashMap, HashSet};

#[component]
pub fn CalendarEventViewer(naddr: String, from: Option<String>) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;

    let mut event = use_signal(|| None::<UnifiedEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut rsvp_status = use_signal(|| None::<RsvpStatus>);
    let mut rsvp_note = use_signal(String::new);
    let mut rsvp_free_busy = use_signal(|| FreeBusy::Busy);
    let mut show_rsvp_options = use_signal(|| false);
    let mut rsvp_loading = use_signal(|| false);
    let mut rsvp_by_pubkey = use_signal(HashMap::<String, CalendarRsvp>::new);
    let mut attendee_tab = use_signal(|| AttendeeTab::Going);

    let mut room_presence = use_signal(Vec::<RoomPresence>::new);
    let mut parent_space_url = use_signal(|| None::<String>);
    let mut containing_calendars = use_signal(Vec::<Nip52Calendar>::new);
    #[cfg(feature = "places")]
    let mut linked_place = use_signal(|| None::<(crate::services::places::Place, String)>);

    let mut comments = use_signal(Vec::<CalendarEventComment>::new);
    let mut comments_loading = use_signal(|| false);
    let mut comment_input = use_signal(String::new);
    let mut comment_posting = use_signal(|| false);
    let mut comment_error = use_signal(|| None::<String>);
    let mut recap_notes = use_signal(Vec::<NostrEvent>::new);
    let mut recap_loaded = use_signal(|| false);
    let mut bottom_tab = use_signal(|| BottomTab::Discussion);

    let mut is_menu_open = use_signal(|| false);
    let mut is_broadcasting = use_signal(|| false);
    let mut repost_busy = use_signal(|| false);
    let mut save_busy = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_add_to_cal_modal = use_signal(|| false);
    let mut show_cancel_delete_modal = use_signal(|| false);
    let mut show_org_update_modal = use_signal(|| false);

    let load_guard = use_stale_guard();
    let recap_guard = use_stale_guard();
    let mut seen_rsvp_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);
    let mut seen_comment_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);
    let mut seen_presence_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);

    let back_route = match from.as_deref() {
        Some("calendar") => Route::Calendar {},
        _ => Route::Events {},
    };
    let back_label = match from.as_deref() {
        Some("calendar") => "Calendar",
        _ => "Events",
    };

    // Fetch event + RSVPs + comments + calendars + optional linked place (stale-guarded on `naddr` changes).
    let client_init = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&naddr, &client_init),
        move |(naddr_val, initialized): (String, bool)| {
            if !initialized {
                return;
            }
            let stamp = load_guard.bump();
            recap_guard.bump();
            loading.set(true);
            error.set(None);
            event.set(None);
            rsvp_by_pubkey.set(HashMap::new());
            rsvp_status.set(None);
            rsvp_note.set(String::new());
            rsvp_free_busy.set(FreeBusy::Busy);
            show_rsvp_options.set(false);
            attendee_tab.set(AttendeeTab::Going);
            room_presence.set(Vec::new());
            parent_space_url.set(None);
            comments.set(Vec::new());
            comments_loading.set(false);
            comment_input.set(String::new());
            comment_error.set(None);
            containing_calendars.set(Vec::new());
            recap_notes.set(Vec::new());
            recap_loaded.set(false);
            bottom_tab.set(BottomTab::Discussion);
            seen_rsvp_ids.write().clear();
            seen_comment_ids.write().clear();
            seen_presence_ids.write().clear();
            #[cfg(feature = "places")]
            linked_place.set(None);

            spawn(async move {
                match calendar_store::fetch_unified_event_by_naddr(&naddr_val).await {
                    Ok(Some(unified_event)) => {
                        if load_guard.is_stale(stamp) {
                            return;
                        }
                        let coord = unified_event.coordinate().to_string();
                        profiles::queue_profile_request(unified_event.pubkey().to_string());
                        if let UnifiedEvent::Calendar(ref cal_ev) = unified_event {
                            for p in &cal_ev.participants {
                                profiles::queue_profile_request(p.pubkey.clone());
                            }
                        }
                        event.set(Some(unified_event.clone()));
                        loading.set(false);

                        #[allow(unused_variables)]
                        if let UnifiedEvent::Calendar(ref cal) = unified_event {
                            comments_loading.set(true);
                            let (rsvp_res, comment_res, cals_res) = futures::join!(
                                calendar_store::fetch_event_rsvps(&coord),
                                calendar_store::fetch_event_comments(&coord),
                                calendar_store::fetch_calendars_containing_event(&coord),
                            );
                            if load_guard.is_stale(stamp) {
                                return;
                            }
                            if let Ok(rsvps) = rsvp_res {
                                let mut by_pk = HashMap::with_capacity(rsvps.len());
                                for r in rsvps {
                                    profiles::queue_profile_request(r.pubkey.clone());
                                    if let Ok(eid) = nostr::event::EventId::from_hex(&r.event_id) {
                                        seen_rsvp_ids.write().insert(eid);
                                    }
                                    by_pk.insert(r.pubkey.clone(), r);
                                }
                                let my_pk = auth_store::get_pubkey();
                                let fetched_mine =
                                    my_pk.as_deref().and_then(|pk| by_pk.get(pk).cloned());
                                rsvp_by_pubkey.set(by_pk);
                                if let Some(mine) =
                                    calendar_store::get_my_rsvp(&coord).or(fetched_mine)
                                {
                                    rsvp_status.set(Some(mine.status));
                                    rsvp_note.set(mine.note);
                                    rsvp_free_busy.set(mine.free_busy);
                                }
                            } else if let Some(mine) = calendar_store::get_my_rsvp(&coord) {
                                rsvp_status.set(Some(mine.status));
                                rsvp_note.set(mine.note);
                                rsvp_free_busy.set(mine.free_busy);
                            }
                            match comment_res {
                                Ok(list) => {
                                    {
                                        let mut seen = seen_comment_ids.write();
                                        for c in &list {
                                            profiles::queue_profile_request(c.pubkey.clone());
                                            if let Ok(eid) =
                                                nostr::event::EventId::from_hex(&c.event_id)
                                            {
                                                seen.insert(eid);
                                            }
                                        }
                                    }
                                    comments.set(list);
                                }
                                Err(_) => {
                                    comment_error.set(Some("Failed to load comments".to_string()))
                                }
                            }
                            comments_loading.set(false);
                            if let Ok(cals) = cals_res {
                                containing_calendars.set(cals);
                            }

                            // Fetch linked Kind-37515 Place if tagged.
                            #[cfg(feature = "places")]
                            if let Some(ref place_coord) = cal.place_ref {
                                let parts: Vec<&str> = place_coord.splitn(3, ':').collect();
                                if parts.len() == 3
                                    && let Ok(kind_u16) = parts[0].parse::<u16>()
                                    && let Ok(Some(raw_ev)) =
                                        nostr_client::fetch_event_by_coordinate_with_relays(
                                            kind_u16,
                                            parts[1].to_string(),
                                            parts[2].to_string(),
                                            Vec::new(),
                                        )
                                        .await
                                    && !load_guard.is_stale(stamp)
                                    && let Some(place) =
                                        crate::services::places::parse_place(&raw_ev)
                                {
                                    let pnaddr = crate::services::places::place_naddr(
                                        &place.pubkey,
                                        &place.d_tag,
                                    );
                                    linked_place.set(Some((place, pnaddr)));
                                }
                            }
                        } else {
                            let (presence_res, space_url) = futures::join!(
                                calendar_store::fetch_room_presence(&coord, 300),
                                fetch_parent_space_url(&unified_event),
                            );
                            if !load_guard.is_stale(stamp) {
                                if let Ok(p) = presence_res {
                                    for item in &p {
                                        profiles::queue_profile_request(item.pubkey.clone());
                                    }
                                    room_presence.set(p);
                                }
                                if let Some(u) = space_url {
                                    parent_space_url.set(Some(u));
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        if !load_guard.is_stale(stamp) {
                            loading.set(false);
                        }
                    }
                    Err(e) => {
                        if !load_guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                    }
                }
            });
        },
    ));

    // Lazy-load Photos & Notes recap tab when opened (stale-guarded on `naddr` & tab).
    let active_bottom_tab = *bottom_tab.read();
    let event_coord_for_recap = event.read().as_ref().map(|e| e.coordinate().to_string());
    use_effect(use_reactive(
        (&active_bottom_tab, &naddr, &event_coord_for_recap),
        move |(tab, _addr, _coord_opt)| {
            if tab != BottomTab::PhotosAndNotes || *recap_loaded.peek() {
                return;
            }
            let Some(evt) = event.peek().clone() else {
                return;
            };
            let stamp = recap_guard.bump();
            let coord = evt.coordinate().to_string();
            let primary_tag = evt.hashtags().first().map(|s| s.to_string());
            spawn(async move {
                let res =
                    calendar_store::fetch_event_recap_notes(&coord, primary_tag.as_deref(), 40)
                        .await;
                if recap_guard.is_stale(stamp) {
                    return;
                }
                if let Ok(notes) = res {
                    recap_notes.set(notes);
                }
                recap_loaded.set(true);
            });
        },
    ));

    // Live subscription for RSVPs (31925 via lowercase `#a`).
    let sub_coord = event.read().as_ref().map(|e| e.coordinate().to_string());
    let sub_coord_for_comments_filter = sub_coord.clone();
    let sub_coord_for_presence = sub_coord.clone();
    {
        let mut rsvp_status = rsvp_status;
        let mut rsvp_by_pubkey = rsvp_by_pubkey;
        let mut seen_rsvp_ids = seen_rsvp_ids;
        let my_pubkey = auth_store::get_pubkey();
        use_relay_subscription_opts(
            sub_coord.map(|coord| {
                Filter::new()
                    .kind(Kind::Custom(KIND_CALENDAR_RSVP))
                    .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_A, coord)
                    .limit(0)
            }),
            None,
            move |ev: &NostrEvent| {
                if ev.kind.as_u16() != KIND_CALENDAR_RSVP {
                    return;
                }
                if !seen_rsvp_ids.write().insert(ev.id) {
                    return;
                }
                if let Ok(rsvp) = parse_calendar_rsvp(ev) {
                    profiles::queue_profile_request(rsvp.pubkey.clone());
                    let mut map = rsvp_by_pubkey.write();
                    let should_replace = map
                        .get(&rsvp.pubkey)
                        .is_none_or(|ex| calendar_store::is_newer_rsvp(&rsvp, ex));
                    if should_replace {
                        map.insert(rsvp.pubkey.clone(), rsvp.clone());
                        if my_pubkey.as_ref() == Some(&rsvp.pubkey) {
                            rsvp_status.set(Some(rsvp.status));
                            calendar_store::cache_my_rsvp(rsvp);
                        }
                    }
                }
            },
        );
    }

    // Live subscription for NIP-22 comments (1111 via uppercase `#A`).
    {
        let mut comments = comments;
        let mut seen_comment_ids = seen_comment_ids;
        let sub_coord_for_comments = sub_coord_for_comments_filter.clone();
        use_relay_subscription_opts(
            sub_coord_for_comments_filter.map(|coord| {
                Filter::new()
                    .kind(Kind::Custom(1111))
                    .custom_tag(nostr::filter::SingleLetterTag::UPPERCASE_A, coord)
                    .limit(0)
            }),
            None,
            move |ev: &NostrEvent| {
                if ev.kind.as_u16() != 1111 {
                    return;
                }
                if !seen_comment_ids.write().insert(ev.id) {
                    return;
                }
                let Some(coord) = sub_coord_for_comments.as_ref() else {
                    return;
                };
                let targets_coord = ev.tags.iter().any(|t| {
                    t.kind() == "A" && t.content().is_some_and(|v| v == coord.as_str())
                });
                if !targets_coord {
                    return;
                }
                let ev_hex = ev.id.to_hex();
                if comments.peek().iter().any(|c| c.event_id == ev_hex) {
                    return;
                }
                profiles::queue_profile_request(ev.pubkey.to_hex());
                let is_org = ev.tags.iter().any(|t| {
                    t.kind() == "t"
                        && t.content()
                            .is_some_and(|v| v.eq_ignore_ascii_case("organizer-update"))
                });
                let comment = CalendarEventComment {
                    event_id: ev_hex,
                    pubkey: ev.pubkey.to_hex(),
                    content: ev.content.clone(),
                    created_at: ev.created_at.as_secs(),
                    is_organizer_update: is_org,
                };
                let mut cur = comments.peek().clone();
                cur.insert(0, comment);
                cur.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                comments.set(cur);
            },
        );
    }

    // Live presence for meeting spaces/rooms.
    {
        let mut room_presence = room_presence;
        let mut seen_presence_ids = seen_presence_ids;
        let presence_since = Timestamp::from(
            crate::hooks::use_pinned_since(sub_coord_for_presence.clone())
                .as_secs()
                .saturating_sub(300),
        );
        use_relay_subscription_opts(
            sub_coord_for_presence.map(|coord| {
                Filter::new()
                    .kind(Kind::Custom(KIND_ROOM_PRESENCE))
                    .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_A, coord)
                    .since(presence_since)
                    .limit(0)
            }),
            None,
            move |ev: &NostrEvent| {
                if !seen_presence_ids.write().insert(ev.id) {
                    return;
                }
                if let Ok(p) = crate::utils::nip53::parse_room_presence(ev) {
                    profiles::queue_profile_request(p.pubkey.clone());
                    let mut cur = room_presence.peek().clone();
                    if let Some(ex) = cur.iter_mut().find(|x| x.pubkey == p.pubkey) {
                        *ex = p;
                    } else {
                        cur.push(p);
                    }
                    room_presence.set(cur);
                }
            },
        );
    }

    let handle_rsvp = move |status: RsvpStatus| {
        let Some(UnifiedEvent::Calendar(cal)) = event.read().as_ref().cloned() else {
            return;
        };
        if cal.is_cancelled() {
            return;
        }
        let note_str = rsvp_note.read().trim().to_string();
        let fb = if *show_rsvp_options.read() {
            Some(*rsvp_free_busy.read())
        } else {
            None
        };
        let toast_api = toast;
        spawn(async move {
            rsvp_loading.set(true);
            let res = calendar_store::publish_rsvp_with_options(
                &cal.coordinate,
                &cal.pubkey,
                (!cal.event_id.is_empty()).then_some(cal.event_id.as_str()),
                None,
                status,
                fb,
                &note_str,
            )
            .await;
            match res {
                Ok(_) => {
                    rsvp_status.set(Some(status));
                    if let Some(my_pk) = auth_store::get_pubkey()
                        && let Some(mine) = calendar_store::get_my_rsvp(&cal.coordinate)
                    {
                        rsvp_by_pubkey.write().insert(my_pk, mine);
                    }
                    toast_api.success(
                        format!("RSVP saved: {}", status.display_name()),
                        ToastOptions::new(),
                    );
                }
                Err(e) => toast_api.error(format!("RSVP failed: {e}"), ToastOptions::new()),
            }
            rsvp_loading.set(false);
        });
    };

    let handle_comment_submit = move |_| {
        let content = comment_input.read().trim().to_string();
        if content.is_empty() {
            return;
        }
        let Some(UnifiedEvent::Calendar(cal)) = event.read().as_ref().cloned() else {
            return;
        };
        let coord = cal.coordinate.clone();
        spawn(async move {
            comment_posting.set(true);
            comment_error.set(None);
            match calendar_store::publish_event_comment(&coord, &content).await {
                Ok(ev_id) => {
                    comment_input.set(String::new());
                    if let Ok(eid) = nostr::event::EventId::from_hex(&ev_id) {
                        seen_comment_ids.write().insert(eid);
                    }
                    if let Some(my_pk) = auth_store::get_pubkey()
                        && !comments.peek().iter().any(|c| c.event_id == ev_id)
                    {
                        let optimistic = CalendarEventComment {
                            event_id: ev_id,
                            pubkey: my_pk,
                            content,
                            created_at: crate::platform::timestamp::now_secs(),
                            is_organizer_update: false,
                        };
                        let mut cur = comments.peek().clone();
                        cur.insert(0, optimistic);
                        comments.set(cur);
                    }
                }
                Err(e) => comment_error.set(Some(format!("Failed to post comment: {e}"))),
            }
            comment_posting.set(false);
        });
    };

    let evt_opt = event.read().clone();
    let header_title = evt_opt
        .as_ref()
        .map(|e| e.title().to_string())
        .unwrap_or_else(|| "Event Details".to_string());

    // Header overflow action menu (using `ActionMenuTrigger` / `ActionMenuPanel`)
    let header_actions = evt_opt.as_ref().map(|evt| {
        let is_own = auth_store::get_pubkey().as_deref() == Some(evt.pubkey());
        let is_logged_in = auth_store::AUTH_STATE.read().is_authenticated;
        let is_calendar = evt.is_calendar_event();
        let naddr_val = evt.naddr().to_string();
        let coord_val = evt.coordinate().to_string();
        let cal_opt = match evt {
            UnifiedEvent::Calendar(c) => Some(c.clone()),
            UnifiedEvent::Live(_) => None,
        };
        rsx! {
            div { class: "relative flex items-center gap-1",
                ActionMenuTrigger {
                    label: "Event actions".to_string(),
                    is_open: is_menu_open,
                }
                if *is_menu_open.read() {
                    ActionMenuPanel {
                        label: "Event actions".to_string(),
                        is_open: is_menu_open,
                        if is_own && is_calendar {
                            Link {
                                to: Route::CalendarEventNew {
                                    edit_naddr: Some(naddr_val.clone()),
                                    g: None,
                                    date: None,
                                    time: None,
                                    duplicate: None,
                                },
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| is_menu_open.set(false),
                                "Edit Event"
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    is_menu_open.set(false);
                                    show_org_update_modal.set(true);
                                },
                                "Post Organizer Update"
                            }
                        }
                        if is_logged_in && is_calendar {
                            Link {
                                to: Route::CalendarEventNew {
                                    edit_naddr: None,
                                    g: None,
                                    date: None,
                                    time: None,
                                    duplicate: Some(naddr_val.clone()),
                                },
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| is_menu_open.set(false),
                                "Duplicate Event"
                            }
                        }
                        if is_own && is_calendar {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: {
                                    let title = evt.title().to_string();
                                    let toast_api = toast;
                                    move |_| {
                                        is_menu_open.set(false);
                                        let mut csv = String::from("pubkey,npub,status,free_busy,note,timestamp\n");
                                        for r in rsvp_by_pubkey.read().values() {
                                            let npub = PublicKey::from_hex(&r.pubkey)
                                                .ok()
                                                .and_then(|pk| pk.to_bech32().ok())
                                                .unwrap_or_default();
                                            let note_esc = r.note.replace('"', "\"\"");
                                            csv.push_str(&format!(
                                                "{},{},{},{},\"{}\",{}\n",
                                                r.pubkey,
                                                npub,
                                                r.status.as_str(),
                                                r.free_busy.as_str(),
                                                note_esc,
                                                r.created_at
                                            ));
                                        }
                                        let slug = ics::safe_ics_filename(&title, "attendees")
                                            .trim_end_matches(".ics")
                                            .to_string();
                                        let fname = format!("{slug}_attendees.csv");
                                        match crate::platform::download::save_file(&fname, &csv, "text/csv;charset=utf-8") {
                                            Ok(()) => toast_api.success("Exported attendees CSV".to_string(), ToastOptions::new()),
                                            Err(e) => toast_api.error(format!("Export failed: {e}"), ToastOptions::new()),
                                        }
                                    }
                                },
                                "Export Attendees (CSV)"
                            }
                        }
                        if is_own {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                disabled: *is_broadcasting.read(),
                                onclick: {
                                    let addr_for_bc = naddr_val.clone();
                                    let toast_api = toast;
                                    move |_| {
                                        if *is_broadcasting.read() {
                                            return;
                                        }
                                        is_menu_open.set(false);
                                        is_broadcasting.set(true);
                                        let addr = addr_for_bc.clone();
                                        spawn(async move {
                                            match nostr_client::fetch_event_by_id(
                                                &addr,
                                                nostr_client::FetchProfile::Ui,
                                            )
                                            .await
                                            {
                                                Ok(Some(loc)) => {
                                                    let mut urls = crate::stores::relay::get_write_relays();
                                                    urls.extend(crate::stores::relay::BROADCAST_RELAYS.read().clone());
                                                    urls.retain(|u| !crate::stores::relay::is_relay_blocked(u));
                                                    let mut seen = HashSet::new();
                                                    urls.retain(|u| seen.insert(u.trim_end_matches('/').to_string()));
                                                    if urls.is_empty() {
                                                        toast_api.warning("No broadcast relays configured".to_string(), ToastOptions::new());
                                                    } else {
                                                        match nostr_client::broadcast_presigned_event(loc.event, urls).await {
                                                            Ok(res) if res.is_success() => {
                                                                toast_api.success("Broadcast queued".to_string(), ToastOptions::new());
                                                            }
                                                            Ok(_) => toast_api.error("Broadcast failed".to_string(), ToastOptions::new()),
                                                            Err(e) => toast_api.error(format!("Broadcast failed: {e}"), ToastOptions::new()),
                                                        }
                                                    }
                                                }
                                                _ => toast_api.error("Could not fetch raw event to broadcast".to_string(), ToastOptions::new()),
                                            }
                                            is_broadcasting.set(false);
                                        });
                                    }
                                },
                                "Broadcast to Relays"
                            }
                        }
                        if has_signer && !bookmarks::is_bookmarked(&coord_val) {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: {
                                    let coord = coord_val.clone();
                                    let toast_api = toast;
                                    move |_| {
                                        is_menu_open.set(false);
                                        let coord = coord.clone();
                                        spawn(async move {
                                            match bookmarks::bookmark_event(coord).await {
                                                Ok(()) => toast_api.success("Bookmarked publicly".to_string(), ToastOptions::new()),
                                                Err(e) => toast_api.error(format!("Bookmark failed: {e}"), ToastOptions::new()),
                                            }
                                        });
                                    }
                                },
                                "Bookmark Publicly"
                            }
                        }
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: MENU_ITEM_CLASS,
                            onclick: move |_| {
                                is_menu_open.set(false);
                                show_share_modal.set(true);
                            },
                            "Share & Invite"
                        }
                        if let Some(cal) = cal_opt {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    is_menu_open.set(false);
                                    let content = ics::export_event_to_ics(&cal);
                                    let filename = ics::safe_ics_filename(&cal.title, "event");
                                    match crate::platform::download::save_file(
                                        &filename,
                                        &content,
                                        "text/calendar;charset=utf-8",
                                    ) {
                                        Ok(()) => toast.success("Downloaded .ics file".to_string(), ToastOptions::new()),
                                        Err(e) => toast.error(format!("Export failed: {e}"), ToastOptions::new()),
                                    }
                                },
                                "Download .ics"
                            }
                        }
                        if is_own {
                            div { class: "h-px bg-border my-1" }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} text-destructive",
                                onclick: move |_| {
                                    is_menu_open.set(false);
                                    show_cancel_delete_modal.set(true);
                                },
                                "Cancel or Delete…"
                            }
                        }
                    }
                }
            }
        }
    });

    // Main content body inside ViewerShell
    let content = evt_opt.clone().map(|evt| {
        let now_secs = crate::platform::timestamp::now_secs();
        let is_cancelled = evt.is_cancelled();
        let start_ts = evt.start_timestamp();
        let end_ts = evt.effective_end_timestamp();
        let countdown = if is_cancelled {
            Some("Cancelled".to_string())
        } else {
            calendar_time::format_relative_countdown(start_ts, end_ts, now_secs)
        };
        let (tile_month, tile_day) = match &evt {
            UnifiedEvent::Calendar(c) => calendar_time::date_tile_parts(&c.start),
            UnifiedEvent::Live(_) => calendar_time::local_date_from_ts(start_ts)
                .map(|d| (d.format("%b").to_string().to_uppercase(), d.format("%-d").to_string()))
                .unwrap_or_else(|| ("LIVE".to_string(), "•".to_string())),
        };
        let local_time_range = match &evt {
            UnifiedEvent::Calendar(c) => {
                calendar_time::format_event_range_local(&c.start, c.end.as_ref(), use_24h)
            }
            UnifiedEvent::Live(_) => calendar_time::local_datetime_from_ts(start_ts)
                .map(|dt| {
                    format!(
                        "{} · {}",
                        dt.format("%a, %b %-d, %Y"),
                        calendar_time::format_dt_time(&dt, use_24h)
                    )
                })
                .unwrap_or_else(|| "Live Space".to_string()),
        };
        let venue_tz_line = match &evt {
            UnifiedEvent::Calendar(c) if !c.is_all_day() && start_ts > 0 => {
                calendar_time::format_venue_tz_line(
                    start_ts,
                    c.end_timestamp(),
                    c.start_tzid.as_deref(),
                    c.end_tzid.as_deref(),
                    use_24h,
                )
            }
            _ => None,
        };

        let conflict_title: Option<String> = if !is_cancelled && !evt.is_all_day() {
            let busy_evs: Vec<UnifiedEvent> = calendar_store::get_all_my_rsvps()
                .into_iter()
                .filter(|r| r.status == RsvpStatus::Accepted && r.free_busy == FreeBusy::Busy)
                .filter_map(|r| {
                    calendar_store::get_cached_event(&r.event_coordinate)
                        .map(UnifiedEvent::Calendar)
                })
                .collect();
            calendar_store::find_schedule_conflicts(&evt, &busy_evs)
                .into_iter()
                .next()
                .map(|c| c.title().to_string())
        } else {
            None
        };

        let geohash_point: Option<Point> = evt
            .geohash()
            .and_then(Bounds::decode)
            .map(|b| b.center());
        #[cfg(feature = "places")]
        let map_point: Option<Point> = geohash_point.or_else(|| {
            linked_place
                .read()
                .as_ref()
                .and_then(|(p, _)| Point::new(p.coordinates[1], p.coordinates[0]))
        });
        #[cfg(not(feature = "places"))]
        let map_point: Option<Point> = geohash_point;

        #[cfg(feature = "places")]
        let linked_place_info: Option<LinkedPlaceInfo> =
            linked_place.read().as_ref().map(|(place, pnaddr)| {
                let formatted_address = place
                    .address
                    .as_ref()
                    .map(|a| {
                        [
                            a.street.as_deref(),
                            a.city.as_deref(),
                            a.state.as_deref(),
                            a.country.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                    })
                    .filter(|s| !s.is_empty());
                LinkedPlaceInfo {
                    name: place.name.clone(),
                    formatted_address,
                    naddr: pnaddr.clone(),
                }
            });
        #[cfg(not(feature = "places"))]
        let linked_place_info: Option<LinkedPlaceInfo> = None;

        let org_meta = profiles::get_profile_tracked(evt.pubkey());
        let org_name = org_meta
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(evt.pubkey()));
        let org_pic = org_meta.as_ref().and_then(|m| m.picture.clone());

        let is_saved = bookmarks::is_bookmarked(evt.coordinate());
        let is_priv_saved = bookmarks::is_privately_bookmarked(evt.coordinate());

        let rsvp_map = rsvp_by_pubkey.read();
        let mut going_list: Vec<CalendarRsvp> = Vec::new();
        let mut maybe_list: Vec<CalendarRsvp> = Vec::new();
        let mut declined_list: Vec<CalendarRsvp> = Vec::new();
        for r in rsvp_map.values() {
            match r.status {
                RsvpStatus::Accepted => going_list.push(r.clone()),
                RsvpStatus::Tentative => maybe_list.push(r.clone()),
                RsvpStatus::Declined => declined_list.push(r.clone()),
            }
        }
        let sort_attendees = |list: &mut Vec<CalendarRsvp>| {
            list.sort_compact_by(|a, b| {
                let fa = is_following_cached(&a.pubkey);
                let fb = is_following_cached(&b.pubkey);
                fb.cmp(&fa).then_with(|| b.created_at.cmp(&a.created_at))
            });
        };
        sort_attendees(&mut going_list);
        sort_attendees(&mut maybe_list);
        sort_attendees(&mut declined_list);
        let going_count = going_list.len();

        let cal_event_opt = match &evt {
            UnifiedEvent::Calendar(c) => Some(c.clone()),
            UnifiedEvent::Live(_) => None,
        };
        let coord_for_save = evt.coordinate().to_string();
        let event_id_for_repost = evt.event_id().to_string();
        let safe_banner = evt.image().filter(|u| is_valid_http_url(u)).map(str::to_string);

        rsx! {
            div { class: "pb-16",
                if let Some(img_url) = safe_banner {
                    div { class: "relative h-52 sm:h-72 overflow-hidden bg-muted",
                        img {
                            src: "{img_url}",
                            alt: "{evt.title()}",
                            class: "w-full h-full object-cover",
                            referrerpolicy: "no-referrer",
                        }
                        if is_cancelled {
                            div { class: "absolute inset-0 bg-destructive/40 flex items-center justify-center",
                                span { class: "px-4 py-1.5 rounded-full bg-destructive text-destructive-foreground text-sm font-bold uppercase tracking-wider shadow",
                                    "EVENT CANCELLED"
                                }
                            }
                        } else if let Some(ref pill) = countdown {
                            span { class: "absolute top-4 left-4 px-3 py-1 rounded-full bg-background/90 backdrop-blur text-foreground text-xs font-semibold shadow",
                                "{pill}"
                            }
                        }
                    }
                }

                div { class: "p-4 sm:p-6 space-y-6",
                    if is_cancelled {
                        div { class: "p-4 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive text-sm font-medium",
                            "⚠ This event has been cancelled by the organizer."
                        }
                    }

                    // Title + Date Tile + Countdown
                    div { class: "flex items-start gap-4",
                        div { class: "shrink-0 w-14 rounded-xl border border-border overflow-hidden text-center bg-card shadow-xs",
                            div {
                                class: if is_cancelled {
                                    "bg-destructive text-destructive-foreground text-[11px] font-bold uppercase py-0.5"
                                } else {
                                    "bg-primary text-primary-foreground text-[11px] font-bold uppercase py-0.5"
                                },
                                "{tile_month}"
                            }
                            div { class: "py-1.5 text-xl font-bold leading-none text-foreground",
                                "{tile_day}"
                            }
                        }
                        div { class: "flex-1 min-w-0 space-y-1.5",
                            if let Some(ref pill) = countdown {
                                span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full bg-primary/10 text-primary text-xs font-semibold",
                                    "{pill}"
                                }
                            }
                            h1 {
                                class: if is_cancelled {
                                    "text-2xl sm:text-3xl font-bold text-muted-foreground line-through"
                                } else {
                                    "text-2xl sm:text-3xl font-bold text-foreground"
                                },
                                "{evt.title()}"
                            }
                            div { class: "flex items-center gap-2 text-sm text-foreground font-medium",
                                ClockOutlineIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                span { "{local_time_range}" }
                            }
                            if let Some(ref vtz) = venue_tz_line {
                                div { class: "text-xs text-muted-foreground pl-6", "Venue time: {vtz}" }
                            }
                        }
                    }

                    if let Some(ref conflict) = conflict_title {
                        div { class: "p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs sm:text-sm",
                            "⚠ Schedule conflict: overlaps with \"{conflict}\" on your calendar."
                        }
                    }

                    // Engagement & Quick Actions Bar
                    div { class: "flex items-center gap-2 flex-wrap py-2 border-y border-border",
                        if has_signer {
                            button {
                                r#type: "button",
                                class: if is_saved {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium bg-primary/15 text-primary border border-primary/30 transition"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition"
                                },
                                disabled: *save_busy.read(),
                                onclick: move |_| {
                                    let coord = coord_for_save.clone();
                                    let was_saved = bookmarks::is_bookmarked(&coord);
                                    let toast_api = toast;
                                    save_busy.set(true);
                                    spawn(async move {
                                        let res = if was_saved {
                                            bookmarks::unbookmark_event(coord).await
                                        } else {
                                            bookmarks::bookmark_event_private(coord).await
                                        };
                                        match res {
                                            Ok(()) => toast_api.success(
                                                if was_saved {
                                                    "Removed from saved events".to_string()
                                                } else {
                                                    "Saved privately to your calendar".to_string()
                                                },
                                                ToastOptions::new(),
                                            ),
                                            Err(e) => toast_api.error(format!("Failed: {e}"), ToastOptions::new()),
                                        }
                                        save_busy.set(false);
                                    });
                                },
                                BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_saved }
                                if is_priv_saved { "Saved (Private)" } else if is_saved { "Saved" } else { "Save" }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition",
                                onclick: move |_| show_zap_modal.set(true),
                                ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                "Zap Host"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition disabled:opacity-50",
                                disabled: *repost_busy.read(),
                                onclick: move |_| {
                                    let ev_id = event_id_for_repost.clone();
                                    let toast_api = toast;
                                    repost_busy.set(true);
                                    spawn(async move {
                                        match nostr_client::publish_repost(ev_id, None).await {
                                            Ok(_) => toast_api.success("Reposted event to your feed".to_string(), ToastOptions::new()),
                                            Err(e) => toast_api.error(format!("Repost failed: {e}"), ToastOptions::new()),
                                        }
                                        repost_busy.set(false);
                                    });
                                },
                                Repeat2Icon { class: "w-4 h-4".to_string() }
                                if *repost_busy.read() { "Reposting…" } else { "Repost" }
                            }
                            if cal_event_opt.is_some() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition",
                                    onclick: move |_| show_add_to_cal_modal.set(true),
                                    CalendarDaysIcon { class: "w-4 h-4".to_string() }
                                    "+ Calendar"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium border border-border hover:bg-accent transition ml-auto",
                            onclick: move |_| show_share_modal.set(true),
                            "Share & Invite"
                        }
                    }

                    if let Some(ref cal) = cal_event_opt {
                        RsvpCard {
                            cal: cal.clone(),
                            is_cancelled,
                            has_signer,
                            going_count,
                            rsvp_status: ReadSignal::from(rsvp_status),
                            rsvp_note,
                            rsvp_free_busy,
                            show_rsvp_options,
                            rsvp_loading: ReadSignal::from(rsvp_loading),
                            on_rsvp: handle_rsvp,
                        }
                    }

                    LocationAndAboutSection {
                        evt: evt.clone(),
                        cal_event_opt: cal_event_opt.clone(),
                        map_point,
                        linked_place: linked_place_info,
                        parent_space_url: ReadSignal::from(parent_space_url),
                        room_presence: ReadSignal::from(room_presence),
                        org_name,
                        org_pic,
                    }

                    if let Some(ref cal) = cal_event_opt
                        && cal.hashtags.iter().any(|h| {
                            h.eq_ignore_ascii_case("dinner-party")
                                || h.eq_ignore_ascii_case("potluck")
                                || h.eq_ignore_ascii_case("nostrcooking")
                        })
                    {
                        crate::components::recipe::DinnerPartyMenuSection {
                            event_coordinate: cal.coordinate.clone(),
                            event_author: cal.pubkey.clone(),
                            event_kind: cal.kind,
                            event_d_tag: cal.d_tag.clone(),
                        }
                    }

                    if let Some(ref cal) = cal_event_opt {
                        AttendeesWall {
                            cal_event_id: cal.event_id.clone(),
                            going_list,
                            maybe_list,
                            declined_list,
                            attendee_tab,
                        }
                    }

                    if !containing_calendars.read().is_empty() {
                        div { class: "rounded-xl border border-border bg-card p-4 space-y-2.5",
                            h2 { class: "text-sm font-semibold text-foreground", "Listed in Calendars" }
                            div { class: "flex flex-wrap gap-2",
                                for cal in containing_calendars.read().iter() {
                                    Link {
                                        key: "incal-{cal.coordinate}",
                                        to: Route::AddressViewer { address: cal.naddr.clone() },
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-muted/40 hover:bg-accent text-xs font-medium transition",
                                        CalendarDaysIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                        "{cal.title}"
                                    }
                                }
                            }
                        }
                    }

                    if cal_event_opt.is_some() {
                        EventDiscussionTabs {
                            bottom_tab,
                            has_signer,
                            comments: ReadSignal::from(comments),
                            comments_loading: ReadSignal::from(comments_loading),
                            comment_input,
                            comment_posting: ReadSignal::from(comment_posting),
                            comment_error: ReadSignal::from(comment_error),
                            on_submit_comment: handle_comment_submit,
                            recap_loaded: ReadSignal::from(recap_loaded),
                            recap_notes: ReadSignal::from(recap_notes),
                        }
                    }
                }
            }
        }
    });

    let evt_for_modals = evt_opt.clone();

    rsx! {
        ViewerShell {
            back_to: back_route.clone(),
            back_label: back_label.to_string(),
            title: header_title,
            actions: header_actions,
            max_width: "max-w-4xl",
            what: "event".to_string(),
            not_found_picture: "📅".to_string(),
            loading: ReadSignal::from(loading),
            error: ReadSignal::from(error),
            content,
        }

        if let Some(evt) = evt_for_modals {
            if *show_zap_modal.read() {
                {
                    let om = profiles::get_profile_tracked(evt.pubkey());
                    let oname = om
                        .as_ref()
                        .and_then(profiles::display_name_or_name)
                        .unwrap_or_else(|| truncate_pubkey(evt.pubkey()));
                    let lud16 = om.as_ref().and_then(|m| m.lud16.clone());
                    let lud06 = om.as_ref().and_then(|m| m.lud06.clone());
                    rsx! {
                        ZapModal {
                            recipient_pubkey: evt.pubkey().to_string(),
                            recipient_name: oname,
                            lud16,
                            lud06,
                            event_id: (!evt.event_id().is_empty()).then(|| evt.event_id().to_string()),
                            on_close: move |_| show_zap_modal.set(false),
                        }
                    }
                }
            }

            if *show_share_modal.read() {
                ShareInviteModal {
                    event: evt.clone(),
                    on_close: move |_| show_share_modal.set(false),
                }
            }

            if *show_add_to_cal_modal.read() {
                if let UnifiedEvent::Calendar(ref cal) = evt {
                    AddToCalendarModal {
                        event_coordinate: cal.coordinate.clone(),
                        on_close: move |_| show_add_to_cal_modal.set(false),
                    }
                }
            }

            if *show_org_update_modal.read() {
                if let UnifiedEvent::Calendar(ref cal) = evt {
                    OrganizerUpdateModal {
                        coordinate: cal.coordinate.clone(),
                        attendee_pubkeys: rsvp_by_pubkey
                            .read()
                            .values()
                            .filter(|r| matches!(r.status, RsvpStatus::Accepted | RsvpStatus::Tentative))
                            .map(|r| r.pubkey.clone())
                            .collect(),
                        on_close: move |_| show_org_update_modal.set(false),
                        on_posted: move |(ev_id, msg): (String, String)| {
                            if let Ok(eid) = nostr::event::EventId::from_hex(&ev_id) {
                                seen_comment_ids.write().insert(eid);
                            }
                            if let Some(pk) = auth_store::get_pubkey()
                                && !comments.peek().iter().any(|c| c.event_id == ev_id)
                            {
                                comments.write().insert(
                                    0,
                                    CalendarEventComment {
                                        event_id: ev_id,
                                        pubkey: pk,
                                        content: msg,
                                        created_at: crate::platform::timestamp::now_secs(),
                                        is_organizer_update: true,
                                    },
                                );
                            }
                            show_org_update_modal.set(false);
                        },
                    }
                }
            }

            if *show_cancel_delete_modal.read() {
                CancelOrDeleteModal {
                    event: evt.clone(),
                    attendee_pubkeys: rsvp_by_pubkey
                        .read()
                        .values()
                        .filter(|r| matches!(r.status, RsvpStatus::Accepted | RsvpStatus::Tentative))
                        .map(|r| r.pubkey.clone())
                        .collect(),
                    on_close: move |_| show_cancel_delete_modal.set(false),
                    on_cancelled: move |_| {
                        show_cancel_delete_modal.set(false);
                        if let Some(UnifiedEvent::Calendar(ref mut c)) = *event.write() {
                            c.status = crate::stores::calendar_store::CalendarEventStatus::Cancelled;
                        }
                    },
                    on_deleted: move |_| {
                        show_cancel_delete_modal.set(false);
                        nav.push(back_route.clone());
                    },
                }
            }
        }
    }
}
