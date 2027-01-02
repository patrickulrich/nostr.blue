//! A Mostro chat's messages: the wire form of a message that carries
//! attachments, and the history kept on the device.

use super::encrypted_attachment::AttachmentMeta;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMsg {
    pub content: String,
    pub sender_hex: String,
    pub is_me: bool,
    pub timestamp: i64,
    #[serde(default)]
    pub attachments: Vec<AttachmentMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ChatEnvelope {
    text: String,
    #[serde(default)]
    attachments: Vec<AttachmentMeta>,
}

/// Phase 5.2: encode chat content for sending.
///
/// - If no attachments: send plain text (both nostr.blue and reference
///   clients handle this).
/// - If exactly one attachment: send the `AttachmentMeta` JSON directly
///   as the message content (spec format, matches the reference implementations).
/// - If text + attachments: use the legacy `ChatEnvelope` wrapper (nostr.blue
///   format — other clients will see the JSON as text, but it's valid JSON
///   and not garbage). This case is rare (most messages have either text OR
///   attachment, not both).
pub fn encode_chat_content(text: &str, attachments: Vec<AttachmentMeta>) -> String {
    if attachments.is_empty() {
        return text.to_string();
    }
    if text.is_empty() && attachments.len() == 1 {
        // Spec format: single attachment JSON as the content.
        return serde_json::to_string(&attachments[0])
            .unwrap_or_else(|_| text.to_string());
    }
    // Legacy nostr.blue envelope format.
    serde_json::to_string(&ChatEnvelope {
        text: text.to_string(),
        attachments,
    })
    .unwrap_or_else(|_| text.to_string())
}

/// Phase 5.2: decode incoming chat content.
///
/// Tries three formats in order:
/// 1. **Spec single-attachment**: content parses as a single `AttachmentMeta`
///    JSON (from the reference implementations). Returns auto-generated text +
///    the attachment.
/// 2. **Legacy nostr.blue envelope**: content parses as `ChatEnvelope { text,
///    attachments }`. Returns the text + attachments.
/// 3. **Plain text**: no attachments.
pub fn decode_chat_content(raw: &str) -> (String, Vec<AttachmentMeta>) {
    // Try spec single-attachment format first.
    if let Ok(meta) = serde_json::from_str::<AttachmentMeta>(raw) {
        let label = match &meta.filename {
            Some(name) => format!("📎 {name}"),
            None => format!("📎 {}", meta.file_type.as_deref().unwrap_or("file")),
        };
        return (label, vec![meta]);
    }

    // Try legacy nostr.blue envelope format.
    if let Ok(envelope) = serde_json::from_str::<ChatEnvelope>(raw) {
        return (envelope.text, envelope.attachments);
    }

    // Plain text.
    (raw.to_string(), Vec::new())
}

const CHAT_CIPHERTEXT_PREFIX: &str = "nip44:";
const CHAT_INDEX_KEY_PREFIX: &str = "mostro/chat_index";

fn current_account_scope() -> Option<String> {
    crate::stores::auth_store::get_pubkey().filter(|s| !s.is_empty())
}

fn normalized_scope(account_pubkey: Option<&str>) -> Option<String> {
    account_pubkey
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(current_account_scope)
}

fn chat_index_key_for(account_pubkey: Option<&str>) -> String {
    match normalized_scope(account_pubkey) {
        Some(acct) => format!("{CHAT_INDEX_KEY_PREFIX}/{acct}"),
        None => CHAT_INDEX_KEY_PREFIX.to_string(),
    }
}

fn chat_index_key() -> String {
    chat_index_key_for(None)
}

fn record_chat_storage_key(storage_key: &str) {
    let idx_key = chat_index_key();
    let mut keys: Vec<String> = crate::platform::storage::get::<String>(&idx_key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    if !keys.iter().any(|k| k == storage_key) {
        keys.push(storage_key.to_string());
        if let Ok(json) = serde_json::to_string(&keys) {
            let _ = crate::platform::storage::set(&idx_key, &json);
        }
    }
}

fn encrypt_for_storage_with_keys(
    plaintext: &str,
    storage_keys: &nostr::key::Keys,
) -> Option<String> {
    let pk = storage_keys.public_key();
    let ct = nostr::nips::nip44::encrypt(
        storage_keys.secret_key(),
        &pk,
        plaintext,
        nostr::nips::nip44::Version::V2,
    )
    .ok()?;
    Some(format!("{CHAT_CIPHERTEXT_PREFIX}{ct}"))
}

fn decrypt_from_storage_with_keys(
    raw: &str,
    storage_keys: &nostr::key::Keys,
    legacy_identity_keys: Option<&nostr::key::Keys>,
) -> Option<String> {
    if let Some(ct) = raw.strip_prefix(CHAT_CIPHERTEXT_PREFIX) {
        let storage_pk = storage_keys.public_key();
        if let Ok(pt) = nostr::nips::nip44::decrypt(storage_keys.secret_key(), &storage_pk, ct) {
            return Some(pt);
        }
        // Fallback for pre-fix caches written under epoch-bound `identity_keys`
        // when `identity_epoch > 0`.
        if let Some(id_keys) = legacy_identity_keys
            && id_keys.public_key() != storage_pk
        {
            let id_pk = id_keys.public_key();
            if let Ok(pt) = nostr::nips::nip44::decrypt(id_keys.secret_key(), &id_pk, ct) {
                return Some(pt);
            }
        }
        None
    } else {
        // Legacy plaintext storage entry — still readable so upgrades don't lose history.
        Some(raw.to_string())
    }
}

/// Fail-closed NIP-44 encryption for local chat persistence using the stable
/// epoch-0 `storage_keys`: returns `None` (skipping local disk write) when
/// Mostro keys are not loaded, so sensitive P2P chat logs are never written
/// to storage in plaintext.
fn encrypt_for_storage(plaintext: &str) -> Option<String> {
    let mostro_keys = super::keys::try_get()?;
    encrypt_for_storage_with_keys(plaintext, &mostro_keys.storage_keys)
}

fn decrypt_from_storage(raw: &str) -> Option<String> {
    if raw.starts_with(CHAT_CIPHERTEXT_PREFIX) {
        let mostro_keys = super::keys::try_get()?;
        decrypt_from_storage_with_keys(
            raw,
            &mostro_keys.storage_keys,
            Some(&mostro_keys.identity_keys),
        )
    } else {
        // Legacy plaintext storage entry — still readable so upgrades don't lose history.
        Some(raw.to_string())
    }
}

pub fn chat_storage_key_for(account_pubkey: Option<&str>, order_id: &str) -> String {
    match normalized_scope(account_pubkey) {
        Some(acct) => format!("mostro/chat/{acct}/{order_id}"),
        None => format!("mostro/chat/{order_id}"),
    }
}

pub fn chat_storage_key(order_id: &str) -> String {
    chat_storage_key_for(None, order_id)
}

fn legacy_chat_storage_key(order_id: &str) -> String {
    format!("mostro/chat/{order_id}")
}

pub fn load_chat_messages(order_id: &str) -> Vec<ChatMsg> {
    let scoped = chat_storage_key(order_id);
    if let Ok(raw) = crate::platform::storage::get::<String>(&scoped)
        && let Some(json) = decrypt_from_storage(&raw)
        && let Ok(parsed) = serde_json::from_str(&json)
    {
        return parsed;
    }
    let legacy = legacy_chat_storage_key(order_id);
    if legacy != scoped
        && let Ok(raw) = crate::platform::storage::get::<String>(&legacy)
        && let Some(json) = decrypt_from_storage(&raw)
        && let Ok(parsed) = serde_json::from_str(&json)
    {
        return parsed;
    }
    Vec::new()
}

pub fn save_chat_messages(order_id: &str, messages: &[ChatMsg]) {
    let key = chat_storage_key(order_id);
    if let Ok(json) = serde_json::to_string(messages)
        && let Some(payload) = encrypt_for_storage(&json)
    {
        let _ = crate::platform::storage::set(&key, &payload);
        record_chat_storage_key(&key);
        super::chat_read_state::bump_unread_version();
    }
}

/// Wipe all locally stored trade & dispute chat logs for `account_pubkey`
/// (falling back to the active account). Called on logout / Mostro reset
/// BEFORE `trade_store::clear_all_for_account()`.
pub fn clear_all_for_account(account_pubkey: Option<&str>) {
    let idx_key = chat_index_key_for(account_pubkey);
    if let Ok(json) = crate::platform::storage::get::<String>(&idx_key)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for key in keys {
            let _ = crate::platform::storage::delete(&key);
        }
    }
    let _ = crate::platform::storage::delete(&idx_key);
    let _ = crate::platform::storage::delete(CHAT_INDEX_KEY_PREFIX);

    // Also sweep legacy unscoped and scoped keys referenced by cached trades.
    if dioxus::core::Runtime::try_current().is_some() {
        let trades = super::trade_store::TRADES.peek().clone();
        for trade in &trades {
            let _ = crate::platform::storage::delete(&chat_storage_key_for(
                account_pubkey,
                &trade.order_id,
            ));
            let _ = crate::platform::storage::delete(&legacy_chat_storage_key(&trade.order_id));
            let fallback_dispute = format!("order-{}", trade.order_id);
            let _ = crate::platform::storage::delete(&dispute_chat_storage_key_for(
                account_pubkey,
                &fallback_dispute,
            ));
            if let Some(ref did) = trade.dispute_id {
                let _ = crate::platform::storage::delete(&dispute_chat_storage_key_for(
                    account_pubkey,
                    did,
                ));
                let _ = crate::platform::storage::delete(&legacy_dispute_chat_storage_key(did));
            }
        }
    }
}

/// Migrate any early solver DMs persisted under the `order-{order_id}` fallback
/// key before `trade.dispute_id` arrived into the canonical `dispute_id` log (`M3`).
pub fn migrate_dispute_fallback_key(order_id: &str, dispute_id: &str) {
    if order_id.is_empty() || dispute_id.is_empty() {
        return;
    }
    let fallback_id = format!("order-{order_id}");
    if fallback_id == dispute_id {
        return;
    }
    // Always migrate read-state / unread counters even if the fallback chat
    // log itself is empty or was already moved (`M8`).
    super::chat_read_state::migrate_dispute_fallback_unread(order_id, dispute_id);
    let fallback_msgs = load_dispute_chat_messages(&fallback_id);
    if fallback_msgs.is_empty() {
        return;
    }
    let mut target = load_dispute_chat_messages(dispute_id);
    let mut changed = false;
    for m in fallback_msgs {
        if !DisputeChatMsg::is_in(&target, &m) {
            target.push(m);
            changed = true;
        }
    }
    if changed {
        use nostrblue_protocol::CompactSortExt;
        target.sort_compact_by_key(|m| m.timestamp);
        save_dispute_chat_messages(dispute_id, &target);
    }
    let _ = crate::platform::storage::delete(&dispute_chat_storage_key(&fallback_id));
}

/// Delete local encrypted peer + dispute chat transcripts (including any
/// `order-{order_id}` pre-dispute fallback) when a trade is pruned or removed (`M17`).
pub fn delete_chat_for_trade(order_id: &str, dispute_id: Option<&str>) {
    if !order_id.is_empty() {
        let _ = crate::platform::storage::delete(&chat_storage_key(order_id));
        let _ = crate::platform::storage::delete(&legacy_chat_storage_key(order_id));
        let fallback_id = format!("order-{order_id}");
        let _ = crate::platform::storage::delete(&dispute_chat_storage_key(&fallback_id));
        let _ = crate::platform::storage::delete(&legacy_dispute_chat_storage_key(&fallback_id));
    }
    if let Some(did) = dispute_id.filter(|d| !d.is_empty()) {
        let _ = crate::platform::storage::delete(&dispute_chat_storage_key(did));
        let _ = crate::platform::storage::delete(&legacy_dispute_chat_storage_key(did));
    }
}

impl ChatMsg {
    /// A message sent from here, now.
    pub fn mine(sender_hex: String, content: String, attachments: Vec<AttachmentMeta>) -> Self {
        Self {
            content,
            sender_hex,
            is_me: true,
            timestamp: crate::platform::timestamp::now_secs() as i64,
            attachments,
        }
    }

    /// Whether `msg` is already in `messages`: the same sender, time, content,
    /// and attachments. Checking attachments prevents attachment-only messages
    /// (with empty text) sent within the same second from colliding.
    pub fn is_in(messages: &[ChatMsg], msg: &ChatMsg) -> bool {
        messages.iter().any(|m| {
            m.sender_hex == msg.sender_hex
                && m.timestamp == msg.timestamp
                && m.content == msg.content
                && m.attachments == msg.attachments
        })
    }
}

/// Where a chat's history is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatHistory {
    /// With the counterparty of a trade, by the order id.
    Trade(String),
    /// With the solver of a dispute, by the dispute id — known once a
    /// solver is assigned.
    Dispute(Option<String>),
}

impl ChatHistory {
    /// What identifies this history, once it has one.
    pub fn key(&self) -> Option<String> {
        match self {
            Self::Trade(order_id) => Some(order_id.clone()),
            Self::Dispute(dispute_id) => dispute_id.clone(),
        }
    }

    /// The saved history. A dispute's keeps its own shape on disk; here it is
    /// the same message as a trade's.
    pub fn load(&self) -> Vec<ChatMsg> {
        match self {
            Self::Trade(order_id) => load_chat_messages(order_id),
            Self::Dispute(Some(dispute_id)) => load_dispute_chat_messages(dispute_id)
                .into_iter()
                .map(DisputeChatMsg::into_chat_msg)
                .collect(),
            Self::Dispute(None) => Vec::new(),
        }
    }

    /// Save the history.
    pub fn save(&self, messages: &[ChatMsg]) {
        match self {
            Self::Trade(order_id) => save_chat_messages(order_id, messages),
            Self::Dispute(Some(dispute_id)) => {
                let kept: Vec<DisputeChatMsg> =
                    messages.iter().cloned().map(DisputeChatMsg::from).collect();
                save_dispute_chat_messages(dispute_id, &kept);
            }
            Self::Dispute(None) => {}
        }
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    /// A trade's history is read at once and kept by its order id; a dispute's
    /// is not there until a solver is assigned.
    #[test]
    fn a_history_is_read_and_kept_by_its_key() {
        let trade = ChatHistory::Trade("order-1".to_string());
        assert_eq!(trade.key().as_deref(), Some("order-1"));
        let dispute = ChatHistory::Dispute(None);
        assert_eq!(dispute.key(), None);
        assert!(dispute.load().is_empty());
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisputeChatMsg {
    pub content: String,
    pub sender_hex: String,
    pub is_me: bool,
    pub timestamp: i64,
    #[serde(default)]
    pub attachment: Option<AttachmentMeta>,
}

pub fn dispute_chat_storage_key_for(account_pubkey: Option<&str>, dispute_id: &str) -> String {
    match normalized_scope(account_pubkey) {
        Some(acct) => format!("mostro/dispute-chat/{acct}/{dispute_id}"),
        None => format!("mostro/dispute-chat/{dispute_id}"),
    }
}

pub fn dispute_chat_storage_key(dispute_id: &str) -> String {
    dispute_chat_storage_key_for(None, dispute_id)
}

fn legacy_dispute_chat_storage_key(dispute_id: &str) -> String {
    format!("mostro/dispute-chat/{dispute_id}")
}

pub fn load_dispute_chat_messages(dispute_id: &str) -> Vec<DisputeChatMsg> {
    let scoped = dispute_chat_storage_key(dispute_id);
    if let Ok(raw) = crate::platform::storage::get::<String>(&scoped)
        && let Some(json) = decrypt_from_storage(&raw)
        && let Ok(parsed) = serde_json::from_str(&json)
    {
        return parsed;
    }
    let legacy = legacy_dispute_chat_storage_key(dispute_id);
    if legacy != scoped
        && let Ok(raw) = crate::platform::storage::get::<String>(&legacy)
        && let Some(json) = decrypt_from_storage(&raw)
        && let Ok(parsed) = serde_json::from_str(&json)
    {
        return parsed;
    }
    Vec::new()
}

pub fn save_dispute_chat_messages(dispute_id: &str, messages: &[DisputeChatMsg]) {
    let key = dispute_chat_storage_key(dispute_id);
    if let Ok(json) = serde_json::to_string(messages)
        && let Some(payload) = encrypt_for_storage(&json)
    {
        let _ = crate::platform::storage::set(&key, &payload);
        record_chat_storage_key(&key);
        super::chat_read_state::bump_unread_version();
    }
}

impl From<ChatMsg> for DisputeChatMsg {
    /// The other way: a dispute message keeps its first attachment.
    fn from(message: ChatMsg) -> Self {
        let ChatMsg {
            content,
            sender_hex,
            is_me,
            timestamp,
            mut attachments,
        } = message;
        Self {
            content,
            sender_hex,
            is_me,
            timestamp,
            attachment: if attachments.is_empty() { None } else { Some(attachments.swap_remove(0)) },
        }
    }
}

impl DisputeChatMsg {
    /// Whether `msg` is already in `messages`: same sender, timestamp, content,
    /// and attachment.
    pub fn is_in(messages: &[DisputeChatMsg], msg: &DisputeChatMsg) -> bool {
        messages.iter().any(|m| {
            m.sender_hex == msg.sender_hex
                && m.timestamp == msg.timestamp
                && m.content == msg.content
                && m.attachment == msg.attachment
        })
    }

    /// The same message as the trade chat's shape, for showing: its one
    /// attachment is the list.
    pub fn into_chat_msg(self) -> ChatMsg {
        let Self {
            content,
            sender_hex,
            is_me,
            timestamp,
            attachment,
        } = self;
        ChatMsg {
            content,
            sender_hex,
            is_me,
            timestamp,
            attachments: attachment.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATTACHMENT: &str = r#"{"type":"file_encrypted","blossom_url":"https://blossom/x","nonce":"000000000000000000000000","mime_type":"application/pdf","original_size":12,"filename":"a.pdf"}"#;

    /// A plain message is its text; one attachment alone goes as the spec's
    /// JSON; text with attachments goes in the envelope — and each comes back.
    #[test]
    fn a_message_round_trips_in_each_of_its_three_forms() {
        assert_eq!(encode_chat_content("hi", vec![]), "hi");
        let attachment: AttachmentMeta = serde_json::from_str(ATTACHMENT).expect("the spec's shape");
        let wire = encode_chat_content("", vec![attachment]);
        let (text, attachments) = decode_chat_content(&wire);
        assert_eq!(text, "📎 a.pdf");
        assert_eq!(attachments.len(), 1);
        let both = encode_chat_content("look", decode_chat_content(ATTACHMENT).1);
        assert!(both.starts_with('{'), "text and attachments go in the envelope");
        let (text, attachments) = decode_chat_content(&both);
        assert_eq!(text, "look");
        assert_eq!(attachments.len(), 1);
        let (text, attachments) = decode_chat_content("plain");
        assert_eq!((text.as_str(), attachments.len()), ("plain", 0));
    }

    /// A dispute message with its one attachment shows as a message with a
    /// list of one; the history's shape on disk does not change.
    #[test]
    fn a_dispute_message_shows_with_its_attachment() {
        let with = format!(
            r#"{{"content":"c","sender_hex":"ab","is_me":false,"timestamp":1,"attachment":{ATTACHMENT}}}"#
        );
        let message: DisputeChatMsg = serde_json::from_str(&with).expect("the saved shape still parses");
        assert_eq!(message.into_chat_msg().attachments.len(), 1);
        let without = r#"{"content":"c","sender_hex":"ab","is_me":false,"timestamp":1}"#;
        let message: DisputeChatMsg = serde_json::from_str(without).expect("a message without an attachment");
        assert!(message.into_chat_msg().attachments.is_empty());
        // And the trade chat's own history keeps its list.
        let history = format!(r#"[{{"content":"c","sender_hex":"ab","is_me":true,"timestamp":1,"attachments":[{ATTACHMENT}]}}]"#);
        let messages: Vec<ChatMsg> = serde_json::from_str(&history).expect("the saved shape still parses");
        assert_eq!(messages[0].attachments.len(), 1);
    }

    #[test]
    fn chat_cache_uses_stable_storage_keys_with_legacy_identity_fallback() {
        let storage_keys = nostr::key::Keys::generate();
        let epoch1_identity = nostr::key::Keys::generate();
        let payload = r#"[{"content":"hello","sender_hex":"ab","is_me":true,"timestamp":42,"attachments":[]}]"#;

        let ct = encrypt_for_storage_with_keys(payload, &storage_keys).expect("encrypt");
        assert!(ct.starts_with(CHAT_CIPHERTEXT_PREFIX));
        assert_eq!(
            decrypt_from_storage_with_keys(&ct, &storage_keys, Some(&epoch1_identity)).as_deref(),
            Some(payload)
        );
        assert!(decrypt_from_storage_with_keys(&ct, &epoch1_identity, None).is_none());

        let legacy_ct =
            encrypt_for_storage_with_keys(payload, &epoch1_identity).expect("legacy encrypt");
        assert_eq!(
            decrypt_from_storage_with_keys(&legacy_ct, &storage_keys, Some(&epoch1_identity))
                .as_deref(),
            Some(payload)
        );
    }
}
