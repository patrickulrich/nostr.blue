//! Direct Messages & Encrypted Group Chat Hub (`/dms`, `Section::DMs`, wide layout).
//!
//! - Unified `52px` frosted header (`has_custom_mobile_header`, `MobileMenuAvatarTrigger`,
//!   live unread pill, 1-tap `Mark all read`, `RefreshIcon`, compact `PenSquareIcon` compose
//!   alongside global `+`, and `PublishQueueIndicator`)
//! - Sidebar search, `Known · Requests · MLS · Archived` tabs, pinned rooms, muted rooms,
//!   unsent draft previews (`DM_DRAFTS`), batch `profiles::prefetch_profiles`, and per-row menus
//! - Shared `ChatTimeline` + `ChatDateDivider`, consecutive-sender bubble grouping, subject
//!   change notices, honest per-relay history boundary card + `DmHistoryStatusModal`
//! - Message Request triage bar (`Accept to Known` · `Mute` · `Block & Report`)
//! - Multiline `<textarea>` (`Enter` send / `Shift+Enter` newline), encrypted drag-and-drop
//!   attachments (`Event<DragData>` + `use_file_picker`), `EmojiPicker`, NIP-36 CW toggle,
//!   and `PopoverBackdrop` NIP-40 disappearing-message timer
//! - `use_profile_typeahead` `NewDMComposer` with removable recipient chips and live kind-10050 readiness

use crate::components::chat::{format_chat_day_label, ChatDateDivider, ChatTimeline};
use crate::components::chat_message_text::{
    aggregate_reaction_counts, ChatMessageText, QUICK_REACTIONS,
};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, ClockIcon, CopyIcon,
    EditSquareIcon, EmojiIcon, EyeOffIcon, FileIcon, FlagIcon, InfoIcon, LockIcon, MailIcon,
    MessageCircleIcon, MoreHorizontalIcon, PenSquareIcon, PinIcon, RefreshIcon, SearchIcon,
    SendIcon, ShieldIcon, SpinnerIcon, UsersIcon, VolumeIcon, VolumeXIcon, XIcon, ZapOutlineIcon,
};
use crate::components::modal::ModalSize;
use crate::components::{
    ClientInitializing, EmojiPicker, LoginModal, Modal, Nip05Badge, PopoverBackdrop,
    PublishQueueIndicator, ReportModal, SensitiveContent, UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::use_profile_typeahead::{use_profile_typeahead, TypeaheadOptions};
use crate::hooks::{use_file_picker, use_stale_guard::use_stale_guard, FilePicked, FileSpec};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::dms::{ConversationsStoreStoreExt, LastDmSyncStoreStoreExt};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::media::lightbox_store::{open_lightbox, LightboxImage};
use crate::stores::{auth_store, dms, nostr_client, profiles};
use crate::utils::custom_emoji::EmojiSelection;
use crate::utils::format::format_npub_short;
use crate::utils::media::mime_type_from_filename;
use crate::utils::nip36;
use crate::utils::time;
use dioxus::html::HasFileData;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::prelude::{EventId, PublicKey};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const DM_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DmTab {
    Known,
    Requests,
    Mls,
    Archived,
}

#[derive(Clone, Debug, PartialEq)]
struct ReportTarget {
    event_id: String,
    author_pubkey: String,
}

#[derive(Clone, Debug, PartialEq)]
struct ZapTarget {
    pubkey: String,
    name: String,
    lud16: Option<String>,
    lud06: Option<String>,
}

/// Run the decrypt previews pass if not already running.
async fn run_decrypt_if_idle(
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
async fn decrypt_previews_sequentially(
    mut previews: Signal<HashMap<String, String>>,
    session_pubkey: Option<String>,
) {
    let conversations = dms::get_conversations_sorted();
    for conversation in &conversations {
        if auth_store::AUTH_STATE.peek().pubkey != session_pubkey {
            log::info!("Auth session changed, aborting DM preview decryption");
            return;
        }
        let pubkey = conversation.pubkey.clone();
        if let Some(last_msg) = conversation.messages.last() {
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

fn is_known_conversation(c: &dms::Conversation, my_pk_hex: &str) -> bool {
    if dms::is_request_accepted(&c.pubkey) || dms::is_room_pinned(&c.pubkey) {
        return true;
    }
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

fn primary_peer_for(convo: &dms::Conversation) -> String {
    convo
        .participants
        .first()
        .cloned()
        .unwrap_or_else(|| convo.pubkey.clone())
}

fn conversation_display_name(convo: &dms::Conversation) -> String {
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

fn is_subject_change_notice(msg: &dms::ConversationMessage, content: &str) -> bool {
    let has_subject_tag = msg.tags().iter().any(|t| t.kind() == "subject");
    has_subject_tag && content.starts_with("Updated group name to \"")
}

#[component]
pub fn DMs() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut loading = use_signal(|| false);
    let mut refreshing = use_signal(|| false);
    let mut loading_older = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut selected_conversation = use_signal(|| dms::ACTIVE_DM_CONVERSATION.peek().clone());
    let mut selected_mls_group = use_signal(|| None::<String>);
    let mut new_dm_mode = use_signal(|| false);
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
    // conversations change (eliminating per-row `fetch_profile` spawns).
    let convo_revision: usize = {
        let store = dms::CONVERSATIONS.resolve();
        let data = store.data();
        let map = data.read();
        map.values().map(|c| c.messages.len()).sum::<usize>() + map.len()
    };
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
                                        on_cancel: move |_| new_dm_mode.set(false),
                                        on_send: move |canonical_key: String| {
                                            dms::mark_conversation_read(&canonical_key);
                                            selected_conversation.set(Some(canonical_key));
                                            new_dm_mode.set(false);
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

#[component]
fn ConversationListItem(
    conversation: dms::Conversation,
    selected: bool,
    preview: String,
    on_select: EventHandler<String>,
    on_report: EventHandler<()>,
) -> Element {
    let mut show_menu = use_signal(|| false);
    let is_group = conversation.is_group();
    let primary_peer = primary_peer_for(&conversation);
    let cached_profile = if is_group {
        None
    } else {
        profiles::get_cached_profile_tracked(&primary_peer)
    };
    let display_name = conversation_display_name(&conversation);
    let picture = cached_profile.as_ref().and_then(|p| p.picture.clone());
    let draft_text = dms::get_dm_draft_tracked(&conversation.pubkey);
    let is_pinned = dms::is_room_pinned(&conversation.pubkey);
    let is_muted = dms::is_room_muted(&conversation.pubkey);
    let is_archived = dms::is_room_archived(&conversation.pubkey);
    let time_ago = conversation
        .messages
        .last()
        .map(|m| time::format_relative_time(m.created_at()))
        .unwrap_or_default();

    let bg_class = if selected {
        "bg-accent/90"
    } else {
        "hover:bg-accent/45"
    };

    let conv_key = conversation.pubkey.clone();
    let conv_key_pin = conv_key.clone();
    let conv_key_read = conv_key.clone();
    let conv_key_mute = conv_key.clone();
    let conv_key_archive = conv_key.clone();

    rsx! {
        div {
            class: "relative px-3.5 py-3 cursor-pointer transition group {bg_class}",
            onclick: move |_| on_select.call(conv_key.clone()),
            div { class: "flex items-center gap-3 min-w-0",
                if is_group {
                    div { class: "w-11 h-11 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                        UsersIcon { class: "w-5 h-5".to_string() }
                    }
                } else {
                    UserAvatar {
                        picture,
                        name: display_name.clone(),
                        class: "w-11 h-11 rounded-full shrink-0".to_string(),
                        author_pubkey: Some(primary_peer.clone()),
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center justify-between gap-2 mb-0.5",
                        div { class: "flex items-center gap-1 min-w-0",
                            if is_pinned {
                                PinIcon { class: "w-3 h-3 text-blue-500 shrink-0".to_string(), filled: true }
                            }
                            p { class: "font-semibold text-sm text-foreground truncate", "{display_name}" }
                            if is_muted {
                                VolumeXIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                            }
                        }
                        if !time_ago.is_empty() {
                            span { class: "text-[11px] text-muted-foreground shrink-0", "{time_ago}" }
                        }
                    }
                    if !draft_text.trim().is_empty() {
                        p { class: "text-xs truncate",
                            span { class: "font-semibold text-amber-600 dark:text-amber-400", "Draft: " }
                            span { class: "text-muted-foreground", "{draft_text}" }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground truncate", "{preview}" }
                    }
                }

                div { class: "flex items-center gap-1 shrink-0",
                    if conversation.unread_count > 0 {
                        span {
                            class: if is_muted {
                                "min-w-[20px] h-5 px-1.5 rounded-full bg-muted text-muted-foreground text-[10px] font-bold flex items-center justify-center"
                            } else {
                                "min-w-[20px] h-5 px-1.5 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center"
                            },
                            "{conversation.unread_count}"
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Conversation actions",
                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-background/80 opacity-80 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 transition cursor-pointer",
                        onclick: move |e| {
                            e.stop_propagation();
                            let next = !*show_menu.peek();
                            show_menu.set(next);
                        },
                        MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            if *show_menu.read() {
                PopoverBackdrop {
                    on_close: move |_| show_menu.set(false),
                    z_class: "z-30".to_string(),
                }
                div {
                    class: "absolute right-3 top-11 z-40 w-44 rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-xl py-1 text-xs",
                    onclick: move |e| e.stop_propagation(),
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_pin_room(&conv_key_pin);
                            show_menu.set(false);
                        },
                        PinIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string(), filled: is_pinned }
                        if is_pinned { "Unpin" } else { "Pin to top" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::mark_conversation_read(&conv_key_read);
                            show_menu.set(false);
                        },
                        CheckIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        "Mark read"
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_mute_room(&conv_key_mute);
                            show_menu.set(false);
                        },
                        if is_muted {
                            VolumeIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        } else {
                            VolumeXIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        }
                        if is_muted { "Unmute" } else { "Mute" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_archive_room(&conv_key_archive);
                            show_menu.set(false);
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        if is_archived { "Unarchive" } else { "Archive" }
                    }
                    if !is_group {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&primary_peer),
                            },
                            class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground",
                            onclick: move |_| show_menu.set(false),
                            InfoIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "View profile"
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 text-left hover:bg-destructive/10 text-destructive flex items-center gap-2 cursor-pointer",
                            onclick: move |_| {
                                show_menu.set(false);
                                on_report.call(());
                            },
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            "Block & Report"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ConversationView(
    pubkey: String,
    #[props(default = false)] is_request: bool,
    #[props(default = false)] loading_older: bool,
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

    let is_group = pubkey.contains(',');
    let pubkey_for_inbox = pubkey.clone();
    let pubkey_for_effect = pubkey.clone();
    let pubkey_for_memo = pubkey.clone();
    let pubkey_for_display = pubkey.clone();
    let pubkey_for_recheck = pubkey.clone();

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

    // Decrypt conversation messages once and merge into O(1) `DECRYPTED_BY_PARTNER`.
    use_effect(use_reactive(&pubkey_for_effect, move |pk| {
        let stamp = decrypt_guard.bump();
        visible_msg_limit.set(80);
        reply_to.set(None);
        editing_subject.set(false);
        decrypt_loading.set(true);
        spawn(async move {
            if let Some(conversation) = dms::get_conversation(&pk) {
                let mut decrypted = Vec::new();
                for msg in conversation.messages {
                    if decrypt_guard.is_stale(stamp) {
                        return;
                    }
                    if msg.is_expired() {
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
                dms::merge_decrypted_for_partner(pk.clone(), decrypted);
            }
            if !decrypt_guard.is_stale(stamp) {
                decrypt_loading.set(false);
            }
        });
    }));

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

    let convo_snapshot = dms::get_conversation(&pubkey_for_display);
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

    let all_msgs = partner_messages.read();
    let total_msg_count = all_msgs.len();
    let (visible_range, hidden_earlier) =
        crate::hooks::compute_chat_tail_window(total_msg_count, *visible_msg_limit.read());
    let has_more_timeline = hidden_earlier > 0 || *dms::DM_HAS_MORE_HISTORY.read();
    let my_pubkey = auth_store::get_pubkey().unwrap_or_default();

    let msg_lookup: HashMap<EventId, String> = all_msgs
        .iter()
        .map(|(m, c)| (m.id(), c.clone()))
        .collect();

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
                                dms::toggle_mute_room(&pk_req_mute);
                                dms::toggle_archive_room(&pk_req_mute);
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
                on_load_older: Some(EventHandler::new(move |_| {
                    if hidden_earlier > 0 {
                        visible_msg_limit.with_mut(|n| *n = n.saturating_add(80));
                    } else {
                        on_load_older.call(());
                    }
                })),
                empty_title: "No messages yet".to_string(),
                empty_subtitle: "Messages here are end-to-end encrypted with NIP-17.".to_string(),
                top_banner: top_boundary_banner,
                {
                    let slice = &all_msgs[visible_range.clone()];
                    let mut prev_day: Option<u64> = None;
                    let mut prev_sender: Option<String> = None;
                    let mut prev_ts: u64 = 0;

                    rsx! {
                        for (msg, content) in slice.iter() {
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

                                if is_subject_change_notice(msg, content) {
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
                                                    auto_decrypt_media,
                                                    our_pubkey: my_pubkey.clone(),
                                                    timestamp: msg.created_at(),
                                                    sender_pubkey: sender_hex,
                                                    encryption_type: enc_type,
                                                    content_warning,
                                                    encrypted_attachment: attachment,
                                                    reply_to_preview,
                                                    reactions: reactions_for_msg,
                                                    delivery: delivery_rec.clone(),
                                                    on_jump_to_reply: reply_target_id.map(|target_id| {
                                                        EventHandler::new(move |_| {
                                                            let el_id = format!("dm-msg-{}", target_id.to_hex());
                                                            if reply_in_loaded {
                                                                visible_msg_limit.set(total_msg_count.max(80));
                                                                pending_scroll_target.set(Some(el_id));
                                                            } else if *dms::DM_HAS_MORE_HISTORY.peek() {
                                                                pending_scroll_target.set(Some(el_id));
                                                                on_load_older.call(());
                                                            }
                                                        })
                                                    }),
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
                                                    on_zap: (!is_mine).then(|| {
                                                        EventHandler::new(move |_| {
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
                                                        })
                                                    }),
                                                    on_report: (!is_mine).then(|| {
                                                        EventHandler::new(move |_| {
                                                            on_report.call(ReportTarget {
                                                                event_id: msg_hex_for_report.clone(),
                                                                author_pubkey: sender_for_report.clone(),
                                                            });
                                                        })
                                                    }),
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
        if content.trim().is_empty() || *sending.peek() || *uploading_media.peek() {
            return;
        }
        sending.set(true);
        send_feedback.set(None);
        let preview_cb = on_preview_update;
        let recipient_for_preview = recipient.clone();
        let content_for_preview = content.clone();
        let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
        let active_ttl = *expiration_secs.peek();
        let active_cw = (*cw_enabled.peek()).then(|| cw_reason.peek().clone());
        let current_subject = dms::get_conversation(&recipient).and_then(|c| c.subject);
        spawn(async move {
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
            let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
            match answer {
                Ok(file) => {
                    let ck = ck.clone();
                    let subj = subj.clone();
                    uploading_media.set(true);
                    send_feedback.set(None);
                    spawn(async move {
                        let preview = format!("[Encrypted {}]", file.mime_type);
                        match dms::send_dm_media(
                            ck.clone(),
                            file.bytes,
                            file.name,
                            file.mime_type,
                            active_reply,
                            subj,
                        )
                        .await
                        {
                            Ok(_) => {
                                reply_to.set(None);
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
    let can_send =
        !*sending.read() && !*uploading_media.read() && !message_input.read().trim().is_empty();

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
                            uploading_media.set(true);
                            send_feedback.set(None);
                            let preview = format!("[Encrypted {mime}]");
                            match dms::send_dm_media(ck.clone(), bytes_vec, name, mime, active_reply, subj).await {
                                Ok(_) => {
                                    reply_to.set(None);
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

#[component]
fn DmDeliveryModal(record: dms::DmDeliveryRecord, on_close: EventHandler<()>) -> Element {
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
fn DmHistoryStatusModal(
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

#[component]
fn MessageBubble(
    content: String,
    is_mine: bool,
    #[props(default = false)] is_group: bool,
    #[props(default = false)] grouped_with_prev: bool,
    #[props(default = false)] auto_decrypt_media: bool,
    #[props(default = String::new())] our_pubkey: String,
    timestamp: nostr::types::time::Timestamp,
    sender_pubkey: String,
    #[props(default = "NIP-17".to_string())] encryption_type: String,
    #[props(default = None)] content_warning: Option<Option<String>>,
    #[props(default = None)] encrypted_attachment: Option<nostrblue_protocol::nip17_media::Nip17FileAttachment>,
    #[props(default = None)] reply_to_preview: Option<String>,
    #[props(default = Vec::new())] reactions: Vec<(String, String)>,
    #[props(default = None)] delivery: Option<dms::DmDeliveryRecord>,
    #[props(default = None)] on_jump_to_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_copy: Option<EventHandler<()>>,
    #[props(default = None)] on_zap: Option<EventHandler<()>>,
    #[props(default = None)] on_report: Option<EventHandler<()>>,
    #[props(default = None)] on_inspect_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_retry_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_react: Option<EventHandler<String>>,
) -> Element {
    let mut decrypted_media_url = use_signal(|| None::<String>);
    let mut media_decrypt_err = use_signal(|| None::<String>);
    let mut media_loading = use_signal(|| false);
    let mut show_react_picker = use_signal(|| false);
    let mut auto_attempted = use_signal(|| false);

    // Auto-decrypt NIP-17 encrypted media on Known threads when opted in.
    let att_for_auto = encrypted_attachment.clone();
    use_effect(use_reactive(
        (&auto_decrypt_media, &att_for_auto),
        move |(should_auto, att_opt)| {
            if !should_auto
                || *auto_attempted.peek()
                || decrypted_media_url.peek().is_some()
                || *media_loading.peek()
            {
                return;
            }
            if let Some(att) = att_opt {
                auto_attempted.set(true);
                media_loading.set(true);
                spawn(async move {
                    match dms::fetch_and_decrypt_nip17_media(&att).await {
                        Ok(url) => decrypted_media_url.set(Some(url)),
                        Err(e) => media_decrypt_err.set(Some(e)),
                    }
                    media_loading.set(false);
                });
            }
        },
    ));

    let sender_profile = profiles::get_cached_profile_tracked(&sender_pubkey);
    let sender_name = sender_profile
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| format_npub_short(&sender_pubkey));
    let sender_picture = sender_profile.as_ref().and_then(|p| p.picture.clone());

    let time_ago = time::format_relative_time(timestamp);
    let alignment = if is_mine { "flex-row-reverse" } else { "flex-row" };
    let bg_color = if is_mine {
        "bg-blue-500 text-white"
    } else {
        "bg-muted/85 text-foreground border border-border/50"
    };
    let items_align = if is_mine { "items-end" } else { "items-start" };
    let spacing_cls = if grouped_with_prev { "mt-0.5" } else { "mt-3" };

    rsx! {
        div { class: "flex gap-2.5 min-w-0 group {alignment} {spacing_cls}",
            // Avatar column (hidden on consecutive grouped bubbles to keep spacing clean)
            div { class: "w-8 shrink-0 flex items-end",
                if !grouped_with_prev && !is_mine {
                    UserAvatar {
                        picture: sender_picture,
                        name: sender_name.clone(),
                        class: "w-8 h-8 rounded-full".to_string(),
                        author_pubkey: Some(sender_pubkey.clone()),
                    }
                }
            }

            div { class: "flex flex-col gap-1 max-w-[78%] sm:max-w-[72%] min-w-0 {items_align}",
                if !is_mine && is_group && !grouped_with_prev {
                    span { class: "text-[11px] font-semibold text-muted-foreground px-1",
                        "{sender_name}"
                    }
                }
                {
                    let message_content = rsx! {
                        div { class: "{bg_color} rounded-2xl px-3.5 py-2 overflow-hidden break-words",
                            if let Some(ref reply_preview) = reply_to_preview {
                                button {
                                    r#type: "button",
                                    class: "w-full text-left text-[11px] opacity-85 hover:opacity-100 mb-1.5 border-l-2 border-current/50 pl-2 truncate cursor-pointer block",
                                    title: "Jump to replied message",
                                    onclick: move |_| {
                                        if let Some(h) = on_jump_to_reply {
                                            h.call(());
                                        }
                                    },
                                    "{reply_preview}"
                                }
                            }
                            if let Some(ref att) = encrypted_attachment {
                                if let Some(ref data_url) = *decrypted_media_url.read() {
                                    if att.file_type.starts_with("image/") {
                                        {
                                            let zoom_url = data_url.clone();
                                            rsx! {
                                                img {
                                                    src: "{data_url}",
                                                    alt: "Encrypted image",
                                                    class: "max-w-full max-h-72 rounded-xl object-contain cursor-zoom-in",
                                                    onclick: move |_| {
                                                        open_lightbox(
                                                            vec![LightboxImage::simple(
                                                                zoom_url.clone(),
                                                                Some("Encrypted image".to_string()),
                                                            )],
                                                            0,
                                                        );
                                                    },
                                                }
                                            }
                                        }
                                    } else if att.file_type.starts_with("audio/") {
                                        audio { src: "{data_url}", controls: true, class: "max-w-full" }
                                    } else if att.file_type.starts_with("video/") {
                                        video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-xl" }
                                    } else {
                                        a {
                                            href: "{data_url}",
                                            download: "attachment",
                                            class: "underline text-sm font-medium",
                                            "Download decrypted file ({att.file_type})"
                                        }
                                    }
                                } else {
                                    {
                                        let att_for_click = att.clone();
                                        let placeholder = nostrblue_protocol::media_placeholder::media_placeholder_data_url(
                                            att.thumbhash.as_deref(),
                                            att.blurhash.as_deref(),
                                            24,
                                            24,
                                        );
                                        rsx! {
                                            div { class: "flex flex-col gap-2",
                                                if let Some(ph) = placeholder {
                                                    img {
                                                        src: "{ph}",
                                                        alt: "Encrypted media preview",
                                                        class: "w-48 h-32 rounded-xl object-cover blur-xs opacity-85",
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start cursor-pointer disabled:opacity-50",
                                                    disabled: *media_loading.read(),
                                                    onclick: move |_| {
                                                        let att_clone = att_for_click.clone();
                                                        media_loading.set(true);
                                                        media_decrypt_err.set(None);
                                                        spawn(async move {
                                                            match dms::fetch_and_decrypt_nip17_media(&att_clone).await {
                                                                Ok(url) => decrypted_media_url.set(Some(url)),
                                                                Err(e) => media_decrypt_err.set(Some(e)),
                                                            }
                                                            media_loading.set(false);
                                                        });
                                                    },
                                                    if *media_loading.read() {
                                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                                        span { "Decrypting…" }
                                                    } else {
                                                        LockIcon { class: "w-3.5 h-3.5".to_string() }
                                                        span { "Decrypt {att.file_type}" }
                                                    }
                                                }
                                                if let Some(ref err) = *media_decrypt_err.read() {
                                                    p { class: "text-xs text-destructive-foreground/90", "{err}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                ChatMessageText {
                                    content: content.clone(),
                                    on_primary_bg: is_mine,
                                }
                            }
                        }
                    };
                    if let Some(reason) = content_warning {
                        rsx! { SensitiveContent { reason, {message_content} } }
                    } else {
                        message_content
                    }
                }

                // Reactions + SVG quick action strip
                {
                    let agg_reactions = aggregate_reaction_counts(&reactions, &our_pubkey);
                    rsx! {
                        div { class: "flex flex-wrap items-center gap-1 px-1",
                            for (emoji, count, mine) in agg_reactions {
                                {
                                    let emoji_for_click = emoji.clone();
                                    let pill_class = if mine {
                                        "text-xs px-1.5 py-0.5 rounded-full bg-blue-500/15 border border-blue-500/40 text-blue-600 dark:text-blue-400 transition cursor-pointer"
                                    } else {
                                        "text-xs px-1.5 py-0.5 rounded-full bg-muted border border-border hover:bg-accent transition cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            key: "rx-{emoji}",
                                            r#type: "button",
                                            class: "{pill_class}",
                                            onclick: move |_| {
                                                if let Some(handler) = on_react {
                                                    handler.call(emoji_for_click.clone());
                                                }
                                            },
                                            if count > 1 { "{emoji} {count}" } else { "{emoji}" }
                                        }
                                    }
                                }
                            }

                            div { class: "flex items-center gap-0.5 opacity-80 sm:opacity-0 sm:group-hover:opacity-100 focus-within:opacity-100 transition",
                                if encryption_type == "NIP-17" {
                                    if let Some(reply_handler) = on_reply {
                                        button {
                                            r#type: "button",
                                            aria_label: "Reply",
                                            title: "Reply",
                                            class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                            onclick: move |_| reply_handler.call(()),
                                            MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                    if let Some(react_handler) = on_react {
                                        button {
                                            r#type: "button",
                                            aria_label: "Quick react",
                                            title: "Quick react",
                                            class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                            onclick: move |_| {
                                                let next = !*show_react_picker.peek();
                                                show_react_picker.set(next);
                                            },
                                            EmojiIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                        if *show_react_picker.read() {
                                            div { class: "flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-card border border-border shadow-sm",
                                                for q in QUICK_REACTIONS.iter() {
                                                    {
                                                        let emoji_str = (*q).to_string();
                                                        rsx! {
                                                            button {
                                                                key: "qr-{q}",
                                                                r#type: "button",
                                                                class: "text-xs px-1 hover:scale-110 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    show_react_picker.set(false);
                                                                    react_handler.call(emoji_str.clone());
                                                                },
                                                                "{q}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(copy_handler) = on_copy {
                                    button {
                                        r#type: "button",
                                        aria_label: "Copy message",
                                        title: "Copy",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| copy_handler.call(()),
                                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                if let Some(zap_handler) = on_zap {
                                    button {
                                        r#type: "button",
                                        aria_label: "Zap sender",
                                        title: "Zap",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-amber-500 hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| zap_handler.call(()),
                                        ZapOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                if let Some(report_handler) = on_report {
                                    button {
                                        r#type: "button",
                                        aria_label: "Report message",
                                        title: "Report",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-destructive hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| report_handler.call(()),
                                        FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }
                }

                // Timestamp, protocol badge, and delivery ticks
                div { class: "flex items-center gap-1.5 px-1 text-[11px] text-muted-foreground",
                    span { "{time_ago}" }
                    if encryption_type == "NIP-04" {
                        span {
                            class: "inline-flex items-center text-amber-500",
                            title: "Legacy NIP-04 encryption",
                            AlertTriangleIcon { class: "w-3 h-3".to_string() }
                        }
                    } else {
                        span {
                            class: "inline-flex items-center text-blue-500/80",
                            title: "NIP-17 gift-wrapped encryption",
                            LockIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                    if let Some(ref rec) = delivery {
                        match &rec.status {
                            dms::DmDeliveryStatus::Sending => rsx! {
                                span { class: "inline-flex items-center text-muted-foreground", title: "Sending…",
                                    ClockIcon { class: "w-3 h-3".to_string() }
                                }
                            },
                            dms::DmDeliveryStatus::Sent { relay_count } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 text-blue-500 hover:underline cursor-pointer",
                                    title: "Delivered to {relay_count} inbox relay(s) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            },
                            dms::DmDeliveryStatus::Partial { ok, total } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 text-amber-500 hover:underline cursor-pointer",
                                    title: "Partial delivery ({ok}/{total}) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    CheckIcon { class: "w-3 h-3".to_string() }
                                    span { "{ok}/{total}" }
                                }
                            },
                            dms::DmDeliveryStatus::Failed(err) => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-destructive hover:underline font-medium cursor-pointer",
                                    title: "{err}",
                                    onclick: move |_| {
                                        if let Some(h) = on_retry_delivery {
                                            h.call(());
                                        }
                                    },
                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                    span { "Retry" }
                                }
                            },
                        }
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
fn NewDMComposer(on_cancel: EventHandler<()>, on_send: EventHandler<String>) -> Element {
    let mut query = use_signal(String::new);
    let mut selected_peers = use_signal(Vec::<String>::new);
    let mut inbox_status = use_signal(HashMap::<String, Option<bool>>::new);
    let mut subject_input = use_signal(String::new);
    let mut message_input = use_signal(String::new);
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
        let subject = subject_input.peek().trim().to_string();
        let subject_opt = (!subject.is_empty()).then_some(subject);
        if peers.is_empty() || content.trim().is_empty() {
            error.set(Some("Choose at least one recipient and enter a message.".to_string()));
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
            match dms::send_dm_with_options(canonical_key.clone(), content, None, subject_opt).await
            {
                Ok(_) => on_send.call(canonical_key),
                Err(e) => {
                    error.set(Some(e));
                    sending.set(false);
                }
            }
        });
    };

    let can_send = !*sending.read()
        && (!peers_now.is_empty() || !query.read().trim().is_empty())
        && !message_input.read().trim().is_empty();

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

            div { class: "space-y-1.5",
                label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    "Message"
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

#[cfg(test)]
mod tests {
    #[test]
    fn dm_debug_preview_handles_multibyte_utf8_at_byte_50() {
        // 49 ASCII bytes followed by a 4-byte emoji (bytes 49..53) — raw
        // `&content[..50]` panicked here before switching to `safe_slice`.
        let content = format!("{}🚀hello", "a".repeat(49));
        let preview = crate::utils::format::safe_slice(&content, 50);
        assert_eq!(preview, "a".repeat(49));
        assert!(preview.len() <= 50);
    }
}
