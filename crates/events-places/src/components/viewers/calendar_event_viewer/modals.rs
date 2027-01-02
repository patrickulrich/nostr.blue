//! Modals and helper queries for [`super::CalendarEventViewer`].

use crate::components::modal::ModalSize;
use crate::components::Modal;
use crate::stores::calendar_store::{self, Calendar as Nip52Calendar, CalendarEvent, UnifiedEvent};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::auth_store;
use crate::stores::settings_store;
use crate::utils::nip53::LiveActivityEvent;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

#[component]
pub(super) fn ShareInviteModal(event: UnifiedEvent, on_close: EventHandler<()>) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut dm_recipient = use_signal(String::new);
    let mut dm_note = use_signal(String::new);
    let mut sending_dm = use_signal(|| false);
    let mut selected_mls = use_signal(String::new);
    let mut sending_mls = use_signal(|| false);

    let mls_groups = crate::lifecycle::marmot_group_port()
        .map(|p| p.list_groups_reactive())
        .unwrap_or_default();
    let naddr = event.naddr().to_string();
    let web_url = format!(
        "{}/calendar/{}",
        settings_store::get_canonical_external_origin(),
        naddr
    );
    let nostr_uri = format!("nostr:{naddr}");
    let title = event.title().to_string();

    rsx! {
        Modal {
            open: modal_open,
            title: "Share & Invite".to_string(),
            size: ModalSize::Md,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-4 text-sm",
                div { class: "flex flex-wrap gap-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium",
                        onclick: {
                            let url = web_url.clone();
                            let toast_api = toast;
                            move |_| {
                                let url = url.clone();
                                spawn(async move {
                                    match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                        Ok(()) => toast_api.success("Web link copied".to_string(), ToastOptions::new()),
                                        Err(e) => toast_api.error(format!("Copy failed: {e}"), ToastOptions::new()),
                                    }
                                });
                            }
                        },
                        "Copy Web Link"
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium",
                        onclick: {
                            let uri = nostr_uri.clone();
                            let toast_api = toast;
                            move |_| {
                                let uri = uri.clone();
                                spawn(async move {
                                    match crate::platform::clipboard::copy_to_clipboard(&uri).await {
                                        Ok(()) => toast_api.success("nostr:naddr copied".to_string(), ToastOptions::new()),
                                        Err(e) => toast_api.error(format!("Copy failed: {e}"), ToastOptions::new()),
                                    }
                                });
                            }
                        },
                        "Copy nostr:naddr"
                    }
                }

                // Invite via NIP-17 DM
                if *HAS_SIGNER.read() {
                    div { class: "pt-3 border-t border-border space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Invite via Encrypted DM (NIP-17)"
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                            placeholder: "Recipient npub1… or hex pubkey",
                            value: "{dm_recipient}",
                            oninput: move |e| dm_recipient.set(e.value()),
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                            placeholder: "Personal note (optional)",
                            value: "{dm_note}",
                            oninput: move |e| dm_note.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium disabled:opacity-50",
                            disabled: *sending_dm.read() || dm_recipient.read().trim().is_empty(),
                            onclick: {
                                let t = title.clone();
                                let uri = nostr_uri.clone();
                                let toast_api = toast;
                                move |_| {
                                    let raw_pk = dm_recipient.read().trim().to_string();
                                    let Some(pk) = crate::utils::nips::nip19::parse_pubkey(&raw_pk) else {
                                        toast_api.error("Invalid npub or hex pubkey".to_string(), ToastOptions::new());
                                        return;
                                    };
                                    let custom = dm_note.read().trim().to_string();
                                    let body = if custom.is_empty() {
                                        format!("You're invited to \"{t}\"!\n\n{uri}")
                                    } else {
                                        format!("{custom}\n\n{t}\n{uri}")
                                    };
                                    sending_dm.set(true);
                                    spawn(async move {
                                        let res = match crate::lifecycle::dms_action_port() {
                                            Some(port) => port.send_dm(pk.to_hex(), body).await,
                                            None => Err("DM service unavailable".to_string()),
                                        };
                                        match res {
                                            Ok(_) => {
                                                dm_recipient.set(String::new());
                                                dm_note.set(String::new());
                                                toast_api.success("Invitation sent via DM".to_string(), ToastOptions::new());
                                            }
                                            Err(e) => toast_api.error(format!("DM failed: {e}"), ToastOptions::new()),
                                        }
                                        sending_dm.set(false);
                                    });
                                }
                            },
                            if *sending_dm.read() { "Sending…" } else { "Send DM Invite" }
                        }
                    }

                    // Share to Marmot MLS Group
                    if !mls_groups.is_empty() {
                        div { class: "pt-3 border-t border-border space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Share to Marmot MLS Group"
                            }
                            div { class: "flex gap-2",
                                select {
                                    class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background",
                                    value: "{selected_mls}",
                                    onchange: move |e| selected_mls.set(e.value()),
                                    option { value: "", "Choose MLS group…" }
                                    for g in mls_groups.iter() {
                                        option { key: "sg-{g.mls_group_id_hex}", value: "{g.mls_group_id_hex}", "{g.name}" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg bg-emerald-600 text-white text-xs font-medium disabled:opacity-50",
                                    disabled: *sending_mls.read() || selected_mls.read().is_empty(),
                                    onclick: {
                                        let t = title.clone();
                                        let uri = nostr_uri.clone();
                                        let toast_api = toast;
                                        move |_| {
                                            let gid = selected_mls.read().clone();
                                            let body = format!("📅 {t}\n{uri}");
                                            sending_mls.set(true);
                                            spawn(async move {
                                                let res = match crate::lifecycle::marmot_group_port() {
                                                    Some(port) => port.send_text_message(gid, body).await,
                                                    None => Err("MLS group service unavailable".to_string()),
                                                };
                                                match res {
                                                    Ok(_) => toast_api.success("Shared to MLS group".to_string(), ToastOptions::new()),
                                                    Err(e) => toast_api.error(format!("Share failed: {e}"), ToastOptions::new()),
                                                }
                                                sending_mls.set(false);
                                            });
                                        }
                                    },
                                    "Share"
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
pub(super) fn AddToCalendarModal(event_coordinate: String, on_close: EventHandler<()>) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut my_cals = use_signal(Vec::<Nip52Calendar>::new);
    let mut loading = use_signal(|| true);
    let mut busy_d = use_signal(|| None::<String>);

    use_effect(move || {
        let Some(pk) = auth_store::get_pubkey() else {
            loading.set(false);
            return;
        };
        spawn(async move {
            if let Ok(cals) = calendar_store::fetch_calendars(&pk).await {
                my_cals.set(cals);
            }
            loading.set(false);
        });
    });

    rsx! {
        Modal {
            open: modal_open,
            title: "Add to My Calendars (Kind 31924)".to_string(),
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-2.5",
                if *loading.read() {
                    div { class: "h-16 rounded-lg bg-muted animate-pulse" }
                } else if my_cals.read().is_empty() {
                    p { class: "text-xs text-muted-foreground",
                        "You haven't created any NIP-52 calendars yet. Create one from /calendar!"
                    }
                } else {
                    for cal in my_cals.read().iter() {
                        {
                            let d_tag = cal.d_tag.clone();
                            let ev_coord = event_coordinate.clone();
                            let in_cal = cal.event_refs.iter().any(|r| r == &ev_coord);
                            let is_busy = busy_d.read().as_deref() == Some(d_tag.as_str());
                            let toast_api = toast;
                            rsx! {
                                label {
                                    key: "atc-{cal.coordinate}",
                                    class: "flex items-center justify-between gap-2 p-2.5 rounded-lg border border-border hover:bg-accent/50 cursor-pointer text-xs",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        input {
                                            r#type: "checkbox",
                                            checked: in_cal,
                                            disabled: is_busy,
                                            onchange: move |e| {
                                                let add = e.checked();
                                                let d = d_tag.clone();
                                                let c = ev_coord.clone();
                                                busy_d.set(Some(d.clone()));
                                                spawn(async move {
                                                    match calendar_store::update_calendar_membership(&d, &c, add).await {
                                                        Ok(()) => {
                                                            let mut list = my_cals.write();
                                                            if let Some(target) = list.iter_mut().find(|x| x.d_tag == d) {
                                                                if add {
                                                                    if !target.event_refs.contains(&c) {
                                                                        target.event_refs.push(c);
                                                                    }
                                                                } else {
                                                                    target.event_refs.retain(|r| r != &c);
                                                                }
                                                            }
                                                            toast_api.success(
                                                                if add { "Added to calendar".to_string() } else { "Removed from calendar".to_string() },
                                                                ToastOptions::new(),
                                                            );
                                                        }
                                                        Err(err) => toast_api.error(format!("Failed: {err}"), ToastOptions::new()),
                                                    }
                                                    busy_d.set(None);
                                                });
                                            },
                                        }
                                        span { class: "font-medium truncate", "{cal.title}" }
                                    }
                                    span { class: "text-muted-foreground shrink-0", "{cal.event_refs.len()} events" }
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
pub(super) fn OrganizerUpdateModal(
    coordinate: String,
    attendee_pubkeys: Vec<String>,
    on_close: EventHandler<()>,
    on_posted: EventHandler<(String, String)>,
) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut message = use_signal(String::new);
    let mut busy = use_signal(|| false);

    rsx! {
        Modal {
            open: modal_open,
            title: "Post Organizer Update".to_string(),
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Posts a highlighted update to the event thread and notifies {attendee_pubkeys.len()} RSVP'd attendee(s)."
                }
                textarea {
                    rows: "3",
                    class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                    placeholder: "Venue entrance moved to the north door, starting 15m late…",
                    value: "{message}",
                    oninput: move |e| message.set(e.value()),
                }
                div { class: "flex justify-end gap-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-1.5 text-xs rounded-lg bg-primary text-primary-foreground font-medium disabled:opacity-50",
                        disabled: *busy.read() || message.read().trim().is_empty(),
                        onclick: move |_| {
                            let msg = message.read().trim().to_string();
                            let coord = coordinate.clone();
                            let pks = attendee_pubkeys.clone();
                            let toast_api = toast;
                            busy.set(true);
                            spawn(async move {
                                match calendar_store::publish_organizer_update(&coord, &msg, &pks).await {
                                    Ok(ev_id) => {
                                        toast_api.success("Organizer update posted".to_string(), ToastOptions::new());
                                        on_posted.call((ev_id, msg));
                                    }
                                    Err(e) => toast_api.error(format!("Failed: {e}"), ToastOptions::new()),
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Posting…" } else { "Post Update" }
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn CancelOrDeleteModal(
    event: UnifiedEvent,
    attendee_pubkeys: Vec<String>,
    on_close: EventHandler<()>,
    on_cancelled: EventHandler<()>,
    on_deleted: EventHandler<()>,
) -> Element {
    let modal_open = use_signal(|| true);
    let toast = consume_toast();
    let mut reason = use_signal(String::new);
    let mut notify = use_signal(|| true);
    let mut busy = use_signal(|| false);

    let cal_opt: Option<CalendarEvent> = match &event {
        UnifiedEvent::Calendar(c) => Some(c.clone()),
        UnifiedEvent::Live(_) => None,
    };

    rsx! {
        Modal {
            open: modal_open,
            title: "Cancel or Delete Event".to_string(),
            size: ModalSize::Md,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-4 text-sm",
                if let Some(cal) = cal_opt {
                    div { class: "p-3.5 rounded-xl border border-amber-500/40 bg-amber-500/5 space-y-2.5",
                        h4 { class: "font-semibold text-foreground text-sm",
                            "Option 1: Cancel & Notify Attendees (Recommended)"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Publishes a replacement event marked status=cancelled so every attendee's calendar clearly shows the cancellation instead of silently disappearing."
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                            placeholder: "Optional cancellation note (e.g., rescheduled due to weather)",
                            value: "{reason}",
                            oninput: move |e| reason.set(e.value()),
                        }
                        label { class: "flex items-center gap-2 text-xs cursor-pointer",
                            input {
                                r#type: "checkbox",
                                checked: *notify.read(),
                                onchange: move |e| notify.set(e.checked()),
                            }
                            "Notify {attendee_pubkeys.len()} RSVP'd attendee(s) in the event thread"
                        }
                        button {
                            r#type: "button",
                            class: "w-full py-2 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold transition disabled:opacity-50",
                            disabled: *busy.read(),
                            onclick: move |_| {
                                let cal_c = cal.clone();
                                let r = reason.read().trim().to_string();
                                let do_notify = *notify.read();
                                let pks = attendee_pubkeys.clone();
                                let toast_api = toast;
                                busy.set(true);
                                spawn(async move {
                                    match calendar_store::cancel_calendar_event(&cal_c, &r, do_notify, &pks).await {
                                        Ok(_) => {
                                            toast_api.success("Event marked as cancelled".to_string(), ToastOptions::new());
                                            on_cancelled.call(());
                                        }
                                        Err(e) => toast_api.error(format!("Cancel failed: {e}"), ToastOptions::new()),
                                    }
                                    busy.set(false);
                                });
                            },
                            if *busy.read() { "Cancelling…" } else { "Mark Event Cancelled" }
                        }
                    }
                }

                div { class: "p-3.5 rounded-xl border border-destructive/40 bg-destructive/5 space-y-2.5",
                    h4 { class: "font-semibold text-destructive text-sm",
                        "Option 2: Permanently Delete (NIP-09)"
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Publishes a kind-5 deletion request to relays. Relays are not guaranteed to honor deletions, and attendees won't receive a cancellation notice."
                    }
                    button {
                        r#type: "button",
                        class: "w-full py-2 rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 text-xs font-semibold transition disabled:opacity-50",
                        disabled: *busy.read(),
                        onclick: move |_| {
                            let coord = event.coordinate().to_string();
                            let eid = event.event_id().to_string();
                            let r = reason.read().trim().to_string();
                            let toast_api = toast;
                            busy.set(true);
                            spawn(async move {
                                match calendar_store::delete_calendar_event_with_reason(
                                    &coord,
                                    (!eid.is_empty()).then_some(eid.as_str()),
                                    &r,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        toast_api.success("Deletion request sent".to_string(), ToastOptions::new());
                                        on_deleted.call(());
                                    }
                                    Err(e) => toast_api.error(format!("Delete failed: {e}"), ToastOptions::new()),
                                }
                                busy.set(false);
                            });
                        },
                        if *busy.read() { "Deleting…" } else { "Permanently Delete Event" }
                    }
                }
            }
        }
    }
}

pub(super) async fn fetch_parent_space_url(unified_event: &UnifiedEvent) -> Option<String> {
    if let UnifiedEvent::Live(LiveActivityEvent::Meeting(meeting)) = unified_event
        && let Some(space_coord) = &meeting.space_coordinate
    {
        let space = calendar_store::fetch_meeting_space_by_coordinate(space_coord)
            .await
            .ok()
            .flatten()?;
        return Some(space.service_url);
    }
    None
}
