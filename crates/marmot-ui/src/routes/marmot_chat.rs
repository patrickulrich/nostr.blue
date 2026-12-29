//! Marmot / MLS encrypted conversation workspace (`MarmotChatWorkspace`),
//! standalone route (`/marmot/:group_id`), and embedded `/dms` wrapper
//! (`MarmotChatEmbedded`).

use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostrblue_core::hooks::{FileSpec, PickedFile, use_file_picker};
use nostrblue_core::lifecycle::{
    ACTIVE_MLS_GROUP, MARMOT_GROUPS, MARMOT_MESSAGES, marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::entity_store::EntityStoreExt;
use nostrblue_core::stores::{auth_store, profiles};
use nostrblue_icons::{
    AlertTriangleIcon, ArrowLeftIcon, ClockIcon, CodeBracketIcon, CommentIcon, EditIcon, FlagIcon,
    ImageAltIcon, InfoIcon, LockIcon, PollIcon, SendIcon, ShieldIcon, SpinnerIcon, TrashIcon,
    XIcon,
};
use nostrblue_platform::timestamp::now_secs;
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, GroupLifecycle, KIND_INNER_ADMIN_REMOVE, KIND_INNER_REVIEW,
    KIND_INNER_POLL, KIND_INNER_REPORT, KIND_INNER_SYSTEM, KIND_INNER_THREAD_REPLY,
};
use nostrblue_shared_ui::components::chat_timeline::{
    ChatDateDivider, ChatTimeline, format_chat_day_label,
};
use nostrblue_shared_ui::components::{
    EmojiPicker, Modal, ModalSize, Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle,
    UserAvatar,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use crate::components::event_inspector_modal::{
    EditHistoryModal, EventInspectorModal, ReactionDetailsModal,
};
use crate::components::group_avatar::MarmotGroupAvatar;
use crate::components::media_attachment::MarmotMediaAttachmentView;
use crate::components::message_index::{
    DeletionSource, GroupMessageIndex, ReactionEntry, extract_imeta_attachments, format_retention_label,
    format_system_row, is_known_inner_kind, quote_event_id, reply_to_event_id,
    resolve_group_display_title, resolve_thread_root_id,
};
use crate::components::poll_card::{CreatePollModal, MarmotPollCard};
use crate::components::thread_sheet::ThreadDrawerSheet;
use crate::routes::marmot_home::MarmotHome;

const MARMOT_MEDIA_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: MAX_ENCRYPTED_MEDIA_BYTES,
};

const QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "🔥", "👀"];

/// Route `/marmot/:group_id`:
/// Delegates directly to `MarmotHome { initial_group_id: Some(group_id) }` so
/// `ChatListDetailShell` mounts a single `MarmotChatWorkspace` instance across
/// both mobile (`< md` full-screen detail with Back) and desktop (`md:`+ split).
#[component]
pub fn MarmotChat(group_id: String) -> Element {
    rsx! {
        MarmotHome { initial_group_id: Some(group_id) }
    }
}

/// Embedded Marmot chat workspace mounted inside `/dms` via `MARMOT_LOADER`.
#[component]
pub fn MarmotChatEmbedded(group_id: String) -> Element {
    let nav = use_navigator();
    rsx! {
        MarmotChatWorkspace {
            group_id,
            embedded: true,
            on_back: move |_| {
                let _ = nav.push(route_paths::dms());
            },
        }
    }
}

/// Reusable Marmot MLS conversation pane used by `/marmot`, `/marmot/:group_id`,
/// and `/dms`.
#[component]
pub fn MarmotChatWorkspace(
    group_id: String,
    #[props(default = false)] embedded: bool,
    #[props(default)] on_back: Option<EventHandler<()>>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let our_pk = auth.pubkey.clone().unwrap_or_default().to_ascii_lowercase();

    let gid_lower = group_id.to_ascii_lowercase();
    let room_key = format!("mls:{gid_lower}");

    // Composer & interaction state (defensively reset on group_id change).
    let mut draft = use_signal(|| {
        marmot_ui_port()
            .map(|p| p.get_draft_peek(&room_key))
            .unwrap_or_default()
    });
    let sending = use_signal(|| false);
    let uploading_media = use_signal(|| false);
    let mut drag_over = use_signal(|| false);
    let mut reply_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut edit_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut visible_limit = use_signal(|| 100usize);

    // Auxiliary overlays
    let mut show_poll_modal = use_signal(|| false);
    let mut show_mod_sheet = use_signal(|| false);
    let mut thread_root_id: Signal<Option<String>> = use_signal(|| None);
    let mut inspector_target: Signal<Option<(DecryptedMarmotMessage, bool)>> = use_signal(|| None);
    let mut edit_history_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut reaction_details_target: Signal<Option<Vec<ReactionEntry>>> = use_signal(|| None);
    let mut delete_confirm_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut report_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut report_reason = use_signal(String::new);

    // Track ACTIVE_MLS_GROUP & mark room read on open / group switch.
    let gid_for_active = gid_lower.clone();
    let rk_for_effect = room_key.clone();
    use_effect(use_reactive(&gid_for_active, move |gid| {
        *ACTIVE_MLS_GROUP.write() = Some(gid.clone());
        reply_target.set(None);
        edit_target.set(None);
        visible_limit.set(100);
        if let Some(port) = marmot_ui_port() {
            port.mark_group_read(&gid);
            draft.set(port.get_draft_peek(&rk_for_effect));
        }
    }));
    let gid_for_drop = gid_lower.clone();
    use_drop(move || {
        if ACTIVE_MLS_GROUP.peek().as_deref() == Some(gid_for_drop.as_str()) {
            *ACTIVE_MLS_GROUP.write() = None;
        }
    });

    let group_opt = MARMOT_GROUPS
        .read()
        .iter()
        .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&gid_lower))
        .cloned();

    let Some(group) = group_opt else {
        return rsx! {
            div { class: "flex-1 flex flex-col items-center justify-center p-6 text-center space-y-3",
                LockIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                p { class: "text-sm font-semibold text-foreground", "Encrypted group not found" }
                p { class: "text-xs text-muted-foreground max-w-xs",
                    "This MLS group may have been left, deleted, or is still syncing."
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                    onclick: move |_| {
                        if let Some(cb) = on_back {
                            cb.call(());
                        } else {
                            let _ = nav.push(route_paths::marmot());
                        }
                    },
                    "Back"
                }
            }
        };
    };

    let canonical_gid = group.mls_group_id_hex.clone();
    let raw_messages = MARMOT_MESSAGES
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or_default();

    let index = GroupMessageIndex::build(&raw_messages, now_secs());
    let total_visible = index.visible.len();
    let lim = *visible_limit.read();
    let start_idx = total_visible.saturating_sub(lim);
    let page_messages = index.visible[start_idx..].to_vec();
    let has_more = start_idx > 0;

    let display_title = resolve_group_display_title(&group, &our_pk);
    let is_admin = !our_pk.is_empty()
        && group
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&our_pk));
    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded || group.is_removed;
    let pending_reports_count = index.active_reports.len();

    // Shared encrypted file uploader closure (for file picker, drag-and-drop, and web paste).
    let upload_file = {
        let gid = canonical_gid.clone();
        let reply_sig = reply_target;
        move |file: PickedFile| {
            let mut uploading_media = uploading_media;
            let mut draft = draft;
            let mut reply_target = reply_target;
            if *uploading_media.peek() || is_disbanded {
                return;
            }
            let gid = gid.clone();
            let reply_id = reply_sig.peek().as_ref().map(|m| m.event_id.clone());
            let caption = draft.peek().trim().to_string();
            let toast = toast;
            uploading_media.set(true);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    uploading_media.set(false);
                    return;
                };
                match port
                    .send_group_media(gid, file.bytes, file.mime_type, file.name, caption, reply_id)
                    .await
                {
                    Ok(_) => {
                        draft.set(String::new());
                        reply_target.set(None);
                    }
                    Err(e) => {
                        toast.error(format!("Encrypted upload failed: {e}"), ToastOptions::new());
                    }
                }
                uploading_media.set(false);
            });
        }
    };

    let file_picker = use_file_picker();
    let on_media_picked = {
        let upload_for_picker = upload_file.clone();
        move |res: Result<PickedFile, String>| match res {
            Ok(picked) => upload_for_picker(picked),
            Err(err) => {
                if !err.to_ascii_lowercase().contains("cancel") {
                    toast.error(err, ToastOptions::new());
                }
            }
        }
    };
    let on_media_picked_input = on_media_picked.clone();

    let send_text = {
        let gid = canonical_gid.clone();
        let rk = room_key.clone();
        move || {
            let mut sending = sending;
            let mut draft = draft;
            let mut edit_target = edit_target;
            let mut reply_target = reply_target;
            let text = draft.peek().trim().to_string();
            if text.is_empty() || *sending.peek() || is_disbanded {
                return;
            }
            let editing = edit_target.peek().clone();
            let replying = reply_target.peek().clone();
            let gid = gid.clone();
            let rk = rk.clone();
            let toast = toast;
            sending.set(true);
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    sending.set(false);
                    return;
                };
                let res = if let Some(orig) = editing {
                    port.send_group_message_edit(gid, orig.event_id, text).await
                } else {
                    let reply_id = replying.map(|m| m.event_id);
                    port.send_group_message(gid, text, reply_id).await
                };
                match res {
                    Ok(_) => {
                        draft.set(String::new());
                        reply_target.set(None);
                        edit_target.set(None);
                        port.set_draft(&rk, String::new());
                    }
                    Err(e) => {
                        toast.error(format!("Send failed: {e}"), ToastOptions::new());
                    }
                }
                sending.set(false);
            });
        }
    };

    // Modals open signals synced to their Option targets
    let inspector_open = use_signal(|| false);
    let mut inspector_open_sig = inspector_open;
    let edit_hist_open = use_signal(|| false);
    let mut edit_hist_open_sig = edit_hist_open;
    let rxn_open = use_signal(|| false);
    let mut rxn_open_sig = rxn_open;
    let del_open = use_signal(|| false);
    let mut del_open_sig = del_open;
    let rep_open = use_signal(|| false);
    let mut rep_open_sig = rep_open;
    let thread_open = use_signal(|| false);
    let mut thread_open_sig = thread_open;

    use_effect(move || {
        inspector_open_sig.set(inspector_target.read().is_some());
    });
    use_effect(move || {
        edit_hist_open_sig.set(edit_history_target.read().is_some());
    });
    use_effect(move || {
        rxn_open_sig.set(reaction_details_target.read().is_some());
    });
    use_effect(move || {
        del_open_sig.set(delete_confirm_target.read().is_some());
    });
    use_effect(move || {
        rep_open_sig.set(report_target.read().is_some());
    });
    use_effect(move || {
        thread_open_sig.set(thread_root_id.read().is_some());
    });

    let upload_for_drop = upload_file.clone();
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    let upload_for_paste = upload_file;

    rsx! {
        div {
            class: if *drag_over.read() {
                "flex-1 min-h-0 flex flex-col bg-background ring-2 ring-inset ring-primary/50"
            } else {
                "flex-1 min-h-0 flex flex-col bg-background"
            },
            ondragover: move |e| {
                e.prevent_default();
                if !*drag_over.peek() {
                    drag_over.set(true);
                }
            },
            ondragleave: move |_| drag_over.set(false),
            ondrop: move |e: Event<DragData>| {
                e.prevent_default();
                drag_over.set(false);
                if is_disbanded {
                    return;
                }
                let files = e.files();
                if let Some(file) = files.into_iter().next() {
                    let upload = upload_for_drop.clone();
                    spawn(async move {
                        if let Ok(bytes) = file.read_bytes().await {
                            let name = file.name();
                            let mime = file
                                .content_type()
                                .unwrap_or_else(|| "application/octet-stream".to_string());
                            if bytes.len() <= MAX_ENCRYPTED_MEDIA_BYTES {
                                upload(PickedFile {
                                    name,
                                    bytes: bytes.to_vec(),
                                    mime_type: mime,
                                });
                            }
                        }
                    });
                }
            },

            // Conversation header
            div { class: "h-[52px] px-3 sm:px-4 border-b border-border/70 bg-background/85 backdrop-blur-md flex items-center justify-between gap-2 shrink-0",
                div { class: "flex items-center gap-2.5 min-w-0",
                    if let Some(back_cb) = on_back {
                        button {
                            r#type: "button",
                            aria_label: "Back",
                            class: "md:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground cursor-pointer shrink-0",
                            onclick: move |_| back_cb.call(()),
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    MarmotGroupAvatar {
                        group: group.clone(),
                        our_pubkey_hex: our_pk.clone(),
                        size_class: "w-9 h-9".to_string(),
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-1.5",
                            h2 { class: "text-sm font-bold text-foreground truncate", "{display_title}" }
                            if group.is_post_quantum {
                                span {
                                    title: "Post-Quantum MLS ciphersuite 0x0020 (X-Wing + ML-DSA-44)",
                                    class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold shrink-0",
                                    ShieldIcon { class: "w-3 h-3".to_string() }
                                    "PQ"
                                }
                            }
                            if group.retention_secs > 0 {
                                span {
                                    title: "Disappearing messages active",
                                    class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold shrink-0",
                                    ClockIcon { class: "w-3 h-3".to_string() }
                                    "{format_retention_label(group.retention_secs)}"
                                }
                            }
                        }
                        p { class: "text-[11px] text-muted-foreground truncate",
                            "{group.members.len()} "
                            if group.members.len() == 1 { "member" } else { "members" }
                            " · Epoch {group.epoch}"
                        }
                    }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    if is_admin && pending_reports_count > 0 {
                        button {
                            r#type: "button",
                            title: "Moderation queue",
                            class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-xl bg-amber-500/12 text-amber-600 dark:text-amber-400 hover:bg-amber-500/20 text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| show_mod_sheet.set(true),
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            "{pending_reports_count}"
                        }
                    }
                    Link {
                        to: route_paths::marmot_group_info(&canonical_gid),
                        title: "Group Info & MLS Diagnostics",
                        class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition",
                        InfoIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            // Disbanded / quarantined status banner
            if is_disbanded {
                div { class: "px-4 py-2.5 bg-destructive/10 border-b border-destructive/30 text-xs text-destructive flex items-center gap-2 shrink-0",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span {
                        if group.lifecycle == GroupLifecycle::Disbanded {
                            "This group was disbanded by an admin. History remains readable locally, and sending is disabled."
                        } else {
                            "You are no longer an active member of this group. History remains readable locally."
                        }
                    }
                }
            } else if let Some(ref reason) = group.quarantined_reason {
                div { class: "px-4 py-2 bg-amber-500/12 border-b border-amber-500/30 text-xs text-amber-700 dark:text-amber-300 flex items-center gap-2 shrink-0",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "MLS sync warning: {reason}" }
                }
            }

            // Message timeline
            ChatTimeline {
                container_id: format!("marmot-timeline-{gid_lower}"),
                room_key: format!("marmot:{gid_lower}"),
                message_count: page_messages.len(),
                has_more,
                on_load_older: Some(EventHandler::new(move |_| {
                    visible_limit.with_mut(|n| *n = n.saturating_add(100));
                })),
                empty_title: "End-to-end encrypted".to_string(),
                empty_subtitle: "Messages, media, polls, and reactions here are protected by MLS forward secrecy.".to_string(),

                {
                    let mut last_day: Option<String> = None;
                    rsx! {
                        for msg in page_messages {
                            {
                                let day_label = format_chat_day_label(msg.created_at);
                                let show_divider = last_day.as_deref() != Some(day_label.as_str());
                                last_day = Some(day_label.clone());
                                let is_mine = !our_pk.is_empty()
                                    && msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
                                let del_rec = index.deletions.get(&msg.event_id).cloned();
                                let edits_list = index.edits.get(&msg.event_id).cloned().unwrap_or_default();
                                let rxns = index.reactions.get(&msg.event_id).cloned().unwrap_or_default();
                                let thread_count = index
                                    .thread_replies
                                    .get(&msg.event_id)
                                    .map(|v| v.len())
                                    .unwrap_or(0);
                                let reply_preview = reply_to_event_id(&msg)
                                    .map(|tid| index.safe_quote_preview(&tid));
                                let quote_preview = quote_event_id(&msg)
                                    .map(|qid| index.safe_quote_preview(&qid));
                                let effective_text = index
                                    .effective_content(&msg)
                                    .map(str::to_string);
                                let poll_votes = if msg.kind == KIND_INNER_POLL {
                                    index.poll_votes.get(&msg.event_id).cloned().unwrap_or_default()
                                } else {
                                    std::collections::HashMap::new()
                                };
                                let thread_root_for_msg = if msg.kind == KIND_INNER_THREAD_REPLY {
                                    resolve_thread_root_id(&msg, &index.by_id)
                                        .unwrap_or_else(|| msg.event_id.clone())
                                } else {
                                    msg.event_id.clone()
                                };
                                let msg_for_reply = msg.clone();
                                let msg_for_edit = msg.clone();
                                let msg_for_del = msg.clone();
                                let msg_for_rep = msg.clone();
                                let msg_for_insp = msg.clone();
                                let msg_for_hist = msg.clone();
                                let rxns_for_modal = rxns.clone();
                                let is_deleted = del_rec.is_some();
                                let edit_prefill = effective_text.clone();

                                rsx! {
                                    div { key: "m-msg-{msg.event_id}",
                                        if show_divider {
                                            ChatDateDivider { label: day_label }
                                        }
                                        if msg.kind == KIND_INNER_SYSTEM {
                                            div { class: "flex justify-center py-1.5",
                                                span { class: "px-3 py-1 rounded-full bg-muted/70 border border-border/50 text-[11px] text-muted-foreground text-center",
                                                    "{format_system_row(&msg)}"
                                                }
                                            }
                                        } else {
                                            MarmotMessageRow {
                                                group_id: canonical_gid.clone(),
                                                message: msg,
                                                our_pubkey_hex: our_pk.clone(),
                                                is_mine,
                                                is_admin,
                                                is_disbanded,
                                                effective_text,
                                                deletion: del_rec,
                                                edited: !edits_list.is_empty(),
                                                reactions: rxns,
                                                thread_count,
                                                reply_preview,
                                                quote_preview,
                                                poll_votes,
                                                on_reply: move |_| {
                                                    edit_target.set(None);
                                                    reply_target.set(Some(msg_for_reply.clone()));
                                                },
                                                on_open_thread: move |_| {
                                                    thread_root_id.set(Some(thread_root_for_msg.clone()));
                                                },
                                                on_edit: move |_| {
                                                    reply_target.set(None);
                                                    draft.set(
                                                        edit_prefill
                                                            .clone()
                                                            .unwrap_or_else(|| msg_for_edit.content.clone()),
                                                    );
                                                    edit_target.set(Some(msg_for_edit.clone()));
                                                },
                                                on_delete: move |_| {
                                                    delete_confirm_target.set(Some(msg_for_del.clone()));
                                                },
                                                on_report: move |_| {
                                                    report_reason.set(String::new());
                                                    report_target.set(Some(msg_for_rep.clone()));
                                                },
                                                on_inspect: move |_| {
                                                    inspector_target.set(Some((msg_for_insp.clone(), is_deleted)));
                                                },
                                                on_open_edit_history: move |_| {
                                                    edit_history_target.set(Some(msg_for_hist.clone()));
                                                },
                                                on_open_reactions: move |_| {
                                                    reaction_details_target.set(Some(rxns_for_modal.clone()));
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

            // Composer bar
            if !is_disbanded {
                div { class: "border-t border-border/70 bg-background/95 p-2.5 sm:p-3 space-y-2 shrink-0",
                    // Reply or Edit context banner
                    if edit_target.read().is_some() {
                        div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs",
                            span { class: "font-medium text-amber-700 dark:text-amber-300 truncate",
                                "Editing message"
                            }
                            button {
                                r#type: "button",
                                class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    edit_target.set(None);
                                    draft.set(String::new());
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    } else if let Some(ref rep) = *reply_target.read() {
                        {
                            let (_, preview) = index.safe_quote_preview(&rep.event_id);
                            rsx! {
                                div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-muted/60 border border-border/60 text-xs",
                                    span { class: "text-muted-foreground truncate",
                                        "Replying to: {preview}"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "text-muted-foreground hover:text-foreground cursor-pointer shrink-0",
                                        onclick: move |_| reply_target.set(None),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }

                    // Hidden cross-platform file picker input
                    input {
                        r#type: "file",
                        id: "{file_picker.input_id()}",
                        accept: MARMOT_MEDIA_SPEC.accept,
                        class: "hidden",
                        onchange: move |_| file_picker.take_input(MARMOT_MEDIA_SPEC, on_media_picked_input.clone()),
                    }

                    div { class: "flex items-end gap-1.5 sm:gap-2",
                        button {
                            r#type: "button",
                            title: "Send encrypted file or image",
                            disabled: *uploading_media.read(),
                            class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50 shrink-0",
                            onclick: move |_| file_picker.pick(MARMOT_MEDIA_SPEC, on_media_picked.clone()),
                            if *uploading_media.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            } else {
                                ImageAltIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "Create encrypted poll",
                            class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| show_poll_modal.set(true),
                            PollIcon { class: "w-4 h-4".to_string() }
                        }
                        EmojiPicker {
                            icon_only: true,
                            on_emoji_selected: move |sel| {
                                let ins = match sel {
                                    nostrblue_core::utils::custom_emoji::EmojiSelection::Native { emoji } => emoji,
                                    nostrblue_core::utils::custom_emoji::EmojiSelection::Custom { shortcode, .. } => format!(":{shortcode}:"),
                                };
                                let mut cur = draft.peek().clone();
                                cur.push_str(&ins);
                                draft.set(cur);
                            },
                        }
                        textarea {
                            rows: "1",
                            placeholder: "Write an encrypted message…",
                            value: "{draft}",
                            class: "flex-1 min-h-[40px] max-h-36 resize-y rounded-xl border border-border bg-card px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            oninput: {
                                let rk = room_key.clone();
                                move |e| {
                                    let val = e.value();
                                    draft.set(val.clone());
                                    if let Some(port) = marmot_ui_port() {
                                        port.set_draft(&rk, val);
                                    }
                                }
                            },
                            onkeydown: {
                                let send_enter = send_text.clone();
                                move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter && !e.modifiers().shift() {
                                        e.prevent_default();
                                        send_enter();
                                    }
                                }
                            },
                            onpaste: move |e: Event<ClipboardData>| {
                                #[cfg(all(feature = "web", target_arch = "wasm32"))]
                                {
                                    if let Some(raw) = e.data().downcast::<web_sys::ClipboardEvent>()
                                        && let Some(dt) = raw.clipboard_data()
                                        && let Some(files) = dt.files()
                                        && files.length() > 0
                                        && let Some(file) = files.get(0)
                                    {
                                        e.prevent_default();
                                        let name = if file.name().is_empty() {
                                            "pasted-image.png".to_string()
                                        } else {
                                            file.name()
                                        };
                                        let mime = if file.type_().is_empty() {
                                            "image/png".to_string()
                                        } else {
                                            file.type_()
                                        };
                                        let upload = upload_for_paste.clone();
                                        spawn(async move {
                                            if let Ok(buf) = wasm_bindgen_futures::JsFuture::from(
                                                file.array_buffer(),
                                            )
                                            .await
                                            {
                                                let arr = js_sys::Uint8Array::new(&buf);
                                                let mut bytes = vec![0u8; arr.length() as usize];
                                                arr.copy_to(&mut bytes);
                                                if !bytes.is_empty()
                                                    && bytes.len() <= MAX_ENCRYPTED_MEDIA_BYTES
                                                {
                                                    upload(PickedFile {
                                                        name,
                                                        bytes,
                                                        mime_type: mime,
                                                    });
                                                }
                                            }
                                        });
                                    }
                                }
                                #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
                                {
                                    let _ = e;
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            aria_label: "Send message",
                            disabled: draft.read().trim().is_empty() || *sending.read(),
                            class: "p-2.5 rounded-xl bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 transition cursor-pointer shrink-0",
                            onclick: move |_| send_text(),
                            if *sending.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            } else {
                                SendIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            }

            // Overlays: Poll Creator, Event Inspector, Edit History, Reaction Details, Thread Drawer, Delete Dialog, Report Dialog, Admin Mod Queue
            CreatePollModal {
                open: show_poll_modal,
                group_id: canonical_gid.clone(),
                on_close: move |_| show_poll_modal.set(false),
            }

            EventInspectorModal {
                open: inspector_open,
                message: inspector_target.read().as_ref().map(|(m, _)| m.clone()),
                is_deleted: inspector_target.read().as_ref().is_some_and(|(_, d)| *d),
                on_close: move |_| inspector_target.set(None),
            }

            {
                let hist_msg = edit_history_target.read().clone();
                let edits_for_hist = hist_msg
                    .as_ref()
                    .and_then(|m| index.edits.get(&m.event_id).cloned())
                    .unwrap_or_default();
                rsx! {
                    EditHistoryModal {
                        open: edit_hist_open,
                        original_content: hist_msg.as_ref().map(|m| m.content.clone()).unwrap_or_default(),
                        original_ts: hist_msg.as_ref().map(|m| m.created_at).unwrap_or(0),
                        edits: edits_for_hist,
                        on_close: move |_| edit_history_target.set(None),
                    }
                }
            }

            ReactionDetailsModal {
                open: rxn_open,
                reactions: reaction_details_target.read().clone().unwrap_or_default(),
                on_close: move |_| reaction_details_target.set(None),
            }

            {
                let t_root_id = thread_root_id.read().clone();
                let root_msg = t_root_id
                    .as_ref()
                    .and_then(|id| index.by_id.get(id).cloned());
                let t_replies = t_root_id
                    .as_ref()
                    .and_then(|id| index.thread_replies.get(id).cloned())
                    .unwrap_or_default();
                rsx! {
                    ThreadDrawerSheet {
                        open: thread_open,
                        group_id: canonical_gid.clone(),
                        root_message: root_msg,
                        replies: t_replies,
                        index: index.clone(),
                        on_close: move |_| thread_root_id.set(None),
                    }
                }
            }

            // Delete for everyone vs Delete for me dialog
            Modal {
                open: del_open,
                on_close: Some(EventHandler::new(move |_| delete_confirm_target.set(None))),
                title: Some("Delete Message".to_string()),
                size: Some(ModalSize::Sm),
                if let Some(target_msg) = delete_confirm_target.read().clone() {
                    {
                        let can_delete_for_all =
                            target_msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk) || is_admin;
                        let is_own = target_msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
                        let gid_all = canonical_gid.clone();
                        let gid_me = canonical_gid.clone();
                        let tid_all = target_msg.event_id.clone();
                        let tid_me = target_msg.event_id.clone();
                        rsx! {
                            div { class: "p-4 space-y-3",
                                p { class: "text-xs text-muted-foreground",
                                    "Choose whether to retract this message for all group members or remove it only on this device."
                                }
                                div { class: "flex flex-col gap-2",
                                    if can_delete_for_all {
                                        button {
                                            r#type: "button",
                                            class: "w-full py-2 px-3 rounded-xl bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 transition cursor-pointer",
                                            onclick: move |_| {
                                                let gid = gid_all.clone();
                                                let tid = tid_all.clone();
                                                let toast = toast;
                                                delete_confirm_target.set(None);
                                                spawn(async move {
                                                    if let Some(port) = marmot_ui_port() {
                                                        let res = if is_own {
                                                            port.send_group_message_delete(gid, tid, None).await
                                                        } else {
                                                            port.send_group_rumor(
                                                                gid,
                                                                KIND_INNER_ADMIN_REMOVE,
                                                                "Removed by admin".to_string(),
                                                                vec![vec!["e".to_string(), tid]],
                                                            )
                                                            .await
                                                        };
                                                        if let Err(e) = res {
                                                            toast.error(format!("Delete failed: {e}"), ToastOptions::new());
                                                        }
                                                    }
                                                });
                                            },
                                            if is_own { "Delete for everyone" } else { "Remove for everyone (Admin)" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full py-2 px-3 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let gid = gid_me.clone();
                                            let tid = tid_me.clone();
                                            delete_confirm_target.set(None);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    let _ = port.delete_group_message_local(gid, tid).await;
                                                }
                                            });
                                        },
                                        "Delete for me only"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full py-2 px-3 rounded-xl text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                        onclick: move |_| delete_confirm_target.set(None),
                                        "Cancel"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // In-group report modal (`kind 1984`)
            Modal {
                open: rep_open,
                on_close: Some(EventHandler::new(move |_| report_target.set(None))),
                title: Some("Report Message to Group Admins".to_string()),
                size: Some(ModalSize::Sm),
                div { class: "p-4 space-y-3",
                    p { class: "text-xs text-muted-foreground",
                        "Reports stay end-to-end encrypted inside this MLS group and are reviewed by group admins."
                    }
                    textarea {
                        rows: "3",
                        placeholder: "Reason (spam, abuse, off-topic…)",
                        value: "{report_reason}",
                        class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        oninput: move |e| report_reason.set(e.value()),
                    }
                    div { class: "flex justify-end gap-2",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-xl border border-border text-xs font-medium text-foreground cursor-pointer",
                            onclick: move |_| report_target.set(None),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 rounded-xl bg-destructive text-destructive-foreground text-xs font-semibold cursor-pointer",
                            onclick: {
                                let gid = canonical_gid.clone();
                                move |_| {
                                    let Some(target) = report_target.peek().clone() else {
                                        return;
                                    };
                                    let reason = report_reason.peek().trim().to_string();
                                    let gid = gid.clone();
                                    let toast = toast;
                                    report_target.set(None);
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            let tags = vec![
                                                vec!["e".to_string(), target.event_id, "other".to_string()],
                                                vec!["p".to_string(), target.sender_pubkey_hex],
                                            ];
                                            match port
                                                .send_group_rumor(gid, KIND_INNER_REPORT, reason, tags)
                                                .await
                                            {
                                                Ok(_) => toast.success(
                                                    "Report submitted to group admins".to_string(),
                                                    ToastOptions::new(),
                                                ),
                                                Err(e) => toast.error(
                                                    format!("Report failed: {e}"),
                                                    ToastOptions::new(),
                                                ),
                                            }
                                        }
                                    });
                                }
                            },
                            "Submit Report"
                        }
                    }
                }
            }

            // Admin Moderation Queue Sheet (`kind 1984` -> dismiss `1985` / admin remove `4891`)
            if is_admin {
                Sheet {
                    open: Some(*show_mod_sheet.read()),
                    on_open_change: move |next| show_mod_sheet.set(next),
                    SheetContent { side: SheetSide::Right, class: Some("w-full sm:max-w-md flex flex-col".to_string()),
                        SheetHeader {
                            SheetTitle { "Moderation Queue ({pending_reports_count})" }
                        }
                        div { class: "flex-1 min-h-0 overflow-y-auto p-4 space-y-3 scrollbar-minimal",
                            if index.active_reports.is_empty() {
                                p { class: "text-xs text-muted-foreground text-center py-8",
                                    "No open reports in this group."
                                }
                            } else {
                                for rep in index.active_reports.clone() {
                                    {
                                        let (_, target_preview) = index.safe_quote_preview(&rep.target_event_id);
                                        let gid_dismiss = canonical_gid.clone();
                                        let gid_remove = canonical_gid.clone();
                                        let rep_id_dismiss = rep.report_event_id.clone();
                                        let rep_id_remove = rep.report_event_id.clone();
                                        let target_id_remove = rep.target_event_id.clone();
                                        rsx! {
                                            div {
                                                key: "mod-rep-{rep.report_event_id}",
                                                class: "rounded-xl border border-border bg-card p-3 space-y-2",
                                                div { class: "text-[11px] text-muted-foreground",
                                                    "Reason: {rep.reason}"
                                                }
                                                div { class: "rounded-lg bg-muted/60 px-2.5 py-1.5 text-xs text-foreground line-clamp-3",
                                                    "{target_preview}"
                                                }
                                                div { class: "flex items-center gap-2 pt-1",
                                                    button {
                                                        r#type: "button",
                                                        class: "flex-1 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let gid = gid_remove.clone();
                                                            let tid = target_id_remove.clone();
                                                            let rid = rep_id_remove.clone();
                                                            let toast = toast;
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    let _ = port
                                                                        .send_group_rumor(
                                                                            gid.clone(),
                                                                            KIND_INNER_ADMIN_REMOVE,
                                                                            "Removed by admin".to_string(),
                                                                            vec![vec!["e".to_string(), tid]],
                                                                        )
                                                                        .await;
                                                                    let _ = port
                                                                        .send_group_rumor(
                                                                            gid,
                                                                            KIND_INNER_REVIEW,
                                                                            String::new(),
                                                                            vec![
                                                                                vec!["L".to_string(), "marmot.moderation".to_string()],
                                                                                vec!["l".to_string(), "dismissed".to_string(), "marmot.moderation".to_string()],
                                                                                vec!["e".to_string(), rid],
                                                                            ],
                                                                        )
                                                                        .await;
                                                                    toast.success("Message removed".to_string(), ToastOptions::new());
                                                                }
                                                            });
                                                        },
                                                        "Remove Message"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                                        onclick: move |_| {
                                                            let gid = gid_dismiss.clone();
                                                            let rid = rep_id_dismiss.clone();
                                                            let toast = toast;
                                                            spawn(async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port
                                                                        .send_group_rumor(
                                                                            gid,
                                                                            KIND_INNER_REVIEW,
                                                                            String::new(),
                                                                            vec![
                                                                                vec!["L".to_string(), "marmot.moderation".to_string()],
                                                                                vec!["l".to_string(), "dismissed".to_string(), "marmot.moderation".to_string()],
                                                                                vec!["e".to_string(), rid],
                                                                            ],
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(_) => toast.info("Report dismissed".to_string(), ToastOptions::new()),
                                                                        Err(e) => toast.error(format!("Dismiss failed: {e}"), ToastOptions::new()),
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        "Dismiss"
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
}

#[component]
fn MarmotMessageRow(
    group_id: String,
    message: DecryptedMarmotMessage,
    our_pubkey_hex: String,
    is_mine: bool,
    is_admin: bool,
    is_disbanded: bool,
    effective_text: Option<String>,
    deletion: Option<crate::components::message_index::DeletionRecord>,
    edited: bool,
    reactions: Vec<ReactionEntry>,
    thread_count: usize,
    reply_preview: Option<(Option<String>, String)>,
    quote_preview: Option<(Option<String>, String)>,
    poll_votes: std::collections::HashMap<String, Vec<String>>,
    on_reply: EventHandler<()>,
    on_open_thread: EventHandler<()>,
    on_edit: EventHandler<()>,
    on_delete: EventHandler<()>,
    on_report: EventHandler<()>,
    on_inspect: EventHandler<()>,
    on_open_edit_history: EventHandler<()>,
    on_open_reactions: EventHandler<()>,
) -> Element {
    let profile = profiles::get_cached_profile_tracked(&message.sender_pubkey_hex);
    let sender_name = profile
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| truncate_pubkey(&message.sender_pubkey_hex));
    let sender_pic = profile.as_ref().and_then(|p| p.picture.clone());
    let attachments = if deletion.is_none() {
        extract_imeta_attachments(&message.tags)
    } else {
        Vec::new()
    };

    // Group reactions by emoji display key for compact pills
    let mut grouped_rxns: Vec<(String, usize, Option<nostrblue_protocol::marmot_media::MarmotMediaAttachment>)> = Vec::new();
    for r in &reactions {
        let key = if r.emoji == "+" {
            "👍".to_string()
        } else {
            r.emoji.clone()
        };
        if let Some(existing) = grouped_rxns.iter_mut().find(|(k, _, _)| k == &key) {
            existing.1 += 1;
        } else {
            grouped_rxns.push((key, 1, r.custom_imeta.clone()));
        }
    }

    let row_align = if is_mine { "justify-end" } else { "justify-start" };
    let bubble_class = if deletion.is_some() {
        "rounded-2xl border border-border/60 bg-muted/40 px-3.5 py-2 text-xs italic text-muted-foreground max-w-[85%] sm:max-w-[72%]"
    } else if is_mine {
        "rounded-2xl rounded-br-md bg-primary text-primary-foreground px-3.5 py-2 text-sm max-w-[85%] sm:max-w-[72%] space-y-1.5"
    } else {
        "rounded-2xl rounded-bl-md bg-card border border-border/80 text-foreground px-3.5 py-2 text-sm max-w-[85%] sm:max-w-[72%] space-y-1.5"
    };

    let known_kind = is_known_inner_kind(message.kind);

    rsx! {
        div { class: "group flex items-end gap-2 py-1 {row_align}",
            if !is_mine {
                UserAvatar {
                    picture: sender_pic,
                    name: sender_name.clone(),
                    class: "w-7 h-7 rounded-full shrink-0 mb-1".to_string(),
                    author_pubkey: Some(message.sender_pubkey_hex.clone()),
                }
            }
            div { class: "flex flex-col gap-1 max-w-full",
                if !is_mine {
                    span { class: "text-[11px] font-medium text-muted-foreground px-1",
                        "{sender_name}"
                    }
                }
                div { class: "{bubble_class}",
                    // Deleted tombstone (masks original text & attachments completely)
                    if let Some(del) = deletion {
                        span {
                            match del.source {
                                DeletionSource::Author => "Message deleted by author",
                                DeletionSource::Admin => "Message removed by admin",
                            }
                        }
                    } else if message.kind == KIND_INNER_POLL {
                        MarmotPollCard {
                            group_id: group_id.clone(),
                            message: message.clone(),
                            votes: poll_votes,
                            our_pubkey_hex: our_pubkey_hex.clone(),
                        }
                    } else if !known_kind {
                        div { class: "space-y-1.5",
                            div { class: "flex items-center gap-1.5 text-xs font-semibold opacity-80",
                                CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Unsupported event (kind {message.kind})" }
                            }
                            if !message.content.trim().is_empty() {
                                p { class: "text-xs opacity-85 whitespace-pre-wrap break-words line-clamp-4",
                                    "{message.content}"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "underline text-xs font-medium cursor-pointer",
                                onclick: move |_| on_inspect.call(()),
                                "View event data"
                            }
                        }
                    } else {
                        // Reply / Quote preview block (always scrubbed if deleted)
                        if let Some((_, ref prev_text)) = reply_preview {
                            div { class: "px-2.5 py-1 rounded-lg bg-black/10 dark:bg-white/10 border-l-2 border-current/50 text-xs opacity-90 truncate",
                                if message.kind == KIND_INNER_THREAD_REPLY {
                                    "Thread reply: {prev_text}"
                                } else {
                                    "Reply: {prev_text}"
                                }
                            }
                        }
                        if let Some((_, ref q_text)) = quote_preview {
                            div { class: "px-2.5 py-1 rounded-lg bg-black/10 dark:bg-white/10 border-l-2 border-current/50 text-xs opacity-90 truncate",
                                "Quote: {q_text}"
                            }
                        }

                        // Encrypted `imeta` attachments (images / video / audio / files)
                        if !attachments.is_empty() {
                            div { class: "space-y-1.5",
                                for att in attachments {
                                    MarmotMediaAttachmentView {
                                        key: "att-{att.ciphertext_sha256}",
                                        group_id: group_id.clone(),
                                        attachment: att,
                                        auto_decrypt: true,
                                    }
                                }
                            }
                        }

                        // Body text preserving single newlines cleanly
                        if let Some(ref body) = effective_text
                            && !body.trim().is_empty()
                        {
                            p { class: "whitespace-pre-wrap break-words leading-relaxed",
                                "{body}"
                            }
                        }

                        // Footer badges (edited, expiry, thread count)
                        div { class: "flex items-center justify-end gap-2 text-[10px] opacity-75 pt-0.5",
                            if message.retention_seconds > 0 {
                                span { class: "inline-flex items-center gap-0.5",
                                    ClockIcon { class: "w-2.5 h-2.5".to_string() }
                                    "{format_retention_label(message.retention_seconds)}"
                                }
                            }
                            if edited {
                                button {
                                    r#type: "button",
                                    class: "underline cursor-pointer",
                                    onclick: move |_| on_open_edit_history.call(()),
                                    "edited"
                                }
                            }
                            if thread_count > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 underline cursor-pointer",
                                    onclick: move |_| on_open_thread.call(()),
                                    CommentIcon { class: "w-2.5 h-2.5".to_string() }
                                    "{thread_count} "
                                    if thread_count == 1 { "reply" } else { "replies" }
                                }
                            }
                        }
                    }
                }

                // Reaction pills row
                if !grouped_rxns.is_empty() {
                    div { class: "flex flex-wrap gap-1 px-1",
                        for (emoji_str, count, custom_imeta) in grouped_rxns {
                            button {
                                key: "rxn-{emoji_str}",
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-border bg-card hover:bg-accent text-xs text-foreground transition cursor-pointer",
                                onclick: move |_| on_open_reactions.call(()),
                                if let Some(att) = custom_imeta {
                                    MarmotMediaAttachmentView {
                                        group_id: group_id.clone(),
                                        attachment: att,
                                        auto_decrypt: true,
                                        compact_emoji: true,
                                    }
                                } else {
                                    span { "{emoji_str}" }
                                }
                                if count > 1 {
                                    span { class: "text-[10px] text-muted-foreground font-semibold", "{count}" }
                                }
                            }
                        }
                    }
                }

                // Hover action toolbar
                div { class: "flex items-center gap-1 px-1 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity",
                    if !is_disbanded && effective_text.is_some() {
                        for &emoji in QUICK_REACTIONS {
                            {
                                let gid = group_id.clone();
                                let tid = message.event_id.clone();
                                let em = emoji.to_string();
                                rsx! {
                                    button {
                                        key: "qrx-{emoji}",
                                        r#type: "button",
                                        class: "px-1 py-0.5 rounded hover:bg-accent text-xs cursor-pointer",
                                        onclick: move |_| {
                                            let gid = gid.clone();
                                            let tid = tid.clone();
                                            let em = em.clone();
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    let _ = port.send_group_reaction(gid, tid, em).await;
                                                }
                                            });
                                        },
                                        "{emoji}"
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "Reply",
                            class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| on_reply.call(()),
                            CommentIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        button {
                            r#type: "button",
                            title: "Open NIP-22 Thread",
                            class: "px-1.5 py-0.5 rounded hover:bg-accent text-[10px] font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| on_open_thread.call(()),
                            "Thread"
                        }
                        if is_mine {
                            button {
                                r#type: "button",
                                title: "Edit message",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| on_edit.call(()),
                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if is_mine || is_admin {
                            button {
                                r#type: "button",
                                title: "Delete message",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-destructive cursor-pointer",
                                onclick: move |_| on_delete.call(()),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if !is_mine {
                            button {
                                r#type: "button",
                                title: "Report to group admins",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-amber-500 cursor-pointer",
                                onclick: move |_| on_report.call(()),
                                FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        title: "View event data",
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| on_inspect.call(()),
                        CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}
