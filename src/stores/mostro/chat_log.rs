//! A Mostro chat's messages: the wire form of a message that carries
//! attachments, and the history kept on the device.

use super::encrypted_attachment::AttachmentMeta;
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
#[allow(dead_code)]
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

pub fn chat_storage_key(order_id: &str) -> String {
    format!("mostro/chat/{order_id}")
}

pub fn load_chat_messages(order_id: &str) -> Vec<ChatMsg> {
    let key = chat_storage_key(order_id);
    crate::platform::storage::get::<String>(&key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_chat_messages(order_id: &str, messages: &[ChatMsg]) {
    let key = chat_storage_key(order_id);
    if let Ok(json) = serde_json::to_string(messages) {
        let _ = crate::platform::storage::set(&key, &json);
    }
}

pub fn is_dup_chat_msg(messages: &[ChatMsg], msg: &ChatMsg) -> bool {
    messages.iter().any(|m| {
        m.sender_hex == msg.sender_hex && m.timestamp == msg.timestamp && m.content == msg.content
    })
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

pub fn dispute_chat_storage_key(dispute_id: &str) -> String {
    format!("mostro/dispute-chat/{dispute_id}")
}

pub fn load_dispute_chat_messages(dispute_id: &str) -> Vec<DisputeChatMsg> {
    let key = dispute_chat_storage_key(dispute_id);
    crate::platform::storage::get::<String>(&key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_dispute_chat_messages(dispute_id: &str, messages: &[DisputeChatMsg]) {
    let key = dispute_chat_storage_key(dispute_id);
    if let Ok(json) = serde_json::to_string(messages) {
        let _ = crate::platform::storage::set(&key, &json);
    }
}

pub fn is_dup_dispute_msg(messages: &[DisputeChatMsg], msg: &DisputeChatMsg) -> bool {
    messages.iter().any(|m| {
        m.sender_hex == msg.sender_hex && m.timestamp == msg.timestamp && m.content == msg.content
    })
}

impl DisputeChatMsg {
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
}
