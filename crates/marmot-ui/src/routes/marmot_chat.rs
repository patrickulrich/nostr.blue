//! Marmot / MLS encrypted conversation workspace (`MarmotChatWorkspace`),
//! standalone route (`/marmot/:group_id`), and embedded `/dms` wrapper
//! (`MarmotChatEmbedded`).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostrblue_core::hooks::{
    FileSpec, PickedFile, compute_chat_tail_window, use_file_picker, use_mute_block_cache,
    use_stale_guard,
};
use nostrblue_core::lifecycle::{
    ACTIVE_MLS_GROUP, CALL_OVERLAY_ACTIVE, MARMOT_GROUP_ALERTS, MARMOT_GROUP_HAS_OLDER,
    MARMOT_GROUPS, MARMOT_HISTORY_NOTICES, MARMOT_IMPORT_STATE, MARMOT_MESSAGES,
    MARMOT_PEER_PQ_ALERTS, MARMOT_PENDING_SENDS, MARMOT_REJOIN_STATUS, MarmotDeclineInviteOutcome,
    MarmotGroupRejoinStatus, MarmotPendingSendState, marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::entity_store::EntityStoreExt;
use nostrblue_core::stores::ui::settings_store;
use nostrblue_core::stores::{auth_store, call_store, nostr_client, profiles, relay, social::wot_store};
use nostrblue_icons::{
    AlertTriangleIcon, ArrowLeftIcon, CalendarIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon,
    ClockIcon, CodeBracketIcon, CommentIcon, EditIcon, FlagIcon, ImageAltIcon, InfoIcon, LockIcon,
    MicrophoneIcon, MoreHorizontalIcon, PhoneCallIcon, PollIcon, SearchIcon, SendIcon, ShieldIcon,
    SpinnerIcon, TrashIcon, VideoIcon, XIcon,
};
use nostrblue_platform::spawn::spawn_forever_catch_unwind;
use nostrblue_platform::timestamp::now_secs;
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES;
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, GroupLifecycle, KIND_INNER_ADMIN_REMOVE, KIND_INNER_CHAT_RUMOR,
    KIND_INNER_POLL, KIND_INNER_REPORT, KIND_INNER_REVIEW, KIND_INNER_SYSTEM,
    KIND_INNER_THREAD_REPLY,
};
use nostrblue_protocol::nip52::{KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT};
use nostrblue_protocol::nips::nip_ac::CallType;
use nostrblue_shared_ui::components::chat_timeline::{
    ChatDateDivider, ChatTimeline, format_chat_day_label,
};
use nostrblue_shared_ui::components::{
    EmojiPicker, Modal, ModalSize, Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle,
    UserAvatar,
};
use nostrblue_ui::ConfirmModal;
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use crate::components::event_inspector_modal::{
    EditHistoryModal, EventInspectorModal, ReactionDetailsModal,
};
use crate::components::group_avatar::MarmotGroupAvatar;
use crate::components::marmot_markdown_view::{MarmotMarkdownView, extract_mention_p_tags};
use crate::components::media_attachment::MarmotMediaAttachmentView;
use crate::components::message_index::{
    ADMIN_REMOVE_CONTENT_V1, DeletionSource, GroupMessageIndex, GroupedReaction, ReactionEntry,
    ReportReason, build_admin_remove_tags, build_dismissal_tags, build_report_tags,
    extract_imeta_attachments, first_tag_value, format_message_datetime, format_message_time,
    format_retention_label, format_system_row, group_reactions_with_privacy, is_known_inner_kind,
    quote_event_id, reply_to_event_id, resolve_group_display_title, resolve_thread_root_id,
    withholds_remote_fetches,
};
use crate::components::poll_card::{CreatePollModal, MarmotPollCard};
use crate::components::thread_sheet::ThreadDrawerSheet;
use crate::routes::marmot_home::MarmotHome;

const MARMOT_MEDIA_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: MAX_ENCRYPTED_MEDIA_BYTES,
};

const QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "🔥", "👀"];

/// Hoisted per-row callbacks provided via context from `MarmotChatWorkspace`
/// so `MarmotMessageRow` receives zero inline closures in the timeline loop.
#[derive(Clone, Copy, PartialEq)]
struct MarmotChatActions {
    on_reply: Callback<DecryptedMarmotMessage>,
    on_edit: Callback<(DecryptedMarmotMessage, String)>,
    /// `(target_message_id, emoji, optional_own_reaction_event_id_to_retract)`.
    on_react: Callback<(String, String, Option<String>)>,
    /// `(target_message_id, shortcode, emoji_url)` for MIP-04 encrypted custom emoji reactions (`Phase 0.4`).
    on_custom_react: Callback<(String, String, String)>,
    on_open_thread: Callback<String>,
    on_inspect: Callback<(DecryptedMarmotMessage, bool)>,
    on_edit_history: Callback<DecryptedMarmotMessage>,
    on_reaction_details: Callback<Vec<ReactionEntry>>,
    on_delete: Callback<DecryptedMarmotMessage>,
    on_report: Callback<DecryptedMarmotMessage>,
    on_forward: Callback<DecryptedMarmotMessage>,
}

async fn upload_picked_files(
    gid: String,
    files: Vec<PickedFile>,
    caption: String,
    reply_id: Option<String>,
    toast: nostrblue_ui::toast::Toasts,
) -> usize {
    let Some(port) = marmot_ui_port() else {
        return 0;
    };
    let mut batch: Vec<(Vec<u8>, String, String)> = Vec::new();
    for file in files {
        if file.bytes.is_empty() {
            continue;
        }
        if file.bytes.len() > MAX_ENCRYPTED_MEDIA_BYTES {
            let max_mb = MAX_ENCRYPTED_MEDIA_BYTES / (1024 * 1024);
            toast.error(
                format!("{} exceeds the {max_mb} MiB encrypted media limit", file.name),
                ToastOptions::new(),
            );
            continue;
        }
        batch.push((file.bytes, file.name, file.mime_type));
    }
    if batch.is_empty() {
        return 0;
    }
    let count = batch.len();
    match port
        .send_group_media_batch(gid, batch, caption, reply_id)
        .await
    {
        Ok(_) => count,
        Err(e) => {
            toast.error(
                format!("Encrypted upload failed: {e}"),
                ToastOptions::new(),
            );
            0
        }
    }
}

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
/// `/dms` renders its own split-pane mobile Back header, so `on_back` is omitted.
#[component]
pub fn MarmotChatEmbedded(group_id: String) -> Element {
    rsx! {
        MarmotChatWorkspace {
            group_id,
            embedded: true,
            on_back: None,
        }
    }
}

/// Reusable Marmot MLS conversation pane used by `/marmot`, `/marmot/:group_id`,
/// and `/dms`.
#[component]
pub fn MarmotChatWorkspace(
    group_id: ReadSignal<String>,
    #[props(default = false)] embedded: bool,
    #[props(default)] on_back: Option<EventHandler<()>>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let is_auth = auth.is_authenticated;
    let our_pk = auth.pubkey.clone().unwrap_or_default().to_ascii_lowercase();
    drop(auth);
    let (_, blocked_users_sig, _) = use_mute_block_cache();
    let mut invite_decision_busy = use_signal(|| false);
    let mut decline_admin_step_down_count: Signal<Option<usize>> = use_signal(|| None);
    let mut show_reset_local_confirm = use_signal(|| false);
    let mut rejoin_retry_busy = use_signal(|| false);
    let mut decline_admin_depletion = use_signal(|| false);

    // Ensure engine initialization completes when landing directly on `/marmot/:group_id`
    // ONLY if Marmot is opted in (`P0-9`).
    let marmot_opted_in = *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let mut init_settled = use_signal(|| false);
    let init_guard = use_stale_guard();
    use_effect(use_reactive(
        (&is_auth, &has_signer, &relays_applied, &marmot_opted_in),
        move |(authed, signer_ready, relays_ready, opted_in)| {
            if !authed || !signer_ready || !relays_ready || !opted_in {
                return;
            }
            let stamp = init_guard.bump();
            spawn(async move {
                if let Some(port) = marmot_ui_port() {
                    let _ = port.ensure_initialized().await;
                }
                if !init_guard.is_stale(stamp) {
                    init_settled.set(true);
                }
            });
        },
    ));

    // Shared workspace interaction state (typing draft & edit buffer live in sibling `MarmotComposer`).
    let mut uploading_media = use_signal(|| false);
    let mut drag_depth = use_signal(|| 0i32);
    let mut reply_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut edit_target: Signal<Option<(DecryptedMarmotMessage, String)>> = use_signal(|| None);
    let mut visible_limit = use_signal(|| 100usize);
    let mut loading_older = use_signal(|| false);

    // In-group message search state
    let mut search_open = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut active_search_idx = use_signal(|| 0usize);
    let mut pending_scroll_el_id: Signal<Option<String>> = use_signal(|| None);

    // Auxiliary overlays
    let mut show_poll_modal = use_signal(|| false);
    let mut show_mod_sheet = use_signal(|| false);
    let mut busy_mod_report: Signal<Option<String>> = use_signal(|| None);
    let mut thread_root_id: Signal<Option<String>> = use_signal(|| None);
    let mut inspector_target: Signal<Option<(DecryptedMarmotMessage, bool)>> = use_signal(|| None);
    let mut edit_history_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut reaction_details_target: Signal<Option<Vec<ReactionEntry>>> = use_signal(|| None);
    let mut delete_confirm_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut report_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let mut forward_target: Signal<Option<DecryptedMarmotMessage>> = use_signal(|| None);
    let forward_open = use_memo(move || forward_target.read().is_some());
    let mut forwarding_busy = use_signal(|| false);
    let mut unread_cutoff_ts: Signal<Option<u64>> = use_signal(|| None);
    let mut unread_pill_dismissed = use_signal(|| false);

    // Track ACTIVE_MLS_GROUP, capture prior last-read boundary for the unread divider,
    // and mark room read on open / reactive group_id switch.
    use_effect(move || {
        let gid = group_id.read().to_ascii_lowercase();
        *ACTIVE_MLS_GROUP.write() = Some(gid.clone());
        reply_target.set(None);
        edit_target.set(None);
        thread_root_id.set(None);
        forward_target.set(None);
        decline_admin_step_down_count.set(None);
        decline_admin_depletion.set(false);
        visible_limit.set(100);
        search_open.set(false);
        search_query.set(String::new());
        active_search_idx.set(0);
        pending_scroll_el_id.set(None);
        unread_pill_dismissed.set(false);
        if let Some(port) = marmot_ui_port() {
            let prev_read = port.group_last_read_ts(&gid);
            unread_cutoff_ts.set((prev_read > 0).then_some(prev_read));
            port.mark_group_read(&gid);
        } else {
            unread_cutoff_ts.set(None);
        }
    });
    use_drop(move || {
        let latest_gid = group_id.peek().to_ascii_lowercase();
        if ACTIVE_MLS_GROUP.peek().as_deref() == Some(latest_gid.as_str()) {
            *ACTIVE_MLS_GROUP.write() = None;
        }
    });

    // Live disappearing-message expiry wake: wakes once at the earliest active
    // `expires_at` in the open group so expired bubbles vanish immediately.
    let mut expiry_clock = use_signal(now_secs);
    let expiry_guard = use_stale_guard();
    use_effect(move || {
        let _tick = *expiry_clock.read();
        let gid = group_id.read().to_ascii_lowercase();
        let now = now_secs();
        let next_exp = MARMOT_MESSAGES
            .resolve()
            .get_tracked(&gid)
            .and_then(|msgs| {
                msgs.iter()
                    .filter(|m| !m.is_content_scrubbed())
                    .filter_map(|m| m.expires_at)
                    .filter(|&exp| exp > now)
                    .min()
            });
        let stamp = expiry_guard.bump();
        if let Some(earliest) = next_exp {
            let wait_secs = earliest.saturating_sub(now).clamp(1, 3_600);
            let wait_ms = (wait_secs as u32).saturating_mul(1_000);
            spawn(async move {
                nostrblue_platform::timer::sleep_ms(wait_ms).await;
                if !expiry_guard.is_stale(stamp) {
                    expiry_clock.set(now_secs());
                }
            });
        }
    });

    // Scroll focused search match into view after timeline renders.
    use_effect(move || {
        let el_id_opt = pending_scroll_el_id.read().clone();
        if let Some(el_id) = el_id_opt {
            pending_scroll_el_id.set(None);
            spawn(async move {
                nostrblue_platform::timer::sleep_ms(60).await;
                let script = nostrblue_platform::dom::scroll_into_view_script(&el_id);
                let _ = document::eval(&script).await;
            });
        }
    });

    // Memoize the side-indexed message projection per group as `Arc<GroupMessageIndex>`
    // so reads & `ThreadDrawerSheet` handoffs never deep-clone the index.
    let message_index: Memo<Arc<GroupMessageIndex>> = use_memo(move || {
        let now = (*expiry_clock.read()).max(now_secs());
        let gid = group_id.read().to_ascii_lowercase();
        let raw_messages = MARMOT_MESSAGES
            .resolve()
            .get_tracked(&gid)
            .unwrap_or_default();
        Arc::new(GroupMessageIndex::build(&raw_messages, now))
    });

    // Hoisted row callbacks — created once per workspace, provided via context.
    let on_reply = use_callback(move |msg: DecryptedMarmotMessage| {
        edit_target.set(None);
        reply_target.set(Some(msg));
    });
    let on_edit = use_callback(move |(msg, prefill): (DecryptedMarmotMessage, String)| {
        reply_target.set(None);
        edit_target.set(Some((msg, prefill)));
    });
    let on_react = use_callback(
        move |(target_id, emoji, own_rxn_eid): (String, String, Option<String>)| {
            let gid = group_id.peek().to_ascii_lowercase();
            let toast = toast;
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    return;
                };
                if let Some(rxn_eid) = own_rxn_eid {
                    if let Err(e) = port.send_group_message_delete(gid, rxn_eid, None).await {
                        toast.error(
                            format!("Couldn't remove reaction: {e}"),
                            ToastOptions::new(),
                        );
                    }
                } else if let Err(e) = port.send_group_reaction(gid, target_id, emoji).await {
                    toast.error(format!("Reaction failed: {e}"), ToastOptions::new());
                }
            });
        },
    );
    let on_custom_react = use_callback(
        move |(target_id, shortcode, emoji_url): (String, String, String)| {
            let gid = group_id.peek().to_ascii_lowercase();
            let toast = toast;
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    return;
                };
                if let Err(e) = port
                    .send_group_custom_reaction(gid, target_id, shortcode, emoji_url)
                    .await
                {
                    toast.error(
                        format!("Custom emoji reaction failed: {e}"),
                        ToastOptions::new(),
                    );
                }
            });
        },
    );
    let on_open_thread = use_callback(move |root_id: String| {
        thread_root_id.set(Some(root_id));
    });
    let on_inspect = use_callback(move |(msg, is_deleted): (DecryptedMarmotMessage, bool)| {
        inspector_target.set(Some((msg, is_deleted)));
    });
    let on_edit_history = use_callback(move |msg: DecryptedMarmotMessage| {
        edit_history_target.set(Some(msg));
    });
    let on_reaction_details = use_callback(move |rxns: Vec<ReactionEntry>| {
        reaction_details_target.set(Some(rxns));
    });
    let on_delete = use_callback(move |msg: DecryptedMarmotMessage| {
        delete_confirm_target.set(Some(msg));
    });
    let on_report = use_callback(move |msg: DecryptedMarmotMessage| {
        report_target.set(Some(msg));
    });
    let on_forward = use_callback(move |msg: DecryptedMarmotMessage| {
        forward_target.set(Some(msg));
    });
    use_context_provider(|| MarmotChatActions {
        on_reply,
        on_edit,
        on_react,
        on_custom_react,
        on_open_thread,
        on_inspect,
        on_edit_history,
        on_reaction_details,
        on_delete,
        on_report,
        on_forward,
    });

    let gid_lower = group_id.read().to_ascii_lowercase();
    let group_opt = MARMOT_GROUPS
        .read()
        .iter()
        .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&gid_lower))
        .cloned();

    let Some(group) = group_opt else {
        let still_loading = is_auth && !*init_settled.read();
        return rsx! {
            div { class: "flex-1 flex flex-col items-center justify-center p-6 text-center space-y-3",
                if still_loading {
                    SpinnerIcon { class: "w-7 h-7 animate-spin text-muted-foreground".to_string() }
                    p { class: "text-sm font-semibold text-foreground", "Loading encrypted chat…" }
                } else {
                    LockIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                    p { class: "text-sm font-semibold text-foreground", "Encrypted group not found" }
                    p { class: "text-xs text-muted-foreground max-w-xs",
                        "This MLS group may have been left, deleted, or is still syncing."
                    }
                    if !embedded || on_back.is_some() {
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
                }
            }
        };
    };

    let canonical_gid = group.mls_group_id_hex.clone();
    let index = message_index.read().clone();
    let group_alerts = MARMOT_GROUP_ALERTS
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or_default();
    let history_notices = MARMOT_HISTORY_NOTICES
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or_default();
    let rejoin_status = MARMOT_REJOIN_STATUS
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or_default();
    let import_state = MARMOT_IMPORT_STATE
        .resolve()
        .get_tracked(&canonical_gid.to_ascii_lowercase())
        .unwrap_or_default();
    let imported_first_ids: std::collections::HashMap<String, String> = {
        let mut map = std::collections::HashMap::new();
        for batch in &import_state.batches {
            if let Some(first_id) = batch.message_ids.first() {
                let label = match &batch.provenance {
                    nostrblue_protocol::marmot_types::MarmotHistoryImportProvenance::Device {
                        label,
                        ..
                    } => match label {
                        Some(l) if !l.trim().is_empty() => format!("Imported from {l}"),
                        _ => "Imported from linked device".to_string(),
                    },
                    nostrblue_protocol::marmot_types::MarmotHistoryImportProvenance::AnotherDevice => {
                        "Imported from another device".to_string()
                    }
                    nostrblue_protocol::marmot_types::MarmotHistoryImportProvenance::Backup => {
                        "Restored from backup".to_string()
                    }
                };
                map.entry(first_id.to_ascii_lowercase()).or_insert(label);
            }
        }
        map
    };
    let pending_sends = MARMOT_PENDING_SENDS
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or_default();
    let total_visible = index.visible.len();
    let lim = *visible_limit.read();
    let (tail_range, hidden_older_count) = compute_chat_tail_window(total_visible, lim);
    let start_idx = tail_range.start;
    let page_messages = index.visible[tail_range].to_vec();
    let tail_key = page_messages.last().map(|m| m.event_id.clone());
    let has_older_persisted = MARMOT_GROUP_HAS_OLDER
        .resolve()
        .get_tracked(&canonical_gid)
        .unwrap_or(false);
    let has_more = hidden_older_count > 0 || has_older_persisted;

    // Unread boundary divider & jump-to-unread target captured at chat open.
    let unread_cutoff = *unread_cutoff_ts.read();
    let (first_unread_event_id, unread_entry_count): (Option<String>, usize) = match unread_cutoff {
        Some(cutoff) => {
            let mut first_id = None;
            let mut count = 0usize;
            for m in &index.visible {
                if m.kind != KIND_INNER_SYSTEM
                    && !m.is_content_scrubbed()
                    && m.created_at > cutoff
                    && (our_pk.is_empty() || !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk))
                {
                    if first_id.is_none() {
                        first_id = Some(m.event_id.clone());
                    }
                    count += 1;
                }
            }
            (first_id, count)
        }
        None => (None, 0),
    };

    let display_title = resolve_group_display_title(&group, &our_pk);
    let is_admin = !our_pk.is_empty()
        && group
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&our_pk));
    let is_pending_confirmation = group.pending_confirmation;
    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded || group.is_removed;
    let composer_blocked = is_disbanded || is_pending_confirmation;
    let blocked_users_opt = blocked_users_sig.read().clone();
    let group_withhold_remote = withholds_remote_fetches(
        &group,
        &our_pk,
        None,
        blocked_users_opt.as_deref(),
        is_auth,
    );
    let link_previews_enabled = marmot_ui_port().is_some_and(|p| p.link_previews_enabled());
    let pending_reports_count = index.active_reports.len();

    // NIP-AC call targets for 1:1 and small Marmot groups (<= 6 members total).
    let mut call_peers: Vec<String> = group
        .members
        .iter()
        .filter(|pk| !pk.eq_ignore_ascii_case(&our_pk))
        .map(|pk| pk.to_ascii_lowercase())
        .collect();
    call_peers.sort();
    call_peers.dedup();
    let can_start_call =
        !group.is_device_group && !composer_blocked && !call_peers.is_empty() && call_peers.len() <= 5;
    let calls_enabled_setting = settings_store::SETTINGS.read().calls.calls_enabled;
    let call_in_progress = *CALL_OVERLAY_ACTIVE.read();

    // In-group decrypted message search across `index.visible` (case-insensitive).
    let is_search_open = *search_open.read();
    let query_trimmed = search_query.read().trim().to_ascii_lowercase();
    let search_hit_ids: Vec<String> = if is_search_open && !query_trimmed.is_empty() {
        index
            .visible
            .iter()
            .filter(|m| m.kind != KIND_INNER_SYSTEM && !m.is_content_scrubbed())
            .filter(|m| {
                let text = index
                    .effective_content(m)
                    .unwrap_or(m.content.as_str())
                    .to_ascii_lowercase();
                if text.contains(&query_trimmed) {
                    return true;
                }
                let sender_name = profiles::get_cached_profile_tracked(&m.sender_pubkey_hex)
                    .map(|p| p.get_display_name().to_ascii_lowercase())
                    .unwrap_or_default();
                sender_name.contains(&query_trimmed)
            })
            .map(|m| m.event_id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let search_hit_set: HashSet<String> = search_hit_ids.iter().cloned().collect();
    let clamped_hit_idx = if search_hit_ids.is_empty() {
        0
    } else {
        (*active_search_idx.read()).min(search_hit_ids.len() - 1)
    };
    let focused_hit_id: Option<String> = if is_search_open && !search_hit_ids.is_empty() {
        Some(search_hit_ids[clamped_hit_idx].clone())
    } else {
        None
    };
    let visible_ids_for_jump: Vec<String> = index.visible.iter().map(|m| m.event_id.clone()).collect();
    let mut jump_to_marmot_hit = move |target_id: String, all_ids: &[String]| {
        if let Some(pos) = all_ids.iter().position(|id| id == &target_id) {
            let needed = all_ids.len().saturating_sub(pos).saturating_add(10);
            if needed > *visible_limit.peek() {
                visible_limit.set(needed);
            }
        }
        pending_scroll_el_id.set(Some(format!("m-row-{target_id}")));
    };

    rsx! {
        div {
            class: if *drag_depth.read() > 0 {
                "flex-1 min-h-0 flex flex-col bg-background ring-2 ring-inset ring-primary/50"
            } else {
                "flex-1 min-h-0 flex flex-col bg-background"
            },
            ondragenter: move |e| {
                e.prevent_default();
                drag_depth.with_mut(|d| *d = d.saturating_add(1));
            },
            ondragover: move |e| {
                e.prevent_default();
            },
            ondragleave: move |_| {
                drag_depth.with_mut(|d| *d = d.saturating_sub(1).max(0));
            },
            ondrop: {
                let gid_drop = canonical_gid.clone();
                move |e: Event<DragData>| {
                    e.prevent_default();
                    drag_depth.set(0);
                    if composer_blocked || *uploading_media.peek() {
                        return;
                    }
                    let files = e.files();
                    if files.is_empty() {
                        return;
                    }
                    let gid = gid_drop.clone();
                    let reply_id = reply_target.peek().as_ref().map(|m| m.event_id.clone());
                    let toast = toast;
                    uploading_media.set(true);
                    spawn(async move {
                        let mut picked = Vec::with_capacity(files.len());
                        for file in files {
                            let name = file.name();
                            let mime = file
                                .content_type()
                                .unwrap_or_else(|| "application/octet-stream".to_string());
                            match file.read_bytes().await {
                                Ok(bytes) => {
                                    picked.push(PickedFile {
                                        name,
                                        bytes: bytes.to_vec(),
                                        mime_type: mime,
                                    });
                                }
                                Err(err) => {
                                    toast.error(
                                        format!("Failed to read dropped file {name}: {err}"),
                                        ToastOptions::new(),
                                    );
                                }
                            }
                        }
                        if upload_picked_files(gid, picked, String::new(), reply_id, toast).await > 0 {
                            reply_target.set(None);
                        }
                        uploading_media.set(false);
                    });
                }
            },

            // Conversation header
            div { class: "h-[52px] px-3 sm:px-4 border-b border-border/70 bg-background/85 backdrop-blur-md flex items-center justify-between gap-2 shrink-0",
                div { class: "flex items-center gap-2.5 min-w-0",
                    if !embedded && let Some(back_cb) = on_back {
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
                            if group.shows_post_quantum_badge() {
                                span {
                                    title: "Post-Quantum MLS ciphersuite 0x0020 (MLKEM768-X25519 + ChaCha20-Poly1305 + SHA-384 + ML-DSA-44)",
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
                    if can_start_call {
                        {
                            let peers_v = call_peers.clone();
                            let peers_vid = call_peers.clone();
                            let toast_v = toast;
                            let toast_vid = toast;
                            rsx! {
                                button {
                                    r#type: "button",
                                    aria_label: "Start voice call",
                                    title: if calls_enabled_setting {
                                        "Start voice call (NIP-AC)"
                                    } else {
                                        "Voice call (enable WebRTC calls in Settings → Messages)"
                                    },
                                    disabled: call_in_progress,
                                    class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-45 cursor-pointer",
                                    onclick: move |_| {
                                        if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                            toast_v.info(
                                                "WebRTC calls are off".to_string(),
                                                ToastOptions::new()
                                                    .description("Enable Audio & Video Calls in Settings → Messages (/settings/messages).")
                                                    .duration(Duration::from_secs(5)),
                                            );
                                            return;
                                        }
                                        let peers = peers_v.clone();
                                        spawn(async move {
                                            if let Err(err) = call_store::start_call(peers, CallType::Voice).await {
                                                toast_v.error(
                                                    "Could not start voice call".to_string(),
                                                    ToastOptions::new().description(err).duration(Duration::from_secs(4)),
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
                                    class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-45 cursor-pointer",
                                    onclick: move |_| {
                                        if !settings_store::SETTINGS.peek().calls.calls_enabled {
                                            toast_vid.info(
                                                "WebRTC calls are off".to_string(),
                                                ToastOptions::new()
                                                    .description("Enable Audio & Video Calls in Settings → Messages (/settings/messages).")
                                                    .duration(Duration::from_secs(5)),
                                            );
                                            return;
                                        }
                                        let peers = peers_vid.clone();
                                        spawn(async move {
                                            if let Err(err) = call_store::start_call(peers, CallType::Video).await {
                                                toast_vid.error(
                                                    "Could not start video call".to_string(),
                                                    ToastOptions::new().description(err).duration(Duration::from_secs(4)),
                                                );
                                            }
                                        });
                                    },
                                    VideoIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Search messages in group",
                        title: "Search messages in group",
                        class: if is_search_open {
                            "p-2 rounded-xl bg-primary/15 text-primary transition cursor-pointer"
                        } else {
                            "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            let next = !*search_open.peek();
                            search_open.set(next);
                            if !next {
                                search_query.set(String::new());
                                active_search_idx.set(0);
                            }
                        },
                        SearchIcon { class: "w-4 h-4".to_string() }
                    }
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

            // In-group decrypted message search bar
            if is_search_open {
                {
                    let hits_prev = search_hit_ids.clone();
                    let hits_next = search_hit_ids.clone();
                    let vis_prev = visible_ids_for_jump.clone();
                    let vis_next = visible_ids_for_jump.clone();
                    let mut jump_prev = jump_to_marmot_hit;
                    let mut jump_next = jump_to_marmot_hit;
                    rsx! {
                        div { class: "px-3 sm:px-4 py-2 border-b border-border/70 bg-muted/40 flex items-center gap-2 shrink-0",
                            div { class: "relative flex-1",
                                SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                input {
                                    r#type: "text",
                                    class: "w-full pl-8 pr-3 py-1.5 text-xs rounded-xl border border-border bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    placeholder: "Search decrypted messages in this group…",
                                    value: "{search_query}",
                                    oninput: move |e| {
                                        search_query.set(e.value());
                                        active_search_idx.set(0);
                                    },
                                }
                            }
                            if !query_trimmed.is_empty() {
                                span { class: "text-[11px] text-muted-foreground font-mono shrink-0",
                                    if search_hit_ids.is_empty() {
                                        "0 / 0"
                                    } else {
                                        "{clamped_hit_idx + 1} / {search_hit_ids.len()}"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Previous match",
                                    disabled: search_hit_ids.is_empty(),
                                    class: "p-1 rounded-lg border border-border bg-card hover:bg-accent text-foreground disabled:opacity-40 cursor-pointer",
                                    onclick: move |_| {
                                        if hits_prev.is_empty() {
                                            return;
                                        }
                                        let cur = (*active_search_idx.peek()).min(hits_prev.len() - 1);
                                        let next = if cur == 0 { hits_prev.len() - 1 } else { cur - 1 };
                                        active_search_idx.set(next);
                                        jump_prev(hits_prev[next].clone(), &vis_prev);
                                    },
                                    ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Next match",
                                    disabled: search_hit_ids.is_empty(),
                                    class: "p-1 rounded-lg border border-border bg-card hover:bg-accent text-foreground disabled:opacity-40 cursor-pointer",
                                    onclick: move |_| {
                                        if hits_next.is_empty() {
                                            return;
                                        }
                                        let cur = (*active_search_idx.peek()).min(hits_next.len() - 1);
                                        let next = (cur + 1) % hits_next.len();
                                        active_search_idx.set(next);
                                        jump_next(hits_next[next].clone(), &vis_next);
                                    },
                                    ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Close search",
                                class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    search_open.set(false);
                                    search_query.set(String::new());
                                    active_search_idx.set(0);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }

            // Reinitialized successor, disbanded, or quarantined status banner
            if let Some(ref successor_id) = group.reinit_successor_group_id_hex {
                div { class: "px-4 py-2.5 bg-emerald-500/12 border-b border-emerald-500/30 text-xs text-emerald-700 dark:text-emerald-300 flex items-center justify-between gap-2 shrink-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        ShieldIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "This group was upgraded to Post-Quantum (0x0020). Continue messaging in the upgraded group." }
                    }
                    Link {
                        to: route_paths::marmot_group(successor_id),
                        class: "px-3 py-1.5 rounded-lg bg-emerald-600 text-white font-semibold shrink-0",
                        "Open Upgraded Chat"
                    }
                }
            } else if is_disbanded {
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
                div { class: "px-4 py-2 bg-amber-500/12 border-b border-amber-500/30 text-xs text-amber-700 dark:text-amber-300 flex items-center justify-between gap-2 shrink-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { class: "truncate", "MLS sync warning: {reason}" }
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded-lg bg-amber-600 text-white text-[11px] font-semibold hover:opacity-90 shrink-0 cursor-pointer",
                        onclick: {
                            let gid_retry = canonical_gid.clone();
                            move |_| {
                                let gid = gid_retry.clone();
                                let toast = toast;
                                spawn(async move {
                                    if let Some(port) = marmot_ui_port() {
                                        match port.retry_group_hydration(gid).await {
                                            Ok(()) => toast.success("Group hydration recovered".to_string(), ToastOptions::new()),
                                            Err(e) => toast.error(format!("Retry failed: {e}"), ToastOptions::new()),
                                        }
                                    }
                                });
                            }
                        },
                        "Retry Hydration"
                    }
                }
            }

            // Peer `0x8011` Post-Quantum Identity Key Conflict Banner
            {
                let group_pq_alerts: Vec<_> = MARMOT_PEER_PQ_ALERTS
                    .read()
                    .iter()
                    .filter(|a| {
                        a.group_id_hex
                            .as_deref()
                            .is_some_and(|g| g.eq_ignore_ascii_case(&canonical_gid))
                    })
                    .cloned()
                    .collect();
                rsx! {
                    if !group_pq_alerts.is_empty() {
                        div { class: "px-4 py-2.5 bg-amber-500/12 border-b border-amber-500/30 text-xs space-y-1.5 shrink-0",
                            div { class: "flex items-center gap-2 font-semibold text-amber-700 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "Peer post-quantum identity key changed or missing (0x8011)" }
                            }
                            for (idx, alert) in group_pq_alerts.into_iter().enumerate() {
                                {
                                    let acc = alert.account_id_hex.clone();
                                    let obs = alert.observed_pq_key_hash_hex.clone();
                                    let acc_c = acc.clone();
                                    let obs_c = obs.clone();
                                    let acc_d = acc.clone();
                                    let obs_d = obs.clone();
                                    rsx! {
                                        div {
                                            key: "chat-pq-alert-{idx}-{acc}",
                                            class: "flex items-center justify-between gap-2 flex-wrap",
                                            span { class: "text-[11px] text-foreground",
                                                "Peer {truncate_pubkey(&acc)} · "
                                                if obs.is_some() { "Unpinned 0x8011 key" } else { "Missing 0x8011 proof" }
                                            }
                                            div { class: "flex items-center gap-1.5",
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer",
                                                    onclick: move |_| {
                                                        let acc = acc_c.clone();
                                                        let obs = obs_c.clone();
                                                        let toast = toast;
                                                        spawn(async move {
                                                            if let Some(port) = marmot_ui_port() {
                                                                match port.confirm_peer_pq_key(acc, obs).await {
                                                                    Ok(()) => toast.success("Peer post-quantum key confirmed".to_string(), ToastOptions::new()),
                                                                    Err(e) => toast.error(format!("Confirm failed: {e}"), ToastOptions::new()),
                                                                }
                                                            }
                                                        });
                                                    },
                                                    "Confirm Peer Key"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2 py-1 rounded-lg border border-border bg-background text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                                    onclick: move |_| {
                                                        let acc = acc_d.clone();
                                                        let obs = obs_d.clone();
                                                        let toast = toast;
                                                        spawn(async move {
                                                            if let Some(port) = marmot_ui_port()
                                                                && let Err(e) = port.dismiss_peer_pq_key_alert(acc, obs).await
                                                            {
                                                                toast.error(format!("Dismiss failed: {e}"), ToastOptions::new());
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

            // Actionable MDK group alerts (`MARMOT_GROUP_ALERTS`)
            if !group_alerts.is_empty() {
                div { class: "border-b border-border/60 divide-y divide-border/50 shrink-0",
                    for (idx, alert) in group_alerts.iter().enumerate() {
                        {
                            let is_severe = matches!(
                                alert.kind.as_str(),
                                "unrecoverable" | "hydration_quarantined" | "change_not_delivered"
                            );
                            let banner_cls = if is_severe {
                                "px-4 py-2 bg-destructive/10 text-destructive text-xs flex items-center justify-between gap-2"
                            } else {
                                "px-4 py-2 bg-amber-500/10 text-amber-700 dark:text-amber-300 text-xs flex items-center justify-between gap-2"
                            };
                            let gid_dismiss = canonical_gid.clone();
                            let gid_action = canonical_gid.clone();
                            let kind_str = alert.kind.clone();
                            rsx! {
                                div {
                                    key: "alert-{idx}-{alert.kind}",
                                    class: "{banner_cls}",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { class: "break-words", "{alert.detail}" }
                                    }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        if kind_str == "unrecoverable" {
                                            match rejoin_status {
                                                MarmotGroupRejoinStatus::Pending { attempts } => rsx! {
                                                    span { class: "px-2 py-0.5 rounded-md bg-background/60 text-foreground text-[11px] font-medium",
                                                        "Rejoining automatically… (attempt {attempts})"
                                                    }
                                                },
                                                MarmotGroupRejoinStatus::Parked { attempts } => {
                                                    let gid_retry = gid_action.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *rejoin_retry_busy.read(),
                                                            class: "px-2 py-0.5 rounded-md bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let gid = gid_retry.clone();
                                                                let toast = toast;
                                                                rejoin_retry_busy.set(true);
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port.retry_group_rejoin(gid).await {
                                                                            Ok(_) => toast.info("Automatic rejoin requested from group admins".to_string(), ToastOptions::new()),
                                                                            Err(e) => toast.error(format!("Rejoin request failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    }
                                                                    rejoin_retry_busy.set(false);
                                                                });
                                                            },
                                                            "Retry Rejoin ({attempts})"
                                                        }
                                                    }
                                                }
                                                MarmotGroupRejoinStatus::Inactive => {
                                                    let gid_retry = gid_action.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *rejoin_retry_busy.read(),
                                                            class: "px-2 py-0.5 rounded-md bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let gid = gid_retry.clone();
                                                                let toast = toast;
                                                                rejoin_retry_busy.set(true);
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port.retry_group_rejoin(gid).await {
                                                                            Ok(_) => toast.info("Automatic rejoin requested from group admins".to_string(), ToastOptions::new()),
                                                                            Err(e) => toast.error(format!("Rejoin request failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    }
                                                                    rejoin_retry_busy.set(false);
                                                                });
                                                            },
                                                            "Request Auto-Rejoin"
                                                        }
                                                    }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded-md border border-destructive/40 text-destructive text-[11px] font-medium hover:bg-destructive/10 cursor-pointer",
                                                onclick: move |_| {
                                                    show_reset_local_confirm.set(true);
                                                },
                                                "Reset Local State"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            title: "Dismiss alert",
                                            class: "p-1 rounded hover:bg-background/50 cursor-pointer",
                                            onclick: move |_| {
                                                if let Some(port) = marmot_ui_port() {
                                                    port.dismiss_group_alert(&gid_dismiss, idx);
                                                }
                                            },
                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref transfer_label) = import_state.in_progress_label {
                div { class: "border-b border-border bg-primary/5 px-4 py-1.5 text-xs text-muted-foreground flex items-center gap-2 shrink-0",
                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin text-primary shrink-0".to_string() }
                    span { "Receiving earlier messages from {transfer_label}…" }
                }
            }

            if !history_notices.is_empty() {
                div { class: "border-b border-border bg-muted/40 px-4 py-2 text-xs text-muted-foreground flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        ClockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { class: "break-words",
                            "{history_notices[0].detail}"
                        }
                    }
                    button {
                        r#type: "button",
                        title: "Dismiss notice",
                        class: "p-1 rounded hover:bg-background/50 cursor-pointer shrink-0",
                        onclick: {
                            let gid_notice = canonical_gid.clone();
                            move |_| {
                                if let Some(port) = marmot_ui_port() {
                                    port.dismiss_history_notice(&gid_notice);
                                }
                            }
                        },
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            if *show_reset_local_confirm.read() {
                ConfirmModal {
                    title: "Reset local group state?".to_string(),
                    message: "This removes your local MLS copy of this conversation. Try automatic rejoin first; resetting requires an admin to re-invite you manually.".to_string(),
                    confirm_text: Some("Reset Local State".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    destructive: true,
                    on_cancel: move |_| show_reset_local_confirm.set(false),
                    on_confirm: {
                        let gid = canonical_gid.clone();
                        move |_| {
                            show_reset_local_confirm.set(false);
                            let gid = gid.clone();
                            let toast = toast;
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.delete_solo_group(gid).await {
                                        Ok(()) => {
                                            toast.info("Local group reset; ask an admin to re-invite you".to_string(), ToastOptions::new());
                                            if let Some(cb) = on_back {
                                                cb.call(());
                                            } else if embedded {
                                                let _ = nav.replace(route_paths::dms());
                                            } else {
                                                let _ = nav.replace(route_paths::marmot());
                                            }
                                        }
                                        Err(e) => toast.error(format!("Reset failed: {e}"), ToastOptions::new()),
                                    }
                                }
                            });
                        }
                    },
                }
            }

            // Jump-to-unread pill when entering a group with unread messages
            if unread_entry_count > 0
                && !*unread_pill_dismissed.read()
                && let Some(ref unread_id) = first_unread_event_id
            {
                {
                    let target_unread_id = unread_id.clone();
                    let all_ids_unread = visible_ids_for_jump.clone();
                    rsx! {
                        div { class: "flex items-center justify-center px-3 py-1.5 border-b border-primary/25 bg-primary/10 shrink-0",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-primary text-primary-foreground text-[11px] font-semibold shadow-xs hover:opacity-90 cursor-pointer",
                                onclick: move |_| {
                                    jump_to_marmot_hit(target_unread_id.clone(), &all_ids_unread);
                                    unread_pill_dismissed.set(true);
                                },
                                "{unread_entry_count} "
                                if unread_entry_count == 1 { "new message" } else { "new messages" }
                                " · Jump to unread"
                            }
                            button {
                                r#type: "button",
                                aria_label: "Dismiss unread banner",
                                class: "ml-2 p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| unread_pill_dismissed.set(true),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }

            // Message timeline
            ChatTimeline {
                container_id: format!("marmot-timeline-{gid_lower}"),
                room_key: format!("marmot:{gid_lower}"),
                message_count: page_messages.len(),
                tail_key,
                has_more,
                loading_more: *loading_older.read(),
                on_load_older: {
                    let gid_for_older = canonical_gid.clone();
                    move |_| {
                        if start_idx > 0 {
                            visible_limit.with_mut(|n| *n = n.saturating_add(100));
                            return;
                        }
                        if *loading_older.peek() || !has_older_persisted {
                            return;
                        }
                        loading_older.set(true);
                        let gid = gid_for_older.clone();
                        spawn(async move {
                            if let Some(port) = marmot_ui_port()
                                && let Ok(loaded) = port.load_older_group_messages(gid).await
                                && loaded > 0
                            {
                                visible_limit.with_mut(|n| *n = n.saturating_add(loaded));
                            }
                            loading_older.set(false);
                        });
                    }
                },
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
                                let key_lower = msg.event_id.to_ascii_lowercase();
                                let del_rec = index.deletions.get(&key_lower).cloned();
                                let edits_list = index.edits.get(&key_lower).cloned().unwrap_or_default();
                                let rxns = index.reactions.get(&key_lower).cloned().unwrap_or_default();
                                let thread_count = index
                                    .thread_replies
                                    .get(&key_lower)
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
                                    index.poll_votes.get(&key_lower).cloned().unwrap_or_default()
                                } else {
                                    std::collections::HashMap::new()
                                };
                                let my_poll_revision = if msg.kind == KIND_INNER_POLL {
                                    index.latest_poll_vote_revision(&key_lower, &our_pk)
                                } else {
                                    0
                                };
                                let thread_root_for_msg = if msg.kind == KIND_INNER_THREAD_REPLY {
                                    resolve_thread_root_id(&msg, &index.by_id)
                                        .unwrap_or_else(|| msg.event_id.clone())
                                } else {
                                    msg.event_id.clone()
                                };
                                let row_withhold_remote = withholds_remote_fetches(
                                    &group,
                                    &our_pk,
                                    Some(&msg.sender_pubkey_hex),
                                    blocked_users_opt.as_deref(),
                                    is_auth,
                                );
                                let grouped_rxns = group_reactions_with_privacy(
                                    &rxns,
                                    &our_pk,
                                    row_withhold_remote,
                                    group_withhold_remote,
                                    blocked_users_opt.as_deref(),
                                    is_auth,
                                );

                                let is_search_focused = focused_hit_id
                                    .as_deref()
                                    .is_some_and(|fid| fid == msg.event_id);
                                let is_search_match = search_hit_set.contains(&msg.event_id);
                                let row_highlight_cls = if is_search_focused {
                                    "rounded-xl ring-2 ring-primary bg-primary/8 transition"
                                } else if is_search_match {
                                    "rounded-xl bg-amber-500/10 transition"
                                } else {
                                    ""
                                };

                                let msg_event_id = msg.event_id.clone();
                                let msg_kind = msg.kind;
                                let import_divider = imported_first_ids.get(&key_lower).cloned();
                                let is_first_unread = first_unread_event_id
                                    .as_deref()
                                    .is_some_and(|uid| uid == msg_event_id);
                                rsx! {
                                    div {
                                        key: "m-msg-{msg_event_id}",
                                        id: "m-row-{msg_event_id}",
                                        class: "{row_highlight_cls}",
                                        if is_first_unread {
                                            div { class: "flex items-center gap-2 py-2 px-4 text-[11px] font-semibold text-primary",
                                                div { class: "h-px flex-1 bg-primary/45" }
                                                span { class: "px-2.5 py-0.5 rounded-full border border-primary/40 bg-primary/10 shrink-0",
                                                    "New messages"
                                                }
                                                div { class: "h-px flex-1 bg-primary/45" }
                                            }
                                        }
                                        if let Some(imp_label) = import_divider {
                                            div { class: "flex items-center gap-2 py-2 px-4 text-[11px] text-muted-foreground",
                                                div { class: "h-px flex-1 bg-border/70" }
                                                span { class: "px-2.5 py-0.5 rounded-full border border-border/70 bg-muted/50 shrink-0",
                                                    "{imp_label}"
                                                }
                                                div { class: "h-px flex-1 bg-border/70" }
                                            }
                                        }
                                        if show_divider {
                                            ChatDateDivider { label: day_label }
                                        }
                                        if msg_kind == KIND_INNER_SYSTEM {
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
                                                is_disbanded: composer_blocked,
                                                withhold_remote: row_withhold_remote,
                                                link_previews_enabled,
                                                effective_text,
                                                deletion: del_rec,
                                                edited: !edits_list.is_empty(),
                                                reactions: rxns,
                                                grouped_reactions: grouped_rxns,
                                                thread_count,
                                                thread_root_id: thread_root_for_msg,
                                                reply_preview,
                                                quote_preview,
                                                poll_votes,
                                                my_poll_revision,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Queued / Uncertain outbound sends (`MARMOT_PENDING_SENDS`)
            if !pending_sends.is_empty() {
                div { class: "border-t border-border/60 bg-muted/40 px-3 py-1.5 space-y-1 shrink-0",
                    for ps in pending_sends.clone() {
                        {
                            let gid_retry = canonical_gid.clone();
                            let gid_disc = canonical_gid.clone();
                            let sid_retry = ps.id.clone();
                            let sid_disc = ps.id.clone();
                            let needs_action = ps.state != MarmotPendingSendState::AcceptedPending;
                            rsx! {
                                div {
                                    key: "ps-{ps.id}",
                                    class: "flex items-center justify-between gap-2 text-[11px]",
                                    div { class: "flex items-center gap-1.5 min-w-0 text-muted-foreground",
                                        if ps.state == MarmotPendingSendState::AcceptedPending {
                                            SpinnerIcon { class: "w-3 h-3 animate-spin shrink-0".to_string() }
                                            span { class: "truncate", "Queued (waiting for group sync): {ps.preview}" }
                                        } else {
                                            AlertTriangleIcon { class: "w-3 h-3 text-amber-500 shrink-0".to_string() }
                                            span { class: "truncate text-amber-700 dark:text-amber-300",
                                                "Delivery uncertain: {ps.preview}"
                                            }
                                        }
                                    }
                                    if needs_action {
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded bg-primary text-primary-foreground font-semibold cursor-pointer",
                                                onclick: move |_| {
                                                    let gid = gid_retry.clone();
                                                    let sid = sid_retry.clone();
                                                    let toast = toast;
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port()
                                                            && let Err(e) = port.retry_pending_send(gid, sid).await
                                                        {
                                                            toast.error(format!("Retry failed: {e}"), ToastOptions::new());
                                                        }
                                                    });
                                                },
                                                "Retry"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded border border-border text-muted-foreground hover:text-foreground cursor-pointer",
                                                onclick: move |_| {
                                                    if let Some(port) = marmot_ui_port() {
                                                        port.discard_pending_send(&gid_disc, &sid_disc);
                                                    }
                                                },
                                                "Discard"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Pending unsolicited group invitation decision banner (replaces composer
            // so zero messages or media fetches occur prior to explicit acceptance).
            if is_pending_confirmation {
                {
                    let gid_accept = canonical_gid.clone();
                    let gid_decline = canonical_gid.clone();
                    let gid_step_down = canonical_gid.clone();
                    let gid_ignore = canonical_gid.clone();
                    let welcomer_pk = group.welcomer_pubkey_hex.clone().unwrap_or_default();
                    let welcomer_name = if welcomer_pk.is_empty() {
                        "Unknown inviter".to_string()
                    } else {
                        profiles::get_cached_profile_tracked(&welcomer_pk)
                            .map(|p| p.get_display_name())
                            .unwrap_or_else(|| truncate_pubkey(&welcomer_pk))
                    };
                    let welcomer_trusted =
                        !welcomer_pk.is_empty() && wot_store::is_known_or_trusted(&welcomer_pk);
                    let decision_busy = *invite_decision_busy.read();
                    let pending_step_down = *decline_admin_step_down_count.read();
                    let is_admin_depletion = *decline_admin_depletion.read();
                    rsx! {
                        div { class: "border-t border-emerald-500/30 bg-card/95 p-3.5 sm:p-4 space-y-2.5 shrink-0",
                            div { class: "flex items-start gap-2.5",
                                div { class: "w-9 h-9 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                                    ShieldIcon { class: "w-4.5 h-4.5".to_string() }
                                }
                                div { class: "min-w-0 flex-1 space-y-1",
                                    div { class: "flex items-center gap-1.5 flex-wrap text-xs font-semibold text-foreground",
                                        span { "Pending group invitation" }
                                        if welcomer_trusted {
                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 text-[10px] font-medium",
                                                ShieldIcon { class: "w-3 h-3".to_string() }
                                                "Trusted (WoT)"
                                            }
                                        } else {
                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full bg-amber-500/10 text-amber-600 dark:text-amber-400 text-[10px] font-medium",
                                                "Outside WoT"
                                            }
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        "Invited by {welcomer_name}. Remote avatars, media, and link previews stay blocked until you accept."
                                    }
                                }
                            }
                            if let Some(active_admins) = pending_step_down {
                                div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-2.5 flex flex-wrap items-center justify-between gap-2 text-xs text-amber-700 dark:text-amber-300",
                                    span {
                                        "You were granted an admin seat ({active_admins} live admins). Confirm stepping down as admin and broadcasting Leave, or choose Ignore & Forget to drop locally without contacting relays."
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: decision_busy,
                                        class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground font-semibold disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            if *invite_decision_busy.peek() {
                                                return;
                                            }
                                            let gid = gid_step_down.clone();
                                            let toast = toast;
                                            invite_decision_busy.set(true);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port.decline_pending_group_invitation(gid, true).await {
                                                        Ok(MarmotDeclineInviteOutcome::Declined) => {
                                                            decline_admin_step_down_count.set(None);
                                                            toast.info(
                                                                "Stepped down and left group".to_string(),
                                                                ToastOptions::new(),
                                                            );
                                                            if let Some(cb) = on_back {
                                                                cb.call(());
                                                            } else if !embedded {
                                                                let _ = nav.push(route_paths::marmot());
                                                            }
                                                        }
                                                        Ok(MarmotDeclineInviteOutcome::AdminDepletion) => {
                                                            decline_admin_step_down_count.set(None);
                                                            decline_admin_depletion.set(true);
                                                        }
                                                        Ok(MarmotDeclineInviteOutcome::AdminStepDownRequired { active_admin_count }) => {
                                                            decline_admin_step_down_count.set(Some(active_admin_count));
                                                        }
                                                        Err(e) => {
                                                            toast.error(
                                                                format!("Couldn't publish Leave ({e}). You can use Ignore & Forget locally."),
                                                                ToastOptions::new(),
                                                            );
                                                        }
                                                    }
                                                }
                                                invite_decision_busy.set(false);
                                            });
                                        },
                                        "Confirm Step Down & Leave"
                                    }
                                }
                            }
                            if is_admin_depletion {
                                div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-2.5 text-xs text-amber-700 dark:text-amber-300",
                                    "You are the sole live admin in this invitation, so MLS cannot step down on relays. Use Ignore & Forget to remove it locally with zero relay contact."
                                }
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                button {
                                    r#type: "button",
                                    disabled: decision_busy,
                                    class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *invite_decision_busy.peek() {
                                            return;
                                        }
                                        let gid = gid_accept.clone();
                                        let toast = toast;
                                        invite_decision_busy.set(true);
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.accept_pending_group_invitation(gid).await {
                                                    Ok(summary) => {
                                                        toast.success(
                                                            format!(
                                                                "Accepted invitation to {}",
                                                                if summary.name.is_empty() {
                                                                    "encrypted chat"
                                                                } else {
                                                                    &summary.name
                                                                }
                                                            ),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                    Err(e) => {
                                                        toast.error(
                                                            format!("Couldn't accept invitation: {e}"),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                }
                                            }
                                            invite_decision_busy.set(false);
                                        });
                                    },
                                    if decision_busy {
                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                        span { "Working…" }
                                    } else {
                                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Accept Invitation" }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    disabled: decision_busy,
                                    class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-destructive/40 bg-destructive/10 hover:bg-destructive/15 text-destructive text-xs font-semibold disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *invite_decision_busy.peek() {
                                            return;
                                        }
                                        let gid = gid_decline.clone();
                                        let toast = toast;
                                        invite_decision_busy.set(true);
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.decline_pending_group_invitation(gid, false).await {
                                                    Ok(MarmotDeclineInviteOutcome::Declined) => {
                                                        toast.info(
                                                            "Invitation declined and left group".to_string(),
                                                            ToastOptions::new(),
                                                        );
                                                        if let Some(cb) = on_back {
                                                            cb.call(());
                                                        } else if !embedded {
                                                            let _ = nav.push(route_paths::marmot());
                                                        }
                                                    }
                                                    Ok(MarmotDeclineInviteOutcome::AdminStepDownRequired { active_admin_count }) => {
                                                        decline_admin_step_down_count.set(Some(active_admin_count));
                                                        decline_admin_depletion.set(false);
                                                    }
                                                    Ok(MarmotDeclineInviteOutcome::AdminDepletion) => {
                                                        decline_admin_step_down_count.set(None);
                                                        decline_admin_depletion.set(true);
                                                    }
                                                    Err(e) => {
                                                        toast.error(
                                                            format!("Couldn't publish Leave ({e}). Use Ignore & Forget to drop locally."),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                }
                                            }
                                            invite_decision_busy.set(false);
                                        });
                                    },
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Decline & Leave" }
                                }
                                button {
                                    r#type: "button",
                                    disabled: decision_busy,
                                    title: "Drop this invitation locally without contacting group relays",
                                    class: "inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *invite_decision_busy.peek() {
                                            return;
                                        }
                                        let gid = gid_ignore.clone();
                                        let toast = toast;
                                        invite_decision_busy.set(true);
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.decline_pending_group_invitation_local(gid).await {
                                                    Ok(()) => {
                                                        toast.info(
                                                            "Invitation ignored and forgotten locally".to_string(),
                                                            ToastOptions::new(),
                                                        );
                                                        if let Some(cb) = on_back {
                                                            cb.call(());
                                                        } else if !embedded {
                                                            let _ = nav.push(route_paths::marmot());
                                                        }
                                                    }
                                                    Err(e) => {
                                                        toast.error(
                                                            format!("Couldn't forget invitation locally: {e}"),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                }
                                            }
                                            invite_decision_busy.set(false);
                                        });
                                    },
                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Ignore & Forget" }
                                }
                            }
                        }
                    }
                }
            }

            // Sibling composer bar (isolated draft + edit_buffer so typing never re-renders the timeline)
            if !composer_blocked {
                MarmotComposer {
                    group_id: canonical_gid.clone(),
                    composer_blocked,
                    reply_target,
                    edit_target,
                    index: message_index,
                    uploading_media,
                    show_poll_modal,
                }
            }

            // Overlays: Poll Creator, Event Inspector, Edit History, Reaction Details, Thread Drawer, Delete Dialog, Report Dialog, Admin Mod Queue
            CreatePollModal {
                open: show_poll_modal,
                group_id: canonical_gid.clone(),
                on_close: move |_| show_poll_modal.set(false),
            }

            if let Some((insp_msg, insp_deleted)) = inspector_target.read().clone() {
                EventInspectorModal {
                    message: insp_msg,
                    is_deleted: insp_deleted,
                    on_close: move |_| inspector_target.set(None),
                }
            }

            if let Some(hist_msg) = edit_history_target.read().clone() {
                {
                    let edits_for_hist = index
                        .edits
                        .get(&hist_msg.event_id.to_ascii_lowercase())
                        .cloned()
                        .unwrap_or_default();
                    rsx! {
                        EditHistoryModal {
                            original_content: hist_msg.content,
                            original_ts: hist_msg.created_at,
                            edits: edits_for_hist,
                            on_close: move |_| edit_history_target.set(None),
                        }
                    }
                }
            }

            if let Some(rxns) = reaction_details_target.read().clone() {
                ReactionDetailsModal {
                    group_id: canonical_gid.clone(),
                    reactions: rxns,
                    withhold_remote: group_withhold_remote,
                    on_close: move |_| reaction_details_target.set(None),
                }
            }

            {
                let t_root_id = thread_root_id.read().clone();
                let t_root_lower = t_root_id.as_ref().map(|id| id.to_ascii_lowercase());
                let root_msg = t_root_lower
                    .as_ref()
                    .and_then(|id| index.by_id.get(id).cloned());
                let t_replies = t_root_lower
                    .as_ref()
                    .and_then(|id| index.thread_replies.get(id).cloned())
                    .unwrap_or_default();
                rsx! {
                    ThreadDrawerSheet {
                        open: t_root_id.is_some(),
                        group_id: canonical_gid.clone(),
                        root_message: root_msg,
                        replies: t_replies,
                        index: message_index,
                        our_pubkey_hex: our_pk.clone(),
                        is_disbanded: composer_blocked,
                        withhold_remote: group_withhold_remote,
                        link_previews_enabled,
                        on_close: move |_| thread_root_id.set(None),
                    }
                }
            }

            if let Some(target_msg) = delete_confirm_target.read().clone() {
                DeleteMessageModal {
                    group_id: canonical_gid.clone(),
                    target_msg,
                    our_pk: our_pk.clone(),
                    is_admin,
                    on_close: move |_| delete_confirm_target.set(None),
                }
            }

            if let Some(target_msg) = report_target.read().clone() {
                ReportMessageModal {
                    group_id: canonical_gid.clone(),
                    target_msg,
                    on_close: move |_| report_target.set(None),
                }
            }

            // Forward message picker modal across accepted Marmot chats
            if let Some(fwd_msg) = forward_target.read().clone() {
                {
                    let eligible_groups: Vec<_> = MARMOT_GROUPS
                        .read()
                        .iter()
                        .filter(|g| {
                            !g.is_device_group
                                && !g.pending_confirmation
                                && !g.is_removed
                                && g.lifecycle != GroupLifecycle::Disbanded
                        })
                        .cloned()
                        .collect();
                    let source_gid = canonical_gid.clone();
                    let fwd_text = index
                        .effective_content(&fwd_msg)
                        .map(str::to_string)
                        .unwrap_or_else(|| fwd_msg.content.clone());
                    let fwd_atts = extract_imeta_attachments(&fwd_msg.tags);
                    rsx! {
                        Modal {
                            open: forward_open,
                            on_close: move |_| forward_target.set(None),
                            title: Some("Forward Message".to_string()),
                            size: Some(ModalSize::Md),
                            div { class: "p-4 space-y-3",
                                p { class: "text-xs text-muted-foreground",
                                    "Choose an encrypted Marmot chat to forward this message to:"
                                }
                                if !fwd_text.trim().is_empty() {
                                    div { class: "rounded-xl border border-border bg-muted/40 px-3 py-2 text-xs text-foreground line-clamp-3",
                                        "{fwd_text}"
                                    }
                                }
                                if !fwd_atts.is_empty() {
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Includes {fwd_atts.len()} encrypted attachment(s) — re-encrypted for the destination group."
                                    }
                                }
                                div { class: "max-h-72 overflow-y-auto divide-y divide-border/50 rounded-xl border border-border",
                                    if eligible_groups.is_empty() {
                                        p { class: "p-4 text-xs text-muted-foreground text-center",
                                            "No other active Marmot chats available."
                                        }
                                    } else {
                                        for target_g in eligible_groups {
                                            {
                                                let dest_gid = target_g.mls_group_id_hex.clone();
                                                let dest_title = resolve_group_display_title(&target_g, &our_pk);
                                                let src_gid_click = source_gid.clone();
                                                let text_click = fwd_text.clone();
                                                let atts_click = fwd_atts.clone();
                                                let dest_title_toast = dest_title.clone();
                                                rsx! {
                                                    button {
                                                        key: "fwd-{dest_gid}",
                                                        r#type: "button",
                                                        disabled: *forwarding_busy.read(),
                                                        class: "w-full px-3 py-2.5 flex items-center justify-between gap-2 text-left hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            if *forwarding_busy.peek() {
                                                                return;
                                                            }
                                                            forwarding_busy.set(true);
                                                            let dest = dest_gid.clone();
                                                            let src = src_gid_click.clone();
                                                            let body = text_click.clone();
                                                            let atts = atts_click.clone();
                                                            let label = dest_title_toast.clone();
                                                            let toast = toast;
                                                            spawn(async move {
                                                                let Some(port) = marmot_ui_port() else {
                                                                    forwarding_busy.set(false);
                                                                    return;
                                                                };
                                                                let res = if !atts.is_empty() {
                                                                    let mut re_items = Vec::new();
                                                                    let mut fetch_err = None;
                                                                    for att in atts {
                                                                        match port
                                                                            .fetch_and_decrypt_group_media(
                                                                                src.clone(),
                                                                                att.clone(),
                                                                            )
                                                                            .await
                                                                        {
                                                                            Ok(bytes) => re_items.push((
                                                                                bytes,
                                                                                att.filename,
                                                                                att.media_type,
                                                                            )),
                                                                            Err(e) => {
                                                                                fetch_err = Some(e);
                                                                                break;
                                                                            }
                                                                        }
                                                                    }
                                                                    if let Some(err) = fetch_err {
                                                                        Err(err)
                                                                    } else {
                                                                        port.send_group_media_batch(
                                                                            dest, re_items, body, None,
                                                                        )
                                                                        .await
                                                                        .map(|_| ())
                                                                    }
                                                                } else {
                                                                    port.send_group_message(dest, body, None)
                                                                        .await
                                                                        .map(|_| ())
                                                                };
                                                                match res {
                                                                    Ok(()) => {
                                                                        toast.success(
                                                                            format!("Forwarded to {label}"),
                                                                            ToastOptions::new(),
                                                                        );
                                                                        forward_target.set(None);
                                                                    }
                                                                    Err(e) => {
                                                                        toast.error(
                                                                            format!("Forward failed: {e}"),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                }
                                                                forwarding_busy.set(false);
                                                            });
                                                        },
                                                        span { class: "text-xs font-medium text-foreground truncate", "{dest_title}" }
                                                        span { class: "text-[11px] text-primary font-semibold shrink-0", "Send" }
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
                                        let is_rep_busy = busy_mod_report.read().as_deref()
                                            == Some(rep.report_event_id.as_str());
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
                                                        disabled: is_rep_busy,
                                                        class: "flex-1 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            if busy_mod_report.peek().as_deref()
                                                                == Some(rep_id_remove.as_str())
                                                            {
                                                                return;
                                                            }
                                                            let gid = gid_remove.clone();
                                                            let tid = target_id_remove.clone();
                                                            let rid = rep_id_remove.clone();
                                                            let rid_done = rid.clone();
                                                            let mut busy_sig = busy_mod_report;
                                                            let toast = toast;
                                                            busy_mod_report.set(Some(rid.clone()));
                                                            spawn_forever_catch_unwind("marmot_mod_remove_message", async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port
                                                                        .send_group_rumor(
                                                                            gid.clone(),
                                                                            KIND_INNER_ADMIN_REMOVE,
                                                                            ADMIN_REMOVE_CONTENT_V1.to_string(),
                                                                            build_admin_remove_tags(&tid),
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(_) => {
                                                                            if let Err(e) = port
                                                                                .send_group_rumor(
                                                                                    gid,
                                                                                    KIND_INNER_REVIEW,
                                                                                    String::new(),
                                                                                    build_dismissal_tags(&[&rid]),
                                                                                )
                                                                                .await
                                                                            {
                                                                                toast.error(
                                                                                    format!("Message removed, but report dismiss failed: {e}"),
                                                                                    ToastOptions::new(),
                                                                                );
                                                                            } else {
                                                                                toast.success(
                                                                                    "Message removed".to_string(),
                                                                                    ToastOptions::new(),
                                                                                );
                                                                            }
                                                                        }
                                                                        Err(e) => {
                                                                            toast.error(
                                                                                format!("Remove failed: {e}"),
                                                                                ToastOptions::new(),
                                                                            );
                                                                        }
                                                                    }
                                                                } else {
                                                                    toast.error(
                                                                        "Marmot port unavailable".to_string(),
                                                                        ToastOptions::new(),
                                                                    );
                                                                }
                                                                if let Ok(mut guard) = busy_sig.try_write()
                                                                    && guard.as_deref() == Some(rid_done.as_str())
                                                                {
                                                                    *guard = None;
                                                                }
                                                            });
                                                        },
                                                        "Remove Message"
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_rep_busy,
                                                        class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            if busy_mod_report.peek().as_deref()
                                                                == Some(rep_id_dismiss.as_str())
                                                            {
                                                                return;
                                                            }
                                                            let gid = gid_dismiss.clone();
                                                            let rid = rep_id_dismiss.clone();
                                                            let rid_done = rid.clone();
                                                            let mut busy_sig = busy_mod_report;
                                                            let toast = toast;
                                                            busy_mod_report.set(Some(rid.clone()));
                                                            spawn_forever_catch_unwind("marmot_mod_dismiss_report", async move {
                                                                if let Some(port) = marmot_ui_port() {
                                                                    match port
                                                                        .send_group_rumor(
                                                                            gid,
                                                                            KIND_INNER_REVIEW,
                                                                            String::new(),
                                                                            build_dismissal_tags(&[&rid]),
                                                                        )
                                                                        .await
                                                                    {
                                                                        Ok(_) => toast.info("Report dismissed".to_string(), ToastOptions::new()),
                                                                        Err(e) => toast.error(format!("Dismiss failed: {e}"), ToastOptions::new()),
                                                                    }
                                                                } else {
                                                                    toast.error(
                                                                        "Marmot port unavailable".to_string(),
                                                                        ToastOptions::new(),
                                                                    );
                                                                }
                                                                if let Ok(mut guard) = busy_sig.try_write()
                                                                    && guard.as_deref() == Some(rid_done.as_str())
                                                                {
                                                                    *guard = None;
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

/// Isolated sibling composer so keystrokes in `draft` or `edit_buffer` never
/// trigger re-renders of `MarmotChatWorkspace` or `ChatTimeline`.
#[component]
fn MarmotComposer(
    group_id: ReadSignal<String>,
    composer_blocked: bool,
    mut reply_target: Signal<Option<DecryptedMarmotMessage>>,
    mut edit_target: Signal<Option<(DecryptedMarmotMessage, String)>>,
    index: Memo<Arc<GroupMessageIndex>>,
    mut uploading_media: Signal<bool>,
    mut show_poll_modal: Signal<bool>,
) -> Element {
    let toast = consume_toast();
    let file_picker = use_file_picker();
    let mut draft = use_signal(|| {
        let rk = format!("mls:{}", group_id.peek().to_ascii_lowercase());
        marmot_ui_port()
            .map(|p| p.get_draft_peek(&rk))
            .unwrap_or_default()
    });
    let mut edit_buffer = use_signal(String::new);
    let mut composer_custom_emojis: Signal<Vec<(String, String)>> = use_signal(Vec::new);
    let mut show_voice_recorder = use_signal(|| false);
    let sending = use_signal(|| false);

    // Reload persisted draft when switching groups.
    use_effect(move || {
        let gid = group_id.read().to_ascii_lowercase();
        let rk = format!("mls:{gid}");
        edit_buffer.set(String::new());
        composer_custom_emojis.set(Vec::new());
        show_voice_recorder.set(false);
        if let Some(port) = marmot_ui_port() {
            draft.set(port.get_draft_peek(&rk));
        } else {
            draft.set(String::new());
        }
    });

    // Populate isolated edit buffer when entering edit mode (leaving `draft` & `DM_DRAFTS` untouched).
    use_effect(move || {
        if let Some((_, prefill)) = edit_target.read().clone() {
            edit_buffer.set(prefill);
        } else {
            edit_buffer.set(String::new());
        }
    });

    let canonical_gid = group_id.read().clone();
    let room_key = format!("mls:{}", canonical_gid.to_ascii_lowercase());
    let is_editing = edit_target.read().is_some();
    let active_value = if is_editing {
        edit_buffer.read().clone()
    } else {
        draft.read().clone()
    };

    let upload_batch = {
        let gid = canonical_gid.clone();
        let rk = room_key.clone();
        move |files: Vec<PickedFile>| {
            let mut uploading_media = uploading_media;
            let mut draft = draft;
            let mut reply_target = reply_target;
            if files.is_empty() || *uploading_media.peek() || composer_blocked {
                return;
            }
            let gid = gid.clone();
            let rk = rk.clone();
            let reply_id = reply_target.peek().as_ref().map(|m| m.event_id.clone());
            let caption = if edit_target.peek().is_none() {
                draft.peek().trim().to_string()
            } else {
                String::new()
            };
            let clear_draft = !caption.is_empty();
            let toast = toast;
            uploading_media.set(true);
            spawn(async move {
                let uploaded = upload_picked_files(gid, files, caption, reply_id, toast).await;
                if uploaded > 0 {
                    if clear_draft {
                        draft.set(String::new());
                        if let Some(port) = marmot_ui_port() {
                            port.set_draft(&rk, String::new());
                        }
                    }
                    reply_target.set(None);
                }
                uploading_media.set(false);
            });
        }
    };

    let on_media_picked_multi = {
        let upload_for_picker = upload_batch.clone();
        move |results: Vec<Result<PickedFile, String>>| {
            let mut picked = Vec::new();
            for res in results {
                match res {
                    Ok(f) => picked.push(f),
                    Err(err) => {
                        if !err.to_ascii_lowercase().contains("cancel") {
                            toast.error(err, ToastOptions::new());
                        }
                    }
                }
            }
            if !picked.is_empty() {
                upload_for_picker(picked);
            }
        }
    };
    let on_media_picked_input = on_media_picked_multi.clone();
    let upload_for_voice = {
        let ub = upload_batch.clone();
        move |file: PickedFile| ub(vec![file])
    };
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    let upload_for_paste = {
        let ub = upload_batch;
        move |file: PickedFile| ub(vec![file])
    };

    let send_text = {
        let gid = canonical_gid.clone();
        let rk = room_key.clone();
        move || {
            let mut sending = sending;
            let mut draft = draft;
            let mut edit_buffer = edit_buffer;
            let mut edit_target = edit_target;
            let mut reply_target = reply_target;
            if *sending.peek() || composer_blocked {
                return;
            }
            let editing = edit_target.peek().clone();
            let text = if editing.is_some() {
                edit_buffer.peek().trim().to_string()
            } else {
                draft.peek().trim().to_string()
            };
            if text.is_empty() {
                return;
            }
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
                let res = if let Some((orig, _)) = editing {
                    port.send_group_message_edit(gid, orig.event_id, text)
                        .await
                        .map(|_| true)
                } else {
                    let reply_id = replying.map(|m| m.event_id);
                    let mention_tags = extract_mention_p_tags(&text);
                    let emoji_tags: Vec<Vec<String>> = composer_custom_emojis
                        .peek()
                        .iter()
                        .filter(|(sc, _)| text.contains(&format!(":{sc}:")))
                        .map(|(sc, url)| vec!["emoji".to_string(), sc.clone(), url.clone()])
                        .collect();
                    if mention_tags.is_empty() && emoji_tags.is_empty() {
                        port.send_group_message(gid, text, reply_id)
                            .await
                            .map(|_| false)
                    } else {
                        let mut tags =
                            Vec::with_capacity(mention_tags.len() + emoji_tags.len() + 2);
                        if let Some(ref rid) = reply_id {
                            tags.extend(nostrblue_protocol::marmot_types::build_marmot_reply_tags(
                                rid,
                            ));
                        }
                        tags.extend(mention_tags);
                        tags.extend(emoji_tags);
                        port.send_group_rumor(gid, KIND_INNER_CHAT_RUMOR, text, tags)
                            .await
                            .map(|_| false)
                    }
                };
                match res {
                    Ok(was_edit) => {
                        if was_edit {
                            edit_target.set(None);
                            edit_buffer.set(String::new());
                        } else {
                            draft.set(String::new());
                            composer_custom_emojis.set(Vec::new());
                            reply_target.set(None);
                            port.set_draft(&rk, String::new());
                        }
                    }
                    Err(e) => {
                        toast.error(format!("Send failed: {e}"), ToastOptions::new());
                    }
                }
                sending.set(false);
            });
        }
    };

    let idx_arc = index.read().clone();

    rsx! {
        div { class: "border-t border-border/70 bg-background/95 p-2.5 sm:p-3 space-y-2 shrink-0",
            // Reply or Edit context banner
            if is_editing {
                div { class: "flex items-center justify-between gap-2 px-3 py-1.5 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs",
                    span { class: "font-medium text-amber-700 dark:text-amber-300 truncate",
                        "Editing message"
                    }
                    button {
                        r#type: "button",
                        class: "text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| {
                            edit_target.set(None);
                            edit_buffer.set(String::new());
                        },
                        XIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            } else if let Some(ref rep) = *reply_target.read() {
                {
                    let (_, preview) = idx_arc.safe_quote_preview(&rep.event_id);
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

            // Inline MLS-encrypted Voice-Note Recorder panel (scrubbed & uploaded via Blossom)
            if *show_voice_recorder.read() {
                MarmotInlineVoiceRecorder {
                    disabled: *uploading_media.read() || composer_blocked,
                    on_close: move |_| show_voice_recorder.set(false),
                    on_complete: {
                        let upload_voice = upload_for_voice.clone();
                        move |(bytes, mime_type): (Vec<u8>, String)| {
                            show_voice_recorder.set(false);
                            let ext = if mime_type.contains("mp4") || mime_type.contains("m4a") {
                                "m4a"
                            } else if mime_type.contains("ogg") {
                                "ogg"
                            } else if mime_type.contains("wav") {
                                "wav"
                            } else {
                                "webm"
                            };
                            let clean_mime = mime_type
                                .split(';')
                                .next()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("audio/webm")
                                .to_string();
                            upload_voice(PickedFile {
                                name: format!("voice-note.{ext}"),
                                bytes,
                                mime_type: clean_mime,
                            });
                        }
                    },
                }
            }

            // Hidden cross-platform multi-file picker input
            input {
                r#type: "file",
                multiple: true,
                id: "{file_picker.input_id()}",
                accept: MARMOT_MEDIA_SPEC.accept,
                class: "hidden",
                onchange: move |_| file_picker.take_input_multiple(MARMOT_MEDIA_SPEC, on_media_picked_input.clone()),
            }

            div { class: "flex items-end gap-1.5 sm:gap-2",
                button {
                    r#type: "button",
                    title: "Send encrypted files or images (supports multiple)",
                    disabled: *uploading_media.read(),
                    class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50 shrink-0",
                    onclick: move |_| file_picker.pick_multiple(MARMOT_MEDIA_SPEC, on_media_picked_multi.clone()),
                    if *uploading_media.read() {
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                    } else {
                        ImageAltIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    title: "Record encrypted voice note (MLS + Blossom)",
                    aria_label: "Record encrypted voice note",
                    disabled: *uploading_media.read(),
                    class: if *show_voice_recorder.read() {
                        "p-2 rounded-xl bg-primary/15 text-primary transition cursor-pointer shrink-0"
                    } else {
                        "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50 shrink-0"
                    },
                    onclick: move |_| {
                        let next = !*show_voice_recorder.peek();
                        show_voice_recorder.set(next);
                    },
                    MicrophoneIcon { class: "w-4 h-4".to_string() }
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
                    on_emoji_selected: {
                        let rk = room_key.clone();
                        move |sel| {
                            let ins = match sel {
                                nostrblue_core::utils::custom_emoji::EmojiSelection::Native { emoji } => emoji,
                                nostrblue_core::utils::custom_emoji::EmojiSelection::Custom { shortcode, url, .. } => {
                                    if nostrblue_protocol::validation::is_public_media_url(&url) {
                                        let mut list = composer_custom_emojis.peek().clone();
                                        if !list.iter().any(|(s, _)| s == &shortcode) {
                                            list.push((shortcode.clone(), url));
                                            composer_custom_emojis.set(list);
                                        }
                                    }
                                    format!(":{shortcode}:")
                                }
                            };
                            if edit_target.peek().is_some() {
                                let mut cur = edit_buffer.peek().clone();
                                cur.push_str(&ins);
                                edit_buffer.set(cur);
                            } else {
                                let mut cur = draft.peek().clone();
                                cur.push_str(&ins);
                                draft.set(cur.clone());
                                if let Some(port) = marmot_ui_port() {
                                    port.set_draft(&rk, cur);
                                }
                            }
                        }
                    },
                }
                textarea {
                    rows: "1",
                    placeholder: if is_editing { "Edit message…" } else { "Write an encrypted message…" },
                    value: "{active_value}",
                    class: "flex-1 min-h-[40px] max-h-36 resize-y rounded-xl border border-border bg-card px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                    oninput: {
                        let rk = room_key.clone();
                        move |e| {
                            let val = e.value();
                            if edit_target.peek().is_some() {
                                edit_buffer.set(val);
                            } else {
                                draft.set(val.clone());
                                if let Some(port) = marmot_ui_port() {
                                    port.set_draft(&rk, val);
                                }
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
                                        if !bytes.is_empty() {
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
                    aria_label: if is_editing { "Save edit" } else { "Send message" },
                    disabled: active_value.trim().is_empty() || *sending.read(),
                    class: "p-2.5 rounded-xl bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 transition cursor-pointer shrink-0",
                    onclick: move |_| send_text(),
                    if *sending.read() {
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                    } else if is_editing {
                        CheckIcon { class: "w-4 h-4".to_string() }
                    } else {
                        SendIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
        }
    }
}

#[component]
fn DeleteMessageModal(
    group_id: String,
    target_msg: DecryptedMarmotMessage,
    our_pk: String,
    is_admin: bool,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut submitting = use_signal(|| false);
    let mut error_msg: Signal<Option<String>> = use_signal(|| None);
    let can_delete_for_all =
        target_msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk) || is_admin;
    let is_own = target_msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
    let gid_all = group_id.clone();
    let gid_me = group_id;
    let tid_all = target_msg.event_id.clone();
    let tid_me = target_msg.event_id;
    let busy = *submitting.read();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            dismissible: !busy,
            title: Some("Delete Message".to_string()),
            size: Some(ModalSize::Sm),
            div { class: "p-4 space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Choose whether to retract this message for all group members or remove it only on this device."
                }
                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive break-words",
                        "{err}"
                    }
                }
                div { class: "flex flex-col gap-2",
                    if can_delete_for_all {
                        button {
                            r#type: "button",
                            disabled: busy,
                            class: "w-full py-2 px-3 rounded-xl bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer inline-flex items-center justify-center gap-1.5",
                            onclick: move |_| {
                                if *submitting.peek() {
                                    return;
                                }
                                let gid = gid_all.clone();
                                let tid = tid_all.clone();
                                let toast = toast;
                                submitting.set(true);
                                error_msg.set(None);
                                spawn(async move {
                                    let res = if let Some(port) = marmot_ui_port() {
                                        if is_own {
                                            port.send_group_message_delete(gid, tid, None)
                                                .await
                                                .map(|_| ())
                                        } else {
                                            port.send_group_rumor(
                                                gid,
                                                KIND_INNER_ADMIN_REMOVE,
                                                ADMIN_REMOVE_CONTENT_V1.to_string(),
                                                build_admin_remove_tags(&tid),
                                            )
                                            .await
                                            .map(|_| ())
                                        }
                                    } else {
                                        Err("Marmot port unavailable".to_string())
                                    };
                                    match res {
                                        Ok(()) => {
                                            toast.success(
                                                if is_own {
                                                    "Message deleted".to_string()
                                                } else {
                                                    "Message removed by admin".to_string()
                                                },
                                                ToastOptions::new(),
                                            );
                                            on_close.call(());
                                        }
                                        Err(e) => {
                                            submitting.set(false);
                                            error_msg.set(Some(e.clone()));
                                            toast.error(
                                                format!("Delete failed: {e}"),
                                                ToastOptions::new(),
                                            );
                                        }
                                    }
                                });
                            },
                            if busy {
                                SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            }
                            if is_own { "Delete for everyone" } else { "Remove for everyone (Admin)" }
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "w-full py-2 px-3 rounded-xl border border-border bg-card hover:bg-accent disabled:opacity-50 text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            if *submitting.peek() {
                                return;
                            }
                            let gid = gid_me.clone();
                            let tid = tid_me.clone();
                            let toast = toast;
                            submitting.set(true);
                            error_msg.set(None);
                            spawn(async move {
                                let res = if let Some(port) = marmot_ui_port() {
                                    port.delete_group_message_local(gid, tid).await
                                } else {
                                    Err("Marmot port unavailable".to_string())
                                };
                                match res {
                                    Ok(()) => on_close.call(()),
                                    Err(e) => {
                                        submitting.set(false);
                                        error_msg.set(Some(e.clone()));
                                        toast.error(
                                            format!("Delete failed: {e}"),
                                            ToastOptions::new(),
                                        );
                                    }
                                }
                            });
                        },
                        "Delete for me only"
                    }
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "w-full py-2 px-3 rounded-xl text-xs text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            if !*submitting.peek() {
                                on_close.call(());
                            }
                        },
                        "Cancel"
                    }
                }
            }
        }
    }
}

#[component]
fn ReportMessageModal(
    group_id: String,
    target_msg: DecryptedMarmotMessage,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut selected_reason = use_signal(|| ReportReason::Spam);
    let mut report_reason = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error_msg: Signal<Option<String>> = use_signal(|| None);
    let busy = *submitting.read();
    let current_reason = *selected_reason.read();

    rsx! {
        Modal {
            open,
            on_close: Some(on_close),
            dismissible: !busy,
            title: Some("Report Message to Group Admins".to_string()),
            size: Some(ModalSize::Sm),
            div { class: "p-4 space-y-3",
                p { class: "text-xs text-muted-foreground",
                    "Reports stay end-to-end encrypted inside this MLS group and are reviewed by group admins."
                }
                div { class: "space-y-1.5",
                    p { class: "text-[11px] font-medium text-foreground", "Category (NIP-56)" }
                    div { class: "flex flex-wrap gap-1.5",
                        for &reason_opt in ReportReason::ALL {
                            {
                                let active = current_reason == reason_opt;
                                let btn_class = if active {
                                    "px-2.5 py-1 rounded-full border border-destructive/60 bg-destructive/15 text-destructive text-xs font-semibold transition cursor-pointer disabled:opacity-50"
                                } else {
                                    "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50"
                                };
                                rsx! {
                                    button {
                                        key: "report-reason-{reason_opt.as_str()}",
                                        r#type: "button",
                                        aria_pressed: active,
                                        disabled: busy,
                                        class: "{btn_class}",
                                        onclick: move |_| selected_reason.set(reason_opt),
                                        "{reason_opt.label()}"
                                    }
                                }
                            }
                        }
                    }
                }
                textarea {
                    rows: "3",
                    disabled: busy,
                    placeholder: "Additional details (optional)…",
                    value: "{report_reason}",
                    class: "w-full rounded-xl border border-border bg-background px-3 py-2 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40 disabled:opacity-50",
                    oninput: move |e| report_reason.set(e.value()),
                }
                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive break-words",
                        "{err}"
                    }
                }
                div { class: "flex justify-end gap-2",
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "px-3 py-1.5 rounded-xl border border-border text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            if !*submitting.peek() {
                                on_close.call(());
                            }
                        },
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: busy,
                        class: "px-3.5 py-1.5 rounded-xl bg-destructive text-destructive-foreground text-xs font-semibold disabled:opacity-50 cursor-pointer inline-flex items-center gap-1.5",
                        onclick: move |_| {
                            if *submitting.peek() {
                                return;
                            }
                            let details = report_reason.peek().trim().to_string();
                            let reason_cat = *selected_reason.peek();
                            let gid = group_id.clone();
                            let eid = target_msg.event_id.clone();
                            let sender = target_msg.sender_pubkey_hex.clone();
                            let toast = toast;
                            submitting.set(true);
                            error_msg.set(None);
                            spawn(async move {
                                let res = if let Some(port) = marmot_ui_port() {
                                    let tags = build_report_tags(&eid, &sender, reason_cat);
                                    port.send_group_rumor(gid, KIND_INNER_REPORT, details, tags)
                                        .await
                                        .map(|_| ())
                                } else {
                                    Err("Marmot port unavailable".to_string())
                                };
                                match res {
                                    Ok(()) => {
                                        toast.success(
                                            "Report submitted to group admins".to_string(),
                                            ToastOptions::new(),
                                        );
                                        on_close.call(());
                                    }
                                    Err(e) => {
                                        submitting.set(false);
                                        error_msg.set(Some(e.clone()));
                                        toast.error(
                                            format!("Report failed: {e}"),
                                            ToastOptions::new(),
                                        );
                                    }
                                }
                            });
                        },
                        if busy {
                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            "Submitting…"
                        } else {
                            "Submit Report"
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
    withhold_remote: bool,
    link_previews_enabled: bool,
    effective_text: Option<String>,
    deletion: Option<crate::components::message_index::DeletionRecord>,
    edited: bool,
    reactions: Vec<ReactionEntry>,
    grouped_reactions: Vec<GroupedReaction>,
    thread_count: usize,
    thread_root_id: String,
    reply_preview: Option<(Option<String>, String)>,
    quote_preview: Option<(Option<String>, String)>,
    poll_votes: std::collections::HashMap<String, Vec<String>>,
    my_poll_revision: i64,
) -> Element {
    let actions = use_context::<MarmotChatActions>();
    let profile = profiles::get_cached_profile_tracked(&message.sender_pubkey_hex);
    let sender_name = profile
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| truncate_pubkey(&message.sender_pubkey_hex));
    let sender_pic = if withhold_remote {
        None
    } else {
        profile.as_ref().and_then(|p| p.picture.clone())
    };
    let attachments = if deletion.is_none() {
        extract_imeta_attachments(&message.tags)
    } else {
        Vec::new()
    };

    let row_align = if is_mine { "justify-end" } else { "justify-start" };
    let bubble_class = if deletion.is_some() {
        "rounded-2xl border border-border/60 bg-muted/40 px-3.5 py-2 text-xs italic text-muted-foreground max-w-[85%] sm:max-w-[72%]"
    } else if is_mine {
        "rounded-2xl rounded-br-md bg-primary text-primary-foreground px-3.5 py-2 text-sm max-w-[85%] sm:max-w-[72%] space-y-1.5"
    } else {
        "rounded-2xl rounded-bl-md bg-card border border-border/80 text-foreground px-3.5 py-2 text-sm max-w-[85%] sm:max-w-[72%] space-y-1.5"
    };

    let known_kind = is_known_inner_kind(message.kind);
    let is_calendar_event = matches!(
        message.kind,
        KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT
    );
    let is_deleted = deletion.is_some();
    let msg_time = format_message_time(message.created_at);
    let edit_prefill = effective_text
        .clone()
        .unwrap_or_else(|| message.content.clone());

    let msg_for_reply = message.clone();
    let msg_for_edit = message.clone();
    let msg_for_del = message.clone();
    let msg_for_rep = message.clone();
    let msg_for_fwd = message.clone();
    let msg_for_insp_unknown = message.clone();
    let msg_for_insp_bar = message.clone();
    let msg_for_hist = message.clone();
    let rxns_for_modal = reactions.clone();
    let tid_for_picker = message.event_id.clone();
    let thread_root_footer = thread_root_id.clone();
    let thread_root_bar = thread_root_id;

    rsx! {
        div { class: "group flex items-end gap-2 py-1 {row_align}",
            if !is_mine {
                UserAvatar {
                    picture: sender_pic,
                    name: sender_name.clone(),
                    class: "w-7 h-7 rounded-full shrink-0 mb-1".to_string(),
                    author_pubkey: (!withhold_remote).then(|| message.sender_pubkey_hex.clone()),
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
                            current_revision: my_poll_revision,
                            is_disbanded,
                        }
                    } else if is_calendar_event {
                        {
                            let cal_title = first_tag_value(&message.tags, "title")
                                .or_else(|| first_tag_value(&message.tags, "name"))
                                .unwrap_or_else(|| "Calendar Event".to_string());
                            let cal_start = first_tag_value(&message.tags, "start").map(|raw| {
                                if message.kind == KIND_TIME_CALENDAR_EVENT {
                                    raw.parse::<u64>()
                                        .map(format_message_datetime)
                                        .unwrap_or(raw)
                                } else {
                                    raw
                                }
                            });
                            let cal_location = first_tag_value(&message.tags, "location");
                            rsx! {
                                div { class: "space-y-1.5 min-w-[200px]",
                                    div { class: "flex items-center gap-1.5 font-semibold text-xs",
                                        CalendarIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { class: "truncate", "{cal_title}" }
                                    }
                                    if let Some(ref start_str) = cal_start {
                                        p { class: "text-xs opacity-85", "Starts: {start_str}" }
                                    }
                                    if let Some(ref loc) = cal_location {
                                        p { class: "text-xs opacity-85 truncate", "Location: {loc}" }
                                    }
                                    if let Some(ref body) = effective_text
                                        && !body.trim().is_empty()
                                    {
                                        MarmotMarkdownView {
                                            body: body.clone(),
                                            is_own: is_mine,
                                            sender_pubkey_hex: message.sender_pubkey_hex.clone(),
                                            withhold_remote,
                                            link_previews_enabled,
                                        }
                                    }
                                    div { class: "flex items-center justify-end gap-2 text-[10px] opacity-75 pt-0.5",
                                        if !msg_time.is_empty() {
                                            span { "{msg_time}" }
                                        }
                                    }
                                }
                            }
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
                                onclick: move |_| {
                                    actions
                                        .on_inspect
                                        .call((msg_for_insp_unknown.clone(), is_deleted))
                                },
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
                                        withhold_remote,
                                    }
                                }
                            }
                        }

                        // Pure-RSX `marmot-markdown` body renderer
                        if let Some(ref body) = effective_text
                            && !body.trim().is_empty()
                        {
                            MarmotMarkdownView {
                                body: body.clone(),
                                is_own: is_mine,
                                sender_pubkey_hex: message.sender_pubkey_hex.clone(),
                                withhold_remote,
                                link_previews_enabled,
                            }
                        }

                        // Footer badges (timestamp, edited, expiry, thread count)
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
                                    onclick: move |_| actions.on_edit_history.call(msg_for_hist.clone()),
                                    "edited"
                                }
                            }
                            if thread_count > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 underline cursor-pointer",
                                    onclick: move |_| actions.on_open_thread.call(thread_root_footer.clone()),
                                    CommentIcon { class: "w-2.5 h-2.5".to_string() }
                                    "{thread_count} "
                                    if thread_count == 1 { "reply" } else { "replies" }
                                }
                            }
                            if !msg_time.is_empty() {
                                span { "{msg_time}" }
                            }
                        }
                    }
                }

                // Interactive reaction pills row (1-click toggle own reaction + details viewer)
                if !grouped_reactions.is_empty() {
                    div { class: "flex flex-wrap items-center gap-1 px-1",
                        for rxn in grouped_reactions {
                            {
                                let emoji_str = rxn.emoji;
                                let count = rxn.count;
                                let custom_imeta = rxn.custom_imeta;
                                let rxn_withhold_remote = rxn.withhold_custom_imeta;
                                let own_rxn_eid = rxn.own_reaction_event_id;
                                let tid = message.event_id.clone();
                                let em_click = emoji_str.clone();
                                let is_mine_rxn = own_rxn_eid.is_some();
                                let rxns_fallback = rxns_for_modal.clone();
                                let pill_cls = if is_mine_rxn {
                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-primary/60 bg-primary/15 hover:bg-primary/20 text-xs text-foreground transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-border bg-card hover:bg-accent text-xs text-foreground transition cursor-pointer"
                                };
                                let att_key_suffix = custom_imeta
                                    .as_ref()
                                    .map(|a| a.ciphertext_sha256.as_str())
                                    .unwrap_or("");
                                rsx! {
                                    button {
                                        key: "rxn-{emoji_str}-{att_key_suffix}",
                                        r#type: "button",
                                        title: if is_mine_rxn { "Click to remove your reaction" } else { "Click to react" },
                                        class: "{pill_cls}",
                                        onclick: move |_| {
                                            if is_disbanded {
                                                actions.on_reaction_details.call(rxns_fallback.clone());
                                            } else {
                                                actions.on_react.call((
                                                    tid.clone(),
                                                    em_click.clone(),
                                                    own_rxn_eid.clone(),
                                                ));
                                            }
                                        },
                                        if let Some(att) = custom_imeta {
                                            MarmotMediaAttachmentView {
                                                group_id: group_id.clone(),
                                                attachment: att,
                                                compact_emoji: true,
                                                withhold_remote: rxn_withhold_remote,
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
                        button {
                            r#type: "button",
                            title: "Who reacted",
                            class: "p-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| actions.on_reaction_details.call(rxns_for_modal.clone()),
                            MoreHorizontalIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }

                // Touch-accessible + desktop-hover action toolbar
                div { class: "flex items-center gap-1 px-1 opacity-75 sm:opacity-0 sm:group-hover:opacity-100 focus-within:opacity-100 transition-opacity",
                    if !is_disbanded && effective_text.is_some() {
                        for &emoji in QUICK_REACTIONS {
                            {
                                let tid = message.event_id.clone();
                                let em = emoji.to_string();
                                let own_rxn = reactions
                                    .iter()
                                    .find(|r| {
                                        let key = if r.emoji == "+" { "👍" } else { r.emoji.as_str() };
                                        key == emoji
                                            && !our_pubkey_hex.is_empty()
                                            && r.sender_pubkey_hex.eq_ignore_ascii_case(&our_pubkey_hex)
                                    })
                                    .map(|r| r.event_id.clone());
                                rsx! {
                                    button {
                                        key: "qrx-{emoji}",
                                        r#type: "button",
                                        class: "px-1 py-0.5 rounded hover:bg-accent text-xs cursor-pointer",
                                        onclick: move |_| {
                                            actions.on_react.call((
                                                tid.clone(),
                                                em.clone(),
                                                own_rxn.clone(),
                                            ));
                                        },
                                        "{emoji}"
                                    }
                                }
                            }
                        }
                        EmojiPicker {
                            icon_only: true,
                            on_emoji_selected: move |sel| {
                                match sel {
                                    nostrblue_core::utils::custom_emoji::EmojiSelection::Native { emoji } => {
                                        actions.on_react.call((tid_for_picker.clone(), emoji, None));
                                    }
                                    nostrblue_core::utils::custom_emoji::EmojiSelection::Custom { shortcode, url, .. } => {
                                        actions.on_custom_react.call((
                                            tid_for_picker.clone(),
                                            shortcode,
                                            url,
                                        ));
                                    }
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            title: "Reply",
                            class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| actions.on_reply.call(msg_for_reply.clone()),
                            CommentIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        button {
                            r#type: "button",
                            title: "Open NIP-22 Thread",
                            class: "px-1.5 py-0.5 rounded hover:bg-accent text-[10px] font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| actions.on_open_thread.call(thread_root_bar.clone()),
                            "Thread"
                        }
                        if message.kind != KIND_INNER_POLL {
                            button {
                                r#type: "button",
                                title: "Forward to another Marmot chat",
                                class: "px-1.5 py-0.5 rounded hover:bg-accent text-[10px] font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| actions.on_forward.call(msg_for_fwd.clone()),
                                "Forward"
                            }
                        }
                        if is_mine && message.kind != KIND_INNER_POLL {
                            button {
                                r#type: "button",
                                title: "Edit message",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| {
                                    actions
                                        .on_edit
                                        .call((msg_for_edit.clone(), edit_prefill.clone()))
                                },
                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if is_mine || is_admin {
                            button {
                                r#type: "button",
                                title: "Delete message",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-destructive cursor-pointer",
                                onclick: move |_| actions.on_delete.call(msg_for_del.clone()),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                        if !is_mine {
                            button {
                                r#type: "button",
                                title: "Report to group admins",
                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-amber-500 cursor-pointer",
                                onclick: move |_| actions.on_report.call(msg_for_rep.clone()),
                                FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        title: "View event data",
                        class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| {
                            actions
                                .on_inspect
                                .call((msg_for_insp_bar.clone(), is_deleted))
                        },
                        CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}

static MARMOT_VOICE_REC_COUNTER: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(1);

const MARMOT_VOICE_MAX_SECS: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarmotVoicePreset {
    Original,
    Deep,
    High,
    Neutral,
}

impl MarmotVoicePreset {
    const ALL: &'static [MarmotVoicePreset] = &[
        MarmotVoicePreset::Original,
        MarmotVoicePreset::Deep,
        MarmotVoicePreset::High,
        MarmotVoicePreset::Neutral,
    ];

    fn as_js(self) -> &'static str {
        match self {
            MarmotVoicePreset::Original => "original",
            MarmotVoicePreset::Deep => "deep",
            MarmotVoicePreset::High => "high",
            MarmotVoicePreset::Neutral => "neutral",
        }
    }

    fn label(self) -> &'static str {
        match self {
            MarmotVoicePreset::Original => "Original",
            MarmotVoicePreset::Deep => "Deep",
            MarmotVoicePreset::High => "High",
            MarmotVoicePreset::Neutral => "Neutral",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum MarmotVoiceState {
    Idle,
    Recording,
    Processing,
    Ready {
        duration: f64,
        size_bytes: usize,
        mime_type: String,
    },
    Error(String),
}

#[derive(Debug, serde::Deserialize)]
struct MarmotJsStartStop {
    success: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct MarmotJsRecorderStatus {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    success: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    duration: f64,
    #[serde(default, rename = "mimeType")]
    mime_type: String,
    #[serde(default, rename = "sizeBytes")]
    size_bytes: usize,
    #[serde(default, rename = "previewUrl")]
    preview_url: String,
}

#[derive(Debug, serde::Deserialize)]
struct MarmotJsBase64Export {
    success: bool,
    #[serde(default)]
    base64: String,
    #[serde(default, rename = "mimeType")]
    mime_type: String,
    #[serde(default)]
    error: Option<String>,
}

#[cfg(not(feature = "web"))]
const MARMOT_VOICE_RECORDER_INJECT_SCRIPT: &str = concat!(
    "try {\n",
    "  if (window.voiceRecorderManager) {\n",
    "    return { ok: true };\n",
    "  }\n",
    "  if (!window.__nbVoiceRecorderInit) {\n",
    "    const p = (async () => {\n",
    include_str!("../../../../public/voice-recorder.js"),
    "\n      if (typeof VoiceRecorderManager !== 'undefined') {\n",
    "        window.VoiceRecorderManager = VoiceRecorderManager;\n",
    "      }\n",
    "      if (!window.voiceRecorderManager && typeof VoiceRecorderManager !== 'undefined') {\n",
    "        window.voiceRecorderManager = new VoiceRecorderManager();\n",
    "      }\n",
    "      return true;\n",
    "    })();\n",
    "    window.__nbVoiceRecorderInit = p;\n",
    "    try {\n",
    "      await p;\n",
    "    } finally {\n",
    "      if (window.__nbVoiceRecorderInit === p) {\n",
    "        window.__nbVoiceRecorderInit = null;\n",
    "      }\n",
    "    }\n",
    "  } else {\n",
    "    await window.__nbVoiceRecorderInit;\n",
    "  }\n",
    "  if (typeof window.voiceRecorderManager === 'undefined') {\n",
    "    return { ok: false, error: 'voice-recorder.js loaded but window.voiceRecorderManager is unavailable' };\n",
    "  }\n",
    "  return { ok: true };\n",
    "} catch (e) {\n",
    "  return { ok: false, error: String((e && e.message) || e) };\n",
    "}\n",
);

async fn ensure_marmot_voice_recorder_js() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        nostrblue_platform::dom::ensure_script_loaded("/voice-recorder.js").await
    }
    #[cfg(not(feature = "web"))]
    {
        let ready = document::eval(MARMOT_VOICE_RECORDER_INJECT_SCRIPT)
            .await
            .map_err(|e| format!("Failed to load voice recorder runtime: {e:?}"))?;
        if ready.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            Ok(())
        } else {
            let msg = ready
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Voice recorder runtime failed to initialize");
            Err(msg.to_string())
        }
    }
}

fn marmot_voice_js_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

async fn marmot_voice_js_cleanup(recorder_id: &str) {
    let id_lit = marmot_voice_js_str(recorder_id);
    let script = format!(
        "if (window.voiceRecorderManager) {{ window.voiceRecorderManager.cleanup({id_lit}); }}"
    );
    let _ = document::eval(&script).await;
}

fn format_marmot_voice_duration(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

fn format_marmot_voice_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Compact inline voice-note recorder for Marmot encrypted chats.
///
/// Reuses `public/voice-recorder.js` (including client-side WSOLA voice
/// anonymization with compact Opus/WebM re-encoding) and hands the resulting
/// audio bytes directly to the MIP-04 encrypted Blossom upload pipeline.
#[component]
fn MarmotInlineVoiceRecorder(
    disabled: bool,
    on_close: EventHandler<()>,
    on_complete: EventHandler<(Vec<u8>, String)>,
) -> Element {
    let recorder_id = use_hook(|| {
        let seq = MARMOT_VOICE_REC_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("marmot-voice-rec-{seq}")
    });

    let mut state = use_signal(|| MarmotVoiceState::Idle);
    let mut elapsed_secs = use_signal(|| 0.0f64);
    let mut preview_url = use_signal(String::new);
    let mut active_preset = use_signal(|| MarmotVoicePreset::Original);
    let mut applying_preset = use_signal(|| false);
    let mut exporting = use_signal(|| false);
    let session_guard = use_stale_guard();

    use_effect(move || {
        spawn(async move {
            if let Err(e) = ensure_marmot_voice_recorder_js().await {
                log::warn!("Marmot voice recorder preload skipped: {e}");
            }
        });
    });

    let drop_id = recorder_id.clone();
    use_drop(move || {
        let id = drop_id.clone();
        spawn_forever_catch_unwind("marmot_voice_recorder_unmount", async move {
            marmot_voice_js_cleanup(&id).await;
        });
    });

    let rec_id_stop = recorder_id.clone();
    let stop_recording = use_callback(move |_: ()| {
        if !matches!(*state.peek(), MarmotVoiceState::Recording) {
            return;
        }
        let stamp = session_guard.current();
        let rec_id = rec_id_stop.clone();
        state.set(MarmotVoiceState::Processing);
        spawn(async move {
            let id_lit = marmot_voice_js_str(&rec_id);
            let stop_js = format!(
                "return window.voiceRecorderManager ? window.voiceRecorderManager.stopRecording({id_lit}) : {{success:false,error:'Not ready'}};"
            );
            let _ = document::eval(&stop_js).await;

            for _ in 0..80 {
                nostrblue_platform::timer::sleep_ms(60).await;
                if session_guard.is_stale(stamp) {
                    return;
                }
                let poll_js = format!(
                    "return window.voiceRecorderManager ? window.voiceRecorderManager.getStatus({id_lit}) : {{ready:false}};"
                );
                if let Ok(val) = document::eval(&poll_js).await
                    && let Ok(status) = serde_json::from_value::<MarmotJsRecorderStatus>(val)
                    && status.ready
                {
                    if status.success {
                        preview_url.set(status.preview_url);
                        active_preset.set(MarmotVoicePreset::Original);
                        state.set(MarmotVoiceState::Ready {
                            duration: status.duration,
                            size_bytes: status.size_bytes,
                            mime_type: status.mime_type,
                        });
                    } else {
                        state.set(MarmotVoiceState::Error(
                            status
                                .error
                                .unwrap_or_else(|| "Recording failed".to_string()),
                        ));
                    }
                    return;
                }
            }
            if !session_guard.is_stale(stamp) {
                state.set(MarmotVoiceState::Error(
                    "Timed out finalizing audio recording".to_string(),
                ));
            }
        });
    });

    let rec_id_start = recorder_id.clone();
    let start_recording = use_callback(move |_: ()| {
        if let Some(port) = nostrblue_core::lifecycle::playback_port() {
            port.pause();
        }
        let stamp = session_guard.bump();
        let rec_id = rec_id_start.clone();
        elapsed_secs.set(0.0);
        applying_preset.set(false);
        active_preset.set(MarmotVoicePreset::Original);
        preview_url.set(String::new());

        spawn(async move {
            if let Err(e) = ensure_marmot_voice_recorder_js().await {
                if !session_guard.is_stale(stamp) {
                    state.set(MarmotVoiceState::Error(e));
                }
                return;
            }
            let _audio_intent = nostrblue_platform::webrtc::AudioCaptureIntentGuard::acquire();
            let id_lit = marmot_voice_js_str(&rec_id);
            let start_js = format!(
                "return await window.voiceRecorderManager.startRecording({id_lit});"
            );
            let res = document::eval(&start_js).await;
            drop(_audio_intent);
            if session_guard.is_stale(stamp) {
                marmot_voice_js_cleanup(&rec_id).await;
                return;
            }
            match res
                .ok()
                .and_then(|v| serde_json::from_value::<MarmotJsStartStop>(v).ok())
            {
                Some(ok) if ok.success => {
                    state.set(MarmotVoiceState::Recording);
                    let started_ms = nostrblue_platform::timestamp::now_millis();
                    loop {
                        nostrblue_platform::timer::sleep_ms(100).await;
                        if session_guard.is_stale(stamp)
                            || !matches!(*state.peek(), MarmotVoiceState::Recording)
                        {
                            break;
                        }
                        let elapsed =
                            nostrblue_platform::timestamp::now_millis().saturating_sub(started_ms)
                                as f64
                                / 1000.0;
                        elapsed_secs.set(elapsed);
                        if elapsed >= MARMOT_VOICE_MAX_SECS {
                            stop_recording.call(());
                            break;
                        }
                    }
                }
                Some(err) => {
                    state.set(MarmotVoiceState::Error(
                        err.error
                            .unwrap_or_else(|| "Microphone permission denied".to_string()),
                    ));
                }
                None => {
                    state.set(MarmotVoiceState::Error(
                        "Could not start microphone recording".to_string(),
                    ));
                }
            }
        });
    });

    let rec_id_preset = recorder_id.clone();
    let apply_preset = use_callback(move |preset: MarmotVoicePreset| {
        if *applying_preset.peek() || *active_preset.peek() == preset {
            return;
        }
        let stamp = session_guard.current();
        let rec_id = rec_id_preset.clone();
        applying_preset.set(true);
        spawn(async move {
            let id_lit = marmot_voice_js_str(&rec_id);
            let preset_lit = marmot_voice_js_str(preset.as_js());
            let js = format!(
                "return await window.voiceRecorderManager.applyPreset({id_lit}, {preset_lit});"
            );
            let res = document::eval(&js).await;
            if session_guard.is_stale(stamp) {
                return;
            }
            if let Ok(val) = res
                && let Ok(status) = serde_json::from_value::<MarmotJsRecorderStatus>(val)
                && status.success
            {
                active_preset.set(preset);
                preview_url.set(status.preview_url);
                state.set(MarmotVoiceState::Ready {
                    duration: status.duration,
                    size_bytes: status.size_bytes,
                    mime_type: status.mime_type,
                });
            }
            applying_preset.set(false);
        });
    });

    let rec_id_discard = recorder_id.clone();
    let discard_recording = use_callback(move |_: ()| {
        let _ = session_guard.bump();
        let rec_id = rec_id_discard.clone();
        applying_preset.set(false);
        preview_url.set(String::new());
        elapsed_secs.set(0.0);
        active_preset.set(MarmotVoicePreset::Original);
        state.set(MarmotVoiceState::Idle);
        spawn(async move {
            marmot_voice_js_cleanup(&rec_id).await;
        });
    });

    let rec_id_send = recorder_id.clone();
    let send_voice = move |_| {
        if disabled || *exporting.peek() || !matches!(*state.peek(), MarmotVoiceState::Ready { .. }) {
            return;
        }
        let stamp = session_guard.current();
        let rec_id = rec_id_send.clone();
        exporting.set(true);
        spawn(async move {
            let id_lit = marmot_voice_js_str(&rec_id);
            let js = format!(
                "return window.voiceRecorderManager ? window.voiceRecorderManager.getResultBase64({id_lit}) : {{success:false,error:'Not ready'}};"
            );
            let res = document::eval(&js).await;
            if session_guard.is_stale(stamp) {
                return;
            }
            match res
                .ok()
                .and_then(|v| serde_json::from_value::<MarmotJsBase64Export>(v).ok())
            {
                Some(export) if export.success => {
                    match base64::engine::general_purpose::STANDARD.decode(&export.base64) {
                        Ok(bytes) => {
                            let mime = if export.mime_type.is_empty() {
                                "audio/webm".to_string()
                            } else {
                                export.mime_type
                            };
                            exporting.set(false);
                            on_complete.call((bytes, mime));
                            return;
                        }
                        Err(e) => {
                            state.set(MarmotVoiceState::Error(format!(
                                "Failed to decode recorded audio: {e}"
                            )));
                        }
                    }
                }
                Some(err) => {
                    state.set(MarmotVoiceState::Error(
                        err.error
                            .unwrap_or_else(|| "Failed to read recorded audio".to_string()),
                    ));
                }
                None => {
                    state.set(MarmotVoiceState::Error(
                        "Voice recorder could not export recorded audio".to_string(),
                    ));
                }
            }
            exporting.set(false);
        });
    };

    let current_state = state.read().clone();
    let current_preset = *active_preset.read();
    let is_applying = *applying_preset.read();
    let is_exporting = *exporting.read();
    let current_preview = preview_url.read().clone();

    rsx! {
        div { class: "rounded-xl border border-border bg-card/95 p-3 space-y-2.5",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-1.5 text-xs font-medium text-foreground",
                    LockIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                    span { "Encrypted Voice Note (MLS + Blossom)" }
                }
                button {
                    r#type: "button",
                    title: "Close voice recorder",
                    aria_label: "Close voice recorder",
                    class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| {
                        discard_recording.call(());
                        on_close.call(());
                    },
                    XIcon { class: "w-3.5 h-3.5".to_string() }
                }
            }

            match current_state {
                MarmotVoiceState::Idle => rsx! {
                    div { class: "flex items-center justify-between gap-3",
                        span { class: "text-xs text-muted-foreground",
                            "Up to 60s · Metadata stripped & encrypted before upload"
                        }
                        button {
                            r#type: "button",
                            disabled,
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-medium hover:opacity-90 disabled:opacity-50 transition cursor-pointer shrink-0",
                            onclick: move |_| start_recording.call(()),
                            MicrophoneIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Record" }
                        }
                    }
                },
                MarmotVoiceState::Recording => rsx! {
                    div { class: "flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2 text-xs font-medium text-destructive",
                            span { class: "w-2 h-2 rounded-full bg-destructive animate-pulse" }
                            span {
                                "Recording {format_marmot_voice_duration(*elapsed_secs.read())} / 1:00"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 transition cursor-pointer",
                            onclick: move |_| stop_recording.call(()),
                            "Stop"
                        }
                    }
                },
                MarmotVoiceState::Processing => rsx! {
                    div { class: "flex items-center gap-2 text-xs text-muted-foreground py-1",
                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        span { "Finalizing audio…" }
                    }
                },
                MarmotVoiceState::Ready { duration, size_bytes, mime_type } => rsx! {
                    div { class: "space-y-2",
                        if !current_preview.is_empty() {
                            audio {
                                controls: true,
                                src: "{current_preview}",
                                class: "w-full h-9",
                            }
                        }
                        div { class: "flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground",
                            span {
                                "{format_marmot_voice_duration(duration)} · {format_marmot_voice_bytes(size_bytes)} · {mime_type}"
                            }
                            div { class: "flex items-center gap-1 flex-wrap",
                                span { class: "text-[10px] font-medium text-muted-foreground mr-0.5",
                                    "Voice mask:"
                                }
                                for preset in MarmotVoicePreset::ALL.iter().copied() {
                                    button {
                                        key: "mv-preset-{preset.as_js()}",
                                        r#type: "button",
                                        disabled: is_applying || is_exporting,
                                        class: if current_preset == preset {
                                            "px-2 py-0.5 rounded-md bg-primary text-primary-foreground text-[11px] font-medium cursor-pointer disabled:opacity-50"
                                        } else {
                                            "px-2 py-0.5 rounded-md border border-border bg-background hover:bg-accent text-foreground text-[11px] cursor-pointer disabled:opacity-50"
                                        },
                                        onclick: move |_| apply_preset.call(preset),
                                        "{preset.label()}"
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-end gap-2 pt-0.5",
                            button {
                                r#type: "button",
                                disabled: is_applying || is_exporting,
                                class: "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| discard_recording.call(()),
                                "Re-record"
                            }
                            button {
                                r#type: "button",
                                disabled: disabled || is_applying || is_exporting,
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                                onclick: send_voice,
                                if is_exporting || is_applying {
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                    span { if is_applying { "Masking…" } else { "Sending…" } }
                                } else {
                                    SendIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Send Encrypted Voice Note" }
                                }
                            }
                        }
                    }
                },
                MarmotVoiceState::Error(msg) => rsx! {
                    div { class: "flex items-center justify-between gap-2 text-xs text-destructive",
                        span { class: "truncate", "{msg}" }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-xs cursor-pointer shrink-0",
                            onclick: move |_| discard_recording.call(()),
                            "Try Again"
                        }
                    }
                },
            }
        }
    }
}
