//! Availability Template / Bookable Hours Viewer (Kind `31926`)
//!
//! Renders a host's published NIP-52 Kind `31926` availability schedule,
//! subtracts their Kind `31927` busy blocks and upcoming hosted events,
//! converts available slots into the guest's local timezone, and sends
//! booking requests over encrypted NIP-17 DM.

use crate::components::icons::{CalendarDaysIcon, ClockIcon, CopyIcon, TrashIcon};
use crate::components::viewers::viewer_shell::ViewerShell;
use crate::components::AuthorHeader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::stores::calendar_store::{self, AvailabilityTemplate, AvailableSlot};
use crate::stores::settings_store::{get_canonical_external_origin, AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, profiles};
use crate::utils::calendar_time;
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::BTreeMap;

#[component]
pub fn AvailabilityViewer(naddr: String) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let my_pk = auth_store::get_pubkey();

    let mut template = use_signal(|| None::<AvailabilityTemplate>);
    let mut busy_intervals = use_signal(Vec::<(u64, u64)>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut selected_day = use_signal(String::new);
    let mut selected_slot = use_signal(|| None::<AvailableSlot>);
    let mut guest_note = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let mut booked = use_signal(|| false);
    let mut deleting = use_signal(|| false);
    let guard = use_stale_guard();

    use_effect(use_reactive((&naddr,), move |(addr,)| {
        let stamp = guard.bump();
        template.set(None);
        busy_intervals.set(Vec::new());
        selected_day.set(String::new());
        loading.set(true);
        error.set(None);
        selected_slot.set(None);
        booked.set(false);
        spawn(async move {
            match calendar_store::fetch_availability_template_by_naddr(&addr).await {
                Ok(Some(tpl)) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    profiles::queue_profile_request(tpl.pubkey.clone());
                    let host_pk = tpl.pubkey.clone();
                    template.set(Some(tpl));
                    loading.set(false);
                    let intervals = calendar_store::fetch_host_busy_intervals(&host_pk).await;
                    if !guard.is_stale(stamp) {
                        busy_intervals.set(intervals);
                    }
                }
                Ok(None) => {
                    if !guard.is_stale(stamp) {
                        // Leave `error` as `None` so `ViewerShell` renders `ViewerNotFound`.
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(format!("Failed to load booking page: {e}")));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    // Compute available slots over the next 14 days grouped by viewer's local date.
    let slots_by_local_day = use_memo(move || {
        let Some(ref tpl) = *template.read() else {
            return BTreeMap::<String, Vec<AvailableSlot>>::new();
        };
        let now = crate::platform::timestamp::now_secs();
        let start_date_in_host_tz = tpl
            .timezone
            .as_deref()
            .and_then(|tz| calendar_time::timestamp_to_wall_clock(now, Some(tz)))
            .map(|(d, _)| d)
            .unwrap_or_else(|| calendar_time::today_local_date(now));
        let horizon = tpl
            .max_advance_days
            .map(|d| (d as usize).clamp(1, 30))
            .unwrap_or(14);
        let slots = calendar_time::compute_available_slots(
            tpl,
            &busy_intervals.read(),
            &start_date_in_host_tz,
            horizon,
            now,
        );
        let mut grouped: BTreeMap<String, Vec<AvailableSlot>> = BTreeMap::new();
        for slot in slots {
            if let Some(dt) = calendar_time::local_datetime_from_ts(slot.start) {
                let day_key = dt.format("%Y-%m-%d").to_string();
                grouped.entry(day_key).or_default().push(slot);
            }
        }
        grouped
    });

    // Keep selected_day pointed at the first available date when slots hydrate.
    use_effect(move || {
        let map = slots_by_local_day.read();
        let cur = selected_day.peek().clone();
        if (cur.is_empty() || !map.contains_key(&cur))
            && let Some(first_day) = map.keys().next()
        {
            selected_day.set(first_day.clone());
        }
    });

    let tpl_opt = template.read().clone();
    let title_str = tpl_opt
        .as_ref()
        .map(|t| {
            if t.title.trim().is_empty() {
                "Bookable Hours".to_string()
            } else {
                t.title.clone()
            }
        })
        .unwrap_or_else(|| "Bookable Hours".to_string());

    let local_tz = calendar_time::local_iana_timezone().unwrap_or("Local time");
    let content: Option<Element> = tpl_opt.map(|tpl| {
        let is_host = my_pk.as_deref() == Some(tpl.pubkey.as_str());
        let host_profile = profiles::get_profile_tracked(&tpl.pubkey);
        let host_name = host_profile
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&tpl.pubkey));
        let host_pic = host_profile.as_ref().and_then(|p| p.picture.clone());
        let share_url = format!(
            "{}{}",
            get_canonical_external_origin(),
            crate::route_paths::address(&tpl.naddr)
        );
        let grouped = slots_by_local_day.read();
        let active_day = selected_day.read().clone();
        let active_slots = grouped.get(&active_day).cloned().unwrap_or_default();

        rsx! {
                        div { class: "p-4 pb-16 max-w-3xl mx-auto space-y-5",
                            // Header Card
                            div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                div { class: "flex items-start justify-between gap-3 flex-wrap",
                                    div { class: "space-y-1.5 min-w-0",
                                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-xs font-medium",
                                            CalendarDaysIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Bookable Hours"
                                        }
                                        h1 { class: "text-xl sm:text-2xl font-bold text-foreground",
                                            if tpl.title.trim().is_empty() { "Book Time" } else { "{tpl.title}" }
                                        }
                                        AuthorHeader {
                                            pubkey: tpl.pubkey.clone(),
                                            name: host_name.clone(),
                                            picture: host_pic,
                                            avatar_class: "w-6 h-6 rounded-full".to_string(),
                                            disc_class: "bg-primary/20 text-primary text-[10px] font-bold".to_string(),
                                            name_class: "text-sm text-muted-foreground hover:underline".to_string(),
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent transition",
                                            onclick: {
                                                let url = share_url.clone();
                                                let toast_api = toast;
                                                move |_| {
                                                    let url = url.clone();
                                                    spawn(async move {
                                                        match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                                            Ok(()) => toast_api.success("Copied booking link".to_string(), ToastOptions::new()),
                                                            Err(e) => toast_api.error(format!("Copy failed: {e}"), ToastOptions::new()),
                                                        }
                                                    });
                                                }
                                            },
                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Copy Link"
                                        }
                                        if is_host {
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg border border-destructive/40 text-destructive hover:bg-destructive/10 transition disabled:opacity-50",
                                                disabled: *deleting.read(),
                                                onclick: {
                                                    let tpl_del = tpl.clone();
                                                    let toast_api = toast;
                                                    move |_| {
                                                        let tpl_del = tpl_del.clone();
                                                        deleting.set(true);
                                                        spawn(async move {
                                                            match calendar_store::delete_availability_template(&tpl_del).await {
                                                                Ok(_) => {
                                                                    toast_api.success("Deleted booking link".to_string(), ToastOptions::new());
                                                                    nav.push(crate::route_paths::calendar());
                                                                }
                                                                Err(e) => {
                                                                    toast_api.error(format!("Delete failed: {e}"), ToastOptions::new());
                                                                    deleting.set(false);
                                                                }
                                                            }
                                                        });
                                                    }
                                                },
                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                if *deleting.read() { "Deleting…" } else { "Delete" }
                                            }
                                        }
                                    }
                                }

                                // Metadata chips
                                div { class: "flex flex-wrap gap-2 text-xs text-muted-foreground",
                                    span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-muted",
                                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{tpl.duration_minutes} min"
                                    }
                                    if let Some(ref tz) = tpl.timezone {
                                        span { class: "px-2.5 py-1 rounded-lg bg-muted", "Host TZ: {tz}" }
                                    }
                                    span { class: "px-2.5 py-1 rounded-lg bg-muted", "Shown in: {local_tz}" }
                                    if let Some(sats) = tpl.amount_sats.filter(|&a| a > 0) {
                                        span { class: "px-2.5 py-1 rounded-lg bg-amber-500/15 text-amber-700 dark:text-amber-300 font-medium",
                                            "⚡ {sats} sats"
                                        }
                                    }
                                }
                            }

                            // Booking Confirmation State
                            if *booked.read() {
                                div { class: "rounded-2xl border border-emerald-500/30 bg-emerald-500/10 p-5 space-y-2 text-center",
                                    div { class: "text-3xl", "✅" }
                                    h2 { class: "text-lg font-bold text-foreground", "Booking Request Sent!" }
                                    p { class: "text-sm text-muted-foreground",
                                        "Your encrypted NIP-17 DM request was sent to {host_name}. Continue the conversation in your DMs once they confirm."
                                    }
                                    div { class: "pt-2 flex justify-center gap-2",
                                        Link {
                                            to: crate::route_paths::dms(),
                                            class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90",
                                            "Open DMs"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent",
                                            onclick: move |_| {
                                                booked.set(false);
                                                selected_slot.set(None);
                                                guest_note.set(String::new());
                                            },
                                            "Request Another Slot"
                                        }
                                    }
                                }
                            } else if grouped.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-2",
                                    div { class: "text-3xl", "🗓️" }
                                    h3 { class: "font-semibold text-foreground", "No open slots in the upcoming window" }
                                    p { class: "text-sm text-muted-foreground",
                                        "All configured hours are either blocked or outside the advance booking window."
                                    }
                                }
                            } else {
                                // Day selector pills
                                div { class: "space-y-2",
                                    h2 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                        "1. Choose a Day"
                                    }
                                    div { class: "flex gap-2 overflow-x-auto pb-1",
                                        for (day_key, day_slots) in grouped.iter() {
                                            {
                                                let dk = day_key.clone();
                                                let is_active = dk == active_day;
                                                let count = day_slots.len();
                                                let label = chrono::NaiveDate::parse_from_str(&dk, "%Y-%m-%d")
                                                    .map(|d| d.format("%a, %b %-d").to_string())
                                                    .unwrap_or_else(|_| dk.clone());
                                                rsx! {
                                                    button {
                                                        key: "day-{dk}",
                                                        r#type: "button",
                                                        class: if is_active {
                                                            "shrink-0 px-3 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-medium transition"
                                                        } else {
                                                            "shrink-0 px-3 py-2 rounded-xl bg-muted hover:bg-accent text-foreground text-xs font-medium transition"
                                                        },
                                                        onclick: move |_| {
                                                            selected_day.set(dk.clone());
                                                            selected_slot.set(None);
                                                        },
                                                        div { "{label}" }
                                                        div { class: "text-[10px] opacity-80", "{count} open" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Time slots grid for chosen day
                                div { class: "space-y-2",
                                    h2 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                        "2. Choose a Time ({local_tz})"
                                    }
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2",
                                        for slot in active_slots.iter() {
                                            {
                                                let s = slot.clone();
                                                let is_sel = selected_slot.read().as_ref() == Some(&s);
                                                let label = calendar_time::local_datetime_from_ts(s.start)
                                                    .map(|dt| calendar_time::format_dt_time(&dt, use_24h))
                                                    .unwrap_or_else(|| s.start.to_string());
                                                rsx! {
                                                    button {
                                                        key: "slot-{s.start}",
                                                        r#type: "button",
                                                        class: if is_sel {
                                                            "px-3 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold transition"
                                                        } else {
                                                            "px-3 py-2.5 rounded-xl border border-border bg-card hover:border-primary/60 hover:bg-accent text-sm font-medium transition"
                                                        },
                                                        onclick: move |_| selected_slot.set(Some(s.clone())),
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Confirm & Request Booking Panel
                                if let Some(slot) = selected_slot.read().clone() {
                                    {
                                        let slot_local = calendar_time::format_event_range_local(
                                            &calendar_store::EventTime::Timestamp(slot.start),
                                            Some(&calendar_store::EventTime::Timestamp(slot.end)),
                                            use_24h,
                                        );
                                        let tpl_send = tpl.clone();
                                        let toast_api = toast;
                                        rsx! {
                                            div { class: "rounded-2xl border border-primary/30 bg-card p-5 space-y-3",
                                                div {
                                                    p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                                        "3. Confirm Request"
                                                    }
                                                    p { class: "text-sm font-semibold text-foreground mt-1", "{slot_local}" }
                                                }
                                                if is_host {
                                                    p { class: "text-xs text-muted-foreground",
                                                        "This is your own booking page — copy the link above to share it with guests."
                                                    }
                                                } else if !is_authenticated {
                                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                        p { class: "text-xs text-muted-foreground",
                                                            "Sign in to send an encrypted NIP-17 DM booking request."
                                                        }
                                                        Link {
                                                            to: crate::route_paths::settings(),
                                                            class: "px-3.5 py-2 text-xs font-medium rounded-lg bg-primary text-primary-foreground",
                                                            "Sign In"
                                                        }
                                                    }
                                                } else {
                                                    textarea {
                                                        class: "w-full px-3 py-2 text-sm bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden resize-none",
                                                        rows: "3",
                                                        placeholder: "Optional message (topic, agenda, or contact details)…",
                                                        value: "{guest_note}",
                                                        oninput: move |e| guest_note.set(e.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 transition disabled:opacity-50",
                                                        disabled: *sending.read(),
                                                        onclick: move |_| {
                                                            let tpl_send = tpl_send.clone();
                                                            let slot_send = slot.clone();
                                                            let note_val = guest_note.read().clone();
                                                            sending.set(true);
                                                            spawn(async move {
                                                                match calendar_store::send_booking_request_dm(
                                                                    &tpl_send.pubkey,
                                                                    &tpl_send,
                                                                    &slot_send,
                                                                    &note_val,
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => {
                                                                        booked.set(true);
                                                                        toast_api.success(
                                                                            "Booking request sent via NIP-17 DM".to_string(),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                    Err(e) => {
                                                                        toast_api.error(
                                                                            format!("Failed to send request: {e}"),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                }
                                                                sending.set(false);
                                                            });
                                                        },
                                                        if *sending.read() {
                                                            "Sending Encrypted Request…"
                                                        } else {
                                                            "Request Booking via NIP-17 DM"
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
    });

    rsx! {
        ViewerShell {
            back_to: Some(crate::route_paths::calendar().into()),
            back_label: "Calendar".to_string(),
            title: title_str,
            max_width: "max-w-3xl",
            what: "booking page".to_string(),
            not_found_picture: "🗓️".to_string(),
            loading: ReadSignal::from(loading),
            error: ReadSignal::from(error),
            content,
        }
    }
}
