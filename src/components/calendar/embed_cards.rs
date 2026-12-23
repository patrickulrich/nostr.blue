//! Dedicated NIP-52 & NIP-53 interactive embed cards for feeds, quotes, mentions,
//! search results, notifications, and Marmot MLS group timelines.
//!
//! - [`CalendarEventEmbedCard`]: Kind `31922` (date) & `31923` (time) events
//! - [`CalendarRsvpCard`]: Kind `31925` RSVPs with target event quote & stale-revision badge
//! - [`CalendarCollectionCard`]: Kind `31924` calendar collections with Subscribe CTA
//! - [`MeetingEmbedCard`]: Kind `30312` / `30313` interactive meeting spaces & rooms

use crate::components::icons::{
    BookmarkIcon, CalendarDaysIcon, ClockOutlineIcon, ExternalLinkIcon, LockIcon,
    MapPinOutlineAltIcon, PlayIcon, UsersGroupOutlineIcon, VideoCameraAltIcon, WavesIcon,
};
use crate::components::{AuthorHeader, ResilientImage, SensitiveContent, UserAvatar};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::bookmarks;
use crate::stores::calendar_store::{
    self, Calendar, CalendarEvent, CalendarRsvp, EventSource, FreeBusy, RsvpStatus, UnifiedEvent,
};
use crate::stores::nostr_client::{is_following_cached, HAS_SIGNER};
use crate::stores::profiles;
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, SubscribedCalendarPref, SETTINGS,
};
use crate::utils::calendar_time;
use crate::utils::ics;
use crate::utils::nip53::LiveActivityEvent;
use crate::utils::time::format_relative_time;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::types::time::Timestamp;
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};

fn display_name_for_pubkey(pk: &str) -> (String, Option<String>) {
    if let Some(meta) = profiles::get_profile_tracked(pk) {
        let name = profiles::display_name_or_name(&meta).unwrap_or_else(|| truncate_pubkey(pk));
        (name, meta.picture)
    } else {
        profiles::queue_profile_request(pk.to_string());
        (truncate_pubkey(pk), None)
    }
}

/// Interactive NIP-52 calendar event card (`31922` / `31923`) for notes, quotes,
/// `naddr`/`nevent` mentions, search results, and Marmot MLS timelines.
#[component]
pub fn CalendarEventEmbedCard(
    event: CalendarEvent,
    #[props(default = false)] compact: bool,
    #[props(default = true)] show_rsvp_row: bool,
    #[props(default = true)] show_save: bool,
    #[props(default = None)] content_warning: Option<Option<String>>,
    /// Pre-attached RSVPs for Marmot MLS private events (when present, bypasses
    /// public `EVENT_RSVPS_REGISTRY` lookup).
    #[props(default = None)] mls_rsvps: Option<Vec<CalendarRsvp>>,
    /// Optional author cancel callback for Marmot MLS private events.
    #[props(default = None)] on_mls_cancel: Option<EventHandler<()>>,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    let has_signer = *HAS_SIGNER.read();
    let my_pubkey = crate::stores::auth_store::get_pubkey();

    let is_marmot = matches!(event.source, EventSource::MarmotGroup { .. });
    let is_external_ics = matches!(event.source, EventSource::ExternalIcs { .. });
    let is_cancelled = event.is_cancelled();
    let can_open_detail = !is_marmot && !is_external_ics && !event.naddr.is_empty();

    let mut menu_open = use_signal(|| false);
    let mut rsvp_busy = use_signal(|| false);
    let mut save_busy = use_signal(|| false);
    let mut local_rsvp_override = use_signal(|| None::<RsvpStatus>);

    let now_secs = crate::platform::timestamp::now_secs();
    let (tile_month, tile_day) = calendar_time::date_tile_parts(&event.start);
    let time_range =
        calendar_time::format_event_range_local(&event.start, event.end.as_ref(), use_24h);
    let start_ts = event.start_timestamp();
    let end_ts = event
        .end_timestamp()
        .unwrap_or_else(|| start_ts.saturating_add(if event.is_all_day() { 86400 } else { 3600 }));
    let venue_tz_line = if !event.is_all_day() && start_ts > 0 {
        calendar_time::format_venue_tz_line(
            start_ts,
            event.end_timestamp(),
            event.start_tzid.as_deref(),
            event.end_tzid.as_deref(),
            use_24h,
        )
    } else {
        None
    };
    let countdown = if is_cancelled {
        "Cancelled".to_string()
    } else if start_ts > 0 {
        calendar_time::format_relative_countdown(start_ts, end_ts, now_secs).unwrap_or_default()
    } else {
        String::new()
    };
    let is_happening_now = !is_cancelled && start_ts > 0 && now_secs >= start_ts && now_secs < end_ts;
    let is_ended = !is_cancelled && end_ts > 0 && now_secs >= end_ts;

    // Reactive RSVP count + my status + follows-going avatars.
    let (going_count, maybe_count, my_rsvp_status, follows_going): (
        usize,
        usize,
        Option<RsvpStatus>,
        Vec<String>,
    ) = if let Some(ref inner_rsvps) = mls_rsvps {
        let going = inner_rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Accepted)
            .count();
        let maybe = inner_rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Tentative)
            .count();
        let mine = local_rsvp_override.read().or_else(|| {
            my_pubkey.as_deref().and_then(|pk| {
                inner_rsvps
                    .iter()
                    .find(|r| r.pubkey == pk)
                    .map(|r| r.status)
            })
        });
        let friends = inner_rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Accepted)
            .take(3)
            .map(|r| r.pubkey.clone())
            .collect();
        (going, maybe, mine, friends)
    } else {
        let rsvps = calendar_store::get_rsvps_tracked(&event.coordinate);
        let going = rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Accepted)
            .count();
        let maybe = rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Tentative)
            .count();
        let mine = local_rsvp_override
            .read()
            .or_else(|| calendar_store::get_my_rsvp_tracked(&event.coordinate).map(|r| r.status));
        let friends = rsvps
            .iter()
            .filter(|r| r.status == RsvpStatus::Accepted && is_following_cached(&r.pubkey))
            .take(3)
            .map(|r| r.pubkey.clone())
            .collect();
        (going, maybe, mine, friends)
    };

    // Schedule conflict check against user's accepted/busy events.
    let conflict_title: Option<String> = if !is_cancelled && !event.is_all_day() && start_ts > now_secs.saturating_sub(3600) {
        let unified_self = UnifiedEvent::Calendar(event.clone());
        let accepted_coords: Vec<String> = calendar_store::get_all_my_rsvps()
            .into_iter()
            .filter(|r| r.status == RsvpStatus::Accepted && r.free_busy == FreeBusy::Busy)
            .map(|r| r.event_coordinate)
            .collect();
        let busy_events: Vec<UnifiedEvent> = accepted_coords
            .iter()
            .filter_map(|c| calendar_store::get_cached_event(c).map(UnifiedEvent::Calendar))
            .collect();
        calendar_store::find_schedule_conflicts(&unified_self, &busy_events)
            .into_iter()
            .next()
            .map(|e| e.title().to_string())
    } else {
        None
    };

    let is_saved = !is_marmot && !is_external_ics && bookmarks::is_bookmarked(&event.coordinate);
    let is_privately_saved =
        !is_marmot && !is_external_ics && bookmarks::is_privately_bookmarked(&event.coordinate);

    let (host_name, host_pic) = display_name_for_pubkey(&event.pubkey);
    let location_label = event
        .venue_name
        .clone()
        .or_else(|| event.locations.first().cloned());
    let is_online = event
        .locations
        .iter()
        .any(|l| crate::utils::nip52::is_online_location(l));
    let safe_image = event
        .image
        .as_deref()
        .filter(|u| is_valid_http_url(u))
        .map(str::to_string);

    let naddr_nav = event.naddr.clone();
    let coord_for_rsvp = event.coordinate.clone();
    let pubkey_for_rsvp = event.pubkey.clone();
    let event_id_for_rsvp = event.event_id.clone();
    let source_for_rsvp = event.source.clone();

    let handle_rsvp = move |status: RsvpStatus| {
        if *rsvp_busy.read() || is_cancelled {
            return;
        }
        let coord = coord_for_rsvp.clone();
        let author = pubkey_for_rsvp.clone();
        let ev_id = event_id_for_rsvp.clone();
        let source = source_for_rsvp.clone();
        let toast_api = toast;
        local_rsvp_override.set(Some(status));
        rsvp_busy.set(true);
        spawn(async move {
            let ev_id_opt = (!ev_id.is_empty()).then_some(ev_id.as_str());
            let res = match source {
                EventSource::MarmotGroup { mls_group_id, .. } => {
                    calendar_store::publish_marmot_rsvp(&mls_group_id, &coord, ev_id_opt, status, "")
                        .await
                        .map(|_| ())
                }
                _ => calendar_store::publish_rsvp_with_options(
                    &coord,
                    &author,
                    ev_id_opt,
                    None,
                    status,
                    None,
                    "",
                )
                .await
                .map(|_| ()),
            };
            match res {
                Ok(()) => {
                    toast_api.success(
                        format!("RSVP updated: {}", status.display_name()),
                        ToastOptions::new(),
                    );
                }
                Err(e) => {
                    local_rsvp_override.set(None);
                    toast_api.error(format!("RSVP failed: {e}"), ToastOptions::new());
                }
            }
            rsvp_busy.set(false);
        });
    };

    let coord_for_save = event.coordinate.clone();
    let handle_toggle_save = move |e: MouseEvent| {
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
            match res {
                Ok(()) => {
                    toast_api.success(
                        if currently_saved {
                            "Removed from saved events".to_string()
                        } else {
                            "Saved privately to your calendar bookmarks".to_string()
                        },
                        ToastOptions::new(),
                    );
                }
                Err(err) => {
                    toast_api.error(format!("Bookmark failed: {err}"), ToastOptions::new());
                }
            }
            save_busy.set(false);
        });
    };

    let coord_for_public_bm = event.coordinate.clone();
    let event_for_ics = event.clone();
    let naddr_for_copy = event.naddr.clone();
    let is_author = my_pubkey.as_deref() == Some(event.pubkey.as_str());

    let banner_el = if !compact {
        if let Some(ref img_url) = safe_image {
            rsx! {
                div { class: "relative h-36 sm:h-40 w-full overflow-hidden bg-muted",
                    img {
                        src: "{img_url}",
                        alt: "{event.title}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                        referrerpolicy: "no-referrer",
                    }
                    if is_cancelled {
                        div { class: "absolute inset-0 bg-destructive/30 flex items-center justify-center",
                            span { class: "px-3 py-1 rounded-full bg-destructive text-destructive-foreground text-xs font-bold tracking-wider uppercase shadow",
                                "CANCELLED"
                            }
                        }
                    } else if is_happening_now {
                        span { class: "absolute top-2.5 left-2.5 px-2.5 py-0.5 rounded-full bg-red-600 text-white text-xs font-bold shadow animate-pulse",
                            "HAPPENING NOW"
                        }
                    } else if !countdown.is_empty() && !is_ended {
                        span { class: "absolute top-2.5 left-2.5 px-2.5 py-0.5 rounded-full bg-background/90 backdrop-blur text-foreground text-xs font-semibold shadow",
                            "{countdown}"
                        }
                    }
                }
            }
        } else {
            rsx! {}
        }
    } else {
        rsx! {}
    };

    let banner_guarded = if let Some(reason) = content_warning {
        rsx! { SensitiveContent { reason, {banner_el} } }
    } else {
        banner_el
    };

    rsx! {
        div {
            class: if is_cancelled {
                "my-2 rounded-xl border border-destructive/40 bg-card overflow-hidden transition hover:border-destructive/60 opacity-90"
            } else {
                "my-2 rounded-xl border border-border bg-card overflow-hidden transition hover:border-primary/40 hover:shadow-sm"
            },
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if can_open_detail {
                    nav.push(Route::AddressViewer {
                        address: naddr_nav.clone(),
                    });
                }
            },
            {banner_guarded}
            div { class: if compact { "p-3" } else { "p-4" },
                // Top row: Date tile + title + badges + quick save / overflow menu
                div { class: "flex items-start gap-3",
                    // Crisp calendar date tile (e.g., DEC / 18)
                    div { class: "shrink-0 w-12 rounded-lg border border-border overflow-hidden text-center bg-background shadow-xs",
                        div {
                            class: if is_cancelled {
                                "bg-destructive text-destructive-foreground text-[10px] font-bold uppercase tracking-wider py-0.5"
                            } else if is_happening_now {
                                "bg-red-600 text-white text-[10px] font-bold uppercase tracking-wider py-0.5"
                            } else {
                                "bg-primary text-primary-foreground text-[10px] font-bold uppercase tracking-wider py-0.5"
                            },
                            "{tile_month}"
                        }
                        div { class: "py-1 text-lg font-bold leading-none text-foreground",
                            "{tile_day}"
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        // Context pills (Marmot private / NIP-29 group / External ICS / Cancelled)
                        div { class: "flex items-center flex-wrap gap-1.5 mb-1",
                            if is_cancelled {
                                span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-destructive/15 text-destructive text-[11px] font-bold uppercase",
                                    "Cancelled"
                                }
                            } else if is_happening_now && (compact || safe_image.is_none()) {
                                span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-red-600 text-white text-[11px] font-bold animate-pulse",
                                    "Happening now"
                                }
                            } else if !countdown.is_empty() && (compact || safe_image.is_none()) {
                                span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                    "{countdown}"
                                }
                            }
                            match &event.source {
                                EventSource::MarmotGroup { group_name, .. } => rsx! {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        if !group_name.trim().is_empty() {
                                            "Private · {group_name}"
                                        } else {
                                            "Private Group Event"
                                        }
                                    }
                                },
                                EventSource::Nip29Group { group_id, .. } => rsx! {
                                    span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-purple-500/15 text-purple-700 dark:text-purple-300 text-[11px] font-medium",
                                        "Group: {group_id}"
                                    }
                                },
                                EventSource::ExternalIcs { feed_name, .. } => rsx! {
                                    span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-sky-500/15 text-sky-700 dark:text-sky-300 text-[11px] font-medium",
                                        "ICS · {feed_name}"
                                    }
                                },
                                _ => rsx! {},
                            }
                            if event.is_all_day() {
                                span { class: "px-2 py-0.5 rounded-full bg-accent text-accent-foreground text-[11px] font-medium",
                                    "All day"
                                }
                            }
                        }
                        h3 {
                            class: if is_cancelled {
                                "font-semibold text-base text-muted-foreground line-through leading-snug line-clamp-2"
                            } else if can_open_detail {
                                "font-semibold text-base text-foreground leading-snug line-clamp-2 hover:text-primary transition-colors cursor-pointer"
                            } else {
                                "font-semibold text-base text-foreground leading-snug line-clamp-2"
                            },
                            "{event.title}"
                        }
                        // Local time + optional venue timezone secondary line
                        div { class: "mt-1 flex items-center gap-1.5 text-xs text-muted-foreground",
                            ClockOutlineIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { class: "truncate", "{time_range}" }
                        }
                        if let Some(ref vtz) = venue_tz_line {
                            div { class: "mt-0.5 text-[11px] text-muted-foreground/80 pl-5 truncate",
                                "{vtz}"
                            }
                        }
                        // Location / online indicator
                        if let Some(ref loc) = location_label {
                            div { class: "mt-1 flex items-center gap-1.5 text-xs text-muted-foreground",
                                if is_online {
                                    VideoCameraAltIcon { class: "w-3.5 h-3.5 shrink-0 text-blue-500".to_string() }
                                } else {
                                    MapPinOutlineAltIcon { class: "w-3.5 h-3.5 shrink-0 text-emerald-500".to_string() }
                                }
                                span { class: "truncate", "{loc}" }
                            }
                        }
                    }
                    // Right quick controls: Private Save + 3-dot Action Menu (public events only)
                    if !is_marmot && !is_external_ics {
                        div {
                            class: "flex items-center gap-0.5 shrink-0 relative",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            if show_save && has_signer {
                                button {
                                    r#type: "button",
                                    class: if is_saved {
                                        "p-1.5 rounded-full text-primary hover:bg-accent transition-colors"
                                    } else {
                                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition-colors"
                                    },
                                    title: if is_privately_saved {
                                        "Saved privately (click to remove)"
                                    } else if is_saved {
                                        "Bookmarked publicly (click to remove)"
                                    } else {
                                        "Save event privately"
                                    },
                                    disabled: *save_busy.read(),
                                    onclick: handle_toggle_save,
                                    BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_saved }
                                }
                            }
                            ActionMenuTrigger {
                                label: "Event actions".to_string(),
                                is_open: menu_open,
                                class: Some("p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition-colors".to_string()),
                                icon_class: "w-4 h-4".to_string(),
                            }
                            if *menu_open.read() {
                                ActionMenuPanel {
                                    label: "Event actions".to_string(),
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
                                    button {
                                        r#type: "button",
                                        role: "menuitem",
                                        class: MENU_ITEM_CLASS,
                                        onclick: {
                                            let ev = event_for_ics.clone();
                                            let toast_api = toast;
                                            move |e: MouseEvent| {
                                                e.stop_propagation();
                                                menu_open.set(false);
                                                let content = ics::export_event_to_ics(&ev);
                                                let filename = ics::safe_ics_filename(&ev.title, "event");
                                                match crate::platform::download::save_file(&filename, &content, "text/calendar;charset=utf-8") {
                                                    Ok(()) => toast_api.success("Downloaded .ics file".to_string(), ToastOptions::new()),
                                                    Err(err) => toast_api.error(format!("Export failed: {err}"), ToastOptions::new()),
                                                }
                                            }
                                        },
                                        "Download .ics"
                                    }
                                    a {
                                        href: "{ics::google_calendar_url(&event_for_ics)}",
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
                                        href: "{ics::outlook_calendar_url(&event_for_ics)}",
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
                                                            Ok(()) => toast_api.success("Event link copied".to_string(), ToastOptions::new()),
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

                // Schedule conflict warning
                if let Some(ref conflict) = conflict_title {
                    div { class: "mt-2 px-2.5 py-1 rounded-md bg-amber-500/10 border border-amber-500/30 text-xs text-amber-700 dark:text-amber-300",
                        "Conflicts with \"{conflict}\""
                    }
                }

                // Host + attendance footer
                if !compact {
                    div { class: "mt-3 pt-2.5 border-t border-border/60 flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2 min-w-0",
                            if !is_external_ics && !event.pubkey.is_empty() {
                                AuthorHeader {
                                    pubkey: event.pubkey.clone(),
                                    name: host_name,
                                    picture: host_pic,
                                    avatar_class: "w-6 h-6 rounded-full".to_string(),
                                    disc_class: "bg-primary/20 text-primary text-[10px] font-bold".to_string(),
                                    name_class: "text-xs font-medium text-foreground hover:underline truncate".to_string(),
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                            if !follows_going.is_empty() {
                                div { class: "flex items-center -space-x-1.5",
                                    for pk in follows_going.iter() {
                                        {
                                            let (fname, fpic) = display_name_for_pubkey(pk);
                                            rsx! {
                                                UserAvatar {
                                                    key: "fg-{pk}",
                                                    picture: fpic,
                                                    name: fname,
                                                    class: "w-5 h-5 rounded-full ring-2 ring-card".to_string(),
                                                    disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
                                                    alt: "Attendee".to_string(),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if going_count > 0 || maybe_count > 0 {
                                span { class: "inline-flex items-center gap-1",
                                    UsersGroupOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                    if going_count > 0 {
                                        "{going_count} going"
                                    }
                                    if going_count > 0 && maybe_count > 0 {
                                        " · "
                                    }
                                    if maybe_count > 0 {
                                        "{maybe_count} maybe"
                                    }
                                }
                            }
                        }
                    }
                }

                // Inline 3-button RSVP row (and author cancel for Marmot private events)
                if show_rsvp_row && has_signer && !is_external_ics && !is_cancelled {
                    div {
                        class: "mt-3 flex items-center gap-1.5 flex-wrap",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        for (status, label, active_cls) in [
                            (
                                RsvpStatus::Accepted,
                                "Going",
                                "bg-emerald-600 text-white border-emerald-600",
                            ),
                            (
                                RsvpStatus::Tentative,
                                "Maybe",
                                "bg-amber-500 text-white border-amber-500",
                            ),
                            (
                                RsvpStatus::Declined,
                                "Can't go",
                                "bg-rose-600 text-white border-rose-600",
                            ),
                        ] {
                            {
                                let is_selected = my_rsvp_status == Some(status);
                                let cls = if is_selected {
                                    format!("px-3 py-1 rounded-full text-xs font-medium border transition {active_cls}")
                                } else {
                                    "px-3 py-1 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition".to_string()
                                };
                                let mut on_click = handle_rsvp.clone();
                                rsx! {
                                    button {
                                        key: "rsvp-{label}",
                                        r#type: "button",
                                        class: "{cls}",
                                        disabled: *rsvp_busy.read(),
                                        onclick: move |e: MouseEvent| {
                                            e.stop_propagation();
                                            on_click(status);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                        if is_marmot && is_author {
                            if let Some(cancel_handler) = on_mls_cancel {
                                button {
                                    r#type: "button",
                                    class: "ml-auto px-2.5 py-1 rounded-full text-xs font-medium border border-destructive/40 text-destructive hover:bg-destructive/10 transition",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        cancel_handler.call(());
                                    },
                                    "Cancel Event"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Interactive NIP-52 RSVP card (Kind `31925`) with tinted status strip,
/// quoted target event card, countdown, and stale-revision warning when the
/// event was edited after the RSVP's `e`-tag snapshot.
#[component]
pub fn CalendarRsvpCard(rsvp: CalendarRsvp) -> Element {
    let mut target_event = use_signal(|| calendar_store::get_cached_event(&rsvp.event_coordinate));
    let mut loading = use_signal(|| target_event.peek().is_none());
    let guard = use_stale_guard();

    let coord_for_effect = rsvp.event_coordinate.clone();
    use_effect(use_reactive(&coord_for_effect, move |coord: String| {
        if let Some(ev) = calendar_store::get_event_tracked(&coord) {
            target_event.set(Some(ev));
            loading.set(false);
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            let fetched = calendar_store::fetch_event_by_coordinate(&coord).await.ok().flatten();
            if !guard.is_stale(stamp) {
                if let Some(ev) = fetched {
                    target_event.set(Some(ev));
                }
                loading.set(false);
            }
        });
    }));

    let (strip_cls, badge_cls, verb) = match rsvp.status {
        RsvpStatus::Accepted => (
            "border-l-4 border-l-emerald-500",
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "is going to",
        ),
        RsvpStatus::Tentative => (
            "border-l-4 border-l-amber-500",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "might attend",
        ),
        RsvpStatus::Declined => (
            "border-l-4 border-l-rose-500",
            "bg-rose-500/15 text-rose-700 dark:text-rose-300",
            "can't attend",
        ),
    };
    let (actor_name, actor_pic) = display_name_for_pubkey(&rsvp.pubkey);
    let rel_time = format_relative_time(Timestamp::from(rsvp.created_at));
    let target_opt = target_event.read().clone();
    let is_stale_revision = match (&rsvp.event_id_ref, &target_opt) {
        (Some(rsvp_ev_id), Some(ev)) if !rsvp_ev_id.is_empty() && !ev.event_id.is_empty() => {
            rsvp_ev_id != &ev.event_id
        }
        _ => false,
    };

    rsx! {
        div {
            class: "my-2 rounded-xl border border-border bg-card overflow-hidden {strip_cls}",
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "p-3.5 space-y-2.5",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    div { class: "flex items-center gap-2 min-w-0",
                        UserAvatar {
                            picture: actor_pic,
                            name: actor_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            disc_class: "bg-primary/20 text-primary text-[10px] font-bold".to_string(),
                            alt: "Attendee".to_string(),
                        }
                        span { class: "text-sm font-medium text-foreground truncate", "{actor_name}" }
                        span { class: "text-xs text-muted-foreground", "{verb}" }
                    }
                    div { class: "flex items-center gap-1.5",
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold {badge_cls}",
                            "{rsvp.status.display_name()}"
                        }
                        if rsvp.status != RsvpStatus::Declined {
                            span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px]",
                                if rsvp.free_busy == FreeBusy::Busy { "Busy" } else { "Free" }
                            }
                        }
                        span { class: "text-xs text-muted-foreground", "{rel_time}" }
                    }
                }
                if !rsvp.note.trim().is_empty() {
                    p { class: "text-sm text-foreground/90 whitespace-pre-wrap", "{rsvp.note}" }
                }
                if is_stale_revision {
                    div { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded bg-amber-500/10 text-amber-700 dark:text-amber-300 text-[11px]",
                        "Event was updated after this RSVP"
                    }
                }
                if let Some(ev) = target_opt {
                    CalendarEventEmbedCard {
                        event: ev,
                        compact: true,
                        show_rsvp_row: false,
                        show_save: true,
                    }
                } else if *loading.read() {
                    div { class: "h-16 rounded-lg bg-muted animate-pulse" }
                } else {
                    div { class: "p-3 rounded-lg bg-muted/60 text-xs text-muted-foreground font-mono truncate",
                        "Event: {rsvp.event_coordinate}"
                    }
                }
            }
        }
    }
}

/// Interactive NIP-52 Calendar Collection card (Kind `31924`) with event count
/// and 1-click Subscribe / Subscribed toggle backed by `CalendarSettings`.
#[component]
pub fn CalendarCollectionCard(calendar: Calendar) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let subscribed = SETTINGS
        .resolve()
        .calendar()
        .read()
        .subscribed_calendars
        .iter()
        .any(|c| c.coordinate == calendar.coordinate);
    let mut sub_busy = use_signal(|| false);

    let (creator_name, creator_pic) = display_name_for_pubkey(&calendar.pubkey);
    let safe_img = calendar
        .image
        .as_deref()
        .filter(|u| is_valid_http_url(u))
        .map(str::to_string);
    let event_count = calendar.event_refs.len();
    let naddr_nav = calendar.naddr.clone();
    let cal_coord = calendar.coordinate.clone();
    let cal_title = calendar.title.clone();

    rsx! {
        div {
            class: "my-2 rounded-xl border border-border bg-card overflow-hidden hover:border-primary/40 hover:shadow-sm transition cursor-pointer",
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if !naddr_nav.is_empty() {
                    nav.push(Route::AddressViewer {
                        address: naddr_nav.clone(),
                    });
                }
            },
            if let Some(img_url) = safe_img {
                div { class: "h-28 w-full overflow-hidden bg-muted",
                    img {
                        src: "{img_url}",
                        alt: "{calendar.title}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                        referrerpolicy: "no-referrer",
                    }
                }
            }
            div { class: "p-4 space-y-2.5",
                div { class: "flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        div { class: "w-10 h-10 rounded-lg bg-primary/15 text-primary flex items-center justify-center shrink-0",
                            CalendarDaysIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                span { class: "text-[11px] font-semibold uppercase tracking-wider text-primary",
                                    "Calendar"
                                }
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                    if event_count == 1 {
                                        "1 event"
                                    } else {
                                        "{event_count} events"
                                    }
                                }
                            }
                            h3 { class: "font-semibold text-base text-foreground truncate",
                                "{calendar.title}"
                            }
                        }
                    }
                    if has_signer {
                        button {
                            r#type: "button",
                            class: if subscribed {
                                "shrink-0 px-3 py-1 rounded-full text-xs font-medium bg-primary/15 text-primary border border-primary/30 hover:bg-primary/25 transition"
                            } else {
                                "shrink-0 px-3 py-1 rounded-full text-xs font-medium bg-primary text-primary-foreground hover:opacity-90 transition"
                            },
                            disabled: *sub_busy.read(),
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if *sub_busy.read() {
                                    return;
                                }
                                let coord = cal_coord.clone();
                                let label = cal_title.clone();
                                let is_sub = subscribed;
                                let toast_api = toast;
                                sub_busy.set(true);
                                spawn(async move {
                                    settings_store::update_calendar_settings(move |cal| {
                                        if is_sub {
                                            cal.subscribed_calendars.retain(|c| c.coordinate != coord);
                                        } else if !cal.subscribed_calendars.iter().any(|c| c.coordinate == coord) {
                                            cal.subscribed_calendars.push(SubscribedCalendarPref {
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
                                            "Subscribed to calendar".to_string()
                                        },
                                        ToastOptions::new(),
                                    );
                                    sub_busy.set(false);
                                });
                            },
                            if subscribed { "Subscribed" } else { "Subscribe" }
                        }
                    }
                }
                if let Some(desc) = calendar
                    .summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        let c = calendar.content.trim();
                        (!c.is_empty()).then_some(c)
                    })
                {
                    p { class: "text-sm text-muted-foreground line-clamp-2", "{desc}" }
                }
                if !calendar.hashtags.is_empty() {
                    div { class: "flex flex-wrap gap-1",
                        for tag in calendar.hashtags.iter().take(4) {
                            span {
                                key: "ctag-{tag}",
                                class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px]",
                                "#{tag}"
                            }
                        }
                    }
                }
                div { class: "pt-2 border-t border-border/60",
                    AuthorHeader {
                        pubkey: calendar.pubkey.clone(),
                        name: creator_name,
                        picture: creator_pic,
                        avatar_class: "w-5 h-5 rounded-full".to_string(),
                        disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
                        name_class: "text-xs font-medium text-muted-foreground hover:underline".to_string(),
                    }
                }
            }
        }
    }
}

/// Interactive embed card for NIP-53 interactive meeting spaces (`30312` audio Nests)
/// and meeting rooms (`30313`).
#[component]
pub fn MeetingEmbedCard(live: LiveActivityEvent) -> Element {
    let nav = navigator();
    let use_24h = SETTINGS.resolve().calendar().read().use_24h_time;
    if let LiveActivityEvent::Space(ref ms) = live {
        let title = if ms.room_name.trim().is_empty() {
            "Audio Nest".to_string()
        } else {
            ms.room_name.clone()
        };
        let naddr = ms.naddr.clone();
        let (host_name, host_pic) = display_name_for_pubkey(&ms.pubkey);
        let cover_url = ms
            .image
            .as_deref()
            .filter(|u| is_valid_http_url(u))
            .map(str::to_string);
        let status = ms.status;
        let has_recording = ms
            .recording
            .as_deref()
            .is_some_and(is_valid_http_url);
        let time_str = ms.starts.filter(|&ts| ts > 0).map(|ts| {
            calendar_time::local_datetime_from_ts(ts)
                .map(|dt| {
                    format!(
                        "{} at {}",
                        dt.format("%a, %b %-d"),
                        calendar_time::format_dt_time(&dt, use_24h)
                    )
                })
                .unwrap_or_else(|| "Scheduled".to_string())
        });
        let speaker_count = ms
            .providers
            .iter()
            .filter(|p| ms.is_speak_capable(&p.pubkey) && !ms.is_host(&p.pubkey))
            .count()
            + 1;
        let cta_label = match status {
            crate::utils::nip53::RoomStatus::Open => "Join Audio",
            crate::utils::nip53::RoomStatus::Closed if has_recording => "Play Recording",
            crate::utils::nip53::RoomStatus::Planned => "View Scheduled",
            crate::utils::nip53::RoomStatus::Private => "Private Room",
            crate::utils::nip53::RoomStatus::Closed => "View Room",
        };
        let tags: Vec<String> = ms.hashtags.iter().take(3).cloned().collect();

        return rsx! {
            div {
                class: "my-2 rounded-xl border border-border bg-card overflow-hidden hover:border-violet-500/40 hover:shadow-sm transition cursor-pointer",
                "data-embedded-note": "true",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    if !naddr.is_empty() {
                        nav.push(Route::AddressViewer { address: naddr.clone() });
                    }
                },
                if let Some(ref img) = cover_url {
                    div { class: "relative h-28 w-full bg-muted overflow-hidden",
                        ResilientImage {
                            url: img.clone(),
                            alt: title.clone(),
                            class: "w-full h-full object-cover".to_string(),
                        }
                        div { class: "absolute inset-0 bg-gradient-to-t from-black/60 via-transparent to-transparent" }
                    }
                }
                div { class: "p-3.5 flex items-start gap-3",
                    div { class: "w-10 h-10 rounded-lg bg-violet-500/15 text-violet-600 dark:text-violet-400 flex items-center justify-center shrink-0",
                        WavesIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "flex-1 min-w-0 space-y-1.5",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            match status {
                                crate::utils::nip53::RoomStatus::Open => rsx! {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-red-600 text-white text-[10px] font-bold uppercase",
                                        span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                                        "LIVE AUDIO"
                                    }
                                },
                                crate::utils::nip53::RoomStatus::Planned => rsx! {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 text-[10px] font-semibold uppercase",
                                        ClockOutlineIcon { class: "w-3 h-3".to_string() }
                                        "Scheduled"
                                    }
                                },
                                crate::utils::nip53::RoomStatus::Private => rsx! {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-violet-500/15 text-violet-600 dark:text-violet-400 text-[10px] font-semibold uppercase",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        "Private"
                                    }
                                },
                                crate::utils::nip53::RoomStatus::Closed => rsx! {
                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold uppercase",
                                        "Ended"
                                    }
                                },
                            }
                            if has_recording {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 text-primary text-[10px] font-semibold",
                                    PlayIcon { class: "w-2.5 h-2.5".to_string() }
                                    "Recording"
                                }
                            }
                            if let Some(ref ts) = time_str {
                                span { class: "text-xs text-muted-foreground", "{ts}" }
                            }
                        }
                        h4 { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                        if let Some(ref summary) = ms.summary
                            && !summary.trim().is_empty()
                        {
                            p { class: "text-xs text-muted-foreground line-clamp-2", "{summary}" }
                        }
                        if !tags.is_empty() {
                            div { class: "flex items-center gap-1 flex-wrap",
                                for t in tags {
                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px]",
                                        "#{t}"
                                    }
                                }
                            }
                        }
                        div { class: "pt-1 flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2 min-w-0",
                                AuthorHeader {
                                    pubkey: ms.pubkey.clone(),
                                    name: host_name,
                                    picture: host_pic,
                                    avatar_class: "w-5 h-5 rounded-full".to_string(),
                                    disc_class: "bg-violet-500/20 text-violet-600 text-[9px] font-bold".to_string(),
                                    name_class: "text-xs text-muted-foreground hover:underline truncate".to_string(),
                                }
                                span { class: "text-[11px] text-muted-foreground shrink-0 flex items-center gap-0.5",
                                    UsersGroupOutlineIcon { class: "w-3 h-3".to_string() }
                                    "{speaker_count}"
                                }
                            }
                            span { class: "shrink-0 px-2.5 py-1 rounded-full bg-violet-600/15 text-violet-600 dark:text-violet-300 text-[11px] font-semibold",
                                "{cta_label}"
                            }
                        }
                    }
                }
            }
        };
    }

    let unified = UnifiedEvent::Live(live.clone());
    let title = unified.title().to_string();
    let naddr = unified.naddr().to_string();
    let is_live = unified.is_live();
    let start_ts = unified.start_timestamp();
    let time_str = if start_ts > 0 {
        calendar_time::local_datetime_from_ts(start_ts)
            .map(|dt| {
                format!(
                    "{} at {}",
                    dt.format("%a, %b %-d"),
                    calendar_time::format_dt_time(&dt, use_24h)
                )
            })
            .unwrap_or_else(|| "Scheduled".to_string())
    } else {
        "Open Space".to_string()
    };
    let (host_name, host_pic) = display_name_for_pubkey(unified.pubkey());
    let kind_badge = "Meeting Room";

    rsx! {
        div {
            class: "my-2 rounded-xl border border-border bg-card p-3.5 hover:border-primary/40 hover:shadow-sm transition cursor-pointer",
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if !naddr.is_empty() {
                    nav.push(Route::AddressViewer { address: naddr.clone() });
                }
            },
            div { class: "flex items-start gap-3",
                div { class: "w-10 h-10 rounded-lg bg-blue-500/15 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                    VideoCameraAltIcon { class: "w-5 h-5".to_string() }
                }
                div { class: "flex-1 min-w-0 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        if is_live {
                            span { class: "px-2 py-0.5 rounded-full bg-red-600 text-white text-[10px] font-bold uppercase animate-pulse",
                                "LIVE"
                            }
                        }
                        span { class: "px-2 py-0.5 rounded-full bg-blue-500/15 text-blue-700 dark:text-blue-300 text-[11px] font-medium",
                            "{kind_badge}"
                        }
                        span { class: "text-xs text-muted-foreground", "{time_str}" }
                    }
                    h4 { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                    if let Some(summary) = unified.summary() {
                        p { class: "text-xs text-muted-foreground line-clamp-2", "{summary}" }
                    }
                    div { class: "pt-1",
                        AuthorHeader {
                            pubkey: unified.pubkey().to_string(),
                            name: host_name,
                            picture: host_pic,
                            avatar_class: "w-5 h-5 rounded-full".to_string(),
                            disc_class: "bg-blue-500/20 text-blue-600 text-[9px] font-bold".to_string(),
                            name_class: "text-xs text-muted-foreground hover:underline".to_string(),
                        }
                    }
                }
            }
        }
    }
}

/// Embed card for Kind `31926` Availability Template ("Book Time").
#[component]
pub fn AvailabilityEmbedCard(template: crate::utils::nip52::AvailabilityTemplate) -> Element {
    let nav = navigator();
    let (host_name, host_pic) = display_name_for_pubkey(&template.pubkey);
    let naddr = template.naddr.clone();
    let mut days: Vec<&str> = Vec::new();
    for entry in &template.schedule {
        let short = match entry.day.as_str() {
            "MO" => "Mon",
            "TU" => "Tue",
            "WE" => "Wed",
            "TH" => "Thu",
            "FR" => "Fri",
            "SA" => "Sat",
            "SU" => "Sun",
            other => other,
        };
        if !days.contains(&short) {
            days.push(short);
        }
    }
    let days_summary = if days.is_empty() {
        "Custom hours".to_string()
    } else {
        days.join(" · ")
    };

    rsx! {
        div {
            class: "my-2 rounded-xl border border-border bg-card p-3.5 hover:border-primary/40 hover:shadow-sm transition cursor-pointer",
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if !naddr.is_empty() {
                    nav.push(Route::AddressViewer { address: naddr.clone() });
                }
            },
            div { class: "flex items-start justify-between gap-3",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-lg bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                        CalendarDaysIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0 space-y-1",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-medium",
                                "Bookable Hours"
                            }
                            span { class: "text-xs text-muted-foreground", "{template.duration_minutes} min" }
                            if let Some(sats) = template.amount_sats.filter(|&a| a > 0) {
                                span { class: "text-xs text-amber-600 dark:text-amber-400 font-medium",
                                    "⚡ {sats} sats"
                                }
                            }
                        }
                        h4 { class: "font-semibold text-sm text-foreground truncate",
                            if template.title.trim().is_empty() { "Book Time" } else { "{template.title}" }
                        }
                        p { class: "text-xs text-muted-foreground truncate",
                            "{days_summary}"
                            if let Some(ref tz) = template.timezone {
                                " · {tz}"
                            }
                        }
                        div { class: "pt-1",
                            AuthorHeader {
                                pubkey: template.pubkey.clone(),
                                name: host_name,
                                picture: host_pic,
                                avatar_class: "w-5 h-5 rounded-full".to_string(),
                                disc_class: "bg-emerald-500/20 text-emerald-600 text-[9px] font-bold".to_string(),
                                name_class: "text-xs text-muted-foreground hover:underline".to_string(),
                            }
                        }
                    }
                }
                span { class: "shrink-0 self-center px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-xs font-medium",
                    "Book →"
                }
            }
        }
    }
}
