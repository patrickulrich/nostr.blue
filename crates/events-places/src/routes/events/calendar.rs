//! Personal Calendar Hub (`/calendar`)
//!
//! Your personal schedule stack & calendar manager:
//! - 4 views (`Week` default, `Month` with multi-day bars, `Day`, `Agenda`)
//!   remembered in `CalendarSettings.default_view`
//! - Configurable Monday/Sunday/Saturday week start, 12h/24h clock, & OS reminder lead time
//! - Pending Invitations Inbox with conflict indicator & 1-click RSVP
//! - Toggleable core layers (`Hosting`, `Going`, `Maybe`, `Pending Invites`, `Saved`)
//! - My & Subscribed Kind-31924 Calendars (+ Create Calendar modal & bulk `.ics` export)
//! - Optional source layers (`NIP-29 Group Events`, `🔒 Marmot MLS Group Events`,
//!   `Following's Events`, `External .ics Feeds` with Add Feed modal)
//! - Quick Event Popover modal on event click & cross-platform `.ics` import/export
//! - Mobile sidebar `Sheet` and keyboard shortcuts (`t`, `d`/`w`/`m`/`a`, `←`/`→`, `c`)

use nostrblue_protocol::CompactSortExt;
use crate::components::calendar::embed_cards::CalendarEventEmbedCard;
use crate::components::calendar::event_map::event_query;
use crate::components::icons::{
    AlertTriangleIcon, CalendarDaysIcon, ChevronLeftAlt2Icon, ChevronRightAltIcon,
    DownloadArrowIcon, LockIcon, SettingsIcon, ZapIcon,
};
use crate::components::modal::ModalSize;
use crate::components::{
    CalendarView, CalendarViewMode, CalendarViewSkeleton, ClientInitializing, MiniCalendar, Modal,
    PublishQueueIndicator, Sheet, SheetContent, SheetSide,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_file_picker, FilePicked, FileSpec};
use crate::routes::MobileMenuAvatarTrigger;
use crate::stores::bookmarks;
use crate::stores::calendar_store::{
    self, AvailabilityBlock, AvailabilityTemplate, Calendar as Nip52Calendar, CalendarEvent,
    CalendarRsvp, EventSource, RsvpStatus, UnifiedEvent,
};
use crate::stores::settings_store::{
    self, get_canonical_external_origin, AppSettingsStoreExt, ExternalIcsFeedPref, SETTINGS,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::calendar_time::{self, WeekStart};
use crate::utils::ics;
use chrono::{Datelike, Duration, Months, NaiveDate};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::{HashMap, HashSet};

const ICS_FILE_SPEC: FileSpec = FileSpec {
    accept: ".ics,text/calendar",
    max_bytes: 4 * 1024 * 1024,
};

#[component]
pub fn Calendar() -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let is_logged_in = auth_store::get_pubkey().is_some();
    let cal_settings = SETTINGS.resolve().calendar().read().clone();

    let mut personal_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut public_preview_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut nip29_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut following_events = use_signal(Vec::<UnifiedEvent>::new);
    let mut last_nip29_pk = use_signal(|| None::<String>);
    let mut last_following_pk = use_signal(|| None::<String>);
    let mut my_calendars = use_signal(Vec::<Nip52Calendar>::new);
    let mut my_templates = use_signal(Vec::<AvailabilityTemplate>::new);
    let mut my_blocks = use_signal(Vec::<AvailabilityBlock>::new);
    let mut hidden_my_cals = use_signal(HashSet::<String>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);

    let mut selected_date = use_signal(|| {
        calendar_time::today_local_date(crate::platform::timestamp::now_secs())
    });
    let mut view_mode = use_signal(move || CalendarViewMode::from_pref(cal_settings.default_view));
    let mut mobile_sidebar_open = use_signal(|| false);
    let mut show_settings_modal = use_signal(|| false);
    let mut show_new_cal_modal = use_signal(|| false);
    let mut show_add_ics_modal = use_signal(|| false);
    let mut show_block_time_modal = use_signal(|| false);
    let mut show_booking_links_modal = use_signal(|| false);
    let mut inspected_event = use_signal(|| None::<UnifiedEvent>);

    let ics_picker = use_file_picker();
    let load_guard = use_stale_guard();
    let nip29_guard = use_stale_guard();
    let following_guard = use_stale_guard();
    let ics_guard = use_stale_guard();

    // Sync view_mode if remote encrypted settings finish loading after mount.
    let settings_view_pref = cal_settings.default_view;
    use_effect(use_reactive(&settings_view_pref, move |pref| {
        let target = CalendarViewMode::from_pref(pref);
        if *view_mode.peek() != target {
            view_mode.set(target);
        }
    }));

    // Load personal calendar stack (or public preview when signed out).
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let pk_opt = auth_store::get_pubkey();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if pk_opt.is_some() && has_signer && !user_relays_applied {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            if let Some(pk) = pk_opt {
                match calendar_store::fetch_personal_calendar_events().await {
                    Ok(fetched) if !load_guard.is_stale(stamp) => {
                        calendar_store::cache_personal_events_for_reminders(fetched.clone());
                        calendar_store::check_and_fire_due_reminders(&fetched);
                        personal_events.set(fetched);
                    }
                    Ok(_) => {}
                    Err(e) if !load_guard.is_stale(stamp) => error.set(Some(e)),
                    Err(_) => {}
                }
                let (cals_res, booking_res) = futures::join!(
                    calendar_store::fetch_calendars(&pk),
                    calendar_store::fetch_booking_data(&pk),
                );
                if let Ok(cals) = cals_res
                    && !load_guard.is_stale(stamp)
                {
                    my_calendars.set(cals);
                }
                if let Ok((tpls, blks)) = booking_res
                    && !load_guard.is_stale(stamp)
                {
                    my_templates.set(tpls);
                    my_blocks.set(blks);
                }
            } else {
                // Signed-out preview: show upcoming public events on the grid.
                if let Ok((pub_evs, _)) = calendar_store::fetch_all_events_paginated(100, None).await
                    && !load_guard.is_stale(stamp)
                {
                    public_preview_events.set(pub_evs);
                }
            }
            if !load_guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    // Optional layer: NIP-29 Group Events (lazy-fetched ONLY when enabled).
    let nip29_enabled = cal_settings.layer_visibility.nip29_groups;
    use_effect(use_reactive(&nip29_enabled, move |enabled| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let pk_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        if !enabled || pk_opt.is_none() {
            nip29_guard.bump();
            if !nip29_events.peek().is_empty() {
                nip29_events.set(Vec::new());
            }
            if last_nip29_pk.peek().is_some() {
                last_nip29_pk.set(None);
            }
            return;
        }
        if *last_nip29_pk.peek() != pk_opt {
            nip29_guard.bump();
            nip29_events.set(Vec::new());
            last_nip29_pk.set(pk_opt.clone());
        }
        if !client_initialized || !has_signer || !user_relays_applied {
            return;
        }
        let stamp = nip29_guard.bump();
        let session_gen = auth_store::session_generation();
        spawn(async move {
            if let Ok(evs) = calendar_store::fetch_nip29_group_events().await
                && !nip29_guard.is_stale(stamp)
                && auth_store::session_current(session_gen)
            {
                nip29_events.set(evs);
            }
        });
    }));

    // Optional layer: Following's Events (lazy-fetched ONLY when enabled).
    let following_enabled = cal_settings.layer_visibility.following;
    use_effect(use_reactive(&following_enabled, move |enabled| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let pk_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        if !enabled || pk_opt.is_none() {
            following_guard.bump();
            if !following_events.peek().is_empty() {
                following_events.set(Vec::new());
            }
            if last_following_pk.peek().is_some() {
                last_following_pk.set(None);
            }
            return;
        }
        if *last_following_pk.peek() != pk_opt {
            following_guard.bump();
            following_events.set(Vec::new());
            last_following_pk.set(pk_opt.clone());
        }
        if !client_initialized || (has_signer && !user_relays_applied) {
            return;
        }
        let Some(pk) = pk_opt else {
            return;
        };
        let stamp = following_guard.bump();
        let session_gen = auth_store::session_generation();
        spawn(async move {
            let follows: Vec<nostr::key::PublicKey> = nostr_client::fetch_contacts(pk)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter_map(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
                .collect();
            if let Ok(evs) = calendar_store::fetch_events_from_follows(&follows, 120).await
                && !following_guard.is_stale(stamp)
                && auth_store::session_current(session_gen)
            {
                following_events.set(evs);
            }
        });
    }));

    // Optional layer: External `.ics` URL feeds (30-min TTL).
    let feeds_snapshot = cal_settings.external_ics_feeds.clone();
    use_effect(use_reactive(&feeds_snapshot, move |feeds: Vec<ExternalIcsFeedPref>| {
        let enabled_feeds: Vec<ExternalIcsFeedPref> =
            feeds.into_iter().filter(|f| f.enabled).collect();
        if enabled_feeds.is_empty() {
            return;
        }
        let stamp = ics_guard.bump();
        let now = crate::platform::timestamp::now_secs() as i64;
        let window_start = now - 60 * 86400;
        let window_end = now + 365 * 86400;
        spawn(async move {
            let _ = calendar_store::fetch_external_ics_feeds(
                &enabled_feeds,
                window_start,
                window_end,
                false,
            )
            .await;
            let _ = ics_guard.is_stale(stamp);
        });
    }));

    // Optional layer: Marmot MLS encrypted group events (pure local reactive collection).
    let marmot_collected = use_memo(move || {
        let enabled = SETTINGS.resolve().calendar().read().layer_visibility.marmot_groups;
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let _user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let pk_opt = auth_store::AUTH_STATE.read().pubkey.clone();
        if !enabled || !has_signer || pk_opt.is_none() {
            return (Vec::<UnifiedEvent>::new(), HashMap::<String, Vec<CalendarRsvp>>::new());
        }
        let _ver = *calendar_store::CALENDAR_DATA_VERSION.read();
        calendar_store::collect_marmot_group_events()
    });

    // Background 60-second OS reminders run globally in `watchers.rs` via
    // `calendar_store::tick_background_reminders()`, so reminders continue
    // firing after navigating away from `/calendar`.

    // Classify personal events into core layers & Pending Invitations Inbox.
    let layer_stats = use_memo(move || {
        let _ver = *calendar_store::CALENDAR_DATA_VERSION.read();
        let pk = auth_store::get_pubkey().unwrap_or_default();
        let mut hosting = 0usize;
        let mut going = 0usize;
        let mut maybe = 0usize;
        let mut saved = 0usize;
        let mut pending_invites: Vec<UnifiedEvent> = Vec::new();
        let now = crate::platform::timestamp::now_secs();

        for ev in personal_events.read().iter() {
            let is_host = !pk.is_empty() && ev.pubkey().eq_ignore_ascii_case(&pk);
            let my_rsvp = calendar_store::get_my_rsvp_tracked(ev.coordinate());
            let is_saved = bookmarks::is_bookmarked(ev.coordinate());
            let is_invited = match ev {
                UnifiedEvent::Calendar(c) => {
                    !pk.is_empty()
                        && !is_host
                        && c.participants
                            .iter()
                            .any(|p| p.pubkey.eq_ignore_ascii_case(&pk))
                }
                UnifiedEvent::Live(_) => false,
            };

            if is_host {
                hosting += 1;
            }
            match my_rsvp.as_ref().map(|r| r.status) {
                Some(RsvpStatus::Accepted) => going += 1,
                Some(RsvpStatus::Tentative) => maybe += 1,
                _ => {}
            }
            if is_saved {
                saved += 1;
            }
            if is_invited && my_rsvp.is_none() && !ev.is_cancelled() && ev.effective_end_timestamp() >= now {
                pending_invites.push(ev.clone());
            }
        }
        pending_invites.sort_compact_by_key(|e| e.start_timestamp());
        (hosting, going, maybe, saved, pending_invites)
    });

    // Merge visible events & build per-coordinate layer color map.
    let visible_bundle = use_memo(move || {
        let _ver = *calendar_store::CALENDAR_DATA_VERSION.read();
        let settings = SETTINGS.resolve().calendar().read().clone();
        let vis = &settings.layer_visibility;
        let pk = auth_store::get_pubkey().unwrap_or_default();

        if pk.is_empty() {
            return (public_preview_events.read().clone(), HashMap::<String, String>::new());
        }

        let mut merged: Vec<UnifiedEvent> = Vec::new();
        let mut seen = HashSet::<String>::new();
        let mut colors: HashMap<String, String> = HashMap::new();

        // Build map of visible subscribed & own 31924 calendar event coordinates -> color.
        let mut cal_event_color: HashMap<String, String> = HashMap::new();
        for sub in &settings.subscribed_calendars {
            if sub.visible
                && let Some(cal) = calendar_store::get_calendar_tracked(&sub.coordinate)
            {
                for coord in &cal.event_refs {
                    cal_event_color.insert(coord.clone(), sub.color.clone());
                }
            }
        }
        let hidden_mine = hidden_my_cals.read();
        for cal in my_calendars.read().iter() {
            if !hidden_mine.contains(&cal.coordinate) {
                for coord in &cal.event_refs {
                    cal_event_color
                        .entry(coord.clone())
                        .or_insert_with(|| "#6366f1".to_string());
                }
            }
        }

        for ev in personal_events.read().iter() {
            let coord = ev.coordinate();
            let is_host = ev.pubkey().eq_ignore_ascii_case(&pk);
            let my_rsvp = calendar_store::get_my_rsvp_tracked(coord);
            let is_saved = bookmarks::is_bookmarked(coord);
            let is_invited = match ev {
                UnifiedEvent::Calendar(c) => {
                    !is_host
                        && c.participants
                            .iter()
                            .any(|p| p.pubkey.eq_ignore_ascii_case(&pk))
                }
                UnifiedEvent::Live(_) => false,
            };
            let in_visible_cal = cal_event_color.contains_key(coord);

            let include = (is_host && vis.hosting)
                || (my_rsvp.as_ref().is_some_and(|r| r.status == RsvpStatus::Accepted) && vis.going)
                || (my_rsvp.as_ref().is_some_and(|r| r.status == RsvpStatus::Tentative) && vis.maybe)
                || (is_invited && my_rsvp.is_none() && vis.pending_invites)
                || (is_saved && vis.saved)
                || in_visible_cal;

            if include && seen.insert(coord.to_string()) {
                let c = if let Some(cc) = cal_event_color.get(coord) {
                    cc.clone()
                } else if is_host {
                    "#2563eb".to_string()
                } else if my_rsvp.as_ref().is_some_and(|r| r.status == RsvpStatus::Accepted) {
                    "#16a34a".to_string()
                } else if my_rsvp.as_ref().is_some_and(|r| r.status == RsvpStatus::Tentative) {
                    "#d97706".to_string()
                } else if is_invited && my_rsvp.is_none() {
                    "#ec4899".to_string()
                } else {
                    "#64748b".to_string()
                };
                colors.insert(coord.to_string(), c);
                merged.push(ev.clone());
            }
        }

        if vis.nip29_groups {
            for ev in nip29_events.read().iter() {
                if seen.insert(ev.coordinate().to_string()) {
                    colors.insert(ev.coordinate().to_string(), "#9333ea".to_string());
                    merged.push(ev.clone());
                }
            }
        }
        if vis.marmot_groups {
            for ev in marmot_collected.read().0.iter() {
                if seen.insert(ev.coordinate().to_string()) {
                    colors.insert(ev.coordinate().to_string(), "#059669".to_string());
                    merged.push(ev.clone());
                }
            }
        }
        if vis.following {
            for ev in following_events.read().iter() {
                if seen.insert(ev.coordinate().to_string()) {
                    colors.insert(ev.coordinate().to_string(), "#6366f1".to_string());
                    merged.push(ev.clone());
                }
            }
        }
        if vis.busy_blocks {
            for blk in my_blocks.read().iter() {
                if seen.insert(blk.coordinate.clone()) {
                    colors.insert(blk.coordinate.clone(), "#64748b".to_string());
                    merged.push(UnifiedEvent::Calendar(CalendarEvent {
                        d_tag: blk.d_tag.clone(),
                        event_id: blk.event_id.clone(),
                        pubkey: blk.pubkey.clone(),
                        naddr: String::new(),
                        coordinate: blk.coordinate.clone(),
                        kind: nostrblue_protocol::nip52::KIND_AVAILABILITY_BLOCK,
                        event_type: nostrblue_protocol::nip52::CalendarEventType::TimeBased,
                        created_at: blk.created_at,
                        title: format!(
                            "Busy: {}",
                            blk.title
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("Unavailable")
                        ),
                        start: calendar_store::EventTime::Timestamp(blk.start),
                        end: Some(calendar_store::EventTime::Timestamp(blk.end)),
                        start_tzid: None,
                        end_tzid: None,
                        summary: Some("Availability Busy Block (Kind 31927)".to_string()),
                        content: String::new(),
                        image: None,
                        locations: Vec::new(),
                        geohash: None,
                        participants: Vec::new(),
                        hashtags: Vec::new(),
                        references: Vec::new(),
                        calendar_refs: Vec::new(),
                        color: Some("#64748b".to_string()),
                        source: EventSource::Public,
                        status: calendar_store::CalendarEventStatus::Active,
                        venue_name: None,
                        external_url: None,
                        map_uri: None,
                        location_clarification: None,
                        rsvp_limit: None,
                        group_ref: None,
                        place_ref: None,
                        live_ref: None,
                        zap_goal_ref: None,
                    }));
                }
            }
        }
        for feed in &settings.external_ics_feeds {
            if !feed.enabled {
                continue;
            }
            for cal_ev in calendar_store::get_external_ics_events_tracked(&feed.id) {
                if seen.insert(cal_ev.coordinate.clone()) {
                    colors.insert(cal_ev.coordinate.clone(), feed.color.clone());
                    merged.push(UnifiedEvent::Calendar(cal_ev));
                }
            }
        }

        (merged, colors)
    });

    // Multi-day event dots for MiniCalendar.
    let event_dates = use_memo(move || {
        let mut set = HashSet::new();
        for ev in visible_bundle.read().0.iter() {
            for day in ev.local_day_keys() {
                set.insert(day);
            }
        }
        set
    });

    let header_label = use_memo(move || format_month_header(&selected_date.read()));

    let set_view_and_persist = move |mode: CalendarViewMode| {
        let mut view_mode = view_mode;
        view_mode.set(mode);
        let pref = mode.to_pref();
        spawn(async move {
            settings_store::update_calendar_settings(move |s| {
                s.default_view = pref;
            })
            .await;
        });
    };

    let mut shift_period = move |dir: i64| {
        let cur = selected_date.read().clone();
        let next = match *view_mode.read() {
            CalendarViewMode::Day => shift_days(&cur, dir),
            CalendarViewMode::Week | CalendarViewMode::Agenda => shift_days(&cur, dir * 7),
            CalendarViewMode::Month => shift_months(&cur, dir as i32),
        };
        selected_date.set(next);
    };

    let go_today = move |_| {
        selected_date.set(calendar_time::today_local_date(
            crate::platform::timestamp::now_secs(),
        ));
    };

    let on_date_select = move |date: String| {
        selected_date.set(date);
    };

    let on_event_click = move |event: UnifiedEvent| {
        inspected_event.set(Some(event));
    };

    let on_slot_click = move |(date, time): (String, String)| {
        if auth_store::AUTH_STATE.peek().pubkey.is_some() {
            nav.push(crate::route_paths::calendar_event_new(None, None, Some(&(date)), ((!time.is_empty()).then_some(time)).as_deref(), None));
        }
    };

    // Cross-platform .ics file import handler
    let on_ics_picked = move |answer: FilePicked| {
        let mut personal_events = personal_events;
        let toast_api = toast;
        match answer {
            Ok(file) => match String::from_utf8(file.bytes) {
                Ok(text) => {
                    let parsed = ics::parse_ics(&text);
                    if parsed.is_empty() {
                        toast_api.error("No VEVENT entries found in .ics file".to_string(), ToastOptions::new());
                    } else {
                        let now = crate::platform::timestamp::now_secs() as i64;
                        let imported = ics::expand_ics_feed_to_calendar_events(
                            "local-import",
                            &file.name,
                            Some("#0ea5e9"),
                            &parsed,
                            now - 30 * 86400,
                            now + 365 * 86400,
                        );
                        let count = imported.len();
                        let mut cur = personal_events.write();
                        for ev in imported {
                            let u = UnifiedEvent::Calendar(ev);
                            if !cur.iter().any(|e| e.coordinate() == u.coordinate()) {
                                cur.push(u);
                            }
                        }
                        toast_api.success(
                            format!("Imported {count} event(s) from {}", file.name),
                            ToastOptions::new(),
                        );
                    }
                }
                Err(_) => toast_api.error("Invalid UTF-8 in .ics file".to_string(), ToastOptions::new()),
            },
            Err(e) => toast_api.error(format!("Import failed: {e}"), ToastOptions::new()),
        }
    };
    let on_ics_picked_btn = on_ics_picked;

    let (hosting_cnt, going_cnt, maybe_cnt, saved_cnt, pending_invites) =
        layer_stats.read().clone();

    let render_sidebar_body = || {
        let vis = cal_settings.layer_visibility.clone();
        let sub_cals = cal_settings.subscribed_calendars.clone();
        let ics_feeds = cal_settings.external_ics_feeds.clone();
        let my_cals = my_calendars.read().clone();
        let hidden_mine = hidden_my_cals.read().clone();
        let busy_evs: Vec<UnifiedEvent> = personal_events.read().clone();

        rsx! {
            div { class: "p-4 space-y-5",
                MiniCalendar {
                    selected_date: selected_date.read().clone(),
                    event_dates: event_dates.read().clone(),
                    on_date_select,
                }

                // Pending Invitations Inbox
                if is_logged_in && !pending_invites.is_empty() {
                    div { class: "rounded-xl border border-pink-500/30 bg-pink-500/5 p-3 space-y-2.5",
                        div { class: "flex items-center justify-between",
                            h3 { class: "text-xs font-bold uppercase tracking-wider text-pink-600 dark:text-pink-400",
                                "Pending Invites ({pending_invites.len()})"
                            }
                        }
                        div { class: "space-y-2",
                            for inv in pending_invites.iter().take(5) {
                                {
                                    let conflicts = calendar_store::find_schedule_conflicts(inv, &busy_evs);
                                    let inv_coord = inv.coordinate().to_string();
                                    let inv_author = inv.pubkey().to_string();
                                    let inv_ev_id = inv.event_id().to_string();
                                    let inv_click = inv.clone();
                                    rsx! {
                                        div {
                                            key: "inv-{inv.coordinate()}",
                                            class: "p-2 rounded-lg bg-background border border-border space-y-1.5",
                                            button {
                                                r#type: "button",
                                                class: "text-left w-full",
                                                onclick: move |_| inspected_event.set(Some(inv_click.clone())),
                                                p { class: "text-xs font-semibold text-foreground truncate", "{inv.title()}" }
                                                if let Some(c) = conflicts.first() {
                                                    p { class: "text-[10px] text-amber-600 dark:text-amber-400 flex items-center gap-1 min-w-0",
                                                        AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                        span { class: "truncate", "Conflicts with {c.title()}" }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1",
                                                for (st, lbl, cls) in [
                                                    (RsvpStatus::Accepted, "Going", "bg-emerald-600 text-white"),
                                                    (RsvpStatus::Tentative, "Maybe", "bg-amber-500 text-white"),
                                                    (RsvpStatus::Declined, "No", "bg-muted text-muted-foreground"),
                                                ] {
                                                    {
                                                        let c = inv_coord.clone();
                                                        let a = inv_author.clone();
                                                        let eid = inv_ev_id.clone();
                                                        let toast_api = toast;
                                                        rsx! {
                                                            button {
                                                                key: "inv-btn-{lbl}",
                                                                r#type: "button",
                                                                class: "flex-1 py-1 rounded text-[11px] font-medium {cls} hover:opacity-90 transition",
                                                                onclick: move |_| {
                                                                    let c = c.clone();
                                                                    let a = a.clone();
                                                                    let eid = eid.clone();
                                                                    spawn(async move {
                                                                        match calendar_store::publish_rsvp_with_options(
                                                                            &c,
                                                                            &a,
                                                                            (!eid.is_empty()).then_some(eid.as_str()),
                                                                            None,
                                                                            st,
                                                                            None,
                                                                            "",
                                                                        )
                                                                        .await
                                                                        {
                                                                            Ok(_) => toast_api.success(format!("RSVP: {}", st.display_name()), ToastOptions::new()),
                                                                            Err(e) => toast_api.error(format!("RSVP failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    });
                                                                },
                                                                "{lbl}"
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
                    }
                }

                // Core Personal Layers
                if is_logged_in {
                    div { class: "bg-card rounded-xl border border-border p-3 space-y-2",
                        h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                            "My Schedule"
                        }
                        LayerToggleRow {
                            label: "Hosting",
                            color: "#2563eb",
                            checked: vis.hosting,
                            count: Some(hosting_cnt),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.hosting = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Going",
                            color: "#16a34a",
                            checked: vis.going,
                            count: Some(going_cnt),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.going = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Maybe",
                            color: "#d97706",
                            checked: vis.maybe,
                            count: Some(maybe_cnt),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.maybe = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Pending Invites",
                            color: "#ec4899",
                            checked: vis.pending_invites,
                            count: Some(pending_invites.len()),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.pending_invites = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Saved Events",
                            color: "#64748b",
                            checked: vis.saved,
                            count: Some(saved_cnt),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.saved = v));
                            },
                        }
                    }

                    // My & Subscribed Calendars (Kind 31924)
                    div { class: "bg-card rounded-xl border border-border p-3 space-y-2",
                        div { class: "flex items-center justify-between",
                            h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                                "Calendars"
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-primary hover:underline",
                                onclick: move |_| show_new_cal_modal.set(true),
                                "+ New"
                            }
                        }
                        if my_cals.is_empty() && sub_cals.is_empty() {
                            p { class: "text-xs text-muted-foreground",
                                "Create a NIP-52 calendar or subscribe to public ones from /events."
                            }
                        }
                        for cal in my_cals.iter() {
                            {
                                let coord = cal.coordinate.clone();
                                let naddr = cal.naddr.clone();
                                let checked = !hidden_mine.contains(&coord);
                                rsx! {
                                    div { key: "mcal-{coord}", class: "flex items-center justify-between gap-2 text-xs",
                                        label { class: "flex items-center gap-2 min-w-0 cursor-pointer flex-1",
                                            input {
                                                r#type: "checkbox",
                                                checked,
                                                onchange: move |e| {
                                                    let mut set = hidden_my_cals.write();
                                                    if e.checked() {
                                                        set.remove(&coord);
                                                    } else {
                                                        set.insert(coord.clone());
                                                    }
                                                },
                                            }
                                            span { class: "w-2.5 h-2.5 rounded-full bg-indigo-500 shrink-0" }
                                            span { class: "truncate font-medium", "{cal.title}" }
                                        }
                                        if !naddr.is_empty() {
                                            Link {
                                                to: crate::route_paths::address(&naddr),
                                                class: "text-[11px] text-muted-foreground hover:text-primary shrink-0",
                                                "Open"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for sub in sub_cals.iter() {
                            {
                                let coord = sub.coordinate.clone();
                                let label = sub.label.clone().unwrap_or_else(|| coord.clone());
                                let color = sub.color.clone();
                                let checked = sub.visible;
                                rsx! {
                                    label { key: "scal-{coord}", class: "flex items-center gap-2 text-xs cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            checked,
                                            onchange: move |e| {
                                                let v = e.checked();
                                                let c = coord.clone();
                                                spawn(settings_store::update_calendar_settings(move |s| {
                                                    if let Some(entry) = s.subscribed_calendars.iter_mut().find(|x| x.coordinate == c) {
                                                        entry.visible = v;
                                                    }
                                                }));
                                            },
                                        }
                                        span {
                                            class: "w-2.5 h-2.5 rounded-full shrink-0",
                                            style: "background-color: {color};",
                                        }
                                        span { class: "truncate", "{label}" }
                                    }
                                }
                            }
                        }
                    }

                    // Optional Event Sources (User-Selectable Filters)
                    div { class: "bg-card rounded-xl border border-border p-3 space-y-2",
                        div { class: "flex items-center justify-between",
                            h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                                "Optional Sources"
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-medium text-primary hover:underline",
                                onclick: move |_| show_add_ics_modal.set(true),
                                "+ .ics URL"
                            }
                        }
                        LayerToggleRow {
                            label: "NIP-29 Group Events",
                            color: "#9333ea",
                            checked: vis.nip29_groups,
                            count: if vis.nip29_groups { Some(nip29_events.read().len()) } else { None },
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.nip29_groups = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Marmot MLS Groups",
                            color: "#059669",
                            locked: true,
                            checked: vis.marmot_groups,
                            count: if vis.marmot_groups { Some(marmot_collected.read().0.len()) } else { None },
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.marmot_groups = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Following's Events",
                            color: "#6366f1",
                            checked: vis.following,
                            count: if vis.following { Some(following_events.read().len()) } else { None },
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.following = v));
                            },
                        }
                        LayerToggleRow {
                            label: "Busy Blocks (31927)",
                            color: "#64748b",
                            checked: vis.busy_blocks,
                            count: Some(my_blocks.read().len()),
                            on_change: move |v| {
                                spawn(settings_store::update_calendar_settings(move |s| s.layer_visibility.busy_blocks = v));
                            },
                        }
                        for feed in ics_feeds.iter() {
                            {
                                let fid = feed.id.clone();
                                let fid_del = feed.id.clone();
                                let fname = feed.name.clone();
                                let fcolor = feed.color.clone();
                                let fenabled = feed.enabled;
                                rsx! {
                                    div { key: "icsf-{fid}", class: "flex items-center justify-between gap-2 text-xs",
                                        label { class: "flex items-center gap-2 min-w-0 cursor-pointer flex-1",
                                            input {
                                                r#type: "checkbox",
                                                checked: fenabled,
                                                onchange: move |e| {
                                                    let v = e.checked();
                                                    let id = fid.clone();
                                                    spawn(settings_store::update_calendar_settings(move |s| {
                                                        if let Some(f) = s.external_ics_feeds.iter_mut().find(|x| x.id == id) {
                                                            f.enabled = v;
                                                        }
                                                    }));
                                                },
                                            }
                                            span {
                                                class: "w-2.5 h-2.5 rounded-full shrink-0",
                                                style: "background-color: {fcolor};",
                                            }
                                            span { class: "truncate", "{fname}" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "text-muted-foreground hover:text-destructive px-1",
                                            title: "Remove .ics feed",
                                            onclick: move |_| {
                                                let id = fid_del.clone();
                                                spawn(settings_store::update_calendar_settings(move |s| {
                                                    s.external_ics_feeds.retain(|x| x.id != id);
                                                }));
                                            },
                                            "×"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Bookable Hours (31926) & Busy Blocks (31927)
                    div { class: "bg-card rounded-xl border border-border p-3 space-y-2",
                        h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                            "Booking & Availability"
                        }
                        div { class: "grid grid-cols-2 gap-1.5",
                            button {
                                r#type: "button",
                                class: "px-2.5 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent transition text-left",
                                onclick: move |_| show_booking_links_modal.set(true),
                                div { "Booking Links" }
                                div { class: "text-[10px] text-muted-foreground",
                                    "{my_templates.read().len()} active"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-2.5 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent transition text-left",
                                onclick: move |_| show_block_time_modal.set(true),
                                div { "Block Time" }
                                div { class: "text-[10px] text-muted-foreground",
                                    "{my_blocks.read().len()} blocks"
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        div {
            class: "min-h-screen flex flex-col lg:flex-row focus:outline-hidden",
            tabindex: "0",
            onkeydown: move |e: KeyboardEvent| {
                match e.key() {
                    Key::Character(ref ch) if ch == "t" || ch == "T" => {
                        selected_date.set(calendar_time::today_local_date(
                            crate::platform::timestamp::now_secs(),
                        ));
                    }
                    Key::Character(ref ch) if ch == "d" || ch == "D" => set_view_and_persist(CalendarViewMode::Day),
                    Key::Character(ref ch) if ch == "w" || ch == "W" => set_view_and_persist(CalendarViewMode::Week),
                    Key::Character(ref ch) if ch == "m" || ch == "M" => set_view_and_persist(CalendarViewMode::Month),
                    Key::Character(ref ch) if ch == "a" || ch == "A" => set_view_and_persist(CalendarViewMode::Agenda),
                    Key::Character(ref ch) if ch == "c" || ch == "C" => {
                        if is_logged_in {
                            nav.push(crate::route_paths::calendar_event_new(None, None, None, None, None));
                        }
                    }
                    Key::ArrowLeft => shift_period(-1),
                    Key::ArrowRight => shift_period(1),
                    _ => {}
                }
            },

            // Desktop Sidebar
            div { class: "hidden lg:block w-80 shrink-0 border-r border-border bg-background overflow-y-auto scrollbar-minimal",
                {render_sidebar_body()}
            }

            // Mobile Sidebar Sheet
            Sheet {
                open: *mobile_sidebar_open.read(),
                on_open_change: move |open| mobile_sidebar_open.set(open),
                SheetContent {
                    side: SheetSide::Left,
                    class: "p-0 overflow-y-auto scrollbar-minimal bg-background border-r border-border".to_string(),
                    style: "width: min(21rem, 90vw);",
                    {render_sidebar_body()}
                }
            }

            // Hidden cross-platform file picker input for .ics import
            input {
                id: "{ics_picker.input_id()}",
                class: "hidden",
                r#type: "file",
                accept: "{ICS_FILE_SPEC.accept}",
                onchange: move |_| ics_picker.take_input(ICS_FILE_SPEC, on_ics_picked),
            }

            // Main Calendar Area
            div { class: "flex-1 flex flex-col min-w-0",
                // Sticky Header Toolbar
                div { class: "sticky top-0 pt-safe-top lg:pt-0 z-20 bg-background/95 backdrop-blur border-b border-border",
                    div { class: "px-4 py-2.5 flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-1.5 sm:gap-2",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            button {
                                r#type: "button",
                                class: "lg:hidden p-2 border border-border rounded-lg hover:bg-accent transition",
                                aria_label: "Open calendar sidebar",
                                onclick: move |_| mobile_sidebar_open.set(true),
                                CalendarDaysIcon { class: "w-4 h-4".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 hover:bg-accent rounded-lg transition",
                                aria_label: "Previous",
                                onclick: move |_| shift_period(-1),
                                ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 text-xs sm:text-sm font-medium border border-border hover:bg-accent rounded-lg transition",
                                onclick: go_today,
                                "Today"
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 hover:bg-accent rounded-lg transition",
                                aria_label: "Next",
                                onclick: move |_| shift_period(1),
                                ChevronRightAltIcon { class: "w-5 h-5".to_string() }
                            }
                            h1 { class: "text-base sm:text-xl font-semibold ml-1 sm:ml-2 truncate",
                                "{header_label}"
                            }
                        }

                        div { class: "flex items-center gap-2 flex-wrap",
                            // Preserved Map deep-link to personal /maps EventsLayer
                            Link {
                                class: "text-xs sm:text-sm text-primary hover:underline font-medium px-1.5",
                                to: crate::route_paths::maps_with_query(&(event_query(true))),
                                "Map"
                            }
                            if is_logged_in {
                                button {
                                    r#type: "button",
                                    class: "hidden md:inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition",
                                    onclick: move |_| ics_picker.pick(ICS_FILE_SPEC, on_ics_picked_btn),
                                    "Import .ics"
                                }
                                button {
                                    r#type: "button",
                                    class: "hidden md:inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition",
                                    onclick: move |_| {
                                        let cals: Vec<CalendarEvent> = visible_bundle
                                            .read()
                                            .0
                                            .iter()
                                            .filter_map(|u| match u {
                                                UnifiedEvent::Calendar(c)
                                                    if !matches!(c.source, EventSource::MarmotGroup { .. })
                                                        && c.kind
                                                            != nostrblue_protocol::nip52::KIND_AVAILABILITY_BLOCK =>
                                                {
                                                    Some(c.clone())
                                                }
                                                _ => None,
                                            })
                                            .collect();
                                        if cals.is_empty() {
                                            toast.info("No exportable events in current view".to_string(), ToastOptions::new());
                                            return;
                                        }
                                        let content = ics::export_calendar_collection_to_ics(
                                            Some("nostr.blue Calendar"),
                                            None,
                                            &cals,
                                        );
                                        let filename = ics::safe_ics_filename("nostr_calendar", "calendar");
                                        match crate::platform::download::save_file(
                                            &filename,
                                            &content,
                                            "text/calendar;charset=utf-8",
                                        ) {
                                            Ok(()) => toast.success("Exported .ics calendar".to_string(), ToastOptions::new()),
                                            Err(e) => toast.error(format!("Export failed: {e}"), ToastOptions::new()),
                                        }
                                    },
                                    DownloadArrowIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Export"
                                }
                            }
                            PublishQueueIndicator {}
                            button {
                                r#type: "button",
                                class: "p-2 text-xs font-medium border border-border rounded-lg hover:bg-accent transition inline-flex items-center justify-center",
                                title: "Calendar preferences (Week start, 12h/24h, Reminders)",
                                aria_label: "Calendar preferences",
                                onclick: move |_| show_settings_modal.set(true),
                                SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                            // View Switcher (Day / Week / Month / Agenda)
                            div { class: "flex items-center bg-muted rounded-lg p-0.5",
                                for mode in [
                                    CalendarViewMode::Day,
                                    CalendarViewMode::Week,
                                    CalendarViewMode::Month,
                                    CalendarViewMode::Agenda,
                                ] {
                                    button {
                                        key: "cv-{mode.label()}",
                                        r#type: "button",
                                        class: if *view_mode.read() == mode {
                                            "px-2.5 py-1 text-xs font-semibold bg-background text-foreground rounded-md shadow-xs"
                                        } else {
                                            "px-2.5 py-1 text-xs font-medium text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| set_view_and_persist(mode),
                                        "{mode.label()}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Signed-out preview banner
                if !is_logged_in {
                    div { class: "px-4 py-2.5 bg-primary/10 border-b border-primary/20 flex items-center justify-between gap-3 flex-wrap text-xs sm:text-sm",
                        span { class: "text-foreground",
                            "Previewing upcoming public events. Sign in to track RSVPs, saved events, calendars, and private group schedules."
                        }
                        div { class: "flex items-center gap-2",
                            Link {
                                to: crate::route_paths::events(),
                                class: "px-3 py-1 rounded-lg border border-border bg-background hover:bg-accent font-medium text-xs",
                                "Discover Events"
                            }
                            Link {
                                to: crate::route_paths::settings(),
                                class: "px-3 py-1 rounded-lg bg-primary text-primary-foreground font-medium text-xs",
                                "Sign In"
                            }
                        }
                    }
                }

                // Calendar Grid Body
                div { class: "flex-1 overflow-auto",
                    if !*nostr_client::CLIENT_INITIALIZED.read() {
                        ClientInitializing {}
                    } else if *loading.read() {
                        div { class: "p-4", CalendarViewSkeleton {} }
                    } else if let Some(err) = error.read().as_ref() {
                        div { class: "p-8 text-center space-y-2",
                            h3 { class: "text-base font-semibold", "Failed to load calendar" }
                            p { class: "text-sm text-destructive", "{err}" }
                        }
                    } else {
                        CalendarView {
                            events: visible_bundle.read().0.clone(),
                            selected_date: selected_date.read().clone(),
                            view_mode: *view_mode.read(),
                            color_overrides: visible_bundle.read().1.clone(),
                            on_date_select,
                            on_event_click,
                            on_slot_click,
                        }
                    }
                }
            }

            // Quick Event Popover Modal
            if let Some(ev) = inspected_event.read().clone() {
                QuickEventModal {
                    event: ev,
                    marmot_rsvps_map: marmot_collected.read().1.clone(),
                    on_close: move |_| inspected_event.set(None),
                }
            }

            // Calendar Preferences Modal (Week start, 12h/24h, Reminders)
            if *show_settings_modal.read() {
                CalendarSettingsModal {
                    on_close: move |_| show_settings_modal.set(false),
                }
            }

            // Create Kind-31924 Calendar Collection Modal
            if *show_new_cal_modal.read() {
                NewCalendarModal {
                    on_close: move |_| show_new_cal_modal.set(false),
                    on_created: move |_| {
                        show_new_cal_modal.set(false);
                        if let Some(pk) = auth_store::get_pubkey() {
                            spawn(async move {
                                if let Ok(cals) = calendar_store::fetch_calendars(&pk).await {
                                    my_calendars.set(cals);
                                }
                            });
                        }
                    },
                }
            }

            // Add External .ics Feed Modal
            if *show_add_ics_modal.read() {
                AddIcsFeedModal {
                    on_close: move |_| show_add_ics_modal.set(false),
                }
            }

            // Block Time (Kind 31927) Modal
            if *show_block_time_modal.read() {
                BlockTimeModal {
                    blocks: my_blocks.read().clone(),
                    on_close: move |_| show_block_time_modal.set(false),
                    on_changed: move |_| {
                        if let Some(pk) = auth_store::get_pubkey() {
                            spawn(async move {
                                if let Ok(blks) = calendar_store::fetch_availability_blocks(&pk).await {
                                    my_blocks.set(blks);
                                }
                            });
                        }
                    },
                }
            }

            // Bookable Hours / Booking Links (Kind 31926) Modal
            if *show_booking_links_modal.read() {
                BookingLinksModal {
                    templates: my_templates.read().clone(),
                    on_close: move |_| show_booking_links_modal.set(false),
                    on_changed: move |_| {
                        if let Some(pk) = auth_store::get_pubkey() {
                            spawn(async move {
                                if let Ok(tpls) = calendar_store::fetch_availability_templates(&pk).await {
                                    my_templates.set(tpls);
                                }
                            });
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn LayerToggleRow(
    label: &'static str,
    color: &'static str,
    #[props(default = false)] locked: bool,
    checked: bool,
    count: Option<usize>,
    on_change: EventHandler<bool>,
) -> Element {
    rsx! {
        label { class: "flex items-center justify-between gap-2 text-xs cursor-pointer py-0.5",
            div { class: "flex items-center gap-2 min-w-0",
                input {
                    r#type: "checkbox",
                    checked,
                    onchange: move |e| on_change.call(e.checked()),
                }
                span {
                    class: "w-2.5 h-2.5 rounded-full shrink-0",
                    style: "background-color: {color};",
                }
                if locked {
                    LockIcon { class: "w-3 h-3 text-emerald-500 shrink-0".to_string() }
                }
                span { class: "truncate text-foreground", "{label}" }
            }
            if let Some(c) = count {
                span { class: "text-[11px] text-muted-foreground tabular-nums", "{c}" }
            }
        }
    }
}

#[component]
fn QuickEventModal(
    event: UnifiedEvent,
    marmot_rsvps_map: HashMap<String, Vec<CalendarRsvp>>,
    on_close: EventHandler<()>,
) -> Element {
    let nav = navigator();
    let modal_open = use_signal(|| true);
    let is_marmot = matches!(event.source(), EventSource::MarmotGroup { .. });
    let is_external = matches!(event.source(), EventSource::ExternalIcs { .. });
    let can_open_full = !is_marmot && !is_external && !event.naddr().is_empty();
    let naddr = event.naddr().to_string();

    rsx! {
        Modal {
            open: modal_open,
            title: event.title().to_string(),
            size: ModalSize::Md,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-3",
                match event {
                    UnifiedEvent::Calendar(cal) => {
                        let mls_rsvps = is_marmot
                            .then(|| marmot_rsvps_map.get(&cal.coordinate).cloned().unwrap_or_default());
                        rsx! {
                            CalendarEventEmbedCard {
                                event: cal,
                                compact: false,
                                show_rsvp_row: !is_external,
                                show_save: !is_marmot && !is_external,
                                mls_rsvps,
                            }
                        }
                    }
                    UnifiedEvent::Live(live) => rsx! {
                        crate::components::calendar::MeetingEmbedCard { live }
                    },
                }
                div { class: "flex items-center justify-between pt-2 border-t border-border",
                    if is_marmot {
                        span { class: "inline-flex items-center gap-1 text-xs text-emerald-600 dark:text-emerald-400",
                            LockIcon { class: "w-3.5 h-3.5".to_string() }
                            "End-to-end encrypted inside MLS group"
                        }
                    } else if is_external {
                        span { class: "text-xs text-muted-foreground", "Read-only external .ics event" }
                    } else {
                        div {}
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent transition",
                            onclick: move |_| on_close.call(()),
                            "Close"
                        }
                        if can_open_full {
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-xs rounded-lg bg-primary text-primary-foreground font-medium hover:opacity-90 transition",
                                onclick: move |_| {
                                    on_close.call(());
                                    nav.push(crate::route_paths::address(&naddr));
                                },
                                "Open Full Event →"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CalendarSettingsModal(on_close: EventHandler<()>) -> Element {
    let modal_open = use_signal(|| true);
    let current = SETTINGS.resolve().calendar().read().clone();
    let toast = consume_toast();

    rsx! {
        Modal {
            open: modal_open,
            title: "Calendar Preferences".to_string(),
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-4 text-sm",
                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Week starts on"
                    }
                    div { class: "grid grid-cols-3 gap-1.5",
                        for ws in [WeekStart::Monday, WeekStart::Sunday, WeekStart::Saturday] {
                            button {
                                key: "ws-{ws.as_str()}",
                                r#type: "button",
                                class: if current.week_starts_on == ws {
                                    "py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold"
                                } else {
                                    "py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium"
                                },
                                onclick: move |_| {
                                    spawn(settings_store::update_calendar_settings(move |s| {
                                        s.week_starts_on = ws;
                                    }));
                                },
                                "{ws.label()}"
                            }
                        }
                    }
                }
                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Time format"
                    }
                    div { class: "grid grid-cols-2 gap-1.5",
                        for (use_24, label) in [(false, "12-hour (2:30 PM)"), (true, "24-hour (14:30)")] {
                            button {
                                key: "tf-{use_24}",
                                r#type: "button",
                                class: if current.use_24h_time == use_24 {
                                    "py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold"
                                } else {
                                    "py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium"
                                },
                                onclick: move |_| {
                                    spawn(settings_store::update_calendar_settings(move |s| {
                                        s.use_24h_time = use_24;
                                    }));
                                },
                                "{label}"
                            }
                        }
                    }
                }
                div { class: "space-y-1.5",
                    label { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "OS event reminder lead time"
                    }
                    div { class: "grid grid-cols-5 gap-1",
                        for (mins, lbl) in [
                            (None, "Off"),
                            (Some(5), "5m"),
                            (Some(15), "15m"),
                            (Some(30), "30m"),
                            (Some(60), "1h"),
                        ] {
                            button {
                                key: "rem-{lbl}",
                                r#type: "button",
                                class: if current.reminder_lead_minutes == mins {
                                    "py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold"
                                } else {
                                    "py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium"
                                },
                                onclick: move |_| {
                                    if mins.is_some() && !crate::platform::os_notify::has_permission() {
                                        crate::platform::os_notify::request_permission();
                                    }
                                    spawn(settings_store::update_calendar_settings(move |s| {
                                        s.reminder_lead_minutes = mins;
                                    }));
                                    toast.success("Reminder preference updated".to_string(), ToastOptions::new());
                                },
                                "{lbl}"
                            }
                        }
                    }
                }
                div { class: "flex justify-end pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium",
                        onclick: move |_| on_close.call(()),
                        "Done"
                    }
                }
            }
        }
    }
}

#[component]
fn NewCalendarModal(on_close: EventHandler<()>, on_created: EventHandler<()>) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut title = use_signal(String::new);
    let mut desc = use_signal(String::new);
    let mut busy = use_signal(|| false);

    rsx! {
        Modal {
            open: modal_open,
            title: "Create Calendar (NIP-52)".to_string(),
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-3",
                div { class: "space-y-1",
                    label { class: "text-xs font-medium", "Calendar name *" }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "Bitcoin Meetups, Community Calls…",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium", "Description (optional)" }
                    textarea {
                        rows: "2",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "What events belong in this calendar?",
                        value: "{desc}",
                        oninput: move |e| desc.set(e.value()),
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-1.5 text-xs rounded-lg bg-primary text-primary-foreground font-medium disabled:opacity-50",
                        disabled: *busy.read() || title.read().trim().is_empty(),
                        onclick: move |_| {
                            let t = title.read().trim().to_string();
                            let d = desc.read().trim().to_string();
                            let toast_api = toast;
                            busy.set(true);
                            spawn(async move {
                                match calendar_store::publish_calendar_full(&t, &d, None, &[], None).await {
                                    Ok(_) => {
                                        toast_api.success("Calendar created".to_string(), ToastOptions::new());
                                        on_created.call(());
                                    }
                                    Err(e) => {
                                        toast_api.error(format!("Failed: {e}"), ToastOptions::new());
                                    }
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Creating…" } else { "Create Calendar" }
                    }
                }
            }
        }
    }
}

#[component]
fn AddIcsFeedModal(on_close: EventHandler<()>) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut name = use_signal(String::new);
    let mut url = use_signal(String::new);
    let mut color = use_signal(|| "#0ea5e9".to_string());
    let mut err = use_signal(|| None::<String>);

    rsx! {
        Modal {
            open: modal_open,
            title: "Add External .ics Calendar Feed".to_string(),
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Read-only iCalendar (.ics) overlay refreshed every 30 minutes. Note: on Web browsers, third-party URLs must allow CORS (or download & Import .ics)."
                }
                if let Some(ref msg) = *err.read() {
                    div { class: "p-2 rounded bg-destructive/10 text-destructive text-xs", "{msg}" }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium", "Feed name *" }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "Holidays, Work, Team Schedule",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium", "HTTPS .ics URL *" }
                    input {
                        r#type: "url",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "https://example.com/calendar.ics",
                        value: "{url}",
                        oninput: move |e| url.set(e.value()),
                    }
                }
                div { class: "flex items-center gap-2",
                    label { class: "text-xs font-medium", "Color" }
                    input {
                        r#type: "color",
                        class: "w-8 h-7 rounded border border-border cursor-pointer",
                        value: "{color}",
                        oninput: move |e| color.set(e.value()),
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-1.5 text-xs rounded-lg bg-primary text-primary-foreground font-medium disabled:opacity-50",
                        disabled: name.read().trim().is_empty() || url.read().trim().is_empty(),
                        onclick: move |_| {
                            let feed_name = name.read().trim().to_string();
                            let feed_url = url.read().trim().to_string();
                            let feed_color = color.read().clone();
                            if let Err(e) = crate::platform::http::validate_outbound_url(&feed_url, false) {
                                err.set(Some(e));
                                return;
                            }
                            let pref = ExternalIcsFeedPref {
                                id: format!("ics-{}", crate::platform::timestamp::now_millis()),
                                name: feed_name,
                                url: feed_url,
                                color: feed_color,
                                enabled: true,
                            };
                            let toast_api = toast;
                            spawn(async move {
                                settings_store::update_calendar_settings(move |s| {
                                    s.external_ics_feeds.push(pref);
                                })
                                .await;
                                toast_api.success("Added .ics feed".to_string(), ToastOptions::new());
                                on_close.call(());
                            });
                        },
                        "Add Feed"
                    }
                }
            }
        }
    }
}

#[component]
fn BlockTimeModal(
    blocks: Vec<AvailabilityBlock>,
    on_close: EventHandler<()>,
    on_changed: EventHandler<()>,
) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    let today = calendar_time::today_local_date(crate::platform::timestamp::now_secs());
    let mut block_date = use_signal(move || today.clone());
    let mut start_time = use_signal(|| "09:00".to_string());
    let mut end_time = use_signal(|| "12:00".to_string());
    let mut block_title = use_signal(String::new);
    let mut busy = use_signal(|| false);

    rsx! {
        Modal {
            open: modal_open,
            title: "Block Time (Kind 31927)".to_string(),
            size: ModalSize::Md,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-4",
                p { class: "text-xs text-muted-foreground",
                    "Mark unavailable windows on Nostr so your public Booking Links automatically exclude them."
                }
                div { class: "space-y-2.5 p-3 rounded-xl bg-muted/40 border border-border",
                    div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Date" }
                            input {
                                r#type: "date",
                                class: "w-full px-2.5 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{block_date}",
                                oninput: move |e| block_date.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Start" }
                            input {
                                r#type: "time",
                                class: "w-full px-2.5 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{start_time}",
                                oninput: move |e| start_time.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "End" }
                            input {
                                r#type: "time",
                                class: "w-full px-2.5 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{end_time}",
                                oninput: move |e| end_time.set(e.value()),
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-1.5 text-xs bg-background rounded-lg border border-border",
                        placeholder: "Optional label (e.g., Focus Time, Travel, Out of Office)",
                        value: "{block_title}",
                        oninput: move |e| block_title.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        class: "w-full py-2 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                        disabled: *busy.read(),
                        onclick: move |_| {
                            let d = block_date.read().clone();
                            let st = start_time.read().clone();
                            let et = end_time.read().clone();
                            let lbl = block_title.read().trim().to_string();
                            let Some(start_ts) = calendar_time::wall_clock_to_timestamp(&d, &st, None) else {
                                toast.error("Invalid start date/time".to_string(), ToastOptions::new());
                                return;
                            };
                            let Some(end_ts) = calendar_time::wall_clock_to_timestamp(&d, &et, None) else {
                                toast.error("Invalid end date/time".to_string(), ToastOptions::new());
                                return;
                            };
                            if end_ts <= start_ts {
                                toast.error("End time must be after start time".to_string(), ToastOptions::new());
                                return;
                            }
                            busy.set(true);
                            let toast_api = toast;
                            spawn(async move {
                                let title_opt = (!lbl.is_empty()).then_some(lbl.as_str());
                                match calendar_store::publish_availability_block(start_ts, end_ts, title_opt).await {
                                    Ok(_) => {
                                        block_title.set(String::new());
                                        // Enable the Busy Blocks layer automatically so the user sees it immediately.
                                        settings_store::update_calendar_settings(|s| {
                                            s.layer_visibility.busy_blocks = true;
                                        })
                                        .await;
                                        toast_api.success("Busy block published".to_string(), ToastOptions::new());
                                        on_changed.call(());
                                    }
                                    Err(e) => toast_api.error(format!("Failed: {e}"), ToastOptions::new()),
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Publishing…" } else { "+ Add Busy Block" }
                    }
                }

                if !blocks.is_empty() {
                    div { class: "space-y-1.5 max-h-56 overflow-y-auto scrollbar-styled",
                        h4 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Active Busy Blocks"
                        }
                        for blk in blocks.iter() {
                            {
                                let blk_del = blk.clone();
                                let range = calendar_time::format_event_range_local(
                                    &calendar_store::EventTime::Timestamp(blk.start),
                                    Some(&calendar_store::EventTime::Timestamp(blk.end)),
                                    use_24h,
                                );
                                let toast_api = toast;
                                rsx! {
                                    div {
                                        key: "blk-{blk.coordinate}",
                                        class: "flex items-center justify-between gap-2 p-2 rounded-lg border border-border text-xs",
                                        div { class: "min-w-0",
                                            div { class: "font-medium truncate",
                                                {blk.title.as_deref().filter(|s| !s.is_empty()).unwrap_or("Busy")}
                                            }
                                            div { class: "text-[11px] text-muted-foreground", "{range}" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "shrink-0 px-2 py-1 text-[11px] text-destructive hover:bg-destructive/10 rounded",
                                            onclick: move |_| {
                                                let blk_del = blk_del.clone();
                                                spawn(async move {
                                                    match calendar_store::delete_availability_block(&blk_del).await {
                                                        Ok(_) => {
                                                            toast_api.success("Deleted busy block".to_string(), ToastOptions::new());
                                                            on_changed.call(());
                                                        }
                                                        Err(e) => toast_api.error(format!("Delete failed: {e}"), ToastOptions::new()),
                                                    }
                                                });
                                            },
                                            "Delete"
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
}

#[component]
fn BookingLinksModal(
    templates: Vec<AvailabilityTemplate>,
    on_close: EventHandler<()>,
    on_changed: EventHandler<()>,
) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let local_tz = calendar_time::local_iana_timezone()
        .unwrap_or("UTC")
        .to_string();

    let mut title = use_signal(|| "30-Min Intro Call".to_string());
    let mut duration_mins = use_signal(|| 30u32);
    let mut buffer_after = use_signal(|| 10u32);
    let mut tz_input = use_signal(move || local_tz.clone());
    let mut start_hour = use_signal(|| "09:00".to_string());
    let mut end_hour = use_signal(|| "17:00".to_string());
    let mut sats_input = use_signal(String::new);
    let mut selected_days = use_signal(|| {
        vec![
            "MO".to_string(),
            "TU".to_string(),
            "WE".to_string(),
            "TH".to_string(),
            "FR".to_string(),
        ]
    });
    let mut busy = use_signal(|| false);

    let all_days: &[(&str, &str)] = &[
        ("MO", "Mon"),
        ("TU", "Tue"),
        ("WE", "Wed"),
        ("TH", "Thu"),
        ("FR", "Fri"),
        ("SA", "Sat"),
        ("SU", "Sun"),
    ];

    rsx! {
        Modal {
            open: modal_open,
            title: "Bookable Hours & Booking Links (Kind 31926)".to_string(),
            size: ModalSize::Lg,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-4 max-h-[75vh] overflow-y-auto scrollbar-styled pr-1",
                // Existing templates list
                if !templates.is_empty() {
                    div { class: "space-y-2",
                        h4 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Your Active Booking Links"
                        }
                        for tpl in templates.iter() {
                            {
                                let share_url = format!(
                                    "{}{}",
                                    get_canonical_external_origin(),
                                    crate::route_paths::address(&tpl.naddr)
                                );
                                let tpl_del = tpl.clone();
                                let naddr_open = tpl.naddr.clone();
                                let toast_api = toast;
                                rsx! {
                                    div {
                                        key: "tpl-{tpl.coordinate}",
                                        class: "flex flex-wrap items-center justify-between gap-2 p-3 rounded-xl border border-border bg-card text-xs",
                                        div { class: "min-w-0",
                                            div { class: "font-semibold text-foreground",
                                                if tpl.title.trim().is_empty() { "Bookable Hours" } else { "{tpl.title}" }
                                            }
                                            div { class: "text-[11px] text-muted-foreground flex items-center gap-1 flex-wrap",
                                                span { "{tpl.duration_minutes}m · {tpl.timezone.as_deref().unwrap_or(\"UTC\")}" }
                                                if let Some(sats) = tpl.amount_sats.filter(|&a| a > 0) {
                                                    span { class: "inline-flex items-center gap-0.5 text-amber-500 font-medium",
                                                        "·"
                                                        ZapIcon { class: "w-3 h-3".to_string() }
                                                        "{sats} sats"
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5",
                                            button {
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-lg border border-border hover:bg-accent font-medium",
                                                onclick: move |_| {
                                                    let u = share_url.clone();
                                                    spawn(async move {
                                                        match crate::platform::clipboard::copy_to_clipboard(&u).await {
                                                            Ok(()) => toast_api.success("Copied booking link".to_string(), ToastOptions::new()),
                                                            Err(e) => toast_api.error(format!("Copy failed: {e}"), ToastOptions::new()),
                                                        }
                                                    });
                                                },
                                                "Copy Link"
                                            }
                                            Link {
                                                to: crate::route_paths::address(&naddr_open),
                                                class: "px-2.5 py-1 rounded-lg bg-primary/10 text-primary hover:bg-primary/20 font-medium",
                                                onclick: move |_| on_close.call(()),
                                                "Open ↗"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-1 rounded-lg text-destructive hover:bg-destructive/10",
                                                onclick: move |_| {
                                                    let tpl_del = tpl_del.clone();
                                                    spawn(async move {
                                                        match calendar_store::delete_availability_template(&tpl_del).await {
                                                            Ok(_) => {
                                                                toast_api.success("Deleted booking link".to_string(), ToastOptions::new());
                                                                on_changed.call(());
                                                            }
                                                            Err(e) => toast_api.error(format!("Delete failed: {e}"), ToastOptions::new()),
                                                        }
                                                    });
                                                },
                                                "Delete"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Create New Bookable Hours Template Form
                div { class: "space-y-3 p-3.5 rounded-xl bg-muted/40 border border-border",
                    h4 { class: "text-xs font-semibold text-foreground", "+ Create New Booking Link" }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Title *" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-1.5 text-xs bg-background rounded-lg border border-border",
                                placeholder: "30-Min Office Hours",
                                value: "{title}",
                                oninput: move |e| title.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Timezone (IANA)" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-1.5 text-xs bg-background rounded-lg border border-border",
                                placeholder: "America/New_York",
                                value: "{tz_input}",
                                oninput: move |e| tz_input.set(e.value()),
                            }
                        }
                    }

                    div { class: "space-y-1",
                        label { class: "block text-[11px] font-medium text-muted-foreground", "Available Days" }
                        div { class: "flex flex-wrap gap-1.5",
                            for (code, label) in all_days.iter() {
                                {
                                    let code_str = (*code).to_string();
                                    let active = selected_days.read().contains(&code_str);
                                    rsx! {
                                        button {
                                            key: "day-btn-{code}",
                                            r#type: "button",
                                            class: if active {
                                                "px-2.5 py-1 text-xs rounded-lg bg-primary text-primary-foreground font-medium"
                                            } else {
                                                "px-2.5 py-1 text-xs rounded-lg bg-background border border-border hover:bg-accent"
                                            },
                                            onclick: move |_| {
                                                let mut cur = selected_days.read().clone();
                                                if let Some(pos) = cur.iter().position(|x| x == &code_str) {
                                                    cur.remove(pos);
                                                } else {
                                                    cur.push(code_str.clone());
                                                }
                                                selected_days.set(cur);
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "grid grid-cols-2 sm:grid-cols-4 gap-2",
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "From" }
                            input {
                                r#type: "time",
                                class: "w-full px-2 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{start_hour}",
                                oninput: move |e| start_hour.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "To" }
                            input {
                                r#type: "time",
                                class: "w-full px-2 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{end_hour}",
                                oninput: move |e| end_hour.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Duration (min)" }
                            select {
                                class: "w-full px-2 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{duration_mins}",
                                onchange: move |e| {
                                    if let Ok(v) = e.value().parse::<u32>() {
                                        duration_mins.set(v);
                                    }
                                },
                                option { value: "15", "15 min" }
                                option { value: "30", "30 min" }
                                option { value: "45", "45 min" }
                                option { value: "60", "60 min" }
                            }
                        }
                        div {
                            label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Buffer (min)" }
                            select {
                                class: "w-full px-2 py-1.5 text-xs bg-background rounded-lg border border-border",
                                value: "{buffer_after}",
                                onchange: move |e| {
                                    if let Ok(v) = e.value().parse::<u32>() {
                                        buffer_after.set(v);
                                    }
                                },
                                option { value: "0", "None" }
                                option { value: "5", "5 min" }
                                option { value: "10", "10 min" }
                                option { value: "15", "15 min" }
                            }
                        }
                    }

                    div {
                        label { class: "block text-[11px] font-medium text-muted-foreground mb-1", "Optional Suggested Fee (sats)" }
                        input {
                            r#type: "number",
                            min: "0",
                            class: "w-full px-3 py-1.5 text-xs bg-background rounded-lg border border-border",
                            placeholder: "Free (leave blank)",
                            value: "{sats_input}",
                            oninput: move |e| sats_input.set(e.value()),
                        }
                    }

                    button {
                        r#type: "button",
                        class: "w-full py-2 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                        disabled: *busy.read() || title.read().trim().is_empty() || selected_days.read().is_empty(),
                        onclick: move |_| {
                            let t = title.read().trim().to_string();
                            let dur = *duration_mins.read();
                            let buf = *buffer_after.read();
                            let tz = tz_input.read().trim().to_string();
                            let sh = start_hour.read().clone();
                            let eh = end_hour.read().clone();
                            let sats = sats_input.read().trim().parse::<u64>().ok().filter(|&v| v > 0);
                            let sched: Vec<(String, String, String)> = selected_days
                                .read()
                                .iter()
                                .map(|d| (d.clone(), sh.clone(), eh.clone()))
                                .collect();
                            busy.set(true);
                            let toast_api = toast;
                            spawn(async move {
                                match calendar_store::publish_availability_template(
                                    &t,
                                    dur,
                                    Some(dur),
                                    None,
                                    (buf > 0).then_some(buf),
                                    (!tz.is_empty()).then_some(tz.as_str()),
                                    Some(0),
                                    Some(14),
                                    sats,
                                    &sched,
                                )
                                .await
                                {
                                    Ok(naddr) => {
                                        let share_url = format!(
                                            "{}{}",
                                            get_canonical_external_origin(),
                                            crate::route_paths::address(&naddr)
                                        );
                                        let _ = crate::platform::clipboard::copy_to_clipboard(&share_url).await;
                                        toast_api.success(
                                            "Booking link published & copied to clipboard".to_string(),
                                            ToastOptions::new(),
                                        );
                                        on_changed.call(());
                                    }
                                    Err(e) => toast_api.error(format!("Publish failed: {e}"), ToastOptions::new()),
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Publishing…" } else { "Publish Booking Link" }
                    }
                }
            }
        }
    }
}

fn format_month_header(date_str: &str) -> String {
    NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map(|d| d.format("%B %Y").to_string())
        .unwrap_or_else(|_| date_str.to_string())
}

fn shift_days(date_str: &str, delta: i64) -> String {
    NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map(|d| (d + Duration::days(delta)).format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| date_str.to_string())
}

fn shift_months(date_str: &str, delta: i32) -> String {
    let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return date_str.to_string();
    };
    let shifted = if delta >= 0 {
        d.checked_add_months(Months::new(delta as u32))
    } else {
        d.checked_sub_months(Months::new(delta.unsigned_abs()))
    };
    shifted
        .unwrap_or(d)
        .with_day(1)
        .unwrap_or(d)
        .format("%Y-%m-%d")
        .to_string()
}
