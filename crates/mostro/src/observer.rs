//! Read-only Shared-Key Chat Observer helpers for Mostro dispute mediation.
//!
//! Lets a disputing party explicitly share their trade's ECDH `SharedKey` hex
//! over their encrypted solver chat channel so the assigned solver can observe
//! the buyer↔seller trade chat transcript and encrypted Blossom attachments in
//! read-only mode, with explicit `zeroize` cleanup when leaving the dispute.

use mostro_core::chat::{self, ChatMessage, SharedKey, CHAT_MAX_CLOCK_SKEW_SECS, CHAT_MAX_CONTENT_BYTES};
use nostr::event::Event;
use nostr::prelude::*;
use zeroize::Zeroize;

/// Structured marker prefix emitted when a user shares their trade chat key with a solver.
pub const OBSERVER_KEY_PREFIX: &str = "mostro-observer-shared-key:";

/// Validate a 64-character lowercase/uppercase hex ECDH shared key and wrap it
/// in a clean solver-chat message.
pub fn format_observer_key_share(shared_key_hex: &str) -> Result<String, String> {
    let trimmed = shared_key_hex.trim();
    let _ = parse_observer_shared_key(trimmed)?;
    Ok(format!(
        "Read-only trade chat observer key (do not forward):\n{OBSERVER_KEY_PREFIX}{}",
        trimmed.to_ascii_lowercase()
    ))
}

/// Extract a valid 64-hex shared key from either a structured share message
/// (`mostro-observer-shared-key:<64-hex>`) or a raw pasted 64-hex secret key.
pub fn extract_observer_shared_key(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Some(idx) = trimmed.to_ascii_lowercase().find(OBSERVER_KEY_PREFIX) {
        let after = &trimmed[idx + OBSERVER_KEY_PREFIX.len()..];
        let token = after
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()?;
        if is_valid_hex_key(token) {
            return Some(token.to_ascii_lowercase());
        }
    }
    if is_valid_hex_key(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }
    None
}

/// Parse a 64-hex shared secret into a `mostro_core::chat::SharedKey`.
pub fn parse_observer_shared_key(raw: &str) -> Result<SharedKey, String> {
    let trimmed = raw.trim();
    if !is_valid_hex_key(trimmed) {
        return Err("Shared key must be a 64-character hexadecimal secret.".to_string());
    }
    let sk = SecretKey::from_hex(trimmed)
        .map_err(|e| format!("Invalid shared key hex: {e}"))?;
    Ok(SharedKey::from_keys(Keys::new(sk)))
}

/// Zeroize a mutable String holding an imported observer shared key in memory.
pub fn zeroize_secret_string(secret: &mut String) {
    secret.zeroize();
}

/// Decode a buyer↔seller trade chat event (kind 14 or legacy kind 1059) using
/// an imported observer `SharedKey`.
///
/// When `allowed_signers` is non-empty (normal solver dispute view where buyer
/// & seller trade pubkeys are known from `SolverDisputeInfo`), enforces strict
/// inner-signer authentication via [`crate::chat::decode_chat_event`].
/// When `allowed_signers` is empty (manual observer inspection before claiming),
/// verifies outer author `pub(K_sign)`, single `p` tag `pub(K_conv)`, outer
/// signature, and inner `Kind::TextNote` signature.
pub async fn decode_observer_chat_event(
    shared: &SharedKey,
    allowed_signers: &[PublicKey],
    event: &Event,
) -> Result<ChatMessage, String> {
    decode_observer_chat_event_at(shared, allowed_signers, event, Timestamp::now().as_secs()).await
}

/// Deterministic-clock variant of [`decode_observer_chat_event`].
pub async fn decode_observer_chat_event_at(
    shared: &SharedKey,
    allowed_signers: &[PublicKey],
    event: &Event,
    now_secs: u64,
) -> Result<ChatMessage, String> {
    let (conv, sign) = shared
        .chat_keys()
        .map_err(|e| format!("observer chat key derivation failed: {e}"))?;
    let sign_pk = sign.public_key();

    if !allowed_signers.is_empty() {
        return crate::chat::decode_chat_event_at(shared, &sign_pk, allowed_signers, event, now_secs).await;
    }

    if event.kind == Kind::PrivateDirectMessage {
        if event.pubkey != sign_pk {
            return Err("outer event is not authored by conversation signing key".to_string());
        }
        let mut p_tags = event.tags.iter().filter(|t| t.kind() == "p");
        match (p_tags.next().and_then(|t| t.content()), p_tags.next()) {
            (Some(pk), None) if pk == conv.public_key().to_hex() => {}
            _ => return Err("outer event missing exact conversation p tag".to_string()),
        }
        if event.created_at.as_secs() > now_secs.saturating_add(CHAT_MAX_CLOCK_SKEW_SECS) {
            return Err("outer event dated too far in the future".to_string());
        }
        if event.content.len() > CHAT_MAX_CONTENT_BYTES {
            return Err("encrypted payload exceeds size limit".to_string());
        }
        event
            .verify()
            .map_err(|e| format!("invalid outer signature: {e}"))?;
        let decrypted =
            nostr::nips::nip44::decrypt(conv.secret_key(), &conv.public_key(), &event.content)
                .map_err(|e| format!("observer decrypt failed: {e}"))?;
        let inner =
            Event::from_json(&decrypted).map_err(|e| format!("malformed inner event: {e}"))?;
        inner
            .verify()
            .map_err(|e| format!("invalid inner signature: {e}"))?;
        if inner.kind != Kind::TextNote {
            return Err("inner event is not kind 1 TextNote".to_string());
        }
        Ok(ChatMessage {
            content: inner.content,
            sender: inner.pubkey,
            created_at: inner.created_at,
            inner_event_id: inner.id,
            outer_event_id: event.id,
        })
    } else if event.kind == Kind::GiftWrap {
        let decrypted = nostr::nips::nip44::decrypt(
            shared.secret_key(),
            &event.pubkey,
            &event.content,
        )
        .map_err(|e| format!("legacy observer decrypt failed: {e}"))?;
        let inner =
            Event::from_json(&decrypted).map_err(|e| format!("malformed inner event: {e}"))?;
        inner
            .verify()
            .map_err(|e| format!("invalid inner signature: {e}"))?;
        if inner.kind != Kind::TextNote {
            return Err("inner event is not kind 1 TextNote".to_string());
        }
        Ok(ChatMessage {
            content: inner.content,
            sender: inner.pubkey,
            created_at: inner.created_at,
            inner_event_id: inner.id,
            outer_event_id: event.id,
        })
    } else {
        Err(format!("unsupported observer event kind {}", event.kind.as_u16()))
    }
}

/// Subscription filter for live kind-14 messages in an observed conversation.
pub fn observer_chat_filter(shared: &SharedKey) -> Result<Filter, String> {
    let (_, sign) = shared
        .chat_keys()
        .map_err(|e| format!("observer chat key derivation failed: {e}"))?;
    Ok(chat::chat_filter(sign.public_key()))
}

fn is_valid_hex_key(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn observer_key_share_extract_decrypt_and_zeroize() {
        let buyer = Keys::generate();
        let seller = Keys::generate();
        let shared = SharedKey::derive(buyer.secret_key(), &seller.public_key()).unwrap();
        let mut exported_hex = shared.to_hex();

        let msg_text = format_observer_key_share(&exported_hex).unwrap();
        let extracted = extract_observer_shared_key(&msg_text).expect("must extract");
        assert_eq!(extracted, exported_hex);

        let imported = parse_observer_shared_key(&extracted).unwrap();
        let wire_event = crate::chat::encode_chat_event(&buyer, &shared, "Sent bank receipt #42")
            .await
            .unwrap();

        let decoded = decode_observer_chat_event(
            &imported,
            &[buyer.public_key(), seller.public_key()],
            &wire_event,
        )
        .await
        .expect("observer must decrypt buyer msg");
        assert_eq!(decoded.content, "Sent bank receipt #42");
        assert_eq!(decoded.sender, buyer.public_key());

        // Also works without pre-known signers when manually inspecting
        let decoded_open = decode_observer_chat_event(&imported, &[], &wire_event)
            .await
            .expect("open observer decrypt");
        assert_eq!(decoded_open.content, "Sent bank receipt #42");

        // Zeroize wipes the heap string
        zeroize_secret_string(&mut exported_hex);
        assert!(exported_hex.is_empty());
    }
}
