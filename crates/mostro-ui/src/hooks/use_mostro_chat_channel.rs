//! One end of a Mostro chat, as a page needs it: the messages so far, and
//! the two ways to add one.
//!
//! A chat is between this end's identity (a trade's key, or a solver's) and a
//! peer. Both read the live kind-14 envelope and the legacy gift wrap; see
//! `stores::mostro::chat` for why both.

use nostrblue_protocol::CompactSortExt;
use crate::hooks::use_relay_subscription_to;
use crate::stores::mostro::chat_log::{
    decode_chat_content, encode_chat_content, ChatHistory, ChatMsg,
};
use crate::stores::mostro::chat_read_state;
use crate::stores::mostro::encrypted_attachment::{
    attachment_key_from_shared_secret, encode_nonce, encrypt_attachment, AttachmentMeta,
};
use crate::stores::mostro;
use crate::stores::publish_queue::{self, types::QueueEventType};
use dioxus::prelude::*;
use mostro_core::chat::SharedKey;
use nostr::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use universal_time::Instant;

/// Max outer event IDs tracked per chat channel before NIP-44 decryption to
/// drop duplicate or replayed frames in O(1) without burning crypto CPU.
const PRE_DECRYPT_SEEN_CAPACITY: usize = 4096;
/// Sustained inbound frame rate allowed per chat channel (events/sec = 30/min).
const CHAT_RATE_REFILL_PER_SEC: f64 = 0.5;
/// Burst allowance per chat channel (60 frames before throttling kicks in).
const CHAT_RATE_BURST: f64 = 60.0;

/// Bounded FIFO set for pre-decrypt outer event-ID deduplication.
#[derive(Debug)]
pub(crate) struct BoundedSeenIds {
    capacity: usize,
    set: HashSet<EventId>,
    order: VecDeque<EventId>,
}

impl BoundedSeenIds {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns `true` if `id` is newly inserted; `false` if already seen.
    pub(crate) fn insert_if_new(&mut self, id: EventId) -> bool {
        if self.set.contains(&id) {
            return false;
        }
        if self.order.len() >= self.capacity
            && let Some(evicted) = self.order.pop_front()
        {
            self.set.remove(&evicted);
        }
        self.set.insert(id);
        self.order.push_back(id);
        true
    }
}

/// Token-bucket rate limiter for inbound chat frames (30/min sustained,
/// burst 60) protecting WASM/mobile threads from NIP-44 decryption floods.
#[derive(Debug)]
pub(crate) struct ChatRateLimiter {
    tokens: f64,
    burst: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl ChatRateLimiter {
    pub(crate) fn new(burst: f64, refill_per_sec: f64) -> Self {
        Self {
            tokens: burst,
            burst,
            refill_per_sec,
            last_refill: Instant::now(),
        }
    }

    pub(crate) fn allow(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.burst);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub(crate) struct ChannelGuard {
    seen: BoundedSeenIds,
    limiter: ChatRateLimiter,
}

impl ChannelGuard {
    pub(crate) fn new() -> Self {
        Self {
            seen: BoundedSeenIds::new(PRE_DECRYPT_SEEN_CAPACITY),
            limiter: ChatRateLimiter::new(CHAT_RATE_BURST, CHAT_RATE_REFILL_PER_SEC),
        }
    }

    pub(crate) fn accept(&mut self, id: EventId) -> bool {
        if !self.seen.insert_if_new(id) {
            return false;
        }
        self.limiter.allow()
    }
}

/// Whether live kind-14 delivery is already owned by the root `use_mostro_session`
/// subscription (`SessionBacked`, avoiding duplicate live REQs on open trades)
/// or needs its own long-lived kind-14 subscription (`StandaloneLive`, for solver
/// workbench chats and archived unmonitored trades).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatChannelMode {
    SessionBacked,
    StandaloneLive,
}

fn mark_history_read(history: &ChatHistory, newest_msg_ts: Option<i64>) {
    match history {
        ChatHistory::Trade(order_id) => {
            chat_read_state::mark_read_up_to(order_id, chat_read_state::PEER, newest_msg_ts);
        }
        ChatHistory::Dispute(Some(dispute_id)) => {
            chat_read_state::mark_read_up_to(dispute_id, chat_read_state::DISPUTE, newest_msg_ts);
        }
        ChatHistory::Dispute(None) => {}
    }
}

/// Staged encrypted attachment whose Blossom upload succeeded, retained until
/// the kind-14 chat message enqueues cleanly so a retry never re-uploads (`M21`).
#[derive(Clone, Debug)]
struct PreparedOrderChatAttachment {
    content: String,
    meta: AttachmentMeta,
    shown: String,
}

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
    /// True while an encrypted attachment upload is in flight.
    pub uploading: Signal<bool>,
    /// Last upload error message, cleared on the next upload attempt.
    pub upload_error: Signal<Option<String>>,
    /// True when a Blossom blob upload succeeded but kind-14 DM publish failed
    /// and can be retried without re-uploading (`M21`).
    pub has_pending_attachment: Signal<bool>,
    /// Retry sending a previously uploaded encrypted attachment DM without
    /// re-uploading the blob to Blossom (`M21`).
    pub retry_pending_attachment: Callback<()>,
}

/// Convenience wrapper defaulting to [`ChatChannelMode::StandaloneLive`]
/// (used by solver admin chats and archived unmonitored trades).
#[allow(clippy::too_many_arguments)]
pub fn use_mostro_chat_channel(
    identity: Option<Keys>,
    shared: Option<SharedKey>,
    peer: Option<String>,
    my_pubkey_hex: String,
    relays: Vec<String>,
    history: ChatHistory,
    wake_peer: bool,
) -> MostroChatChannel {
    use_mostro_chat_channel_with_mode(
        identity,
        shared,
        peer,
        my_pubkey_hex,
        relays,
        history,
        wake_peer,
        ChatChannelMode::StandaloneLive,
    )
}

/// The subscriptions and the ways to send, for one end of a chat, with explicit
/// [`ChatChannelMode`] control (defaults to `is_visible = true`).
#[allow(clippy::too_many_arguments)]
pub fn use_mostro_chat_channel_with_mode(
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
    mode: ChatChannelMode,
) -> MostroChatChannel {
    use_mostro_chat_channel_with_visibility(
        identity,
        shared,
        peer,
        my_pubkey_hex,
        relays,
        history,
        wake_peer,
        mode,
        true,
    )
}

/// The subscriptions and the ways to send, for one end of a chat, with explicit
/// [`ChatChannelMode`] and visibility gating (`M8` — only marks messages read
/// while the specific chat pane is actually visible to the user).
#[allow(clippy::too_many_arguments)]
pub fn use_mostro_chat_channel_with_visibility(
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
    mode: ChatChannelMode,
    is_visible: bool,
) -> MostroChatChannel {
    let mut messages = use_signal(Vec::<ChatMsg>::new);
    let mut uploading = use_signal(|| false);
    let mut upload_error = use_signal(|| Option::<String>::None);
    let mut prepared_attachment = use_signal(|| Option::<PreparedOrderChatAttachment>::None);
    let mut has_pending_attachment = use_signal(|| false);
    let mut visible_sig = use_signal(|| is_visible);
    let guard = use_hook(|| Arc::new(Mutex::new(ChannelGuard::new())));

    // Load history on key change, AND reactively merge any messages persisted
    // by `use_mostro_session`'s background chat listener (`CHAT_UNREAD_VERSION`)
    // so live messages are never dropped even if the session listener wins the race.
    // Only mark read when this specific channel is visible (`M8`).
    let mut loaded_for = use_signal(|| None::<String>);
    let history_for_fx = history.clone();
    use_effect(use_reactive!(|(history_for_fx, is_visible)| {
        visible_sig.set(is_visible);
        let _ver = *crate::stores::mostro::chat_read_state::CHAT_UNREAD_VERSION.read();
        let key = history_for_fx.key();
        if key.is_some() {
            let stored = history_for_fx.load();
            let newest_ts = stored.iter().map(|m| m.timestamp).max();
            if *loaded_for.peek() != key {
                loaded_for.set(key);
                prepared_attachment.set(None);
                has_pending_attachment.set(false);
                messages.set(stored);
                if is_visible {
                    mark_history_read(&history_for_fx, newest_ts);
                }
            } else {
                let mut merged = messages.peek().clone();
                let mut changed = false;
                for m in stored {
                    if !ChatMsg::is_in(&merged, &m) {
                        merged.push(m);
                        changed = true;
                    }
                }
                if changed {
                    merged.sort_compact_by_key(|m| m.timestamp);
                    let newest_merged = merged.iter().map(|m| m.timestamp).max();
                    messages.set(merged);
                    if is_visible {
                        mark_history_read(&history_for_fx, newest_merged);
                    }
                } else if is_visible {
                    mark_history_read(&history_for_fx, newest_ts);
                }
            }
        }
    }));

    let live = shared.as_ref().and_then(|sk| mostro::chat_filter_new(sk).ok());
    let legacy = shared.as_ref().map(mostro::chat_filter_legacy);
    let receive = {
        let shared = shared.clone();
        let peer = peer.clone();
        let my_pubkey_hex = my_pubkey_hex.clone();
        let history = history.clone();
        let guard = guard.clone();
        move |event: &nostr::event::Event| {
            let event = event.clone();
            // Per-channel outer event-ID LRU + per-conversation rate limit
            // (intentionally decoupled from global `dedup::SEEN_EVENTS` so
            // `use_mostro_session`'s background listener never suppresses
            // live delivery to an open chat pane).
            let accepted = match guard.lock() {
                Ok(mut g) => g.accept(event.id),
                Err(_) => true,
            };
            if !accepted {
                log::debug!("chat frame dropped by pre-decrypt dedup/rate-limit: {}", event.id);
                return;
            }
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
                let now_secs = crate::platform::timestamp::now_secs();
                let received = match mostro::chat::decode_chat_event_at(
                    &shared,
                    &sign.public_key(),
                    &allowed,
                    &event,
                    now_secs,
                )
                .await
                {
                    Ok(received) => received,
                    Err(e) => {
                        log::debug!("chat unwrap: {e}");
                        return;
                    }
                };
                let (content, attachments) = decode_chat_content(&received.content);
                let msg_ts = received.created_at.as_secs() as i64;
                append(
                    messages,
                    &history,
                    ChatMsg {
                        content,
                        sender_hex: received.sender.to_hex(),
                        is_me: received.sender.to_hex() == my_pubkey_hex,
                        timestamp: msg_ts,
                        attachments,
                    },
                );
                // Keep read state current ONLY when this channel is actively visible (`M8`).
                if *visible_sig.peek() {
                    mark_history_read(&history, Some(msg_ts));
                }
            });
        }
    };
    let eose_close = Some(
        nostr_sdk::relay::SubscribeAutoCloseOptions::default()
            .exit_policy(nostr_sdk::relay::ReqExitPolicy::ExitOnEOSE)
            .timeout(Some(Duration::from_secs(10))),
    );
    // In `SessionBacked` mode, live kind-14 events arrive through the single root
    // `use_mostro_session` subscription; here we only run a bounded EOSE-closed
    // historical sync so opening TradeDetail never doubles long-lived REQs.
    let live_close_opts = match mode {
        ChatChannelMode::SessionBacked => eose_close,
        ChatChannelMode::StandaloneLive => None,
    };
    use_relay_subscription_to(live, live_close_opts, relays.clone(), receive.clone());
    // Legacy kind-1059 hydration ALWAYS auto-closes on EOSE (read-only history).
    use_relay_subscription_to(legacy, eose_close, relays.clone(), receive);

    // Show `shown` here, and put `content` on the wire.
    let identity_for_say = identity.clone();
    let shared_for_say = shared.clone();
    let relays_for_say = relays.clone();
    let peer_for_say = peer.clone();
    let history_for_say = history.clone();
    let say = use_callback(
        move |(content, attachments, shown): (String, Vec<AttachmentMeta>, String)| {
            let identity = identity_for_say.clone();
            let shared = shared_for_say.clone();
            let relays = relays_for_say.clone();
            let peer = peer_for_say.clone();
            let history = history_for_say.clone();
            spawn(async move {
                let (Some(identity), Some(shared)) = (identity, shared) else {
                    return;
                };
                // What is shown is `shown`; what goes on the wire is
                // `content` — the same for a text, and the spec-standard
                // single-attachment JSON for a file.
                let mine = ChatMsg::mine(identity.public_key().to_hex(), shown, attachments);
                let mine_ts = mine.timestamp;
                append(messages, &history, mine);
                mark_history_read(&history, Some(mine_ts));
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
                            upload_error.set(Some(format!("Message failed to send: {e}")));
                        } else {
                            upload_error.set(None);
                        }
                        // The peer's device may be asleep: the opt-in push
                        // server wakes it when configured.
                        if wake_peer
                            && let Some(peer) = peer.as_ref()
                        {
                            crate::services::mostro_push::notify_peer(peer).await;
                        }
                    }
                    Err(e) => {
                        log::warn!("chat wrap failed: {e}");
                        upload_error.set(Some(format!("Message encryption failed: {e}")));
                    }
                }
            });
        },
    );

    let send = use_callback(move |text: String| {
        say.call((text.clone(), Vec::new(), text));
    });

    let identity_for_retry = identity.clone();
    let shared_for_retry = shared.clone();
    let relays_for_retry = relays.clone();
    let peer_for_retry = peer.clone();
    let history_for_retry = history.clone();
    let retry_pending_attachment = use_callback(move |()| {
        let Some(staged) = prepared_attachment.peek().clone() else {
            return;
        };
        let identity = identity_for_retry.clone();
        let shared = shared_for_retry.clone();
        let relays = relays_for_retry.clone();
        let peer = peer_for_retry.clone();
        let history = history_for_retry.clone();
        uploading.set(true);
        upload_error.set(None);
        spawn(async move {
            let res: Result<(), String> = async {
                let (Some(identity), Some(shared)) = (identity, shared) else {
                    return Err("Chat encryption key not ready".to_string());
                };
                let event = mostro::encode_chat_event(&identity, &shared, &staged.content)
                    .await
                    .map_err(|e| format!("Message encryption failed: {e}"))?;
                publish_queue::enqueue_targeted(
                    event,
                    QueueEventType::DirectMessage,
                    relays,
                    HashMap::new(),
                )
                .await
                .map_err(|e| format!("Attachment uploaded, but message failed to send: {e}"))?;
                let mine = ChatMsg::mine(
                    identity.public_key().to_hex(),
                    staged.shown,
                    vec![staged.meta],
                );
                let mine_ts = mine.timestamp;
                append(messages, &history, mine);
                mark_history_read(&history, Some(mine_ts));
                if wake_peer
                    && let Some(peer) = peer.as_ref()
                {
                    crate::services::mostro_push::notify_peer(peer).await;
                }
                Ok(())
            }
            .await;
            match res {
                Ok(()) => {
                    prepared_attachment.set(None);
                    has_pending_attachment.set(false);
                    upload_error.set(None);
                }
                Err(e) => {
                    log::warn!("chat attachment DM retry failed: {e}");
                    upload_error.set(Some(e));
                }
            }
            uploading.set(false);
        });
    });

    let relays_for_upload = relays.clone();
    let peer_for_upload = peer.clone();
    let history_for_upload = history.clone();
    let upload_file = use_callback(move |(file_name, bytes, mime_type): (String, Vec<u8>, String)| {
        let identity = identity.clone();
        let shared = shared.clone();
        let relays = relays_for_upload.clone();
        let peer = peer_for_upload.clone();
        let history = history_for_upload.clone();
        uploading.set(true);
        upload_error.set(None);
        spawn(async move {
            let result: Result<(), String> = async {
                let inspected = crate::stores::mostro::encrypted_attachment::validate_and_inspect_attachment(
                    &file_name,
                    &mime_type,
                    &bytes,
                )?;
                let (Some(identity), Some(shared)) = (identity, shared) else {
                    return Err("Chat encryption key not ready".to_string());
                };
                let (encrypted, nonce) = {
                    let secret = zeroize::Zeroizing::new(shared.secret_key().to_secret_bytes());
                    let key = zeroize::Zeroizing::new(attachment_key_from_shared_secret(&secret));
                    encrypt_attachment(&bytes, &key)
                        .map_err(|e| format!("Attachment encryption failed: {e}"))?
                };
                // Upload opaque ciphertext strictly as `application/octet-stream`
                // to dedicated Mostro opaque-blob Blossom servers (`M21`).
                let url = upload_encrypted_mostro_blob(&encrypted, &identity).await?;
                let meta = AttachmentMeta {
                    kind: AttachmentMeta::classify(&inspected.mime_type),
                    blossom_url: url,
                    nonce: encode_nonce(&nonce),
                    mime_type: inspected.mime_type.clone(),
                    original_size: bytes.len() as u64,
                    key: None,
                    filename: Some(file_name.clone()),
                    encrypted_size: Some((bytes.len() + 12 + 16) as u64),
                    file_type: Some(AttachmentMeta::file_type_label(&inspected.mime_type).to_string()),
                    width: inspected.width,
                    height: inspected.height,
                };
                let shown = format!("📎 {file_name}");
                // Pass empty text so `encode_chat_content` emits the spec-standard
                // single-attachment JSON wire format for full cross-client interop.
                let content = encode_chat_content("", vec![meta.clone()]);
                let staged = PreparedOrderChatAttachment {
                    content: content.clone(),
                    meta: meta.clone(),
                    shown: shown.clone(),
                };
                // Retain the prepared attachment until the kind-14 DM enqueues
                // cleanly so a transient relay error can be retried without
                // re-uploading the encrypted blob to Blossom (`M21`).
                prepared_attachment.set(Some(staged));
                has_pending_attachment.set(true);

                let event = mostro::encode_chat_event(&identity, &shared, &content)
                    .await
                    .map_err(|e| format!("Attachment uploaded, but message encryption failed: {e}"))?;
                publish_queue::enqueue_targeted(
                    event,
                    QueueEventType::DirectMessage,
                    relays,
                    HashMap::new(),
                )
                .await
                .map_err(|e| format!("Attachment uploaded, but message failed to send: {e}"))?;

                let mine = ChatMsg::mine(identity.public_key().to_hex(), shown, vec![meta]);
                let mine_ts = mine.timestamp;
                append(messages, &history, mine);
                mark_history_read(&history, Some(mine_ts));
                prepared_attachment.set(None);
                has_pending_attachment.set(false);
                if wake_peer
                    && let Some(peer) = peer.as_ref()
                {
                    crate::services::mostro_push::notify_peer(peer).await;
                }
                Ok(())
            }
            .await;

            if let Err(e) = result {
                log::warn!("chat attachment failed: {e}");
                upload_error.set(Some(e));
            }
            uploading.set(false);
        });
    });

    MostroChatChannel {
        messages,
        send,
        upload_file,
        uploading,
        upload_error,
        has_pending_attachment,
        retry_pending_attachment,
    }
}

/// Resolve the ordered Blossom server list for encrypted Mostro attachments (`M21`):
/// user-configured Mostro Blossom servers (or `DEFAULT_MOSTRO_BLOSSOM_SERVERS` when
/// empty), appending the user's social Blossom servers ONLY when explicitly opted in.
pub(crate) fn resolve_mostro_blossom_candidates(
    configured_servers: &[String],
    fallback_social: bool,
    social_servers: &[String],
) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push_unique = |raw: &str| {
        if let Ok(valid) = crate::utils::validation::validate_blossom_server_url(raw)
            && !candidates.contains(&valid)
        {
            candidates.push(valid);
        }
    };
    if configured_servers.is_empty() {
        for s in crate::stores::ui::p2p_settings::DEFAULT_MOSTRO_BLOSSOM_SERVERS {
            push_unique(s);
        }
    } else {
        for s in configured_servers {
            push_unique(s);
        }
    }
    if fallback_social {
        for s in social_servers {
            push_unique(s);
        }
    }
    candidates
}

/// Upload an encrypted Mostro attachment strictly as honest
/// `application/octet-stream` across dedicated opaque-blob Blossom servers (`M21`).
async fn upload_encrypted_mostro_blob(
    encrypted: &[u8],
    signer: &nostr::key::Keys,
) -> Result<String, String> {
    let settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.peek().clone();
    let social_servers = if settings.blossom_fallback_social {
        crate::stores::media::blossom_store::get_servers()
    } else {
        Vec::new()
    };
    let candidates = resolve_mostro_blossom_candidates(
        &settings.blossom_servers,
        settings.blossom_fallback_social,
        &social_servers,
    );

    if candidates.is_empty() {
        return Err(
            "No valid HTTPS Mostro Blossom servers configured (check Settings → Mostro)."
                .to_string(),
        );
    }

    let mut last_err = String::new();
    for server in candidates {
        match crate::stores::media::blossom_store::upload_raw_blob_with_signer(
            encrypted.to_vec(),
            "application/octet-stream".to_string(),
            Some(server.clone()),
            signer,
        )
        .await
        {
            Ok(url) if crate::utils::validation::is_public_media_url(&url) => {
                return Ok(url);
            }
            Ok(bad_url) => {
                last_err = format!("{server} returned non-public URL: {bad_url}");
            }
            Err(e) => {
                last_err = format!("{server}: {e}");
            }
        }
    }
    Err(format!(
        "Encrypted attachment upload failed across Mostro Blossom servers ({last_err})"
    ))
}

/// Put a message into history in chronological order, once, and save the history.
fn append(mut messages: Signal<Vec<ChatMsg>>, history: &ChatHistory, message: ChatMsg) {
    messages.with_mut(|messages| {
        if !ChatMsg::is_in(messages, &message) {
            messages.push(message);
            messages.sort_compact_by_key(|m| m.timestamp);
            history.save(messages);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_seen_ids_evicts_oldest() {
        let mut seen = BoundedSeenIds::new(2);
        let id1 = EventId::from_slice(&[1u8; 32]).unwrap();
        let id2 = EventId::from_slice(&[2u8; 32]).unwrap();
        let id3 = EventId::from_slice(&[3u8; 32]).unwrap();

        assert!(seen.insert_if_new(id1));
        assert!(!seen.insert_if_new(id1));
        assert!(seen.insert_if_new(id2));
        assert!(seen.insert_if_new(id3));
        // id1 was evicted when id3 entered.
        assert!(seen.insert_if_new(id1));
    }

    #[test]
    fn chat_rate_limiter_enforces_burst_limit() {
        let mut limiter = ChatRateLimiter::new(3.0, 0.0);
        assert!(limiter.allow());
        assert!(limiter.allow());
        assert!(limiter.allow());
        assert!(!limiter.allow(), "fourth frame in burst must be throttled");
    }

    #[test]
    fn resolve_mostro_blossom_candidates_isolates_social_servers_unless_opted_in() {
        let social = vec!["https://social.blossom.example".to_string()];

        // Default (empty configured list, fallback OFF): uses DEFAULT_MOSTRO_BLOSSOM_SERVERS only.
        let default_off = resolve_mostro_blossom_candidates(&[], false, &social);
        assert!(!default_off.is_empty());
        assert!(!default_off.iter().any(|u| u.contains("social.blossom.example")));

        // Default with opt-in fallback ON: appends social server after opaque-blob defaults.
        let default_on = resolve_mostro_blossom_candidates(&[], true, &social);
        assert!(default_on.last().unwrap().contains("social.blossom.example"));
        assert!(default_on.len() > default_off.len());

        // Custom configured server overrides defaults and still respects fallback_social=false.
        let custom = vec![
            "https://custom-opaque.example".to_string(),
            "http://127.0.0.1:9999".to_string(),
        ];
        let custom_only = resolve_mostro_blossom_candidates(&custom, false, &social);
        assert_eq!(custom_only, vec!["https://custom-opaque.example".to_string()]);
    }
}
