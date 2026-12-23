//! NIP-29 Group Chat Timeline & Composer — powered by the shared `src/components/chat/` kit.
//!
//! Fixes:
//! - True chronological ascending timeline (oldest top, newest bottom — fixes inverted list + `.take(80)` newest-truncation bug)
//! - Correct argument order on `delete_group_event(relay_url, event_id, group_id)`
//! - Self-delete via NIP-09 `kind:5` for non-admin members (`delete_own_group_message`)
//! - Real server-backed pin/unpin (`kind:9010` via `toggle_server_pin_message`)
//! - Inline `PollCard` rendering for `kind:1068` group polls
//! - Blossom media attachments & NIP-30 custom emoji tags in `ChatComposerBar`

use crate::components::chat::{
    format_chat_day_label, ChatComposerBar, ChatDateDivider, ChatMessageRow, ChatReactionChip,
    ChatReplyContext, ChatTimeline,
};
use crate::components::groups::system_message::GroupSystemMessage;
use crate::components::icons::{EditIcon, PinIcon, TrashIcon};
use crate::components::PollCard;
use crate::stores::auth_store;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    delete_group_event, delete_own_group_message, edit_group_message, is_pinned,
    send_group_message, send_group_reaction, toggle_server_pin_message, GroupAdmin, GroupMessage,
    KIND_POLL,
};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use std::collections::HashMap;
use std::time::Duration;

#[component]
pub fn GroupChatView(
    /// Chronological ascending messages (oldest first, newest last).
    messages: Vec<GroupMessage>,
    admins: Vec<GroupAdmin>,
    is_admin: bool,
    relay_url: String,
    group_id: String,
    loading: bool,
    has_more: bool,
    pagination_loading: bool,
    on_load_older: EventHandler<()>,
    on_reply: EventHandler<GroupMessage>,
    on_edit: EventHandler<GroupMessage>,
    on_delete: EventHandler<String>,
) -> Element {
    let toast = consume_toast();
    let my_pk = auth_store::get_pubkey().unwrap_or_default();

    let role_by_pk: HashMap<String, String> = admins
        .iter()
        .filter(|a| !a.role.trim().is_empty())
        .map(|a| (a.pubkey.to_ascii_lowercase(), a.role.clone()))
        .collect();

    let msg_by_id: HashMap<String, &GroupMessage> =
        messages.iter().map(|m| (m.id.clone(), m)).collect();

    let container_id = format!(
        "group-chat-timeline-{}",
        group_id
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(12)
            .collect::<String>()
    );
    let room_key = format!("{relay_url}|{group_id}");

    let relay_for_react = relay_url.clone();
    let gid_for_react = group_id.clone();
    let handle_react = use_callback(move |(ev, emoji): (NostrEvent, String)| {
        let r = relay_for_react.clone();
        let g = gid_for_react.clone();
        let eid = ev.id.to_hex();
        let author = ev.pubkey.to_hex();
        let toast_c = toast;
        spawn(async move {
            if let Err(err) = send_group_reaction(&r, &g, &eid, &author, &emoji).await {
                toast_c.error(err, ToastOptions::new().duration(Duration::from_secs(3)));
            }
        });
    });

    rsx! {
        ChatTimeline {
            container_id,
            room_key,
            message_count: messages.len(),
            loading,
            has_more,
            loading_more: pagination_loading,
            on_load_older,
            empty_title: "No messages yet".to_string(),
            empty_subtitle: "Start the conversation in this group.".to_string(),
            for (idx, msg) in messages.iter().enumerate() {
                {
                    let cur_day = msg.created_at / 86_400;
                    let prev_day = idx
                        .checked_sub(1)
                        .and_then(|i| messages.get(i))
                        .map(|m| m.created_at / 86_400);
                    let day_label = (prev_day != Some(cur_day))
                        .then(|| format_chat_day_label(msg.created_at));

                    if msg.is_system {
                        rsx! {
                            div { key: "sys-{msg.id}",
                                if let Some(label) = day_label {
                                    ChatDateDivider { label }
                                }
                                GroupSystemMessage { message: msg.clone() }
                            }
                        }
                    } else {
                        let reply_ctx = msg.reply_to.as_ref().and_then(|rid| {
                            msg_by_id.get(rid).map(|orig| {
                                let author_name = profiles::get_profile(&orig.author)
                                    .and_then(|m| profiles::display_name_or_name(&m))
                                    .unwrap_or_else(|| truncate_pubkey(&orig.author));
                                ChatReplyContext {
                                    event_id: rid.clone(),
                                    author_name,
                                    snippet: orig.content.chars().take(120).collect(),
                                }
                            })
                        });

                        let chips: Vec<ChatReactionChip> = msg
                            .reactions
                            .iter()
                            .map(|(em, authors)| ChatReactionChip {
                                emoji: em.clone(),
                                count: authors.len(),
                                reacted_by_me: !my_pk.is_empty()
                                    && authors.iter().any(|a| a.eq_ignore_ascii_case(&my_pk)),
                            })
                            .collect();

                        let is_own = !my_pk.is_empty() && msg.author.eq_ignore_ascii_case(&my_pk);
                        let role_badge = role_by_pk.get(&msg.author.to_ascii_lowercase()).cloned();
                        let pinned = is_pinned(&relay_url, &group_id, &msg.id);
                        let is_poll = msg.event.kind.as_u16() == KIND_POLL;

                        let msg_for_reply = msg.clone();
                        let msg_for_edit = msg.clone();
                        let relay_pin = relay_url.clone();
                        let gid_pin = group_id.clone();
                        let eid_pin = msg.id.clone();
                        let relay_del = relay_url.clone();
                        let gid_del = group_id.clone();
                        let eid_del = msg.id.clone();

                        rsx! {
                            div { key: "{msg.id}",
                                if let Some(label) = day_label {
                                    ChatDateDivider { label }
                                }
                                ChatMessageRow {
                                    event: msg.event.clone(),
                                    reply_context: reply_ctx,
                                    reactions: chips,
                                    show_wot_cue: true,
                                    role_badge,
                                    is_pinned: pinned,
                                    is_edited: msg.edited,
                                    on_reply: move |_| on_reply.call(msg_for_reply.clone()),
                                    on_react: handle_react,
                                    custom_body: if is_poll {
                                        Some(rsx! {
                                            div { class: "max-w-md",
                                                PollCard { event: msg.event.clone() }
                                            }
                                        })
                                    } else {
                                        None
                                    },
                                    extra_actions: if is_admin || is_own {
                                        Some(rsx! {
                                            if is_admin {
                                                button {
                                                    r#type: "button",
                                                    title: if pinned { "Unpin message (NIP-29)" } else { "Pin message (NIP-29)" },
                                                    aria_label: if pinned { "Unpin message" } else { "Pin message" },
                                                    class: if pinned {
                                                        "p-1.5 rounded-lg text-amber-500 hover:bg-accent transition cursor-pointer"
                                                    } else {
                                                        "p-1.5 rounded-lg text-muted-foreground hover:text-amber-500 hover:bg-accent transition cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let r = relay_pin.clone();
                                                        let g = gid_pin.clone();
                                                        let e = eid_pin.clone();
                                                        let toast_c = toast;
                                                        spawn(async move {
                                                            match toggle_server_pin_message(&r, &g, &e).await {
                                                                Ok(now_pinned) => toast_c.success(
                                                                    if now_pinned { "Message pinned".to_string() } else { "Message unpinned".to_string() },
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                ),
                                                                Err(err) => toast_c.error(
                                                                    err,
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                ),
                                                            }
                                                        });
                                                    },
                                                    PinIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                            if is_own && !is_poll {
                                                button {
                                                    r#type: "button",
                                                    title: "Edit message",
                                                    aria_label: "Edit message",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| on_edit.call(msg_for_edit.clone()),
                                                    EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                title: "Delete message",
                                                aria_label: "Delete message",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-accent transition cursor-pointer",
                                                onclick: move |_| {
                                                    let r = relay_del.clone();
                                                    let g = gid_del.clone();
                                                    let e = eid_del.clone();
                                                    let toast_c = toast;
                                                    spawn(async move {
                                                        // Fixed argument order: (relay_url, event_id, group_id)
                                                        let res = if is_admin {
                                                            delete_group_event(&r, &e, &g).await
                                                        } else {
                                                            delete_own_group_message(&r, &e, &g).await
                                                        };
                                                        match res {
                                                            Ok(_) => {
                                                                on_delete.call(e);
                                                                toast_c.success(
                                                                    "Message deleted".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            }
                                                            Err(err) => toast_c.error(
                                                                err,
                                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                                            ),
                                                        }
                                                    });
                                                },
                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        })
                                    } else {
                                        None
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

#[component]
pub fn GroupChatComposer(
    relay_url: String,
    group_id: String,
    reply_to: Option<GroupMessage>,
    editing: Option<GroupMessage>,
    on_clear_reply: EventHandler<()>,
    on_clear_edit: EventHandler<()>,
    on_sent: EventHandler<GroupMessage>,
) -> Element {
    let toast = consume_toast();
    let mut draft = use_signal(String::new);
    let mut sending = use_signal(|| false);

    // Pre-fill draft when starting an edit
    let edit_content_for_effect = editing.as_ref().map(|e| (e.id.clone(), e.content.clone()));
    use_effect(use_reactive(&edit_content_for_effect, move |edit_pair| {
        if let Some((_, content)) = edit_pair {
            draft.set(content);
        }
    }));

    let reply_banner = reply_to.as_ref().map(|m| {
        let name = profiles::get_profile(&m.author)
            .and_then(|meta| profiles::display_name_or_name(&meta))
            .unwrap_or_else(|| truncate_pubkey(&m.author));
        let snippet: String = m.content.chars().take(90).collect();
        (name, snippet)
    });
    let edit_banner = editing.as_ref().map(|_| "Editing your message".to_string());

    let reply_id = reply_to.as_ref().map(|m| m.id.clone());
    let edit_id = editing.as_ref().map(|m| m.id.clone());

    let handle_send = use_callback(move |text: String| {
        if *sending.peek() {
            return;
        }
        let r = relay_url.clone();
        let g = group_id.clone();
        let rep = reply_id.clone();
        let ed = edit_id.clone();
        let is_edit = ed.is_some();
        let toast_c = toast;
        sending.set(true);
        spawn(async move {
            let result = if let Some(orig_id) = ed {
                edit_group_message(&r, &g, &orig_id, &text).await
            } else {
                send_group_message(&r, &g, &text, rep.as_deref()).await
            };
            sending.set(false);
            match result {
                Ok(ev) => {
                    draft.set(String::new());
                    on_clear_reply.call(());
                    on_clear_edit.call(());
                    if let Some(mut parsed) =
                        crate::stores::social::group_store::parse_group_message(&ev)
                    {
                        if is_edit {
                            parsed.edited = true;
                        }
                        on_sent.call(parsed);
                    }
                }
                Err(err) => {
                    toast_c.error(
                        format!("Relay rejected message: {err}"),
                        ToastOptions::new().duration(Duration::from_secs(4)),
                    );
                }
            }
        });
    });

    rsx! {
        ChatComposerBar {
            draft,
            sending: *sending.read(),
            placeholder: "Message group…".to_string(),
            reply_banner,
            on_cancel_reply: move |_| on_clear_reply.call(()),
            edit_banner,
            on_cancel_edit: move |_| {
                draft.set(String::new());
                on_clear_edit.call(());
            },
            signed_out_label: "Sign in to chat in this group".to_string(),
            on_send: handle_send,
        }
    }
}
