//! Manage Close Friends modal (`Modal` from `crates/ui`).
//!
//! Displays the user's private encrypted Close Friends list (`N / 60`), per-friend
//! NIP-17 inbox / NIP-65 read-relay reachability badges, searchable suggestions
//! from followed contacts, and direct `npub1...` / hex pubkey addition.

use std::collections::HashMap;

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use nostrblue_protocol::close_friends::MAX_CLOSE_FRIENDS;
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};

use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, LockIcon, PlusIcon, SearchIcon, StarFilledIcon, XIcon,
};
use crate::components::UserAvatar;
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::stores::close_friends_store::list::{
    add_member, check_friend_reachability, ensure_close_friends_loaded, remove_member,
    FriendReachability,
};
use crate::stores::close_friends_store::{
    CloseFriendsSyncState, CLOSE_FRIENDS_MEMBERS, CLOSE_FRIENDS_SYNC_STATE,
};
use crate::stores::ui::back_navigation::CLOSE_FRIENDS_MODAL_OPEN;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::truncate_pubkey;

#[component]
pub fn CloseFriendsModal(show: Signal<bool>) -> Element {
    let mut show_sig = show;
    let toast = consume_toast();
    let follows_stale = use_stale_guard();
    let reachability_stale = use_stale_guard();

    let mut search_query = use_signal(String::new);
    let mut following_pks = use_signal(Vec::<String>::new);
    let mut reachability_map = use_signal(HashMap::<String, FriendReachability>::new);
    let mut loading_follows = use_signal(|| false);

    // Sync global Android back-button flag and hydrate Close Friends + follows on open.
    use_effect(move || {
        let is_open = *show_sig.read();
        *CLOSE_FRIENDS_MODAL_OPEN.write() = is_open;
        if !is_open {
            follows_stale.bump();
            loading_follows.set(false);
            return;
        }
        let generation = follows_stale.bump();
        spawn(async move {
            let _ = ensure_close_friends_loaded().await;
            if follows_stale.is_stale(generation) {
                return;
            }
            if let Some(me) = auth_store::get_pubkey() {
                loading_follows.set(true);
                if let Ok(contacts) = nostr_client::fetch_contacts(me).await
                    && !follows_stale.is_stale(generation)
                {
                    // Prefetch profiles for fast search & display.
                    let preview: Vec<String> = contacts.iter().take(120).cloned().collect();
                    crate::stores::profiles::prefetch_profiles(preview).await;
                    if !follows_stale.is_stale(generation) {
                        following_pks.set(contacts);
                    }
                }
                if !follows_stale.is_stale(generation) {
                    loading_follows.set(false);
                }
            }
        });
    });

    // Probe inbox/read relay reachability for current Close Friends members.
    use_effect(move || {
        let is_open = *show_sig.read();
        let members = CLOSE_FRIENDS_MEMBERS.read().clone();
        if !is_open || members.is_empty() {
            reachability_stale.bump();
            return;
        }
        let generation = reachability_stale.bump();
        spawn(async move {
            for pk in members {
                if reachability_stale.is_stale(generation) {
                    return;
                }
                if reachability_map.peek().contains_key(&pk) {
                    continue;
                }
                let status = check_friend_reachability(&pk).await;
                if reachability_stale.is_stale(generation) {
                    return;
                }
                reachability_map.write().insert(pk, status);
            }
        });
    });

    // Clean up back-navigation flag on unmount.
    use_drop(move || {
        *CLOSE_FRIENDS_MODAL_OPEN.write() = false;
    });

    let members = CLOSE_FRIENDS_MEMBERS.read().clone();
    let sync_state = CLOSE_FRIENDS_SYNC_STATE.read().clone();
    let query_trimmed = search_query.read().trim().to_string();
    let query_lower = query_trimmed.to_ascii_lowercase();

    // Direct npub / hex match if user pastes a pubkey into search.
    let direct_pk_candidate = if !query_trimmed.is_empty() {
        PublicKey::parse(&query_trimmed)
            .ok()
            .map(|pk| pk.to_hex())
            .filter(|hex| {
                auth_store::get_pubkey()
                    .as_deref()
                    .is_none_or(|me| !me.eq_ignore_ascii_case(hex))
                    && !members.iter().any(|m| m.eq_ignore_ascii_case(hex))
            })
    } else {
        None
    };

    // Filtered suggestions from followed contacts (not already in Close Friends).
    let suggestions: Vec<String> = following_pks
        .read()
        .iter()
        .filter(|pk| !members.iter().any(|m| m.eq_ignore_ascii_case(pk)))
        .filter(|pk| {
            if query_lower.is_empty() {
                return true;
            }
            if pk.to_ascii_lowercase().contains(&query_lower) {
                return true;
            }
            if let Some(p) = profiles::get_profile(pk) {
                let name_hit = p
                    .display_name
                    .as_deref()
                    .or(p.name.as_deref())
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
                let nip05_hit = p
                    .nip05
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
                name_hit || nip05_hit
            } else {
                false
            }
        })
        .take(40)
        .cloned()
        .collect();

    let count = members.len();
    let at_cap = count >= MAX_CLOSE_FRIENDS;

    rsx! {
        Modal {
            open: show_sig,
            on_close: move |_| show_sig.set(false),
            title: Some("Close Friends".to_string()),
            size: Some(ModalSize::Md),
            anchor: ModalAnchor::Top,
            ModalBody {
                div { class: "space-y-4",
                // Emerald privacy explainer banner
                div { class: "flex items-start gap-3 p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/25",
                    div { class: "w-8 h-8 rounded-full bg-emerald-500 text-white flex items-center justify-center shrink-0 mt-0.5",
                        StarFilledIcon { class: "w-4 h-4".to_string() }
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-center justify-between gap-2",
                            p { class: "text-sm font-semibold text-foreground",
                                "Private Circle"
                            }
                            span { class: "text-xs font-medium px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 tabular-nums",
                                "{count} / {MAX_CLOSE_FRIENDS}"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5 leading-relaxed",
                            "Photos and stories shared to Close Friends are end-to-end encrypted before upload and delivered only to people on this list. Your list itself stays encrypted."
                        }
                    }
                }

                // Search or paste npub
                div { class: "relative",
                    div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                        SearchIcon { class: "w-4 h-4".to_string() }
                    }
                    input {
                        r#type: "text",
                        value: "{search_query}",
                        placeholder: "Search follows or paste npub / hex...",
                        class: "w-full pl-9 pr-8 py-2 bg-muted/60 border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-emerald-500/50",
                        oninput: move |e| search_query.set(e.value()),
                    }
                    if !query_trimmed.is_empty() {
                        button {
                            r#type: "button",
                            class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                            aria_label: "Clear search",
                            onclick: move |_| search_query.set(String::new()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }

                // Direct pasted npub candidate
                if let Some(pk) = direct_pk_candidate {
                    div { class: "space-y-1.5",
                        p { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                            "Add by pubkey"
                        }
                        CloseFriendCandidateRow {
                            pubkey: pk,
                            disabled: at_cap,
                            on_add: move |target: String| {
                                match add_member(&target) {
                                    Ok(()) => search_query.set(String::new()),
                                    Err(e) => toast.error(e, ToastOptions::new()),
                                }
                            },
                        }
                    }
                }

                // Current Close Friends list
                div { class: "space-y-2",
                    div { class: "flex items-center justify-between",
                        p { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wide",
                            "In your circle ({count})"
                        }
                        if matches!(sync_state, CloseFriendsSyncState::Loading) {
                            span { class: "text-xs text-muted-foreground", "Syncing..." }
                        }
                    }
                    if members.is_empty() {
                        div { class: "py-6 px-4 text-center rounded-xl border border-dashed border-border text-sm text-muted-foreground",
                            "No one in Close Friends yet. Add trusted people below to share private moments."
                        }
                    } else {
                        div { class: "space-y-1.5 max-h-56 overflow-y-auto scrollbar-styled pr-1",
                            for pk in members.iter() {
                                CloseFriendMemberRow {
                                    key: "{pk}",
                                    pubkey: pk.clone(),
                                    reachability: reachability_map.read().get(pk).cloned(),
                                    on_remove: move |target: String| {
                                        remove_member(&target);
                                    },
                                }
                            }
                        }
                    }
                }

                // Suggestions from follows
                div { class: "space-y-2",
                    p { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wide",
                        if query_trimmed.is_empty() {
                            "From people you follow"
                        } else {
                            "Matching follows"
                        }
                    }
                    if *loading_follows.read() && suggestions.is_empty() {
                        p { class: "text-xs text-muted-foreground py-3 text-center",
                            "Loading your follow list..."
                        }
                    } else if suggestions.is_empty() {
                        p { class: "text-xs text-muted-foreground py-3 text-center",
                            if query_trimmed.is_empty() {
                                "Follow people or paste an npub above to add them."
                            } else {
                                "No matching follows found."
                            }
                        }
                    } else {
                        div { class: "space-y-1 max-h-56 overflow-y-auto scrollbar-styled pr-1",
                            for pk in suggestions.iter() {
                                CloseFriendCandidateRow {
                                    key: "{pk}",
                                    pubkey: pk.clone(),
                                    disabled: at_cap,
                                    on_add: move |target: String| {
                                        if let Err(e) = add_member(&target) {
                                            toast.error(e, ToastOptions::new());
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
                }
            }
            ModalFooter {
                div { class: "flex items-center justify-between w-full gap-3",
                    span { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground",
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                        "Changes auto-save encrypted"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:opacity-90 transition cursor-pointer",
                        onclick: move |_| show_sig.set(false),
                        "Done"
                    }
                }
            }
        }
    }
}

#[component]
fn CloseFriendMemberRow(
    pubkey: String,
    reachability: Option<FriendReachability>,
    on_remove: EventHandler<String>,
) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let picture = meta.read().as_ref().and_then(|m| m.picture.clone());
    let pk_remove = pubkey.clone();

    rsx! {
        div { class: "flex items-center justify-between gap-2.5 p-2 rounded-xl bg-muted/40 hover:bg-muted/70 transition",
            div { class: "flex items-center gap-2.5 min-w-0",
                UserAvatar {
                    picture,
                    name: name.clone(),
                    class: "w-9 h-9 rounded-full".to_string(),
                    author_pubkey: Some(pubkey.clone()),
                }
                div { class: "min-w-0",
                    p { class: "text-sm font-medium truncate", "{name}" }
                    match reachability {
                        Some(FriendReachability::InboxRelays(n)) => rsx! {
                            span { class: "inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400",
                                CheckIcon { class: "w-3 h-3".to_string() }
                                "Encrypted inbox ({n})"
                            }
                        },
                        Some(FriendReachability::ReadRelaysFallback(n)) => rsx! {
                            span { class: "inline-flex items-center gap-1 text-[11px] text-amber-600 dark:text-amber-400",
                                LockIcon { class: "w-3 h-3".to_string() }
                                "Read relay fallback ({n})"
                            }
                        },
                        Some(FriendReachability::Unreachable) => rsx! {
                            span {
                                class: "inline-flex items-center gap-1 text-[11px] text-destructive",
                                title: "This user has not published DM inbox or NIP-65 read relays and will be skipped when delivering private posts.",
                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                "No inbox relays"
                            }
                        },
                        None => rsx! {
                            span { class: "text-[11px] text-muted-foreground", "Checking relays..." }
                        },
                    }
                }
            }
            button {
                r#type: "button",
                class: "px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition shrink-0 cursor-pointer",
                onclick: move |_| on_remove.call(pk_remove.clone()),
                "Remove"
            }
        }
    }
}

#[component]
fn CloseFriendCandidateRow(
    pubkey: String,
    disabled: bool,
    on_add: EventHandler<String>,
) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let nip05 = meta.read().as_ref().and_then(|m| m.nip05.clone());
    let picture = meta.read().as_ref().and_then(|m| m.picture.clone());
    let pk_add = pubkey.clone();

    rsx! {
        div { class: "flex items-center justify-between gap-2.5 p-2 rounded-xl hover:bg-muted/60 transition",
            div { class: "flex items-center gap-2.5 min-w-0",
                UserAvatar {
                    picture,
                    name: name.clone(),
                    class: "w-9 h-9 rounded-full".to_string(),
                    author_pubkey: Some(pubkey.clone()),
                }
                div { class: "min-w-0",
                    p { class: "text-sm font-medium truncate", "{name}" }
                    if let Some(handle) = nip05.filter(|s| !s.trim().is_empty()) {
                        p { class: "text-xs text-muted-foreground truncate", "{handle}" }
                    }
                }
            }
            button {
                r#type: "button",
                disabled,
                class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/25 disabled:opacity-40 transition shrink-0 cursor-pointer",
                onclick: move |_| on_add.call(pk_add.clone()),
                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                "Add"
            }
        }
    }
}
