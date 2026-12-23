//! Marmot / MLS (RFC 9420) encrypted group chat UI components.

use crate::components::calendar::CalendarEventEmbedCard;
use crate::components::chat_message_text::{
    aggregate_reaction_counts, ChatMessageText, QUICK_REACTIONS,
};
use crate::components::modal::ModalSize;
use crate::components::{CardErrorBoundary, Modal};
use crate::hooks::{compute_chat_tail_window, use_file_picker, FilePicked, FileSpec};
use crate::stores::calendar_store::{self, CalendarEvent, CalendarRsvp};
use crate::stores::social::marmot_store;
use crate::stores::{auth_store, profiles};
use crate::utils::{calendar_time, time, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_marmot::marmot::{
    DecryptedMarmotMessage, GroupLifecycle, MarmotGroupSummary, KIND_INNER_CHAT_RUMOR,
    KIND_INNER_DELETE, KIND_INNER_EDIT, KIND_INNER_REACTION,
};
use nostrblue_marmot::marmot_media::{parse_imeta_tags, MarmotMediaAttachment};
use nostrblue_protocol::nip52::{fold_mls_calendar_events, MlsRawAppEvent};
use std::collections::{HashMap, HashSet};

const MARMOT_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};

#[derive(Clone, Debug, PartialEq)]
struct RenderedMlsMessage {
    original: DecryptedMarmotMessage,
    effective_content: String,
    is_edited: bool,
    is_deleted: bool,
    reply_to_id: Option<String>,
    reactions: Vec<(String, String)>,
    calendar_event: Option<(CalendarEvent, Vec<CalendarRsvp>)>,
}

fn first_e_tag(tags: &[Vec<String>]) -> Option<String> {
    tags.iter()
        .find(|t| t.first().map(String::as_str) == Some("e"))
        .and_then(|t| t.get(1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Project raw decrypted MLS inner events (`kind 9` chat, `kind 7` reactions,
/// `kind 1009` edits, `kind 5` deletes) into an ordered chat timeline.
///
/// Enforces sender authorship on both edits and deletes so no other member can
/// spoof an edit or delete of someone else's message.
#[cfg(test)]
fn build_mls_timeline(messages: &[DecryptedMarmotMessage]) -> Vec<RenderedMlsMessage> {
    build_mls_timeline_for_group(messages, None)
}

fn build_mls_timeline_for_group(
    messages: &[DecryptedMarmotMessage],
    group_name: Option<&str>,
) -> Vec<RenderedMlsMessage> {
    let mut reactions_by_target: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut edits_by_target: HashMap<String, Vec<&DecryptedMarmotMessage>> = HashMap::new();
    let mut deletes_by_target: HashMap<String, HashSet<String>> = HashMap::new();

    for msg in messages {
        match msg.kind {
            KIND_INNER_REACTION => {
                if let Some(target_id) = first_e_tag(&msg.tags) {
                    reactions_by_target
                        .entry(target_id)
                        .or_default()
                        .push((msg.sender_pubkey_hex.clone(), msg.content.clone()));
                }
            }
            KIND_INNER_EDIT => {
                if let Some(target_id) = first_e_tag(&msg.tags) {
                    edits_by_target.entry(target_id).or_default().push(msg);
                }
            }
            KIND_INNER_DELETE => {
                for tag in &msg.tags {
                    if tag.first().map(String::as_str) == Some("e")
                        && let Some(target_id) = tag.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
                        {
                            deletes_by_target
                                .entry(target_id.to_string())
                                .or_default()
                                .insert(msg.sender_pubkey_hex.to_ascii_lowercase());
                        }
                }
            }
            _ => {}
        }
    }

    let mut timeline = Vec::new();
    for msg in messages {
        if msg.kind != KIND_INNER_CHAT_RUMOR {
            continue;
        }
        let sender_lc = msg.sender_pubkey_hex.to_ascii_lowercase();
        let is_deleted = deletes_by_target
            .get(&msg.event_id)
            .is_some_and(|senders| senders.contains(&sender_lc));

        let mut effective_content = msg.content.clone();
        let mut is_edited = false;
        if !is_deleted
            && let Some(edits) = edits_by_target.get(&msg.event_id)
                && let Some(latest_edit) = edits
                    .iter()
                    .filter(|e| e.sender_pubkey_hex.eq_ignore_ascii_case(&msg.sender_pubkey_hex))
                    .max_by_key(|e| (e.created_at, &e.event_id))
                {
                    effective_content = latest_edit.content.clone();
                    is_edited = true;
                }

        let reply_to_id = first_e_tag(&msg.tags);
        let reactions = reactions_by_target
            .remove(&msg.event_id)
            .unwrap_or_default();

        timeline.push(RenderedMlsMessage {
            original: msg.clone(),
            effective_content,
            is_edited,
            is_deleted,
            reply_to_id,
            reactions,
            calendar_event: None,
        });
    }

    // Fold NIP-52 calendar events (31922/31923), RSVPs (31925), and author
    // cancellations (kind 5) inside this MLS group so the latest revision
    // renders inline as an interactive event card without spamming RSVP bubbles.
    if let Some(first_msg) = messages.first() {
        let mls_gid = first_msg.mls_group_id_hex.as_str();
        let raw_app: Vec<MlsRawAppEvent> = messages
            .iter()
            .map(|m| MlsRawAppEvent {
                event_id: m.event_id.clone(),
                sender_pubkey_hex: m.sender_pubkey_hex.clone(),
                kind: m.kind,
                tags: m.tags.clone(),
                content: m.content.clone(),
                created_at: m.created_at,
            })
            .collect();
        let folded = fold_mls_calendar_events(mls_gid, group_name.unwrap_or(""), &raw_app);
        for item in folded {
            let synth = DecryptedMarmotMessage {
                event_id: format!("mls-cal-{}-{}", item.event.d_tag, item.event.event_id),
                outer_event_id: item.event.event_id.clone(),
                mls_group_id_hex: mls_gid.to_string(),
                nostr_group_id_hex: first_msg.nostr_group_id_hex.clone(),
                sender_pubkey_hex: item.event.pubkey.clone(),
                kind: item.event.kind,
                tags: Vec::new(),
                content: item.event.title.clone(),
                created_at: item.event.created_at,
                epoch: first_msg.epoch,
            };
            timeline.push(RenderedMlsMessage {
                original: synth,
                effective_content: item.event.title.clone(),
                is_edited: false,
                is_deleted: false,
                reply_to_id: None,
                reactions: Vec::new(),
                calendar_event: Some((item.event, item.rsvps)),
            });
        }
    }

    timeline.sort_by_key(|m| (m.original.created_at, m.original.event_id.clone()));
    timeline
}

/// Sidebar panel showing KeyPackage status, pending Welcome invites, new MLS
/// group creator, and active Marmot MLS groups.
#[component]
pub fn MarmotGroupsSidebar(
    selected_group_id: Signal<Option<String>>,
) -> Element {
    let mut show_create = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let mut new_desc = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut status_msg = use_signal(|| None::<String>);

    use_effect(move || {
        if auth_store::AUTH_STATE.read().is_authenticated {
            spawn(async move {
                let _ = marmot_store::ensure_initialized_async().await;
            });
        }
    });

    let groups = marmot_store::MARMOT_GROUPS.read().clone();
    let welcomes = marmot_store::MARMOT_PENDING_WELCOMES.read().clone();
    let kp_ref = marmot_store::MARMOT_KEY_PACKAGE_REF.read().clone();

    rsx! {
        div { class: "p-3 space-y-3 border-b border-border bg-muted/20",
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground",
                    "MLS Encrypted Groups"
                }
                div { class: "flex items-center gap-1.5",
                    button {
                        r#type: "button",
                        class: "px-2 py-1 text-[11px] rounded-md border border-border hover:bg-accent transition disabled:opacity-50",
                        disabled: *busy.read(),
                        onclick: move |_| {
                            spawn(async move {
                                busy.set(true);
                                status_msg.set(None);
                                match marmot_store::sync_welcomes_and_messages().await {
                                    Ok(n) => status_msg.set(Some(format!("Synced ({n} new)"))),
                                    Err(e) => status_msg.set(Some(e)),
                                }
                                busy.set(false);
                            });
                        },
                        "Sync"
                    }
                    button {
                        r#type: "button",
                        class: "px-2 py-1 text-[11px] rounded-md bg-primary text-primary-foreground font-medium hover:opacity-90 transition",
                        onclick: move |_| {
                            let next = !*show_create.read();
                            show_create.set(next);
                        },
                        "+ Group"
                    }
                }
            }

            div { class: "flex items-center justify-between gap-2 text-[11px] bg-background border border-border rounded-md px-2.5 py-1.5",
                div { class: "flex items-center gap-1.5 min-w-0",
                    span {
                        class: if kp_ref.is_some() {
                            "w-2 h-2 rounded-full bg-emerald-500 shrink-0"
                        } else {
                            "w-2 h-2 rounded-full bg-amber-500 shrink-0"
                        },
                        title: if kp_ref.is_some() {
                            "Active kind-30443 KeyPackage published"
                        } else {
                            "No KeyPackage published yet"
                        },
                    }
                    span { class: "text-muted-foreground truncate",
                        if let Some(ref kp) = kp_ref {
                            "KeyPackage active ({&kp[..kp.len().min(8)]}…)"
                        } else {
                            "Publish KeyPackage to receive MLS invites"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "shrink-0 text-primary font-medium hover:underline disabled:opacity-50",
                    disabled: *busy.read(),
                    onclick: move |_| {
                        spawn(async move {
                            busy.set(true);
                            status_msg.set(None);
                            match marmot_store::publish_key_package().await {
                                Ok(_) => status_msg.set(Some("KeyPackage published (kind 30443)".to_string())),
                                Err(e) => status_msg.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    },
                    if kp_ref.is_some() { "Rotate KP" } else { "Publish KP" }
                }
            }

            if *show_create.read() {
                div { class: "space-y-2 p-2.5 rounded-md border border-border bg-background",
                    input {
                        r#type: "text",
                        placeholder: "Group name",
                        class: "w-full px-2.5 py-1.5 text-xs rounded border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                        value: "{new_name}",
                        oninput: move |e| new_name.set(e.value()),
                    }
                    input {
                        r#type: "text",
                        placeholder: "Description (optional)",
                        class: "w-full px-2.5 py-1.5 text-xs rounded border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                        value: "{new_desc}",
                        oninput: move |e| new_desc.set(e.value()),
                    }
                    div { class: "flex justify-end gap-2",
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs text-muted-foreground hover:text-foreground",
                            onclick: move |_| show_create.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs rounded bg-primary text-primary-foreground font-medium disabled:opacity-50",
                            disabled: *busy.read() || new_name.read().trim().is_empty(),
                            onclick: move |_| {
                                let name = new_name.read().clone();
                                let desc = new_desc.read().clone();
                                spawn(async move {
                                    busy.set(true);
                                    status_msg.set(None);
                                    match marmot_store::create_group(name, desc).await {
                                        Ok(created) => {
                                            selected_group_id.set(Some(created.mls_group_id_hex));
                                            new_name.set(String::new());
                                            new_desc.set(String::new());
                                            show_create.set(false);
                                            status_msg.set(Some("MLS group created".to_string()));
                                        }
                                        Err(e) => status_msg.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            "Create"
                        }
                    }
                }
            }

            if let Some(msg) = status_msg.read().as_ref() {
                p { class: "text-[11px] text-muted-foreground", "{msg}" }
            }
        }

        if !welcomes.is_empty() {
            div { class: "p-3 border-b border-border bg-primary/5 space-y-2",
                p { class: "text-[11px] font-semibold text-primary",
                    "Pending MLS Invites ({welcomes.len()})"
                }
                for w in welcomes {
                    {
                        let wid = w.wrap_event_id.clone();
                        let sender_short = truncate_pubkey(&w.sender_pubkey_hex);
                        rsx! {
                            div {
                                key: "{wid}",
                                class: "flex items-center justify-between gap-2 text-xs bg-background border border-border rounded-md px-2.5 py-2",
                                div { class: "min-w-0",
                                    p { class: "font-medium truncate", "Invite from {sender_short}" }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "{time::format_relative_time(nostr::types::Timestamp::from(w.created_at))}"
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 text-[11px] rounded border border-border text-muted-foreground hover:text-foreground transition",
                                        disabled: *busy.read(),
                                        onclick: {
                                            let id = wid.clone();
                                            move |_| marmot_store::dismiss_welcome(&id)
                                        },
                                        "Dismiss"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 text-[11px] rounded bg-primary text-primary-foreground font-medium disabled:opacity-50",
                                        disabled: *busy.read(),
                                        onclick: move |_| {
                                            let id = wid.clone();
                                            spawn(async move {
                                                busy.set(true);
                                                match marmot_store::accept_welcome(&id).await {
                                                    Ok(joined) => {
                                                        selected_group_id.set(Some(joined.mls_group_id_hex));
                                                        status_msg.set(Some(format!("Joined {}", joined.name)));
                                                    }
                                                    Err(e) => status_msg.set(Some(e)),
                                                }
                                                busy.set(false);
                                            });
                                        },
                                        "Accept"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if groups.is_empty() {
            div { class: "text-center py-10 px-4 text-muted-foreground",
                p { class: "text-sm font-medium text-foreground mb-1", "No MLS groups yet" }
                p { class: "text-xs",
                    "Publish your KeyPackage so peers can invite you, or create a forward-secret MLS group."
                }
            }
        } else {
            div { class: "divide-y divide-border",
                for group in groups {
                    {
                        let gid = group.mls_group_id_hex.clone();
                        let is_selected = selected_group_id.read().as_ref() == Some(&gid);
                        let unread = crate::stores::dms::mls_group_unread_count(&gid);
                        let disbanded = group.lifecycle == GroupLifecycle::Disbanded;
                        let row_class = if is_selected {
                            "p-3.5 cursor-pointer bg-accent transition"
                        } else {
                            "p-3.5 cursor-pointer hover:bg-accent/50 transition"
                        };
                        rsx! {
                            div {
                                key: "{gid}",
                                class: "{row_class}",
                                onclick: move |_| {
                                    crate::stores::dms::mark_mls_group_read(&gid);
                                    selected_group_id.set(Some(gid.clone()));
                                },
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "font-semibold text-sm truncate", "{group.name}" }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        if unread > 0 {
                                            span { class: "min-w-[20px] h-5 px-1.5 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
                                                "{unread}"
                                            }
                                        }
                                        if disbanded {
                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-red-500/15 text-red-600 dark:text-red-400 font-medium",
                                                "Disbanded"
                                            }
                                        } else {
                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                                "Epoch {group.epoch}"
                                            }
                                        }
                                    }
                                }
                                if !group.description.is_empty() {
                                    p { class: "text-xs text-muted-foreground truncate mt-0.5", "{group.description}" }
                                }
                                p { class: "text-[11px] text-muted-foreground mt-1",
                                    "{group.members.len()} member(s) · MLS E2EE"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Active Marmot MLS group chat pane with member invitation, PCS key rotation,
/// encrypted media (`encrypted-media-v2`), replies/reactions/edits/deletes,
/// auto-scroll, and a full Group Info / Admin management drawer.
#[component]
pub fn MarmotGroupChatView(
    mls_group_id_hex: String,
    #[props(default = None)] on_back: Option<EventHandler<()>>,
) -> Element {
    let mut show_invite = use_signal(|| false);
    let mut show_group_info = use_signal(|| false);
    let mut rotating = use_signal(|| false);
    let mut feedback = use_signal(|| None::<String>);
    let mut reply_to = use_signal(|| Option::<(String, String)>::None);
    let mut editing_msg = use_signal(|| Option::<(String, String)>::None);
    let mut open_react_picker_for = use_signal(|| Option::<String>::None);
    let mut visible_msg_limit = use_signal(|| 80usize);
    let container_id = use_signal(|| format!("mls-messages-{}", uuid::Uuid::new_v4()));

    let gid_for_read = mls_group_id_hex.clone();
    use_effect(use_reactive(&gid_for_read, move |gid| {
        visible_msg_limit.set(80);
        reply_to.set(None);
        editing_msg.set(None);
        open_react_picker_for.set(None);
        crate::stores::dms::mark_mls_group_read(&gid);
    }));

    let group = marmot_store::MARMOT_GROUPS
        .read()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .cloned();

    let gid_for_timeline = mls_group_id_hex.clone();
    let gname_for_timeline = group.as_ref().map(|g| g.name.clone());
    let timeline_memo = use_memo(use_reactive(
        (&gid_for_timeline, &gname_for_timeline),
        move |(gid, gname)| {
            let raw_messages = marmot_store::get_group_messages_tracked(&gid);
            let timeline = build_mls_timeline_for_group(&raw_messages, gname.as_deref());
            let content_lookup: HashMap<String, String> = timeline
                .iter()
                .map(|m| (m.original.event_id.clone(), m.effective_content.clone()))
                .collect();
            (timeline, content_lookup)
        },
    ));
    let msg_count = timeline_memo.read().0.len();
    let cid_for_scroll = container_id.read().clone();
    use_effect(use_reactive(&msg_count, move |count| {
        if count == 0 {
            return;
        }
        let cid = cid_for_scroll.clone();
        spawn(async move {
            crate::platform::timer::sleep_ms(40).await;
            let script = format!(
                "(() => {{ const el = document.getElementById({}); if (el) {{ el.scrollTop = el.scrollHeight; }} return true; }})()",
                serde_json::to_string(&cid).unwrap_or_else(|_| "\"\"".to_string())
            );
            let _ = document::eval(&script).await;
        });
    }));

    let our_pk = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let Some(group) = group else {
        return rsx! {
            div { class: "flex-1 flex items-center justify-center text-muted-foreground text-sm",
                "Select an MLS group to start chatting"
            }
        };
    };

    let gid_for_invite = mls_group_id_hex.clone();
    let gid_for_rotate = mls_group_id_hex.clone();
    let gid_for_composer = mls_group_id_hex.clone();
    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded;
    let is_admin = group
        .admin_pubkeys
        .iter()
        .any(|a| a.eq_ignore_ascii_case(&our_pk));

    let timeline_guard = timeline_memo.read();
    let (ref timeline, ref content_lookup) = *timeline_guard;
    let (visible_range, hidden_earlier) =
        compute_chat_tail_window(timeline.len(), *visible_msg_limit.read());

    rsx! {
        div { class: "flex-1 flex flex-col overflow-hidden relative",
            div { class: "px-4 py-3 border-b border-border bg-background flex items-center justify-between gap-3",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(back) = on_back {
                        button {
                            r#type: "button",
                            aria_label: "Back to conversations",
                            class: "sm:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition shrink-0",
                            onclick: move |_| back.call(()),
                            "←"
                        }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-2",
                            h2 { class: "font-semibold text-base truncate", "{group.name}" }
                            span { class: "text-[11px] px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium shrink-0",
                                "MLS · Epoch {group.epoch}"
                            }
                        }
                        p { class: "text-xs text-muted-foreground truncate",
                            "{group.members.len()} member(s)"
                            if !group.description.is_empty() {
                                " · {group.description}"
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    if !is_disbanded && is_admin {
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition",
                            onclick: move |_| {
                                let next = !*show_invite.read();
                                show_invite.set(next);
                            },
                            "+ Invite"
                        }
                    }
                    if !is_disbanded {
                        button {
                            r#type: "button",
                            class: "hidden sm:inline-flex px-2.5 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition disabled:opacity-50",
                            disabled: *rotating.read(),
                            title: "Advance MLS epoch for post-compromise security",
                            onclick: move |_| {
                                let gid = gid_for_rotate.clone();
                                spawn(async move {
                                    rotating.set(true);
                                    feedback.set(None);
                                    match marmot_store::rotate_group_keys(&gid).await {
                                        Ok(ep) => feedback.set(Some(format!("Rotated group keys to epoch {ep}"))),
                                        Err(e) => feedback.set(Some(e)),
                                    }
                                    rotating.set(false);
                                });
                            },
                            "Rotate Keys"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition font-medium",
                        onclick: move |_| show_group_info.set(true),
                        "Group Info"
                    }
                }
            }

            if is_disbanded {
                div { class: "px-4 py-2 bg-red-500/10 border-b border-red-500/25 text-red-600 dark:text-red-400 text-xs font-medium",
                    "This MLS group has been permanently disbanded by an admin. Messaging and invitations are disabled."
                }
            }

            if *show_invite.read() && !is_disbanded {
                MarmotInviteBar {
                    mls_group_id_hex: gid_for_invite.clone(),
                    feedback,
                    on_invited: move |_| show_invite.set(false),
                }
            }

            if let Some(msg) = feedback.read().as_ref() {
                div { class: "px-4 py-1.5 text-xs bg-muted/40 border-b border-border text-muted-foreground flex items-center justify-between gap-2",
                    span { "{msg}" }
                    button {
                        r#type: "button",
                        class: "text-muted-foreground hover:text-foreground px-1",
                        onclick: move |_| feedback.set(None),
                        "×"
                    }
                }
            }

            div {
                id: "{container_id.read()}",
                class: "flex-1 overflow-y-auto p-4 space-y-3",
                if timeline.is_empty() {
                    div { class: "text-center py-12 text-muted-foreground text-sm",
                        "No messages yet. Messages here are forward-secret MLS encrypted inside ephemeral kind-445 events."
                    }
                } else {
                    if hidden_earlier > 0 {
                        div { class: "py-2 flex justify-center",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs font-medium rounded-full border border-border bg-card hover:bg-accent transition text-muted-foreground hover:text-foreground",
                                onclick: move |_| visible_msg_limit.with_mut(|n| *n = n.saturating_add(80)),
                                "Show {hidden_earlier} earlier messages"
                            }
                        }
                    }
                    for item in timeline[visible_range].iter() {
                        {
                            let msg = &item.original;
                            let msg_id = msg.event_id.clone();
                            let is_mine = msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
                            let sender_label = profiles::get_cached_profile_tracked(&msg.sender_pubkey_hex)
                                .and_then(|p| p.display_name.or(p.name))
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| truncate_pubkey(&msg.sender_pubkey_hex));
                            let align = if is_mine { "items-end" } else { "items-start" };
                            let bubble = if is_mine {
                                "bg-primary text-primary-foreground"
                            } else {
                                "bg-muted text-foreground"
                            };
                            let attachments = if item.is_deleted {
                                Vec::new()
                            } else {
                                parse_imeta_tags(&msg.tags)
                            };
                            let reply_preview = item.reply_to_id.as_ref().map(|rid| {
                                if let Some(orig) = content_lookup.get(rid) {
                                    let snip: String = orig.chars().take(60).collect();
                                    if orig.chars().count() > 60 {
                                        format!("{snip}…")
                                    } else {
                                        snip
                                    }
                                } else {
                                    format!("#{}", crate::utils::format::safe_slice(rid, 8))
                                }
                            });
                            let agg_reactions =
                                aggregate_reaction_counts(&item.reactions, &our_pk);
                            let is_editing_this = editing_msg
                                .read()
                                .as_ref()
                                .is_some_and(|(id, _)| id == &msg_id);
                            let react_picker_open =
                                open_react_picker_for.read().as_deref() == Some(msg_id.as_str());
                            let gid_for_att = mls_group_id_hex.clone();
                            let gid_for_react = mls_group_id_hex.clone();
                            let gid_for_edit = mls_group_id_hex.clone();
                            let gid_for_delete = mls_group_id_hex.clone();
                            let gid_for_cal_cancel = mls_group_id_hex.clone();
                            let reply_source = item.effective_content.clone();
                            let edit_source = item.effective_content.clone();
                            if let Some((ref cal_ev, ref cal_rsvps)) = item.calendar_event {
                                let cal_coord = cal_ev.coordinate.clone();
                                let cal_ev_id = cal_ev.event_id.clone();
                                let cal_gid = gid_for_cal_cancel.clone();
                                rsx! {
                                    div {
                                        key: "{msg_id}",
                                        class: "nb-virtual-item flex flex-col gap-1 {align}",
                                        div { class: "w-full max-w-md",
                                            CardErrorBoundary {
                                                CalendarEventEmbedCard {
                                                    event: cal_ev.clone(),
                                                    compact: false,
                                                    show_rsvp_row: !is_disbanded,
                                                    show_save: false,
                                                    mls_rsvps: Some(cal_rsvps.clone()),
                                                    on_mls_cancel: Some(EventHandler::new(move |_| {
                                                        let gid = cal_gid.clone();
                                                        let coord = cal_coord.clone();
                                                        let ev_id = cal_ev_id.clone();
                                                        spawn(async move {
                                                            if let Err(err) = calendar_store::cancel_marmot_calendar_event(
                                                                &gid, &ev_id, &coord,
                                                            )
                                                            .await
                                                            {
                                                                feedback.set(Some(format!("Cancel event failed: {err}")));
                                                            }
                                                        });
                                                    })),
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                            rsx! {
                                div {
                                    key: "{msg_id}",
                                    class: "nb-virtual-item flex flex-col gap-1 {align}",
                                    CardErrorBoundary {
                                    div { class: "max-w-[78%] rounded-2xl px-3.5 py-2 {bubble}",
                                        if !is_mine {
                                            p { class: "text-[11px] font-semibold opacity-80 mb-0.5",
                                                "{sender_label}"
                                            }
                                        }
                                        if let Some(ref rp) = reply_preview {
                                            p { class: "text-[11px] opacity-80 mb-1 border-l-2 border-current/40 pl-2 truncate",
                                                "↩ {rp}"
                                            }
                                        }
                                        if item.is_deleted {
                                            p { class: "text-xs italic opacity-75", "Message deleted" }
                                        } else if is_editing_this {
                                            div { class: "flex flex-col gap-1.5 min-w-[200px]",
                                                input {
                                                    r#type: "text",
                                                    class: "px-2 py-1 text-xs rounded bg-background text-foreground border border-border",
                                                    value: "{editing_msg.read().as_ref().map(|(_, v)| v.as_str()).unwrap_or(\"\")}",
                                                    oninput: {
                                                        let id = msg_id.clone();
                                                        move |e| {
                                                            editing_msg.set(Some((id.clone(), e.value())));
                                                        }
                                                    },
                                                }
                                                div { class: "flex justify-end gap-1.5",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-0.5 text-[11px] rounded bg-black/20 hover:bg-black/30",
                                                        onclick: move |_| editing_msg.set(None),
                                                        "Cancel"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-0.5 text-[11px] rounded bg-background text-foreground font-medium",
                                                        onclick: {
                                                            let gid = gid_for_edit.clone();
                                                            let id = msg_id.clone();
                                                            move |_| {
                                                                let new_text = editing_msg
                                                                    .peek()
                                                                    .as_ref()
                                                                    .map(|(_, v)| v.trim().to_string())
                                                                    .unwrap_or_default();
                                                                if new_text.is_empty() {
                                                                    return;
                                                                }
                                                                let gid = gid.clone();
                                                                let id = id.clone();
                                                                editing_msg.set(None);
                                                                spawn(async move {
                                                                    if let Err(e) = marmot_store::send_app_event(
                                                                        &gid,
                                                                        KIND_INNER_EDIT,
                                                                        &new_text,
                                                                        vec![vec!["e".to_string(), id]],
                                                                    )
                                                                    .await
                                                                    {
                                                                        feedback.set(Some(e));
                                                                    }
                                                                });
                                                            }
                                                        },
                                                        "Save"
                                                    }
                                                }
                                            }
                                        } else {
                                            for (att_idx, att) in attachments.into_iter().enumerate() {
                                                MarmotMediaAttachmentView {
                                                    key: "{msg_id}-att-{att_idx}",
                                                    mls_group_id_hex: gid_for_att.clone(),
                                                    attachment: att,
                                                }
                                            }
                                            if !item.effective_content.is_empty() {
                                                ChatMessageText {
                                                    content: item.effective_content.clone(),
                                                    on_primary_bg: is_mine,
                                                }
                                            }
                                        }
                                        p { class: "text-[10px] opacity-70 mt-1 text-end",
                                            "{time::format_relative_time(nostr::types::Timestamp::from(msg.created_at))}"
                                            if item.is_edited {
                                                " · edited"
                                            }
                                            " · ep {msg.epoch}"
                                        }
                                    }

                                    if !item.is_deleted {
                                        div { class: "flex flex-wrap items-center gap-1 px-1",
                                            for (emoji, count, mine) in agg_reactions {
                                                {
                                                    let emoji_click = emoji.clone();
                                                    let gid = gid_for_react.clone();
                                                    let id = msg_id.clone();
                                                    let pill_class = if mine {
                                                        "text-[11px] px-1.5 py-0.5 rounded-full bg-primary/15 border border-primary/40 text-primary"
                                                    } else {
                                                        "text-[11px] px-1.5 py-0.5 rounded-full bg-muted border border-border hover:bg-accent"
                                                    };
                                                    rsx! {
                                                        button {
                                                            key: "{msg_id}-rx-{emoji}",
                                                            r#type: "button",
                                                            class: "{pill_class}",
                                                            disabled: is_disbanded,
                                                            onclick: move |_| {
                                                                let gid = gid.clone();
                                                                let id = id.clone();
                                                                let emoji = emoji_click.clone();
                                                                spawn(async move {
                                                                    if let Err(e) = marmot_store::send_app_event(
                                                                        &gid,
                                                                        KIND_INNER_REACTION,
                                                                        &emoji,
                                                                        vec![vec!["e".to_string(), id]],
                                                                    )
                                                                    .await
                                                                    {
                                                                        feedback.set(Some(e));
                                                                    }
                                                                });
                                                            },
                                                            if count > 1 {
                                                                "{emoji} {count}"
                                                            } else {
                                                                "{emoji}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if !is_disbanded {
                                                button {
                                                    r#type: "button",
                                                    class: "text-[11px] px-1.5 py-0.5 rounded-full text-muted-foreground hover:bg-muted transition",
                                                    title: "Reply",
                                                    onclick: {
                                                        let id = msg_id.clone();
                                                        let src = reply_source.clone();
                                                        move |_| {
                                                            let snip: String = src.chars().take(80).collect();
                                                            reply_to.set(Some((id.clone(), snip)));
                                                        }
                                                    },
                                                    "↩"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "text-[11px] px-1.5 py-0.5 rounded-full text-muted-foreground hover:bg-muted transition",
                                                    title: "Add reaction",
                                                    onclick: {
                                                        let id = msg_id.clone();
                                                        move |_| {
                                                            let currently_open = open_react_picker_for.read().as_deref()
                                                                == Some(id.as_str());
                                                            open_react_picker_for.set(if currently_open {
                                                                None
                                                            } else {
                                                                Some(id.clone())
                                                            });
                                                        }
                                                    },
                                                    "☺+"
                                                }
                                                if react_picker_open {
                                                    div { class: "flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-background border border-border shadow-xs",
                                                        for q in QUICK_REACTIONS.iter() {
                                                            {
                                                                let gid = gid_for_react.clone();
                                                                let id = msg_id.clone();
                                                                let emoji = (*q).to_string();
                                                                rsx! {
                                                                    button {
                                                                        key: "{msg_id}-qr-{q}",
                                                                        r#type: "button",
                                                                        class: "text-xs px-1 hover:scale-110 transition",
                                                                        onclick: move |_| {
                                                                            open_react_picker_for.set(None);
                                                                            let gid = gid.clone();
                                                                            let id = id.clone();
                                                                            let emoji = emoji.clone();
                                                                            spawn(async move {
                                                                                if let Err(e) = marmot_store::send_app_event(
                                                                                    &gid,
                                                                                    KIND_INNER_REACTION,
                                                                                    &emoji,
                                                                                    vec![vec!["e".to_string(), id]],
                                                                                )
                                                                                .await
                                                                                {
                                                                                    feedback.set(Some(e));
                                                                                }
                                                                            });
                                                                        },
                                                                        "{q}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                if is_mine {
                                                    button {
                                                        r#type: "button",
                                                        class: "text-[11px] px-1.5 py-0.5 rounded-full text-muted-foreground hover:bg-muted transition",
                                                        title: "Edit message",
                                                        onclick: {
                                                            let id = msg_id.clone();
                                                            let src = edit_source.clone();
                                                            move |_| {
                                                                editing_msg.set(Some((id.clone(), src.clone())));
                                                            }
                                                        },
                                                        "Edit"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "text-[11px] px-1.5 py-0.5 rounded-full text-muted-foreground hover:text-red-500 hover:bg-muted transition",
                                                        title: "Delete message",
                                                        onclick: {
                                                            let gid = gid_for_delete.clone();
                                                            let id = msg_id.clone();
                                                            move |_| {
                                                                let gid = gid.clone();
                                                                let id = id.clone();
                                                                spawn(async move {
                                                                    if let Err(e) = marmot_store::send_app_event(
                                                                        &gid,
                                                                        KIND_INNER_DELETE,
                                                                        "",
                                                                        vec![vec!["e".to_string(), id]],
                                                                    )
                                                                    .await
                                                                    {
                                                                        feedback.set(Some(e));
                                                                    }
                                                                });
                                                            }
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
                }
            }

            MarmotChatComposer {
                mls_group_id_hex: gid_for_composer,
                is_disbanded,
                reply_to,
                feedback,
            }

            if *show_group_info.read() {
                MarmotGroupInfoModal {
                    group: group.clone(),
                    our_pubkey: our_pk.clone(),
                    on_close: move |_| show_group_info.set(false),
                    on_group_removed: move |_| {
                        show_group_info.set(false);
                        if let Some(back) = on_back {
                            back.call(());
                        }
                    },
                }
            }
        }
    }
}

/// Isolated invite bar so keystrokes in `invite_input` never re-render the chat timeline.
#[component]
fn MarmotInviteBar(
    mls_group_id_hex: String,
    mut feedback: Signal<Option<String>>,
    on_invited: EventHandler<()>,
) -> Element {
    let mut invite_input = use_signal(String::new);
    let mut busy = use_signal(|| false);
    rsx! {
        div { class: "px-4 py-2.5 border-b border-border bg-muted/30 flex items-center gap-2",
            input {
                r#type: "text",
                placeholder: "Peer npub1… or 64-char hex pubkey",
                class: "flex-1 px-3 py-1.5 text-xs rounded-md border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                value: "{invite_input}",
                oninput: move |e| invite_input.set(e.value()),
            }
            button {
                r#type: "button",
                class: "px-3 py-1.5 text-xs rounded-md bg-primary text-primary-foreground font-medium disabled:opacity-50",
                disabled: *busy.read() || invite_input.read().trim().is_empty(),
                onclick: move |_| {
                    let gid = mls_group_id_hex.clone();
                    let peer = invite_input.peek().clone();
                    spawn(async move {
                        busy.set(true);
                        feedback.set(None);
                        match marmot_store::invite_member(&gid, &peer).await {
                            Ok(pk) => {
                                invite_input.set(String::new());
                                on_invited.call(());
                                feedback.set(Some(format!(
                                    "Invited {} (Commit + NIP-59 Welcome sent)",
                                    truncate_pubkey(&pk)
                                )));
                            }
                            Err(e) => feedback.set(Some(e)),
                        }
                        busy.set(false);
                    });
                },
                "Send Invite"
            }
        }
    }
}

/// Isolated MLS chat composer so typing keystrokes never re-renders the
/// parent `MarmotGroupChatView` timeline.
#[component]
fn MarmotChatComposer(
    mls_group_id_hex: String,
    is_disbanded: bool,
    mut reply_to: Signal<Option<(String, String)>>,
    mut feedback: Signal<Option<String>>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let uploading_media = use_signal(|| false);
    let mut show_schedule_modal = use_signal(|| false);
    let media_picker = use_file_picker();
    let gid_for_send = mls_group_id_hex.clone();
    let gid_for_media = mls_group_id_hex.clone();
    let gid_for_schedule = mls_group_id_hex.clone();

    let on_media_picked = {
        let gid = gid_for_media.clone();
        move |answer: FilePicked| {
            let mut uploading_media = uploading_media;
            let mut feedback = feedback;
            let mut draft = draft;
            match answer {
                Ok(file) => {
                    let gid = gid.clone();
                    let caption = draft.peek().clone();
                    uploading_media.set(true);
                    feedback.set(None);
                    spawn(async move {
                        match marmot_store::send_group_media(
                            &gid,
                            file.bytes,
                            file.name,
                            file.mime_type,
                            caption,
                        )
                        .await
                        {
                            Ok(_) => {
                                draft.set(String::new());
                                reply_to.set(None);
                            }
                            Err(e) => {
                                feedback.set(Some(e));
                            }
                        }
                        uploading_media.set(false);
                    });
                }
                Err(reason) => feedback.set(Some(reason)),
            }
        }
    };
    let on_media_picked_btn = on_media_picked.clone();

    rsx! {
        if let Some((_, ref snippet)) = *reply_to.read() {
            div { class: "mx-3 mb-1.5 px-3 py-1.5 rounded-lg bg-muted/60 border-l-2 border-primary text-xs flex items-center justify-between gap-2",
                span { class: "truncate text-muted-foreground", "↩ Replying to: \"{snippet}\"" }
                button {
                    r#type: "button",
                    class: "text-muted-foreground hover:text-foreground shrink-0 px-1",
                    aria_label: "Cancel reply",
                    onclick: move |_| reply_to.set(None),
                    "×"
                }
            }
        }
        form {
            class: "p-3 border-t border-border bg-background flex items-center gap-2",
            onsubmit: move |e| {
                e.prevent_default();
                if is_disbanded {
                    return;
                }
                let gid = gid_for_send.clone();
                let text = draft.peek().clone();
                let trimmed = text.trim().to_string();
                if trimmed.is_empty() || *sending.peek() || *uploading_media.peek() {
                    return;
                }
                let reply_tags: Vec<Vec<String>> = reply_to
                    .peek()
                    .as_ref()
                    .map(|(rid, _)| vec![vec!["e".to_string(), rid.clone()]])
                    .unwrap_or_default();
                spawn(async move {
                    sending.set(true);
                    feedback.set(None);
                    let res = if reply_tags.is_empty() {
                        marmot_store::send_message(&gid, &trimmed).await
                    } else {
                        marmot_store::send_app_event(
                            &gid,
                            KIND_INNER_CHAT_RUMOR,
                            &trimmed,
                            reply_tags,
                        )
                        .await
                    };
                    match res {
                        Ok(_) => {
                            draft.set(String::new());
                            reply_to.set(None);
                        }
                        Err(err) => feedback.set(Some(err)),
                    }
                    sending.set(false);
                });
            },
            input {
                id: "{media_picker.input_id()}",
                class: "hidden",
                r#type: "file",
                accept: "{MARMOT_ATTACHMENT_SPEC.accept}",
                onchange: move |_| media_picker.take_input(MARMOT_ATTACHMENT_SPEC, on_media_picked.clone()),
            }
            button {
                r#type: "button",
                class: "p-2 rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 shrink-0",
                disabled: is_disbanded || *sending.read() || *uploading_media.read(),
                title: "Send MLS encrypted attachment (encrypted-media-v2)",
                aria_label: "Send MLS encrypted attachment",
                onclick: move |_| media_picker.pick(MARMOT_ATTACHMENT_SPEC, on_media_picked_btn.clone()),
                if *uploading_media.read() {
                    span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                } else {
                    crate::components::icons::FileIcon { class: "w-4 h-4".to_string() }
                }
            }
            button {
                r#type: "button",
                class: "p-2 rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 shrink-0",
                disabled: is_disbanded || *sending.read() || *uploading_media.read(),
                title: "Schedule encrypted group event (NIP-52 over MLS)",
                aria_label: "Schedule encrypted group event",
                onclick: move |_| show_schedule_modal.set(true),
                crate::components::icons::CalendarDaysIcon { class: "w-4 h-4".to_string() }
            }
            input {
                r#type: "text",
                placeholder: if is_disbanded {
                    "This MLS group has been disbanded"
                } else if *uploading_media.read() {
                    "Encrypting & uploading attachment…"
                } else {
                    "Write an MLS-encrypted message…"
                },
                disabled: is_disbanded || *uploading_media.read(),
                class: "flex-1 px-3.5 py-2 text-sm rounded-full border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary disabled:opacity-50",
                value: "{draft}",
                oninput: move |e| draft.set(e.value()),
            }
            button {
                r#type: "submit",
                class: "px-4 py-2 text-sm rounded-full bg-primary text-primary-foreground font-medium disabled:opacity-50",
                disabled: is_disbanded || *sending.read() || *uploading_media.read() || draft.read().trim().is_empty(),
                "Send"
            }
        }
        if *show_schedule_modal.read() && !is_disbanded {
            MarmotScheduleEventModal {
                mls_group_id_hex: gid_for_schedule.clone(),
                on_close: move |_| show_schedule_modal.set(false),
                on_error: move |msg: String| feedback.set(Some(msg)),
            }
        }
    }
}

/// Compact modal to schedule a private end-to-end encrypted NIP-52 calendar
/// event directly inside an MLS group (never touches public relays).
#[component]
fn MarmotScheduleEventModal(
    mls_group_id_hex: String,
    on_close: EventHandler<()>,
    on_error: EventHandler<String>,
) -> Element {
    let default_date = calendar_time::today_local_date(crate::platform::timestamp::now_secs());
    let mut title = use_signal(String::new);
    let mut is_all_day = use_signal(|| false);
    let mut start_date = use_signal(move || default_date);
    let mut start_time = use_signal(|| "18:00".to_string());
    let mut end_time = use_signal(|| "19:00".to_string());
    let mut location = use_signal(String::new);
    let mut notes = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut form_err = use_signal(|| None::<String>);

    let modal_open = use_signal(|| true);

    rsx! {
        Modal {
            open: modal_open,
            title: "Schedule Private Group Event".to_string(),
            size: ModalSize::Md,
            on_close: move |_| on_close.call(()),
            div { class: "space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Encrypted inside this MLS group only. Never published to public relays."
                }
                if let Some(ref err) = *form_err.read() {
                    div { class: "p-2.5 rounded-lg bg-destructive/10 text-destructive text-xs",
                        "{err}"
                    }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-foreground", "Event title *" }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "Dinner, group call, meetup...",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                label { class: "flex items-center gap-2 text-xs text-foreground cursor-pointer",
                    input {
                        r#type: "checkbox",
                        checked: *is_all_day.read(),
                        onchange: move |e| is_all_day.set(e.checked()),
                    }
                    "All-day event"
                }
                div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Date" }
                        input {
                            r#type: "date",
                            class: "w-full px-2.5 py-1.5 text-sm rounded-lg border border-border bg-background",
                            value: "{start_date}",
                            oninput: move |e| start_date.set(e.value()),
                        }
                    }
                    if !*is_all_day.read() {
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-foreground", "Start" }
                            input {
                                r#type: "time",
                                class: "w-full px-2.5 py-1.5 text-sm rounded-lg border border-border bg-background",
                                value: "{start_time}",
                                oninput: move |e| start_time.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-foreground", "End" }
                            input {
                                r#type: "time",
                                class: "w-full px-2.5 py-1.5 text-sm rounded-lg border border-border bg-background",
                                value: "{end_time}",
                                oninput: move |e| end_time.set(e.value()),
                            }
                        }
                    }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-foreground", "Location or link (optional)" }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "Address, venue, or video call URL",
                        value: "{location}",
                        oninput: move |e| location.set(e.value()),
                    }
                }
                div { class: "space-y-1",
                    label { class: "text-xs font-medium text-foreground", "Details (optional)" }
                    textarea {
                        rows: "2",
                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                        placeholder: "Agenda or notes for the group...",
                        value: "{notes}",
                        oninput: move |e| notes.set(e.value()),
                    }
                }
                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-sm rounded-lg bg-primary text-primary-foreground font-medium disabled:opacity-50",
                        disabled: *submitting.read() || title.read().trim().is_empty(),
                        onclick: move |_| {
                            let ev_title = title.read().trim().to_string();
                            let date_str = start_date.read().trim().to_string();
                            if ev_title.is_empty() || date_str.is_empty() {
                                form_err.set(Some("Title and date are required".to_string()));
                                return;
                            }
                            let all_day = *is_all_day.read();
                            let st = start_time.read().trim().to_string();
                            let et = end_time.read().trim().to_string();
                            let loc = location.read().trim().to_string();
                            let desc = notes.read().trim().to_string();
                            let gid = mls_group_id_hex.clone();
                            let local_tz = calendar_time::local_iana_timezone();

                            let (kind, start_val, end_val, tz_opt) = if all_day {
                                (
                                    nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT,
                                    date_str,
                                    None,
                                    None,
                                )
                            } else {
                                let Some(s_ts) = calendar_time::wall_clock_to_timestamp(&date_str, &st, local_tz) else {
                                    form_err.set(Some("Invalid start date/time".to_string()));
                                    return;
                                };
                                let e_ts = calendar_time::wall_clock_to_timestamp(&date_str, &et, local_tz)
                                    .filter(|&ts| ts > s_ts)
                                    .unwrap_or(s_ts + 3600);
                                (
                                    nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT,
                                    s_ts.to_string(),
                                    Some(e_ts.to_string()),
                                    local_tz,
                                )
                            };

                            form_err.set(None);
                            submitting.set(true);
                            let loc_opt = (!loc.is_empty()).then_some(loc);
                            spawn(async move {
                                match calendar_store::publish_marmot_calendar_event(
                                    &gid,
                                    kind,
                                    None,
                                    &ev_title,
                                    &start_val,
                                    end_val.as_deref(),
                                    tz_opt,
                                    loc_opt.as_deref(),
                                    &desc,
                                )
                                .await
                                {
                                    Ok(_) => on_close.call(()),
                                    Err(err) => {
                                        on_error.call(format!("Failed to schedule event: {err}"));
                                        form_err.set(Some(err));
                                    }
                                }
                                submitting.set(false);
                            });
                        },
                        if *submitting.read() { "Scheduling…" } else { "Schedule Event" }
                    }
                }
            }
        }
    }
}

/// Group Info & Admin Management modal for a Marmot MLS group:
/// - Account-deduplicated member roster with `You` / `Admin` badges
/// - Admin controls: invite, remove member, promote/demote admin (last-admin
///   protected), edit name / description / `0x8004` relays, irreversible disband
/// - Member controls: Leave Group (`SelfRemove`), Reset Local State (desync recovery)
#[component]
fn MarmotGroupInfoModal(
    group: MarmotGroupSummary,
    our_pubkey: String,
    on_close: EventHandler<()>,
    on_group_removed: EventHandler<()>,
) -> Element {
    let mut name_edit = use_signal(|| group.name.clone());
    let mut desc_edit = use_signal(|| group.description.clone());
    let mut relays_edit = use_signal(|| group.relays.join("\n"));
    let mut busy = use_signal(|| false);
    let mut modal_feedback = use_signal(|| None::<String>);
    let mut confirm_disband = use_signal(|| false);
    let mut confirm_reset = use_signal(|| false);

    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded;
    let is_admin = group
        .admin_pubkeys
        .iter()
        .any(|a| a.eq_ignore_ascii_case(&our_pubkey));
    let admin_count = group.admin_pubkeys.len();

    let open = use_signal(|| true);

    rsx! {
        Modal {
            open,
            label: Some("MLS Group Info".to_string()),
            size: Some(ModalSize::Lg),
            class: Some("rounded-xl max-h-[85vh] overflow-y-auto p-5 space-y-5".to_string()),
            on_close: move |_| on_close.call(()),
            div { class: "flex items-center justify-between gap-2 border-b border-border pb-3",
                div {
                    h3 { class: "font-bold text-base", "{group.name}" }
                    p { class: "text-xs text-muted-foreground",
                        "Epoch {group.epoch} · {group.members.len()} member(s)"
                        if is_disbanded { " · Disbanded" }
                    }
                }
                button {
                    r#type: "button",
                    class: "px-2 py-1 text-sm text-muted-foreground hover:text-foreground rounded",
                    aria_label: "Close Group Info",
                    onclick: move |_| on_close.call(()),
                    "×"
                }
            }

                if let Some(ref msg) = *modal_feedback.read() {
                    div { class: "p-2.5 rounded-lg bg-muted/60 border border-border text-xs text-foreground",
                        "{msg}"
                    }
                }

                // Member Roster
                div { class: "space-y-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Members ({group.members.len()})"
                    }
                    div { class: "divide-y divide-border border border-border rounded-lg overflow-hidden",
                        for member_pk in group.members.iter() {
                            {
                                let mpk = member_pk.clone();
                                let is_self = mpk.eq_ignore_ascii_case(&our_pubkey);
                                let member_is_admin = group
                                    .admin_pubkeys
                                    .iter()
                                    .any(|a| a.eq_ignore_ascii_case(&mpk));
                                let label = profiles::get_cached_profile_tracked(&mpk)
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| truncate_pubkey(&mpk));
                                let gid_role = group.mls_group_id_hex.clone();
                                let gid_remove = group.mls_group_id_hex.clone();
                                let current_admins = group.admin_pubkeys.clone();
                                let can_demote = !(member_is_admin && admin_count <= 1);
                                rsx! {
                                    div {
                                        key: "member-{mpk}",
                                        class: "px-3 py-2 flex items-center justify-between gap-2 text-xs bg-background",
                                        div { class: "min-w-0 flex items-center gap-1.5",
                                            span { class: "font-medium truncate", "{label}" }
                                            if is_self {
                                                span { class: "px-1.5 py-0.5 rounded bg-blue-500/15 text-blue-600 dark:text-blue-400 text-[10px] font-medium shrink-0",
                                                    "You"
                                                }
                                            }
                                            if member_is_admin {
                                                span { class: "px-1.5 py-0.5 rounded bg-primary/15 text-primary text-[10px] font-medium shrink-0",
                                                    "Admin"
                                                }
                                            }
                                        }
                                        if is_admin && !is_disbanded {
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    class: "px-2 py-0.5 rounded border border-border hover:bg-accent text-[11px] disabled:opacity-40",
                                                    disabled: *busy.read() || !can_demote,
                                                    title: if !can_demote {
                                                        "At least one admin must remain"
                                                    } else if member_is_admin {
                                                        "Demote admin"
                                                    } else {
                                                        "Promote to admin"
                                                    },
                                                    onclick: {
                                                        let gid = gid_role.clone();
                                                        let target = mpk.clone();
                                                        let admins = current_admins.clone();
                                                        move |_| {
                                                            let gid = gid.clone();
                                                            let target = target.clone();
                                                            let mut next_admins = admins.clone();
                                                            if member_is_admin {
                                                                next_admins.retain(|a| !a.eq_ignore_ascii_case(&target));
                                                            } else if !next_admins.iter().any(|a| a.eq_ignore_ascii_case(&target)) {
                                                                next_admins.push(target);
                                                            }
                                                            spawn(async move {
                                                                busy.set(true);
                                                                modal_feedback.set(None);
                                                                match marmot_store::update_group_metadata(
                                                                    &gid,
                                                                    None,
                                                                    None,
                                                                    None,
                                                                    Some(next_admins),
                                                                    false,
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => modal_feedback.set(Some("Updated admin roles".to_string())),
                                                                    Err(e) => modal_feedback.set(Some(e)),
                                                                }
                                                                busy.set(false);
                                                            });
                                                        }
                                                    },
                                                    if member_is_admin { "Demote" } else { "Make Admin" }
                                                }
                                                if !is_self {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-0.5 rounded border border-red-500/40 text-red-600 dark:text-red-400 hover:bg-red-500/10 text-[11px] disabled:opacity-40",
                                                        disabled: *busy.read(),
                                                        onclick: {
                                                            let gid = gid_remove.clone();
                                                            let target = mpk.clone();
                                                            move |_| {
                                                                let gid = gid.clone();
                                                                let target = target.clone();
                                                                spawn(async move {
                                                                    busy.set(true);
                                                                    modal_feedback.set(None);
                                                                    match marmot_store::remove_member(&gid, &target).await {
                                                                        Ok(_) => modal_feedback.set(Some("Member removed & keys rotated".to_string())),
                                                                        Err(e) => modal_feedback.set(Some(e)),
                                                                    }
                                                                    busy.set(false);
                                                                });
                                                            }
                                                        },
                                                        "Remove"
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

                // Admin Metadata & Relay Editor
                if is_admin && !is_disbanded {
                    div { class: "space-y-2.5 pt-2 border-t border-border",
                        h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Group Settings (Admin)"
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs text-muted-foreground", "Name" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-1.5 text-xs rounded-md border border-border bg-background",
                                value: "{name_edit}",
                                oninput: move |e| name_edit.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs text-muted-foreground", "Description" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-1.5 text-xs rounded-md border border-border bg-background",
                                value: "{desc_edit}",
                                oninput: move |e| desc_edit.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs text-muted-foreground", "Group Relays (one wss:// URL per line)" }
                            textarea {
                                rows: 3,
                                class: "w-full px-3 py-1.5 text-xs rounded-md border border-border bg-background font-mono",
                                value: "{relays_edit}",
                                oninput: move |e| relays_edit.set(e.value()),
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-xs rounded-md bg-primary text-primary-foreground font-medium disabled:opacity-50",
                            disabled: *busy.read() || name_edit.read().trim().is_empty(),
                            onclick: {
                                let gid = group.mls_group_id_hex.clone();
                                move |_| {
                                    let gid = gid.clone();
                                    let next_name = name_edit.read().trim().to_string();
                                    let next_desc = desc_edit.read().trim().to_string();
                                    let next_relays: Vec<String> = relays_edit
                                        .read()
                                        .split([',', '\n'])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .collect();
                                    spawn(async move {
                                        busy.set(true);
                                        modal_feedback.set(None);
                                        match marmot_store::update_group_metadata(
                                            &gid,
                                            Some(next_name),
                                            Some(next_desc),
                                            if next_relays.is_empty() { None } else { Some(next_relays) },
                                            None,
                                            false,
                                        )
                                        .await
                                        {
                                            Ok(_) => modal_feedback.set(Some("Group settings updated".to_string())),
                                            Err(e) => modal_feedback.set(Some(e)),
                                        }
                                        busy.set(false);
                                    });
                                }
                            },
                            "Save Group Settings"
                        }
                    }
                } else {
                    div { class: "space-y-1 pt-2 border-t border-border",
                        h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Group Relays"
                        }
                        ul { class: "text-xs text-muted-foreground space-y-0.5 font-mono",
                            for r in group.relays.iter() {
                                li { key: "rel-{r}", class: "truncate", "• {r}" }
                            }
                        }
                    }
                }

                // Danger Zone: Leave, Reset Local State, Disband
                div { class: "space-y-2 pt-3 border-t border-border",
                    h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        "Actions & Recovery"
                    }
                    div { class: "flex flex-wrap gap-2",
                        if !is_disbanded {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition disabled:opacity-50",
                                disabled: *busy.read(),
                                onclick: {
                                    let gid = group.mls_group_id_hex.clone();
                                    move |_| {
                                        let gid = gid.clone();
                                        spawn(async move {
                                            busy.set(true);
                                            modal_feedback.set(None);
                                            match marmot_store::leave_group(&gid).await {
                                                Ok(()) => on_group_removed.call(()),
                                                Err(e) => modal_feedback.set(Some(e)),
                                            }
                                            busy.set(false);
                                        });
                                    }
                                },
                                "Leave Group"
                            }
                        }
                        if *confirm_reset.read() {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs rounded-md bg-amber-600 text-white font-medium disabled:opacity-50",
                                disabled: *busy.read(),
                                onclick: {
                                    let gid = group.mls_group_id_hex.clone();
                                    move |_| {
                                        let gid = gid.clone();
                                        spawn(async move {
                                            busy.set(true);
                                            match marmot_store::reset_group_local_state(&gid).await {
                                                Ok(()) => on_group_removed.call(()),
                                                Err(e) => modal_feedback.set(Some(e)),
                                            }
                                            busy.set(false);
                                        });
                                    }
                                },
                                "Confirm Wipe Local State"
                            }
                        } else {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs rounded-md border border-amber-500/40 text-amber-700 dark:text-amber-300 hover:bg-amber-500/10 transition",
                                title: "Clear local MLS state to recover from an epoch desync before requesting re-invite",
                                onclick: move |_| confirm_reset.set(true),
                                "Reset Local State"
                            }
                        }
                        if is_admin && !is_disbanded {
                            if *confirm_disband.read() {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs rounded-md bg-red-600 text-white font-medium disabled:opacity-50",
                                    disabled: *busy.read(),
                                    onclick: {
                                        let gid = group.mls_group_id_hex.clone();
                                        move |_| {
                                            let gid = gid.clone();
                                            spawn(async move {
                                                busy.set(true);
                                                modal_feedback.set(None);
                                                match marmot_store::update_group_metadata(
                                                    &gid, None, None, None, None, true,
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        confirm_disband.set(false);
                                                        modal_feedback.set(Some("Group permanently disbanded".to_string()));
                                                    }
                                                    Err(e) => modal_feedback.set(Some(e)),
                                                }
                                                busy.set(false);
                                            });
                                        }
                                    },
                                    "Confirm Disband (Irreversible)"
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs rounded-md border border-red-500/40 text-red-600 dark:text-red-400 hover:bg-red-500/10 transition",
                                    onclick: move |_| confirm_disband.set(true),
                                    "Disband Group"
                                }
                            }
                        }
                    }
                }
        }
    }
}

/// Renders an encrypted Marmot `encrypted-media-v2` / `v1` attachment inside an
/// MLS message bubble with ThumbHash preview and on-demand AEAD decryption.
#[component]
fn MarmotMediaAttachmentView(
    mls_group_id_hex: String,
    attachment: MarmotMediaAttachment,
) -> Element {
    let mut decrypted_url = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let placeholder = attachment
        .thumbhash
        .as_deref()
        .and_then(nostrblue_protocol::media_placeholder::thumbhash_to_data_url);

    rsx! {
        div { class: "mb-1.5",
            if let Some(ref data_url) = *decrypted_url.read() {
                if attachment.media_type.starts_with("image/") {
                    img {
                        src: "{data_url}",
                        alt: "{attachment.filename}",
                        class: "max-w-full max-h-72 rounded-lg object-contain",
                    }
                } else if attachment.media_type.starts_with("audio/") {
                    audio { src: "{data_url}", controls: true, class: "max-w-full" }
                } else if attachment.media_type.starts_with("video/") {
                    video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-lg" }
                } else {
                    a {
                        href: "{data_url}",
                        download: "{attachment.filename}",
                        class: "underline text-xs font-medium",
                        "Download {attachment.filename} ({attachment.media_type})"
                    }
                }
            } else {
                div { class: "flex flex-col gap-1.5",
                    if let Some(ref ph) = placeholder {
                        img {
                            src: "{ph}",
                            alt: "Encrypted attachment preview",
                            class: "w-48 h-32 rounded-lg object-cover blur-xs opacity-85",
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start disabled:opacity-50",
                        disabled: *loading.read(),
                        onclick: {
                            let gid = mls_group_id_hex.clone();
                            let att = attachment.clone();
                            move |_| {
                                let gid = gid.clone();
                                let att = att.clone();
                                loading.set(true);
                                error.set(None);
                                spawn(async move {
                                    match marmot_store::fetch_and_decrypt_group_media(&gid, &att).await {
                                        Ok(url) => decrypted_url.set(Some(url)),
                                        Err(e) => error.set(Some(e)),
                                    }
                                    loading.set(false);
                                });
                            }
                        },
                        if *loading.read() {
                            "Decrypting…"
                        } else {
                            "🔒 Decrypt {attachment.filename} ({attachment.media_type})"
                        }
                    }
                    if let Some(ref err) = *error.read() {
                        p { class: "text-[11px] text-red-200", "{err}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_msg(id: &str, sender: &str, kind: u16, content: &str, tags: Vec<Vec<String>>, ts: u64) -> DecryptedMarmotMessage {
        DecryptedMarmotMessage {
            event_id: id.to_string(),
            outer_event_id: format!("outer-{id}"),
            mls_group_id_hex: "g1".to_string(),
            nostr_group_id_hex: "h1".to_string(),
            sender_pubkey_hex: sender.to_string(),
            kind,
            tags,
            content: content.to_string(),
            created_at: ts,
            epoch: 1,
        }
    }

    #[test]
    fn timeline_enforces_author_for_edits_and_deletes_and_collects_reactions() {
        let msgs = vec![
            mk_msg("m1", "alice", KIND_INNER_CHAT_RUMOR, "hello", vec![], 100),
            mk_msg("m2", "bob", KIND_INNER_CHAT_RUMOR, "second", vec![vec!["e".into(), "m1".into()]], 110),
            // Spoofed edit by bob on alice's m1 -> MUST be ignored
            mk_msg("e_bad", "bob", KIND_INNER_EDIT, "hacked", vec![vec!["e".into(), "m1".into()]], 120),
            // Legitimate edit by alice on m1 -> applied
            mk_msg("e_ok", "alice", KIND_INNER_EDIT, "hello edited", vec![vec!["e".into(), "m1".into()]], 125),
            // Reaction by bob on m1
            mk_msg("r1", "bob", KIND_INNER_REACTION, "🔥", vec![vec!["e".into(), "m1".into()]], 130),
            // Spoofed delete by alice on bob's m2 -> MUST be ignored
            mk_msg("d_bad", "alice", KIND_INNER_DELETE, "", vec![vec!["e".into(), "m2".into()]], 135),
            // Legitimate delete by bob on bob's m2 -> tombstoned
            mk_msg("d_ok", "bob", KIND_INNER_DELETE, "", vec![vec!["e".into(), "m2".into()]], 140),
        ];

        let tl = build_mls_timeline(&msgs);
        assert_eq!(tl.len(), 2);
        assert_eq!(tl[0].effective_content, "hello edited");
        assert!(tl[0].is_edited);
        assert!(!tl[0].is_deleted);
        assert_eq!(tl[0].reactions, vec![("bob".to_string(), "🔥".to_string())]);

        assert_eq!(tl[1].reply_to_id.as_deref(), Some("m1"));
        assert!(tl[1].is_deleted);
    }
}
