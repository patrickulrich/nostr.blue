//! One end of a Mostro chat, as a page needs it: the messages so far, and
//! the two ways to add one.
//!
//! A chat is between this end's identity (a trade's key, or a solver's) and a
//! peer. Both read the live kind-14 envelope and the legacy gift wrap; see
//! `stores::mostro::chat` for why both.

use crate::hooks::use_relay_subscription_to;
use crate::stores::mostro::chat_log::{
    decode_chat_content, encode_chat_content, ChatHistory, ChatMsg,
};
use crate::stores::mostro::encrypted_attachment::{
    attachment_key_from_shared_secret, encode_nonce, encrypt_attachment, AttachmentMeta,
};
use crate::stores::mostro::{self, dedup};
use crate::stores::publish_queue::{self, types::QueueEventType};
use dioxus::prelude::*;
use mostro_core::chat::SharedKey;
use nostr::prelude::*;
use std::collections::HashMap;

/// One end of a Mostro chat.
#[derive(Clone, Copy)]
pub struct MostroChatChannel {
    /// What was said, in order: received through either envelope, and sent
    /// from here.
    pub messages: Signal<Vec<ChatMsg>>,
    /// Say `text`.
    pub send: Callback<String>,
    /// Send a file as `(name, bytes, MIME type)`: it is encrypted with the
    /// channel's key and uploaded first, and what goes out is its
    /// description.
    pub upload_file: Callback<(String, Vec<u8>, String)>,
}

/// The subscriptions and the ways to send, for one end of a chat.
///
/// Called unconditionally: `identity` and `shared` may still be absent (a
/// trade whose counterparty is not revealed yet, a dispute without a solver),
/// in which case nothing is subscribed to and nothing can be sent until they
/// are, when the page re-renders and this is called again with them.
#[allow(clippy::too_many_arguments)]
pub fn use_mostro_chat_channel(
    identity: Option<Keys>,
    shared: Option<SharedKey>,
    // The peer's key, in hex: whose messages this end reads.
    peer: Option<String>,
    // This end's key, in hex: to tell its own messages apart.
    my_pubkey_hex: String,
    relays: Vec<String>,
    history: ChatHistory,
    // Whether to tell the peer, through the push server, that a message is
    // waiting.
    wake_peer: bool,
) -> MostroChatChannel {
    let mut messages = use_signal(Vec::<ChatMsg>::new);
    // The history is read once for each key it has: at once for a trade,
    // when a solver is assigned for a dispute. Not on every render — a
    // message that arrived is appended, not replaced by what was saved.
    let mut loaded_for = use_signal(|| None::<String>);
    use_effect(use_reactive!(|history| {
        let key = history.key();
        if key.is_some() && *loaded_for.peek() != key {
            loaded_for.set(key);
            messages.set(history.load());
        }
    }));

    let live = shared.as_ref().and_then(|sk| mostro::chat_filter_new(sk).ok());
    let legacy = shared.as_ref().map(mostro::chat_filter_legacy);
    let receive = {
        let shared = shared.clone();
        let peer = peer.clone();
        let my_pubkey_hex = my_pubkey_hex.clone();
        let history = history.clone();
        move |event: &nostr::event::Event| {
            let event = event.clone();
            if dedup::is_seen(&event.id) {
                return;
            }
            dedup::mark_seen(event.id);
            let shared = shared.clone();
            let peer = peer.clone();
            let my_pubkey_hex = my_pubkey_hex.clone();
            let history = history.clone();
            spawn(async move {
                let Some(shared) = shared else { return };
                let Ok((_, sign)) = shared.chat_keys() else { return };
                // Read what this end or the peer signed, and nothing else.
                let allowed: Vec<PublicKey> = [Some(my_pubkey_hex.as_str()), peer.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter_map(|hex| PublicKey::from_hex(hex).ok())
                    .collect();
                let received = match mostro::decode_chat_event(&shared, &sign.public_key(), &allowed, &event)
                    .await
                {
                    Ok(received) => received,
                    Err(e) => {
                        log::debug!("chat unwrap: {e}");
                        return;
                    }
                };
                let (content, attachments) = decode_chat_content(&received.content);
                append(
                    messages,
                    &history,
                    ChatMsg {
                        content,
                        sender_hex: received.sender.to_hex(),
                        is_me: received.sender.to_hex() == my_pubkey_hex,
                        timestamp: received.created_at.as_secs() as i64,
                        attachments,
                    },
                );
            });
        }
    };
    use_relay_subscription_to(live, None, relays.clone(), receive.clone());
    use_relay_subscription_to(legacy, None, relays.clone(), receive);

    // Show `shown` here, and put `content` on the wire.
    let identity_for_say = identity.clone();
    let shared_for_say = shared.clone();
    let say = use_callback(
        move |(content, attachments, shown): (String, Vec<AttachmentMeta>, String)| {
            let identity = identity_for_say.clone();
            let shared = shared_for_say.clone();
            let relays = relays.clone();
            let peer = peer.clone();
            let history = history.clone();
            spawn(async move {
                let (Some(identity), Some(shared)) = (identity, shared) else {
                    return;
                };
                // What is shown is `shown`; what goes on the wire is
                // `content` — the same for a text, and a file's description
                // with its metadata for a file.
                let mine = ChatMsg::mine(identity.public_key().to_hex(), shown, attachments);
                append(messages, &history, mine);
                match mostro::encode_chat_event(&identity, &shared, &content).await {
                    Ok(event) => {
                        if let Err(e) = publish_queue::enqueue_targeted(
                            event,
                            QueueEventType::DirectMessage,
                            relays,
                            HashMap::new(),
                        )
                        .await
                        {
                            log::warn!("chat targeted enqueue failed: {e}");
                        }
                        // The peer's device may be asleep: the push server
                        // wakes it.
                        if wake_peer
                            && let Some(peer) = peer.as_ref() {
                                crate::services::mostro_push::notify_peer(peer).await;
                            }
                    }
                    Err(e) => log::warn!("chat wrap failed: {e}"),
                }
            });
            },
    );

    let send = use_callback(move |text: String| {
        say.call((text.clone(), Vec::new(), text));
    });

    let upload_file = use_callback(move |(file_name, bytes, mime_type): (String, Vec<u8>, String)| {
        let identity = identity.clone();
        let shared = shared.clone();
        spawn(async move {
            let (Some(identity), Some(shared)) = (identity, shared) else {
                return;
            };
            let key = {
                let secret = shared.secret_key().to_secret_bytes();
                attachment_key_from_shared_secret(&secret)
            };
            let (encrypted, nonce) = match encrypt_attachment(&bytes, &key) {
                Ok(encrypted) => encrypted,
                Err(e) => {
                    log::warn!("chat attachment encrypt failed: {e}");
                    return;
                }
            };
            let server = crate::stores::media::blossom_store::get_primary_server();
            // Signed with the chat participant's own identity — a trade's
            // key on the user's side — as Mostro keeps each trade's keys apart.
            let url = match crate::stores::media::blossom_store::upload_raw_blob_with_signer(
                encrypted,
                "application/octet-stream".to_string(),
                Some(server),
                &identity,
            )
            .await
            {
                Ok(url) => url,
                Err(e) => {
                    log::warn!("chat attachment upload failed: {e}");
                    return;
                }
            };
            let meta = AttachmentMeta {
                kind: AttachmentMeta::classify(&mime_type),
                blossom_url: url,
                nonce: encode_nonce(&nonce),
                mime_type: mime_type.clone(),
                original_size: bytes.len() as u64,
                filename: Some(file_name.clone()),
                encrypted_size: Some((bytes.len() + 12 + 16) as u64),
                file_type: Some(AttachmentMeta::file_type_label(&mime_type).to_string()),
                width: None,
                height: None,
            };
            let shown = format!("Sent a file: {file_name}");
            let content = encode_chat_content(&shown, vec![meta.clone()]);
            say.call((content, vec![meta], shown));
        });
    });

    MostroChatChannel {
        messages,
        send,
        upload_file,
    }
}

/// Put a message at the end of the history, once, and save the history.
fn append(mut messages: Signal<Vec<ChatMsg>>, history: &ChatHistory, message: ChatMsg) {
    messages.with_mut(|messages| {
        if !ChatMsg::is_in(messages, &message) {
            messages.push(message);
            history.save(messages);
        }
    });
}
