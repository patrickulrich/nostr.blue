//! NIP-52 Calendar Collection Viewer (Kind `31924`).
//!
//! Displays a curated calendar collection: cover banner, creator header,
//! summary, hashtags, Subscribe / Subscribed CTA, bulk `.ics` export,
//! upcoming/past event filter, and owner event-removal controls.

use nostrblue_protocol::CompactSortExt;
use crate::components::calendar::CalendarEventEmbedCard;
use crate::components::icons::CalendarDaysIcon;
use crate::components::viewers::ViewerShell;
use crate::components::AuthorHeader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::calendar_store::{self, Calendar, CalendarEvent, UnifiedEvent};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles;
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, SubscribedCalendarPref, SETTINGS,
};
use crate::utils::ics;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CollectionTab {
    Upcoming,
    Past,
    All,
}

#[component]
pub fn CalendarCollectionViewer(naddr: String) -> Element {
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let my_pubkey = auth_store::get_pubkey();

    let mut calendar = use_signal(|| None::<Calendar>);
    let mut events = use_signal(Vec::<CalendarEvent>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut tab = use_signal(|| CollectionTab::Upcoming);
    let mut sub_busy = use_signal(|| false);
    let mut removing_coord = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    use_effect(use_reactive(&naddr, move |addr: String| {
        let stamp = guard.bump();
        loading.set(true);
        error.set(None);
        calendar.set(None);
        events.set(Vec::new());
        spawn(async move {
            match calendar_store::fetch_calendar_by_naddr(&addr).await {
                Ok(Some(cal)) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    profiles::queue_profile_request(cal.pubkey.clone());
                    let coords = cal.event_refs.clone();
                    calendar.set(Some(cal));
                    loading.set(false);
                    if !coords.is_empty()
                        && let Ok(fetched) =
                            calendar_store::fetch_events_by_coordinates_batch(&coords).await
                        && !guard.is_stale(stamp)
                    {
                        let mut cals: Vec<CalendarEvent> = fetched
                            .into_iter()
                            .filter_map(|u| match u {
                                UnifiedEvent::Calendar(c) => Some(c),
                                UnifiedEvent::Live(_) => None,
                            })
                            .collect();
                        cals.sort_compact_by_key(|e| e.start_timestamp());
                        let rsvp_coords: Vec<String> =
                            cals.iter().map(|e| e.coordinate.clone()).collect();
                        events.set(cals);
                        let _ = calendar_store::fetch_rsvps_batch(&rsvp_coords).await;
                    }
                }
                Ok(None) => {
                    if !guard.is_stale(stamp) {
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    let cal_opt = calendar.read().clone();
    let header_title = cal_opt
        .as_ref()
        .map(|c| c.title.clone())
        .unwrap_or_else(|| "Calendar".to_string());

    let content = cal_opt.map(|cal| {
        let is_owner = my_pubkey.as_deref() == Some(cal.pubkey.as_str());
        let subscribed = SETTINGS
            .resolve()
            .calendar()
            .read()
            .subscribed_calendars
            .iter()
            .any(|c| c.coordinate == cal.coordinate);

        let meta = profiles::get_profile_tracked(&cal.pubkey);
        let creator_name = meta
            .as_ref()
            .and_then(profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&cal.pubkey));
        let creator_pic = meta.and_then(|m| m.picture);

        let now = crate::platform::timestamp::now_secs();
        let all_events = events.read().clone();
        let active_tab = *tab.read();
        let filtered: Vec<CalendarEvent> = all_events
            .iter()
            .filter(|ev| {
                let end_ts = ev
                    .end_timestamp()
                    .unwrap_or_else(|| ev.start_timestamp().saturating_add(86400));
                match active_tab {
                    CollectionTab::Upcoming => end_ts >= now && !ev.is_cancelled(),
                    CollectionTab::Past => end_ts < now || ev.is_cancelled(),
                    CollectionTab::All => true,
                }
            })
            .cloned()
            .collect();

        let cal_for_sub = cal.clone();
        let cal_for_export = cal.clone();
        let events_for_export = all_events.clone();
        let cal_d_tag = cal.d_tag.clone();

        rsx! {
            div { class: "p-4 space-y-6",
                // Header card
                div { class: "rounded-2xl border border-border bg-card overflow-hidden",
                    if let Some(img_url) = cal.image.as_deref().filter(|u| is_valid_http_url(u)) {
                        div { class: "h-48 w-full overflow-hidden bg-muted",
                            img {
                                src: "{img_url}",
                                alt: "{cal.title}",
                                class: "w-full h-full object-cover",
                                referrerpolicy: "no-referrer",
                            }
                        }
                    }
                    div { class: "p-5 space-y-4",
                        div { class: "flex items-start justify-between gap-4 flex-wrap",
                            div { class: "space-y-1.5 min-w-0 flex-1",
                                div { class: "flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-primary",
                                    CalendarDaysIcon { class: "w-4 h-4".to_string() }
                                    "NIP-52 Calendar · {cal.event_refs.len()} events"
                                }
                                h2 { class: "text-2xl font-bold text-foreground", "{cal.title}" }
                                if let Some(desc) = cal
                                    .summary
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .or_else(|| {
                                        let c = cal.content.trim();
                                        (!c.is_empty()).then_some(c)
                                    })
                                {
                                    p { class: "text-sm text-muted-foreground whitespace-pre-wrap", "{desc}" }
                                }
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                if has_signer {
                                    button {
                                        r#type: "button",
                                        class: if subscribed {
                                            "px-4 py-2 rounded-lg text-sm font-medium bg-primary/15 text-primary border border-primary/30 hover:bg-primary/25 transition"
                                        } else {
                                            "px-4 py-2 rounded-lg text-sm font-medium bg-primary text-primary-foreground hover:opacity-90 transition"
                                        },
                                        disabled: *sub_busy.read(),
                                        onclick: move |_| {
                                            if *sub_busy.read() {
                                                return;
                                            }
                                            let coord = cal_for_sub.coordinate.clone();
                                            let label = cal_for_sub.title.clone();
                                            let is_sub = subscribed;
                                            let toast_api = toast;
                                            sub_busy.set(true);
                                            spawn(async move {
                                                settings_store::update_calendar_settings(move |s| {
                                                    if is_sub {
                                                        s.subscribed_calendars.retain(|c| c.coordinate != coord);
                                                    } else if !s.subscribed_calendars.iter().any(|c| c.coordinate == coord) {
                                                        s.subscribed_calendars.push(SubscribedCalendarPref {
                                                            coordinate: coord,
                                                            label: Some(label),
                                                            color: "#6366f1".to_string(),
                                                            visible: true,
                                                        });
                                                    }
                                                })
                                                .await;
                                                toast_api.success(
                                                    if is_sub {
                                                        "Unsubscribed from calendar".to_string()
                                                    } else {
                                                        "Subscribed — events now appear in /calendar".to_string()
                                                    },
                                                    ToastOptions::new(),
                                                );
                                                sub_busy.set(false);
                                            });
                                        },
                                        if subscribed { "Subscribed ✓" } else { "Subscribe" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-lg text-sm font-medium border border-border bg-background hover:bg-accent transition",
                                    onclick: move |_| {
                                        let content = ics::export_calendar_collection_to_ics(
                                            Some(&cal_for_export.title),
                                            cal_for_export.summary.as_deref(),
                                            &events_for_export,
                                        );
                                        let filename = ics::safe_ics_filename(&cal_for_export.title, "calendar");
                                        match crate::platform::download::save_file(
                                            &filename,
                                            &content,
                                            "text/calendar;charset=utf-8",
                                        ) {
                                            Ok(()) => toast.success("Exported calendar .ics".to_string(), ToastOptions::new()),
                                            Err(e) => toast.error(format!("Export failed: {e}"), ToastOptions::new()),
                                        }
                                    },
                                    "Export .ics"
                                }
                            }
                        }

                        if !cal.hashtags.is_empty() {
                            div { class: "flex flex-wrap gap-1.5",
                                for tag in cal.hashtags.iter() {
                                    span {
                                        key: "cal-tag-{tag}",
                                        class: "px-2.5 py-0.5 rounded-full bg-muted text-muted-foreground text-xs",
                                        "#{tag}"
                                    }
                                }
                            }
                        }

                        div { class: "pt-3 border-t border-border/60",
                            AuthorHeader {
                                pubkey: cal.pubkey.clone(),
                                name: creator_name,
                                picture: creator_pic,
                            }
                        }
                    }
                }

                // Filter tabs
                div { class: "flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-center gap-1.5",
                        for (mode, label) in [
                            (CollectionTab::Upcoming, "Upcoming"),
                            (CollectionTab::Past, "Past"),
                            (CollectionTab::All, "All"),
                        ] {
                            button {
                                key: "tab-{label}",
                                r#type: "button",
                                class: if active_tab == mode {
                                    "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground"
                                } else {
                                    "px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:bg-accent"
                                },
                                onclick: move |_| tab.set(mode),
                                "{label}"
                            }
                        }
                    }
                    span { class: "text-xs text-muted-foreground",
                        "{filtered.len()} event(s)"
                    }
                }

                // Event list
                if filtered.is_empty() {
                    div { class: "text-center py-12 rounded-xl border border-dashed border-border text-muted-foreground",
                        p { class: "text-sm", "No events in this view." }
                    }
                } else {
                    div { class: "space-y-3",
                        for ev in filtered {
                            {
                                let ev_coord = ev.coordinate.clone();
                                let d_tag = cal_d_tag.clone();
                                let is_removing = removing_coord.read().as_deref() == Some(ev_coord.as_str());
                                rsx! {
                                    div { key: "cc-ev-{ev.coordinate}", class: "space-y-1",
                                        CalendarEventEmbedCard {
                                            event: ev,
                                            compact: false,
                                            show_rsvp_row: true,
                                            show_save: true,
                                        }
                                        if is_owner && has_signer {
                                            div { class: "flex justify-end px-1",
                                                button {
                                                    r#type: "button",
                                                    class: "text-xs text-destructive hover:underline",
                                                    disabled: is_removing,
                                                    onclick: move |_| {
                                                        let d_tag = d_tag.clone();
                                                        let ev_coord = ev_coord.clone();
                                                        let toast_api = toast;
                                                        removing_coord.set(Some(ev_coord.clone()));
                                                        spawn(async move {
                                                            match calendar_store::update_calendar_membership(
                                                                &d_tag, &ev_coord, false,
                                                            )
                                                            .await
                                                            {
                                                                Ok(()) => {
                                                                    events.write().retain(|e| e.coordinate != ev_coord);
                                                                    if let Some(c) = calendar.write().as_mut() {
                                                                        c.event_refs.retain(|r| r != &ev_coord);
                                                                    }
                                                                    toast_api.success("Removed from calendar".to_string(), ToastOptions::new());
                                                                }
                                                                Err(e) => {
                                                                    toast_api.error(format!("Remove failed: {e}"), ToastOptions::new());
                                                                }
                                                            }
                                                            removing_coord.set(None);
                                                        });
                                                    },
                                                    if is_removing { "Removing..." } else { "Remove from calendar" }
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
    });

    rsx! {
        ViewerShell {
            back_to: Route::Events {},
            back_label: "Events".to_string(),
            title: header_title,
            max_width: "max-w-4xl",
            what: "calendar".to_string(),
            not_found_picture: "📅".to_string(),
            loading: ReadSignal::from(loading),
            error: ReadSignal::from(error),
            content,
        }
    }
}
