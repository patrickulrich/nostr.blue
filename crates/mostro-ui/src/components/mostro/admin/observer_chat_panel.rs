//! Read-only Conversation-Key Chat Observer panel for Mostro dispute mediation.
//!
//! Allows an assigned solver to inspect the buyer↔seller trade chat transcript
//! whenever a party consents and shares their read-only conversation key
//! (`Shared key: <64-hex-K_conv>`) or a legacy raw ECDH key. Enforces fail-closed
//! inner-signer verification against the dispute's known buyer & seller trade
//! pubkeys and explicitly zeroizes imported key strings on clear/unmount.

use crate::components::{ChatFlavor, EncryptedChat};
use crate::stores::mostro::chat_log::{decode_chat_content, ChatMsg};
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_mostro::observer::{
    decode_observer_chat_event, observer_chat_filter, parse_observer_key, zeroize_secret_string,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

#[derive(Props, Clone, PartialEq)]
pub struct ObserverChatPanelProps {
    pub dispute_id: String,
    pub buyer_pubkey: Option<String>,
    pub seller_pubkey: Option<String>,
    pub relays: Vec<String>,
    /// Observer keys detected automatically in Buyer/Seller dispute chats: `(source_label, raw_key_or_legacy_prefixed)`.
    pub detected_keys: Vec<(String, String)>,
}

#[component]
pub fn ObserverChatPanel(props: ObserverChatPanelProps) -> Element {
    let mut key_input = use_signal(String::new);
    let mut active_key_raw = use_signal(|| Option::<String>::None);
    let mut messages = use_signal(Vec::<ChatMsg>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);
    let mut seen_ids = use_signal(HashSet::<EventId>::new);
    let mut last_dispute_id = use_signal(|| props.dispute_id.clone());
    let observer_guard = crate::hooks::use_stale_guard();

    // Zeroize & reset on dispute navigation (via reactive effect, never in render body).
    let prop_dispute_id = props.dispute_id.clone();
    use_effect(use_reactive!(|prop_dispute_id| {
        if *last_dispute_id.peek() != prop_dispute_id {
            last_dispute_id.set(prop_dispute_id);
            observer_guard.bump();
            {
                let mut input_guard = key_input.write();
                zeroize_secret_string(&mut input_guard);
            }
            {
                let mut active_guard = active_key_raw.write();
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

    // Zeroize secret material on unmount (`try_write` avoids panic if signals already dropped).
    use_drop(move || {
        if let Ok(mut input_guard) = key_input.try_write() {
            zeroize_secret_string(&mut input_guard);
        }
        if let Ok(mut active_guard) = active_key_raw.try_write() {
            if let Some(ref mut s) = *active_guard {
                zeroize_secret_string(s);
            }
            *active_guard = None;
        }
    });

    let allowed_signers: Vec<PublicKey> = [props.buyer_pubkey.as_deref(), props.seller_pubkey.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|hex| PublicKey::from_hex(hex).ok())
        .collect();
    let signers_ready = !allowed_signers.is_empty();

    let active_observer_key = active_key_raw
        .read()
        .as_deref()
        .and_then(|raw| parse_observer_key(raw).ok());
    let is_legacy_key = active_observer_key
        .as_ref()
        .is_some_and(|k| k.is_legacy());
    let attachment_ecdh_hex = active_observer_key
        .as_ref()
        .and_then(|k| k.legacy_attachment_ecdh_hex());

    // One-shot backfill whenever an observer key is loaded OR `allowed_signers` hydrate.
    {
        let key_opt = active_key_raw.read().clone();
        let relays = props.relays.clone();
        let signers = allowed_signers.clone();
        use_effect(use_reactive!(|(key_opt, signers)| {
            let Some(raw_key) = key_opt else {
                return;
            };
            if signers.is_empty() {
                loading.set(false);
                return;
            }
            let Ok(observer_key) = parse_observer_key(&raw_key) else {
                return;
            };
            let relays = relays.clone();
            let stamp = observer_guard.bump();
            loading.set(true);
            error.set(None);
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    if !observer_guard.is_stale(stamp) {
                        loading.set(false);
                    }
                    return;
                };
                if !relays.is_empty() {
                    crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
                        &client, &relays,
                    )
                    .await;
                }
                if observer_guard.is_stale(stamp) {
                    return;
                }
                let mut filters = Vec::new();
                if let Ok(f14) = observer_chat_filter(&observer_key) {
                    filters.push(f14.limit(200));
                }
                if let Some(f1059) = observer_key.legacy_kind1059_filter() {
                    filters.push(f1059.limit(200));
                }
                let targets: Vec<_> = relays
                    .iter()
                    .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                    .map(|url| (url, filters.clone()))
                    .collect();
                if targets.is_empty() {
                    if !observer_guard.is_stale(stamp) {
                        error.set(Some(
                            "No daemon relays configured to fetch observer chat (fail-closed)."
                                .to_string(),
                        ));
                        loading.set(false);
                    }
                    return;
                }
                let target = crate::stores::nostr_client::FetchTarget::Targeted(targets);
                if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
                    &client,
                    target,
                    crate::stores::nostr_client::FetchProfile::Std,
                )
                .await
                {
                    if observer_guard.is_stale(stamp) {
                        return;
                    }
                    let mut decoded_msgs: Vec<ChatMsg> = Vec::new();
                    for ev in events.into_iter() {
                        if observer_guard.is_stale(stamp) {
                            return;
                        }
                        if seen_ids.peek().contains(&ev.id) {
                            continue;
                        }
                        if let Ok(chat_msg) =
                            decode_observer_chat_event(&observer_key, &signers, &ev).await
                        {
                            if observer_guard.is_stale(stamp) {
                                return;
                            }
                            seen_ids.write().insert(ev.id);
                            let sender_hex = chat_msg.sender.to_hex();
                            let (text, attachments) = decode_chat_content(&chat_msg.content);
                            decoded_msgs.push(ChatMsg {
                                content: text,
                                sender_hex,
                                is_me: false,
                                timestamp: chat_msg.created_at.as_secs() as i64,
                                attachments,
                            });
                        }
                    }
                    if !observer_guard.is_stale(stamp) && !decoded_msgs.is_empty() {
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
                        current.sort_compact_by_key(|m| m.timestamp);
                    }
                }
                if !observer_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        }));
    }

    // Live kind-14 subscription while observer key is loaded and trade party signers are known.
    {
        let live_filter = if signers_ready {
            active_observer_key
                .as_ref()
                .and_then(|k| observer_chat_filter(k).ok())
                .map(|f| f.since(crate::stores::mostro::client::live_since_timestamp()))
        } else {
            None
        };
        let key_cb = active_observer_key.clone();
        let signers_cb = allowed_signers.clone();
        crate::hooks::use_relay_subscription_to(
            live_filter,
            None,
            props.relays.clone(),
            move |event: &nostr::event::Event| {
                let Some(observer_key) = key_cb.clone() else {
                    return;
                };
                if signers_cb.is_empty() || seen_ids.peek().contains(&event.id) {
                    return;
                }
                let ev = event.clone();
                let signers = signers_cb.clone();
                let live_stamp = observer_guard.current();
                spawn(async move {
                    if let Ok(chat_msg) =
                        decode_observer_chat_event(&observer_key, &signers, &ev).await
                    {
                        if observer_guard.is_stale(live_stamp) {
                            return;
                        }
                        seen_ids.write().insert(ev.id);
                        let sender_hex = chat_msg.sender.to_hex();
                        let (text, attachments) = decode_chat_content(&chat_msg.content);
                        let m = ChatMsg {
                            content: text,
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
                            current.sort_compact_by_key(|item| item.timestamp);
                        }
                    }
                });
            },
        );
    }

    let mut load_key = move |raw: String| match parse_observer_key(&raw) {
        Ok(_) => {
            observer_guard.bump();
            let normalized = raw.trim().to_string();
            {
                let mut active = active_key_raw.write();
                if let Some(ref mut old) = *active {
                    zeroize_secret_string(old);
                }
                *active = Some(normalized);
            }
            {
                let mut input_guard = key_input.write();
                zeroize_secret_string(&mut input_guard);
            }
            messages.set(Vec::new());
            seen_ids.write().clear();
            error.set(None);
        }
        Err(e) => error.set(Some(e)),
    };

    let mut clear_all = move || {
        observer_guard.bump();
        {
            let mut input_guard = key_input.write();
            zeroize_secret_string(&mut input_guard);
        }
        {
            let mut active_guard = active_key_raw.write();
            if let Some(ref mut s) = *active_guard {
                zeroize_secret_string(s);
            }
            *active_guard = None;
        }
        messages.set(Vec::new());
        seen_ids.write().clear();
        error.set(None);
        loading.set(false);
    };

    let has_active_key = active_observer_key.is_some();

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div {
                    h3 { class: "text-sm font-semibold", "Trade Chat Observer (Read-Only)" }
                    p { class: "text-xs text-muted-foreground",
                        "Inspect buyer↔seller trade chat if a party shares their read-only conversation key (`Shared key: <64-hex>`)."
                    }
                }
                if has_active_key {
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 text-xs rounded border border-destructive/40 text-destructive hover:bg-destructive/10 cursor-pointer",
                        onclick: move |_| clear_all(),
                        "Clear & Zeroize Key"
                    }
                }
            }

            if !props.detected_keys.is_empty() && !has_active_key {
                div { class: "p-2.5 rounded-lg bg-blue-500/10 border border-blue-500/30 flex items-center justify-between gap-2 flex-wrap text-xs",
                    span { class: "text-blue-700 dark:text-blue-300 font-medium",
                        "Read-only observer key detected in dispute chat"
                    }
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        for (source, raw_key) in props.detected_keys.iter() {
                            {
                                let k = raw_key.clone();
                                rsx! {
                                    button {
                                        key: "{source}-{raw_key}",
                                        r#type: "button",
                                        class: "px-2.5 py-1 rounded bg-blue-600 hover:bg-blue-700 text-white font-medium cursor-pointer",
                                        onclick: move |_| load_key(k.clone()),
                                        "Load Key From {source}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !has_active_key {
                div { class: "flex gap-2",
                    input {
                        class: "flex-1 px-3 py-1.5 border border-border rounded-lg bg-background text-xs font-mono",
                        r#type: "password",
                        autocomplete: "off",
                        placeholder: "Paste `Shared key: <64-hex>` or 64-hex K_conv...",
                        value: "{key_input}",
                        oninput: move |e| {
                            key_input.set(e.value());
                            error.set(None);
                        },
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-lg text-xs font-medium disabled:opacity-50 cursor-pointer",
                        disabled: key_input.read().trim().is_empty(),
                        onclick: move |_| {
                            let val = key_input.read().clone();
                            load_key(val);
                        },
                        "Observe"
                    }
                }
            }

            if has_active_key && is_legacy_key {
                div { class: "p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/35 text-xs text-amber-800 dark:text-amber-300",
                    "Legacy raw ECDH key imported (deprecated format). Newer clients share read-only `K_conv` keys (`Shared key: <64-hex>`) that cannot author messages."
                }
            }

            if has_active_key && !is_legacy_key {
                p { class: "text-[11px] text-muted-foreground",
                    "Read-only `K_conv` active. Attachments carrying an embedded per-file key decrypt automatically; older trade attachments encrypted with the raw ECDH secret require the party to forward the file directly in solver chat."
                }
            }

            if has_active_key && !signers_ready {
                div { class: "p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/35 text-xs text-amber-800 dark:text-amber-300",
                    "Claim the dispute (or wait for buyer/seller trade pubkeys) before decrypting — Observer Mode enforces fail-closed inner-signer authentication."
                }
            }

            if let Some(ref err) = *error.read() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            if *loading.read() {
                p { class: "text-xs text-muted-foreground", "Fetching and decrypting trade chat…" }
            }

            if has_active_key && signers_ready {
                EncryptedChat {
                    flavor: ChatFlavor::Observer,
                    title_override: Some("Buyer ↔ Seller Trade Chat".to_string()),
                    header_badge: Some(if is_legacy_key {
                        "Observer · Legacy Key".to_string()
                    } else {
                        "Observer · Read-Only K_conv".to_string()
                    }),
                    room_key: Some(format!("observer:{}", props.dispute_id)),
                    buyer_pubkey: props.buyer_pubkey.clone(),
                    seller_pubkey: props.seller_pubkey.clone(),
                    show_composer: false,
                    messages: messages.read().clone(),
                    locked: false,
                    on_send: EventHandler::new(|_| {}),
                    on_upload_file: EventHandler::new(|_| {}),
                    shared_key_hex: attachment_ecdh_hex,
                    uploading: false,
                    upload_error: None,
                }
            }
        }
    }
}
