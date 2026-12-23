use crate::components::chat_message_text::{
    aggregate_reaction_counts, ChatMessageText, QUICK_REACTIONS,
};
use crate::components::modal::ModalSize;
use crate::components::{ClientInitializing, LoginModal, Modal, SensitiveContent};
use crate::routes::Route;
use crate::stores::dms::{ConversationsStoreStoreExt, LastDmSyncStoreStoreExt};
use crate::stores::{auth_store, dms, nostr_client, profiles};
use crate::utils::nip36;
use crate::utils::time;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use std::collections::HashMap;
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;
use crate::hooks::{use_file_picker, use_stale_guard::use_stale_guard, FilePicked, FileSpec};

const DM_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};
#[cfg(feature = "web")]
#[wasm_bindgen(inline_js = r#"
export function scroll_dms_to_bottom(elementId) {
    const element = document.getElementById(elementId);
    if (element) {
        element.scrollTop = element.scrollHeight;
    }
}

export function is_dms_scrolled_near_bottom(elementId, threshold) {
    const element = document.getElementById(elementId);
    if (!element) return true;
    const scrollTop = element.scrollTop;
    const scrollHeight = element.scrollHeight;
    const clientHeight = element.clientHeight;
    return scrollHeight - scrollTop - clientHeight < threshold;
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = "scroll_dms_to_bottom")]
    fn scroll_dms_to_bottom(element_id: &str);
    #[wasm_bindgen(js_name = "is_dms_scrolled_near_bottom")]
    fn is_dms_scrolled_near_bottom(element_id: &str, threshold: f64) -> bool;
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
        // Abort if the auth session changed (e.g. user logged out)
        if auth_store::AUTH_STATE.peek().pubkey != session_pubkey {
            log::info!("Auth session changed, aborting DM preview decryption");
            return;
        }
        let pubkey = conversation.pubkey.clone();
        if let Some(last_msg) = conversation.messages.last() {
            match dms::decrypt_dm(last_msg).await {
                Ok(content) => {
                    let preview = if content.chars().count() > 50 {
                        let truncated: String = content.chars().take(50).collect();
                        format!("{}...", truncated)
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
            previews.write().insert(pubkey, "No messages".to_string());
        }
    }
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
    let mut active_tab = use_signal(|| "known");
    let mut previews = use_signal(HashMap::<String, String>::new);
    let mut decrypting = use_signal(|| false);
    let mut show_login_modal = use_signal(|| false);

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
        let is_mls = *active_tab.read() == "mls";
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

    // Initial load gate: if the background watcher has not yet populated DMs,
    // fetch once relays are ready; otherwise immediately decrypt previews from
    // the already-synced store.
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
                && dms::DM_LAST_READ.peek().is_empty() {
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

    // Refresh sidebar previews whenever live background sync adds or updates
    // conversations while `/dms` is mounted.
    let convo_revision: usize = {
        let store = dms::CONVERSATIONS.resolve();
        let data = store.data();
        let map = data.read();
        map.values().map(|c| c.messages.len()).sum::<usize>() + map.len()
    };
    use_effect(use_reactive(
        &convo_revision,
        move |rev| {
            if rev == 0 || !auth_store::AUTH_STATE.peek().is_authenticated {
                return;
            }
            spawn(async move {
                run_decrypt_if_idle(decrypting, previews).await;
            });
        },
    ));

    let refresh_dms = move |_| {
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
    };
    let total_unread = if auth.is_authenticated {
        dms::total_unread_count()
    } else {
        0
    };
    rsx! {
        div { class: "h-screen flex flex-col overflow-hidden",
            div { class: "shrink-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between gap-2",
                    h2 { class: "text-xl font-bold", "✉️ Messages" }
                    if auth.is_authenticated {
                        div { class: "flex items-center gap-2",
                            if total_unread > 0 {
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 border border-border hover:bg-accent rounded-lg text-xs sm:text-sm transition",
                                    onclick: move |_| dms::mark_all_conversations_read(),
                                    "Mark all read"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 border border-border hover:bg-accent rounded-lg text-sm transition disabled:opacity-50",
                                disabled: *refreshing.read(),
                                onclick: refresh_dms,
                                if *refreshing.read() {
                                    "↻ Refreshing..."
                                } else {
                                    "↻ Refresh"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 bg-blue-500 hover:bg-blue-600 text-white rounded-lg text-sm transition",
                                onclick: move |_| {
                                    active_tab.set("known");
                                    new_dm_mode.set(true);
                                    selected_conversation.set(None);
                                },
                                "+ New DM"
                            }
                        }
                    }
                }
            }
            if !auth.is_authenticated {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center max-w-sm",
                        div { class: "text-6xl mb-4", "🔐" }
                        h3 { class: "text-xl font-semibold mb-2", "Sign in to view messages" }
                        p { class: "text-muted-foreground mb-6",
                            "Connect your account to send and receive encrypted messages"
                        }
                        button {
                            r#type: "button",
                            class: "px-5 py-2.5 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition cursor-pointer",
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
            } else {
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "p-4",
                        div { class: "p-4 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg",
                            "❌ {err}"
                        }
                    }
                } else if *loading.read() {
                    div { class: "flex items-center justify-center p-12",
                        div { class: "text-center",
                            div { class: "animate-spin text-4xl mb-3", "✉️" }
                            p { class: "text-muted-foreground", "Loading messages..." }
                        }
                    }
                } else {
                    {
                        let current_tab = *active_tab.read();
                        let has_active_pane = *new_dm_mode.read()
                            || (current_tab != "mls" && selected_conversation.read().is_some())
                            || (current_tab == "mls" && selected_mls_group.read().is_some());
                        let sidebar_visibility = if has_active_pane {
                            "hidden sm:block sm:w-80 border-r border-border overflow-y-auto shrink-0 scrollbar-hide"
                        } else {
                            "w-full sm:w-80 border-r border-border overflow-y-auto shrink-0 scrollbar-hide"
                        };
                        let detail_visibility = if has_active_pane {
                            "flex-1 flex flex-col overflow-hidden min-w-0"
                        } else {
                            "hidden sm:flex flex-1 flex-col overflow-hidden min-w-0"
                        };
                        rsx! {
                            div { class: "flex-1 flex overflow-hidden h-full",
                                div { class: "{sidebar_visibility}",
                                    {
                                        let _wot_version = *crate::stores::social::wot_store::WOT_VERSION.read();
                                        let all_conversations = dms::get_conversations_sorted();
                                        let my_pk_hex = auth.pubkey.as_deref().unwrap_or_default();
                                        let is_known_convo = |c: &dms::Conversation| -> bool {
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
                                        };
                                        let (known_convos, request_convos): (Vec<_>, Vec<_>) =
                                            all_conversations.into_iter().partition(is_known_convo);
                                        let known_count = known_convos.len();
                                        let requests_count = request_convos.len();
                                        let mls_count =
                                            crate::stores::social::marmot_store::MARMOT_GROUPS.read().len()
                                                + crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
                                                    .read()
                                                    .len();
                                        let showing_requests = current_tab == "requests";
                                        let showing_mls = current_tab == "mls";
                                        let conversations = if showing_requests {
                                            request_convos
                                        } else {
                                            known_convos
                                        };
                                        rsx! {
                                            div { class: "flex border-b border-border bg-background/80 sticky top-0 z-10",
                                                button {
                                                    r#type: "button",
                                                    class: if current_tab == "known" {
                                                        "flex-1 py-2.5 text-xs font-semibold border-b-2 border-primary text-foreground"
                                                    } else {
                                                        "flex-1 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground"
                                                    },
                                                    onclick: move |_| active_tab.set("known"),
                                                    "Known ({known_count})"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if showing_requests {
                                                        "flex-1 py-2.5 text-xs font-semibold border-b-2 border-primary text-foreground"
                                                    } else {
                                                        "flex-1 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground"
                                                    },
                                                    onclick: move |_| active_tab.set("requests"),
                                                    "Requests ({requests_count})"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if showing_mls {
                                                        "flex-1 py-2.5 text-xs font-semibold border-b-2 border-primary text-foreground"
                                                    } else {
                                                        "flex-1 py-2.5 text-xs font-medium text-muted-foreground hover:text-foreground"
                                                    },
                                                    onclick: move |_| {
                                                        active_tab.set("mls");
                                                        new_dm_mode.set(false);
                                                        spawn(async move {
                                                            let _ = crate::stores::social::marmot_store::sync_welcomes_and_messages().await;
                                                        });
                                                    },
                                                    "MLS ({mls_count})"
                                                }
                                            }
                                            if showing_mls {
                                                crate::components::marmot_groups_panel::MarmotGroupsSidebar {
                                                    selected_group_id: selected_mls_group,
                                                }
                                            } else if conversations.is_empty() && !*new_dm_mode.read() {
                                                div { class: "text-center py-12 px-4",
                                                    div { class: "text-6xl mb-4", "📭" }
                                                    h3 { class: "text-lg font-semibold mb-2",
                                                        if showing_requests { "No message requests" } else { "No messages yet" }
                                                    }
                                                    p { class: "text-sm text-muted-foreground",
                                                        if showing_requests {
                                                            "Messages from accounts outside your Web of Trust appear here."
                                                        } else {
                                                            "Start a conversation by clicking '+ New DM'"
                                                        }
                                                    }
                                                }
                                            } else {
                                                div { class: "divide-y divide-border",
                                                    for conversation in conversations {
                                                        {
                                                            let conv_pubkey = conversation.pubkey.clone();
                                                            let preview = previews.read().get(&conv_pubkey).cloned().unwrap_or_else(|| "Decrypting...".to_string());
                                                            rsx! {
                                                                ConversationListItem {
                                                                    key: "{conv_pubkey}",
                                                                    conversation: conversation.clone(),
                                                                    selected: selected_conversation.read().as_ref() == Some(&conversation.pubkey),
                                                                    preview,
                                                                    on_select: move |pk: String| {
                                                                        log::info!("Selected conversation: {}", pk);
                                                                        dms::mark_conversation_read(&pk);
                                                                        selected_conversation.set(Some(pk));
                                                                        new_dm_mode.set(false);
                                                                    },
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                if *dms::DM_HAS_MORE_HISTORY.read() {
                                                    div { class: "p-3 border-t border-border",
                                                        button {
                                                            r#type: "button",
                                                            class: "w-full py-2 px-3 rounded-lg bg-muted hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-50",
                                                            disabled: *loading_older.read(),
                                                            onclick: move |_| {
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
                                                            },
                                                            if *loading_older.read() {
                                                                "Loading older messages..."
                                                            } else {
                                                                "Load older messages"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div { class: "{detail_visibility}",
                                    if current_tab == "mls" {
                                        if let Some(gid) = selected_mls_group.read().as_ref() {
                                            crate::components::marmot_groups_panel::MarmotGroupChatView {
                                                key: "{gid}",
                                                mls_group_id_hex: gid.clone(),
                                                on_back: move |_| selected_mls_group.set(None),
                                            }
                                        } else {
                                            div { class: "flex-1 flex items-center justify-center",
                                                div { class: "text-center text-muted-foreground max-w-xs px-4",
                                                    div { class: "text-5xl mb-3", "🔐" }
                                                    p { class: "text-sm font-medium text-foreground mb-1",
                                                        "Marmot MLS Encrypted Groups"
                                                    }
                                                    p { class: "text-xs",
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
                                            on_back: move |_| selected_conversation.set(None),
                                            on_preview_update: move |(k, text): (String, String)| {
                                                let preview = if text.chars().count() > 50 {
                                                    let truncated: String = text.chars().take(50).collect();
                                                    format!("{truncated}...")
                                                } else {
                                                    text
                                                };
                                                previews.write().insert(k, preview);
                                            },
                                        }
                                    } else {
                                        div { class: "flex-1 flex items-center justify-center",
                                            div { class: "text-center text-muted-foreground",
                                                div { class: "text-6xl mb-4", "💬" }
                                                p { "Select a conversation to start messaging" }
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
fn ConversationListItem(
    conversation: dms::Conversation,
    selected: bool,
    preview: String,
    on_select: EventHandler<String>,
) -> Element {
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut group_names = use_signal(Vec::<String>::new);
    let is_group = conversation.is_group();
    let primary_peer = conversation
        .participants
        .first()
        .cloned()
        .unwrap_or_else(|| conversation.pubkey.clone());
    let pubkey = primary_peer.clone();
    let group_peers = conversation.participants.clone();
    use_effect(move || {
        if is_group {
            let peers: Vec<String> = group_peers.iter().take(3).cloned().collect();
            spawn(async move {
                let mut names = Vec::with_capacity(peers.len());
                for pk in peers {
                    let name = profiles::fetch_profile(pk.clone())
                        .await
                        .ok()
                        .map(|p| p.get_display_name())
                        .unwrap_or_else(|| truncate_pubkey(&pk));
                    names.push(name);
                }
                group_names.set(names);
            });
            return;
        }
        let pk = pubkey.clone();
        spawn(async move {
            match profiles::fetch_profile(pk).await {
                Ok(p) => profile.set(Some(p)),
                Err(e) => log::error!("Failed to fetch profile: {}", e),
            }
        });
    });
    let display_name = if is_group {
        conversation.subject.clone().unwrap_or_else(|| {
            let names = group_names.read();
            if names.is_empty() {
                format!("Group ({} people)", conversation.participants.len() + 1)
            } else if conversation.participants.len() > names.len() {
                format!(
                    "{} +{}",
                    names.join(", "),
                    conversation.participants.len() - names.len()
                )
            } else {
                names.join(", ")
            }
        })
    } else {
        profile
            .read()
            .as_ref()
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| truncate_pubkey(&primary_peer))
    };
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            nostrblue_protocol::identicon::identicon_data_url(&conversation.pubkey)
        });
    let time_ago = conversation
        .messages
        .last()
        .map(|m| time::format_relative_time(m.created_at()))
        .unwrap_or_else(|| "".to_string());
    let bg_class = if selected {
        "bg-accent"
    } else {
        "hover:bg-accent/50"
    };
    rsx! {
        div {
            class: "p-4 cursor-pointer transition {bg_class}",
            onclick: move |_| on_select.call(conversation.pubkey.clone()),
            div { class: "flex items-center gap-3",
                img {
                    src: "{avatar_url}",
                    alt: "{display_name}",
                    class: "w-12 h-12 rounded-full object-cover shrink-0",
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center justify-between gap-2 mb-1",
                        p { class: "font-semibold text-sm truncate", "{display_name}" }
                        if !time_ago.is_empty() {
                            span { class: "text-xs text-muted-foreground shrink-0", "{time_ago}" }
                        }
                    }
                    p { class: "text-sm text-muted-foreground truncate", "{preview}" }
                }
                if conversation.unread_count > 0 {
                    div { class: "w-6 h-6 bg-blue-500 rounded-full flex items-center justify-center text-white text-xs font-bold shrink-0",
                        "{conversation.unread_count}"
                    }
                }
            }
        }
    }
}
#[component]
fn ConversationView(
    pubkey: String,
    #[props(default = None)] on_back: Option<EventHandler<()>>,
    #[props(default = None)] on_preview_update: Option<EventHandler<(String, String)>>,
) -> Element {
    let mut reply_to = use_signal(|| Option::<(nostr::event::EventId, String)>::None);
    let mut editing_subject = use_signal(|| false);
    let mut subject_draft = use_signal(String::new);
    let mut delivery_modal_record = use_signal(|| Option::<dms::DmDeliveryRecord>::None);
    let mut decrypt_loading = use_signal(|| true);
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut missing_inbox_peers = use_signal(Vec::<String>::new);
    let messages_container_id = use_signal(|| format!("messages-{}", uuid::Uuid::new_v4()));
    let mut send_feedback = use_signal(|| Option::<(bool, String)>::None);
    let decrypt_guard = use_stale_guard();
    let profile_guard = use_stale_guard();
    let inbox_guard = use_stale_guard();
    let mut is_first_load = use_signal(|| true);
    let mut visible_msg_limit = use_signal(|| 80usize);
    let pubkey_for_effect = pubkey.clone();
    let pubkey_for_display = pubkey.clone();
    let pubkey_for_recheck = pubkey.clone();
    let is_group = pubkey.contains(',');
    let pubkey_for_profile = pubkey.clone();
    let pubkey_for_inbox_check = pubkey.clone();
    use_effect(use_reactive(&pubkey_for_inbox_check, move |pk| {
        let stamp = inbox_guard.bump();
        missing_inbox_peers.set(Vec::new());
        dms::mark_conversation_read(&pk);
        spawn(async move {
            let missing = dms::check_recipients_missing_inbox_relays(&pk).await;
            if inbox_guard.is_stale(stamp) {
                return;
            }
            missing_inbox_peers.set(missing);
        });
    }));
    use_effect(use_reactive(&pubkey_for_profile, move |pk| {
        let stamp = profile_guard.bump();
        if pk.contains(',') {
            profile.set(None);
            return;
        }
        profile.set(profiles::get_cached_profile(&pk));
        spawn(async move {
            match profiles::fetch_profile(pk).await {
                Ok(p) => {
                    if !profile_guard.is_stale(stamp) {
                        profile.set(Some(p));
                    }
                }
                Err(e) => log::error!("Failed to fetch profile: {}", e),
            }
        });
    }));
    // Initial decryption: read messages from CONVERSATIONS, decrypt
    // them once, and merge into DECRYPTED_BY_PARTNER (preserving any live
    // messages delivered while decryption was in flight). Guarded by
    // StaleGuard so rapid conversation switches never commit stale results.
    use_effect(use_reactive(&pubkey_for_effect, move |pk| {
        let stamp = decrypt_guard.bump();
        visible_msg_limit.set(80);
        is_first_load.set(true);
        reply_to.set(None);
        editing_subject.set(false);
        decrypt_loading.set(true);
        spawn(async move {
            log::info!("Loading conversation for: {}", pk);
            if let Some(conversation) = dms::get_conversation(&pk) {
                log::info!(
                    "Found {} messages in conversation",
                    conversation.messages.len()
                );
                let mut decrypted = Vec::new();
                for msg in conversation.messages {
                    if decrypt_guard.is_stale(stamp) {
                        return;
                    }
                    if msg.is_expired() {
                        continue;
                    }
                    match dms::decrypt_dm(&msg).await {
                        Ok(content) => {
                            log::debug!("Decrypted DM message ({} bytes)", content.len());
                            decrypted.push((msg, content));
                        }
                        Err(e) => {
                            log::error!("Failed to decrypt message: {}", e);
                            decrypted.push((msg, "[Failed to decrypt]".to_string()));
                        }
                    }
                }
                if decrypt_guard.is_stale(stamp) {
                    return;
                }
                log::info!("Decrypted {} messages", decrypted.len());
                dms::merge_decrypted_for_partner(pk.clone(), decrypted);
            } else {
                log::warn!("No conversation found for: {}", pk);
            }
            if !decrypt_guard.is_stale(stamp) {
                decrypt_loading.set(false);
            }
        });
    }));
    // O(1) per-partner subscription via GlobalEntityStore so live arrivals in
    // other conversations never re-render this thread.
    let pubkey_for_memo = pubkey.clone();
    let partner_messages = use_memo(use_reactive(&pubkey_for_memo, move |pk| {
        dms::get_decrypted_for_partner_tracked(&pk)
    }));
    use_effect(move || {
        let msg_count = partner_messages.read().len();
        let container_id = messages_container_id.read().clone();
        let loading = *decrypt_loading.read();
        if loading || msg_count == 0 {
            return;
        }
        spawn(async move {
            crate::platform::timer::sleep_ms(50).await;
            #[cfg(feature = "web")]
            {
                if *is_first_load.peek() {
                    scroll_dms_to_bottom(&container_id);
                    is_first_load.set(false);
                } else if is_dms_scrolled_near_bottom(&container_id, 100.0) {
                    scroll_dms_to_bottom(&container_id);
                }
            }
            #[cfg(not(feature = "web"))]
            {
                if *is_first_load.peek() {
                    let script = format!(
                        "(() => {{ const el = document.getElementById({}); if (el) {{ el.scrollTop = el.scrollHeight; }} return true; }})()",
                        serde_json::to_string(&container_id).unwrap_or_else(|_| "\"\"".to_string())
                    );
                    let _ = document::eval(&script).await;
                    is_first_load.set(false);
                }
            }
        });
    });
    let convo_snapshot = dms::get_conversation(&pubkey_for_display);
    let subject_for_composer = convo_snapshot.as_ref().and_then(|c| c.subject.clone());
    let display_name = if is_group {
        convo_snapshot
            .as_ref()
            .and_then(|c| c.subject.clone())
            .unwrap_or_else(|| {
                let n = convo_snapshot
                    .as_ref()
                    .map(|c| c.participants.len() + 1)
                    .unwrap_or(2);
                format!("Group ({n} people)")
            })
    } else {
        profile
            .read()
            .as_ref()
            .map(|p| p.get_display_name())
            .unwrap_or_else(|| truncate_pubkey(&pubkey_for_display))
    };
    let avatar_url = profile
        .read()
        .as_ref()
        .map(|p| p.get_avatar_url())
        .unwrap_or_else(|| {
            nostrblue_protocol::identicon::identicon_data_url(&pubkey_for_display)
        });
    let nip05 = profile.read().as_ref().and_then(|p| p.nip05.clone());
    let peer_reports = if !is_group {
        crate::stores::social::wot_store::follow_reports_for_pubkey(&pubkey_for_display)
    } else {
        Vec::new()
    };
    let missing_peers = missing_inbox_peers.read().clone();
    let container_id = messages_container_id.read().clone();
    rsx! {
        div { class: "flex-1 flex flex-col overflow-hidden h-full",
            div { class: "shrink-0 p-4 border-b border-border flex items-center gap-3",
                if let Some(back) = on_back {
                    button {
                        r#type: "button",
                        aria_label: "Back to conversations",
                        class: "sm:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition shrink-0",
                        onclick: move |_| back.call(()),
                        "←"
                    }
                }
                img {
                    src: "{avatar_url}",
                    alt: "{display_name}",
                    class: "w-10 h-10 rounded-full object-cover shrink-0",
                }
                div { class: "flex-1 min-w-0",
                    if is_group && *editing_subject.read() {
                        div { class: "flex items-center gap-1.5",
                            input {
                                r#type: "text",
                                class: "px-2 py-1 text-sm rounded border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-blue-500 min-w-0 flex-1",
                                placeholder: "Group name…",
                                value: "{subject_draft}",
                                oninput: move |e| subject_draft.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-2 py-1 text-xs rounded bg-blue-500 text-white font-medium disabled:opacity-50",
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
                                class: "px-2 py-1 text-xs rounded border border-border text-muted-foreground",
                                onclick: move |_| editing_subject.set(false),
                                "Cancel"
                            }
                        }
                    } else {
                        div { class: "flex items-center gap-1.5",
                            h3 { class: "font-semibold truncate", "{display_name}" }
                            if is_group {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground px-1 rounded",
                                    title: "Edit group name (NIP-14 subject)",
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
                                    "✏️"
                                }
                            }
                        }
                    }
                    if let Some(nip05_id) = nip05 {
                        p { class: "text-xs text-muted-foreground truncate", "{nip05_id}" }
                    }
                    if !is_group {
                        Link {
                            to: Route::AddressViewer { address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey) },
                            class: "text-xs text-blue-500 hover:underline",
                            "View profile"
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground", "NIP-17 encrypted group chat" }
                    }
                }
            }
            if !peer_reports.is_empty() {
                div { class: "shrink-0 px-4 py-2 bg-amber-500/10 border-b border-amber-500/20 text-amber-700 dark:text-amber-300 text-xs flex items-center gap-2",
                    span { "⚠️" }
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
            div {
                id: "{container_id}",
                class: "flex-1 overflow-y-auto overflow-x-hidden p-4 space-y-4 min-w-0 scrollbar-hide",
                if *decrypt_loading.read() {
                    div { class: "flex items-center justify-center p-8",
                        p { class: "text-muted-foreground", "Decrypting messages..." }
                    }
                } else if partner_messages.read().is_empty() {
                    div { class: "flex items-center justify-center p-8",
                        p { class: "text-muted-foreground text-center",
                            "No messages yet. Start the conversation!"
                        }
                    }
                } else {
                    {
                        let all_msgs = partner_messages.read();
                        let msg_lookup: HashMap<nostr::event::EventId, String> = all_msgs
                            .iter()
                            .map(|(m, c)| (m.id(), c.clone()))
                            .collect();
                        let (visible_range, hidden_earlier) =
                            crate::hooks::compute_chat_tail_window(all_msgs.len(), *visible_msg_limit.read());
                        let my_pubkey = auth_store::get_pubkey().unwrap_or_default();
                        rsx! {
                            if hidden_earlier > 0 {
                                div { class: "py-2 flex justify-center",
                                    button {
                                        class: "px-3 py-1.5 text-xs font-medium rounded-full border border-border bg-card hover:bg-accent transition text-muted-foreground hover:text-foreground",
                                        onclick: move |_| visible_msg_limit.with_mut(|n| *n = n.saturating_add(80)),
                                        "Show {hidden_earlier} earlier messages"
                                    }
                                }
                            }
                            for (msg , content) in all_msgs[visible_range].iter() {
                                {
                                    let is_mine = msg.sender().to_string() == my_pubkey;
                                    let sender_pubkey = msg.sender().to_string();
                                    let enc_type = msg.encryption_type().to_string();
                                    let content_warning = nip36::get_content_warning(msg.tags());
                                    let attachment = msg.encrypted_file_attachment();
                                    let reply_to_preview = msg.reply_to_id().map(|id| {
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
                                    let msg_id = msg.id();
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
                                    let delivery_rec = if is_mine {
                                        use crate::stores::entity_store::EntityStoreExt;
                                        dms::DM_DELIVERY_STATUS.resolve().get_tracked(&msg_id)
                                    } else {
                                        None
                                    };
                                    let reply_snippet_src = content.clone();
                                    rsx! {
                                        div { key: "{msg_id}", class: "nb-virtual-item",
                                            crate::components::CardErrorBoundary {
                                                MessageBubble {
                                                    content: content.clone(),
                                                    is_mine,
                                                    our_pubkey: my_pubkey.clone(),
                                                    timestamp: msg.created_at(),
                                                    sender_pubkey,
                                                    encryption_type: enc_type,
                                                    content_warning,
                                                    encrypted_attachment: attachment,
                                                    reply_to_preview,
                                                    reactions: reactions_for_msg,
                                                    delivery: delivery_rec.clone(),
                                                    on_reply: move |_| {
                                                        let snippet: String = reply_snippet_src.chars().take(80).collect();
                                                        reply_to.set(Some((msg_id, snippet)));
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
            if !missing_peers.is_empty() {
                div { class: "mx-4 mb-2 p-3 rounded-lg bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs flex items-center justify-between gap-2",
                    p {
                        if is_group {
                            "⚠️ {missing_peers.len()} participant(s) have not published NIP-17 inbox relays (kind 10050) and will not receive encrypted group messages."
                        } else {
                            "⚠️ This recipient has not published NIP-17 inbox relays (kind 10050). Ask them to configure DM relays in their Nostr client to receive private messages."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "shrink-0 px-2.5 py-1 rounded border border-amber-500/40 hover:bg-amber-500/15 font-medium transition",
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
        }
    }
}

/// Isolated DM composer child component so keystrokes in `message_input`
/// never re-render `ConversationView`'s decrypted message list.
#[component]
fn DmComposer(
    pubkey: String,
    subject: Option<String>,
    mut reply_to: Signal<Option<(nostr::event::EventId, String)>>,
    mut send_feedback: Signal<Option<(bool, String)>>,
    #[props(default = None)] on_preview_update: Option<EventHandler<(String, String)>>,
) -> Element {
    let mut message_input = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let uploading_media = use_signal(|| false);
    let media_picker = use_file_picker();
    let mut expiration_secs = use_signal(|| Option::<u64>::None);
    let feedback_version = use_stale_guard();
    let pubkey_for_send = pubkey.clone();
    let pubkey_for_input = pubkey.clone();
    let pubkey_for_media = pubkey.clone();

    let mut do_send = move |recipient: String| {
        let content = message_input.peek().clone();
        if content.trim().is_empty() {
            return;
        }
        sending.set(true);
        send_feedback.set(None);
        let preview_cb = on_preview_update;
        let recipient_for_preview = recipient.clone();
        let content_for_preview = content.clone();
        let active_reply = reply_to.peek().as_ref().map(|(id, _)| *id);
        let active_ttl = *expiration_secs.peek();
        let current_subject = dms::get_conversation(&recipient).and_then(|c| c.subject);
        spawn(async move {
            match dms::send_dm_full(recipient, content, active_reply, current_subject, active_ttl)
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
                    } else if result.has_failures() {
                        message_input.set(String::new());
                        reply_to.set(None);
                        if let Some(cb) = preview_cb {
                            cb.call((recipient_for_preview, content_for_preview));
                        }
                        log::info!("Message sent successfully");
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
                    } else {
                        message_input.set(String::new());
                        reply_to.set(None);
                        if let Some(cb) = preview_cb {
                            cb.call((recipient_for_preview, content_for_preview));
                        }
                        log::info!("Message sent successfully");
                    }
                }
                Err(e) => {
                    sending.set(false);
                    log::error!("Failed to send message: {}", e);
                    let current_version = feedback_version.bump();
                    send_feedback.set(Some((false, format!("Error: {}", e))));
                    crate::platform::timer::sleep_ms(5000).await;
                    if !feedback_version.is_stale(current_version) {
                        send_feedback.set(None);
                    }
                }
            }
        });
    };
    let send_message = move |_| {
        do_send(pubkey_for_send.clone());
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
    let ttl_label = match current_ttl {
        Some(3600) => "⏱ 1h",
        Some(86400) => "⏱ 24h",
        Some(604800) => "⏱ 7d",
        _ => "⏱",
    };

    rsx! {
        if let Some((is_success, message)) = send_feedback.read().clone() {
            div { class: if is_success { "mx-4 mb-2 p-3 rounded-lg bg-yellow-500/10 border border-yellow-500/20 text-yellow-600 dark:text-yellow-400 text-sm flex items-center gap-2" } else { "mx-4 mb-2 p-3 rounded-lg bg-red-500/10 border border-red-500/20 text-red-600 dark:text-red-400 text-sm flex items-center gap-2" },
                span { "{message}" }
                button {
                    class: "ml-auto text-current opacity-60 hover:opacity-100",
                    onclick: move |_| send_feedback.set(None),
                    "×"
                }
            }
        }
        if let Some((_, ref snippet)) = *reply_to.read() {
            div { class: "mx-4 mb-1.5 px-3 py-1.5 rounded-lg bg-muted/60 border-l-2 border-blue-500 text-xs flex items-center justify-between gap-2",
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
        div { class: "shrink-0 p-4 border-t border-border",
            div { class: "flex gap-2 items-center",
                input {
                    id: "{media_picker.input_id()}",
                    class: "hidden",
                    r#type: "file",
                    accept: "{DM_ATTACHMENT_SPEC.accept}",
                    onchange: move |_| media_picker.take_input(DM_ATTACHMENT_SPEC, on_media_picked.clone()),
                }
                button {
                    r#type: "button",
                    class: "p-2.5 border border-border hover:bg-accent rounded-lg text-muted-foreground hover:text-foreground transition disabled:opacity-50 shrink-0",
                    disabled: *sending.read() || *uploading_media.read(),
                    title: "Send encrypted attachment (NIP-17)",
                    aria_label: "Send encrypted attachment",
                    onclick: move |_| media_picker.pick(DM_ATTACHMENT_SPEC, on_media_picked_btn.clone()),
                    if *uploading_media.read() {
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                    } else {
                        crate::components::icons::FileIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    r#type: "button",
                    class: if current_ttl.is_some() {
                        "px-2 py-2 border border-blue-500/50 bg-blue-500/10 text-blue-600 dark:text-blue-400 rounded-lg text-xs font-medium transition shrink-0"
                    } else {
                        "px-2 py-2 border border-border hover:bg-accent text-muted-foreground hover:text-foreground rounded-lg text-xs transition shrink-0"
                    },
                    title: "Disappearing message timer (NIP-40 expiration)",
                    onclick: move |_| {
                        let next = match *expiration_secs.read() {
                            None => Some(3600),
                            Some(3600) => Some(86400),
                            Some(86400) => Some(604800),
                            _ => None,
                        };
                        expiration_secs.set(next);
                    },
                    "{ttl_label}"
                }
                input {
                    r#type: "text",
                    class: "flex-1 px-4 py-2 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                    placeholder: if *uploading_media.read() { "Encrypting & uploading attachment..." } else { "Type a message..." },
                    disabled: *uploading_media.read(),
                    value: "{message_input.read()}",
                    oninput: move |evt| message_input.set(evt.value().clone()),
                    onkeydown: move |evt| {
                        if evt.key() == Key::Enter && !evt.modifiers().shift() {
                            do_send(pubkey_for_input.clone());
                        }
                    },
                }
                button {
                    class: "px-6 py-2 bg-blue-500 hover:bg-blue-600 disabled:bg-gray-400 text-white rounded-lg font-medium transition",
                    disabled: *sending.read() || *uploading_media.read() || message_input.read().trim().is_empty(),
                    onclick: send_message,
                    if *sending.read() {
                        "Sending..."
                    } else {
                        "Send"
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
                        p { class: "text-xs font-medium", "Confirmed Relays (OK)" }
                        ul { class: "text-xs text-green-600 dark:text-green-400 space-y-0.5 max-h-32 overflow-y-auto",
                            for r in record.accepted_relays.iter() {
                                li { key: "{r}", class: "truncate", "✓ {r}" }
                            }
                        }
                    }
                }
                div { class: "space-y-1",
                    p { class: "text-xs font-medium", "Target NIP-17 Inbox Relays (kind 10050)" }
                    if record.relays.is_empty() {
                        p { class: "text-xs text-muted-foreground", "None" }
                    } else {
                        ul { class: "text-xs text-muted-foreground space-y-0.5 max-h-40 overflow-y-auto",
                            for r in record.relays.iter() {
                                li { key: "{r}", class: "truncate", "• {r}" }
                            }
                        }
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
    #[props(default = String::new())] our_pubkey: String,
    timestamp: nostr::types::time::Timestamp,
    sender_pubkey: String,
    #[props(default = "NIP-17".to_string())] encryption_type: String,
    #[props(default = None)] content_warning: Option<Option<String>>,
    #[props(default = None)] encrypted_attachment: Option<nostrblue_protocol::nip17_media::Nip17FileAttachment>,
    #[props(default = None)] reply_to_preview: Option<String>,
    #[props(default = Vec::new())] reactions: Vec<(String, String)>,
    #[props(default = None)] delivery: Option<dms::DmDeliveryRecord>,
    #[props(default = None)] on_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_inspect_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_retry_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_react: Option<EventHandler<String>>,
) -> Element {
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut decrypted_media_url = use_signal(|| None::<String>);
    let mut media_decrypt_err = use_signal(|| None::<String>);
    let mut media_loading = use_signal(|| false);
    let mut show_react_picker = use_signal(|| false);
    let sender_pk = sender_pubkey.clone();
    let sender_pk_for_avatar = sender_pubkey.clone();
    use_effect(move || {
        if !is_mine {
            let pk = sender_pk.clone();
            spawn(async move {
                match profiles::fetch_profile(pk).await {
                    Ok(p) => profile.set(Some(p)),
                    Err(e) => log::error!("Failed to fetch profile: {}", e),
                }
            });
        }
    });
    let avatar_url = if is_mine {
        if let Some(my_pubkey) = auth_store::get_pubkey() {
            profiles::get_cached_profile_tracked(&my_pubkey)
                .map(|p| p.get_avatar_url())
                .unwrap_or_else(|| {
                    nostrblue_protocol::identicon::identicon_data_url(&my_pubkey)
                })
        } else {
            String::new()
        }
    } else {
        profile
            .read()
            .as_ref()
            .map(|p| p.get_avatar_url())
            .unwrap_or_else(|| {
                nostrblue_protocol::identicon::identicon_data_url(&sender_pk_for_avatar)
            })
    };
    let time_ago = time::format_relative_time(timestamp);
    let alignment = if is_mine {
        "flex-row-reverse"
    } else {
        "flex-row"
    };
    let bg_color = if is_mine {
        "bg-blue-500 text-white"
    } else {
        "bg-accent"
    };
    let items_align = if is_mine { "items-end" } else { "items-start" };
    let (badge_class, badge_icon) = match encryption_type.as_str() {
        "NIP-04" => ("text-orange-500 dark:text-orange-400", "⚠️"),
        "NIP-17" => ("text-blue-500 dark:text-blue-400", "🔒"),
        _ => ("text-muted-foreground", ""),
    };
    rsx! {
        div { class: "flex gap-3 mb-4 min-w-0 {alignment}",
            img {
                src: "{avatar_url}",
                alt: "Avatar",
                class: "w-8 h-8 rounded-full object-cover shrink-0",
            }
            div { class: "flex flex-col gap-1 max-w-[70%] min-w-0 overflow-hidden {items_align}",
                {
                    let message_content = rsx! {
                        div { class: "{bg_color} rounded-2xl px-4 py-2 overflow-hidden",
                            if let Some(ref reply_preview) = reply_to_preview {
                                p { class: "text-[11px] opacity-80 mb-1 border-l-2 border-current/40 pl-2 truncate",
                                    "↩ {reply_preview}"
                                }
                            }
                            if let Some(ref att) = encrypted_attachment {
                                if let Some(ref data_url) = *decrypted_media_url.read() {
                                    if att.file_type.starts_with("image/") {
                                        img {
                                            src: "{data_url}",
                                            alt: "Encrypted image",
                                            class: "max-w-full max-h-72 rounded-lg object-contain",
                                        }
                                    } else if att.file_type.starts_with("audio/") {
                                        audio { src: "{data_url}", controls: true, class: "max-w-full" }
                                    } else if att.file_type.starts_with("video/") {
                                        video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-lg" }
                                    } else {
                                        a {
                                            href: "{data_url}",
                                            download: "attachment",
                                            class: "underline text-sm",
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
                                                        class: "w-48 h-32 rounded-lg object-cover blur-xs opacity-80",
                                                    }
                                                }
                                                button {
                                                    class: "px-3 py-1.5 rounded-lg bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start",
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
                                                        "Decrypting..."
                                                    } else {
                                                        "🔒 Decrypt {att.file_type}"
                                                    }
                                                }
                                                if let Some(ref err) = *media_decrypt_err.read() {
                                                    p { class: "text-xs text-red-200", "{err}" }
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
                {
                    let agg_reactions = aggregate_reaction_counts(&reactions, &our_pubkey);
                    rsx! {
                        if !agg_reactions.is_empty() || (encryption_type == "NIP-17" && (on_react.is_some() || on_reply.is_some())) {
                            div { class: "flex flex-wrap items-center gap-1 px-2",
                                for (emoji, count, mine) in agg_reactions {
                                    {
                                        let emoji_for_click = emoji.clone();
                                        let pill_class = if mine {
                                            "text-xs px-1.5 py-0.5 rounded-full bg-blue-500/15 border border-blue-500/40 text-blue-600 dark:text-blue-400 transition"
                                        } else {
                                            "text-xs px-1.5 py-0.5 rounded-full bg-muted border border-border hover:bg-accent transition"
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
                                                if count > 1 {
                                                    "{emoji} {count}"
                                                } else {
                                                    "{emoji}"
                                                }
                                            }
                                        }
                                    }
                                }
                                if encryption_type == "NIP-17" {
                                    if let Some(reply_handler) = on_reply {
                                        button {
                                            r#type: "button",
                                            class: "text-xs px-1.5 py-0.5 rounded-full text-muted-foreground hover:bg-muted transition",
                                            title: "Reply",
                                            onclick: move |_| reply_handler.call(()),
                                            "↩"
                                        }
                                    }
                                    if let Some(react_handler) = on_react {
                                        button {
                                            r#type: "button",
                                            class: "text-xs px-1.5 py-0.5 rounded-full text-muted-foreground hover:bg-muted transition",
                                            title: "Add reaction",
                                            onclick: move |_| {
                                                let next = !*show_react_picker.read();
                                                show_react_picker.set(next);
                                            },
                                            "☺+"
                                        }
                                        if *show_react_picker.read() {
                                            div { class: "flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-background border border-border shadow-xs",
                                                for q in QUICK_REACTIONS.iter() {
                                                    {
                                                        let emoji_str = (*q).to_string();
                                                        rsx! {
                                                            button {
                                                                key: "qr-{q}",
                                                                r#type: "button",
                                                                class: "text-xs px-1 hover:scale-110 transition",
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
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 px-2",
                    span { class: "text-xs text-muted-foreground", "{time_ago}" }
                    span {
                        class: "text-xs {badge_class}",
                        title: "{encryption_type}",
                        "{badge_icon}"
                    }
                    if let Some(ref rec) = delivery {
                        match &rec.status {
                            dms::DmDeliveryStatus::Sending => rsx! {
                                span { class: "text-xs text-muted-foreground", title: "Sending…", "⏳" }
                            },
                            dms::DmDeliveryStatus::Sent { relay_count } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-blue-500 hover:underline",
                                    title: "Delivered to {relay_count} inbox relay(s) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    "✓✓"
                                }
                            },
                            dms::DmDeliveryStatus::Partial { ok, total } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-amber-500 hover:underline",
                                    title: "Partial delivery ({ok}/{total}) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    "✓ {ok}/{total}"
                                }
                            },
                            dms::DmDeliveryStatus::Failed(err) => rsx! {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-red-500 hover:underline font-medium",
                                    title: "{err}",
                                    onclick: move |_| {
                                        if let Some(h) = on_retry_delivery {
                                            h.call(());
                                        }
                                    },
                                    "⚠️ Retry"
                                }
                            },
                        }
                    }
                }
            }
        }
    }
}
#[component]
fn NewDMComposer(on_cancel: EventHandler<()>, on_send: EventHandler<String>) -> Element {
    let mut recipient_input = use_signal(String::new);
    let mut subject_input = use_signal(String::new);
    let mut message_input = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let is_multi_recipient = recipient_input.read().contains(',');
    let send_message = move |_| {
        let raw_recipient = recipient_input.read().clone();
        let content = message_input.read().clone();
        let subject = subject_input
            .read()
            .trim()
            .to_string();
        let subject_opt = (!subject.is_empty()).then_some(subject);
        if raw_recipient.trim().is_empty() || content.trim().is_empty() {
            error.set(Some("Please enter both recipient and message".to_string()));
            return;
        }
        let my_pk = auth_store::get_pubkey();
        let (canonical_key, _) =
            match dms::canonical_conversation_key(&raw_recipient, my_pk.as_deref()) {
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
                Ok(_) => {
                    on_send.call(canonical_key);
                }
                Err(e) => {
                    error.set(Some(e));
                    sending.set(false);
                }
            }
        });
    };
    rsx! {
        div { class: "flex-1 flex flex-col p-4",
            div { class: "mb-4 flex items-center gap-2",
                button {
                    r#type: "button",
                    aria_label: "Back to conversations",
                    class: "sm:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition shrink-0",
                    onclick: move |_| on_cancel.call(()),
                    "←"
                }
                div {
                    h3 { class: "text-lg font-semibold mb-1", "New Direct Message" }
                    p { class: "text-sm text-muted-foreground",
                        "Enter one or more recipient public keys (npub or hex, comma-separated for a NIP-17 group DM)"
                    }
                }
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "mb-4 p-3 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg text-sm",
                    "{err}"
                }
            }
            div { class: "space-y-4",
                div {
                    label { class: "block text-sm font-medium mb-2", "Recipient(s)" }
                    input {
                        r#type: "text",
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                        placeholder: "npub1... or hex (comma-separated for group)",
                        value: "{recipient_input.read()}",
                        oninput: move |evt| recipient_input.set(evt.value().clone()),
                    }
                }
                if is_multi_recipient {
                    div {
                        label { class: "block text-sm font-medium mb-2", "Group Subject (optional)" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-2 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            placeholder: "e.g. Project Discussion",
                            value: "{subject_input.read()}",
                            oninput: move |evt| subject_input.set(evt.value().clone()),
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Message" }
                    textarea {
                        class: "w-full px-4 py-2 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500 resize-none",
                        rows: "6",
                        placeholder: "Type your message...",
                        value: "{message_input.read()}",
                        oninput: move |evt| message_input.set(evt.value().clone()),
                    }
                }
                div { class: "flex gap-2",
                    button {
                        class: "flex-1 px-4 py-2 border border-border rounded-lg hover:bg-accent transition",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                    button {
                        class: "flex-1 px-4 py-2 bg-blue-500 hover:bg-blue-600 disabled:bg-gray-400 text-white rounded-lg font-medium transition",
                        disabled: *sending.read(),
                        onclick: send_message,
                        if *sending.read() {
                            "Sending..."
                        } else {
                            "Send Message"
                        }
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
