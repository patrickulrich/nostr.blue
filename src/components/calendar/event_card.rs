//! Event Card Component
//!
//! Display card for NIP-52 calendar events and NIP-53 live activities.
//! Uses `calendar_time` for local timezone formatting (respecting `CalendarSettings.use_24h`),
//! O(1) reactive RSVP counts, private-by-default NIP-51 bookmarking, and quick actions.

use crate::components::icons::{
    BookmarkIcon, CalendarDaysIcon, ClockOutlineIcon, ExternalLinkIcon, LockIcon,
    MapPinOutlineAltIcon, UsersGroupOutlineIcon, VideoCameraAltIcon,
};
use crate::components::{SensitiveContent, UserAvatar};
use crate::routes::Route;
use crate::stores::bookmarks;
use crate::stores::calendar_store::{
    self, EventSource, RsvpStatus, UnifiedEvent,
};
use crate::stores::nostr_client::{is_following_cached, HAS_SIGNER};
use crate::stores::profiles;
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::utils::calendar_time;
use crate::utils::ics;
use crate::utils::time::format_relative_time;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::types::time::Timestamp;
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};

fn get_event_detail_route(event: &UnifiedEvent) -> Route {
    Route::AddressViewer {
        address: event.naddr().to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EventStatus {
    Cancelled,
    Live,
    HappeningNow,
    Upcoming,
    Ended,
    None,
}

fn get_event_status(event: &UnifiedEvent, now_secs: u64) -> EventStatus {
    if event.is_cancelled() {
        return EventStatus::Cancelled;
    }
    if event.is_live() {
        return EventStatus::Live;
    }
    let start_ts = event.start_timestamp();
    if start_ts == 0 {
        return EventStatus::None;
    }
    let end_ts = event
        .end_timestamp()
        .unwrap_or_else(|| start_ts.saturating_add(if event.is_all_day() { 86400 } else { 3600 }));
    if now_secs >= start_ts && now_secs < end_ts {
        EventStatus::HappeningNow
    } else if now_secs < start_ts {
        EventStatus::Upcoming
    } else {
        EventStatus::Ended
    }
}

fn render_badges(event: &UnifiedEvent, now_secs: u64) -> Element {
    let status = get_event_status(event, now_secs);
    let countdown = if !event.is_cancelled() && event.start_timestamp() > 0 {
        let end_ts = event.end_timestamp().unwrap_or_else(|| {
            event
                .start_timestamp()
                .saturating_add(if event.is_all_day() { 86400 } else { 3600 })
        });
        calendar_time::format_relative_countdown(event.start_timestamp(), end_ts, now_secs)
            .unwrap_or_default()
    } else {
        String::new()
    };

    rsx! {
        match status {
            EventStatus::Cancelled => rsx! {
                div { class: "absolute top-2 left-2 px-2 py-0.5 bg-destructive text-destructive-foreground text-[11px] font-bold rounded shadow uppercase",
                    "CANCELLED"
                }
            },
            EventStatus::Live => rsx! {
                div { class: "absolute top-2 left-2 px-2 py-0.5 bg-red-600 text-white text-[11px] font-bold rounded shadow animate-pulse",
                    "LIVE"
                }
            },
            EventStatus::HappeningNow => rsx! {
                div { class: "absolute top-2 left-2 px-2 py-0.5 bg-red-600 text-white text-[11px] font-bold rounded shadow animate-pulse",
                    "HAPPENING NOW"
                }
            },
            EventStatus::Upcoming => rsx! {
                if !countdown.is_empty() {
                    div { class: "absolute top-2 left-2 px-2 py-0.5 bg-background/90 backdrop-blur text-foreground text-[11px] font-semibold rounded shadow",
                        "{countdown}"
                    }
                }
            },
            EventStatus::Ended => rsx! {
                div { class: "absolute top-2 left-2 px-2 py-0.5 bg-muted/90 text-muted-foreground text-[11px] font-bold rounded",
                    "ENDED"
                }
            },
            EventStatus::None => rsx! {},
        }
    }
}

fn format_unified_time_local(event: &UnifiedEvent, use_24h: bool) -> String {
    match event {
        UnifiedEvent::Calendar(cal) => {
            calendar_time::format_event_range_local(&cal.start, cal.end.as_ref(), use_24h)
        }
        UnifiedEvent::Live(_) => {
            let ts = event.start_timestamp();
            if ts == 0 {
                return "TBD".to_string();
            }
            calendar_time::local_datetime_from_ts(ts)
                .map(|dt| {
                    format!(
                        "{} at {}",
                        dt.format("%a, %b %-d"),
                        calendar_time::format_dt_time(&dt, use_24h)
                    )
                })
                .unwrap_or_else(|| "TBD".to_string())
        }
    }
}

fn date_tile_for_unified(event: &UnifiedEvent) -> (String, String) {
    match event {
        UnifiedEvent::Calendar(cal) => calendar_time::date_tile_parts(&cal.start),
        UnifiedEvent::Live(_) => {
            let ts = event.start_timestamp();
            if ts == 0 {
                ("LIVE".to_string(), "•".to_string())
            } else {
                calendar_time::local_date_from_ts(ts)
                    .map(|d| (d.format("%b").to_string().to_uppercase(), d.format("%-d").to_string()))
                    .unwrap_or_else(|| ("TBD".to_string(), "—".to_string()))
            }
        }
    }
}

fn get_location_info(event: &UnifiedEvent) -> Option<(String, bool)> {
    if let Some(venue) = event.venue_name() {
        return Some((venue.to_string(), event.is_online()));
    }
    let first = event.locations().first()?;
    if first.is_empty() {
        return None;
    }
    Some((first.to_string(), event.is_online()))
}

#[component]
pub fn EventCard(
    event: UnifiedEvent,
    #[props(default = None)] content_warning: Option<Option<String>>,
) -> Element {
    let visibility = crate::stores::social::content_policy::use_metadata_visibility(
        event.event_id().to_string(),
        event.pubkey().to_string(),
        event.created_at(),
        format!("{} {}", event.title(), event.summary().unwrap_or("")),
    );
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let nav = navigator();
    let toast = consume_toast();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    let has_signer = *HAS_SIGNER.read();
    let now_secs = crate::platform::timestamp::now_secs();

    let mut menu_open = use_signal(|| false);
    let mut rsvp_busy = use_signal(|| false);
    let mut save_busy = use_signal(|| false);

    let is_marmot = matches!(event.source(), EventSource::MarmotGroup { .. });
    let is_external_ics = matches!(event.source(), EventSource::ExternalIcs { .. });
    let is_cancelled = event.is_cancelled();
    let can_open = !is_marmot && !is_external_ics && !event.naddr().is_empty();

    let time_display = format_unified_time_local(&event, use_24h);
    let (tile_month, tile_day) = date_tile_for_unified(&event);
    let location_info = get_location_info(&event);

    let (rsvp_count, my_status, follows_going): (usize, Option<RsvpStatus>, Vec<String>) =
        if event.is_calendar_event() && !is_marmot && !is_external_ics {
            let rsvps = calendar_store::get_rsvps_tracked(event.coordinate());
            let count = rsvps
                .iter()
                .filter(|r| r.status == RsvpStatus::Accepted)
                .count();
            let mine =
                calendar_store::get_my_rsvp_tracked(event.coordinate()).map(|r| r.status);
            let friends = rsvps
                .iter()
                .filter(|r| r.status == RsvpStatus::Accepted && is_following_cached(&r.pubkey))
                .take(3)
                .map(|r| r.pubkey.clone())
                .collect();
            (count, mine, friends)
        } else {
            (0, None, Vec::new())
        };

    let is_saved = !is_marmot && !is_external_ics && bookmarks::is_bookmarked(event.coordinate());
    let all_hashtags = event.hashtags();
    let hashtags: Vec<(usize, &str)> = all_hashtags.iter().take(3).copied().enumerate().collect();
    let extra_tags = all_hashtags.len().saturating_sub(3);
    let detail_route = get_event_detail_route(&event);

    let coord_for_rsvp = event.coordinate().to_string();
    let author_for_rsvp = event.pubkey().to_string();
    let ev_id_for_rsvp = event.event_id().to_string();
    let coord_for_save = event.coordinate().to_string();
    let coord_for_public_bm = event.coordinate().to_string();
    let cal_for_ics = match &event {
        UnifiedEvent::Calendar(c) => Some(c.clone()),
        UnifiedEvent::Live(_) => None,
    };
    let naddr_for_copy = event.naddr().to_string();

    let handle_quick_rsvp = move |status: RsvpStatus| {
        if *rsvp_busy.read() || is_cancelled {
            return;
        }
        let coord = coord_for_rsvp.clone();
        let author = author_for_rsvp.clone();
        let ev_id = ev_id_for_rsvp.clone();
        let toast_api = toast;
        rsvp_busy.set(true);
        spawn(async move {
            let res = calendar_store::publish_rsvp_with_options(
                &coord,
                &author,
                (!ev_id.is_empty()).then_some(ev_id.as_str()),
                None,
                status,
                None,
                "",
            )
            .await;
            match res {
                Ok(_) => toast_api.success(
                    format!("RSVP: {}", status.display_name()),
                    ToastOptions::new(),
                ),
                Err(e) => toast_api.error(format!("RSVP failed: {e}"), ToastOptions::new()),
            }
            rsvp_busy.set(false);
        });
    };

    rsx! {
        div {
            class: if is_cancelled {
                "rounded-xl border border-destructive/40 bg-card overflow-hidden hover:shadow-md transition group opacity-85 cursor-pointer flex flex-col"
            } else {
                "rounded-xl border border-border bg-card overflow-hidden hover:shadow-md hover:border-primary/30 transition group cursor-pointer flex flex-col"
            },
            onclick: move |_| {
                if can_open {
                    nav.push(detail_route.clone());
                }
            },
            {
                let safe_image_url = event.image().filter(|url| is_valid_http_url(url));
                let image_section = if let Some(image_url) = safe_image_url {
                    rsx! {
                        div { class: "relative h-40 overflow-hidden bg-muted",
                            img {
                                src: "{image_url}",
                                alt: "{event.title()}",
                                class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                loading: "lazy",
                                referrerpolicy: "no-referrer",
                            }
                            {render_badges(&event, now_secs)}
                            // Date tile overlay bottom-right
                            div { class: "absolute bottom-2 right-2 w-11 rounded-md border border-border/60 bg-background/95 backdrop-blur text-center shadow overflow-hidden",
                                div { class: "bg-primary text-primary-foreground text-[9px] font-bold uppercase py-0.5 leading-none",
                                    "{tile_month}"
                                }
                                div { class: "py-0.5 text-sm font-bold text-foreground leading-tight",
                                    "{tile_day}"
                                }
                            }
                        }
                    }
                } else {
                    rsx! {
                        div { class: "relative h-36 bg-gradient-to-br from-primary/15 to-secondary/20 flex items-center justify-center",
                            CalendarDaysIcon { class: "w-11 h-11 text-muted-foreground/40".to_string() }
                            {render_badges(&event, now_secs)}
                            div { class: "absolute bottom-2 right-2 w-11 rounded-md border border-border/60 bg-background/95 backdrop-blur text-center shadow overflow-hidden",
                                div { class: "bg-primary text-primary-foreground text-[9px] font-bold uppercase py-0.5 leading-none",
                                    "{tile_month}"
                                }
                                div { class: "py-0.5 text-sm font-bold text-foreground leading-tight",
                                    "{tile_day}"
                                }
                            }
                        }
                    }
                };
                if let Some(reason) = content_warning.clone() {
                    rsx! { SensitiveContent { reason, {image_section} } }
                } else {
                    image_section
                }
            }
            div { class: "p-4 flex-1 flex flex-col",
                div { class: "flex items-start justify-between gap-2 mb-1.5",
                    h3 {
                        class: if is_cancelled {
                            "font-semibold text-muted-foreground line-through line-clamp-2"
                        } else {
                            "font-semibold text-foreground line-clamp-2 group-hover:text-primary transition-colors"
                        },
                        "{event.title()}"
                    }
                    if !is_marmot && !is_external_ics {
                        div {
                            class: "flex items-center gap-0.5 shrink-0 relative",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: if is_saved {
                                        "p-1 rounded-full text-primary hover:bg-accent transition"
                                    } else {
                                        "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition"
                                    },
                                    title: if is_saved { "Remove saved event" } else { "Save privately" },
                                    disabled: *save_busy.read(),
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        if *save_busy.read() {
                                            return;
                                        }
                                        let coord = coord_for_save.clone();
                                        let currently_saved = bookmarks::is_bookmarked(&coord);
                                        let toast_api = toast;
                                        save_busy.set(true);
                                        spawn(async move {
                                            let res = if currently_saved {
                                                bookmarks::unbookmark_event(coord).await
                                            } else {
                                                bookmarks::bookmark_event_private(coord).await
                                            };
                                            if let Err(err) = res {
                                                toast_api.error(format!("Bookmark failed: {err}"), ToastOptions::new());
                                            }
                                            save_busy.set(false);
                                        });
                                    },
                                    BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_saved }
                                }
                            }
                            ActionMenuTrigger {
                                label: "Event options".to_string(),
                                is_open: menu_open,
                                class: Some("p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition".to_string()),
                                icon_class: "w-4 h-4".to_string(),
                            }
                            if *menu_open.read() {
                                ActionMenuPanel {
                                    label: "Event options".to_string(),
                                    is_open: menu_open,
                                    if has_signer && !bookmarks::is_bookmarked(&coord_for_public_bm) {
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: MENU_ITEM_CLASS,
                                            onclick: {
                                                let coord = coord_for_public_bm.clone();
                                                let toast_api = toast;
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let coord = coord.clone();
                                                    spawn(async move {
                                                        match bookmarks::bookmark_event(coord).await {
                                                            Ok(()) => toast_api.success("Bookmarked publicly".to_string(), ToastOptions::new()),
                                                            Err(err) => toast_api.error(format!("Failed: {err}"), ToastOptions::new()),
                                                        }
                                                    });
                                                }
                                            },
                                            "Bookmark Publicly"
                                        }
                                    }
                                    if let Some(ref cal) = cal_for_ics {
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: MENU_ITEM_CLASS,
                                            onclick: {
                                                let ev = cal.clone();
                                                let toast_api = toast;
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let content = ics::export_event_to_ics(&ev);
                                                    let filename = ics::safe_ics_filename(&ev.title, "event");
                                                    match crate::platform::download::save_file(&filename, &content, "text/calendar;charset=utf-8") {
                                                        Ok(()) => toast_api.success("Downloaded .ics".to_string(), ToastOptions::new()),
                                                        Err(err) => toast_api.error(format!("Export failed: {err}"), ToastOptions::new()),
                                                    }
                                                }
                                            },
                                            "Download .ics"
                                        }
                                        a {
                                            href: "{ics::google_calendar_url(cal)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            role: "menuitem",
                                            class: MENU_ITEM_CLASS,
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                            },
                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Google Calendar"
                                        }
                                        a {
                                            href: "{ics::outlook_calendar_url(cal)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            role: "menuitem",
                                            class: MENU_ITEM_CLASS,
                                            onclick: move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                            },
                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Outlook Calendar"
                                        }
                                    }
                                    if !naddr_for_copy.is_empty() {
                                        button {
                                            r#type: "button",
                                            role: "menuitem",
                                            class: MENU_ITEM_CLASS,
                                            onclick: {
                                                let naddr = naddr_for_copy.clone();
                                                let toast_api = toast;
                                                move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    menu_open.set(false);
                                                    let url = format!(
                                                        "{}/calendar/{}",
                                                        settings_store::get_canonical_external_origin(),
                                                        naddr
                                                    );
                                                    spawn(async move {
                                                        match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                                            Ok(()) => toast_api.success("Link copied".to_string(), ToastOptions::new()),
                                                            Err(err) => toast_api.error(format!("Copy failed: {err}"), ToastOptions::new()),
                                                        }
                                                    });
                                                }
                                            },
                                            "Copy Link"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 text-xs text-muted-foreground mb-1.5",
                    ClockOutlineIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    span { class: "truncate", "{time_display}" }
                }
                if let Some((location, is_online)) = &location_info {
                    div { class: "flex items-center gap-2 text-xs text-muted-foreground mb-2.5",
                        if *is_online {
                            VideoCameraAltIcon { class: "w-3.5 h-3.5 shrink-0 text-blue-500".to_string() }
                        } else {
                            MapPinOutlineAltIcon { class: "w-3.5 h-3.5 shrink-0 text-emerald-500".to_string() }
                        }
                        span { class: "truncate", "{location}" }
                    }
                }
                if is_marmot {
                    div { class: "mb-2 inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium w-fit",
                        LockIcon { class: "w-3 h-3".to_string() }
                        "Private Group Event"
                    }
                }
                if !hashtags.is_empty() {
                    div { class: "flex flex-wrap gap-1 mb-3",
                        for (idx , tag) in hashtags {
                            span {
                                key: "tag-{idx}-{tag}",
                                class: "px-2 py-0.5 text-[11px] bg-muted text-muted-foreground rounded-full",
                                "#{tag}"
                            }
                        }
                        if extra_tags > 0 {
                            span { class: "px-1.5 py-0.5 text-[11px] text-muted-foreground",
                                "+{extra_tags}"
                            }
                        }
                    }
                }
                div { class: "mt-auto pt-2.5 border-t border-border/60 flex items-center justify-between gap-2 text-xs",
                    div { class: "flex items-center gap-1.5 text-muted-foreground min-w-0",
                        if !follows_going.is_empty() {
                            div { class: "flex items-center -space-x-1.5 shrink-0",
                                for pk in follows_going.iter() {
                                    {
                                        let meta = profiles::get_profile_tracked(pk);
                                        let fname = meta
                                            .as_ref()
                                            .and_then(profiles::display_name_or_name)
                                            .unwrap_or_else(|| truncate_pubkey(pk));
                                        let fpic = meta.and_then(|m| m.picture);
                                        rsx! {
                                            UserAvatar {
                                                key: "ec-fg-{pk}",
                                                picture: fpic,
                                                name: fname,
                                                class: "w-5 h-5 rounded-full ring-2 ring-card".to_string(),
                                                disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
                                                alt: "Following attendee".to_string(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if rsvp_count > 0 {
                            div { class: "flex items-center gap-1 truncate",
                                UsersGroupOutlineIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                span { class: "truncate", "{rsvp_count} going" }
                            }
                        } else if event.is_all_day() {
                            span { class: "px-2 py-0.5 bg-accent text-accent-foreground rounded text-[11px]",
                                "All day"
                            }
                        }
                    }
                    if has_signer && event.is_calendar_event() && !is_marmot && !is_external_ics && !is_cancelled {
                        div {
                            class: "flex items-center gap-1 shrink-0",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            button {
                                r#type: "button",
                                class: if my_status == Some(RsvpStatus::Accepted) {
                                    "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-600 text-white"
                                } else {
                                    "px-2.5 py-0.5 rounded-full text-[11px] font-medium border border-border hover:bg-accent text-foreground"
                                },
                                disabled: *rsvp_busy.read(),
                                onclick: {
                                    let mut on_rsvp = handle_quick_rsvp.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        on_rsvp(RsvpStatus::Accepted);
                                    }
                                },
                                "Going"
                            }
                            button {
                                r#type: "button",
                                class: if my_status == Some(RsvpStatus::Tentative) {
                                    "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500 text-white"
                                } else {
                                    "px-2 py-0.5 rounded-full text-[11px] font-medium border border-border hover:bg-accent text-foreground"
                                },
                                disabled: *rsvp_busy.read(),
                                onclick: {
                                    let mut on_rsvp = handle_quick_rsvp.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        on_rsvp(RsvpStatus::Tentative);
                                    }
                                },
                                "Maybe"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compact Event Card for sidebar/list views.
#[component]
pub fn EventCardCompact(
    event: UnifiedEvent,
    #[props(default = None)] content_warning: Option<Option<String>>,
) -> Element {
    let visibility = crate::stores::social::content_policy::use_metadata_visibility(
        event.event_id().to_string(),
        event.pubkey().to_string(),
        event.created_at(),
        format!("{} {}", event.title(), event.summary().unwrap_or("")),
    );
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    let time_display = format_event_time_short(&event, use_24h);
    let (tile_month, tile_day) = date_tile_for_unified(&event);
    let is_cancelled = event.is_cancelled();
    let is_marmot = matches!(event.source(), EventSource::MarmotGroup { .. });
    let is_external_ics = matches!(event.source(), EventSource::ExternalIcs { .. });
    let my_rsvp = if event.is_calendar_event() && !is_marmot && !is_external_ics {
        calendar_store::get_my_rsvp_tracked(event.coordinate()).map(|r| r.status)
    } else {
        None
    };

    let detail_route = get_event_detail_route(&event);
    let safe_image_url = event.image().filter(|url| is_valid_http_url(url));

    let thumb_el = if let Some(image_url) = safe_image_url {
        rsx! {
            img {
                src: "{image_url}",
                alt: "{event.title()}",
                class: "w-11 h-11 rounded-lg object-cover shrink-0",
                loading: "lazy",
                referrerpolicy: "no-referrer",
            }
        }
    } else {
        rsx! {
            div { class: "w-11 h-11 rounded-lg border border-border overflow-hidden text-center bg-background shrink-0 flex flex-col justify-center",
                div { class: "bg-primary text-primary-foreground text-[9px] font-bold uppercase py-0.5 leading-none",
                    "{tile_month}"
                }
                div { class: "text-sm font-bold text-foreground leading-tight py-0.5",
                    "{tile_day}"
                }
            }
        }
    };

    let thumb_guarded = if let Some(reason) = content_warning {
        rsx! { SensitiveContent { reason, {thumb_el} } }
    } else {
        thumb_el
    };

    let inner = rsx! {
        {thumb_guarded}
        div { class: "flex-1 min-w-0",
            div { class: "flex items-center gap-1.5",
                if is_marmot {
                    LockIcon { class: "w-3 h-3 text-emerald-600 shrink-0".to_string() }
                }
                h4 {
                    class: if is_cancelled {
                        "font-medium text-sm text-muted-foreground line-through truncate"
                    } else {
                        "font-medium text-sm text-foreground truncate"
                    },
                    "{event.title()}"
                }
            }
            p { class: "text-xs text-muted-foreground truncate", "{time_display}" }
        }
        if is_cancelled {
            span { class: "px-1.5 py-0.5 rounded bg-destructive/15 text-destructive text-[10px] font-bold shrink-0",
                "Cancelled"
            }
        } else if event.is_live() {
            div { class: "w-2 h-2 bg-red-500 rounded-full animate-pulse shrink-0" }
        } else if let Some(status) = my_rsvp {
            span {
                class: match status {
                    RsvpStatus::Accepted => "w-2.5 h-2.5 rounded-full bg-emerald-500 shrink-0",
                    RsvpStatus::Tentative => "w-2.5 h-2.5 rounded-full bg-amber-500 shrink-0",
                    RsvpStatus::Declined => "w-2.5 h-2.5 rounded-full bg-rose-500 shrink-0",
                },
                title: "{status.display_name()}",
            }
        }
    };

    if !is_marmot && !is_external_ics && !event.naddr().is_empty() {
        rsx! {
            Link {
                to: detail_route,
                class: "flex items-center gap-3 p-2.5 hover:bg-accent/50 rounded-lg transition",
                {inner}
            }
        }
    } else {
        rsx! {
            div { class: "flex items-center gap-3 p-2.5 rounded-lg bg-muted/30",
                {inner}
            }
        }
    }
}

/// Skeleton loader for event cards.
#[component]
pub fn EventCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-xl border border-border bg-card overflow-hidden animate-pulse",
            div { class: "h-40 bg-muted" }
            div { class: "p-4",
                div { class: "h-5 bg-muted rounded w-3/4 mb-2" }
                div { class: "flex items-center gap-2 mb-2",
                    div { class: "h-4 w-4 bg-muted rounded" }
                    div { class: "h-4 bg-muted rounded w-32" }
                }
                div { class: "flex items-center gap-2 mb-3",
                    div { class: "h-4 w-4 bg-muted rounded" }
                    div { class: "h-4 bg-muted rounded w-24" }
                }
                div { class: "flex gap-1 mb-3",
                    div { class: "h-5 w-14 bg-muted rounded-full" }
                    div { class: "h-5 w-16 bg-muted rounded-full" }
                    div { class: "h-5 w-12 bg-muted rounded-full" }
                }
                div { class: "flex items-center justify-between",
                    div { class: "h-4 w-20 bg-muted rounded" }
                    div { class: "h-5 w-24 bg-muted rounded-full" }
                }
            }
        }
    }
}

/// Skeleton loader for compact event cards.
#[component]
pub fn EventCardCompactSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-2.5 animate-pulse",
            div { class: "w-11 h-11 rounded-lg bg-muted shrink-0" }
            div { class: "flex-1 min-w-0",
                div { class: "h-4 bg-muted rounded w-3/4 mb-1" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}

/// Format event time (short version for compact cards) using local timezone.
fn format_event_time_short(event: &UnifiedEvent, use_24h: bool) -> String {
    let ts = event.start_timestamp();
    if ts == 0 {
        return "TBD".to_string();
    }
    let now_secs = crate::platform::timestamp::now_secs();
    if event.is_all_day() {
        return format_unified_time_local(event, use_24h);
    }
    let diff = ts.abs_diff(now_secs);
    if diff < 2 * 86400 {
        format_relative_time(Timestamp::from(ts))
    } else {
        calendar_time::local_datetime_from_ts(ts)
            .map(|dt| {
                format!(
                    "{} · {}",
                    dt.format("%b %-d"),
                    calendar_time::format_dt_time(&dt, use_24h)
                )
            })
            .unwrap_or_else(|| "TBD".to_string())
    }
}
