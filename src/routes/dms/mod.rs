//! Combined Multi-Protocol Messaging Hub (`/dms`, `Section::DMs`, wide layout).
//!
//! Unifies all enabled messaging protocols configured in `/settings/messages`:
//! - **NIP-17** Private Direct & Group Messages (`kind 1059`)
//! - **NIP-04** Legacy Direct Messages (`kind 4`)
//! - **Marmot (MLS)** Forward-Secret & Post-Quantum Encrypted Chats (`MarmotChatEmbedded` via `chunk:marmot`)
//! - **NIP-29** Relay Groups (opt-in via `spaces_inbox_bridge`, `GroupWorkspaceEmbedded` via `chunk:social_spaces`)
//! - **NIP-28** Public Channels (opt-in via `spaces_inbox_bridge`, `ChatWorkspaceEmbedded` via `chunk:social_spaces`)
//!
//! Layout & Reactivity:
//! - Shared `ChatListDetailShell` (`< md` list/detail + `md:+` split pane + 1-element keyed detail remount)
//! - Prop-memoized `is_selected` + hoisted `use_callback` handlers (safe across tab unmount/remount)
//! - `Known | Requests | Archived` buckets + dynamic protocol filter chips (`All | Direct | Marmot` + opt-in `Groups` / `Channels`)
//! - Single compact `PenSquareIcon` compose trigger opening `NewConversationSheet` (alongside global `+`)
//! - Direct gear link to `/settings/messages`

mod conversation_view;
mod message_bubble;
mod modals;
mod new_conversation_sheet;
mod sidebar;

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckCircleIcon, CheckIcon, ExternalLinkIcon, LayersIcon,
    LockIcon, MailIcon, MessageCircleIcon, PenSquareIcon, PhoneCallIcon, RefreshIcon, SearchIcon,
    SettingsIcon, ShieldIcon, SpinnerIcon, UsersIcon, XIcon,
};
use crate::components::{ClientInitializing, LoginModal, PublishQueueIndicator, ReportModal};
use crate::hooks::{FileSpec, PickedFile};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::dms::LastDmSyncStoreStoreExt;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::social::{marmot_store, spaces_inbox_bridge};
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, dms, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_core::lifecycle::{
    MARMOT_PENDING_WELCOMES, UNIFIED_CHAT_INDEX, UNIFIED_CHAT_ROWS, row_counts_for_badge,
};
use nostrblue_protocol::messaging_types::{
    ChatFeedType, UnifiedChatBucket, UnifiedChatId,
};
use nostrblue_shared_ui::components::ChatListDetailShell;
use nostrblue_ui::toast::{ToastOptions, consume_toast};
use std::collections::{HashMap, HashSet};

use conversation_view::ConversationView;
use modals::{CallHistorySheet, DmHistoryStatusModal, NewDMComposer};
use new_conversation_sheet::NewConversationSheet;
use sidebar::UnifiedChatListItem;

pub(super) const DM_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolFilter {
    All,
    Direct,
    Marmot,
    Nip29,
    Nip28,
}

impl ProtocolFilter {
    fn matches(self, feed: ChatFeedType) -> bool {
        match self {
            Self::All => true,
            Self::Direct => feed.is_direct(),
            Self::Marmot => feed == ChatFeedType::Marmot,
            Self::Nip29 => feed == ChatFeedType::Nip29,
            Self::Nip28 => feed == ChatFeedType::Nip28,
        }
    }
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

/// Decrypt the last message preview for each direct conversation sequentially,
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
    // W2-P1-14: Purge stale cached previews for conversations that disappeared
    // or whose messages have all expired.
    let active_keys: HashSet<String> = conversations
        .iter()
        .filter(|c| !c.messages.is_empty())
        .map(|c| c.pubkey.clone())
        .collect();
    previews.write().retain(|k, _| active_keys.contains(k));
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
            previews.write().remove(&pubkey);
        }
    }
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
    let toast = consume_toast();
    let mut loading = use_signal(|| false);
    let mut refreshing = use_signal(|| false);
    let mut loading_older = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let has_initial_dm_share =
        crate::stores::ui::incoming_share::peek_dm_seed_tracked().is_some();
    let mut selected_chat: Signal<Option<UnifiedChatId>> = use_signal(move || {
        if has_initial_dm_share {
            None
        } else {
            dms::ACTIVE_DM_CONVERSATION
                .peek()
                .clone()
                .map(UnifiedChatId::Direct)
        }
    });

    let mut new_dm_mode = use_signal(|| false);
    let mut show_new_chooser = use_signal(|| false);
    let mut staged_convo_files = use_signal(Vec::<PickedFile>::new);
    let mut new_dm_initial_text = use_signal(|| Option::<String>::None);
    let mut new_dm_initial_files = use_signal(Vec::<PickedFile>::new);
    let mut active_bucket = use_signal(|| UnifiedChatBucket::Known);
    let mut protocol_filter = use_signal(|| ProtocolFilter::All);
    let mut search_query = use_signal(String::new);
    let mut previews = use_signal(HashMap::<String, String>::new);
    let mut decrypting = use_signal(|| false);
    let mut show_login_modal = use_signal(|| false);
    let mut show_history_modal = use_signal(|| false);
    let mut show_call_history = use_signal(|| false);
    let mut report_target = use_signal(|| None::<ReportTarget>);
    let mut welcome_busy = use_signal(|| false);
    let mut welcome_consent_hosts = use_signal(|| false);
    let mut jump_to_msg = use_signal(|| Option::<(String, nostr::prelude::EventId)>::None);

    // Close login modal automatically once authentication succeeds.
    use_effect(move || {
        if auth_store::AUTH_STATE.read().is_authenticated && *show_login_modal.peek() {
            show_login_modal.set(false);
        }
    });

    // Keep DM peer display names / avatars synchronized while `/dms` is mounted
    // without running `sync_unified_inbox()` on unrelated Home profile fetches.
    use_effect(move || {
        let _ = *profiles::PROFILE_CACHE_VERSION.read();
        crate::stores::social::unified_messages::sync_unified_inbox();
    });

    // Consume one-shot `+ → Message` launcher intent.
    use_effect(move || {
        use crate::stores::back_navigation::{CreateModalIntent, PENDING_CREATE_MODAL};
        if *PENDING_CREATE_MODAL.read() == Some(CreateModalIntent::DirectMessage) {
            let _ = PENDING_CREATE_MODAL.write().take();
            if *nostr_client::HAS_SIGNER.peek() {
                selected_chat.set(None);
                new_dm_mode.set(true);
            }
        }
    });

    // Keep global active conversation & active MLS group trackers synchronized so
    // background live watchers mark active-thread arrivals read without OS alerts.
    let mut owned_dm_conv: Signal<Option<String>> = use_signal(|| None);
    let mut owned_mls_group: Signal<Option<String>> = use_signal(|| None);
    use_effect(move || {
        let sel = selected_chat.read().clone();
        let active_dm = match &sel {
            Some(UnifiedChatId::Direct(pk)) => Some(pk.clone()),
            _ => None,
        };
        let active_mls = match &sel {
            Some(UnifiedChatId::Marmot(gid)) if !gid.starts_with("welcome:") => Some(gid.clone()),
            _ => None,
        };
        owned_dm_conv.set(active_dm.clone());
        owned_mls_group.set(active_mls.clone());
        welcome_consent_hosts.set(false);
        *dms::ACTIVE_DM_CONVERSATION.write() = active_dm;
        *marmot_store::ACTIVE_MLS_GROUP.write() = active_mls;
    });
    use_drop(move || {
        let should_clear_dm = {
            let prev_dm = owned_dm_conv.peek().clone();
            prev_dm.as_deref().is_some_and(|prev| {
                dms::ACTIVE_DM_CONVERSATION.peek().as_deref() == Some(prev)
            })
        };
        if should_clear_dm {
            *dms::ACTIVE_DM_CONVERSATION.write() = None;
        }
        let should_clear_mls = {
            let prev_mls = owned_mls_group.peek().clone();
            prev_mls.as_deref().is_some_and(|prev| {
                marmot_store::ACTIVE_MLS_GROUP.peek().as_deref() == Some(prev)
            })
        };
        if should_clear_mls {
            *marmot_store::ACTIVE_MLS_GROUP.write() = None;
        }
    });

    // Initial load gate: hydrate local read state + WoT + DM conversations + enabled protocols.
    use_effect(use_reactive(
        (
            &*nostr_client::CLIENT_INITIALIZED.read(),
            &auth_store::AUTH_STATE.read().is_authenticated,
            &*nostr_client::HAS_SIGNER.read(),
            &*crate::stores::relay::USER_RELAYS_APPLIED.read(),
        ),
        move |(client_initialized, is_authenticated, has_signer, user_relays_applied)| {
            if !client_initialized {
                return;
            }
            if !is_authenticated {
                previews.write().clear();
                decrypting.set(false);
                selected_chat.set(None);
                new_dm_mode.set(false);
                return;
            }
            if !has_signer || !user_relays_applied {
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
            spawn(async move {
                let _ = dms::hydrate_cloud_dm_drafts_once().await;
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

    // Refresh sidebar previews and batch-prefetch peer `kind: 0` display names
    // from configured Nostr relays/indexers whenever conversations change.
    // Unaccepted Requests remain under the `W2-P1-13` zero-direct-HTTP privacy
    // wall (`sidebar.rs` and `conversation_view.rs` suppress remote avatar
    // `<img>` loads, NIP-05 HTTPS fetches, custom emoji `<img>`, and media
    // auto-decryption until explicit acceptance).
    let convo_revision: u64 = *dms::CONVERSATIONS_REVISION.read();
    use_effect(use_reactive(&convo_revision, move |rev| {
        if rev == 0 || !auth_store::AUTH_STATE.peek().is_authenticated {
            return;
        }
        let all_convos = dms::get_conversations_sorted();
        let active_keys: HashSet<String> = all_convos
            .iter()
            .filter(|c| !c.messages.is_empty())
            .map(|c| c.pubkey.clone())
            .collect();
        previews.write().retain(|k, _| active_keys.contains(k));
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

    let refresh_all = use_callback(move |_: ()| {
        if *refreshing.read() || !auth_store::AUTH_STATE.peek().is_authenticated {
            return;
        }
        refreshing.set(true);
        spawn(async move {
            if dms::is_feed_enabled_peek(ChatFeedType::Nip17)
                || dms::is_feed_enabled_peek(ChatFeedType::Nip04)
            {
                match dms::init_dms().await {
                    Ok(_) => {
                        run_decrypt_if_idle(decrypting, previews).await;
                    }
                    Err(e) => log::error!("Failed to refresh DMs: {e}"),
                }
            }
            if dms::is_feed_enabled_peek(ChatFeedType::Marmot) {
                let _ = marmot_store::sync_welcomes_and_messages().await;
            }
            if dms::is_feed_enabled_peek(ChatFeedType::Nip29)
                || dms::is_feed_enabled_peek(ChatFeedType::Nip28)
            {
                spaces_inbox_bridge::sync_enabled_spaces().await;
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

    let on_select_chat = use_callback(move |chosen: UnifiedChatId| {
        match &chosen {
            UnifiedChatId::Direct(pk) => {
                dms::mark_conversation_read(pk);
                if let Some((seed_text, seed_files)) =
                    crate::stores::ui::incoming_share::take_dm_seed()
                {
                    if let Some(t) = seed_text
                        && !t.trim().is_empty()
                    {
                        let existing = dms::get_dm_draft_peek(pk);
                        let combined = if existing.trim().is_empty() {
                            t
                        } else {
                            format!("{existing}\n\n{t}")
                        };
                        dms::set_dm_draft(pk, combined);
                    }
                    staged_convo_files.set(seed_files);
                } else if selected_chat.peek().as_ref() != Some(&chosen) {
                    staged_convo_files.write().clear();
                }
            }
            UnifiedChatId::Marmot(gid) if !gid.starts_with("welcome:") => {
                dms::mark_mls_group_read(gid);
            }
            UnifiedChatId::Nip29 { relay, group_id } => {
                spaces_inbox_bridge::mark_nip29_group_read(relay, group_id);
            }
            UnifiedChatId::Nip28(ch) => {
                spaces_inbox_bridge::mark_nip28_channel_read(ch);
            }
            _ => {}
        }
        selected_chat.set(Some(chosen));
        jump_to_msg.set(None);
        new_dm_mode.set(false);
    });

    let on_report_direct_chat = use_callback(move |direct_key: String| {
        if let Some(convo) = dms::get_conversation(&direct_key) {
            let peer = primary_peer_for(&convo);
            let ev_id = convo
                .messages
                .last()
                .map(|m| m.id().to_hex())
                .unwrap_or_default();
            report_target.set(Some(ReportTarget {
                event_id: ev_id,
                author_pubkey: peer,
            }));
        }
    });

    let total_unread = if auth.is_authenticated {
        dms::total_unread_count()
    } else {
        0
    };
    let pending_dm_share = crate::stores::ui::incoming_share::peek_dm_seed_tracked();

    // Header bar shared across states
    let header_bar = rsx! {
        header { class: "shrink-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    MailIcon { class: "w-5 h-5 text-blue-500 shrink-0".to_string() }
                    h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                        "{tr(\"nav.messages\")}"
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
                                title: "Mark all messages and groups as read",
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
                            onclick: move |_| refresh_all.call(()),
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
                            aria_label: "{tr(\"dms.call_history\")}",
                            title: "{tr(\"dms.call_history\")}",
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| show_call_history.set(true),
                            PhoneCallIcon { class: "w-4 h-4".to_string() }
                        }
                        Link {
                            to: Route::SettingsMessages {},
                            title: "Messaging & protocol settings",
                            aria_label: "Messaging settings",
                            class: "p-2 rounded-full border border-border/80 bg-card hover:bg-accent text-muted-foreground hover:text-foreground transition",
                            SettingsIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "{tr(\"dms.new_message\")}",
                            title: "{tr(\"dms.new_message\")}",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 transition cursor-pointer",
                            onclick: move |_| show_new_chooser.set(true),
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
    };

    let share_banner = if auth.is_authenticated
        && let Some((ref share_text, ref share_files)) = pending_dm_share
    {
        Some(rsx! {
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
                            active_bucket.set(UnifiedChatBucket::Known);
                            selected_chat.set(None);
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
        })
    } else {
        None
    };

    if !auth.is_authenticated {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background",
                {header_bar}
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center max-w-sm space-y-4",
                        div { class: "w-16 h-16 mx-auto rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                            LockIcon { class: "w-8 h-8".to_string() }
                        }
                        h2 { class: "text-xl font-bold tracking-tight text-foreground",
                            "Sign in to view messages"
                        }
                        p { class: "text-sm text-muted-foreground",
                            "Connect your Nostr account to send and receive NIP-17 encrypted direct messages, Marmot MLS chats, and joined spaces."
                        }
                        button {
                            r#type: "button",
                            class: "px-5 py-2.5 rounded-full bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold transition cursor-pointer",
                            onclick: move |_| show_login_modal.set(true),
                            "{tr(\"common.sign_in\")}"
                        }
                    }
                }
                if *show_login_modal.read() {
                    LoginModal {
                        on_close: move |_| show_login_modal.set(false),
                    }
                }
            }
        };
    }

    if !*nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background",
                {header_bar}
                ClientInitializing {}
            }
        };
    }

    if let Some(err) = error.read().as_ref() {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background",
                {header_bar}
                div { class: "p-4 max-w-lg mx-auto w-full mt-8",
                    div { class: "p-4 rounded-2xl border border-destructive/30 bg-destructive/10 text-destructive text-sm flex items-start gap-3",
                        AlertTriangleIcon { class: "w-5 h-5 shrink-0 mt-0.5".to_string() }
                        div { class: "flex-1 space-y-2",
                            p { class: "font-semibold", "Couldn't load messages" }
                            p { class: "text-xs opacity-90", "{err}" }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-destructive text-white text-xs font-semibold cursor-pointer",
                                onclick: move |_| refresh_all.call(()),
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "{tr(\"common.retry\")}"
                            }
                        }
                    }
                }
            }
        };
    }

    let enabled_feeds = dms::DM_PREFS.read().enabled_chat_feeds.clone();
    let index_entries = UNIFIED_CHAT_INDEX.read().clone();
    if *loading.read() && index_entries.is_empty() {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background",
                {header_bar}
                div { class: "flex-1 flex overflow-hidden",
                    div { class: "w-full md:w-[340px] lg:w-[380px] border-r border-border/70 p-3 space-y-3",
                        div { class: "h-9 rounded-full bg-muted animate-pulse" }
                        div { class: "grid grid-cols-3 gap-1.5",
                            for idx in 0..3 {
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
                    div { class: "hidden md:flex flex-1 items-center justify-center p-6",
                        div { class: "flex flex-col items-center gap-3 text-muted-foreground",
                            div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                                SpinnerIcon { class: "w-6 h-6 animate-spin".to_string() }
                            }
                            p { class: "text-sm font-medium", "Syncing encrypted messages…" }
                        }
                    }
                }
            }
        };
    }

    // Dynamic protocol filter chips based on `enabled_chat_feeds`
    let has_direct_feed =
        enabled_feeds.contains(&ChatFeedType::Nip17) || enabled_feeds.contains(&ChatFeedType::Nip04);
    let has_marmot_feed = enabled_feeds.contains(&ChatFeedType::Marmot);
    let has_nip29_feed = enabled_feeds.contains(&ChatFeedType::Nip29);
    let has_nip28_feed = enabled_feeds.contains(&ChatFeedType::Nip28);

    let mut available_chips: Vec<(ProtocolFilter, &'static str)> = vec![(ProtocolFilter::All, "All")];
    if has_direct_feed {
        available_chips.push((ProtocolFilter::Direct, "Direct"));
    }
    if has_marmot_feed {
        available_chips.push((ProtocolFilter::Marmot, "Marmot"));
    }
    if has_nip29_feed {
        available_chips.push((ProtocolFilter::Nip29, "Groups"));
    }
    if has_nip28_feed {
        available_chips.push((ProtocolFilter::Nip28, "Channels"));
    }
    let current_filter = {
        let cur = *protocol_filter.read();
        if available_chips.iter().any(|(f, _)| *f == cur) {
            cur
        } else {
            ProtocolFilter::All
        }
    };

    let current_bucket = *active_bucket.read();
    let search_query_trimmed = search_query.read().trim().to_string();
    let q_lower = search_query_trimmed.to_ascii_lowercase();
    let rows_store = UNIFIED_CHAT_ROWS.resolve();

    // Global decrypted full-text DM search across synced NIP-17 & decrypted
    // NIP-04 messages, kind-15 captions/filenames, and partner names/npubs.
    let dm_fulltext_hits: Vec<dms::DmMessageSearchHit> = if !search_query_trimmed.is_empty()
        && has_direct_feed
        && matches!(current_filter, ProtocolFilter::All | ProtocolFilter::Direct)
    {
        dms::search_loaded_decrypted_dms(&search_query_trimmed)
    } else {
        Vec::new()
    };
    let direct_bucket_by_convo: HashMap<String, UnifiedChatBucket> = index_entries
        .iter()
        .filter_map(|entry| match &entry.id {
            UnifiedChatId::Direct(pk) => Some((pk.to_ascii_lowercase(), entry.bucket)),
            _ => None,
        })
        .collect();
    let mut dm_hit_preview_by_convo: HashMap<String, String> = HashMap::new();
    let mut dm_message_hits: Vec<dms::DmMessageSearchHit> = Vec::new();
    for hit in dm_fulltext_hits {
        let key_lc = hit.conversation_key.to_ascii_lowercase();
        let hit_bucket = direct_bucket_by_convo
            .get(&key_lc)
            .copied()
            .unwrap_or(UnifiedChatBucket::Known);
        if hit_bucket != current_bucket {
            continue;
        }
        if hit.matched_message_body {
            dm_hit_preview_by_convo
                .entry(key_lc)
                .or_insert_with(|| hit.snippet.clone());
            if hit.message_id.is_some() && dm_message_hits.len() < 20 {
                dm_message_hits.push(hit);
            }
        } else {
            dm_hit_preview_by_convo
                .entry(key_lc)
                .or_insert_with(|| hit.snippet.clone());
        }
    }

    let mut known_count = 0usize;
    let mut known_unread = 0u32;
    let mut requests_count = 0usize;
    let mut requests_unread = 0u32;
    let mut archived_count = 0usize;
    let mut visible_ids: Vec<UnifiedChatId> = Vec::new();

    for entry in &index_entries {
        if !enabled_feeds.contains(&entry.protocol) {
            continue;
        }
        if !current_filter.matches(entry.protocol) {
            continue;
        }
        let Some(row) = rows_store.peek_entry(&entry.id) else {
            continue;
        };
        let badge = row_counts_for_badge(&row);
        match entry.bucket {
            UnifiedChatBucket::Known => {
                known_count += 1;
                known_unread = known_unread.saturating_add(badge);
            }
            UnifiedChatBucket::Requests => {
                requests_count += 1;
                requests_unread = requests_unread.saturating_add(badge);
            }
            UnifiedChatBucket::Archived => {
                archived_count += 1;
            }
        }
        if entry.bucket != current_bucket {
            continue;
        }
        if !q_lower.is_empty() {
            let title_match = row.title.to_ascii_lowercase().contains(&q_lower);
            let prev_match = row.preview.to_ascii_lowercase().contains(&q_lower);
            let direct_prev_match = match &entry.id {
                UnifiedChatId::Direct(pk) => {
                    dm_hit_preview_by_convo.contains_key(&pk.to_ascii_lowercase())
                        || previews
                            .peek()
                            .get(pk)
                            .is_some_and(|p| p.to_ascii_lowercase().contains(&q_lower))
                }
                _ => false,
            };
            let rk_match = row.room_key.to_ascii_lowercase().contains(&q_lower);
            if !(title_match || prev_match || direct_prev_match || rk_match) {
                continue;
            }
        }
        visible_ids.push(entry.id.clone());
    }

    let history_summary = dms::dm_history_summary();
    let cur_selected = selected_chat.read().clone();
    let is_new_dm = *new_dm_mode.read();
    let has_selection = is_new_dm || cur_selected.is_some();
    let detail_key = if is_new_dm {
        Some("__new_dm__".to_string())
    } else {
        cur_selected.as_ref().map(|id| id.stable_key())
    };

    let my_pk_hex = auth.pubkey.as_deref().unwrap_or_default().to_string();
    let selected_is_request = match &cur_selected {
        Some(UnifiedChatId::Direct(pk)) => dms::get_conversation(pk).is_some_and(|c| {
            !dms::is_room_archived(&c.pubkey)
                && !dms::is_request_accepted(&c.pubkey)
                && !dms::is_room_pinned(&c.pubkey)
                && !is_known_conversation_by_senders(&c, &my_pk_hex)
        }),
        _ => false,
    };

    let list_pane = rsx! {
        // Search + Buckets + Protocol filter chips
        div { class: "shrink-0 p-3 space-y-2 border-b border-border/60 bg-background/90",
            div { class: "relative flex items-center",
                SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none".to_string() }
                input {
                    r#type: "text",
                    aria_label: "Search conversations and decrypted messages",
                    placeholder: "{tr(\"dms.search_placeholder\")}",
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

            // Known | Requests | Archived tabs
            div { class: "flex items-center gap-1 overflow-x-auto scrollbar-none",
                for (bucket_val, bucket_key, label, badge_count, highlight_unread) in [
                    (
                        UnifiedChatBucket::Known,
                        "known",
                        tr("dms.known"),
                        if known_unread > 0 { known_unread as usize } else { known_count },
                        known_unread > 0,
                    ),
                    (
                        UnifiedChatBucket::Requests,
                        "requests",
                        tr("dms.requests"),
                        if requests_unread > 0 { requests_unread as usize } else { requests_count },
                        requests_unread > 0,
                    ),
                    (
                        UnifiedChatBucket::Archived,
                        "archived",
                        tr("dms.archived"),
                        archived_count,
                        false,
                    ),
                ] {
                    {
                        let active = current_bucket == bucket_val;
                        rsx! {
                            button {
                                key: "dmbucket-{bucket_key}",
                                r#type: "button",
                                class: if active {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium whitespace-nowrap transition cursor-pointer"
                                },
                                onclick: move |_| active_bucket.set(bucket_val),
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

            // Dynamic protocol filter chips (`All | Direct | Marmot` + opt-in `Groups` / `Channels`)
            if available_chips.len() > 2 {
                div { class: "flex items-center gap-1 overflow-x-auto scrollbar-none pt-0.5",
                    for (chip_val, chip_label) in available_chips {
                        {
                            let active = current_filter == chip_val;
                            rsx! {
                                button {
                                    key: "dmchip-{chip_label}",
                                    r#type: "button",
                                    class: if active {
                                        "px-2.5 py-0.5 rounded-lg bg-accent text-foreground border border-border text-[11px] font-semibold whitespace-nowrap transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-0.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent/50 text-[11px] font-medium whitespace-nowrap transition cursor-pointer"
                                    },
                                    onclick: move |_| protocol_filter.set(chip_val),
                                    "{chip_label}"
                                }
                            }
                        }
                    }
                }
            }
        }

        // Scrollable unified conversation list
        div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled",
            {
                let marmot_readiness = nostrblue_core::lifecycle::MARMOT_READINESS_STATE.read().clone();
                if has_marmot_feed && marmot_readiness.checked && marmot_readiness.needs_setup_action {
                    let missing_summary = marmot_readiness.missing_items.join(", ");
                    rsx! {
                        div { class: "mx-3 mt-2.5 p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 flex items-center justify-between gap-2 text-xs",
                            div { class: "min-w-0 flex-1 space-y-0.5",
                                p { class: "font-semibold text-foreground", "Finish Marmot Setup" }
                                p { class: "text-[11px] text-muted-foreground truncate",
                                    "Missing: {missing_summary}"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1.5 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-[11px] font-semibold shrink-0 cursor-pointer",
                                onclick: move |_| {
                                    let toast = toast;
                                    spawn(async move {
                                        match marmot_store::finish_marmot_setup().await {
                                            Ok(()) => toast.success(
                                                "Marmot setup complete".to_string(),
                                                ToastOptions::new(),
                                            ),
                                            Err(e) => toast.error(
                                                format!("Marmot setup failed: {e}"),
                                                ToastOptions::new(),
                                            ),
                                        }
                                    });
                                },
                                "Finish Setup"
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
            if enabled_feeds.is_empty() {
                div { class: "text-center py-14 px-5 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-muted-foreground flex items-center justify-center",
                        SettingsIcon { class: "w-6 h-6".to_string() }
                    }
                    h3 { class: "text-sm font-semibold text-foreground", "All inbox feeds are disabled" }
                    p { class: "text-xs text-muted-foreground max-w-[240px] mx-auto",
                        "Enable NIP-17, Marmot MLS, or spaces in Messages settings to show them here."
                    }
                    Link {
                        to: Route::SettingsMessages {},
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold",
                        "Open Messages Settings"
                    }
                }
            } else if visible_ids.is_empty() && dm_message_hits.is_empty() && !is_new_dm {
                div { class: "text-center py-14 px-5 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-muted-foreground flex items-center justify-center",
                        MailIcon { class: "w-6 h-6".to_string() }
                    }
                    h3 { class: "text-sm font-semibold text-foreground",
                        match current_bucket {
                            UnifiedChatBucket::Requests => "No message requests",
                            UnifiedChatBucket::Archived => "No archived conversations",
                            UnifiedChatBucket::Known if !q_lower.is_empty() => "No matching conversations",
                            UnifiedChatBucket::Known => "No messages yet",
                        }
                    }
                    p { class: "text-xs text-muted-foreground max-w-[230px] mx-auto",
                        match current_bucket {
                            UnifiedChatBucket::Requests => "Direct requests and incoming Marmot invitations land here for review.",
                            UnifiedChatBucket::Archived => "Archived threads stay quiet here until you unarchive them.",
                            UnifiedChatBucket::Known if !q_lower.is_empty() => "Try a different name, npub, or decrypted message text.",
                            UnifiedChatBucket::Known => "Start a NIP-17 chat or post-quantum Marmot group using the New button.",
                        }
                    }
                }
            } else {
                div { class: "divide-y divide-border/60",
                    for cid in visible_ids {
                        {
                            let stable = cid.stable_key();
                            let direct_prev = match &cid {
                                UnifiedChatId::Direct(pk) => {
                                    if !q_lower.is_empty() {
                                        dm_hit_preview_by_convo
                                            .get(&pk.to_ascii_lowercase())
                                            .cloned()
                                            .or_else(|| previews.read().get(pk).cloned())
                                    } else {
                                        previews.read().get(pk).cloned()
                                    }
                                }
                                _ => None,
                            };
                            let is_selected = cur_selected.as_ref() == Some(&cid);
                            rsx! {
                                UnifiedChatListItem {
                                    key: "{stable}",
                                    chat_id: cid,
                                    is_selected,
                                    direct_preview_override: direct_prev,
                                    on_select: on_select_chat,
                                    on_report_direct: on_report_direct_chat,
                                }
                            }
                        }
                    }
                }

                // Decrypted full-text DM message search hits
                if !dm_message_hits.is_empty() {
                    div { class: "border-t border-border/70",
                        div { class: "px-3.5 py-2 bg-muted/40 flex items-center justify-between text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                            span { "Matching Messages" }
                            span { "{dm_message_hits.len()}" }
                        }
                        div { class: "divide-y divide-border/50",
                            for hit in dm_message_hits {
                                {
                                    let convo_key = hit.conversation_key.clone();
                                    let msg_id_opt = hit.message_id;
                                    let key_id = msg_id_opt
                                        .map(|id| id.to_hex())
                                        .unwrap_or_else(|| convo_key.clone());
                                    let title = dms::CONVERSATIONS
                                        .resolve()
                                        .peek_entry(&convo_key)
                                        .map(|c| conversation_display_name(&c))
                                        .unwrap_or_else(|| format_npub_short(&convo_key));
                                    let rel_time = if hit.created_at > 0 {
                                        crate::utils::time::format_relative_time(
                                            nostr::types::Timestamp::from(hit.created_at),
                                        )
                                    } else {
                                        String::new()
                                    };
                                    let sent_by_me = !my_pk_hex.is_empty()
                                        && !hit.sender_hex.is_empty()
                                        && hit.sender_hex.eq_ignore_ascii_case(&my_pk_hex);
                                    rsx! {
                                        button {
                                            key: "dm-hit-{convo_key}-{key_id}",
                                            r#type: "button",
                                            class: "w-full px-3.5 py-2.5 text-left hover:bg-accent/60 transition cursor-pointer flex flex-col gap-0.5",
                                            onclick: move |_| {
                                                dms::mark_conversation_read(&convo_key);
                                                jump_to_msg.set(
                                                    msg_id_opt.map(|mid| (convo_key.clone(), mid)),
                                                );
                                                selected_chat.set(Some(UnifiedChatId::Direct(
                                                    convo_key.clone(),
                                                )));
                                                new_dm_mode.set(false);
                                            },
                                            div { class: "flex items-center justify-between gap-2 min-w-0",
                                                span { class: "text-xs font-semibold text-foreground truncate",
                                                    "{title}"
                                                }
                                                if !rel_time.is_empty() {
                                                    span { class: "text-[10px] text-muted-foreground shrink-0",
                                                        "{rel_time}"
                                                    }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground line-clamp-2 break-words",
                                                if sent_by_me {
                                                    span { class: "font-medium text-foreground/80", "You: " }
                                                }
                                                "{hit.snippet}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Honest history footer for Direct DMs
                if has_direct_feed {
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
    };

    let detail_pane = if is_new_dm {
        rsx! {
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
                    selected_chat.set(Some(UnifiedChatId::Direct(canonical_key)));
                    new_dm_mode.set(false);
                    new_dm_initial_text.set(None);
                    new_dm_initial_files.write().clear();
                    spawn(async move {
                        run_decrypt_if_idle(decrypting, previews).await;
                    });
                },
            }
        }
    } else if let Some(sel) = cur_selected {
        match sel {
            UnifiedChatId::Direct(pubkey) => {
                let jump_id = jump_to_msg
                    .read()
                    .as_ref()
                    .and_then(|(k, mid)| k.eq_ignore_ascii_case(&pubkey).then_some(*mid));
                rsx! {
                    ConversationView {
                        pubkey,
                        is_request: selected_is_request,
                        loading_older: *loading_older.read(),
                        staged_files: staged_convo_files,
                        initial_jump_msg_id: jump_id,
                        on_load_older: move |_| trigger_load_older.call(()),
                        on_inspect_history: move |_| show_history_modal.set(true),
                        on_back: move |_| selected_chat.set(None),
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
                }
            }
            UnifiedChatId::Marmot(gid) => {
                if let Some(wid) = gid.strip_prefix("welcome:").map(str::to_string) {
                    let welcome = MARMOT_PENDING_WELCOMES
                        .read()
                        .iter()
                        .find(|w| w.wrap_event_id.eq_ignore_ascii_case(&wid))
                        .cloned();
                    rsx! {
                        div { class: "flex-1 flex flex-col min-h-0",
                            div { class: "md:hidden shrink-0 h-11 px-3 border-b border-border/60 flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| selected_chat.set(None),
                                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                                    "Back to Messages"
                                }
                            }
                            if let Some(w) = welcome {
                                {
                                    let wid_accept = w.wrap_event_id.clone();
                                    let wid_decline = w.wrap_event_id.clone();
                                    // W2-P1-12: Unified `0xF2E1` untrusted Blossom host
                                    // consent matching `WelcomeInviteCard` — auto-trusts
                                    // ONLY user/deployment servers + accepted ReInit
                                    // predecessor endpoints, NEVER claimed group endpoints.
                                    let mut trusted_servers =
                                        crate::stores::blossom_store::get_servers();
                                    if !trusted_servers.iter().any(|s| {
                                        s.eq_ignore_ascii_case(
                                            crate::stores::blossom_store::DEFAULT_SERVER,
                                        )
                                    }) {
                                        trusted_servers.push(
                                            crate::stores::blossom_store::DEFAULT_SERVER
                                                .to_string(),
                                        );
                                    }
                                    for ep in &w.reinit_predecessor_blossom_endpoints {
                                        if !ep.trim().is_empty()
                                            && !trusted_servers
                                                .iter()
                                                .any(|s| s.eq_ignore_ascii_case(ep))
                                        {
                                            trusted_servers.push(ep.clone());
                                        }
                                    }
                                    let untrusted_hosts = if w.requires_ratchet_tree_fetch {
                                        nostrblue_protocol::marmot_types::untrusted_ratchet_tree_hosts(
                                            &w.info.ratchet_tree_urls,
                                            &trusted_servers,
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    let needs_host_consent = !untrusted_hosts.is_empty();
                                    let untrusted_hosts_label = untrusted_hosts.join(", ");
                                    let has_host_consent = *welcome_consent_hosts.read();
                                    let accept_blocked_by_consent =
                                        needs_host_consent && !has_host_consent;
                                    let inviter_name = if w.sender_pubkey_hex.is_empty() {
                                        "Unknown sender".to_string()
                                    } else {
                                        profiles::get_cached_profile_tracked(&w.sender_pubkey_hex)
                                            .map(|p| p.get_display_name())
                                            .unwrap_or_else(|| format_npub_short(&w.sender_pubkey_hex))
                                    };
                                    let inviter_trusted = !w.sender_pubkey_hex.is_empty()
                                        && crate::stores::social::wot_store::is_known_or_trusted(
                                            &w.sender_pubkey_hex,
                                        );
                                    let is_rejoin = w.is_rejoin;
                                    rsx! {
                                        div { class: "flex-1 flex items-center justify-center p-6",
                                            div { class: "max-w-md w-full rounded-2xl border border-emerald-500/30 bg-card p-6 space-y-4 text-center",
                                                div { class: "w-14 h-14 mx-auto rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                                                    ShieldIcon { class: "w-7 h-7".to_string() }
                                                }
                                                div { class: "space-y-1.5",
                                                    div { class: "flex items-center justify-center gap-1.5 flex-wrap",
                                                        span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-semibold",
                                                            LockIcon { class: "w-3 h-3".to_string() }
                                                            "Marmot MLS Invitation"
                                                        }
                                                        if is_rejoin {
                                                            span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[11px] font-semibold",
                                                                "Rejoin"
                                                            }
                                                        }
                                                    }
                                                    h2 { class: "text-lg font-bold text-foreground pt-1",
                                                        if w.group_name.trim().is_empty() { "Encrypted Group Invitation" } else { "{w.group_name}" }
                                                    }
                                                    div { class: "flex items-center justify-center gap-1.5 flex-wrap text-xs text-muted-foreground",
                                                        span { "Invited by {inviter_name}" }
                                                        if inviter_trusted {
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
                                                    if !w.info.group_description.trim().is_empty() {
                                                        p { class: "text-xs text-muted-foreground line-clamp-3",
                                                            "{w.info.group_description}"
                                                        }
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "Media and link previews stay blocked until you accept this invitation."
                                                    }
                                                }
                                                if needs_host_consent {
                                                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 space-y-2 text-left",
                                                        div { class: "flex items-start gap-2 text-xs text-amber-700 dark:text-amber-300",
                                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                            p { class: "leading-snug",
                                                                "Joining this group requires downloading its encrypted key tree from an untrusted server: "
                                                                span { class: "font-mono font-semibold", "{untrusted_hosts_label}" }
                                                                ". Connecting reveals your IP address to that host."
                                                            }
                                                        }
                                                        label { class: "flex items-start gap-2 text-[11px] text-foreground cursor-pointer select-none",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: has_host_consent,
                                                                class: "mt-0.5 rounded border-border accent-primary cursor-pointer",
                                                                onchange: move |e| welcome_consent_hosts.set(e.checked()),
                                                            }
                                                            span { "I trust fetching the external key tree from the server(s) above" }
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center justify-center gap-2 pt-2",
                                                    button {
                                                        r#type: "button",
                                                        disabled: *welcome_busy.read() || accept_blocked_by_consent,
                                                        class: "px-4 py-2 rounded-full bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            if *welcome_busy.peek()
                                                                || (needs_host_consent
                                                                    && !*welcome_consent_hosts.peek())
                                                            {
                                                                return;
                                                            }
                                                            let wid_c = wid_accept.clone();
                                                            let consented = *welcome_consent_hosts.peek();
                                                            let toast_c = toast;
                                                            welcome_busy.set(true);
                                                            spawn(async move {
                                                                let res = if let Some(port) =
                                                                    nostrblue_core::lifecycle::marmot_ui_port()
                                                                {
                                                                    port.accept_welcome(wid_c, consented).await
                                                                } else {
                                                                    marmot_store::accept_welcome_with_consent(
                                                                        &wid_c,
                                                                        consented,
                                                                    )
                                                                    .await
                                                                };
                                                                match res {
                                                                    Ok(
                                                                        nostrblue_core::lifecycle::MarmotAcceptWelcomeOutcome::Joined(
                                                                            summary,
                                                                        ),
                                                                    ) => {
                                                                        active_bucket.set(UnifiedChatBucket::Known);
                                                                        selected_chat.set(Some(UnifiedChatId::Marmot(
                                                                            summary.mls_group_id_hex.to_ascii_lowercase(),
                                                                        )));
                                                                        toast_c.success(
                                                                            format!(
                                                                                "Joined {}",
                                                                                if summary.name.is_empty() {
                                                                                    "encrypted chat"
                                                                                } else {
                                                                                    &summary.name
                                                                                }
                                                                            ),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                    Ok(
                                                                        nostrblue_core::lifecycle::MarmotAcceptWelcomeOutcome::RejoinOfferCreated {
                                                                            ..
                                                                        },
                                                                    ) => {
                                                                        toast_c.info(
                                                                            "Verified rejoin offer for an active group — tap Accept & Join again to confirm replacing your local branch."
                                                                                .to_string(),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                    Err(e) => {
                                                                        toast_c.error(
                                                                            format!("Couldn't join group: {e}"),
                                                                            ToastOptions::new(),
                                                                        );
                                                                    }
                                                                }
                                                                welcome_busy.set(false);
                                                            });
                                                        },
                                                        if *welcome_busy.read() { "Joining…" } else { "Accept & Join" }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *welcome_busy.read(),
                                                        class: "px-4 py-2 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                        onclick: move |_| {
                                                            if *welcome_busy.peek() {
                                                                return;
                                                            }
                                                            marmot_store::dismiss_welcome(&wid_decline);
                                                            selected_chat.set(None);
                                                        },
                                                        "Decline"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "flex-1 flex items-center justify-center p-6 text-xs text-muted-foreground",
                                    "This invitation is no longer pending."
                                }
                            }
                        }
                    }
                } else {
                    let gid_link = gid.clone();
                    rsx! {
                        div { class: "flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden",
                            div { class: "md:hidden shrink-0 h-10 px-3 border-b border-border/60 bg-background/90 flex items-center justify-between gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| selected_chat.set(None),
                                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                                    "Messages"
                                }
                                Link {
                                    to: Route::MarmotGroup { group_id: gid_link },
                                    class: "inline-flex items-center gap-1 text-[11px] font-semibold text-emerald-600 dark:text-emerald-400 hover:underline",
                                    "Open in /marmot"
                                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                            crate::routes::marmot_split::MarmotChatEmbedded {
                                group_id: gid,
                            }
                        }
                    }
                }
            }
            UnifiedChatId::Nip29 { relay, group_id } => rsx! {
                div { class: "flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden",
                    div { class: "md:hidden shrink-0 h-10 px-3 border-b border-border/60 bg-background/90 flex items-center justify-between gap-2",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| selected_chat.set(None),
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            "Messages"
                        }
                        Link {
                            to: Route::Groups {},
                            class: "inline-flex items-center gap-1 text-[11px] font-semibold text-sky-600 dark:text-sky-400 hover:underline",
                            "Open /groups"
                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                    crate::routes::social_spaces_split::GroupWorkspaceEmbedded {
                        relay_url: relay,
                        group_id,
                    }
                }
            },
            UnifiedChatId::Nip29Relay { relay } => {
                let relay_groups = spaces_inbox_bridge::groups_for_relay_tracked(&relay);
                let host = relay
                    .strip_prefix("wss://")
                    .or_else(|| relay.strip_prefix("ws://"))
                    .unwrap_or(&relay)
                    .to_string();
                rsx! {
                    div { class: "flex-1 flex flex-col min-h-0 overflow-hidden",
                        div { class: "shrink-0 h-[52px] px-4 border-b border-border/70 flex items-center justify-between gap-2",
                            div { class: "flex items-center gap-2 min-w-0",
                                button {
                                    r#type: "button",
                                    class: "md:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground cursor-pointer",
                                    onclick: move |_| selected_chat.set(None),
                                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                                }
                                LayersIcon { class: "w-4 h-4 text-sky-500 shrink-0".to_string() }
                                h2 { class: "text-sm font-bold text-foreground truncate", "{host}" }
                            }
                            Link {
                                to: Route::Groups {},
                                class: "text-xs font-medium text-primary hover:underline shrink-0",
                                "Browse /groups →"
                            }
                        }
                        div { class: "flex-1 overflow-y-auto p-3 space-y-2 scrollbar-minimal",
                            for grp in relay_groups {
                                {
                                    let r_url = grp.relay_url.clone();
                                    let gid = grp.group_id.clone();
                                    rsx! {
                                        button {
                                            key: "relgrp-{r_url}-{gid}",
                                            r#type: "button",
                                            class: "w-full text-left p-3 rounded-2xl border border-border bg-card hover:bg-accent/60 transition flex items-center justify-between gap-3 cursor-pointer",
                                            onclick: move |_| {
                                                spaces_inbox_bridge::mark_nip29_group_read(&r_url, &gid);
                                                selected_chat.set(Some(UnifiedChatId::Nip29 {
                                                    relay: r_url.clone(),
                                                    group_id: gid.clone(),
                                                }));
                                            },
                                            div { class: "flex items-center gap-3 min-w-0",
                                                div { class: "w-9 h-9 rounded-full bg-sky-500/12 text-sky-500 flex items-center justify-center shrink-0",
                                                    UsersIcon { class: "w-4 h-4".to_string() }
                                                }
                                                div { class: "min-w-0",
                                                    p { class: "text-sm font-semibold text-foreground truncate", "{grp.name}" }
                                                    p { class: "text-xs text-muted-foreground truncate", "{grp.last_preview}" }
                                                }
                                            }
                                            if grp.unread_count > 0 {
                                                span { class: "px-2 py-0.5 rounded-full bg-sky-500 text-white text-[10px] font-bold shrink-0",
                                                    "{grp.unread_count}"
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
            UnifiedChatId::Nip28(channel_id) => rsx! {
                div { class: "flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden",
                    div { class: "md:hidden shrink-0 h-10 px-3 border-b border-border/60 bg-background/90 flex items-center justify-between gap-2",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer",
                            onclick: move |_| selected_chat.set(None),
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            "Messages"
                        }
                        Link {
                            to: Route::Chats {},
                            class: "inline-flex items-center gap-1 text-[11px] font-semibold text-indigo-600 dark:text-indigo-400 hover:underline",
                            "Open /chats"
                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                    crate::routes::social_spaces_split::ChatWorkspaceEmbedded {
                        channel_id,
                    }
                }
            },
        }
    } else {
        rsx! {}
    };

    let empty_detail = rsx! {
        div { class: "text-center max-w-xs space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                MessageCircleIcon { class: "w-7 h-7".to_string() }
            }
            p { class: "text-sm font-semibold text-foreground",
                "Select a conversation"
            }
            p { class: "text-xs text-muted-foreground",
                "Choose a NIP-17 DM, Marmot MLS encrypted chat, or joined space from the list — or tap New to start one."
            }
        }
    };

    rsx! {
        ChatListDetailShell {
            has_selection,
            detail_key,
            header: Some(header_bar),
            banner: share_banner,
            list_pane,
            detail_pane,
            empty_detail: Some(empty_detail),
        }

        if *show_new_chooser.read() {
            NewConversationSheet {
                on_start_nip17: move |_| {
                    active_bucket.set(UnifiedChatBucket::Known);
                    if let Some((seed_text, seed_files)) =
                        crate::stores::ui::incoming_share::take_dm_seed()
                    {
                        new_dm_initial_text.set(seed_text);
                        new_dm_initial_files.set(seed_files);
                    } else {
                        new_dm_initial_text.set(None);
                        new_dm_initial_files.set(Vec::new());
                    }
                    selected_chat.set(None);
                    new_dm_mode.set(true);
                },
                on_close: move |_| show_new_chooser.set(false),
            }
        }

        if *show_history_modal.read() {
            DmHistoryStatusModal {
                on_retry_sync: move |_| {
                    show_history_modal.set(false);
                    refresh_all.call(());
                },
                on_close: move |_| show_history_modal.set(false),
            }
        }

        if *show_call_history.read() {
            CallHistorySheet {
                on_close: move |_| show_call_history.set(false),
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
