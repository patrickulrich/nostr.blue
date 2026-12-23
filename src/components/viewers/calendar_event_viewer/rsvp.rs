//! RSVP controls and attendees wall for [`super::CalendarEventViewer`].

use crate::components::icons::{DownloadArrowIcon, ExternalLinkIcon, UsersGroupOutlineIcon};
use crate::components::UserAvatar;
use crate::routes::Route;
use crate::stores::calendar_store::{CalendarEvent, CalendarRsvp, FreeBusy, RsvpStatus};
use crate::stores::nostr_client::is_following_cached;
use crate::stores::profiles;
use crate::utils::ics;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AttendeeTab {
    Going,
    Maybe,
    CantGo,
}

#[component]
pub(super) fn RsvpCard(
    cal: CalendarEvent,
    is_cancelled: bool,
    has_signer: bool,
    going_count: usize,
    rsvp_status: ReadSignal<Option<RsvpStatus>>,
    mut rsvp_note: Signal<String>,
    mut rsvp_free_busy: Signal<FreeBusy>,
    mut show_rsvp_options: Signal<bool>,
    rsvp_loading: ReadSignal<bool>,
    on_rsvp: EventHandler<RsvpStatus>,
) -> Element {
    let toast = consume_toast();
    rsx! {
        div { class: "rounded-xl border border-border bg-card p-4 space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                h2 { class: "text-sm font-semibold text-foreground",
                    if is_cancelled { "RSVP Closed" } else { "Are you going?" }
                }
                if let Some(limit) = cal.rsvp_limit {
                    span { class: "text-xs text-muted-foreground",
                        "{going_count} / {limit} spots filled"
                    }
                }
            }
            if let Some(limit) = cal.rsvp_limit {
                {
                    let pct = ((going_count as f64 / limit.max(1) as f64) * 100.0).min(100.0);
                    rsx! {
                        div { class: "w-full h-1.5 rounded-full bg-muted overflow-hidden",
                            div {
                                class: "h-full bg-emerald-500 transition-all",
                                style: "width: {pct:.1}%;",
                            }
                        }
                    }
                }
            }
            if has_signer && !is_cancelled {
                div { class: "grid grid-cols-3 gap-2",
                    for (st, lbl, active_cls) in [
                        (RsvpStatus::Accepted, "Going", "bg-emerald-600 text-white border-emerald-600"),
                        (RsvpStatus::Tentative, "Maybe", "bg-amber-500 text-white border-amber-500"),
                        (RsvpStatus::Declined, "Can't go", "bg-rose-600 text-white border-rose-600"),
                    ] {
                        {
                            let selected = *rsvp_status.read() == Some(st);
                            rsx! {
                                button {
                                    key: "det-rsvp-{lbl}",
                                    r#type: "button",
                                    class: if selected {
                                        format!("py-2 px-3 rounded-lg text-sm font-semibold border transition {active_cls}")
                                    } else {
                                        "py-2 px-3 rounded-lg text-sm font-medium border border-border bg-background hover:bg-accent transition".to_string()
                                    },
                                    disabled: *rsvp_loading.read(),
                                    onclick: move |_| on_rsvp.call(st),
                                    "{lbl}"
                                }
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "text-xs text-primary hover:underline",
                    onclick: move |_| {
                        let cur = *show_rsvp_options.peek();
                        show_rsvp_options.set(!cur);
                    },
                    if *show_rsvp_options.read() {
                        "Hide RSVP note & Free/Busy"
                    } else {
                        "+ Add RSVP note or Free/Busy status"
                    }
                }
                if *show_rsvp_options.read() {
                    div { class: "pt-2 space-y-2 border-t border-border/60",
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                            placeholder: "Optional RSVP note (e.g., bringing snacks!)",
                            value: "{rsvp_note}",
                            oninput: move |e| rsvp_note.set(e.value()),
                        }
                        div { class: "flex items-center gap-3 text-xs",
                            span { class: "text-muted-foreground", "Show on my calendar as:" }
                            label { class: "flex items-center gap-1 cursor-pointer",
                                input {
                                    r#type: "radio",
                                    name: "rsvp-fb",
                                    checked: *rsvp_free_busy.read() == FreeBusy::Busy,
                                    onchange: move |_| rsvp_free_busy.set(FreeBusy::Busy),
                                }
                                "Busy"
                            }
                            label { class: "flex items-center gap-1 cursor-pointer",
                                input {
                                    r#type: "radio",
                                    name: "rsvp-fb",
                                    checked: *rsvp_free_busy.read() == FreeBusy::Free,
                                    onchange: move |_| rsvp_free_busy.set(FreeBusy::Free),
                                }
                                "Free"
                            }
                        }
                    }
                }
            } else if !has_signer {
                div { class: "text-xs text-muted-foreground flex items-center justify-between gap-2",
                    span { "Sign in to RSVP and add this event to your schedule." }
                    Link {
                        to: Route::Settings {},
                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground font-medium",
                        "Sign In"
                    }
                }
            }

            // Add to External Calendars strip
            div { class: "pt-2.5 border-t border-border/60 flex items-center gap-2 flex-wrap text-xs",
                span { class: "text-muted-foreground", "Add to:" }
                a {
                    href: "{ics::google_calendar_url(&cal)}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                    "Google"
                }
                a {
                    href: "{ics::outlook_calendar_url(&cal)}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                    "Outlook"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-border hover:bg-accent transition",
                    onclick: {
                        let cal_c = cal.clone();
                        let toast_api = toast;
                        move |_| {
                            let content = ics::export_event_to_ics(&cal_c);
                            let filename = ics::safe_ics_filename(&cal_c.title, "event");
                            match crate::platform::download::save_file(
                                &filename,
                                &content,
                                "text/calendar;charset=utf-8",
                            ) {
                                Ok(()) => toast_api.success("Downloaded .ics file".to_string(), ToastOptions::new()),
                                Err(e) => toast_api.error(format!("Export failed: {e}"), ToastOptions::new()),
                            }
                        }
                    },
                    DownloadArrowIcon { class: "w-3 h-3".to_string() }
                    ".ics"
                }
            }
        }
    }
}

#[component]
pub(super) fn AttendeesWall(
    cal_event_id: String,
    going_list: Vec<CalendarRsvp>,
    maybe_list: Vec<CalendarRsvp>,
    declined_list: Vec<CalendarRsvp>,
    mut attendee_tab: Signal<AttendeeTab>,
) -> Element {
    let going_count = going_list.len();
    let maybe_count = maybe_list.len();
    let declined_count = declined_list.len();
    let active_list = match *attendee_tab.read() {
        AttendeeTab::Going => &going_list,
        AttendeeTab::Maybe => &maybe_list,
        AttendeeTab::CantGo => &declined_list,
    };

    rsx! {
        div { class: "rounded-xl border border-border bg-card p-4 space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    UsersGroupOutlineIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground", "Attendees" }
                }
                div { class: "flex items-center gap-1",
                    for (t, lbl) in [
                        (AttendeeTab::Going, format!("Going ({going_count})")),
                        (AttendeeTab::Maybe, format!("Maybe ({maybe_count})")),
                        (AttendeeTab::CantGo, format!("Can't go ({declined_count})")),
                    ] {
                        button {
                            key: "atab-{lbl}",
                            r#type: "button",
                            class: if *attendee_tab.read() == t {
                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground"
                            } else {
                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:bg-accent"
                            },
                            onclick: move |_| attendee_tab.set(t),
                            "{lbl}"
                        }
                    }
                }
            }
            if active_list.is_empty() {
                p { class: "text-xs text-muted-foreground py-2", "No responses in this category yet." }
            } else {
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                    for r in active_list.iter().take(40) {
                        {
                            let rm = profiles::get_profile_tracked(&r.pubkey);
                            let rname = rm
                                .as_ref()
                                .and_then(profiles::display_name_or_name)
                                .unwrap_or_else(|| truncate_pubkey(&r.pubkey));
                            let rpic = rm.and_then(|m| m.picture);
                            let follows = is_following_cached(&r.pubkey);
                            let is_stale = r
                                .event_id_ref
                                .as_deref()
                                .is_some_and(|id| !id.is_empty() && !cal_event_id.is_empty() && id != cal_event_id);
                            rsx! {
                                Link {
                                    key: "att-{r.pubkey}",
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&r.pubkey),
                                    },
                                    class: "flex items-start gap-2.5 p-2 rounded-lg hover:bg-accent/50 transition",
                                    UserAvatar {
                                        picture: rpic,
                                        name: rname.clone(),
                                        class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                        disc_class: "bg-primary/20 text-primary text-xs font-bold".to_string(),
                                        alt: "Attendee".to_string(),
                                    }
                                    div { class: "min-w-0 flex-1",
                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                            span { class: "text-xs font-semibold text-foreground truncate", "{rname}" }
                                            if follows {
                                                span { class: "px-1.5 py-0.2 rounded bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-medium",
                                                    "Following"
                                                }
                                            }
                                            if is_stale {
                                                span {
                                                    class: "px-1.5 py-0.2 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px]",
                                                    title: "RSVP submitted before latest event update",
                                                    "Prev version"
                                                }
                                            }
                                        }
                                        if !r.note.trim().is_empty() {
                                            p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5", "{r.note}" }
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
