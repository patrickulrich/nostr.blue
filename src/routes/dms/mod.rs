//! Direct Messages & Encrypted Group Chat Hub (`/dms`, `Section::DMs`, wide layout).
//!
//! - Unified `52px` frosted header (`has_custom_mobile_header`, `MobileMenuAvatarTrigger`,
//!   live unread pill, 1-tap `Mark all read`, `RefreshIcon`, compact `PenSquareIcon` compose
//!   alongside global `+`, and `PublishQueueIndicator`)
//! - Sidebar search, `Known · Requests · MLS · Archived` tabs, pinned rooms, muted rooms,
//!   unsent draft previews (`DM_DRAFTS`), batch `profiles::prefetch_profiles`, and per-row menus
//! - Shared `ChatTimeline` + `ChatDateDivider`, consecutive-sender bubble grouping, verified
//!   subject-change notices, honest per-relay history boundary card + `DmHistoryStatusModal`
//! - Message Request triage bar (`Accept to Known` · `Mute & Archive` · `Block & Report`)
//! - Multiline `<textarea>` (`Enter` send / `Shift+Enter` newline), encrypted drag-and-drop
//!   attachments (`Event<DragData>` + `use_file_picker`), `EmojiPicker`, NIP-36 CW toggle,
//!   and `PopoverBackdrop` NIP-40 disappearing-message timer
//! - `use_profile_typeahead` `NewDMComposer` with removable recipient chips and live kind-10050 readiness

mod conversation_view;
mod message_bubble;
mod modals;
mod sidebar;

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CheckIcon, LockIcon, MailIcon, MessageCircleIcon,
    PenSquareIcon, RefreshIcon, SearchIcon, ShieldIcon, SpinnerIcon, XIcon,
};
use crate::components::{ClientInitializing, LoginModal, PublishQueueIndicator, ReportModal};
use crate::hooks::{FileSpec, PickedFile};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::dms::LastDmSyncStoreStoreExt;
use crate::stores::{auth_store, dms, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};

use conversation_view::ConversationView;
use modals::{DmHistoryStatusModal, NewDMComposer};
use sidebar::ConversationListItem;

pub(super) const DM_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DmTab {
    Known,
    Requests,
    Mls,
    Archived,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ReportTarget {
    pub event_id: String,
    pub author_pubkey: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ZapTarget {
    pub pubkey: String,
    pub name: String,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
}

/// Run the decrypt previews pass if not already running.
pub(super) async fn run_decrypt_if_idle(
    mut decrypting: Signal<bool>,
    previews: Signal<HashMap<String, String>>,
) {
    if !*decrypting.peek() {
        decrypting.set(true);
        let session_pubkey = auth_store::AUTH_STATE.peek().pubkey.clone();
        decrypt_previews_sequentially(previews, session_pubkey).await;
        decrypting.set(false);
    }
}

/// Decrypt the last message preview for each conversation sequentially,
/// so extension signers show at most one popup at a time.
///
/// External signers (NIP-07 / NIP-46 / NIP-55) skip unsolicited NIP-04 preview
/// decryption for Requests and Archived conversations to prevent popup spam.
async fn decrypt_previews_sequentially(
    mut previews: Signal<HashMap<String, String>>,
    session_pubkey: Option<String>,
) {
    let my_pk_hex = session_pubkey.as_deref().unwrap_or_default();
    let is_local_signer = crate::stores::signer::is_active_signer_local();
    let conversations = dms::get_conversations_sorted();
    for conversation in &conversations {
        if auth_store::AUTH_STATE.peek().pubkey != session_pubkey {
            log::info!("Auth session changed, aborting DM preview decryption");
            return;
        }
        let pubkey = conversation.pubkey.clone();
        if let Some(last_msg) = conversation.messages.last() {
            if !is_local_signer
                && matches!(last_msg, dms::ConversationMessage::Nip04 { .. })
                && (dms::is_room_archived_peek(&pubkey)
                    || !is_known_conversation_peek(conversation, my_pk_hex))
            {
                previews
                    .write()
                    .entry(pubkey)
                    .or_insert_with(|| "Encrypted NIP-04 message (open to decrypt)".to_string());
                continue;
            }
            match dms::decrypt_dm(last_msg).await {
                Ok(content) => {
                    let preview = if content.chars().count() > 60 {
                        let truncated: String = content.chars().take(60).collect();
                        format!("{truncated}…")
                    } else {
                        content
                    };
                    previews.write().insert(pubkey, preview);
                }
                Err(_) => {
                    previews
                        .write()
                        .insert(pubkey, "[Unable to decrypt]".to_string());
                }
            }
        } else {
            previews
                .write()
                .insert(pubkey, "No recent messages loaded".to_string());
        }
    }
}

pub(super) fn is_known_conversation(c: &dms::Conversation, my_pk_hex: &str) -> bool {
    if dms::is_request_accepted(&c.pubkey) || dms::is_room_pinned(&c.pubkey) {
        return true;
    }
    is_known_conversation_by_senders(c, my_pk_hex)
}

fn is_known_conversation_peek(c: &dms::Conversation, my_pk_hex: &str) -> bool {
    let prefs = dms::DM_PREFS.peek();
    if prefs
        .accepted_requests
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&c.pubkey))
        || prefs
            .pinned_rooms
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&c.pubkey))
    {
        return true;
    }
    is_known_conversation_by_senders(c, my_pk_hex)
}

fn is_known_conversation_by_senders(c: &dms::Conversation, my_pk_hex: &str) -> bool {
    // Classify using actual message senders (not tagged `p` tags)
    // so an untrusted sender tagging a followed account in a
    // group DM cannot bypass the Requests tab.
    if !c.messages.is_empty() {
        return c.messages.iter().any(|m| {
            let sender_hex = m.sender().to_hex();
            (!my_pk_hex.is_empty() && sender_hex.eq_ignore_ascii_case(my_pk_hex))
                || crate::stores::social::wot_store::is_known_or_trusted(&sender_hex)
        });
    }
    let peers = if c.participants.is_empty() {
        vec![c.pubkey.clone()]
    } else {
        c.participants.clone()
    };
    peers.iter().any(|pk| {
        pk.eq_ignore_ascii_case(my_pk_hex)
            || crate::stores::social::wot_store::is_known_or_trusted(pk)
    })
}

pub(super) fn primary_peer_for(convo: &dms::Conversation) -> String {
    convo
        .participants
        .first()
        .cloned()
        .unwrap_or_else(|| convo.pubkey.clone())
}

pub(super) fn conversation_display_name(convo: &dms::Conversation) -> String {
    if convo.is_group() {
        if let Some(ref subj) = convo.subject
            && !subj.trim().is_empty()
        {
            return subj.clone();
        }
        let names: Vec<String> = convo
            .participants
            .iter()
            .take(3)
            .map(|pk| {
                profiles::get_cached_profile_tracked(pk)
                    .map(|p| p.get_display_name())
                    .unwrap_or_else(|| format_npub_short(pk))
            })
            .collect();
        if names.is_empty() {
            format!("Group ({} people)", convo.participants.len() + 1)
        } else if convo.participants.len() > names.len() {
            format!(
                "{} +{}",
                names.join(", "),
                convo.participants.len() - names.len()
            )
        } else {
            names.join(", ")
        }
    } else {
        let peer = primary_peer_for(convo);
        profiles::get_cached_profile_tracked(&peer)
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| format_npub_short(&peer))
    }
}

pub(super) fn subject_tag_value(msg: &dms::ConversationMessage) -> Option<String> {
    msg.tags()
        .iter()
        .find(|t| t.kind() == "subject")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Returns `true` only when `msg` carries a `subject` tag whose value genuinely
/// changed from `prev_subject` AND whose content matches the exact subject-change
/// notice for that exact tag value (preventing spoofed system notices).
pub(super) fn is_verified_subject_change_notice(
    msg: &dms::ConversationMessage,
    content: &str,
    prev_subject: Option<&str>,
) -> bool {
    let Some(subj) = subject_tag_value(msg) else {
        return false;
    };
    if prev_subject == Some(subj.as_str()) {
        return false;
    }
    content == format!("Updated group name to \"{subj}\"")
}

#[component]
pub fn DMs() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut loading = use_signal(|| false);
    let mut refreshing = use_signal(|| false);
    let mut loading_older = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let has_initial_dm_share =
        crate::stores::ui::incoming_share::peek_dm_seed_tracked().is_some();
    let mut selected_conversation = use_signal(move || {
        if has_initial_dm_share {
            None
        } else {
            dms::ACTIVE_DM_CONVERSATION.peek().clone()
        }
    });
    let mut selected_mls_group = use_signal(|| None::<String>);
    let mut new_dm_mode = use_signal(|| false);
    let mut staged_convo_files = use_signal(Vec::<PickedFile>::new);
    let mut new_dm_initial_text = use_signal(|| Option::<String>::None);
    let mut new_dm_initial_files = use_signal(Vec::<PickedFile>::new);
    let mut active_tab = use_signal(|| DmTab::Known);
    let mut search_query = use_signal(String::new);
    let mut previews = use_signal(HashMap::<String, String>::new);
    let mut decrypting = use_signal(|| false);
    let mut show_login_modal = use_signal(|| false);
    let mut show_history_modal = use_signal(|| false);
    let mut report_target = use_signal(|| None::<ReportTarget>);

    // Close login modal automatically once authentication succeeds.
    use_effect(move || {
        if auth_store::AUTH_STATE.read().is_authenticated && *show_login_modal.peek() {
            show_login_modal.set(false);
        }
    });

    // Consume one-shot `+ → Message` launcher intent.
    use_effect(move || {
        use crate::stores::back_navigation::{CreateModalIntent, PENDING_CREATE_MODAL};
        if *PENDING_CREATE_MODAL.read() == Some(CreateModalIntent::DirectMessage) {
            let _ = PENDING_CREATE_MODAL.write().take();
            if *nostr_client::HAS_SIGNER.peek() {
                selected_conversation.set(None);
                selected_mls_group.set(None);
                new_dm_mode.set(true);
            }
        }
    });

    // Keep global active conversation & active MLS group trackers in sync so
    // always-on background watchers mark active-thread arrivals read immediately.
    use_effect(move || {
        let is_mls = *active_tab.read() == DmTab::Mls;
        let active_dm = if is_mls {
            None
        } else {
            selected_conversation.read().clone()
        };
        let active_mls = if is_mls {
            selected_mls_group.read().clone()
        } else {
            None
        };
        *dms::ACTIVE_DM_CONVERSATION.write() = active_dm;
        *crate::stores::social::marmot_store::ACTIVE_MLS_GROUP.write() = active_mls;
    });
    use_drop(|| {
        *dms::ACTIVE_DM_CONVERSATION.write() = None;
        *crate::stores::social::marmot_store::ACTIVE_MLS_GROUP.write() = None;
    });

    // Initial load gate: hydrate local read state + WoT + DM conversations.
    use_effect(use_reactive(
        (
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &auth_store::AUTH_STATE.read().is_authenticated,
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
        ),
        move |(client_initialized, is_authenticated, user_relays_applied)| {
            if !client_initialized {
                return;
            }
            if !is_authenticated {
                previews.write().clear();
                decrypting.set(false);
                selected_conversation.set(None);
                selected_mls_group.set(None);
                new_dm_mode.set(false);
                return;
            }
            if !user_relays_applied {
                return;
            }
            if let Some(pk) = auth_store::get_pubkey()
                && dms::read_state_is_empty()
            {
                dms::load_read_state(&pk);
            }
            spawn(async move {
                crate::stores::social::wot_store::refresh_local_wot_from_db().await;
            });
            let already_synced = dms::LAST_DM_SYNC.resolve().data().peek().as_secs() > 0;
            if already_synced {
                spawn(async move {
                    run_decrypt_if_idle(decrypting, previews).await;
                });
                return;
            }
            loading.set(true);
            error.set(None);
            spawn(async move {
                match dms::ensure_dms_synced().await {
                    Ok(_) => {
                        log::info!("DMs loaded successfully");
                        run_decrypt_if_idle(decrypting, previews).await;
                    }
                    Err(e) => {
                        error.set(Some(e));
                    }
                }
                loading.set(false);
            });
        },
    ));

    // Refresh sidebar previews and batch-prefetch peer profiles whenever
    // conversations change (using lightweight `CONVERSATIONS_REVISION` signal).
    let convo_revision: u64 = *dms::CONVERSATIONS_REVISION.read();
    use_effect(use_reactive(&convo_revision, move |rev| {
        if rev == 0 || !auth_store::AUTH_STATE.peek().is_authenticated {
            return;
        }
        let all_convos = dms::get_conversations_sorted();
        let mut peer_pks: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for c in &all_convos {
            for pk in &c.participants {
                if seen.insert(pk.clone()) {
                    peer_pks.push(pk.clone());
                }
            }
        }
        spawn(async move {
            if !peer_pks.is_empty() {
                profiles::prefetch_profiles(peer_pks).await;
            }
            run_decrypt_if_idle(decrypting, previews).await;
        });
    }));

    let refresh_dms = use_callback(move |_: ()| {
        if *refreshing.read() || !auth_store::AUTH_STATE.peek().is_authenticated {
            return;
        }
        refreshing.set(true);
        spawn(async move {
            match dms::init_dms().await {
                Ok(_) => {
                    log::info!("DMs refreshed successfully");
                    run_decrypt_if_idle(decrypting, previews).await;
                }
                Err(e) => {
                    log::error!("Failed to refresh DMs: {}", e);
                }
            }
            refreshing.set(false);
        });
    });

    let trigger_load_older = use_callback(move |_: ()| {
        if *loading_older.peek() {
            return;
        }
        loading_older.set(true);
        spawn(async move {
            match dms::load_older_dms().await {
                Ok(added) if added > 0 => {
                    run_decrypt_if_idle(decrypting, previews).await;
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("Failed to load older DMs: {e}");
                }
            }
            loading_older.set(false);
        });
    });

    let total_unread = if auth.is_authenticated {
        dms::total_unread_count()
    } else {
        0
    };
    let pending_dm_share = crate::stores::ui::incoming_share::peek_dm_seed_tracked();

    rsx! {
        div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background",
            // Unified 52px frosted sticky header (`has_custom_mobile_header`)
            header { class: "shrink-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        MailIcon { class: "w-5 h-5 text-blue-500 shrink-0".to_string() }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                            "Messages"
                        }
                        if total_unread > 0 {
                            span { class: "px-2 py-0.5 rounded-full bg-blue-500 text-white text-[11px] font-bold shrink-0",
                                "{total_unread}"
                            }
                        }
                    }

                    if auth.is_authenticated {
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if total_unread > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full border border-border/80 bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    title: "Mark all messages and MLS groups as read",
                                    onclick: move |_| dms::mark_all_conversations_read(),
                                    CheckIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                                    span { class: "hidden sm:inline", "Mark all read" }
                                }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Refresh messages",
                                title: "Refresh messages",
                                class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                disabled: *refreshing.read(),
                                onclick: move |_| refresh_dms.call(()),
                                RefreshIcon {
                                    class: if *refreshing.read() {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                            button {
                                r#type: "button",
                                aria_label: "New direct message",
                                title: "New direct message",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                                onclick: move |_| {
                                    active_tab.set(DmTab::Known);
                                    if let Some((seed_text, seed_files)) =
                                        crate::stores::ui::incoming_share::take_dm_seed()
                                    {
                                        new_dm_initial_text.set(seed_text);
                                        new_dm_initial_files.set(seed_files);
                                    } else {
                                        new_dm_initial_text.set(None);
                                        new_dm_initial_files.set(Vec::new());
                                    }
                                    new_dm_mode.set(true);
                                    selected_conversation.set(None);
                                    selected_mls_group.set(None);
                                },
                                PenSquareIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "New" }
                            }
                            div { class: "lg:hidden shrink-0",
                                PublishQueueIndicator {}
                            }
                        }
                    } else {
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                    }
                }
            }

            if auth.is_authenticated
                && let Some((ref share_text, ref share_files)) = pending_dm_share
            {
                div { class: "shrink-0 px-3 sm:px-4 py-2.5 bg-primary/10 border-b border-primary/25 flex flex-wrap items-center justify-between gap-2 text-xs",
                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                        LockIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        div { class: "min-w-0",
                            p { class: "font-semibold text-foreground",
                                "Sharing to Direct Message — choose a conversation or tap New Recipient"
                            }
                            p { class: "text-[11px] text-muted-foreground truncate",
                                {
                                    let mut bits: Vec<String> = Vec::new();
                                    if !share_files.is_empty() {
                                        bits.push(format!("{} file(s)", share_files.len()));
                                    }
                                    if let Some(t) = share_text {
                                        let preview: String = t.chars().take(64).collect();
                                        bits.push(preview);
                                    }
                                    bits.join(" · ")
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-full bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                if let Some((seed_text, seed_files)) =
                                    crate::stores::ui::incoming_share::take_dm_seed()
                                {
                                    new_dm_initial_text.set(seed_text);
                                    new_dm_initial_files.set(seed_files);
                                }
                                active_tab.set(DmTab::Known);
                                selected_conversation.set(None);
                                selected_mls_group.set(None);
                                new_dm_mode.set(true);
                            },
                            "New Recipient"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-muted-foreground hover:text-foreground font-medium transition cursor-pointer",
                            onclick: move |_| {
                                crate::stores::ui::incoming_share::clear_pending_share_seed();
                            },
                            "Discard"
                        }
                    }
                }
            }

            if !auth.is_authenticated {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center max-w-sm space-y-4",
                        div { class: "w-16 h-16 mx-auto rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                            LockIcon { class: "w-8 h-8".to_string() }
                        }
                        h2 { class: "text-xl font-bold tracking-tight text-foreground",
                            "Sign in to view messages"
                        }
                        p { class: "text-sm text-muted-foreground",
                            "Connect your Nostr account to send and receive NIP-17 encrypted direct messages and Marmot MLS group chats."
                        }
                        button {
                            r#type: "button",
                            class: "px-5 py-2.5 rounded-full bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold transition cursor-pointer",
                            onclick: move |_| show_login_modal.set(true),
                            "Sign In"
                        }
                    }
                }
                if *show_login_modal.read() {
                    LoginModal {
                        on_close: move |_| show_login_modal.set(false),
                    }
                }
            } else if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-4 max-w-lg mx-auto w-full mt-8",
                    div { class: "p-4 rounded-2xl border border-destructive/30 bg-destructive/10 text-destructive text-sm flex items-start gap-3",
                        AlertTriangleIcon { class: "w-5 h-5 shrink-0 mt-0.5".to_string() }
                        div { class: "flex-1 space-y-2",
                            p { class: "font-semibold", "Couldn't load messages" }
                            p { class: "text-xs opacity-90", "{err}" }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-destructive text-white text-xs font-semibold cursor-pointer",
                                onclick: move |_| refresh_dms.call(()),
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Retry"
                            }
                        }
                    }
                }
            } else if *loading.read() && dms::get_conversations_sorted().is_empty() {
                // Geometry-matched DM shell skeleton
                div { class: "flex-1 flex overflow-hidden",
                    div { class: "w-full sm:w-80 border-r border-border/70 p-3 space-y-3",
                        div { class: "h-9 rounded-full bg-muted animate-pulse" }
                        div { class: "grid grid-cols-4 gap-1.5",
                            for idx in 0..4 {
                                div { key: "tab-sk-{idx}", class: "h-7 rounded-full bg-muted animate-pulse" }
                            }
                        }
                        for idx in 0..7 {
                            div { key: "dm-sk-{idx}", class: "flex items-center gap-3 p-2 animate-pulse",
                                div { class: "w-11 h-11 rounded-full bg-muted shrink-0" }
                                div { class: "flex-1 space-y-2",
                                    div { class: "h-3.5 w-2/3 rounded bg-muted" }
                                    div { class: "h-3 w-4/5 rounded bg-muted/70" }
                                }
                            }
                        }
                    }
                    div { class: "hidden sm:flex flex-1 items-center justify-center p-6",
                        div { class: "flex flex-col items-center gap-3 text-muted-foreground",
                            div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                                SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                            }
                            p { class: "text-sm font-medium", "Syncing encrypted messages…" }
                        }
                    }
                }
            } else {
                {
                    let current_tab = *active_tab.read();
                    let has_active_pane = *new_dm_mode.read()
                        || (current_tab != DmTab::Mls && selected_conversation.read().is_some())
                        || (current_tab == DmTab::Mls && selected_mls_group.read().is_some());
                    let sidebar_visibility = if has_active_pane {
                        "hidden sm:flex sm:w-80 lg:w-[340px] border-r border-border/70 flex-col overflow-hidden shrink-0 bg-background"
                    } else {
                        "w-full sm:w-80 lg:w-[340px] border-r border-border/70 flex flex-col overflow-hidden shrink-0 bg-background"
                    };
                    let detail_visibility = if has_active_pane {
                        "flex-1 flex flex-col overflow-hidden min-w-0"
                    } else {
                        "hidden sm:flex flex-1 flex-col overflow-hidden min-w-0"
                    };

                    let _wot_version = *crate::stores::social::wot_store::WOT_VERSION.read();
                    let _prefs_rev = dms::DM_PREFS.read().clone();
                    let all_conversations = dms::get_conversations_sorted();
                    let my_pk_hex = auth.pubkey.as_deref().unwrap_or_default();

                    let mut known_convos = Vec::new();
                    let mut request_convos = Vec::new();
                    let mut archived_convos = Vec::new();
                    for c in all_conversations {
                        if dms::is_room_archived(&c.pubkey) {
                            archived_convos.push(c);
                        } else if is_known_conversation(&c, my_pk_hex) {
                            known_convos.push(c);
                        } else {
                            request_convos.push(c);
                        }
                    }

                    let known_unread: usize = known_convos
                        .iter()
                        .filter(|c| !dms::is_room_muted(&c.pubkey))
                        .map(|c| c.unread_count)
                        .sum();
                    let requests_unread: usize = request_convos
                        .iter()
                        .filter(|c| !dms::is_room_muted(&c.pubkey))
                        .map(|c| c.unread_count)
                        .sum();
                    let mls_groups_all =
                        crate::stores::social::marmot_store::MARMOT_GROUPS.read().clone();
                    let mls_welcomes_count =
                        crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
                            .read()
                            .len();
                    let mls_active_count = mls_groups_all
                        .iter()
                        .filter(|g| !dms::is_room_archived(&dms::mls_read_key(&g.mls_group_id_hex)))
                        .count()
                        + mls_welcomes_count;
                    let archived_count = archived_convos.len();
                    let requests_count = request_convos.len();
                    let known_count = known_convos.len();

                    let q_lower = search_query.read().trim().to_ascii_lowercase();
                    let active_list: Vec<dms::Conversation> = match current_tab {
                        DmTab::Known => known_convos,
                        DmTab::Requests => request_convos,
                        DmTab::Archived => archived_convos,
                        DmTab::Mls => Vec::new(),
                    }
                    .into_iter()
                    .filter(|c| {
                        if q_lower.is_empty() {
                            return true;
                        }
                        let name = conversation_display_name(c).to_ascii_lowercase();
                        let prev = previews
                            .read()
                            .get(&c.pubkey)
                            .cloned()
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let draft = dms::get_dm_draft_peek(&c.pubkey).to_ascii_lowercase();
                        name.contains(&q_lower)
                            || prev.contains(&q_lower)
                            || draft.contains(&q_lower)
                            || c.pubkey.to_ascii_lowercase().contains(&q_lower)
                    })
                    .collect();

                    let selected_is_request = selected_conversation
                        .read()
                        .as_ref()
                        .and_then(|pk| dms::get_conversation(pk))
                        .is_some_and(|c| {
                            !dms::is_room_archived(&c.pubkey)
                                && !is_known_conversation(&c, my_pk_hex)
                        });

                    let history_summary = dms::dm_history_summary();

                    rsx! {
                        div { class: "flex-1 flex overflow-hidden min-h-0",
                            // Left conversation list pane
                            div { class: "{sidebar_visibility}",
                                // Search bar + pill tabs
                                div { class: "shrink-0 p-3 space-y-2.5 border-b border-border/60 bg-background/90",
                                    div { class: "relative flex items-center",
                                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none".to_string() }
                                        input {
                                            r#type: "text",
                                            aria_label: "Filter conversations",
                                            placeholder: "Search conversations…",
                                            value: "{search_query}",
                                            class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/55 border border-border/70 text-xs sm:text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                            oninput: move |e| search_query.set(e.value()),
                                        }
                                        if !search_query.read().is_empty() {
                                            button {
                                                r#type: "button",
                                                aria_label: "Clear search",
                                                class: "absolute right-2.5 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                                onclick: move |_| search_query.set(String::new()),
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }

                                    // Known · Requests · MLS · Archived pill strip
                                    div { class: "flex items-center gap-1 overflow-x-auto scrollbar-none",
                                        for (tab_val, label, badge_count, highlight_unread) in [
                                            (DmTab::Known, "Known", if known_unread > 0 { known_unread } else { known_count }, known_unread > 0),
                                            (DmTab::Requests, "Requests", if requests_unread > 0 { requests_unread } else { requests_count }, requests_unread > 0),
                                            (DmTab::Mls, "MLS", mls_active_count, mls_welcomes_count > 0),
                                            (DmTab::Archived, "Archived", archived_count, false),
                                        ] {
                                            {
                                                let active = current_tab == tab_val;
                                                rsx! {
                                                    button {
                                                        key: "dmtab-{label}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition cursor-pointer"
                                                        } else {
                                                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium whitespace-nowrap transition cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            active_tab.set(tab_val);
                                                            if tab_val == DmTab::Mls {
                                                                new_dm_mode.set(false);
                                                                spawn(async move {
                                                                    let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
                                                                });
                                                            }
                                                        },
                                                        span { "{label}" }
                                                        if badge_count > 0 {
                                                            span {
                                                                class: if active {
                                                                    "px-1.5 py-0.25 rounded-full bg-primary-foreground/20 text-[10px] font-bold"
                                                                } else if highlight_unread {
                                                                    "px-1.5 py-0.25 rounded-full bg-blue-500 text-white text-[10px] font-bold"
                                                                } else {
                                                                    "px-1.5 py-0.25 rounded-full bg-background/80 text-muted-foreground text-[10px] font-semibold"
                                                                },
                                                                "{badge_count}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Scrollable sidebar body
                                div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled",
                                    if current_tab == DmTab::Mls {
                                        crate::components::marmot_groups_panel::MarmotGroupsSidebar {
                                            selected_group_id: selected_mls_group,
                                            search_filter: search_query.read().clone(),
                                        }
                                    } else if active_list.is_empty() && !*new_dm_mode.read() {
                                        div { class: "text-center py-14 px-5 space-y-3",
                                            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-muted-foreground flex items-center justify-center",
                                                MailIcon { class: "w-6 h-6".to_string() }
                                            }
                                            h3 { class: "text-sm font-semibold text-foreground",
                                                match current_tab {
                                                    DmTab::Requests => "No message requests",
                                                    DmTab::Archived => "No archived conversations",
                                                    _ if !q_lower.is_empty() => "No matching conversations",
                                                    _ => "No messages yet",
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground max-w-[230px] mx-auto",
                                                match current_tab {
                                                    DmTab::Requests => "Messages from people outside your Web of Trust land here for review.",
                                                    DmTab::Archived => "Archived threads stay quiet here until you unarchive them.",
                                                    _ if !q_lower.is_empty() => "Try a different name, npub, or snippet.",
                                                    _ => "Start a private NIP-17 chat or encrypted group using the compose button.",
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "divide-y divide-border/60",
                                            for conversation in active_list {
                                                {
                                                    let conv_pubkey = conversation.pubkey.clone();
                                                    let preview = previews
                                                        .read()
                                                        .get(&conv_pubkey)
                                                        .cloned()
                                                        .unwrap_or_else(|| "Encrypted message".to_string());
                                                    let peer_for_report = primary_peer_for(&conversation);
                                                    let last_ev_id = conversation
                                                        .messages
                                                        .last()
                                                        .map(|m| m.id().to_hex())
                                                        .unwrap_or_default();
                                                    rsx! {
                                                        ConversationListItem {
                                                            key: "{conv_pubkey}",
                                                            conversation: conversation.clone(),
                                                            selected: selected_conversation.read().as_ref() == Some(&conversation.pubkey),
                                                            preview,
                                                            on_select: move |pk: String| {
                                                                dms::mark_conversation_read(&pk);
                                                                if let Some((seed_text, seed_files)) =
                                                                    crate::stores::ui::incoming_share::take_dm_seed()
                                                                {
                                                                    if let Some(t) = seed_text
                                                                        && !t.trim().is_empty()
                                                                    {
                                                                        let existing = dms::get_dm_draft_peek(&pk);
                                                                        let combined = if existing.trim().is_empty() {
                                                                            t
                                                                        } else {
                                                                            format!("{existing}\n\n{t}")
                                                                        };
                                                                        dms::set_dm_draft(&pk, combined);
                                                                    }
                                                                    staged_convo_files.set(seed_files);
                                                                } else if selected_conversation.peek().as_deref()
                                                                    != Some(pk.as_str())
                                                                {
                                                                    staged_convo_files.write().clear();
                                                                }
                                                                selected_conversation.set(Some(pk));
                                                                new_dm_mode.set(false);
                                                            },
                                                            on_report: move |_| {
                                                                report_target.set(Some(ReportTarget {
                                                                    event_id: last_ev_id.clone(),
                                                                    author_pubkey: peer_for_report.clone(),
                                                                }));
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Honest history footer in sidebar
                                        div { class: "p-3 border-t border-border/60 space-y-2",
                                            if *dms::DM_HAS_MORE_HISTORY.read() {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-2 px-3 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50 inline-flex items-center justify-center gap-1.5",
                                                    disabled: *loading_older.read(),
                                                    onclick: move |_| trigger_load_older.call(()),
                                                    if *loading_older.read() {
                                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                                        span { "Loading older history…" }
                                                    } else {
                                                        span { "Load older messages" }
                                                    }
                                                }
                                            }
                                            if history_summary.stalled_count > 0 {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-1.5 px-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-[11px] font-medium flex items-center justify-between gap-2 hover:bg-amber-500/15 transition cursor-pointer",
                                                    onclick: move |_| show_history_modal.set(true),
                                                    span { class: "inline-flex items-center gap-1.5 truncate",
                                                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                        "{history_summary.stalled_count} relay(s) unreachable"
                                                    }
                                                    span { class: "underline shrink-0", "Inspect" }
                                                }
                                            } else if history_summary.all_done && !history_summary.relays.is_empty() {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-1 text-[11px] text-muted-foreground hover:text-foreground inline-flex items-center justify-center gap-1 cursor-pointer",
                                                    onclick: move |_| show_history_modal.set(true),
                                                    CheckCircleIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                                    span { "All caught up across {history_summary.healthy_count} relay stream(s)" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Right detail pane
                            div { class: "{detail_visibility}",
                                if current_tab == DmTab::Mls {
                                    if let Some(gid) = selected_mls_group.read().as_ref() {
                                        crate::components::marmot_groups_panel::MarmotGroupChatView {
                                            key: "{gid}",
                                            mls_group_id_hex: gid.clone(),
                                            on_back: move |_| selected_mls_group.set(None),
                                        }
                                    } else {
                                        div { class: "flex-1 flex items-center justify-center p-6",
                                            div { class: "text-center max-w-xs space-y-3",
                                                div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-primary flex items-center justify-center",
                                                    ShieldIcon { class: "w-7 h-7".to_string() }
                                                }
                                                p { class: "text-sm font-semibold text-foreground",
                                                    "Marmot MLS Encrypted Groups"
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Forward-secret, post-compromise secure group chat over Nostr (kinds 30443 / 444 / 445)."
                                                }
                                            }
                                        }
                                    }
                                } else if *new_dm_mode.read() {
                                    NewDMComposer {
                                        initial_text: new_dm_initial_text.read().clone(),
                                        initial_files: new_dm_initial_files.read().clone(),
                                        on_cancel: move |_| {
                                            new_dm_mode.set(false);
                                            new_dm_initial_text.set(None);
                                            new_dm_initial_files.write().clear();
                                        },
                                        on_send: move |canonical_key: String| {
                                            dms::mark_conversation_read(&canonical_key);
                                            selected_conversation.set(Some(canonical_key));
                                            new_dm_mode.set(false);
                                            new_dm_initial_text.set(None);
                                            new_dm_initial_files.write().clear();
                                            spawn(async move {
                                                run_decrypt_if_idle(decrypting, previews).await;
                                            });
                                        },
                                    }
                                } else if let Some(pubkey) = selected_conversation.read().as_ref() {
                                    ConversationView {
                                        key: "{pubkey}",
                                        pubkey: pubkey.clone(),
                                        is_request: selected_is_request,
                                        loading_older: *loading_older.read(),
                                        staged_files: staged_convo_files,
                                        on_load_older: move |_| trigger_load_older.call(()),
                                        on_inspect_history: move |_| show_history_modal.set(true),
                                        on_back: move |_| selected_conversation.set(None),
                                        on_report: move |target: ReportTarget| report_target.set(Some(target)),
                                        on_preview_update: move |(k, text): (String, String)| {
                                            let preview = if text.chars().count() > 60 {
                                                let truncated: String = text.chars().take(60).collect();
                                                format!("{truncated}…")
                                            } else {
                                                text
                                            };
                                            previews.write().insert(k, preview);
                                        },
                                    }
                                } else {
                                    div { class: "flex-1 flex items-center justify-center p-6",
                                        div { class: "text-center max-w-xs space-y-3",
                                            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                                                MessageCircleIcon { class: "w-7 h-7".to_string() }
                                            }
                                            p { class: "text-sm font-semibold text-foreground",
                                                "Select a conversation"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Choose an existing thread from the list or start a new NIP-17 encrypted message."
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_history_modal.read() {
                DmHistoryStatusModal {
                    on_retry_sync: move |_| {
                        show_history_modal.set(false);
                        refresh_dms.call(());
                    },
                    on_close: move |_| show_history_modal.set(false),
                }
            }

            if let Some(target) = report_target.read().clone() {
                ReportModal {
                    event_id: target.event_id,
                    author_pubkey: target.author_pubkey,
                    on_close: move |_| report_target.set(None),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_debug_preview_handles_multibyte_utf8_at_byte_50() {
        let content = format!("{}🚀hello", "a".repeat(49));
        let preview = crate::utils::format::safe_slice(&content, 50);
        assert_eq!(preview, "a".repeat(49));
        assert!(preview.len() <= 50);
    }

    #[test]
    fn spoofed_subject_change_notice_is_rejected() {
        use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
        use nostr::key::Keys;

        let keys = Keys::generate();
        let wrap = EventBuilder::new(Kind::GiftWrap, "")
            .finalize(&keys)
            .unwrap();
        let rumor = EventBuilder::new(
            Kind::PrivateDirectMessage,
            "Updated group name to \"Hacked\"",
        )
        .tags([Tag::custom("subject", ["Real Group"])])
        .finalize_unsigned(keys.public_key());
        let msg = dms::ConversationMessage::Nip17 {
            gift_wrap: wrap.clone(),
            rumor,
            sender: keys.public_key(),
        };
        assert!(!is_verified_subject_change_notice(
            &msg,
            "Updated group name to \"Hacked\"",
            None,
        ));

        let real_rumor = EventBuilder::new(
            Kind::PrivateDirectMessage,
            "Updated group name to \"Real Group\"",
        )
        .tags([Tag::custom("subject", ["Real Group"])])
        .finalize_unsigned(keys.public_key());
        let real_msg = dms::ConversationMessage::Nip17 {
            gift_wrap: wrap,
            rumor: real_rumor,
            sender: keys.public_key(),
        };
        assert!(is_verified_subject_change_notice(
            &real_msg,
            "Updated group name to \"Real Group\"",
            None,
        ));
        // Repeating the same subject tag does NOT re-trigger a system notice.
        assert!(!is_verified_subject_change_notice(
            &real_msg,
            "Updated group name to \"Real Group\"",
            Some("Real Group"),
        ));
    }
}
