//! Read-only Conversation-Key Chat Observer helpers for Mostro dispute mediation.
//!
//! Protocol v2 chat derives two independent HKDF keys from the buyer↔seller ECDH
//! `SharedKey`:
//! - `K_conv`: NIP-44 self-encryption key and outer `#p` tag address (read-only).
//! - `K_sign`: outer kind-14 author signing key (write capability).
//!
//! When a disputing party consents to share their trade chat transcript with a
//! solver, we export **ONLY** `K_conv` (`Shared key: <64-hex>`) — NEVER the raw
//! ECDH `SharedKey` and NEVER `K_sign` — so the observer can decrypt messages
//! without any capability to author or forge outer kind-14 events into the trade
//! chat channel.
//!
//! For backwards compatibility with in-flight disputes from older sessions,
//! import also recognizes legacy `mostro-observer-shared-key:<ecdh_hex>` strings
//! as [`ObserverKey::LegacySharedKey`] and flags them via [`ObserverKey::is_legacy`]
//! so the UI surfaces a deprecation warning.

use mostro_core::chat::{
    self, ChatMessage, SharedKey, CHAT_MAX_CLOCK_SKEW_SECS, CHAT_MAX_CONTENT_BYTES,
};
use nostr::event::Event;
use nostr::prelude::*;
use zeroize::Zeroize;

/// Standard protocol v2 read-only disclosure header (`Shared key: <64-hex-K_conv>`).
pub const OBSERVER_SHARED_KEY_HEADER: &str = "Shared key:";

/// Deprecated legacy marker prefix that previously carried a raw ECDH `SharedKey`.
/// Retained for import-only transition compatibility and Scruple txid exclusion.
pub const LEGACY_OBSERVER_KEY_PREFIX: &str = "mostro-observer-shared-key:";

/// Backwards-compatible alias for [`LEGACY_OBSERVER_KEY_PREFIX`].
pub const OBSERVER_KEY_PREFIX: &str = LEGACY_OBSERVER_KEY_PREFIX;

/// Parsed observer key imported by a dispute solver.
#[derive(Clone)]
pub enum ObserverKey {
    /// Protocol v2 read-only `K_conv` key (cannot derive `K_sign` or author kind-14).
    ConversationKey {
        conv: Keys,
        sign_pubkey: Option<PublicKey>,
    },
    /// Legacy pre-v2 raw ECDH `SharedKey` (deprecated; import-only transition path).
    LegacySharedKey(SharedKey),
}

impl ObserverKey {
    /// True if this key came from a deprecated raw-ECDH export rather than read-only `K_conv`.
    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::LegacySharedKey(_))
    }

    /// Conversation decryption key `K_conv` (never double-derives HKDF for v2 keys).
    pub fn conv_keys(&self) -> Result<Keys, String> {
        match self {
            Self::ConversationKey { conv, .. } => Ok(conv.clone()),
            Self::LegacySharedKey(shared) => shared
                .chat_keys()
                .map(|(conv, _)| conv)
                .map_err(|e| format!("observer chat key derivation failed: {e}")),
        }
    }

    /// Outer signing pubkey `pub(K_sign)` if known (present for legacy keys or when explicitly supplied).
    pub fn sign_pubkey(&self) -> Result<Option<PublicKey>, String> {
        match self {
            Self::ConversationKey { sign_pubkey, .. } => Ok(*sign_pubkey),
            Self::LegacySharedKey(shared) => shared
                .chat_keys()
                .map(|(_, sign)| Some(sign.public_key()))
                .map_err(|e| format!("observer chat key derivation failed: {e}")),
        }
    }

    /// Legacy raw ECDH secret hex for decrypting older attachments that omit per-attachment `"key"`.
    /// Always `None` for read-only `K_conv` keys.
    pub fn legacy_attachment_ecdh_hex(&self) -> Option<String> {
        match self {
            Self::ConversationKey { .. } => None,
            Self::LegacySharedKey(shared) => Some(shared.to_hex()),
        }
    }

    /// Legacy kind-1059 hydration filter (only available when a legacy raw ECDH key was imported).
    pub fn legacy_kind1059_filter(&self) -> Option<Filter> {
        match self {
            Self::ConversationKey { .. } => None,
            Self::LegacySharedKey(shared) => Some(crate::chat::chat_filter_legacy(shared)),
        }
    }
}

/// Derive ONLY the read-only `K_conv` secret hex from a trade's ECDH `SharedKey`.
/// Never returns the raw ECDH secret or `K_sign`.
pub fn export_read_only_conversation_key_hex(shared: &SharedKey) -> Result<String, String> {
    let (conv, _sign) = shared
        .chat_keys()
        .map_err(|e| format!("observer chat key derivation failed: {e}"))?;
    Ok(conv.secret_key().to_secret_hex())
}

/// Format a read-only `K_conv` observer share message directly from a trade's ECDH `SharedKey`.
///
/// Emits a single 64-hex token (`Shared key: <K_conv_hex>`) for full cross-client
/// protocol v2 interoperability.
pub fn format_observer_key_share_from_shared(shared: &SharedKey) -> Result<String, String> {
    let k_conv_hex = export_read_only_conversation_key_hex(shared)?;
    format_observer_key_share(&k_conv_hex)
}

/// Validate a 64-character hex read-only `K_conv` secret and wrap it in a clean
/// protocol v2 solver-chat share message (`Shared key: <64-hex>`).
pub fn format_observer_key_share(k_conv_hex: &str) -> Result<String, String> {
    let trimmed = k_conv_hex.trim();
    if !is_valid_hex_key(trimmed) {
        return Err("Conversation key must be a 64-character hexadecimal secret.".to_string());
    }
    let _ = SecretKey::from_hex(trimmed)
        .map_err(|e| format!("Invalid conversation key hex: {e}"))?;
    Ok(format!(
        "Read-only trade chat observer key (do not forward):\n{OBSERVER_SHARED_KEY_HEADER} {}",
        trimmed.to_ascii_lowercase()
    ))
}

/// True if a message explicitly carries an observer key header (used by Scruple
/// chat parsers so observer keys are never mistaken for 64-hex transaction IDs).
pub fn message_contains_observer_key(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains(LEGACY_OBSERVER_KEY_PREFIX)
        || lower.contains(&OBSERVER_SHARED_KEY_HEADER.to_ascii_lowercase())
}

/// Extract an explicitly tagged observer key from a dispute chat message.
///
/// Only matches explicit headers (`Shared key: <64-hex>` or legacy
/// `mostro-observer-shared-key:<64-hex>`) so unrelated 64-hex strings in chat
/// (such as Bitcoin payment hashes or Scruple txids) never trigger false
/// observer-key prompts. Preserves the legacy prefix when a legacy export is
/// detected so [`parse_observer_key`] can warn the solver.
pub fn extract_observer_shared_key(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if let Some(idx) = lower.find(LEGACY_OBSERVER_KEY_PREFIX) {
        let after = &text[idx + LEGACY_OBSERVER_KEY_PREFIX.len()..];
        let token = after
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()?;
        if is_valid_hex_key(token) {
            return Some(format!(
                "{LEGACY_OBSERVER_KEY_PREFIX}{}",
                token.to_ascii_lowercase()
            ));
        }
    }
    let header_lower = OBSERVER_SHARED_KEY_HEADER.to_ascii_lowercase();
    if let Some(idx) = lower.find(&header_lower) {
        let after = &text[idx + OBSERVER_SHARED_KEY_HEADER.len()..];
        let token = after
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()?;
        if is_valid_hex_key(token) {
            return Some(token.to_ascii_lowercase());
        }
    }
    None
}

/// Parse user-pasted or auto-detected observer key input into an [`ObserverKey`].
///
/// Accepts:
/// - `Shared key: <64-hex>` (standard protocol v2 read-only `K_conv`)
/// - Bare `<64-hex>` (treated directly as read-only `K_conv`, without double HKDF)
/// - `mostro-observer-shared-key:<64-hex>` (deprecated legacy raw ECDH key)
///
/// Rejects ambiguous pastes containing two distinct 64-hex runs without a header.
pub fn parse_observer_key(raw: &str) -> Result<ObserverKey, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Observer key is empty.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(LEGACY_OBSERVER_KEY_PREFIX) {
        let after = &trimmed[idx + LEGACY_OBSERVER_KEY_PREFIX.len()..];
        let token = after
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()
            .unwrap_or_default();
        if !is_valid_hex_key(token) {
            return Err("Legacy observer key must be a 64-character hexadecimal secret.".to_string());
        }
        let sk = SecretKey::from_hex(token)
            .map_err(|e| format!("Invalid legacy shared key hex: {e}"))?;
        return Ok(ObserverKey::LegacySharedKey(SharedKey::from_keys(Keys::new(
            sk,
        ))));
    }

    let header_lower = OBSERVER_SHARED_KEY_HEADER.to_ascii_lowercase();
    let hex_candidate = if let Some(idx) = lower.find(&header_lower) {
        let after = &trimmed[idx + OBSERVER_SHARED_KEY_HEADER.len()..];
        after
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()
            .filter(|t| is_valid_hex_key(t))
            .ok_or_else(|| {
                "Shared key header must be followed by a 64-character hexadecimal secret."
                    .to_string()
            })?
    } else {
        let mut runs = trimmed
            .split(|c: char| !c.is_ascii_hexdigit())
            .filter(|run| run.len() == 64);
        let first = runs.next().ok_or_else(|| {
            "Observer key must contain a 64-character hexadecimal secret (`Shared key: <64-hex>` or raw hex)."
                .to_string()
        })?;
        if !runs.all(|r| r.eq_ignore_ascii_case(first)) {
            return Err(
                "Input contains multiple different 64-hex keys; paste a single Shared key."
                    .to_string(),
            );
        }
        first
    };

    let sk = SecretKey::from_hex(hex_candidate)
        .map_err(|e| format!("Invalid conversation key hex: {e}"))?;
    Ok(ObserverKey::ConversationKey {
        conv: Keys::new(sk),
        sign_pubkey: None,
    })
}

/// Zeroize a mutable String holding an imported observer key in memory.
pub fn zeroize_secret_string(secret: &mut String) {
    secret.zeroize();
}

/// Decode a buyer↔seller trade chat event using an imported [`ObserverKey`].
///
/// Fails closed if `allowed_signers` is empty — inner kind-1 signatures MUST be
/// verified against the dispute's known buyer and seller trade pubkeys.
pub async fn decode_observer_chat_event(
    key: &ObserverKey,
    allowed_signers: &[PublicKey],
    event: &Event,
) -> Result<ChatMessage, String> {
    decode_observer_chat_event_at(key, allowed_signers, event, Timestamp::now().as_secs()).await
}

/// Deterministic-clock variant of [`decode_observer_chat_event`].
pub async fn decode_observer_chat_event_at(
    key: &ObserverKey,
    allowed_signers: &[PublicKey],
    event: &Event,
    now_secs: u64,
) -> Result<ChatMessage, String> {
    if allowed_signers.is_empty() {
        return Err(
            "observer verification requires known buyer/seller trade pubkeys (allowed_signers is empty)"
                .to_string(),
        );
    }

    if event.kind == Kind::PrivateDirectMessage {
        let conv = key.conv_keys()?;
        if let Some(sign_pk) = key.sign_pubkey()? {
            return chat::unwrap_chat_message(
                &conv,
                &sign_pk,
                allowed_signers,
                event,
                Timestamp::from_secs(now_secs),
            )
            .map_err(|e| e.to_string());
        }

        // Standard read-only `K_conv` mode (no `K_sign` disclosed): verify single
        // `#p = pub(K_conv)`, clock skew, size cap, outer signature, NIP-44 decrypt
        // with `K_conv`, inner kind-1 signature, AND fail-closed `allowed_signers`.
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
        if inner.created_at.as_secs() > now_secs.saturating_add(CHAT_MAX_CLOCK_SKEW_SECS) {
            return Err("inner event dated too far in the future".to_string());
        }
        if inner
            .created_at
            .as_secs()
            .abs_diff(event.created_at.as_secs())
            > CHAT_MAX_CLOCK_SKEW_SECS
        {
            return Err("inner/outer event clock skew exceeds limit".to_string());
        }
        if !allowed_signers.contains(&inner.pubkey) {
            return Err("inner event signer is not an authorized trade party".to_string());
        }
        Ok(ChatMessage {
            content: inner.content,
            sender: inner.pubkey,
            created_at: inner.created_at,
            inner_event_id: inner.id,
            outer_event_id: event.id,
        })
    } else if event.kind == Kind::GiftWrap {
        let ObserverKey::LegacySharedKey(shared) = key else {
            return Err(
                "read-only K_conv observer key cannot decrypt legacy kind-1059 gift-wrap messages"
                    .to_string(),
            );
        };
        let decrypted =
            nostr::nips::nip44::decrypt(shared.secret_key(), &event.pubkey, &event.content)
                .map_err(|e| format!("legacy observer decrypt failed: {e}"))?;
        let inner =
            Event::from_json(&decrypted).map_err(|e| format!("malformed inner event: {e}"))?;
        inner
            .verify()
            .map_err(|e| format!("invalid inner signature: {e}"))?;
        if inner.kind != Kind::TextNote {
            return Err("inner event is not kind 1 TextNote".to_string());
        }
        if !allowed_signers.contains(&inner.pubkey) {
            return Err("legacy inner event signer is not an authorized trade party".to_string());
        }
        Ok(ChatMessage {
            content: inner.content,
            sender: inner.pubkey,
            created_at: inner.created_at,
            inner_event_id: inner.id,
            outer_event_id: event.id,
        })
    } else {
        Err(format!(
            "unsupported observer event kind {}",
            event.kind.as_u16()
        ))
    }
}

/// Subscription/fetch filter for kind-14 messages in an observed conversation.
/// Uses `authors = [pub(K_sign)]` when known, else `#p = [pub(K_conv)]`.
pub fn observer_chat_filter(key: &ObserverKey) -> Result<Filter, String> {
    if let Some(sign_pk) = key.sign_pubkey()? {
        return Ok(chat::chat_filter(sign_pk));
    }
    let conv = key.conv_keys()?;
    Ok(Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .pubkey(conv.public_key()))
}

fn is_valid_hex_key(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn observer_k_conv_disclosure_is_read_only_cross_client_and_fail_closed() {
        let buyer = Keys::generate();
        let seller = Keys::generate();
        let intruder = Keys::generate();
        let shared = SharedKey::derive(buyer.secret_key(), &seller.public_key()).unwrap();
        let (expected_conv, expected_sign) = shared.chat_keys().unwrap();

        // Export MUST yield K_conv only — NEVER raw ECDH SharedKey or K_sign.
        let mut exported_hex = export_read_only_conversation_key_hex(&shared).unwrap();
        assert_eq!(exported_hex, expected_conv.secret_key().to_secret_hex());
        assert_ne!(exported_hex, shared.to_hex());
        assert_ne!(exported_hex, expected_sign.secret_key().to_secret_hex());

        let msg_text = format_observer_key_share_from_shared(&shared).unwrap();
        assert!(msg_text.contains("Shared key: "));
        assert!(message_contains_observer_key(&msg_text));
        let extracted = extract_observer_shared_key(&msg_text).expect("must extract");
        assert_eq!(extracted, exported_hex);

        // Parse directly as read-only K_conv (no double HKDF).
        let imported = parse_observer_key(&extracted).unwrap();
        assert!(!imported.is_legacy());
        assert_eq!(
            imported.conv_keys().unwrap().public_key(),
            expected_conv.public_key()
        );
        assert!(imported.sign_pubkey().unwrap().is_none());
        assert!(imported.legacy_attachment_ecdh_hex().is_none());

        // Also accepts pasting the full `Shared key: <hex>` message directly.
        let imported_from_msg = parse_observer_key(&msg_text).unwrap();
        assert!(!imported_from_msg.is_legacy());
        assert_eq!(
            imported_from_msg.conv_keys().unwrap().public_key(),
            expected_conv.public_key()
        );

        let wire_event = crate::chat::encode_chat_event(&buyer, &shared, "Sent bank receipt #42")
            .await
            .unwrap();

        // Authorized trade party decrypts cleanly.
        let allowed = [buyer.public_key(), seller.public_key()];
        let decoded = decode_observer_chat_event(&imported, &allowed, &wire_event)
            .await
            .expect("observer must decrypt buyer msg");
        assert_eq!(decoded.content, "Sent bank receipt #42");
        assert_eq!(decoded.sender, buyer.public_key());

        // Fail-closed: empty allowed_signers MUST be rejected.
        assert!(
            decode_observer_chat_event(&imported, &[], &wire_event)
                .await
                .is_err(),
            "observer must fail closed when allowed_signers is empty"
        );

        // Unauthorized inner signer MUST be rejected even if outer uses K_conv.
        let intruder_event =
            chat::wrap_chat_message(&intruder, &expected_conv, &expected_sign, "spoof")
                .await
                .unwrap();
        assert!(
            decode_observer_chat_event(&imported, &allowed, &intruder_event)
                .await
                .is_err(),
            "observer must reject non-party inner signer"
        );

        // Observer holding K_conv CANNOT author an outer event as pub(K_sign).
        let observer_conv = imported.conv_keys().unwrap();
        let forged_outer =
            chat::wrap_chat_message(&buyer, &observer_conv, &observer_conv, "forged")
                .await
                .unwrap();
        assert_ne!(forged_outer.pubkey, expected_sign.public_key());
        assert!(
            chat::unwrap_chat_message(
                &expected_conv,
                &expected_sign.public_key(),
                &allowed,
                &forged_outer,
                Timestamp::now(),
            )
            .is_err()
        );

        // Zeroize wipes the heap string.
        zeroize_secret_string(&mut exported_hex);
        assert!(exported_hex.is_empty());
    }

    #[tokio::test]
    async fn legacy_observer_key_import_warns_and_still_enforces_allowed_signers() {
        let buyer = Keys::generate();
        let seller = Keys::generate();
        let shared = SharedKey::derive(buyer.secret_key(), &seller.public_key()).unwrap();
        let legacy_msg = format!(
            "Read-only trade chat observer key:\n{LEGACY_OBSERVER_KEY_PREFIX}{}",
            shared.to_hex()
        );
        let extracted = extract_observer_shared_key(&legacy_msg).expect("extract legacy");
        let parsed = parse_observer_key(&extracted).expect("parse legacy");
        assert!(parsed.is_legacy());
        assert_eq!(parsed.legacy_attachment_ecdh_hex(), Some(shared.to_hex()));

        let wire_event = crate::chat::encode_chat_event(&seller, &shared, "Legacy path msg")
            .await
            .unwrap();
        let allowed = [buyer.public_key(), seller.public_key()];
        let decoded = decode_observer_chat_event(&parsed, &allowed, &wire_event)
            .await
            .expect("legacy observer decrypt");
        assert_eq!(decoded.content, "Legacy path msg");
        assert!(decode_observer_chat_event(&parsed, &[], &wire_event).await.is_err());
    }

    #[test]
    fn extract_ignores_bare_64_hex_txids_and_parse_rejects_ambiguous_double_paste() {
        let txid = "aa".repeat(32);
        let other = "bb".repeat(32);
        assert!(extract_observer_shared_key(&format!("Here is my txid: {txid}")).is_none());
        assert_eq!(
            extract_observer_shared_key(&format!("Shared key: {txid}")),
            Some(txid.clone())
        );
        // Manual paste rejects two distinct 64-hex keys.
        assert!(parse_observer_key(&format!("{txid} {other}")).is_err());
    }

    #[tokio::test]
    async fn observer_rejects_excessive_inner_outer_clock_skew() {
        let buyer = Keys::generate();
        let seller = Keys::generate();
        let shared = SharedKey::derive(buyer.secret_key(), &seller.public_key()).unwrap();
        let (conv, sign) = shared.chat_keys().unwrap();
        let imported = parse_observer_key(&conv.secret_key().to_secret_hex()).unwrap();
        let allowed = [buyer.public_key(), seller.public_key()];

        // Craft a kind-14 outer event whose inner kind-1 rumor timestamp is 1 hour off
        // from the outer event's timestamp (> CHAT_MAX_CLOCK_SKEW_SECS = 900s, `M11`).
        let now = Timestamp::now().as_secs();
        let skewed_inner = EventBuilder::new(Kind::TextNote, "backdated message")
            .custom_created_at(Timestamp::from(now.saturating_sub(3600)))
            .finalize(&buyer)
            .unwrap();
        let ct = nostr::nips::nip44::encrypt(
            conv.secret_key(),
            &conv.public_key(),
            skewed_inner.as_json(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let outer = EventBuilder::new(Kind::PrivateDirectMessage, ct)
            .custom_created_at(Timestamp::from(now))
            .tag(Tag::public_key(conv.public_key()))
            .finalize(&sign)
            .unwrap();

        let err = decode_observer_chat_event(&imported, &allowed, &outer)
            .await
            .unwrap_err();
        assert!(
            err.contains("clock skew"),
            "expected clock skew rejection, got: {err}"
        );
    }
}
