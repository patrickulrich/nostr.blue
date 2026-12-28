use crate::components::chat::format_chat_day_label;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckIcon, FileIcon, LockIcon, PenSquareIcon, RefreshIcon,
    SearchIcon, SendIcon, SpinnerIcon, XIcon,
};
use crate::components::modal::ModalSize;
use crate::components::{Modal, UserAvatar, WotAuthorCue};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::PickedFile;
use crate::stores::{auth_store, dms, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr::prelude::PublicKey;
use std::collections::HashMap;

#[component]
pub(super) fn DmDeliveryModal(
    record: dms::DmDeliveryRecord,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            title: Some("Encrypted Delivery Details".to_string()),
            size: Some(ModalSize::Md),
            on_close: move |_| on_close.call(()),
            div { class: "p-4 space-y-3",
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
                if !record.accepted_relays.is_empty() {
                    div { class: "space-y-1",
                        p { class: "text-xs font-semibold text-foreground", "Confirmed Relays (OK)" }
                        ul { class: "text-xs text-emerald-600 dark:text-emerald-400 space-y-1 max-h-32 overflow-y-auto scrollbar-styled",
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
                        ul { class: "text-xs text-muted-foreground space-y-1 max-h-40 overflow-y-auto scrollbar-styled font-mono",
                            for r in record.relays.iter() {
                                li { key: "{r}", class: "truncate", "{r}" }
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
                        "Close"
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
            let missing = dms::check_recipients_missing_inbox_relays(&lower).await;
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
                match dms::send_dm_media(
                    canonical_key.clone(),
                    file.bytes,
                    file.name.clone(),
                    file.mime_type,
                    None,
                    subject_opt.clone(),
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
                match dms::send_dm_with_options(canonical_key.clone(), content, None, subject_opt)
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
                        "New Direct Message"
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

            div { class: "space-y-1.5",
                label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    if has_staged_files { "Message (optional)" } else { "Message" }
                }
                textarea {
                    class: "w-full px-3.5 py-2.5 text-sm rounded-2xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-none scrollbar-minimal",
                    rows: "5",
                    placeholder: "Write an encrypted message…",
                    value: "{message_input}",
                    oninput: move |evt| message_input.set(evt.value()),
                }
            }

            div { class: "flex items-center justify-end gap-2 pt-1",
                button {
                    r#type: "button",
                    class: "px-4 py-2 rounded-full border border-border hover:bg-accent text-xs sm:text-sm font-medium transition cursor-pointer",
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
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
                        span { "Send Encrypted" }
                    }
                }
            }
        }
    }
}
