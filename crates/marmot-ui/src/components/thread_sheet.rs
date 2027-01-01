//! Focused NIP-22 Thread Drawer (`Sheet`) for `kind 1111` encrypted threads.
//!
//! Sends `kind 1111` replies using [`build_nip22_thread_reply_tags`] which
//! deliberately omits the parent-author lowercase `p` tag per MDK wire spec.

use std::sync::Arc;

use dioxus::prelude::*;
use nostrblue_core::hooks::use_mute_block_cache;
use nostrblue_core::lifecycle::marmot_ui_port;
use nostrblue_core::stores::{auth_store, profiles};
use nostrblue_icons::{SendIcon, SpinnerIcon};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, KIND_INNER_POLL, KIND_INNER_THREAD_REPLY,
};
use nostrblue_shared_ui::components::{
    Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle, UserAvatar,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use super::marmot_markdown_view::{MarmotMarkdownView, extract_mention_p_tags};
use super::media_attachment::MarmotMediaAttachmentView;
use super::message_index::{
    GroupMessageIndex, build_nip22_thread_reply_tags, extract_imeta_attachments,
    format_message_time, withholds_peer_remote_fetches,
};
use super::poll_card::MarmotPollCard;

#[component]
pub fn ThreadDrawerSheet(
    open: bool,
    group_id: String,
    root_message: Option<DecryptedMarmotMessage>,
    replies: Vec<DecryptedMarmotMessage>,
    index: Memo<Arc<GroupMessageIndex>>,
    our_pubkey_hex: String,
    #[props(default = false)] is_disbanded: bool,
    #[props(default = false)] withhold_remote: bool,
    #[props(default = false)] link_previews_enabled: bool,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let (_, blocked_users_sig, _) = use_mute_block_cache();
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    let blocked_users = blocked_users_sig.read().clone();
    let mut draft = use_signal(String::new);
    let sending = use_signal(|| false);
    let mut last_root_id = use_signal(|| {
        root_message
            .as_ref()
            .map(|r| r.event_id.clone())
            .unwrap_or_default()
    });

    let cur_root_id = root_message
        .as_ref()
        .map(|r| r.event_id.clone())
        .unwrap_or_default();
    use_effect(use_reactive(&cur_root_id, move |rid| {
        if *last_root_id.peek() != rid {
            last_root_id.set(rid);
            draft.set(String::new());
        }
    }));

    let idx_arc = index.read().clone();
    let root_clone = root_message.clone();
    let last_parent = replies.last().cloned().or_else(|| root_message.clone());

    let send_reply = {
        let gid = group_id.clone();
        let root_opt = root_clone.clone();
        let parent_opt = last_parent.clone();
        move || {
            let mut draft = draft;
            let mut sending = sending;
            let text = draft.peek().trim().to_string();
            if is_disbanded || text.is_empty() || *sending.peek() {
                return;
            }
            let (Some(root), Some(parent)) = (root_opt.clone(), parent_opt.clone()) else {
                return;
            };
            let gid = gid.clone();
            let toast = toast;
            sending.set(true);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    sending.set(false);
                    return;
                };
                let mention_pks: Vec<String> = extract_mention_p_tags(&text)
                    .into_iter()
                    .filter_map(|t| t.get(1).cloned())
                    .collect();
                let tags = build_nip22_thread_reply_tags(&root, &parent, &mention_pks);
                match port
                    .send_group_rumor(gid, KIND_INNER_THREAD_REPLY, text, tags)
                    .await
                {
                    Ok(_) => draft.set(String::new()),
                    Err(e) => toast.error(format!("Thread reply failed: {e}"), ToastOptions::new()),
                }
                sending.set(false);
            });
        }
    };

    let render_entry = |msg: &DecryptedMarmotMessage, is_root: bool| -> Element {
        let row_withhold = withholds_peer_remote_fetches(
            withhold_remote,
            &msg.sender_pubkey_hex,
            blocked_users.as_deref(),
            is_auth,
        );
        let profile = profiles::get_cached_profile_tracked(&msg.sender_pubkey_hex);
        let name = profile
            .as_ref()
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| truncate_pubkey(&msg.sender_pubkey_hex));
        let pic = if row_withhold {
            None
        } else {
            profile.as_ref().and_then(|p| p.picture.clone())
        };
        let key_lower = msg.event_id.to_ascii_lowercase();
        let is_deleted = idx_arc.deletions.contains_key(&key_lower);
        let body = idx_arc.effective_content(msg).unwrap_or("Message deleted");
        let attachments = if is_deleted {
            Vec::new()
        } else {
            extract_imeta_attachments(&msg.tags)
        };
        let reactions = idx_arc.reactions.get(&key_lower).cloned().unwrap_or_default();
        let time_str = format_message_time(msg.created_at);
        let card_cls = if is_root {
            "rounded-xl border border-border bg-muted/40 p-3 space-y-2"
        } else {
            "rounded-xl border border-border/70 bg-card p-3 space-y-2"
        };

        rsx! {
            div { class: "{card_cls}",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        UserAvatar {
                            picture: pic,
                            name: name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: (!row_withhold).then(|| msg.sender_pubkey_hex.clone()),
                        }
                        span { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                    }
                    if !time_str.is_empty() {
                        span { class: "text-[10px] text-muted-foreground shrink-0", "{time_str}" }
                    }
                }
                if !is_deleted && msg.kind == KIND_INNER_POLL {
                    MarmotPollCard {
                        group_id: group_id.clone(),
                        message: msg.clone(),
                        votes: idx_arc.poll_votes.get(&key_lower).cloned().unwrap_or_default(),
                        our_pubkey_hex: our_pubkey_hex.clone(),
                        current_revision: idx_arc.latest_poll_vote_revision(&key_lower, &our_pubkey_hex),
                        is_disbanded,
                    }
                } else if is_deleted {
                    p { class: "text-xs italic text-muted-foreground", "{body}" }
                } else if !body.trim().is_empty() {
                    MarmotMarkdownView {
                        body: body.to_string(),
                        is_own: false,
                        sender_pubkey_hex: msg.sender_pubkey_hex.clone(),
                        withhold_remote: row_withhold,
                        link_previews_enabled,
                    }
                }
                if !attachments.is_empty() {
                    div { class: "space-y-1.5",
                        for (i, att) in attachments.into_iter().enumerate() {
                            MarmotMediaAttachmentView {
                                key: "th-att-{msg.event_id}-{i}-{att.ciphertext_sha256}",
                                group_id: group_id.clone(),
                                attachment: att,
                                withhold_remote: row_withhold,
                            }
                        }
                    }
                }
                if !reactions.is_empty() {
                    div { class: "flex flex-wrap gap-1 pt-0.5",
                        for (ri, r) in reactions.iter().enumerate() {
                            span {
                                key: "th-rxn-{ri}-{r.event_id}",
                                class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-muted/70 border border-border/60 text-[11px]",
                                if r.emoji == "+" { "👍" } else { "{r.emoji}" }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        Sheet {
            open: Some(open),
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent { side: SheetSide::Right, class: Some("w-full sm:max-w-md flex flex-col".to_string()),
                SheetHeader {
                    SheetTitle { "Thread ({replies.len()})" }
                }
                div { class: "flex-1 min-h-0 overflow-y-auto p-4 space-y-3 scrollbar-minimal",
                    if let Some(ref root) = root_message {
                        {render_entry(root, true)}
                    }

                    if replies.is_empty() {
                        p { class: "text-xs text-muted-foreground text-center py-6",
                            "No replies in this thread yet."
                        }
                    } else {
                        for rep in &replies {
                            div { key: "thread-msg-{rep.event_id}",
                                {render_entry(rep, false)}
                            }
                        }
                    }
                }
                if !is_disbanded {
                    div { class: "p-3 border-t border-border flex items-end gap-2 bg-background",
                        textarea {
                            rows: "2",
                            placeholder: "Reply in thread…",
                            value: "{draft}",
                            class: "flex-1 resize-none rounded-xl border border-border bg-card px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            oninput: move |e| draft.set(e.value()),
                            onkeydown: {
                                let send_key = send_reply.clone();
                                move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter && !e.modifiers().shift() {
                                        e.prevent_default();
                                        send_key();
                                    }
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            disabled: draft.read().trim().is_empty() || *sending.read(),
                            class: "p-2.5 rounded-xl bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 transition cursor-pointer shrink-0",
                            onclick: move |_| send_reply(),
                            if *sending.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            } else {
                                SendIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            }
        }
    }
}
