use super::message_bubble::MessageBubble;
use super::modals::{DmDeliveryModal, GroupParticipantsSheet};
use super::{
    conversation_display_name, is_verified_subject_change_notice, subject_tag_value, ReportTarget,
    ZapTarget, DM_ATTACHMENT_SPEC,
};
use crate::components::chat::{format_chat_day_label, ChatDateDivider, ChatTimeline};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon,
    ClockIcon, EditSquareIcon, EyeOffIcon, FileIcon, FlagIcon, InfoIcon, LockIcon, MicrophoneIcon,
    MoreHorizontalIcon, PhoneCallIcon, PinIcon, RefreshIcon, SearchIcon, SendIcon, ShieldIcon,
    SpinnerIcon, TrashIcon, UsersIcon, VideoIcon, VolumeIcon, VolumeXIcon, XIcon, ZapOutlineIcon,
};
use crate::components::modal::ModalSize;
use crate::components::{
    EmojiPicker, Modal, Nip05Badge, PopoverBackdrop, UserAvatar, VoiceRecorder, WotAuthorCue,
    ZapModal,
};
use crate::hooks::{use_file_picker, use_stale_guard::use_stale_guard, FilePicked, PickedFile};
use crate::routes::Route;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, dms, profiles};
use crate::utils::custom_emoji::EmojiSelection;
use crate::utils::format::format_npub_short;
use crate::utils::media::mime_type_from_filename;
use crate::utils::nip36;
use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostrblue_core::stores::call_store;
use nostrblue_core::stores::ui::settings_store;
use nostrblue_protocol::nips::nip_ac::CallType;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::prelude::EventId;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

fn parse_call_peer_pubkeys(convo_key: &str, own_pubkey: &str) -> Vec<String> {
    let mut peers: Vec<String> = convo_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(own_pubkey))
        .map(str::to_string)
        .collect();
    peers.sort();
    peers.dedup();
    peers
}

#[component]
pub(super) fn ConversationView(
    pubkey: String,
    #[props(default = false)] is_request: bool,
    #[props(default = false)] loading_older: bool,
    staged_files: Signal<Vec<PickedFile>>,
    #[props(default = None)] initial_jump_msg_id: Option<EventId>,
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
    let mut delivery_modal_record = use_signal(|| Option::<(EventId, dms::DmDeliveryRecord)>::None);
    let mut show_participants_sheet = use_signal(|| false);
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
    let mut retrying_decrypt_ids = use_signal(HashSet::<EventId>::new);
    let mut unwrapping_deferred = use_signal(|| false);
    let mut auto_unwrap_attempted = use_signal(HashSet::<String>::new);
    let mut in_convo_search_open = use_signal(|| false);
    let mut in_convo_search_query = use_signal(String::new);
    let mut active_search_match_idx = use_signal(|| 0usize);
    let mut active_highlight_msg_id = use_signal(|| initial_jump_msg_id);
    let mut delete_confirm_target = use_signal(|| Option::<(EventId, String)>::None);
    let mut deleting_ids = use_signal(HashSet::<EventId>::new);
    let mut expiry_clock = use_signal(crate::platform::timestamp::now_secs);
    let expiry_guard = use_stale_guard();

    let is_group = pubkey.contains(',');
    let pubkey_for_inbox = pubkey.clone();
    let pubkey_for_effect = pubkey.clone();
    let pubkey_for_memo = pubkey.clone();
    let pubkey_for_display = pubkey.clone();
    let pubkey_for_recheck = pubkey.clone();
    let pubkey_for_jump = pubkey.clone();

    // O(1) per-conversation subscription via `GlobalEntityStore`.
    let convo_snapshot = dms::get_conversation(&pubkey_for_display);
    let convo_msg_count = convo_snapshot
        .as_ref()
        .map(|c| c.messages.len())
        .unwrap_or(0);
    let _convo_rev = *dms::CONVERSATIONS_REVISION.read();
    let deferred_wrap_count = dms::deferred_remote_wrap_count();

    use_effect(use_reactive(
        (&pubkey_for_inbox, &is_request),
        move |(pk, req)| {
            let stamp = inbox_guard.bump();
            missing_inbox_peers.set(Vec::new());
            show_participants_sheet.set(false);
            dms::mark_conversation_read(&pk);
            spawn(async move {
                // W2-P1-13: Never auto-prefetch stranger profiles while the
                // thread is an unaccepted NIP-17 Message Request.
                if !req {
                    let peers: Vec<String> = pk
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if !peers.is_empty() {
                        profiles::prefetch_profiles(peers).await;
                    }
                }
                let missing = dms::check_recipients_missing_inbox_relays(&pk).await;
                if inbox_guard.is_stale(stamp) {
                    return;
                }
                missing_inbox_peers.set(missing);
            });
        },
    ));

    // Hydrate NIP-37 encrypted cloud DM drafts once per signed-in session.
    use_effect(use_reactive(
        (
            &*crate::stores::nostr_client::HAS_SIGNER.read(),
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
        ),
        move |(has_signer, relays_ready)| {
            if !has_signer || !relays_ready {
                return;
            }
            spawn(async move {
                if let Err(e) = dms::hydrate_cloud_dm_drafts_once().await {
                    log::debug!("NIP-37 DM draft hydration skipped: {e}");
                }
            });
        },
    ));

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
                in_convo_search_open.set(false);
                in_convo_search_query.set(String::new());
                active_search_match_idx.set(0);
                delete_confirm_target.set(None);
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
                            Ok(content) => {
                                decrypted.push((msg, dms::DecryptedMessageBody::Plaintext(content)));
                            }
                            Err(err) => {
                                let retryable = dms::is_decrypt_error_retryable(&msg, &err);
                                decrypted.push((
                                    msg,
                                    dms::DecryptedMessageBody::DecryptFailed {
                                        reason: err.to_string(),
                                        retryable,
                                    },
                                ));
                            }
                        }
                    }
                    if decrypt_guard.is_stale(stamp) {
                        return;
                    }
                    if !decrypted.is_empty() || switched_thread {
                        dms::merge_decrypted_for_partner(pk.clone(), decrypted);
                    }
                } else if dms::deferred_remote_wrap_count() > 0
                    && !auto_unwrap_attempted.peek().contains(&pk)
                    && !*unwrapping_deferred.peek()
                {
                    // Lazy on-demand unwrap when opening a conversation whose wraps
                    // were deferred on a remote signer (`A#3`).
                    auto_unwrap_attempted.write().insert(pk.clone());
                    unwrapping_deferred.set(true);
                    let _ = dms::unwrap_deferred_wraps_batch(25).await;
                    unwrapping_deferred.set(false);
                }
                if !decrypt_guard.is_stale(stamp) {
                    decrypt_loading.set(false);
                }
            });
        },
    ));

    let partner_messages = use_memo(use_reactive(&pubkey_for_memo, move |pk| {
        let _tick = *expiry_clock.read();
        dms::get_decrypted_for_partner_tracked(&pk)
    }));

    // W2-P1-14: Deadline-driven live expiry wake so open NIP-17 conversations
    // vanish expired disappearing messages immediately and sweep caches/index.
    use_effect(move || {
        let _tick = *expiry_clock.read();
        let msgs = partner_messages.read();
        let now = crate::platform::timestamp::now_secs();
        let next_exp = msgs
            .iter()
            .filter_map(|(m, _)| m.expiration_at())
            .filter(|&exp| exp > now)
            .min();
        drop(msgs);
        let stamp = expiry_guard.bump();
        if let Some(earliest) = next_exp {
            let wait_secs = earliest.saturating_sub(now).clamp(1, 3_600);
            let wait_ms = (wait_secs as u32).saturating_mul(1_000);
            spawn(async move {
                crate::platform::timer::sleep_ms(wait_ms).await;
                if !expiry_guard.is_stale(stamp) {
                    let _ = dms::sweep_expired_messages();
                    expiry_clock.set(crate::platform::timestamp::now_secs());
                }
            });
        }
    });

    // Jump & highlight a specific message requested by global sidebar search.
    use_effect(use_reactive(
        (&pubkey_for_jump, &initial_jump_msg_id),
        move |(pk, jump_opt)| {
            active_highlight_msg_id.set(jump_opt);
            if let Some(target_id) = jump_opt {
                let loaded = dms::DECRYPTED_BY_PARTNER
                    .resolve()
                    .peek_entry(&pk)
                    .unwrap_or_default();
                if let Some(pos) = loaded.iter().position(|(m, _)| m.id() == target_id) {
                    let needed = loaded.len().saturating_sub(pos).max(80);
                    let cur_limit = *visible_msg_limit.peek();
                    if cur_limit < needed {
                        visible_msg_limit.set(needed);
                    }
                } else {
                    visible_msg_limit.set(loaded.len().max(200));
                }
                pending_scroll_target.set(Some(format!("dm-msg-{}", target_id.to_hex())));
            }
        },
    ));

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

    let _expiry_now = *expiry_clock.read();
    let all_msgs_raw = partner_messages.read();
    let deleting_snapshot = deleting_ids.read().clone();
    let active_msgs: Vec<&(dms::ConversationMessage, dms::DecryptedMessageBody)> = all_msgs_raw
        .iter()
        .filter(|(m, _)| !m.is_expired() && !deleting_snapshot.contains(&m.id()))
        .collect();
    let total_msg_count = active_msgs.len();
    let (visible_range, hidden_earlier) =
        crate::hooks::compute_chat_tail_window(total_msg_count, *visible_msg_limit.read());
    let has_more_timeline =
        hidden_earlier > 0 || *dms::DM_HAS_MORE_HISTORY.read() || deferred_wrap_count > 0;
    let my_pubkey = auth_store::get_pubkey().unwrap_or_default();
    let call_peers = parse_call_peer_pubkeys(&pubkey_for_display, &my_pubkey);
    let call_peers_voice = call_peers.clone();
    let call_peers_video = call_peers.clone();
    let calls_enabled_setting = settings_store::SETTINGS.read().calls.calls_enabled;
    let call_in_progress = *nostrblue_core::lifecycle::CALL_OVERLAY_ACTIVE.read();
    let toast_voice_call = toast;
    let toast_video_call = toast;

    // In-conversation decrypted search hits + active highlighted target.
    let search_is_open = *in_convo_search_open.read();
    let search_query_now = in_convo_search_query.read().clone();
    let search_hits: Vec<dms::DmMessageSearchHit> =
        if search_is_open && !search_query_now.trim().is_empty() {
            let owned_slice: Vec<(dms::ConversationMessage, dms::DecryptedMessageBody)> =
                active_msgs.iter().map(|entry| (*entry).clone()).collect();
            dms::search_conversation_messages(&pubkey_for_display, &owned_slice, &search_query_now)
        } else {
            Vec::new()
        };
    let search_hit_ids: Vec<EventId> = search_hits
        .iter()
        .filter_map(|h| h.message_id)
        .collect();
    let matched_msg_ids: HashSet<EventId> = search_hit_ids.iter().copied().collect();
    let clamped_match_idx = if search_hit_ids.is_empty() {
        0
    } else {
        (*active_search_match_idx.read()).min(search_hit_ids.len() - 1)
    };
    let focused_match_id: Option<EventId> = if search_is_open && !search_hit_ids.is_empty() {
        Some(search_hit_ids[clamped_match_idx])
    } else {
        *active_highlight_msg_id.read()
    };
    let active_msg_ids_for_jump: Vec<EventId> = active_msgs.iter().map(|(m, _)| m.id()).collect();
    let search_hit_ids_prev = search_hit_ids.clone();
    let search_hit_ids_next = search_hit_ids.clone();
    let search_hit_ids_key = search_hit_ids.clone();
    let active_ids_prev = active_msg_ids_for_jump.clone();
    let active_ids_next = active_msg_ids_for_jump.clone();
    let active_ids_key = active_msg_ids_for_jump.clone();
    let active_ids_input = active_msg_ids_for_jump;
    let pk_for_search_input = pubkey_for_display.clone();

    let msg_lookup: HashMap<EventId, String> = active_msgs
        .iter()
        .map(|(m, body)| {
            let text = body
                .as_plaintext()
                .unwrap_or("Unable to decrypt message")
                .to_string();
            (m.id(), text)
        })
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
                            aria_label: "{tr(\"common.back\")}",
                            title: "{tr(\"common.back\")}",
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
                        // W2-P1-13: Zero-fetch privacy wall — never trigger remote
                        // avatar loads for unaccepted NIP-17 Message Requests.
                        UserAvatar {
                            picture: (!is_request).then_some(avatar_picture).flatten(),
                            name: display_name.clone(),
                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                            author_pubkey: (!is_request).then_some(pubkey_for_display.clone()),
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
                                    "{tr(\"common.save\")}"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2 py-1 text-xs rounded-full border border-border text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| editing_subject.set(false),
                                    "{tr(\"common.cancel\")}"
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
                                        aria_label: "{tr(\"common.edit\")}",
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
                                    if is_request {
                                        // W2-P1-13: Suppress outbound NIP-05 HTTPS
                                        // verification requests on unaccepted Message Requests.
                                        span { "{nip05_id}" }
                                    } else {
                                        Nip05Badge {
                                            pubkey: pubkey_for_display.clone(),
                                            nip05: nip05_id.clone(),
                                            show_address: true,
                                        }
                                    }
                                }
                            } else if is_group {
                                button {
                                    r#type: "button",
                                    class: "text-[11px] text-muted-foreground hover:text-foreground inline-flex items-center gap-1 transition cursor-pointer truncate",
                                    title: "View group participants & NIP-17 inbox readiness",
                                    onclick: move |_| show_participants_sheet.set(true),
                                    span {
                                        "NIP-17 encrypted group · {convo_snapshot.as_ref().map(|c| c.participants.len() + 1).unwrap_or(2)} participants"
                                    }
                                }
                            }
                        }
                    }
                }

                // Right thread controls
                div { class: "flex items-center gap-1 shrink-0",
                    if !call_peers.is_empty() {
                        button {
                            r#type: "button",
                            aria_label: "Start voice call",
                            title: if calls_enabled_setting {
                                "Start voice call (NIP-AC)"
                            } else {
                                "Voice call (enable WebRTC calls in Settings → Messages)"
                            },
                            disabled: call_in_progress,
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-45 cursor-pointer",
                            onclick: move |_| {
                                let t = toast_voice_call;
                                if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                    t.info(
                                        "WebRTC calls are off".to_string(),
                                        ToastOptions::new()
                                            .description("Enable Audio & Video Calls in Settings → Messages & Protocols (/settings/messages).")
                                            .duration(Duration::from_secs(5)),
                                    );
                                    return;
                                }
                                let peers = call_peers_voice.clone();
                                spawn(async move {
                                    if let Err(err) = call_store::start_call(peers, CallType::Voice).await {
                                        t.error(
                                            "Couldn't start voice call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            PhoneCallIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Start video call",
                            title: if calls_enabled_setting {
                                "Start video call (NIP-AC)"
                            } else {
                                "Video call (enable WebRTC calls in Settings → Messages)"
                            },
                            disabled: call_in_progress,
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-45 cursor-pointer",
                            onclick: move |_| {
                                let t = toast_video_call;
                                if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                    t.info(
                                        "WebRTC calls are off".to_string(),
                                        ToastOptions::new()
                                            .description("Enable Audio & Video Calls in Settings → Messages & Protocols (/settings/messages).")
                                            .duration(Duration::from_secs(5)),
                                    );
                                    return;
                                }
                                let peers = call_peers_video.clone();
                                spawn(async move {
                                    if let Err(err) = call_store::start_call(peers, CallType::Video).await {
                                        t.error(
                                            "Couldn't start video call".to_string(),
                                            ToastOptions::new()
                                                .description(err)
                                                .duration(Duration::from_secs(4)),
                                        );
                                    }
                                });
                            },
                            VideoIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "{tr(\"common.search\")}",
                        title: "{tr(\"common.search\")}",
                        class: if search_is_open {
                            "p-2 rounded-full bg-accent text-foreground transition cursor-pointer"
                        } else {
                            "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !*in_convo_search_open.peek();
                            in_convo_search_open.set(next);
                            if !next {
                                in_convo_search_query.set(String::new());
                                active_search_match_idx.set(0);
                                active_highlight_msg_id.set(None);
                            }
                        },
                        SearchIcon { class: "w-4 h-4".to_string() }
                    }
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
                        aria_label: "{tr(\"nav.more\")}",
                        title: "{tr(\"nav.more\")}",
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

            // In-conversation decrypted message search bar
            if search_is_open {
                div { class: "shrink-0 px-3 sm:px-4 py-2 border-b border-border/70 bg-card/80 flex items-center gap-2",
                    div { class: "relative flex-1 min-w-0 flex items-center",
                        SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 pointer-events-none".to_string() }
                        input {
                            r#type: "text",
                            aria_label: "Search messages in conversation",
                            placeholder: "{tr(\"dms.search_placeholder\")}",
                            value: "{in_convo_search_query}",
                            class: "w-full pl-8 pr-3 py-1.5 text-xs sm:text-sm rounded-full border border-border bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            oninput: move |evt| {
                                let val = evt.value();
                                in_convo_search_query.set(val.clone());
                                if val.trim().is_empty() {
                                    active_search_match_idx.set(0);
                                    return;
                                }
                                let deleting_now = deleting_ids.peek().clone();
                                let candidate_msgs: Vec<(dms::ConversationMessage, dms::DecryptedMessageBody)> =
                                    partner_messages
                                        .peek()
                                        .iter()
                                        .filter(|(m, _)| !m.is_expired() && !deleting_now.contains(&m.id()))
                                        .cloned()
                                        .collect();
                                let hits = dms::search_conversation_messages(
                                    &pk_for_search_input,
                                    &candidate_msgs,
                                    &val,
                                );
                                if let Some(last_hit) = hits.last()
                                    && let Some(target_id) = last_hit.message_id
                                {
                                    let newest_idx = hits.len().saturating_sub(1);
                                    active_search_match_idx.set(newest_idx);
                                    if let Some(pos) = active_ids_input.iter().position(|id| *id == target_id) {
                                        let needed = active_ids_input.len().saturating_sub(pos).max(80);
                                        let cur_limit = *visible_msg_limit.peek();
                                        if cur_limit < needed {
                                            visible_msg_limit.set(needed);
                                        }
                                    }
                                    pending_scroll_target.set(Some(format!("dm-msg-{}", target_id.to_hex())));
                                } else {
                                    active_search_match_idx.set(0);
                                }
                            },
                            onkeydown: move |evt| {
                                if evt.key() == Key::Escape {
                                    in_convo_search_open.set(false);
                                    in_convo_search_query.set(String::new());
                                    active_search_match_idx.set(0);
                                    active_highlight_msg_id.set(None);
                                } else if evt.key() == Key::Enter && !search_hit_ids_key.is_empty() {
                                    evt.prevent_default();
                                    let len = search_hit_ids_key.len();
                                    let cur = (*active_search_match_idx.peek()).min(len - 1);
                                    let next_idx = if evt.modifiers().shift() {
                                        if cur == 0 { len - 1 } else { cur - 1 }
                                    } else {
                                        (cur + 1) % len
                                    };
                                    active_search_match_idx.set(next_idx);
                                    let target_id = search_hit_ids_key[next_idx];
                                    if let Some(pos) = active_ids_key.iter().position(|id| *id == target_id) {
                                        let needed = active_ids_key.len().saturating_sub(pos).max(80);
                                        let cur_limit = *visible_msg_limit.peek();
                                        if cur_limit < needed {
                                            visible_msg_limit.set(needed);
                                        }
                                    }
                                    pending_scroll_target.set(Some(format!("dm-msg-{}", target_id.to_hex())));
                                }
                            },
                        }
                    }
                    if !search_query_now.trim().is_empty() {
                        span { class: "text-[11px] font-medium text-muted-foreground tabular-nums shrink-0",
                            if search_hit_ids.is_empty() {
                                "0 matches"
                            } else {
                                "{clamped_match_idx + 1} / {search_hit_ids.len()}"
                            }
                        }
                    }
                    div { class: "flex items-center gap-0.5 shrink-0",
                        button {
                            r#type: "button",
                            aria_label: "Previous match",
                            title: "Previous match",
                            disabled: search_hit_ids.is_empty(),
                            class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-40 transition cursor-pointer",
                            onclick: move |_| {
                                if search_hit_ids_prev.is_empty() {
                                    return;
                                }
                                let len = search_hit_ids_prev.len();
                                let cur = (*active_search_match_idx.peek()).min(len - 1);
                                let prev_idx = if cur == 0 { len - 1 } else { cur - 1 };
                                active_search_match_idx.set(prev_idx);
                                let target_id = search_hit_ids_prev[prev_idx];
                                if let Some(pos) = active_ids_prev.iter().position(|id| *id == target_id) {
                                    let needed = active_ids_prev.len().saturating_sub(pos).max(80);
                                    let cur_limit = *visible_msg_limit.peek();
                                    if cur_limit < needed {
                                        visible_msg_limit.set(needed);
                                    }
                                }
                                pending_scroll_target.set(Some(format!("dm-msg-{}", target_id.to_hex())));
                            },
                            ChevronUpIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "{tr(\"common.next\")}",
                            title: "{tr(\"common.next\")}",
                            disabled: search_hit_ids.is_empty(),
                            class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-40 transition cursor-pointer",
                            onclick: move |_| {
                                if search_hit_ids_next.is_empty() {
                                    return;
                                }
                                let len = search_hit_ids_next.len();
                                let cur = (*active_search_match_idx.peek()).min(len - 1);
                                let next_idx = (cur + 1) % len;
                                active_search_match_idx.set(next_idx);
                                let target_id = search_hit_ids_next[next_idx];
                                if let Some(pos) = active_ids_next.iter().position(|id| *id == target_id) {
                                    let needed = active_ids_next.len().saturating_sub(pos).max(80);
                                    let cur_limit = *visible_msg_limit.peek();
                                    if cur_limit < needed {
                                        visible_msg_limit.set(needed);
                                    }
                                }
                                pending_scroll_target.set(Some(format!("dm-msg-{}", target_id.to_hex())));
                            },
                            ChevronDownIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "{tr(\"common.close\")}",
                            title: "{tr(\"common.close\")}",
                            class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                in_convo_search_open.set(false);
                                in_convo_search_query.set(String::new());
                                active_search_match_idx.set(0);
                                active_highlight_msg_id.set(None);
                            },
                            XIcon { class: "w-4 h-4".to_string() }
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

            // Deferred remote-signer wraps banner (`A#3`): lets NIP-07/46/55 users
            // decrypt older wraps in bounded batches on demand.
            if deferred_wrap_count > 0 {
                div { class: "shrink-0 px-4 py-2 bg-muted/60 border-b border-border/60 text-xs flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 text-muted-foreground min-w-0",
                        LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "truncate",
                            "{deferred_wrap_count} encrypted message(s) queued to avoid signer prompt storms."
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: *unwrapping_deferred.read(),
                        class: "shrink-0 inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-foreground font-medium transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            if *unwrapping_deferred.peek() {
                                return;
                            }
                            unwrapping_deferred.set(true);
                            spawn(async move {
                                let _ = dms::unwrap_deferred_wraps_batch(25).await;
                                unwrapping_deferred.set(false);
                            });
                        },
                        if *unwrapping_deferred.read() {
                            SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                            span { "Decrypting…" }
                        } else {
                            RefreshIcon { class: "w-3 h-3".to_string() }
                            span { "Decrypt next batch" }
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
                        for (msg, body) in slice.iter().copied() {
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

                                let plaintext_opt = body.as_plaintext();
                                let is_subject_notice = plaintext_opt.is_some_and(|text| {
                                    is_verified_subject_change_notice(
                                        msg,
                                        text,
                                        prev_subject.as_deref(),
                                    )
                                });
                                if let Some(subj) = subject_tag_value(msg) {
                                    prev_subject = Some(subj);
                                }

                                if is_subject_notice {
                                    let notice_text = plaintext_opt.unwrap_or_default();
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
                                                    "{actor_name}: {notice_text}"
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
                                    let bubble_withhold_remote =
                                        is_request || (!is_mine && is_group && !sender_trusted_for_auto);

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
                                    let convo_key_for_unreact = pubkey_for_display.clone();
                                    let convo_key_for_retry_decrypt = pubkey_for_display.clone();
                                    let my_pubkey_for_react = my_pubkey.clone();
                                    let msg_for_retry_decrypt = msg.clone();
                                    let reactions_for_msg: Vec<dms::DmReaction> = convo_snapshot
                                        .as_ref()
                                        .and_then(|c| c.reactions.get(&msg_id))
                                        .cloned()
                                        .unwrap_or_default();
                                    let is_search_match = matched_msg_ids.contains(&msg_id);
                                    let is_active_search_match = focused_match_id == Some(msg_id);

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

                                    let content_text = plaintext_opt.unwrap_or_default().to_string();
                                    let decrypt_error = match body {
                                        dms::DecryptedMessageBody::DecryptFailed {
                                            reason,
                                            retryable,
                                        } => Some((reason.clone(), *retryable)),
                                        dms::DecryptedMessageBody::Plaintext(_) => None,
                                    };
                                    let is_retrying_decrypt =
                                        retrying_decrypt_ids.read().contains(&msg_id);
                                    let reply_snippet_src = if content_text.is_empty() {
                                        "Encrypted message".to_string()
                                    } else {
                                        content_text.clone()
                                    };
                                    let copy_src = content_text.clone();
                                    let delete_snippet_src = reply_snippet_src.clone();
                                    let sender_for_zap = sender_hex.clone();
                                    let sender_for_report = sender_hex.clone();
                                    let msg_hex_for_report = msg_id.to_hex();
                                    let toast_copy = toast;
                                    let toast_react = toast;
                                    let toast_unreact = toast;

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
                                                        content: content_text,
                                                        is_mine,
                                                        is_group,
                                                        grouped_with_prev,
                                                        withhold_remote: bubble_withhold_remote,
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
                                                        decrypt_error,
                                                        retrying_decrypt: is_retrying_decrypt,
                                                        is_search_match,
                                                        is_active_search_match,
                                                        deleting: false,
                                                        on_retry_decrypt: move |_| {
                                                            let pk = convo_key_for_retry_decrypt.clone();
                                                            let retry_msg = msg_for_retry_decrypt.clone();
                                                            if retrying_decrypt_ids.peek().contains(&msg_id) {
                                                                return;
                                                            }
                                                            retrying_decrypt_ids.write().insert(msg_id);
                                                            spawn(async move {
                                                                let next_body = match dms::retry_decrypt_dm(&retry_msg).await {
                                                                    Ok(plain) => dms::DecryptedMessageBody::Plaintext(plain),
                                                                    Err(err) => {
                                                                        let retryable = dms::is_decrypt_error_retryable(&retry_msg, &err);
                                                                        dms::DecryptedMessageBody::DecryptFailed {
                                                                            reason: err.to_string(),
                                                                            retryable,
                                                                        }
                                                                    }
                                                                };
                                                                dms::upsert_decrypted_body(pk, retry_msg, next_body);
                                                                retrying_decrypt_ids.write().remove(&msg_id);
                                                            });
                                                        },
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
                                                        on_delete: move |_| {
                                                            let snippet: String = delete_snippet_src.chars().take(100).collect();
                                                            delete_confirm_target.set(Some((msg_id, snippet)));
                                                        },
                                                        on_inspect_delivery: move |_| {
                                                            if let Some(ref rec) = delivery_rec {
                                                                delivery_modal_record.set(Some((msg_id, rec.clone())));
                                                            }
                                                        },
                                                        on_retry_delivery: move |_| {
                                                            spawn(async move {
                                                                if let Err(e) = dms::retry_dm(msg_id).await {
                                                                    send_feedback.set(Some((false, format!("Retry failed: {e}"))));
                                                                }
                                                            });
                                                        },
                                                        on_react: move |sel: EmojiSelection| {
                                                            let ck = convo_key_for_react.clone();
                                                            let t = toast_react;
                                                            let my_pk = my_pubkey_for_react.clone();
                                                            let (emoji_text, custom_opt) = match sel {
                                                                EmojiSelection::Native { emoji } => (emoji, None),
                                                                EmojiSelection::Custom { shortcode, url, .. } => {
                                                                    (format!(":{shortcode}:"), Some((shortcode, url)))
                                                                }
                                                            };
                                                            let norm_clicked = dms::normalize_dm_reaction_emoji(&emoji_text);
                                                            let existing_own_rx = dms::CONVERSATIONS
                                                                .resolve()
                                                                .peek_entry(&ck)
                                                                .and_then(|c| c.reactions.get(&msg_id).cloned())
                                                                .and_then(|list| {
                                                                    list.into_iter().find(|r| {
                                                                        r.sender.to_hex().eq_ignore_ascii_case(&my_pk)
                                                                            && dms::normalize_dm_reaction_emoji(&r.emoji) == norm_clicked
                                                                    })
                                                                })
                                                                .map(|r| r.rumor_id);
                                                            spawn(async move {
                                                                if let Some(rx_id) = existing_own_rx {
                                                                    if let Err(e) = dms::unreact_dm_message(ck, msg_id, rx_id).await {
                                                                        log::warn!("Failed to remove private DM reaction: {}", e);
                                                                        send_feedback.set(Some((false, format!("Remove reaction failed: {e}"))));
                                                                        t.error(
                                                                            "Failed to remove reaction".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(e)
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                } else {
                                                                    let react_res = if custom_opt.is_some() {
                                                                        dms::send_dm_reaction_with_custom_emoji(
                                                                            ck,
                                                                            msg_id,
                                                                            emoji_text,
                                                                            custom_opt,
                                                                        )
                                                                        .await
                                                                    } else {
                                                                        dms::send_dm_reaction(
                                                                            ck,
                                                                            msg_id,
                                                                            emoji_text,
                                                                        )
                                                                        .await
                                                                    };
                                                                    if let Err(e) = react_res {
                                                                        log::warn!("Failed to send private DM reaction: {}", e);
                                                                        send_feedback.set(Some((false, format!("Reaction failed: {e}"))));
                                                                        t.error(
                                                                            "Reaction failed".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(e)
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        on_unreact: move |reaction_rumor_id: EventId| {
                                                            let ck = convo_key_for_unreact.clone();
                                                            let t = toast_unreact;
                                                            spawn(async move {
                                                                if let Err(e) = dms::unreact_dm_message(
                                                                    ck,
                                                                    msg_id,
                                                                    reaction_rumor_id,
                                                                )
                                                                .await
                                                                {
                                                                    log::warn!("Failed to remove private DM reaction: {}", e);
                                                                    send_feedback.set(Some((false, format!("Remove reaction failed: {e}"))));
                                                                    t.error(
                                                                        "Failed to remove reaction".to_string(),
                                                                        ToastOptions::new()
                                                                            .description(e)
                                                                            .duration(Duration::from_secs(4)),
                                                                    );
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
                                let missing = dms::recipients_missing_dm_relays(&pk).await;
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

            if let Some((modal_rumor_id, rec)) = delivery_modal_record.read().clone() {
                DmDeliveryModal {
                    rumor_id: Some(modal_rumor_id),
                    record: rec,
                    on_retry: move |_| {
                        spawn(async move {
                            if let Err(e) = dms::retry_dm(modal_rumor_id).await {
                                send_feedback.set(Some((false, format!("Retry failed: {e}"))));
                            }
                        });
                    },
                    on_close: move |_| delivery_modal_record.set(None),
                }
            }

            if *show_participants_sheet.read() && is_group {
                GroupParticipantsSheet {
                    participants: convo_snapshot
                        .as_ref()
                        .map(|c| c.participants.clone())
                        .unwrap_or_default(),
                    subject: convo_snapshot.as_ref().and_then(|c| c.subject.clone()),
                    on_close: move |_| show_participants_sheet.set(false),
                }
            }

            if let Some((del_msg_id, del_preview)) = delete_confirm_target.read().clone() {
                {
                    let ck_del = pubkey_for_display.clone();
                    let toast_del = toast;
                    rsx! {
                        DeleteDmConfirmModal {
                            preview: del_preview,
                            on_cancel: move |_| delete_confirm_target.set(None),
                            on_confirm: move |_| {
                                delete_confirm_target.set(None);
                                if deleting_ids.peek().contains(&del_msg_id) {
                                    return;
                                }
                                deleting_ids.write().insert(del_msg_id);
                                if reply_to.peek().as_ref().is_some_and(|(rid, _)| *rid == del_msg_id) {
                                    reply_to.set(None);
                                }
                                let ck = ck_del.clone();
                                let t = toast_del;
                                spawn(async move {
                                    match dms::delete_dm_message(ck, del_msg_id).await {
                                        Ok(()) => {
                                            deleting_ids.write().remove(&del_msg_id);
                                            t.success(
                                                "Message deleted".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            );
                                        }
                                        Err(e) => {
                                            deleting_ids.write().remove(&del_msg_id);
                                            log::warn!("Private DM delete failed: {}", e);
                                            send_feedback.set(Some((false, format!("Delete failed: {e}"))));
                                            t.error(
                                                "Failed to delete message".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(4)),
                                            );
                                        }
                                    }
                                });
                            },
                        }
                    }
                }
            }

            if let Some(zt) = zap_target.read().clone() {
                ZapModal {
                    recipient_pubkey: zt.pubkey,
                    recipient_name: zt.name,
                    lud16: zt.lud16,
                    lud06: zt.lud06,
                    event_id: None,
                    initial_visibility: Some(crate::utils::nips::dip03::ZapVisibility::NonZap),
                    on_close: move |_| zap_target.set(None),
                }
            }
        }
    }
}

#[component]
fn DeleteDmConfirmModal(
    preview: String,
    on_confirm: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            title: Some("Delete encrypted message?".to_string()),
            size: Some(ModalSize::Sm),
            on_close: move |_| on_cancel.call(()),
            div { class: "p-4 space-y-4",
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "This sends a private NIP-09 deletion request wrapped to every participant's inbox relays to remove the message across your devices and theirs."
                }
                if !preview.trim().is_empty() {
                    div { class: "p-2.5 rounded-xl bg-muted/60 border border-border text-xs text-foreground break-words line-clamp-3",
                        "\"{preview}\""
                    }
                }
                div { class: "flex items-center justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| on_cancel.call(()),
                        "{tr(\"common.cancel\")}"
                    }
                    button {
                        r#type: "button",
                        title: "{tr(\"common.confirm\")}",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-destructive text-white hover:bg-destructive/90 text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| on_confirm.call(()),
                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                        "{tr(\"common.delete\")}"
                    }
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
    let mut show_voice_recorder = use_signal(|| false);
    let mut cw_enabled = use_signal(|| false);
    let mut cw_reason = use_signal(String::new);
    let feedback_version = use_stale_guard();
    let draft_save_guard = use_stale_guard();
    let mut cloud_draft_note = use_signal(|| Option::<&'static str>::None);
    let mut last_cloud_saved = use_signal(HashMap::<String, String>::new);

    let pk_for_draft_load = pubkey.clone();
    use_effect(use_reactive(&pk_for_draft_load, move |pk| {
        draft_save_guard.bump();
        cloud_draft_note.set(None);
        message_input.set(dms::get_dm_draft_peek(&pk));
        expiration_secs.set(None);
        show_ttl_menu.set(false);
        show_voice_recorder.set(false);
        cw_enabled.set(false);
        cw_reason.set(String::new());
    }));

    // If NIP-37 cloud draft hydration finishes after this composer mounted and
    // the input is still blank, populate it seamlessly without overwriting typing.
    let synced_draft_for_room = dms::get_dm_draft_tracked(&pubkey);
    use_effect(use_reactive(&synced_draft_for_room, move |hydrated| {
        if message_input.peek().trim().is_empty() && !hydrated.trim().is_empty() {
            message_input.set(hydrated);
        }
    }));

    let subject_for_cloud_draft = subject.clone();
    let schedule_cloud_draft_save = move |convo_key: String, next_text: String| {
        let mut cloud_draft_note = cloud_draft_note;
        let mut last_cloud_saved = last_cloud_saved;
        let stamp = draft_save_guard.bump();
        let session_gen = auth_store::session_generation();
        let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
        let active_subject = subject_for_cloud_draft.clone();
        spawn(async move {
            crate::platform::timer::sleep_ms(1800).await;
            if draft_save_guard.is_stale(stamp)
                || !auth_store::session_current(session_gen)
                || !*crate::stores::nostr_client::HAS_SIGNER.peek()
            {
                return;
            }
            if next_text.trim().is_empty() {
                let had_cloud = dms::has_synced_cloud_dm_draft(&convo_key)
                    || last_cloud_saved.peek().contains_key(&convo_key);
                if had_cloud {
                    let _ = dms::delete_cloud_dm_draft(&convo_key).await;
                    last_cloud_saved.write().remove(&convo_key);
                    if !draft_save_guard.is_stale(stamp) {
                        cloud_draft_note.set(None);
                    }
                }
                return;
            }
            if last_cloud_saved.peek().get(&convo_key).map(String::as_str)
                == Some(next_text.as_str())
            {
                return;
            }
            cloud_draft_note.set(Some("Saving encrypted draft…"));
            match dms::save_cloud_dm_draft(
                &convo_key,
                &next_text,
                active_reply,
                active_subject.as_deref(),
            )
            .await
            {
                Ok(()) => {
                    if !draft_save_guard.is_stale(stamp)
                        && auth_store::session_current(session_gen)
                    {
                        last_cloud_saved.write().insert(convo_key, next_text);
                        cloud_draft_note.set(Some("Draft encrypted (NIP-37)"));
                    }
                }
                Err(e) => {
                    log::debug!("NIP-37 DM cloud draft save skipped: {e}");
                    if !draft_save_guard.is_stale(stamp) {
                        cloud_draft_note.set(None);
                    }
                }
            }
        });
    };
    let schedule_cloud_draft_for_emoji = schedule_cloud_draft_save.clone();

    let pubkey_for_send = pubkey.clone();
    let pubkey_for_input = pubkey.clone();
    let pubkey_for_draft_save = pubkey.clone();
    let pubkey_for_emoji = pubkey.clone();
    let pubkey_for_media = pubkey.clone();
    let pubkey_for_voice = pubkey.clone();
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
        let error_label = tr("common.error");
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
                        if let Some(warn) = dms::take_last_send_warning() {
                            send_feedback.set(Some((true, warn)));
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
                        draft_save_guard.bump();
                        message_input.set(String::new());
                        dms::set_dm_draft(&recipient, String::new());
                        cloud_draft_note.set(None);
                        let removed_local_cloud =
                            last_cloud_saved.write().remove(&recipient).is_some();
                        let had_cloud =
                            dms::has_synced_cloud_dm_draft(&recipient) || removed_local_cloud;
                        if had_cloud {
                            let clear_key = recipient.clone();
                            spawn(async move {
                                if let Err(e) = dms::delete_cloud_dm_draft(&clear_key).await {
                                    log::debug!("Failed to clear NIP-37 DM draft after send: {e}");
                                }
                            });
                        }
                        reply_to.set(None);
                        cw_enabled.set(false);
                        cw_reason.set(String::new());
                        if let Some(cb) = preview_cb {
                            cb.call((recipient_for_preview, content_for_preview));
                        }
                        if let Some(warn) = dms::take_last_send_warning() {
                            send_feedback.set(Some((true, warn)));
                        } else if result.has_failures() {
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
                    send_feedback.set(Some((false, format!("{error_label}: {e}"))));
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
                                if let Some(warn) = dms::take_last_send_warning() {
                                    send_feedback.set(Some((true, warn)));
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
                                    if let Some(warn) = dms::take_last_send_warning() {
                                        send_feedback.set(Some((true, warn)));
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

            if *show_voice_recorder.read() {
                div { class: "mx-3 sm:mx-4 mt-2 space-y-1.5",
                    div { class: "flex items-center justify-between text-[11px] text-muted-foreground px-1",
                        span { class: "inline-flex items-center gap-1.5 font-medium text-foreground",
                            LockIcon { class: "w-3 h-3 text-blue-500".to_string() }
                            "Encrypted Voice Message (metadata scrubbed)"
                        }
                        button {
                            r#type: "button",
                            aria_label: "Close voice recorder",
                            class: "p-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| show_voice_recorder.set(false),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    VoiceRecorder {
                        on_recording_complete: move |(bytes, _duration, _waveform, mime_type): (Vec<u8>, f64, Vec<u8>, String)| {
                            if bytes.is_empty() || *sending.peek() || *uploading_media.peek() {
                                return;
                            }
                            let recipient = pubkey_for_voice.clone();
                            let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
                            let active_ttl = *expiration_secs.peek();
                            let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
                            let current_subject = dms::get_conversation(&recipient).and_then(|c| c.subject);
                            let preview_cb = on_preview_update;
                            let ext = if mime_type.contains("mp4") || mime_type.contains("m4a") {
                                "m4a"
                            } else if mime_type.contains("ogg") {
                                "ogg"
                            } else if mime_type.contains("wav") {
                                "wav"
                            } else {
                                "webm"
                            };
                            let filename = format!("voice-note.{ext}");
                            let clean_mime = mime_type
                                .split(';')
                                .next()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("audio/webm")
                                .to_string();
                            show_voice_recorder.set(false);
                            sending.set(true);
                            send_feedback.set(None);
                            spawn(async move {
                                match dms::send_dm_media_with_options(
                                    recipient.clone(),
                                    bytes,
                                    filename,
                                    clean_mime,
                                    active_reply,
                                    current_subject,
                                    active_ttl,
                                    active_cw,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        reply_to.set(None);
                                        cw_enabled.set(false);
                                        cw_reason.set(String::new());
                                        sending.set(false);
                                        if let Some(cb) = preview_cb {
                                            cb.call((recipient, "[Encrypted Voice Message]".to_string()));
                                        }
                                        if let Some(warn) = dms::take_last_send_warning() {
                                            send_feedback.set(Some((true, warn)));
                                        }
                                    }
                                    Err(e) => {
                                        sending.set(false);
                                        send_feedback.set(Some((false, format!("Voice note failed: {e}"))));
                                    }
                                }
                            });
                        },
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
                        class: if *show_voice_recorder.read() {
                            "p-2 rounded-full border border-blue-500/50 bg-blue-500/12 text-blue-600 dark:text-blue-400 transition cursor-pointer"
                        } else {
                            "p-2 rounded-full border border-border/70 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 cursor-pointer"
                        },
                        disabled: *sending.read() || *uploading_media.read(),
                        title: "Record encrypted voice message",
                        aria_label: "Record encrypted voice message",
                        onclick: move |_| {
                            let next = !*show_voice_recorder.peek();
                            show_voice_recorder.set(next);
                        },
                        MicrophoneIcon { class: "w-4 h-4".to_string() }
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
                            dms::set_dm_draft(&pubkey_for_emoji, next.clone());
                            schedule_cloud_draft_for_emoji(pubkey_for_emoji.clone(), next);
                        },
                    }
                }

                // Multiline textarea (Enter sends, Shift+Enter inserts newline)
                textarea {
                    rows: "1",
                    class: "flex-1 min-w-0 max-h-36 min-h-[38px] px-3.5 py-2 text-sm rounded-2xl border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-none scrollbar-minimal leading-snug",
                    placeholder: if *uploading_media.read() {
                        "Encrypting & uploading attachment…".to_string()
                    } else {
                        tr("dms.type_message")
                    },
                    disabled: *uploading_media.read(),
                    value: "{message_input.read()}",
                    oninput: move |evt| {
                        let val = evt.value();
                        message_input.set(val.clone());
                        dms::set_dm_draft(&pubkey_for_draft_save, val.clone());
                        schedule_cloud_draft_save(pubkey_for_draft_save.clone(), val);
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
                    aria_label: "{tr(\"dms.send\")}",
                    title: "{tr(\"dms.send\")}",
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
            if let Some(note) = *cloud_draft_note.read() {
                div { class: "px-4 pb-1.5 flex items-center justify-end gap-1 text-[10px] text-muted-foreground",
                    LockIcon { class: "w-2.5 h-2.5 shrink-0".to_string() }
                    span { "{note}" }
                }
            }
        }
    }
}
