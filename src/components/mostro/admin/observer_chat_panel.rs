//! Read-only Shared-Key Chat Observer panel for Mostro dispute mediation.
//!
//! Allows an assigned solver to inspect the buyer↔seller trade chat transcript
//! (kind-14 + legacy kind-1059) and encrypted Blossom attachments whenever one
//! of the parties consents and shares their trade's ECDH `SharedKey` hex.
//! Explicitly zeroizes imported key strings when cleared, on dispute change,
//! and on unmount.

use crate::components::{ChatFlavor, EncryptedChat};
use crate::stores::mostro::chat_log::{decode_chat_content, ChatMsg};
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_mostro::observer::{
    decode_observer_chat_event, observer_chat_filter, parse_observer_shared_key,
    zeroize_secret_string,
};
use std::collections::HashSet;

#[derive(Props, Clone, PartialEq)]
pub struct ObserverChatPanelProps {
    pub dispute_id: String,
    pub buyer_pubkey: Option<String>,
    pub seller_pubkey: Option<String>,
    pub relays: Vec<String>,
    /// Shared keys detected automatically in Buyer/Seller dispute chats: `(source_label, hex_key)`.
    pub detected_keys: Vec<(String, String)>,
}

#[component]
pub fn ObserverChatPanel(props: ObserverChatPanelProps) -> Element {
    let mut key_input = use_signal(String::new);
    let mut active_key_hex = use_signal(|| Option::<String>::None);
    let mut messages = use_signal(Vec::<ChatMsg>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut seen_ids = use_signal(HashSet::<EventId>::new);
    let mut last_dispute_id = use_signal(|| props.dispute_id.clone());

    // Zeroize & reset on dispute navigation (via reactive effect, never in render body).
    let prop_dispute_id = props.dispute_id.clone();
    use_effect(use_reactive!(|prop_dispute_id| {
        if *last_dispute_id.peek() != prop_dispute_id {
            last_dispute_id.set(prop_dispute_id);
            {
                let mut input_guard = key_input.write();
                zeroize_secret_string(&mut input_guard);
            }
            {
                let mut active_guard = active_key_hex.write();
                if let Some(ref mut s) = *active_guard {
                    zeroize_secret_string(s);
                }
                *active_guard = None;
            }
            messages.set(Vec::new());
            seen_ids.write().clear();
            error.set(None);
            loading.set(false);
        }
    }));

    // Zeroize secret material on unmount.
    use_drop(move || {
        let mut input_guard = key_input.write();
        zeroize_secret_string(&mut input_guard);
        drop(input_guard);
        let mut active_guard = active_key_hex.write();
        if let Some(ref mut s) = *active_guard {
            zeroize_secret_string(s);
        }
        *active_guard = None;
    });

    let allowed_signers: Vec<PublicKey> = [props.buyer_pubkey.as_deref(), props.seller_pubkey.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|hex| PublicKey::from_hex(hex).ok())
        .collect();

    let active_shared = active_key_hex
        .read()
        .as_deref()
        .and_then(|h| parse_observer_shared_key(h).ok());

    // One-shot backfill (kind 14 + legacy kind 1059) whenever an observer key is loaded.
    {
        let key_opt = active_key_hex.read().clone();
        let relays = props.relays.clone();
        let signers = allowed_signers.clone();
        let buyer_pk = props.buyer_pubkey.clone();
        use_effect(use_reactive!(|key_opt| {
            let Some(hex_key) = key_opt else {
                return;
            };
            let Ok(shared) = parse_observer_shared_key(&hex_key) else {
                return;
            };
            let relays = relays.clone();
            let signers = signers.clone();
            let buyer_pk = buyer_pk.clone();
            loading.set(true);
            error.set(None);
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    loading.set(false);
                    return;
                };
                let mut filters = Vec::new();
                if let Ok(f14) = observer_chat_filter(&shared) {
                    filters.push(f14.limit(200));
                }
                filters.push(nostrblue_mostro::chat::chat_filter_legacy(&shared).limit(200));
                let targets: Vec<_> = relays
                    .iter()
                    .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                    .map(|url| (url, filters.clone()))
                    .collect();
                let target = if targets.is_empty() {
                    crate::stores::nostr_client::FetchTarget::Auto(filters)
                } else {
                    crate::stores::nostr_client::FetchTarget::Targeted(targets)
                };
                if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
                    &client,
                    target,
                    crate::stores::nostr_client::FetchProfile::Std,
                )
                .await
                {
                    let mut decoded_msgs: Vec<ChatMsg> = Vec::new();
                    for ev in events.into_iter() {
                        if seen_ids.peek().contains(&ev.id) {
                            continue;
                        }
                        if let Ok(chat_msg) =
                            decode_observer_chat_event(&shared, &signers, &ev).await
                        {
                            seen_ids.write().insert(ev.id);
                            let sender_hex = chat_msg.sender.to_hex();
                            let (text, attachments) = decode_chat_content(&chat_msg.content);
                            let role_prefix = if buyer_pk
                                .as_deref()
                                .is_some_and(|b| b.eq_ignore_ascii_case(&sender_hex))
                            {
                                "[Buyer] "
                            } else {
                                "[Seller] "
                            };
                            decoded_msgs.push(ChatMsg {
                                content: format!("{role_prefix}{text}"),
                                sender_hex,
                                is_me: false,
                                timestamp: chat_msg.created_at.as_secs() as i64,
                                attachments,
                            });
                        }
                    }
                    if !decoded_msgs.is_empty() {
                        let mut current = messages.write();
                        for m in decoded_msgs {
                            if !current.iter().any(|e| {
                                e.timestamp == m.timestamp
                                    && e.sender_hex == m.sender_hex
                                    && e.content == m.content
                            }) {
                                current.push(m);
                            }
                        }
                        current.sort_by_key(|m| m.timestamp);
                    }
                }
                loading.set(false);
            });
        }));
    }

    // Live kind-14 subscription while observer key is loaded.
    {
        let live_filter = active_shared
            .as_ref()
            .and_then(|sk| observer_chat_filter(sk).ok())
            .map(|f| f.limit(0));
        let shared_cb = active_shared.clone();
        let signers_cb = allowed_signers.clone();
        let buyer_pk_cb = props.buyer_pubkey.clone();
        crate::hooks::use_relay_subscription_to(
            live_filter,
            None,
            props.relays.clone(),
            move |event: &nostr::event::Event| {
                let Some(shared) = shared_cb.clone() else {
                    return;
                };
                if seen_ids.peek().contains(&event.id) {
                    return;
                }
                let ev = event.clone();
                let signers = signers_cb.clone();
                let buyer_pk = buyer_pk_cb.clone();
                spawn(async move {
                    if let Ok(chat_msg) = decode_observer_chat_event(&shared, &signers, &ev).await {
                        seen_ids.write().insert(ev.id);
                        let sender_hex = chat_msg.sender.to_hex();
                        let (text, attachments) = decode_chat_content(&chat_msg.content);
                        let role_prefix = if buyer_pk
                            .as_deref()
                            .is_some_and(|b| b.eq_ignore_ascii_case(&sender_hex))
                        {
                            "[Buyer] "
                        } else {
                            "[Seller] "
                        };
                        let m = ChatMsg {
                            content: format!("{role_prefix}{text}"),
                            sender_hex,
                            is_me: false,
                            timestamp: chat_msg.created_at.as_secs() as i64,
                            attachments,
                        };
                        let mut current = messages.write();
                        if !current.iter().any(|e| {
                            e.timestamp == m.timestamp
                                && e.sender_hex == m.sender_hex
                                && e.content == m.content
                        }) {
                            current.push(m);
                            current.sort_by_key(|item| item.timestamp);
                        }
                    }
                });
            },
        );
    }

    let mut load_key = move |raw: String| match parse_observer_shared_key(&raw) {
        Ok(_) => {
            let normalized = raw.trim().to_ascii_lowercase();
            {
                let mut active = active_key_hex.write();
                if let Some(ref mut old) = *active {
                    zeroize_secret_string(old);
                }
                *active = Some(normalized);
            }
            messages.set(Vec::new());
            seen_ids.write().clear();
            error.set(None);
        }
        Err(e) => error.set(Some(e)),
    };

    let mut clear_all = move || {
        {
            let mut input_guard = key_input.write();
            zeroize_secret_string(&mut input_guard);
        }
        {
            let mut active_guard = active_key_hex.write();
            if let Some(ref mut s) = *active_guard {
                zeroize_secret_string(s);
            }
            *active_guard = None;
        }
        messages.set(Vec::new());
        seen_ids.write().clear();
        error.set(None);
    };

    let active_hex_snapshot = active_key_hex.read().clone();

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div {
                    h3 { class: "text-sm font-semibold", "Trade Chat Observer (Read-Only)" }
                    p { class: "text-xs text-muted-foreground",
                        "Inspect buyer↔seller trade chat and encrypted Blossom attachments if a party shares their trade SharedKey."
                    }
                }
                if active_hex_snapshot.is_some() {
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 text-xs rounded border border-destructive/40 text-destructive hover:bg-destructive/10",
                        onclick: move |_| clear_all(),
                        "Clear & Zeroize Key"
                    }
                }
            }

            if !props.detected_keys.is_empty() && active_hex_snapshot.is_none() {
                div { class: "p-2.5 rounded-lg bg-blue-500/10 border border-blue-500/30 flex items-center justify-between gap-2 flex-wrap text-xs",
                    span { class: "text-blue-700 dark:text-blue-300 font-medium",
                        "Shared key detected in dispute chat"
                    }
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        for (source, hex_key) in props.detected_keys.iter() {
                            {
                                let k = hex_key.clone();
                                rsx! {
                                    button {
                                        key: "{source}-{hex_key}",
                                        r#type: "button",
                                        class: "px-2.5 py-1 rounded bg-blue-600 hover:bg-blue-700 text-white font-medium",
                                        onclick: move |_| load_key(k.clone()),
                                        "Load Key From {source}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if active_hex_snapshot.is_none() {
                div { class: "flex gap-2",
                    input {
                        class: "flex-1 px-3 py-1.5 border border-border rounded-lg bg-background text-xs font-mono",
                        r#type: "password",
                        autocomplete: "off",
                        placeholder: "Paste 64-hex trade SharedKey...",
                        value: "{key_input}",
                        oninput: move |e| {
                            key_input.set(e.value());
                            error.set(None);
                        },
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-lg text-xs font-medium disabled:opacity-50",
                        disabled: key_input.read().trim().is_empty(),
                        onclick: move |_| {
                            let val = key_input.read().clone();
                            load_key(val);
                        },
                        "Observe"
                    }
                }
            }

            if let Some(ref err) = *error.read() {
                p { class: "text-xs text-red-500", "{err}" }
            }

            if *loading.read() {
                p { class: "text-xs text-muted-foreground", "Fetching and decrypting trade chat…" }
            }

            if let Some(sk_hex) = active_hex_snapshot {
                EncryptedChat {
                    flavor: ChatFlavor::Trade,
                    title_override: Some("Buyer ↔ Seller Trade Chat".to_string()),
                    header_badge: Some("Observer · Read-Only".to_string()),
                    messages: messages.read().clone(),
                    locked: true,
                    on_send: EventHandler::new(|_| {}),
                    on_upload_file: EventHandler::new(|_| {}),
                    shared_key_hex: Some(sk_hex),
                    uploading: false,
                    upload_error: None,
                }
            }
        }
    }
}
