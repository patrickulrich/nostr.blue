use crate::components::chat::format_chat_day_label;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckIcon, ClockIcon, FileIcon, LockIcon, PenSquareIcon,
    PhoneCallIcon, RefreshIcon, SearchIcon, SendIcon, SpinnerIcon, TrashIcon, UsersIcon, VideoIcon,
    XIcon,
};
use crate::components::modal::ModalSize;
use crate::components::{
    Modal, Nip05Badge, Sheet, SheetContent, SheetSide, UserAvatar, WotAuthorCue,
};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::PickedFile;
use crate::routes::Route;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, dms, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::prelude::{EventId, PublicKey};
use nostrblue_core::stores::call_store::{self, CallDirection, CallOutcome};
use nostrblue_core::stores::ui::settings_store;
use nostrblue_protocol::nips::nip_ac::CallType;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashMap;
use std::time::Duration;

fn format_call_duration(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    if mins >= 60 {
        let hrs = mins / 60;
        let rem_mins = mins % 60;
        format!("{hrs}:{rem_mins:02}:{rem:02}")
    } else {
        format!("{mins}:{rem:02}")
    }
}

#[component]
pub(super) fn DmDeliveryModal(
    #[props(default = None)] rumor_id: Option<EventId>,
    record: dms::DmDeliveryRecord,
    on_retry: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    let per_recipient: Vec<dms::RecipientDeliveryInfo> = rumor_id
        .as_ref()
        .map(dms::get_recipient_delivery_statuses)
        .filter(|list| !list.is_empty())
        .unwrap_or_else(|| {
            record
                .conversation_key
                .split(',')
                .map(str::trim)
                .filter(|pk| !pk.is_empty() && !pk.eq_ignore_ascii_case(&my_pk))
                .map(|pk| {
                    let lower = pk.to_ascii_lowercase();
                    let unreachable_key = format!("unreachable-{lower}");
                    let status = if record.recipient_wrap_outcomes.get(&unreachable_key) == Some(&false) {
                        dms::RecipientDeliveryStatus::NoInboxRelays
                    } else {
                        match &record.status {
                            dms::DmDeliveryStatus::Sent { .. } => dms::RecipientDeliveryStatus::Delivered,
                            dms::DmDeliveryStatus::Failed(err) => {
                                dms::RecipientDeliveryStatus::Failed(err.clone())
                            }
                            dms::DmDeliveryStatus::Sending | dms::DmDeliveryStatus::Partial { .. } => {
                                dms::RecipientDeliveryStatus::Sending
                            }
                        }
                    };
                    dms::RecipientDeliveryInfo {
                        pubkey_hex: lower,
                        status,
                        relays: record.relays.clone(),
                        wrap_event_id: None,
                    }
                })
                .collect()
        });
    let can_retry = matches!(
        record.status,
        dms::DmDeliveryStatus::Failed(_) | dms::DmDeliveryStatus::Partial { .. }
    );
    rsx! {
        Modal {
            open,
            title: Some("Encrypted Delivery Details".to_string()),
            size: Some(ModalSize::Md),
            on_close: move |_| on_close.call(()),
            div { class: "p-4 space-y-3.5",
                p { class: "text-xs text-muted-foreground",
                    match &record.status {
                        dms::DmDeliveryStatus::Sending => "Status: Sending gift wraps to inbox relays…".to_string(),
                        dms::DmDeliveryStatus::Sent { relay_count } => {
                            format!("Status: Confirmed by {relay_count} inbox relay(s)")
                        }
                        dms::DmDeliveryStatus::Partial { ok, total } => {
                            format!("Status: Partial delivery ({ok}/{total} recipient wraps confirmed)")
                        }
                        dms::DmDeliveryStatus::Failed(err) => format!("Status: Failed — {err}"),
                    }
                }
                if !per_recipient.is_empty() {
                    div { class: "space-y-1.5",
                        p { class: "text-xs font-semibold text-foreground",
                            "Per-Recipient Delivery ({per_recipient.len()})"
                        }
                        div { class: "space-y-1.5 max-h-48 overflow-y-auto scrollbar-styled",
                            for item in per_recipient.iter() {
                                {
                                    let prof = profiles::get_cached_profile_tracked(&item.pubkey_hex);
                                    let name = prof
                                        .as_ref()
                                        .map(|p| p.get_display_name())
                                        .unwrap_or_else(|| format_npub_short(&item.pubkey_hex));
                                    let pic = prof.as_ref().and_then(|p| p.picture.clone());
                                    rsx! {
                                        div {
                                            key: "rcpt-{item.pubkey_hex}",
                                            class: "p-2.5 rounded-xl border border-border/70 bg-muted/30 flex items-start justify-between gap-2 text-xs",
                                            div { class: "flex items-center gap-2 min-w-0",
                                                UserAvatar {
                                                    picture: pic,
                                                    name: name.clone(),
                                                    class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                    author_pubkey: Some(item.pubkey_hex.clone()),
                                                }
                                                div { class: "min-w-0",
                                                    p { class: "font-medium text-foreground truncate", "{name}" }
                                                    if let dms::RecipientDeliveryStatus::Failed(ref err) = item.status {
                                                        p { class: "text-[11px] text-destructive break-words", "{err}" }
                                                    } else if !item.relays.is_empty() {
                                                        p { class: "text-[11px] text-muted-foreground",
                                                            "{item.relays.len()} inbox relay(s)"
                                                        }
                                                    }
                                                }
                                            }
                                            match &item.status {
                                                dms::RecipientDeliveryStatus::Delivered => rsx! {
                                                    span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                                        "Delivered"
                                                    }
                                                },
                                                dms::RecipientDeliveryStatus::NoInboxRelays => rsx! {
                                                    span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-semibold shrink-0",
                                                        "No kind:10050 relays"
                                                    }
                                                },
                                                dms::RecipientDeliveryStatus::Failed(_) => rsx! {
                                                    span { class: "px-2 py-0.5 rounded-full bg-destructive/15 text-destructive text-[10px] font-semibold shrink-0",
                                                        "Failed"
                                                    }
                                                },
                                                dms::RecipientDeliveryStatus::Sending => rsx! {
                                                    span { class: "px-2 py-0.5 rounded-full bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-semibold shrink-0",
                                                        "Sending…"
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !record.accepted_relays.is_empty() {
                    div { class: "space-y-1",
                        p { class: "text-xs font-semibold text-foreground", "Confirmed Relays (OK)" }
                        ul { class: "text-xs text-emerald-600 dark:text-emerald-400 space-y-1 max-h-28 overflow-y-auto scrollbar-styled",
                            for r in record.accepted_relays.iter() {
                                li { key: "{r}", class: "flex items-center gap-1.5 truncate",
                                    CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    span { class: "truncate font-mono", "{r}" }
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-1",
                    p { class: "text-xs font-semibold text-foreground", "Target NIP-17 Inbox Relays (kind 10050)" }
                    if record.relays.is_empty() {
                        p { class: "text-xs text-muted-foreground", "None" }
                    } else {
                        ul { class: "text-xs text-muted-foreground space-y-1 max-h-32 overflow-y-auto scrollbar-styled font-mono",
                            for r in record.relays.iter() {
                                li { key: "{r}", class: "truncate", "{r}" }
                            }
                        }
                    }
                }
                div { class: "flex items-center justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 rounded-full border border-border text-xs font-medium hover:bg-accent cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "{tr(\"common.close\")}"
                    }
                    if can_retry {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                            onclick: move |_| {
                                on_retry.call(());
                                on_close.call(());
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            "Retry Delivery"
                        }
                    }
                }
            }
        }
    }
}

/// Group Participant Sheet (`Sheet` from `crates/ui`) for multi-participant NIP-17 DM rooms.
/// Displays every participant with avatar, NIP-05 badge, WoT badge, and live `kind:10050`
/// inbox relay readiness.
#[component]
pub(super) fn GroupParticipantsSheet(
    participants: Vec<String>,
    subject: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let my_pk = auth_store::get_pubkey().unwrap_or_default().to_ascii_lowercase();
    let mut all_members = participants.clone();
    if !my_pk.is_empty() && !all_members.iter().any(|p| p.eq_ignore_ascii_case(&my_pk)) {
        all_members.insert(0, my_pk.clone());
    }
    let mut readiness = use_signal(HashMap::<String, Option<Vec<String>>>::new);
    let mut checking = use_signal(|| true);
    let guard = use_stale_guard();

    let members_for_fetch = all_members.clone();
    use_effect(use_reactive(&members_for_fetch, move |pks| {
        let stamp = guard.bump();
        checking.set(true);
        spawn(async move {
            let map = dms::fetch_participants_inbox_readiness(&pks).await;
            if !guard.is_stale(stamp) {
                readiness.set(map);
                checking.set(false);
            }
        });
    }));

    let readiness_snap = readiness.read().clone();
    let is_checking = *checking.read();
    let members_for_refresh = all_members.clone();

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "p-0 flex flex-col bg-background border-l border-border w-full max-w-sm".to_string(),
                aria_label: "Group participants",
                div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 shrink-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        UsersIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                        div { class: "min-w-0",
                            h3 { class: "text-sm font-bold text-foreground truncate",
                                if let Some(ref subj) = subject {
                                    "{subj}"
                                } else {
                                    "Group Participants"
                                }
                            }
                            p { class: "text-[11px] text-muted-foreground",
                                "{all_members.len()} NIP-17 participant(s)"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1 shrink-0",
                        button {
                            r#type: "button",
                            aria_label: "Re-check inbox relays",
                            title: "Re-check kind:10050 inbox relays",
                            disabled: is_checking,
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let stamp = guard.bump();
                                let pks = members_for_refresh.clone();
                                checking.set(true);
                                spawn(async move {
                                    let map = dms::fetch_participants_inbox_readiness(&pks).await;
                                    if !guard.is_stale(stamp) {
                                        readiness.set(map);
                                        checking.set(false);
                                    }
                                });
                            },
                            RefreshIcon {
                                class: if is_checking {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Close participants",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
                div { class: "flex-1 overflow-y-auto scrollbar-styled p-3 space-y-2",
                    for pk in all_members.iter() {
                        {
                            let pk_lower = pk.to_ascii_lowercase();
                            let is_me = !my_pk.is_empty() && pk_lower == my_pk;
                            let prof = profiles::get_cached_profile_tracked(&pk_lower);
                            let name = prof
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| format_npub_short(&pk_lower));
                            let pic = prof.as_ref().and_then(|p| p.picture.clone());
                            let nip05 = prof.as_ref().and_then(|p| p.nip05.clone());
                            let relay_state = readiness_snap.get(&pk_lower).cloned();
                            rsx! {
                                div {
                                    key: "gp-{pk_lower}",
                                    class: "p-3 rounded-xl border border-border/70 bg-card flex items-start gap-2.5",
                                    UserAvatar {
                                        picture: pic,
                                        name: name.clone(),
                                        class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                        author_pubkey: Some(pk_lower.clone()),
                                    }
                                    div { class: "flex-1 min-w-0 space-y-1",
                                        div { class: "flex items-center gap-1.5 min-w-0",
                                            Link {
                                                to: Route::AddressViewer {
                                                    address: crate::utils::nips::nip19_urls::profile_route_id(&pk_lower),
                                                },
                                                class: "text-xs font-semibold text-foreground hover:underline truncate",
                                                "{name}"
                                            }
                                            if is_me {
                                                span { class: "px-1.5 py-0.5 rounded-full bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-semibold shrink-0",
                                                    "You"
                                                }
                                            } else {
                                                WotAuthorCue { author_pubkey: pk_lower.clone() }
                                            }
                                        }
                                        if let Some(ref n05) = nip05 {
                                            div { class: "text-[11px] text-muted-foreground truncate",
                                                Nip05Badge {
                                                    pubkey: pk_lower.clone(),
                                                    nip05: n05.clone(),
                                                    show_address: true,
                                                }
                                            }
                                        } else {
                                            p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                "{format_npub_short(&pk_lower)}"
                                            }
                                        }
                                        div { class: "pt-0.5",
                                            match relay_state {
                                                None if is_checking => rsx! {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium",
                                                        "Checking kind:10050…"
                                                    }
                                                },
                                                Some(Some(ref urls)) if !urls.is_empty() => rsx! {
                                                    span {
                                                        class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                                        title: "{urls.join(\", \")}",
                                                        CheckIcon { class: "w-3 h-3".to_string() }
                                                        "{urls.len()} inbox relay(s)"
                                                    }
                                                },
                                                Some(Some(_)) => rsx! {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-semibold",
                                                        AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                        "No kind:10050 relays"
                                                    }
                                                },
                                                _ => rsx! {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium",
                                                        "Relay lookup unavailable"
                                                    }
                                                },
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

/// Compact per-account NIP-AC Call History drawer (`Sheet` from `crates/ui`).
#[component]
pub(super) fn CallHistorySheet(on_close: EventHandler<()>) -> Element {
    let toast = consume_toast();
    let _phase = call_store::ACTIVE_CALL.read().phase;
    let mut refresh_tick = use_signal(|| 0u32);
    let _tick = *refresh_tick.read();
    let entries = call_store::get_call_history();
    let call_in_progress = *nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE.read();

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "p-0 flex flex-col bg-background border-l border-border w-full max-w-sm".to_string(),
                aria_label: "{tr(\"dms.call_history\")}",
                div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 shrink-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        PhoneCallIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                        div { class: "min-w-0",
                            h3 { class: "text-sm font-bold text-foreground truncate", "{tr(\"dms.call_history\")}" }
                            p { class: "text-[11px] text-muted-foreground",
                                "{entries.len()} recent call(s)"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1 shrink-0",
                        if !entries.is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear call history",
                                title: "Clear call history",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border hover:bg-destructive/10 hover:text-destructive text-[11px] font-medium text-muted-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    call_store::clear_call_history();
                                    let next = refresh_tick.peek().wrapping_add(1);
                                    refresh_tick.set(next);
                                },
                                TrashIcon { class: "w-3 h-3".to_string() }
                                "Clear"
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "{tr(\"common.close\")}",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
                div { class: "flex-1 overflow-y-auto scrollbar-styled p-3 space-y-2",
                    if entries.is_empty() {
                        div { class: "py-12 text-center space-y-2 px-4",
                            PhoneCallIcon { class: "w-8 h-8 mx-auto text-muted-foreground/50".to_string() }
                            p { class: "text-sm font-semibold text-foreground", "No calls yet" }
                            p { class: "text-xs text-muted-foreground",
                                "Completed, missed, and declined NIP-AC voice & video calls appear here."
                            }
                        }
                    } else {
                        for entry in entries.iter() {
                            {
                                let prof = profiles::get_cached_profile_tracked(&entry.peer_pubkey);
                                let name = prof
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| format_npub_short(&entry.peer_pubkey));
                                let pic = prof.as_ref().and_then(|p| p.picture.clone());
                                let dir_lbl = match entry.direction {
                                    CallDirection::Incoming => "Incoming",
                                    CallDirection::Outgoing => "Outgoing",
                                };
                                let media_lbl = match entry.call_type {
                                    CallType::Voice => "Voice",
                                    CallType::Video => "Video",
                                };
                                let (outcome_lbl, outcome_cls) = match entry.outcome {
                                    CallOutcome::Answered => (
                                        "Answered",
                                        "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400",
                                    ),
                                    CallOutcome::Missed => (
                                        "Missed",
                                        "bg-destructive/15 text-destructive",
                                    ),
                                    CallOutcome::Rejected => (
                                        "Rejected",
                                        "bg-amber-500/15 text-amber-700 dark:text-amber-300",
                                    ),
                                    CallOutcome::Ended => (
                                        "Ended",
                                        "bg-muted text-muted-foreground",
                                    ),
                                };
                                let target_peers = if entry.peer_pubkeys.is_empty() {
                                    vec![entry.peer_pubkey.clone()]
                                } else {
                                    entry.peer_pubkeys.clone()
                                };
                                let target_voice = target_peers.clone();
                                let target_video = target_peers;
                                let toast_v = toast;
                                let toast_vid = toast;
                                rsx! {
                                    div {
                                        key: "ch-{entry.call_id}-{entry.started_at}",
                                        class: "p-3 rounded-xl border border-border/70 bg-card flex items-center justify-between gap-2.5",
                                        div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                                            UserAvatar {
                                                picture: pic,
                                                name: name.clone(),
                                                class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                                author_pubkey: Some(entry.peer_pubkey.clone()),
                                            }
                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                div { class: "flex items-center gap-1.5 min-w-0",
                                                    p { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                                                    if entry.peer_pubkeys.len() > 1 {
                                                        span { class: "text-[10px] text-muted-foreground shrink-0",
                                                            "+{entry.peer_pubkeys.len() - 1}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground",
                                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-semibold {outcome_cls}",
                                                        "{outcome_lbl}"
                                                    }
                                                    span { "{dir_lbl} {media_lbl}" }
                                                    if entry.duration_secs > 0 {
                                                        span { "· {format_call_duration(entry.duration_secs)}" }
                                                    }
                                                }
                                                p { class: "text-[10px] text-muted-foreground",
                                                    "{format_chat_day_label(entry.started_at)}"
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-1 shrink-0",
                                            button {
                                                r#type: "button",
                                                aria_label: "Voice call back",
                                                title: "Voice call",
                                                disabled: call_in_progress,
                                                class: "p-2 rounded-full border border-border/70 bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-40 cursor-pointer",
                                                onclick: move |_| {
                                                    let t = toast_v;
                                                    if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                                        t.info(
                                                            "WebRTC calls are off".to_string(),
                                                            ToastOptions::new()
                                                                .description("Enable Audio & Video Calls in Settings → Messages (/settings/messages).")
                                                                .duration(Duration::from_secs(4)),
                                                        );
                                                        return;
                                                    }
                                                    let peers = target_voice.clone();
                                                    on_close.call(());
                                                    spawn(async move {
                                                        if let Err(err) = call_store::start_call(peers, CallType::Voice).await {
                                                            t.error(
                                                                "Could not start call".to_string(),
                                                                ToastOptions::new().description(err).duration(Duration::from_secs(4)),
                                                            );
                                                        }
                                                    });
                                                },
                                                PhoneCallIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Video call back",
                                                title: "Video call",
                                                disabled: call_in_progress,
                                                class: "p-2 rounded-full border border-border/70 bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-40 cursor-pointer",
                                                onclick: move |_| {
                                                    let t = toast_vid;
                                                    if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                                        t.info(
                                                            "WebRTC calls are off".to_string(),
                                                            ToastOptions::new()
                                                                .description("Enable Audio & Video Calls in Settings → Messages (/settings/messages).")
                                                                .duration(Duration::from_secs(4)),
                                                        );
                                                        return;
                                                    }
                                                    let peers = target_video.clone();
                                                    on_close.call(());
                                                    spawn(async move {
                                                        if let Err(err) = call_store::start_call(peers, CallType::Video).await {
                                                            t.error(
                                                                "Could not start call".to_string(),
                                                                ToastOptions::new().description(err).duration(Duration::from_secs(4)),
                                                            );
                                                        }
                                                    });
                                                },
                                                VideoIcon { class: "w-3.5 h-3.5".to_string() }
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

#[component]
pub(super) fn DmHistoryStatusModal(
    on_retry_sync: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let summary = dms::dm_history_summary();
    rsx! {
        Modal {
            open,
            title: Some("DM Relay History Status".to_string()),
            size: Some(ModalSize::Md),
            on_close: move |_| on_close.call(()),
            div { class: "p-4 space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Each DM relay pages backward independently so one slow or auth-walled relay never stalls your other relays."
                }
                if summary.relays.is_empty() {
                    p { class: "text-xs text-muted-foreground py-4 text-center",
                        "No relay sync records captured yet."
                    }
                } else {
                    div { class: "space-y-2 max-h-72 overflow-y-auto scrollbar-styled",
                        for r in summary.relays.iter() {
                            div {
                                key: "{r.relay_url}-{r.protocol.label()}",
                                class: "p-2.5 rounded-xl border border-border/70 bg-muted/30 space-y-1 text-xs",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "font-mono font-medium text-foreground truncate", "{r.relay_url}" }
                                    if r.stalled {
                                        span { class: "px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px] font-semibold shrink-0",
                                            "Unreachable"
                                        }
                                    } else if r.done {
                                        span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                            "All caught up"
                                        }
                                    } else {
                                        span { class: "px-2 py-0.5 rounded-full bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-semibold shrink-0",
                                            "More available"
                                        }
                                    }
                                }
                                div { class: "flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                                    span { "{r.protocol.label()} · {r.events_fetched} event(s)" }
                                    if let Some(ts) = r.reached_until {
                                        span {
                                            "Reached {format_chat_day_label(ts)}"
                                        }
                                    }
                                }
                                if let Some(ref err) = r.last_error {
                                    p { class: "text-[11px] text-destructive break-words", "{err}" }
                                }
                            }
                        }
                    }
                }
                div { class: "flex justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 rounded-full border border-border text-xs font-medium hover:bg-accent cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "{tr(\"common.close\")}"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 cursor-pointer",
                        onclick: move |_| on_retry_sync.call(()),
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Re-sync Relays"
                    }
                }
            }
        }
    }
}

/// Modern `NewDMComposer` powered by `use_profile_typeahead` with removable
/// recipient chips, raw `npub`/hex fallback, live kind-10050 inbox readiness,
/// and optional NIP-14 Group Subject.
#[component]
pub(super) fn NewDMComposer(
    #[props(default)] initial_text: Option<String>,
    #[props(default)] initial_files: Vec<PickedFile>,
    on_cancel: EventHandler<()>,
    on_send: EventHandler<String>,
) -> Element {
    let mut query = use_signal(String::new);
    let mut selected_peers = use_signal(Vec::<String>::new);
    let mut inbox_status = use_signal(HashMap::<String, Option<bool>>::new);
    let mut subject_input = use_signal(String::new);
    let mut message_input = use_signal(move || initial_text.unwrap_or_default());
    let mut staged_files = use_signal(move || initial_files);
    let mut expiration_secs = use_signal(|| Option::<u64>::None);
    let mut cw_enabled = use_signal(|| false);
    let mut cw_reason = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let enabled = use_signal(|| true);
    let participants = use_signal(Vec::<PublicKey>::new);
    let typeahead =
        use_profile_typeahead(query, enabled, participants, TypeaheadOptions::default());

    let mut add_recipient_hex = move |hex: String| {
        let lower = hex.to_ascii_lowercase();
        let already = selected_peers.peek().iter().any(|p| p == &lower);
        if already {
            return;
        }
        selected_peers.write().push(lower.clone());
        inbox_status.write().insert(lower.clone(), None);
        spawn(async move {
            let missing = dms::recipients_missing_dm_relays(&lower).await;
            let ready = !missing.iter().any(|m| m.eq_ignore_ascii_case(&lower));
            inbox_status.write().insert(lower, Some(ready));
        });
    };

    let mut try_add_raw_input = move || {
        let raw = query.peek().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let my_pk = auth_store::get_pubkey();
        if let Ok((_, peers)) = dms::canonical_conversation_key(&raw, my_pk.as_deref()) {
            for pk in peers {
                add_recipient_hex(pk);
            }
            query.set(String::new());
            error.set(None);
        } else {
            error.set(Some(
                "Pick a user from search results or paste a valid npub1… / 64-char hex pubkey."
                    .to_string(),
            ));
        }
    };

    let peers_now = selected_peers.read().clone();
    let is_multi_recipient = peers_now.len() > 1;
    let search_hits = typeahead.results();
    let show_hits = !query.read().trim().is_empty() && !search_hits.is_empty();

    let send_message = move |_| {
        let mut peers = selected_peers.peek().clone();
        let raw_q = query.peek().trim().to_string();
        if peers.is_empty() && !raw_q.is_empty() {
            let my_pk = auth_store::get_pubkey();
            match dms::canonical_conversation_key(&raw_q, my_pk.as_deref()) {
                Ok((_, parsed)) => peers = parsed,
                Err(e) => {
                    error.set(Some(e));
                    return;
                }
            }
        }
        let content = message_input.peek().clone();
        let files_to_send = staged_files.peek().clone();
        let subject = subject_input.peek().trim().to_string();
        let subject_opt = (!subject.is_empty()).then_some(subject);
        let active_ttl = *expiration_secs.peek();
        let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
        if peers.is_empty() || (content.trim().is_empty() && files_to_send.is_empty()) {
            error.set(Some(
                "Choose at least one recipient and enter a message or attachment.".to_string(),
            ));
            return;
        }
        let joined = peers.join(",");
        let my_pk = auth_store::get_pubkey();
        let (canonical_key, _) = match dms::canonical_conversation_key(&joined, my_pk.as_deref()) {
            Ok(parsed) => parsed,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        sending.set(true);
        error.set(None);
        spawn(async move {
            for file in files_to_send {
                match dms::send_dm_media_with_options(
                    canonical_key.clone(),
                    file.bytes,
                    file.name.clone(),
                    file.mime_type,
                    None,
                    subject_opt.clone(),
                    active_ttl,
                    active_cw.clone(),
                )
                .await
                {
                    Ok(_) => {
                        let mut rem = staged_files.write();
                        if !rem.is_empty() {
                            rem.remove(0);
                        }
                    }
                    Err(e) => {
                        error.set(Some(format!("Failed to send {}: {e}", file.name)));
                        sending.set(false);
                        return;
                    }
                }
            }
            if !content.trim().is_empty() {
                match dms::send_dm_full_with_cw(
                    canonical_key.clone(),
                    content,
                    None,
                    subject_opt,
                    active_ttl,
                    active_cw,
                )
                .await
                {
                    Ok(_) => on_send.call(canonical_key),
                    Err(e) => {
                        error.set(Some(e));
                        sending.set(false);
                    }
                }
            } else {
                on_send.call(canonical_key);
            }
        });
    };

    let missing_inbox_selected: Vec<String> = {
        let status_map = inbox_status.read();
        peers_now
            .iter()
            .filter(|pk| status_map.get(*pk).copied().flatten() == Some(false))
            .cloned()
            .collect()
    };
    let current_ttl = *expiration_secs.read();
    let is_cw_enabled = *cw_enabled.read();
    let has_staged_files = !staged_files.read().is_empty();
    let can_send = !*sending.read()
        && (!peers_now.is_empty() || !query.read().trim().is_empty())
        && (!message_input.read().trim().is_empty() || has_staged_files);

    rsx! {
        div { class: "flex-1 flex flex-col overflow-y-auto scrollbar-styled p-4 sm:p-6 max-w-2xl w-full mx-auto space-y-5",
            div { class: "flex items-center gap-2.5",
                button {
                    r#type: "button",
                    aria_label: "Back to conversations",
                    class: "sm:hidden p-1.5 -ml-1 rounded-full hover:bg-accent text-foreground transition shrink-0 cursor-pointer",
                    onclick: move |_| on_cancel.call(()),
                    ArrowLeftIcon { class: "w-5 h-5".to_string() }
                }
                div { class: "w-10 h-10 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                    PenSquareIcon { class: "w-5 h-5".to_string() }
                }
                div {
                    h2 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground",
                        "{tr(\"dms.new_message\")}"
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Search people by name, NIP-05, or paste npub/hex — add multiple recipients for a NIP-17 group DM."
                    }
                }
            }

            if let Some(err) = error.read().as_ref() {
                div { class: "p-3 rounded-xl border border-destructive/30 bg-destructive/10 text-destructive text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "{err}" }
                }
            }

            // Recipient chips + WoT-boosted typeahead
            div { class: "space-y-2 relative",
                label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    "To"
                }

                if !peers_now.is_empty() {
                    div { class: "flex flex-wrap gap-1.5",
                        for pk in peers_now.iter() {
                            {
                                let pk_rm = pk.clone();
                                let prof = profiles::get_cached_profile_tracked(pk);
                                let label = prof
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| format_npub_short(pk));
                                let readiness = inbox_status.read().get(pk).copied().flatten();
                                rsx! {
                                    span {
                                        key: "chip-{pk}",
                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-1 rounded-full border border-border bg-card text-xs font-medium text-foreground",
                                        span {
                                            class: match readiness {
                                                Some(true) => "w-2 h-2 rounded-full bg-emerald-500 shrink-0",
                                                Some(false) => "w-2 h-2 rounded-full bg-amber-500 shrink-0",
                                                None => "w-2 h-2 rounded-full bg-muted-foreground/40 animate-pulse shrink-0",
                                            },
                                            title: match readiness {
                                                Some(true) => "NIP-17 inbox relays (kind 10050) configured",
                                                Some(false) => "No kind-10050 inbox relays found",
                                                None => "Checking NIP-17 inbox relays…",
                                            },
                                        }
                                        span { class: "max-w-[160px] truncate", "{label}" }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove recipient",
                                            class: "p-0.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| {
                                                selected_peers.write().retain(|p| p != &pk_rm);
                                            },
                                            XIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "relative flex items-center gap-2",
                    div { class: "relative flex-1",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "text",
                            class: "w-full pl-9 pr-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            placeholder: "Search name, user@domain, or paste npub1…",
                            value: "{query}",
                            oninput: move |evt| query.set(evt.value()),
                            onkeydown: move |evt| {
                                if evt.key() == Key::Enter {
                                    evt.prevent_default();
                                    try_add_raw_input();
                                }
                            },
                        }
                    }
                    if !query.read().trim().is_empty() {
                        button {
                            r#type: "button",
                            class: "px-3 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| try_add_raw_input(),
                            "Add"
                        }
                    }
                }

                if show_hits {
                    div { class: "rounded-2xl border border-border bg-card shadow-lg divide-y divide-border/50 max-h-60 overflow-y-auto scrollbar-styled",
                        for hit in search_hits.iter() {
                            {
                                let hit_hex = hit.pubkey.to_hex();
                                let hit_name = hit.get_display_name();
                                let hit_pic = hit.picture.clone();
                                let hit_nip05 = hit.nip05.clone();
                                rsx! {
                                    button {
                                        key: "ta-{hit_hex}",
                                        r#type: "button",
                                        class: "w-full px-3 py-2.5 flex items-center gap-2.5 text-left hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            add_recipient_hex(hit_hex.clone());
                                            query.set(String::new());
                                            error.set(None);
                                        },
                                        UserAvatar {
                                            picture: hit_pic,
                                            name: hit_name.clone(),
                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                            author_pubkey: Some(hit.pubkey.to_hex()),
                                        }
                                        div { class: "flex-1 min-w-0",
                                            div { class: "flex items-center gap-1.5",
                                                span { class: "text-xs font-semibold text-foreground truncate", "{hit_name}" }
                                                WotAuthorCue { author_pubkey: hit.pubkey.to_hex() }
                                            }
                                            if let Some(ref n05) = hit_nip05 {
                                                p { class: "text-[11px] text-muted-foreground truncate", "{n05}" }
                                            } else {
                                                p { class: "text-[11px] font-mono text-muted-foreground truncate", "{format_npub_short(&hit.pubkey.to_hex())}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !missing_inbox_selected.is_empty() {
                div { class: "p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-xs flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    p {
                        if missing_inbox_selected.len() == 1 {
                            "Selected recipient has not published NIP-17 inbox relays (kind 10050) and may not receive this encrypted DM."
                        } else {
                            "{missing_inbox_selected.len()} selected recipients have not published NIP-17 inbox relays (kind 10050) and may not receive this encrypted DM."
                        }
                    }
                }
            }

            if is_multi_recipient {
                div { class: "space-y-1.5",
                    label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Group Subject (optional)"
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        placeholder: "e.g. Project Discussion",
                        value: "{subject_input}",
                        oninput: move |evt| subject_input.set(evt.value()),
                    }
                }
            }

            if has_staged_files {
                div { class: "p-3 rounded-2xl border border-primary/25 bg-primary/8 space-y-2",
                    div { class: "flex items-center justify-between gap-2 text-xs",
                        span { class: "font-semibold text-foreground inline-flex items-center gap-1.5",
                            LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Encrypted Attachments ({staged_files.read().len()})"
                        }
                        button {
                            r#type: "button",
                            disabled: *sending.read(),
                            class: "text-xs text-muted-foreground hover:text-destructive cursor-pointer disabled:opacity-50",
                            onclick: move |_| staged_files.write().clear(),
                            "Clear"
                        }
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for (idx, f) in staged_files.read().iter().enumerate() {
                            {
                                let size_lbl = crate::utils::format::format_bytes(f.bytes.len());
                                rsx! {
                                    span {
                                        key: "newdm-st-{idx}-{f.name}",
                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-1 rounded-full border border-border bg-card text-xs text-foreground",
                                        FileIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                        span { class: "max-w-[180px] truncate font-medium", "{f.name}" }
                                        span { class: "text-[10px] text-muted-foreground", "{size_lbl}" }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove staged attachment",
                                            disabled: *sending.read(),
                                            class: "p-0.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let mut list = staged_files.write();
                                                if idx < list.len() {
                                                    list.remove(idx);
                                                }
                                            },
                                            XIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Disappearing message TTL (NIP-40) & Content Warning (NIP-36) options
            div { class: "space-y-2.5",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        span { class: "inline-flex items-center gap-1 text-xs font-semibold text-muted-foreground mr-1",
                            ClockIcon { class: "w-3.5 h-3.5".to_string() }
                            "Disappearing:"
                        }
                        for (opt, label) in [
                            (None, "Off"),
                            (Some(3600u64), "1h"),
                            (Some(86400u64), "24h"),
                            (Some(604800u64), "7d"),
                        ] {
                            button {
                                key: "newdm-ttl-{label}",
                                r#type: "button",
                                class: if current_ttl == opt {
                                    "px-2.5 py-1 rounded-full bg-blue-500/15 border border-blue-500/40 text-blue-600 dark:text-blue-400 text-[11px] font-semibold transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground text-[11px] font-medium transition cursor-pointer"
                                },
                                onclick: move |_| expiration_secs.set(opt),
                                "{label}"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: if is_cw_enabled {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-amber-500/50 bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[11px] font-semibold transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground text-[11px] font-medium transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !*cw_enabled.peek();
                            cw_enabled.set(next);
                            if !next {
                                cw_reason.set(String::new());
                            }
                        },
                        AlertTriangleIcon { class: "w-3.5 h-3.5".to_string() }
                        "Content Warning"
                    }
                }
                if is_cw_enabled {
                    div { class: "px-3 py-1.5 rounded-xl bg-amber-500/10 border border-amber-500/25 flex items-center gap-2",
                        AlertTriangleIcon { class: "w-3.5 h-3.5 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                        input {
                            r#type: "text",
                            class: "flex-1 bg-transparent text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden",
                            placeholder: "Content warning reason (optional)…",
                            value: "{cw_reason}",
                            oninput: move |e| cw_reason.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            aria_label: "Remove content warning",
                            class: "p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| {
                                cw_enabled.set(false);
                                cw_reason.set(String::new());
                            },
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            div { class: "space-y-1.5",
                label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    if has_staged_files { "Message (optional)" } else { "Message" }
                }
                textarea {
                    class: "w-full px-3.5 py-2.5 text-sm rounded-2xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-none scrollbar-minimal",
                    rows: "5",
                    placeholder: "{tr(\"dms.type_message\")}",
                    value: "{message_input}",
                    oninput: move |evt| message_input.set(evt.value()),
                }
            }

            div { class: "flex items-center justify-end gap-2 pt-1",
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-full border border-border hover:bg-accent text-xs sm:text-sm font-medium transition cursor-pointer",
                    onclick: move |_| on_cancel.call(()),
                    "{tr(\"common.cancel\")}"
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-5 py-2 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white text-xs sm:text-sm font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed",
                    disabled: !can_send,
                    onclick: send_message,
                    if *sending.read() {
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        span { "Sending…" }
                    } else {
                        SendIcon { class: "w-4 h-4".to_string() }
                        span { "{tr(\"dms.send\")}" }
                    }
                }
            }
        }
    }
}
