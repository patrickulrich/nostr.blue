use super::message_bubble::MessageBubble;
use super::modals::DmDeliveryModal;
use super::{
    conversation_display_name, is_verified_subject_change_notice, subject_tag_value, ReportTarget,
    ZapTarget, DM_ATTACHMENT_SPEC,
};
use crate::components::chat::{format_chat_day_label, ChatDateDivider, ChatTimeline};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, ClockIcon, EditSquareIcon,
    EyeOffIcon, FileIcon, FlagIcon, InfoIcon, LockIcon, MoreHorizontalIcon, PinIcon, SendIcon,
    ShieldIcon, SpinnerIcon, UsersIcon, VolumeIcon, VolumeXIcon, XIcon, ZapOutlineIcon,
};
use crate::components::{
    EmojiPicker, Nip05Badge, PopoverBackdrop, UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_file_picker, use_stale_guard::use_stale_guard, FilePicked, PickedFile};
use crate::routes::Route;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::{auth_store, dms, profiles};
use crate::utils::custom_emoji::EmojiSelection;
use crate::utils::format::format_npub_short;
use crate::utils::media::mime_type_from_filename;
use crate::utils::nip36;
use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::prelude::EventId;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[component]
pub(super) fn ConversationView(
    pubkey: String,
    #[props(default = false)] is_request: bool,
    #[props(default = false)] loading_older: bool,
    staged_files: Signal<Vec<PickedFile>>,
    on_load_older: EventHandler<()>,
    on_inspect_history: EventHandler<()>,
    #[props(default = None)] on_back: Option<EventHandler<()>>,
    on_report: EventHandler<ReportTarget>,
    #[props(default = None)] on_preview_update: Option<EventHandler<(String, String)>>,
) -> Element {
    let toast = consume_toast();
    let mut reply_to = use_signal(|| Option::<(EventId, String)>::None);
    let mut editing_subject = use_signal(|| false);
    let mut subject_draft = use_signal(String::new);
    let mut delivery_modal_record = use_signal(|| Option::<dms::DmDeliveryRecord>::None);
    let mut show_thread_menu = use_signal(|| false);
    let mut zap_target = use_signal(|| None::<ZapTarget>);
    let mut decrypt_loading = use_signal(|| true);
    let mut missing_inbox_peers = use_signal(Vec::<String>::new);
    let messages_container_id = use_signal(|| format!("dm-timeline-{}", uuid::Uuid::new_v4()));
    let mut send_feedback = use_signal(|| Option::<(bool, String)>::None);
    let decrypt_guard = use_stale_guard();
    let inbox_guard = use_stale_guard();
    let mut visible_msg_limit = use_signal(|| 80usize);
    let mut pending_scroll_target = use_signal(|| None::<String>);
    let mut last_decrypted_pk = use_signal(String::new);

    let is_group = pubkey.contains(',');
    let pubkey_for_inbox = pubkey.clone();
    let pubkey_for_effect = pubkey.clone();
    let pubkey_for_memo = pubkey.clone();
    let pubkey_for_display = pubkey.clone();
    let pubkey_for_recheck = pubkey.clone();

    // O(1) per-conversation subscription via `GlobalEntityStore`.
    let convo_snapshot = dms::get_conversation(&pubkey_for_display);
    let convo_msg_count = convo_snapshot
        .as_ref()
        .map(|c| c.messages.len())
        .unwrap_or(0);

    use_effect(use_reactive(&pubkey_for_inbox, move |pk| {
        let stamp = inbox_guard.bump();
        missing_inbox_peers.set(Vec::new());
        dms::mark_conversation_read(&pk);
        spawn(async move {
            let peers: Vec<String> = pk
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !peers.is_empty() {
                profiles::prefetch_profiles(peers).await;
            }
            let missing = dms::check_recipients_missing_inbox_relays(&pk).await;
            if inbox_guard.is_stale(stamp) {
                return;
            }
            missing_inbox_peers.set(missing);
        });
    }));

    // Decrypt conversation messages on mount AND whenever refresh/backward pagination
    // adds messages (`convo_msg_count`), preserving pagination/reply/subject UI state
    // when staying in the same conversation (`C7`).
    use_effect(use_reactive(
        (&pubkey_for_effect, &convo_msg_count),
        move |(pk, _count)| {
            let stamp = decrypt_guard.bump();
            let switched_thread = *last_decrypted_pk.peek() != pk;
            if switched_thread {
                last_decrypted_pk.set(pk.clone());
                visible_msg_limit.set(80);
                reply_to.set(None);
                editing_subject.set(false);
                decrypt_loading.set(true);
            }
            spawn(async move {
                if let Some(conversation) = dms::get_conversation(&pk) {
                    let existing_ids: HashSet<EventId> = dms::DECRYPTED_BY_PARTNER
                        .resolve()
                        .peek_entry(&pk)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(m, _)| m.id())
                        .collect();
                    let mut decrypted = Vec::new();
                    for msg in conversation.messages {
                        if decrypt_guard.is_stale(stamp) {
                            return;
                        }
                        if msg.is_expired() || existing_ids.contains(&msg.id()) {
                            continue;
                        }
                        match dms::decrypt_dm(&msg).await {
                            Ok(content) => decrypted.push((msg, content)),
                            Err(_) => decrypted.push((msg, "[Failed to decrypt]".to_string())),
                        }
                    }
                    if decrypt_guard.is_stale(stamp) {
                        return;
                    }
                    if !decrypted.is_empty() || switched_thread {
                        dms::merge_decrypted_for_partner(pk.clone(), decrypted);
                    }
                }
                if !decrypt_guard.is_stale(stamp) {
                    decrypt_loading.set(false);
                }
            });
        },
    ));

    let partner_messages = use_memo(use_reactive(&pubkey_for_memo, move |pk| {
        dms::get_decrypted_for_partner_tracked(&pk)
    }));

    // Execute deferred click-to-scroll once an older reply target enters the DOM.
    use_effect(move || {
        let target_opt = pending_scroll_target.read().clone();
        let _len = partner_messages.read().len();
        let _lim = *visible_msg_limit.read();
        if let Some(el_id) = target_opt {
            pending_scroll_target.set(None);
            spawn(async move {
                crate::platform::timer::sleep_ms(60).await;
                let script = crate::platform::dom::scroll_into_view_script(&el_id);
                let _ = document::eval(&script).await;
            });
        }
    });

    let subject_for_composer = convo_snapshot.as_ref().and_then(|c| c.subject.clone());
    let peer_profile = if is_group {
        None
    } else {
        profiles::get_cached_profile_tracked(&pubkey_for_display)
    };
    let display_name = if let Some(ref c) = convo_snapshot {
        conversation_display_name(c)
    } else if is_group {
        "Group Chat".to_string()
    } else {
        peer_profile
            .as_ref()
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| format_npub_short(&pubkey_for_display))
    };
    let avatar_picture = peer_profile.as_ref().and_then(|p| p.picture.clone());
    let nip05 = peer_profile.as_ref().and_then(|p| p.nip05.clone());
    let peer_reports = if !is_group {
        crate::stores::social::wot_store::follow_reports_for_pubkey(&pubkey_for_display)
    } else {
        Vec::new()
    };
    let missing_peers = missing_inbox_peers.read().clone();
    let container_id = messages_container_id.read().clone();

    let is_pinned = dms::is_room_pinned(&pubkey_for_display);
    let is_muted = dms::is_room_muted(&pubkey_for_display);
    let is_archived = dms::is_room_archived(&pubkey_for_display);
    let auto_decrypt_media = !is_request && dms::auto_decrypt_known_media_enabled();
    let history_summary = dms::dm_history_summary();

    let pk_pin = pubkey_for_display.clone();
    let pk_mute = pubkey_for_display.clone();
    let pk_archive = pubkey_for_display.clone();
    let pk_accept = pubkey_for_display.clone();
    let pk_req_mute = pubkey_for_display.clone();
    let pk_report = pubkey_for_display.clone();
    let pk_req_report = pubkey_for_display.clone();
    let latest_ev_for_report = convo_snapshot
        .as_ref()
        .and_then(|c| c.messages.last())
        .map(|m| m.id().to_hex())
        .unwrap_or_default();
    let latest_ev_for_req_report = latest_ev_for_report.clone();

    let all_msgs_raw = partner_messages.read();
    let active_msgs: Vec<&(dms::ConversationMessage, String)> = all_msgs_raw
        .iter()
        .filter(|(m, _)| !m.is_expired())
        .collect();
    let total_msg_count = active_msgs.len();
    let (visible_range, hidden_earlier) =
        crate::hooks::compute_chat_tail_window(total_msg_count, *visible_msg_limit.read());
    let has_more_timeline = hidden_earlier > 0 || *dms::DM_HAS_MORE_HISTORY.read();
    let my_pubkey = auth_store::get_pubkey().unwrap_or_default();

    let msg_lookup: HashMap<EventId, String> = active_msgs
        .iter()
        .map(|(m, c)| (m.id(), c.clone()))
        .collect();

    // Pre-compute the subject active right before the visible slice so verified
    // subject-change detection remains exact even when earlier messages are hidden.
    let mut initial_subject: Option<String> = None;
    for (m, _) in active_msgs.iter().take(visible_range.start) {
        if let Some(subj) = subject_tag_value(m) {
            initial_subject = Some(subj);
        }
    }

    let top_boundary_banner = if !has_more_timeline && !history_summary.relays.is_empty() {
        Some(rsx! {
            div { class: "flex justify-center pb-3 pt-1",
                if history_summary.stalled_count > 0 {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-[11px] font-medium hover:bg-amber-500/15 transition cursor-pointer",
                        onclick: move |_| on_inspect_history.call(()),
                        AlertTriangleIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "{history_summary.stalled_count} relay(s) unreachable — Inspect history" }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted/60 border border-border/60 text-muted-foreground hover:text-foreground text-[11px] font-medium transition cursor-pointer",
                        onclick: move |_| on_inspect_history.call(()),
                        CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                        span { "All caught up across {history_summary.healthy_count} relay stream(s)" }
                    }
                }
            }
        })
    } else {
        None
    };

    rsx! {
        div { class: "flex-1 flex flex-col overflow-hidden h-full min-h-0",
            // Active thread header
            div { class: "shrink-0 px-3 sm:px-4 py-2.5 border-b border-border/70 bg-background/90 backdrop-blur-md flex items-center justify-between gap-2.5 relative",
                div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                    if let Some(back) = on_back {
                        button {
                            r#type: "button",
                            aria_label: "Back to conversations",
                            class: "sm:hidden p-1.5 -ml-1 rounded-full hover:bg-accent text-foreground transition shrink-0 cursor-pointer",
                            onclick: move |_| back.call(()),
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    if is_group {
                        div { class: "w-9 h-9 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                            UsersIcon { class: "w-4 h-4".to_string() }
                        }
                    } else {
                        UserAvatar {
                            picture: avatar_picture,
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(pubkey_for_display.clone()),
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        if is_group && *editing_subject.read() {
                            div { class: "flex items-center gap-1.5",
                                input {
                                    r#type: "text",
                                    class: "px-2.5 py-1 text-xs sm:text-sm rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 min-w-0 flex-1",
                                    placeholder: "Group name…",
                                    value: "{subject_draft}",
                                    oninput: move |e| subject_draft.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 text-xs rounded-full bg-primary text-primary-foreground font-semibold disabled:opacity-50 cursor-pointer",
                                    disabled: subject_draft.read().trim().is_empty(),
                                    onclick: {
                                        let ck = pubkey_for_display.clone();
                                        move |_| {
                                            let ck = ck.clone();
                                            let next = subject_draft.read().clone();
                                            editing_subject.set(false);
                                            spawn(async move {
                                                if let Err(e) = dms::update_group_subject(ck, next).await {
                                                    send_feedback.set(Some((false, e)));
                                                }
                                            });
                                        }
                                    },
                                    "Save"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2 py-1 text-xs rounded-full border border-border text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| editing_subject.set(false),
                                    "Cancel"
                                }
                            }
                        } else {
                            div { class: "flex items-center gap-1.5 min-w-0",
                                if is_group {
                                    h2 { class: "font-semibold text-sm sm:text-base text-foreground truncate",
                                        "{display_name}"
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Edit group name",
                                        title: "Edit group name (NIP-14 subject)",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                        onclick: {
                                            let current = convo_snapshot
                                                .as_ref()
                                                .and_then(|c| c.subject.clone())
                                                .unwrap_or_default();
                                            move |_| {
                                                subject_draft.set(current.clone());
                                                editing_subject.set(true);
                                            }
                                        },
                                        EditSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                } else {
                                    Link {
                                        to: Route::AddressViewer {
                                            address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey_for_display),
                                        },
                                        class: "font-semibold text-sm sm:text-base text-foreground hover:underline truncate",
                                        "{display_name}"
                                    }
                                    WotAuthorCue { author_pubkey: pubkey_for_display.clone() }
                                }
                            }
                            if let Some(ref nip05_id) = nip05 {
                                div { class: "text-[11px] text-muted-foreground truncate",
                                    Nip05Badge {
                                        pubkey: pubkey_for_display.clone(),
                                        nip05: nip05_id.clone(),
                                        show_address: true,
                                    }
                                }
                            } else if is_group {
                                p { class: "text-[11px] text-muted-foreground truncate",
                                    "NIP-17 encrypted group · {convo_snapshot.as_ref().map(|c| c.participants.len() + 1).unwrap_or(2)} participants"
                                }
                            }
                        }
                    }
                }

                // Right thread controls
                div { class: "flex items-center gap-1 shrink-0",
                    if !is_group
                        && peer_profile
                            .as_ref()
                            .is_some_and(|p| p.lud16.is_some() || p.lud06.is_some())
                    {
                        {
                            let pk_zap = pubkey_for_display.clone();
                            let name_zap = display_name.clone();
                            let lud16 = peer_profile.as_ref().and_then(|p| p.lud16.clone());
                            let lud06 = peer_profile.as_ref().and_then(|p| p.lud06.clone());
                            rsx! {
                                button {
                                    r#type: "button",
                                    aria_label: "Zap user",
                                    title: "Zap {name_zap}",
                                    class: "p-2 rounded-full text-amber-500 hover:bg-amber-500/10 transition cursor-pointer",
                                    onclick: move |_| {
                                        zap_target.set(Some(ZapTarget {
                                            pubkey: pk_zap.clone(),
                                            name: name_zap.clone(),
                                            lud16: lud16.clone(),
                                            lud06: lud06.clone(),
                                        }));
                                    },
                                    ZapOutlineIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Thread options",
                        title: "Thread options",
                        class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| {
                            let next = !*show_thread_menu.peek();
                            show_thread_menu.set(next);
                        },
                        MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                    }
                }

                if *show_thread_menu.read() {
                    PopoverBackdrop {
                        on_close: move |_| show_thread_menu.set(false),
                        z_class: "z-30".to_string(),
                    }
                    div {
                        class: "absolute right-3 top-12 z-40 w-56 rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-xl py-1.5 text-xs",
                        onclick: move |e| e.stop_propagation(),
                        button {
                            r#type: "button",
                            class: "w-full px-3.5 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                            onclick: move |_| {
                                dms::toggle_pin_room(&pk_pin);
                                show_thread_menu.set(false);
                            },
                            PinIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string(), filled: is_pinned }
                            if is_pinned { "Unpin conversation" } else { "Pin to top" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3.5 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                            onclick: move |_| {
                                dms::toggle_mute_room(&pk_mute);
                                show_thread_menu.set(false);
                            },
                            if is_muted {
                                VolumeIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            } else {
                                VolumeXIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            }
                            if is_muted { "Unmute notifications" } else { "Mute notifications" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3.5 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                            onclick: move |_| {
                                dms::toggle_archive_room(&pk_archive);
                                show_thread_menu.set(false);
                            },
                            EyeOffIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            if is_archived { "Unarchive" } else { "Archive conversation" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3.5 py-2 text-left hover:bg-accent flex items-center justify-between gap-2 text-foreground cursor-pointer",
                            onclick: move |_| {
                                let next = !dms::auto_decrypt_known_media_enabled();
                                dms::set_auto_decrypt_known_media(next);
                                show_thread_menu.set(false);
                            },
                            span { class: "inline-flex items-center gap-2",
                                LockIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                "Auto-decrypt Known media"
                            }
                            span {
                                class: if dms::auto_decrypt_known_media_enabled() {
                                    "text-[10px] font-bold text-blue-500"
                                } else {
                                    "text-[10px] text-muted-foreground"
                                },
                                if dms::auto_decrypt_known_media_enabled() { "ON" } else { "OFF" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3.5 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                            onclick: move |_| {
                                show_thread_menu.set(false);
                                on_inspect_history.call(());
                            },
                            InfoIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "Relay history status"
                        }
                        if !is_group {
                            div { class: "my-1 border-t border-border/60" }
                            button {
                                r#type: "button",
                                class: "w-full px-3.5 py-2 text-left hover:bg-destructive/10 text-destructive flex items-center gap-2 cursor-pointer",
                                onclick: move |_| {
                                    show_thread_menu.set(false);
                                    on_report.call(ReportTarget {
                                        event_id: latest_ev_for_report.clone(),
                                        author_pubkey: pk_report.clone(),
                                    });
                                },
                                FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                "Block & Report"
                            }
                        }
                    }
                }
            }

            // Message Request triage strip
            if is_request {
                div { class: "shrink-0 px-4 py-2.5 bg-blue-500/8 border-b border-blue-500/20 flex flex-wrap items-center justify-between gap-2 text-xs",
                    div { class: "flex items-center gap-2 text-foreground min-w-0",
                        ShieldIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                        span { "Message request from outside your Web of Trust. Media stays hidden until approved." }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-full bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                dms::accept_message_request(&pk_accept);
                                toast.success(
                                    "Moved to Known messages".to_string(),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                            },
                            "Accept to Known"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                dms::mute_and_archive_room(&pk_req_mute);
                            },
                            "Mute & Archive"
                        }
                        if !is_group {
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 rounded-full border border-destructive/40 text-destructive hover:bg-destructive/10 font-medium transition cursor-pointer",
                                onclick: move |_| {
                                    on_report.call(ReportTarget {
                                        event_id: latest_ev_for_req_report.clone(),
                                        author_pubkey: pk_req_report.clone(),
                                    });
                                },
                                "Block & Report"
                            }
                        }
                    }
                }
            }

            // Web-of-Trust follow-report warning banner
            if !peer_reports.is_empty() {
                div { class: "shrink-0 px-4 py-2 bg-amber-500/10 border-b border-amber-500/20 text-amber-700 dark:text-amber-300 text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span {
                        {
                            let reasons: Vec<String> = peer_reports
                                .iter()
                                .map(|r| r.report_type.clone())
                                .collect::<std::collections::BTreeSet<_>>()
                                .into_iter()
                                .collect();
                            format!(
                                "Reported by {} account(s) you follow ({})",
                                peer_reports.len(),
                                reasons.join(", ")
                            )
                        }
                    }
                }
            }

            // Shared bottom-anchored ChatTimeline with date dividers & floating Jump-to-latest
            ChatTimeline {
                container_id,
                room_key: pubkey_for_display.clone(),
                message_count: total_msg_count,
                loading: *decrypt_loading.read(),
                has_more: has_more_timeline,
                loading_more: loading_older,
                on_load_older: move |_| {
                    if hidden_earlier > 0 {
                        visible_msg_limit.with_mut(|n| *n = n.saturating_add(80));
                    } else {
                        on_load_older.call(());
                    }
                },
                empty_title: "No messages yet".to_string(),
                empty_subtitle: "Messages here are end-to-end encrypted with NIP-17.".to_string(),
                top_banner: top_boundary_banner,
                {
                    let slice = &active_msgs[visible_range.clone()];
                    let mut prev_day: Option<u64> = None;
                    let mut prev_sender: Option<String> = None;
                    let mut prev_ts: u64 = 0;
                    let mut prev_subject = initial_subject;

                    rsx! {
                        for (msg, content) in slice.iter().copied() {
                            {
                                let ts_secs = msg.created_at().as_secs();
                                let day_bucket = ts_secs / 86_400;
                                let show_date_divider = prev_day != Some(day_bucket);
                                let sender_hex = msg.sender().to_hex();
                                let grouped_with_prev = !show_date_divider
                                    && prev_sender.as_deref() == Some(sender_hex.as_str())
                                    && ts_secs.saturating_sub(prev_ts) <= 300;
                                prev_day = Some(day_bucket);
                                prev_sender = Some(sender_hex.clone());
                                prev_ts = ts_secs;

                                let msg_id = msg.id();
                                let msg_dom_id = format!("dm-msg-{}", msg_id.to_hex());

                                let is_subject_notice = is_verified_subject_change_notice(
                                    msg,
                                    content,
                                    prev_subject.as_deref(),
                                );
                                if let Some(subj) = subject_tag_value(msg) {
                                    prev_subject = Some(subj);
                                }

                                if is_subject_notice {
                                    let actor_name = profiles::get_cached_profile_tracked(&sender_hex)
                                        .map(|p| p.get_display_name())
                                        .unwrap_or_else(|| format_npub_short(&sender_hex));
                                    rsx! {
                                        div { key: "{msg_id}",
                                            if show_date_divider {
                                                ChatDateDivider { label: format_chat_day_label(ts_secs) }
                                            }
                                            div {
                                                id: "{msg_dom_id}",
                                                class: "flex justify-center py-1.5",
                                                span { class: "px-3 py-1 rounded-full bg-muted/60 border border-border/50 text-[11px] text-muted-foreground",
                                                    "{actor_name}: {content}"
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    let is_mine = !my_pubkey.is_empty()
                                        && sender_hex.eq_ignore_ascii_case(&my_pubkey);
                                    // Per-sender trust gate for auto-decrypting encrypted media:
                                    // in group threads, untrusted participants never trigger automatic
                                    // HTTP fetches to attacker-controlled URLs (`C7`).
                                    let sender_trusted_for_auto = is_mine
                                        || (!is_group && !is_request)
                                        || crate::stores::social::wot_store::is_known_or_trusted(
                                            &sender_hex,
                                        );
                                    let can_auto_decrypt =
                                        auto_decrypt_media && sender_trusted_for_auto;

                                    let enc_type = msg.encryption_type().to_string();
                                    let content_warning = nip36::get_content_warning(msg.tags());
                                    let attachment = msg.encrypted_file_attachment();
                                    let reply_target_id = msg.reply_to_id();
                                    let reply_to_preview = reply_target_id.map(|id| {
                                        if let Some(orig) = msg_lookup.get(&id) {
                                            let snippet: String = orig.chars().take(60).collect();
                                            if orig.chars().count() > 60 {
                                                format!("{snippet}…")
                                            } else {
                                                snippet
                                            }
                                        } else {
                                            format!("#{}", crate::utils::format::safe_slice(&id.to_hex(), 8))
                                        }
                                    });
                                    let reply_in_loaded = reply_target_id
                                        .is_some_and(|id| msg_lookup.contains_key(&id));
                                    let convo_key_for_react = pubkey_for_display.clone();
                                    let reactions_for_msg: Vec<(String, String)> = convo_snapshot
                                        .as_ref()
                                        .and_then(|c| c.reactions.get(&msg_id))
                                        .map(|list| {
                                            list.iter()
                                                .map(|(pk, e)| (pk.to_hex(), e.clone()))
                                                .collect()
                                        })
                                        .unwrap_or_default();

                                    // Terminal delivery untracking: read settled `Sent` records via
                                    // `peek_entry` so historical bubbles never stay subscribed.
                                    let delivery_rec = if is_mine {
                                        let store = dms::DM_DELIVERY_STATUS.resolve();
                                        match store.peek_entry(&msg_id) {
                                            Some(rec)
                                                if matches!(rec.status, dms::DmDeliveryStatus::Sent { .. }) =>
                                            {
                                                Some(rec)
                                            }
                                            Some(_) => store.get_tracked(&msg_id),
                                            None => None,
                                        }
                                    } else {
                                        None
                                    };

                                    let reply_snippet_src = content.clone();
                                    let copy_src = content.clone();
                                    let sender_for_zap = sender_hex.clone();
                                    let sender_for_report = sender_hex.clone();
                                    let msg_hex_for_report = msg_id.to_hex();
                                    let toast_copy = toast;

                                    rsx! {
                                        div { key: "{msg_id}",
                                            if show_date_divider {
                                                ChatDateDivider { label: format_chat_day_label(ts_secs) }
                                            }
                                            div {
                                                id: "{msg_dom_id}",
                                                class: "nb-virtual-item",
                                                crate::components::CardErrorBoundary {
                                                    MessageBubble {
                                                        content: content.clone(),
                                                        is_mine,
                                                        is_group,
                                                        grouped_with_prev,
                                                        auto_decrypt_media: can_auto_decrypt,
                                                        our_pubkey: my_pubkey.clone(),
                                                        timestamp: msg.created_at(),
                                                        sender_pubkey: sender_hex,
                                                        encryption_type: enc_type,
                                                        content_warning,
                                                        encrypted_attachment: attachment,
                                                        reply_to_preview,
                                                        reactions: reactions_for_msg,
                                                        delivery: delivery_rec.clone(),
                                                        on_jump_to_reply: move |_| {
                                                            if let Some(target_id) = reply_target_id {
                                                                let el_id = format!("dm-msg-{}", target_id.to_hex());
                                                                if reply_in_loaded {
                                                                    visible_msg_limit.set(total_msg_count.max(80));
                                                                    pending_scroll_target.set(Some(el_id));
                                                                } else if *dms::DM_HAS_MORE_HISTORY.peek() {
                                                                    pending_scroll_target.set(Some(el_id));
                                                                    on_load_older.call(());
                                                                }
                                                            }
                                                        },
                                                        on_reply: move |_| {
                                                            let snippet: String = reply_snippet_src.chars().take(80).collect();
                                                            reply_to.set(Some((msg_id, snippet)));
                                                        },
                                                        on_copy: move |_| {
                                                            let text = copy_src.clone();
                                                            let t = toast_copy;
                                                            spawn(async move {
                                                                if crate::platform::clipboard::copy_to_clipboard(&text).await.is_ok() {
                                                                    t.success("Copied message".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                }
                                                            });
                                                        },
                                                        on_zap: move |_| {
                                                            let prof = profiles::get_cached_profile_tracked(&sender_for_zap);
                                                            if let Some(p) = prof
                                                                && (p.lud16.is_some() || p.lud06.is_some())
                                                            {
                                                                zap_target.set(Some(ZapTarget {
                                                                    pubkey: sender_for_zap.clone(),
                                                                    name: p.get_display_name(),
                                                                    lud16: p.lud16,
                                                                    lud06: p.lud06,
                                                                }));
                                                            }
                                                        },
                                                        on_report: move |_| {
                                                            on_report.call(ReportTarget {
                                                                event_id: msg_hex_for_report.clone(),
                                                                author_pubkey: sender_for_report.clone(),
                                                            });
                                                        },
                                                        on_inspect_delivery: move |_| {
                                                            if let Some(ref rec) = delivery_rec {
                                                                delivery_modal_record.set(Some(rec.clone()));
                                                            }
                                                        },
                                                        on_retry_delivery: move |_| {
                                                            spawn(async move {
                                                                if let Err(e) = dms::retry_dm(msg_id).await {
                                                                    send_feedback.set(Some((false, format!("Retry failed: {e}"))));
                                                                }
                                                            });
                                                        },
                                                        on_react: move |emoji: String| {
                                                            let ck = convo_key_for_react.clone();
                                                            spawn(async move {
                                                                if let Err(e) = dms::send_dm_reaction(ck, msg_id, emoji).await {
                                                                    log::warn!("Failed to send private DM reaction: {}", e);
                                                                }
                                                            });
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

            // Missing kind-10050 inbox warning
            if !missing_peers.is_empty() {
                div { class: "mx-3 sm:mx-4 mb-2 p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        p {
                            if is_group {
                                "{missing_peers.len()} participant(s) have not published NIP-17 inbox relays (kind 10050) and may not receive encrypted group messages."
                            } else {
                                "This recipient has not published NIP-17 inbox relays (kind 10050). Ask them to configure DM relays to receive private messages."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "shrink-0 px-2.5 py-1 rounded-full border border-amber-500/40 hover:bg-amber-500/15 font-medium transition cursor-pointer",
                        onclick: move |_| {
                            let pk = pubkey_for_recheck.clone();
                            spawn(async move {
                                let missing = dms::check_recipients_missing_inbox_relays(&pk).await;
                                missing_inbox_peers.set(missing);
                            });
                        },
                        "Re-check"
                    }
                }
            }

            DmComposer {
                pubkey: pubkey_for_display.clone(),
                subject: subject_for_composer,
                reply_to,
                send_feedback,
                staged_files,
                on_preview_update,
            }

            if let Some(rec) = delivery_modal_record.read().clone() {
                DmDeliveryModal {
                    record: rec,
                    on_close: move |_| delivery_modal_record.set(None),
                }
            }

            if let Some(zt) = zap_target.read().clone() {
                ZapModal {
                    recipient_pubkey: zt.pubkey,
                    recipient_name: zt.name,
                    lud16: zt.lud16,
                    lud06: zt.lud06,
                    event_id: None,
                    on_close: move |_| zap_target.set(None),
                }
            }
        }
    }
}

/// Isolated multiline DM composer with per-room drafts (`DM_DRAFTS`),
/// drag-and-drop encrypted attachments (`Event<DragData>`), `EmojiPicker`,
/// NIP-36 CW toggle, and `PopoverBackdrop` NIP-40 disappearing-message picker.
#[component]
fn DmComposer(
    pubkey: String,
    subject: Option<String>,
    mut reply_to: Signal<Option<(EventId, String)>>,
    mut send_feedback: Signal<Option<(bool, String)>>,
    mut staged_files: Signal<Vec<PickedFile>>,
    #[props(default = None)] on_preview_update: Option<EventHandler<(String, String)>>,
) -> Element {
    let mut message_input = use_signal(|| dms::get_dm_draft_peek(&pubkey));
    let mut sending = use_signal(|| false);
    let uploading_media = use_signal(|| false);
    let mut drag_over = use_signal(|| false);
    let media_picker = use_file_picker();
    let mut expiration_secs = use_signal(|| Option::<u64>::None);
    let mut show_ttl_menu = use_signal(|| false);
    let mut cw_enabled = use_signal(|| false);
    let mut cw_reason = use_signal(String::new);
    let feedback_version = use_stale_guard();

    let pk_for_draft_load = pubkey.clone();
    use_effect(use_reactive(&pk_for_draft_load, move |pk| {
        message_input.set(dms::get_dm_draft_peek(&pk));
        cw_enabled.set(false);
        cw_reason.set(String::new());
    }));

    let pubkey_for_send = pubkey.clone();
    let pubkey_for_input = pubkey.clone();
    let pubkey_for_draft_save = pubkey.clone();
    let pubkey_for_emoji = pubkey.clone();
    let pubkey_for_media = pubkey.clone();
    let pubkey_for_drop = pubkey.clone();
    let subject_for_drop = subject.clone();

    let mut do_send = move |recipient: String| {
        let content = message_input.peek().clone();
        let files_to_send = staged_files.peek().clone();
        if (content.trim().is_empty() && files_to_send.is_empty())
            || *sending.peek()
            || *uploading_media.peek()
        {
            return;
        }
        sending.set(true);
        send_feedback.set(None);
        let preview_cb = on_preview_update;
        let recipient_for_preview = recipient.clone();
        let content_for_preview = content.clone();
        let mut active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
        let active_ttl = *expiration_secs.peek();
        let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
        let current_subject = dms::get_conversation(&recipient).and_then(|c| c.subject);
        let had_staged_files = !files_to_send.is_empty();
        spawn(async move {
            // Encrypt and send any staged OS-shared attachments first, popping
            // each succeeded file so partial failure preserves remaining items.
            for file in files_to_send {
                let preview = format!("[Encrypted {}]", file.mime_type);
                match dms::send_dm_media_with_options(
                    recipient.clone(),
                    file.bytes,
                    file.name.clone(),
                    file.mime_type,
                    active_reply,
                    current_subject.clone(),
                    active_ttl,
                    active_cw.clone(),
                )
                .await
                {
                    Ok(_) => {
                        active_reply = None;
                        reply_to.set(None);
                        let mut rem = staged_files.write();
                        if !rem.is_empty() {
                            rem.remove(0);
                        }
                        drop(rem);
                        if let Some(cb) = preview_cb {
                            cb.call((recipient.clone(), preview));
                        }
                    }
                    Err(e) => {
                        sending.set(false);
                        send_feedback.set(Some((false, format!("Failed to send {}: {e}", file.name))));
                        return;
                    }
                }
            }

            if content.trim().is_empty() {
                sending.set(false);
                if had_staged_files {
                    cw_enabled.set(false);
                    cw_reason.set(String::new());
                }
                return;
            }

            match dms::send_dm_full_with_cw(
                recipient.clone(),
                content,
                active_reply,
                current_subject,
                active_ttl,
                active_cw,
            )
            .await
            {
                Ok(result) => {
                    sending.set(false);
                    let rate = result.success_rate();
                    if !result.is_success() {
                        let current_version = feedback_version.bump();
                        send_feedback.set(Some((false, "Failed to send to any relay".to_string())));
                        crate::platform::timer::sleep_ms(3000).await;
                        if !feedback_version.is_stale(current_version) {
                            send_feedback.set(None);
                        }
                    } else {
                        message_input.set(String::new());
                        dms::set_dm_draft(&recipient, String::new());
                        reply_to.set(None);
                        cw_enabled.set(false);
                        cw_reason.set(String::new());
                        if let Some(cb) = preview_cb {
                            cb.call((recipient_for_preview, content_for_preview));
                        }
                        if result.has_failures() {
                            let current_version = feedback_version.bump();
                            send_feedback.set(Some((
                                true,
                                format!(
                                    "Sent to {:.0}% of relays ({}/{})",
                                    rate,
                                    result.success_count(),
                                    result.total_attempted(),
                                ),
                            )));
                            crate::platform::timer::sleep_ms(3000).await;
                            if !feedback_version.is_stale(current_version) {
                                send_feedback.set(None);
                            }
                        }
                    }
                }
                Err(e) => {
                    sending.set(false);
                    let current_version = feedback_version.bump();
                    send_feedback.set(Some((false, format!("Error: {e}"))));
                    crate::platform::timer::sleep_ms(5000).await;
                    if !feedback_version.is_stale(current_version) {
                        send_feedback.set(None);
                    }
                }
            }
        });
    };

    let on_media_picked = {
        let ck = pubkey_for_media.clone();
        let subj = subject.clone();
        let preview_cb = on_preview_update;
        move |answer: FilePicked| {
            let mut uploading_media = uploading_media;
            let mut send_feedback = send_feedback;
            let mut reply_to = reply_to;
            let mut cw_enabled = cw_enabled;
            let mut cw_reason = cw_reason;
            let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
            let active_ttl = *expiration_secs.peek();
            let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
            match answer {
                Ok(file) => {
                    let ck = ck.clone();
                    let subj = subj.clone();
                    uploading_media.set(true);
                    send_feedback.set(None);
                    spawn(async move {
                        let preview = format!("[Encrypted {}]", file.mime_type);
                        match dms::send_dm_media_with_options(
                            ck.clone(),
                            file.bytes,
                            file.name,
                            file.mime_type,
                            active_reply,
                            subj,
                            active_ttl,
                            active_cw,
                        )
                        .await
                        {
                            Ok(_) => {
                                reply_to.set(None);
                                cw_enabled.set(false);
                                cw_reason.set(String::new());
                                if let Some(cb) = preview_cb {
                                    cb.call((ck, preview));
                                }
                            }
                            Err(e) => {
                                send_feedback.set(Some((false, e)));
                            }
                        }
                        uploading_media.set(false);
                    });
                }
                Err(reason) => {
                    send_feedback.set(Some((false, reason)));
                }
            }
        }
    };
    let on_media_picked_btn = on_media_picked.clone();

    let current_ttl = *expiration_secs.read();
    let ttl_short = match current_ttl {
        Some(3600) => Some("1h"),
        Some(86400) => Some("24h"),
        Some(604800) => Some("7d"),
        _ => None,
    };
    let has_staged_files = !staged_files.read().is_empty();
    let can_send = !*sending.read()
        && !*uploading_media.read()
        && (!message_input.read().trim().is_empty() || has_staged_files);

    rsx! {
        div {
            class: if *drag_over.read() {
                "shrink-0 border-t-2 border-dashed border-blue-500 bg-blue-500/8 transition-colors"
            } else {
                "shrink-0 border-t border-border/70 bg-background/95 backdrop-blur-md"
            },
            ondragover: move |evt| {
                evt.prevent_default();
                drag_over.set(true);
            },
            ondragleave: move |_| drag_over.set(false),
            ondrop: move |evt: Event<DragData>| {
                let ck = pubkey_for_drop.clone();
                let subj = subject_for_drop.clone();
                let preview_cb = on_preview_update;
                let mut uploading_media = uploading_media;
                let mut cw_enabled = cw_enabled;
                let mut cw_reason = cw_reason;
                async move {
                    evt.prevent_default();
                    drag_over.set(false);
                    if *uploading_media.peek() {
                        return;
                    }
                    let files = evt.files();
                    if let Some(file) = files.into_iter().next() {
                        let name = file.name();
                        if let Ok(bytes) = file.read_bytes().await {
                            let bytes_vec = bytes.to_vec();
                            if bytes_vec.len() > DM_ATTACHMENT_SPEC.max_bytes {
                                send_feedback.set(Some((false, "Attachment exceeds the 25 MiB limit".to_string())));
                                return;
                            }
                            let mime = file
                                .content_type()
                                .filter(|m| !m.is_empty())
                                .unwrap_or_else(|| mime_type_from_filename(&name).to_string());
                            let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
                            let active_ttl = *expiration_secs.peek();
                            let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
                            uploading_media.set(true);
                            send_feedback.set(None);
                            let preview = format!("[Encrypted {mime}]");
                            match dms::send_dm_media_with_options(
                                ck.clone(),
                                bytes_vec,
                                name,
                                mime,
                                active_reply,
                                subj,
                                active_ttl,
                                active_cw,
                            )
                            .await
                            {
                                Ok(_) => {
                                    reply_to.set(None);
                                    cw_enabled.set(false);
                                    cw_reason.set(String::new());
                                    if let Some(cb) = preview_cb {
                                        cb.call((ck, preview));
                                    }
                                }
                                Err(e) => send_feedback.set(Some((false, e))),
                            }
                            uploading_media.set(false);
                        }
                    }
                }
            },

            if *drag_over.read() {
                div { class: "px-4 py-2 text-xs font-semibold text-blue-500 text-center",
                    "Drop file to encrypt (AES-256-GCM) and send via NIP-17"
                }
            }

            if let Some((is_success, message)) = send_feedback.read().clone() {
                div {
                    class: if is_success {
                        "mx-3 sm:mx-4 mt-2 p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs flex items-center gap-2"
                    } else {
                        "mx-3 sm:mx-4 mt-2 p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2"
                    },
                    AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    span { class: "flex-1", "{message}" }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss notice",
                        class: "p-0.5 rounded-full hover:bg-background/50 cursor-pointer",
                        onclick: move |_| send_feedback.set(None),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            if let Some((_, ref snippet)) = *reply_to.read() {
                div { class: "mx-3 sm:mx-4 mt-2 px-3 py-1.5 rounded-xl bg-muted/60 border-l-2 border-blue-500 text-xs flex items-center justify-between gap-2",
                    span { class: "truncate text-muted-foreground", "Replying to: \"{snippet}\"" }
                    button {
                        r#type: "button",
                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 cursor-pointer",
                        aria_label: "Cancel reply",
                        onclick: move |_| reply_to.set(None),
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            if has_staged_files {
                div { class: "mx-3 sm:mx-4 mt-2 p-2.5 rounded-xl border border-primary/25 bg-primary/8 space-y-2",
                    div { class: "flex items-center justify-between gap-2 text-[11px]",
                        span { class: "font-semibold text-foreground inline-flex items-center gap-1.5",
                            LockIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Staged encrypted attachments ({staged_files.read().len()}) — review and tap Send"
                        }
                        button {
                            r#type: "button",
                            disabled: *sending.read(),
                            class: "text-muted-foreground hover:text-destructive font-medium cursor-pointer disabled:opacity-50",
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
                                        key: "dm-st-{idx}-{f.name}",
                                        class: "inline-flex items-center gap-1.5 pl-2.5 pr-1.5 py-1 rounded-full border border-border bg-card text-xs text-foreground",
                                        FileIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                        span { class: "max-w-[160px] truncate font-medium", "{f.name}" }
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

            if *cw_enabled.read() {
                div { class: "mx-3 sm:mx-4 mt-2 px-3 py-1.5 rounded-xl bg-amber-500/10 border border-amber-500/25 flex items-center gap-2",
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

            div { class: "px-3 sm:px-4 py-2.5 flex items-end gap-2",
                input {
                    id: "{media_picker.input_id()}",
                    class: "hidden",
                    r#type: "file",
                    accept: "{DM_ATTACHMENT_SPEC.accept}",
                    onchange: move |_| media_picker.take_input(DM_ATTACHMENT_SPEC, on_media_picked.clone()),
                }

                // Left toolbar: Encrypted attachment, NIP-40 TTL popover, NIP-36 CW, EmojiPicker
                div { class: "flex items-center gap-1 shrink-0 pb-0.5 relative",
                    button {
                        r#type: "button",
                        class: "p-2 rounded-full border border-border/70 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 cursor-pointer",
                        disabled: *sending.read() || *uploading_media.read(),
                        title: "Send encrypted attachment (NIP-17)",
                        aria_label: "Send encrypted attachment",
                        onclick: move |_| media_picker.pick(DM_ATTACHMENT_SPEC, on_media_picked_btn.clone()),
                        if *uploading_media.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            FileIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    button {
                        r#type: "button",
                        class: if current_ttl.is_some() {
                            "inline-flex items-center gap-1 px-2 py-2 rounded-full border border-blue-500/50 bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[11px] font-semibold transition cursor-pointer"
                        } else {
                            "p-2 rounded-full border border-border/70 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        title: "Disappearing message timer (NIP-40)",
                        aria_label: "Disappearing message timer",
                        onclick: move |_| {
                            let next = !*show_ttl_menu.peek();
                            show_ttl_menu.set(next);
                        },
                        ClockIcon { class: "w-4 h-4".to_string() }
                        if let Some(lbl) = ttl_short {
                            span { "{lbl}" }
                        }
                    }

                    if *show_ttl_menu.read() {
                        PopoverBackdrop {
                            on_close: move |_| show_ttl_menu.set(false),
                            z_class: "z-30".to_string(),
                        }
                        div {
                            class: "absolute bottom-11 left-0 z-40 w-44 rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-xl py-1 text-xs",
                            onclick: move |e| e.stop_propagation(),
                            p { class: "px-3 py-1.5 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground",
                                "Disappearing timer"
                            }
                            for (opt, label) in [
                                (None, "Off"),
                                (Some(3600u64), "1 hour"),
                                (Some(86400u64), "24 hours"),
                                (Some(604800u64), "7 days"),
                            ] {
                                button {
                                    key: "ttl-{label}",
                                    r#type: "button",
                                    class: if current_ttl == opt {
                                        "w-full px-3 py-1.5 text-left bg-blue-500/12 text-blue-600 dark:text-blue-400 font-semibold flex items-center justify-between cursor-pointer"
                                    } else {
                                        "w-full px-3 py-1.5 text-left hover:bg-accent text-foreground flex items-center justify-between cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        expiration_secs.set(opt);
                                        show_ttl_menu.set(false);
                                    },
                                    span { "{label}" }
                                    if current_ttl == opt {
                                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: if *cw_enabled.read() {
                            "p-2 rounded-full border border-amber-500/50 bg-amber-500/12 text-amber-600 dark:text-amber-400 transition cursor-pointer"
                        } else {
                            "hidden sm:inline-flex p-2 rounded-full border border-border/70 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        title: "Add NIP-36 content warning",
                        aria_label: "Toggle content warning",
                        onclick: move |_| {
                            let next = !*cw_enabled.peek();
                            cw_enabled.set(next);
                        },
                        AlertTriangleIcon { class: "w-4 h-4".to_string() }
                    }

                    EmojiPicker {
                        icon_only: true,
                        disabled: *sending.read() || *uploading_media.read(),
                        on_emoji_selected: move |sel: EmojiSelection| {
                            let inserted = sel.insertion_text();
                            let next = format!("{}{}", message_input.peek(), inserted);
                            message_input.set(next.clone());
                            dms::set_dm_draft(&pubkey_for_emoji, next);
                        },
                    }
                }

                // Multiline textarea (Enter sends, Shift+Enter inserts newline)
                textarea {
                    rows: "1",
                    class: "flex-1 min-w-0 max-h-36 min-h-[38px] px-3.5 py-2 text-sm rounded-2xl border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-none scrollbar-minimal leading-snug",
                    placeholder: if *uploading_media.read() {
                        "Encrypting & uploading attachment…"
                    } else {
                        "Write a message… (Shift+Enter for new line)"
                    },
                    disabled: *uploading_media.read(),
                    value: "{message_input.read()}",
                    oninput: move |evt| {
                        let val = evt.value();
                        message_input.set(val.clone());
                        dms::set_dm_draft(&pubkey_for_draft_save, val);
                    },
                    onkeydown: move |evt| {
                        if evt.key() == Key::Enter && !evt.modifiers().shift() {
                            evt.prevent_default();
                            do_send(pubkey_for_input.clone());
                        }
                    },
                }

                button {
                    r#type: "button",
                    aria_label: "Send message",
                    class: "p-2.5 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white shadow-sm shadow-blue-500/25 transition cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed shrink-0",
                    disabled: !can_send,
                    onclick: move |_| do_send(pubkey_for_send.clone()),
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
