//! NIP-AC: Ephemeral Gift-Wrapped WebRTC Audio & Video Call Signaling.
//!
//! Wire format and deterministic tie-breaking primitives for real-time peer-to-peer
//! and mesh group WebRTC calls over Nostr:
//!
//! - **Outer transport (`kind:21059`)**: Direct ephemeral NIP-44 gift wrap
//!   encrypted with a fresh per-message ephemeral keypair to the recipient's
//!   public key — **no intermediate `kind:13` seal**, real-time `created_at`
//!   (no multi-day timestamp jitter), and strictly a single `["p", recipient]`
//!   tag (no `expiration` tag).
//! - **Inner signaling events (`kinds 25050–25055`)**: Signed by the caller's
//!   real identity key with real-time `created_at`, cryptographically verified
//!   on both outer and inner envelopes, and bounded to a strict `<= 20s`
//!   freshness window plus startup replay cutoff (`init_timestamp - 20s`).
//! - **Opposite deterministic tie-breakers**:
//!   - Initial callee-to-callee group mesh: **lower** pubkey initiates.
//!   - Mid-call `kind:25055` renegotiation glare: **higher** pubkey wins; lower
//!     rolls back its local description before answering.

use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind, Tag};
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip44::{self, Version as Nip44Version};
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};

/// Outer ephemeral NIP-44 gift wrap carrying a signed NIP-AC signaling event.
pub const KIND_CALL_WRAP: u16 = 21059;
/// Inner signed WebRTC call offer (`SDP` offer + `call-type`).
pub const KIND_CALL_OFFER: u16 = 25050;
/// Inner signed WebRTC call answer (`SDP` answer).
pub const KIND_CALL_ANSWER: u16 = 25051;
/// Inner signed WebRTC trickle ICE candidate (`IceCandidatePayload` JSON).
pub const KIND_ICE_CANDIDATE: u16 = 25052;
/// Inner signed WebRTC call hangup.
pub const KIND_CALL_HANGUP: u16 = 25053;
/// Inner signed WebRTC call reject (decline / busy).
pub const KIND_CALL_REJECT: u16 = 25054;
/// Inner signed mid-call WebRTC SDP renegotiation (offer or answer).
pub const KIND_CALL_RENEGOTIATE: u16 = 25055;

/// Strict maximum age and future clock skew tolerated for NIP-AC signaling events.
pub const MAX_EVENT_AGE_SECONDS: u64 = 20;
/// Outgoing/incoming ring timeout before abandoning an unanswered call.
pub const RING_TIMEOUT_SECS: u64 = 60;
/// Hard ring watchdog deadline backing up the 60-second ring timeout.
pub const RING_WATCHDOG_SECS: u64 = 65;
/// Maximum duration allowed in `Connecting` before timing out the session.
pub const CONNECTING_TIMEOUT_SECS: u64 = 30;
/// Maximum ciphertext byte size accepted on an outer `kind:21059` wrap before decrypting.
pub const MAX_WRAP_CIPHERTEXT_BYTES: usize = 128 * 1024;

/// Maximum call identifier byte length accepted on send/receive.
const MAX_CALL_ID_BYTES: usize = 128;
/// Maximum optional reason / group identifier length accepted on receive.
const MAX_META_TAG_BYTES: usize = 128;

/// Media modality requested for a NIP-AC call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallType {
    Voice,
    Video,
}

impl CallType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Video => "video",
        }
    }

    pub fn from_str_opt(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "voice" => Some(Self::Voice),
            "video" => Some(Self::Video),
            _ => None,
        }
    }
}

/// Wire payload for `kind:25052` trickle ICE candidates matching `RTCIceCandidateInit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidatePayload {
    pub candidate: String,
    #[serde(rename = "sdpMid", default)]
    pub sdp_mid: Option<String>,
    #[serde(rename = "sdpMLineIndex", default)]
    pub sdp_m_line_index: Option<u16>,
}

/// Parsed inner NIP-AC signaling payload (`kinds 25050–25055`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallSignal {
    Offer {
        call_id: String,
        call_type: CallType,
        sdp: String,
        recipients: Vec<String>,
        group_id: Option<String>,
    },
    Answer {
        call_id: String,
        sdp: String,
    },
    IceCandidate {
        call_id: String,
        candidate: IceCandidatePayload,
    },
    Hangup {
        call_id: String,
        reason: Option<String>,
    },
    Reject {
        call_id: String,
        reason: Option<String>,
    },
    Renegotiate {
        call_id: String,
        sdp: String,
        sdp_type: String,
    },
}

impl CallSignal {
    /// Call session identifier carried in the `["call-id", ...]` tag.
    pub fn call_id(&self) -> &str {
        match self {
            Self::Offer { call_id, .. }
            | Self::Answer { call_id, .. }
            | Self::IceCandidate { call_id, .. }
            | Self::Hangup { call_id, .. }
            | Self::Reject { call_id, .. }
            | Self::Renegotiate { call_id, .. } => call_id,
        }
    }

    /// NIP-AC inner event kind number (`25050`–`25055`).
    pub fn kind(&self) -> u16 {
        match self {
            Self::Offer { .. } => KIND_CALL_OFFER,
            Self::Answer { .. } => KIND_CALL_ANSWER,
            Self::IceCandidate { .. } => KIND_ICE_CANDIDATE,
            Self::Hangup { .. } => KIND_CALL_HANGUP,
            Self::Reject { .. } => KIND_CALL_REJECT,
            Self::Renegotiate { .. } => KIND_CALL_RENEGOTIATE,
        }
    }
}

/// Cryptographically verified NIP-AC signaling message extracted from a `kind:21059` wrap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCallEnvelope {
    pub sender_pubkey: String,
    pub recipient_pubkeys: Vec<String>,
    pub created_at: u64,
    pub inner_event_id: String,
    pub signal: CallSignal,
}

// ---------------------------------------------------------------------------
// Pure glare & mesh tie-breakers
// ---------------------------------------------------------------------------

/// Initial callee-to-callee group mesh tie-breaker: the **lower** lexicographical
/// pubkey initiates the peer connection offer toward the higher peer.
pub fn should_initiate_initial_mesh(local_pk: &str, peer_pk: &str) -> bool {
    let local = local_pk.trim().to_ascii_lowercase();
    let peer = peer_pk.trim().to_ascii_lowercase();
    !local.is_empty() && !peer.is_empty() && local < peer
}

/// Mid-call `kind:25055` renegotiation glare tie-breaker: the **higher**
/// lexicographical pubkey wins glare; the lower pubkey rolls back its local
/// description before applying the remote offer and sending an answer.
pub fn wins_renegotiation_glare(local_pk: &str, peer_pk: &str) -> bool {
    let local = local_pk.trim().to_ascii_lowercase();
    let peer = peer_pk.trim().to_ascii_lowercase();
    !local.is_empty() && !peer.is_empty() && local > peer
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

fn validate_call_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Missing or empty 'call-id' tag".to_string());
    }
    if trimmed.len() > MAX_CALL_ID_BYTES {
        return Err(format!(
            "'call-id' exceeds maximum length ({} > {MAX_CALL_ID_BYTES})",
            trimmed.len()
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("'call-id' must not contain control characters".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_optional_meta(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= MAX_META_TAG_BYTES && !s.chars().any(|c| c.is_control()))
        .map(str::to_string)
}

fn validate_sdp_type(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "offer" => Ok("offer"),
        "answer" => Ok("answer"),
        other => Err(format!(
            "Invalid 'sdp-type' value '{other}': expected 'offer' or 'answer'"
        )),
    }
}

/// Enforce the strict NIP-AC freshness window (`|event_ts - now| <= 20s`) and
/// startup replay cutoff (`event_ts >= init_timestamp - 20s` when `init_timestamp > 0`).
pub fn validate_call_timestamp(
    event_ts_secs: u64,
    now_secs: u64,
    init_timestamp_secs: u64,
) -> Result<(), String> {
    let min_fresh = now_secs.saturating_sub(MAX_EVENT_AGE_SECONDS);
    let max_fresh = now_secs.saturating_add(MAX_EVENT_AGE_SECONDS);
    if event_ts_secs < min_fresh {
        return Err(format!(
            "NIP-AC signaling event is stale ({event_ts_secs} < {min_fresh})"
        ));
    }
    if event_ts_secs > max_fresh {
        return Err(format!(
            "NIP-AC signaling event timestamp exceeds future skew limit ({event_ts_secs} > {max_fresh})"
        ));
    }
    if init_timestamp_secs > 0 {
        let min_init = init_timestamp_secs.saturating_sub(MAX_EVENT_AGE_SECONDS);
        if event_ts_secs < min_init {
            return Err(format!(
                "NIP-AC signaling event predates watcher startup cutoff ({event_ts_secs} < {min_init})"
            ));
        }
    }
    Ok(())
}

/// Validate the outer `kind:21059` ephemeral gift wrap **before** calling NIP-44 decrypt:
/// - `kind == 21059`
/// - non-empty ciphertext and `content.len() <= MAX_WRAP_CIPHERTEXT_BYTES`
/// - outer `p` tag(s) bind strictly to `expected_recipient`
/// - strict freshness and `init_timestamp - 20s` replay cutoff
/// - valid BIP-340 Schnorr signature and event ID (`outer.verify()`)
pub fn validate_outer_call_wrap(
    outer: &Event,
    expected_recipient: PublicKey,
    now_secs: u64,
    init_timestamp_secs: u64,
) -> Result<(), String> {
    if outer.kind != Kind::Custom(KIND_CALL_WRAP) {
        return Err(format!(
            "Expected kind {KIND_CALL_WRAP} call wrap, got kind {}",
            outer.kind.as_u16()
        ));
    }
    if outer.content.is_empty() {
        return Err("Call wrap ciphertext content is empty".to_string());
    }
    if outer.content.len() > MAX_WRAP_CIPHERTEXT_BYTES {
        return Err(format!(
            "Call wrap ciphertext exceeds maximum size ({} > {MAX_WRAP_CIPHERTEXT_BYTES} bytes)",
            outer.content.len()
        ));
    }
    let mut outer_p_tags = outer.tags.public_keys();
    let Some(first_recipient) = outer_p_tags.next() else {
        return Err("Outer call wrap missing recipient 'p' tag".to_string());
    };
    if first_recipient != expected_recipient
        || outer_p_tags.any(|pk| pk != expected_recipient)
    {
        return Err("Outer call wrap 'p' tag does not match local recipient".to_string());
    }
    validate_call_timestamp(outer.created_at.as_secs(), now_secs, init_timestamp_secs)?;
    outer
        .verify()
        .map_err(|e| format!("Outer call wrap signature verification failed: {e}"))?;
    Ok(())
}

fn find_tag_value<'a>(event: &'a Event, name: &str) -> Option<&'a str> {
    event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some(name) {
            slice.get(1).map(String::as_str)
        } else {
            None
        }
    })
}

fn collect_recipient_pubkeys(event: &Event) -> Vec<String> {
    let mut recipients = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("p")
            && let Some(raw_pk) = slice.get(1)
            && let Ok(parsed) = PublicKey::parse(raw_pk.trim())
        {
            let hex = parsed.to_hex();
            if !recipients.contains(&hex) {
                recipients.push(hex);
            }
        }
    }
    recipients
}

// ---------------------------------------------------------------------------
// Outbound builders & ephemeral gift-wrapping
// ---------------------------------------------------------------------------

/// Build an unsigned NIP-AC inner signaling [`EventBuilder`] (`kinds 25050–25055`)
/// with real-time `created_at` (`now_secs`), required `call-id` & `p` tags, and
/// descriptive `alt` tag on send.
pub fn build_inner_call_event_builder(
    signal: &CallSignal,
    recipient_pubkeys: &[PublicKey],
    now_secs: u64,
) -> Result<EventBuilder, String> {
    let call_id = validate_call_id(signal.call_id())?;

    let mut all_recipients: Vec<PublicKey> = Vec::with_capacity(recipient_pubkeys.len());
    for &pk in recipient_pubkeys {
        if !all_recipients.contains(&pk) {
            all_recipients.push(pk);
        }
    }
    if let CallSignal::Offer { recipients, .. } = signal {
        for raw in recipients {
            let pk = PublicKey::parse(raw.trim())
                .map_err(|e| format!("Invalid offer recipient pubkey '{raw}': {e}"))?;
            if !all_recipients.contains(&pk) {
                all_recipients.push(pk);
            }
        }
    }
    if all_recipients.is_empty() {
        return Err("Call signaling event requires at least one recipient pubkey".to_string());
    }

    let mut tags: Vec<Tag> = Vec::with_capacity(all_recipients.len() + 4);
    tags.push(Tag::custom("call-id", [call_id]));
    for pk in &all_recipients {
        tags.push(Tag::public_key(*pk));
    }

    let (kind, content, alt) = match signal {
        CallSignal::Offer {
            call_type,
            sdp,
            group_id,
            ..
        } => {
            if sdp.trim().is_empty() {
                return Err("Call offer SDP cannot be empty".to_string());
            }
            tags.push(Tag::custom("call-type", [call_type.as_str()]));
            if let Some(gid) = validate_optional_meta(group_id.as_deref()) {
                tags.push(Tag::custom("group-id", [gid]));
            }
            let alt = match call_type {
                CallType::Voice => "Encrypted voice call offer",
                CallType::Video => "Encrypted video call offer",
            };
            (KIND_CALL_OFFER, sdp.clone(), alt)
        }
        CallSignal::Answer { sdp, .. } => {
            if sdp.trim().is_empty() {
                return Err("Call answer SDP cannot be empty".to_string());
            }
            (KIND_CALL_ANSWER, sdp.clone(), "Encrypted call answer")
        }
        CallSignal::IceCandidate { candidate, .. } => {
            let json = serde_json::to_string(candidate)
                .map_err(|e| format!("Failed to serialize ICE candidate: {e}"))?;
            (KIND_ICE_CANDIDATE, json, "Encrypted call ICE candidate")
        }
        CallSignal::Hangup { reason, .. } => {
            if let Some(r) = validate_optional_meta(reason.as_deref()) {
                tags.push(Tag::custom("reason", [r]));
            }
            (KIND_CALL_HANGUP, String::new(), "Encrypted call hangup")
        }
        CallSignal::Reject { reason, .. } => {
            if let Some(r) = validate_optional_meta(reason.as_deref()) {
                tags.push(Tag::custom("reason", [r]));
            }
            (KIND_CALL_REJECT, String::new(), "Encrypted call reject")
        }
        CallSignal::Renegotiate { sdp, sdp_type, .. } => {
            if sdp.trim().is_empty() {
                return Err("Call renegotiation SDP cannot be empty".to_string());
            }
            let clean_sdp_type = validate_sdp_type(sdp_type)?;
            tags.push(Tag::custom("sdp-type", [clean_sdp_type]));
            (
                KIND_CALL_RENEGOTIATE,
                sdp.clone(),
                "Encrypted call renegotiation",
            )
        }
    };

    tags.push(Tag::custom("alt", [alt]));

    Ok(EventBuilder::new(Kind::Custom(kind), content)
        .tags(tags)
        .custom_created_at(Timestamp::from(now_secs)))
}

/// Encrypt a signed inner NIP-AC signaling event directly into an ephemeral
/// `kind:21059` gift wrap for `recipient_pubkey` (NO `kind:13` seal, real-time
/// `created_at`, and strictly a single `["p", recipient_hex]` outer tag).
pub fn wrap_signed_inner_call_event(
    inner_event: &Event,
    recipient_pubkey: PublicKey,
    now_secs: u64,
) -> Result<Event, String> {
    let inner_json = inner_event.as_json();
    let ephemeral = Keys::generate();
    let ciphertext = nip44::encrypt(
        ephemeral.secret_key(),
        &recipient_pubkey,
        &inner_json,
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 encryption of call signaling event failed: {e}"))?;
    if ciphertext.len() > MAX_WRAP_CIPHERTEXT_BYTES {
        return Err(format!(
            "Encrypted call wrap exceeds maximum size ({} > {MAX_WRAP_CIPHERTEXT_BYTES} bytes)",
            ciphertext.len()
        ));
    }
    EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), ciphertext)
        .tag(Tag::public_key(recipient_pubkey))
        .custom_created_at(Timestamp::from(now_secs))
        .finalize(&ephemeral)
        .map_err(|e| format!("Failed signing ephemeral call wrap: {e}"))
}

/// Sign an inner NIP-AC signaling event with `sender_keys` and wrap it directly
/// into an ephemeral `kind:21059` gift wrap for `recipient_pubkey`.
pub fn build_and_wrap_call_signal(
    sender_keys: &Keys,
    recipient_pubkey: PublicKey,
    all_recipients: &[PublicKey],
    signal: &CallSignal,
    now_secs: u64,
) -> Result<Event, String> {
    let effective_recipients: Vec<PublicKey> = if all_recipients.is_empty() {
        vec![recipient_pubkey]
    } else {
        all_recipients.to_vec()
    };
    let inner = build_inner_call_event_builder(signal, &effective_recipients, now_secs)?
        .finalize(sender_keys)
        .map_err(|e| format!("Failed signing inner call signaling event: {e}"))?;
    wrap_signed_inner_call_event(&inner, recipient_pubkey, now_secs)
}

// ---------------------------------------------------------------------------
// Inbound verification & parsing
// ---------------------------------------------------------------------------

/// Cryptographically verify and parse a signed inner NIP-AC event (`25050`–`25055`).
///
/// Enforces:
/// - `inner.verify()` BIP-340 signature + event ID verification
/// - `<= 20s` timestamp freshness and `init_timestamp - 20s` startup cutoff
/// - inner `p` tags include `expected_recipient` (unless `inner.pubkey == expected_recipient`
///   for multi-device self-copies)
/// - valid `call-id` tag and kind-specific fields
/// - `alt` tag is intentionally **never** required on receive
pub fn parse_verified_inner_event(
    inner: &Event,
    expected_recipient: PublicKey,
    now_secs: u64,
    init_timestamp_secs: u64,
) -> Result<VerifiedCallEnvelope, String> {
    inner
        .verify()
        .map_err(|e| format!("Inner call signaling signature verification failed: {e}"))?;
    validate_call_timestamp(inner.created_at.as_secs(), now_secs, init_timestamp_secs)?;

    let call_id = find_tag_value(inner, "call-id")
        .ok_or_else(|| "Inner call signaling event missing 'call-id' tag".to_string())
        .and_then(validate_call_id)?;
    let recipient_pubkeys = collect_recipient_pubkeys(inner);
    let expected_hex = expected_recipient.to_hex();
    let sender_hex = inner.pubkey.to_hex();
    let is_self_copy = sender_hex == expected_hex;
    if !is_self_copy && !recipient_pubkeys.contains(&expected_hex) {
        return Err(
            "Inner call signaling event 'p' tags do not include local recipient".to_string(),
        );
    }

    let signal = match inner.kind.as_u16() {
        KIND_CALL_OFFER => {
            let call_type = find_tag_value(inner, "call-type")
                .and_then(CallType::from_str_opt)
                .ok_or_else(|| {
                    "Call offer missing valid 'call-type' tag ('voice' or 'video')".to_string()
                })?;
            if inner.content.trim().is_empty() {
                return Err("Call offer SDP content is empty".to_string());
            }
            let group_id = validate_optional_meta(
                find_tag_value(inner, "group-id").or_else(|| find_tag_value(inner, "h")),
            );
            CallSignal::Offer {
                call_id,
                call_type,
                sdp: inner.content.clone(),
                recipients: recipient_pubkeys.clone(),
                group_id,
            }
        }
        KIND_CALL_ANSWER => {
            if inner.content.trim().is_empty() {
                return Err("Call answer SDP content is empty".to_string());
            }
            CallSignal::Answer {
                call_id,
                sdp: inner.content.clone(),
            }
        }
        KIND_ICE_CANDIDATE => {
            let candidate: IceCandidatePayload = serde_json::from_str(&inner.content)
                .map_err(|e| format!("Invalid ICE candidate payload JSON: {e}"))?;
            CallSignal::IceCandidate { call_id, candidate }
        }
        KIND_CALL_HANGUP => {
            let reason = validate_optional_meta(find_tag_value(inner, "reason"))
                .or_else(|| validate_optional_meta(Some(inner.content.as_str())));
            CallSignal::Hangup { call_id, reason }
        }
        KIND_CALL_REJECT => {
            let reason = validate_optional_meta(find_tag_value(inner, "reason"))
                .or_else(|| validate_optional_meta(Some(inner.content.as_str())));
            CallSignal::Reject { call_id, reason }
        }
        KIND_CALL_RENEGOTIATE => {
            if inner.content.trim().is_empty() {
                return Err("Call renegotiation SDP content is empty".to_string());
            }
            let sdp_type = match find_tag_value(inner, "sdp-type") {
                Some(raw) => validate_sdp_type(raw)?.to_string(),
                None => "offer".to_string(),
            };
            CallSignal::Renegotiate {
                call_id,
                sdp: inner.content.clone(),
                sdp_type,
            }
        }
        other => {
            return Err(format!(
                "Unsupported NIP-AC inner signaling event kind: {other}"
            ));
        }
    };

    Ok(VerifiedCallEnvelope {
        sender_pubkey: sender_hex,
        recipient_pubkeys,
        created_at: inner.created_at.as_secs(),
        inner_event_id: inner.id.to_hex(),
        signal,
    })
}

/// Parse, cryptographically verify, and freshness-check a decrypted NIP-AC inner
/// event JSON string (usable with any external signer's `nip44_decrypt` output).
pub fn verify_and_parse_inner_call_json(
    inner_json: &str,
    expected_recipient: PublicKey,
    now_secs: u64,
    init_timestamp_secs: u64,
) -> Result<VerifiedCallEnvelope, String> {
    let trimmed = inner_json.trim();
    if trimmed.is_empty() {
        return Err("Decrypted call signaling JSON is empty".to_string());
    }
    if trimmed.len() > MAX_WRAP_CIPHERTEXT_BYTES {
        return Err(format!(
            "Decrypted call signaling JSON exceeds maximum size ({} > {MAX_WRAP_CIPHERTEXT_BYTES} bytes)",
            trimmed.len()
        ));
    }
    let inner = Event::from_json(trimmed)
        .map_err(|e| format!("Invalid inner call signaling event JSON: {e}"))?;
    parse_verified_inner_event(&inner, expected_recipient, now_secs, init_timestamp_secs)
}

/// Validate, decrypt (with local `recipient_keys`), and cryptographically verify
/// an incoming NIP-AC `kind:21059` ephemeral gift wrap.
pub fn unwrap_and_verify_call_wrap(
    recipient_keys: &Keys,
    outer: &Event,
    now_secs: u64,
    init_timestamp_secs: u64,
) -> Result<VerifiedCallEnvelope, String> {
    let local_pk = recipient_keys.public_key();
    validate_outer_call_wrap(outer, local_pk, now_secs, init_timestamp_secs)?;
    let inner_json = nip44::decrypt(recipient_keys.secret_key(), &outer.pubkey, &outer.content)
        .map_err(|e| format!("Failed to NIP-44 decrypt call wrap: {e}"))?;
    verify_and_parse_inner_call_json(&inner_json, local_pk, now_secs, init_timestamp_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_NOW: u64 = 1_770_000_500;

    #[test]
    fn wrap_and_unwrap_round_trip_all_six_signal_kinds() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let carol = Keys::generate();
        let all_rcpts = vec![bob.public_key(), carol.public_key()];

        let signals = vec![
            CallSignal::Offer {
                call_id: "call-offer-1".to_string(),
                call_type: CallType::Video,
                sdp: "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n".to_string(),
                recipients: vec![bob.public_key().to_hex(), carol.public_key().to_hex()],
                group_id: Some("grp-42".to_string()),
            },
            CallSignal::Offer {
                call_id: "call-offer-voice".to_string(),
                call_type: CallType::Voice,
                sdp: "v=0\r\ns=voice\r\n".to_string(),
                recipients: vec![bob.public_key().to_hex()],
                group_id: None,
            },
            CallSignal::Answer {
                call_id: "call-offer-1".to_string(),
                sdp: "v=0\r\ns=answer\r\n".to_string(),
            },
            CallSignal::IceCandidate {
                call_id: "call-offer-1".to_string(),
                candidate: IceCandidatePayload {
                    candidate: "candidate:1 1 UDP 2122252543 198.51.100.1 54400 typ host"
                        .to_string(),
                    sdp_mid: Some("0".to_string()),
                    sdp_m_line_index: Some(0),
                },
            },
            CallSignal::Hangup {
                call_id: "call-offer-1".to_string(),
                reason: Some("completed".to_string()),
            },
            CallSignal::Reject {
                call_id: "call-offer-1".to_string(),
                reason: Some("busy".to_string()),
            },
            CallSignal::Renegotiate {
                call_id: "call-offer-1".to_string(),
                sdp: "v=0\r\ns=reneg\r\n".to_string(),
                sdp_type: "answer".to_string(),
            },
        ];

        for signal in signals {
            let expected_rcpts = match &signal {
                CallSignal::Offer { recipients, .. } if recipients.len() == 1 => {
                    vec![bob.public_key()]
                }
                _ => all_rcpts.clone(),
            };
            let wrap = build_and_wrap_call_signal(
                &alice,
                bob.public_key(),
                &expected_rcpts,
                &signal,
                BASE_NOW,
            )
            .expect("wrap should succeed");

            // Outer wrap invariants: kind 21059, real-time timestamp, ONLY ["p", bob], ephemeral author.
            assert_eq!(wrap.kind, Kind::Custom(KIND_CALL_WRAP));
            assert_eq!(wrap.created_at.as_secs(), BASE_NOW);
            assert_ne!(wrap.pubkey, alice.public_key());
            assert_eq!(wrap.tags.len(), 1, "outer wrap must carry ONLY the recipient p tag");
            let first_tag = wrap.tags.first().unwrap().as_slice();
            assert_eq!(first_tag[0], "p");
            assert_eq!(first_tag[1], bob.public_key().to_hex());
            assert!(
                !wrap.tags.iter().any(|t| t.kind() == "expiration"),
                "outer call wrap must NOT carry an expiration tag"
            );

            // Decrypt and inspect inner JSON directly to verify `alt` is emitted on send and no kind:13 seal exists.
            let decrypted = nip44::decrypt(bob.secret_key(), &wrap.pubkey, &wrap.content).unwrap();
            let raw_inner = Event::from_json(&decrypted).unwrap();
            assert_eq!(raw_inner.kind, Kind::Custom(signal.kind()));
            assert_eq!(raw_inner.pubkey, alice.public_key());
            assert!(
                raw_inner.tags.iter().any(|t| t.kind() == "alt"),
                "inner event must emit alt tag on send"
            );

            let verified =
                unwrap_and_verify_call_wrap(&bob, &wrap, BASE_NOW + 5, BASE_NOW - 10)
                    .expect("unwrap should succeed");
            assert_eq!(verified.sender_pubkey, alice.public_key().to_hex());
            assert_eq!(verified.created_at, BASE_NOW);
            assert_eq!(verified.inner_event_id, raw_inner.id.to_hex());
            assert_eq!(verified.signal, signal);
        }
    }

    #[test]
    fn oversized_ciphertext_rejected_before_decrypt() {
        let ephemeral = Keys::generate();
        let bob = Keys::generate();
        let huge_payload = "A".repeat(MAX_WRAP_CIPHERTEXT_BYTES + 1);
        let outer = EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), huge_payload)
            .tag(Tag::public_key(bob.public_key()))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();

        let err = unwrap_and_verify_call_wrap(&bob, &outer, BASE_NOW, 0)
            .expect_err("oversized ciphertext must be rejected before decrypt");
        assert!(err.contains("exceeds maximum size"), "{err}");
    }

    #[test]
    fn forged_outer_signature_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let signal = CallSignal::Hangup {
            call_id: "call-forge-outer".to_string(),
            reason: None,
        };
        let wrap =
            build_and_wrap_call_signal(&alice, bob.public_key(), &[bob.public_key()], &signal, BASE_NOW)
                .unwrap();

        let mut val: serde_json::Value = serde_json::from_str(&wrap.as_json()).unwrap();
        val["content"] = serde_json::Value::String("tampered-ciphertext".to_string());
        let tampered = Event::from_json(val.to_string()).unwrap();

        let err = unwrap_and_verify_call_wrap(&bob, &tampered, BASE_NOW, 0)
            .expect_err("forged outer signature must fail");
        assert!(err.contains("signature verification failed"), "{err}");
    }

    #[test]
    fn forged_inner_signature_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let inner = build_inner_call_event_builder(
            &CallSignal::Answer {
                call_id: "call-forge-inner".to_string(),
                sdp: "v=0\r\ns=real\r\n".to_string(),
            },
            &[bob.public_key()],
            BASE_NOW,
        )
        .unwrap()
        .finalize(&alice)
        .unwrap();

        // Tamper inner SDP without re-signing, then wrap validly in an outer 21059.
        let mut inner_val: serde_json::Value = serde_json::from_str(&inner.as_json()).unwrap();
        inner_val["content"] = serde_json::Value::String("v=0\r\ns=evil\r\n".to_string());
        let ephemeral = Keys::generate();
        let ciphertext = nip44::encrypt(
            ephemeral.secret_key(),
            &bob.public_key(),
            inner_val.to_string(),
            Nip44Version::V2,
        )
        .unwrap();
        let outer = EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), ciphertext)
            .tag(Tag::public_key(bob.public_key()))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();

        let err = unwrap_and_verify_call_wrap(&bob, &outer, BASE_NOW, 0)
            .expect_err("forged inner signature must fail");
        assert!(err.contains("Inner call signaling signature verification failed"), "{err}");
    }

    #[test]
    fn stale_and_future_timestamps_rejected_for_outer_and_inner() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let sig = CallSignal::Hangup {
            call_id: "call-age".to_string(),
            reason: None,
        };

        // Boundary acceptance at exactly +-20s
        let exact_old = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            BASE_NOW - MAX_EVENT_AGE_SECONDS,
        )
        .unwrap();
        assert!(unwrap_and_verify_call_wrap(&bob, &exact_old, BASE_NOW, 0).is_ok());

        let exact_future = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            BASE_NOW + MAX_EVENT_AGE_SECONDS,
        )
        .unwrap();
        assert!(unwrap_and_verify_call_wrap(&bob, &exact_future, BASE_NOW, 0).is_ok());

        // >20s old outer rejected
        let too_old = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            BASE_NOW - MAX_EVENT_AGE_SECONDS - 1,
        )
        .unwrap();
        assert!(unwrap_and_verify_call_wrap(&bob, &too_old, BASE_NOW, 0).is_err());

        // >20s future outer rejected
        let too_future = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            BASE_NOW + MAX_EVENT_AGE_SECONDS + 1,
        )
        .unwrap();
        assert!(unwrap_and_verify_call_wrap(&bob, &too_future, BASE_NOW, 0).is_err());

        // Fresh outer wrapping stale inner (>20s old) must STILL be rejected!
        let stale_inner = build_inner_call_event_builder(
            &sig,
            &[bob.public_key()],
            BASE_NOW - MAX_EVENT_AGE_SECONDS - 1,
        )
        .unwrap()
        .finalize(&alice)
        .unwrap();
        let fresh_outer_stale_inner =
            wrap_signed_inner_call_event(&stale_inner, bob.public_key(), BASE_NOW).unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &fresh_outer_stale_inner, BASE_NOW, 0)
            .expect_err("fresh outer with stale inner must be rejected");
        assert!(err.contains("stale"), "{err}");
    }

    #[test]
    fn pre_startup_init_timestamp_replay_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let init_ts = BASE_NOW + 10;
        let sig = CallSignal::Offer {
            call_id: "call-replay".to_string(),
            call_type: CallType::Voice,
            sdp: "v=0\r\ns=replay\r\n".to_string(),
            recipients: vec![bob.public_key().to_hex()],
            group_id: None,
        };

        // Event timestamp is within 20s of BASE_NOW (age = 11s), yet predates init_ts - 20 (BASE_NOW - 10).
        let replay_ts = init_ts - MAX_EVENT_AGE_SECONDS - 1;
        let wrap = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            replay_ts,
        )
        .unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &wrap, BASE_NOW, init_ts)
            .expect_err("event predating init_timestamp - 20s must be rejected");
        assert!(err.contains("predates watcher startup cutoff"), "{err}");

        // Exact boundary init_ts - 20s is accepted.
        let boundary_ts = init_ts - MAX_EVENT_AGE_SECONDS;
        let boundary_wrap = build_and_wrap_call_signal(
            &alice,
            bob.public_key(),
            &[bob.public_key()],
            &sig,
            boundary_ts,
        )
        .unwrap();
        assert!(unwrap_and_verify_call_wrap(&bob, &boundary_wrap, BASE_NOW, init_ts).is_ok());

        // Fresh outer wrapping an inner event that predates init_ts - 20s must also fail.
        let old_inner = build_inner_call_event_builder(&sig, &[bob.public_key()], replay_ts)
            .unwrap()
            .finalize(&alice)
            .unwrap();
        let fresh_outer =
            wrap_signed_inner_call_event(&old_inner, bob.public_key(), BASE_NOW).unwrap();
        let inner_err = unwrap_and_verify_call_wrap(&bob, &fresh_outer, BASE_NOW, init_ts)
            .expect_err("inner event predating init_timestamp - 20s must be rejected");
        assert!(
            inner_err.contains("predates watcher startup cutoff"),
            "{inner_err}"
        );
    }

    #[test]
    fn missing_alt_and_optional_sdp_type_accepted_on_receive() {
        let alice = Keys::generate();
        let bob = Keys::generate();

        // Raw offer without `alt` tag.
        let inner_offer = EventBuilder::new(Kind::Custom(KIND_CALL_OFFER), "v=0\r\ns=no-alt\r\n")
            .tag(Tag::custom("call-id", ["call-no-alt"]))
            .tag(Tag::public_key(bob.public_key()))
            .tag(Tag::custom("call-type", ["voice"]))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&alice)
            .unwrap();
        let wrap_offer = wrap_signed_inner_call_event(&inner_offer, bob.public_key(), BASE_NOW).unwrap();
        let parsed_offer = unwrap_and_verify_call_wrap(&bob, &wrap_offer, BASE_NOW, 0)
            .expect("missing alt tag must be accepted on receive");
        assert_eq!(
            parsed_offer.signal,
            CallSignal::Offer {
                call_id: "call-no-alt".to_string(),
                call_type: CallType::Voice,
                sdp: "v=0\r\ns=no-alt\r\n".to_string(),
                recipients: vec![bob.public_key().to_hex()],
                group_id: None,
            }
        );

        // Raw renegotiate without `alt` or `sdp-type` defaults `sdp_type` to "offer".
        let inner_reneg = EventBuilder::new(Kind::Custom(KIND_CALL_RENEGOTIATE), "v=0\r\ns=reneg\r\n")
            .tag(Tag::custom("call-id", ["call-no-alt"]))
            .tag(Tag::public_key(bob.public_key()))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&alice)
            .unwrap();
        let wrap_reneg = wrap_signed_inner_call_event(&inner_reneg, bob.public_key(), BASE_NOW).unwrap();
        let parsed_reneg = unwrap_and_verify_call_wrap(&bob, &wrap_reneg, BASE_NOW, 0).unwrap();
        assert_eq!(
            parsed_reneg.signal,
            CallSignal::Renegotiate {
                call_id: "call-no-alt".to_string(),
                sdp: "v=0\r\ns=reneg\r\n".to_string(),
                sdp_type: "offer".to_string(),
            }
        );
    }

    #[test]
    fn opposite_glare_and_initial_mesh_rules() {
        let lower = "11".repeat(32);
        let higher = "aa".repeat(32);
        let higher_upper = "AA".repeat(32);

        // Initial callee-to-callee mesh: LOWER pubkey initiates.
        assert!(should_initiate_initial_mesh(&lower, &higher));
        assert!(should_initiate_initial_mesh(&lower, &higher_upper));
        assert!(!should_initiate_initial_mesh(&higher, &lower));
        assert!(!should_initiate_initial_mesh(&lower, &lower));

        // Mid-call 25055 renegotiation glare: HIGHER pubkey wins.
        assert!(wins_renegotiation_glare(&higher, &lower));
        assert!(wins_renegotiation_glare(&higher_upper, &lower));
        assert!(!wins_renegotiation_glare(&lower, &higher));
        assert!(!wins_renegotiation_glare(&higher, &higher));
    }

    #[test]
    fn outer_wrap_missing_or_mismatched_recipient_p_tag_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let carol = Keys::generate();

        let inner = build_inner_call_event_builder(
            &CallSignal::Hangup {
                call_id: "call-p-check".to_string(),
                reason: None,
            },
            &[bob.public_key()],
            BASE_NOW,
        )
        .unwrap()
        .finalize(&alice)
        .unwrap();

        let ephemeral = Keys::generate();
        let ciphertext = nip44::encrypt(
            ephemeral.secret_key(),
            &bob.public_key(),
            inner.as_json(),
            Nip44Version::V2,
        )
        .unwrap();

        // Missing outer p-tag must fail before decrypt.
        let no_p = EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), ciphertext.clone())
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &no_p, BASE_NOW, 0)
            .expect_err("outer wrap without p-tag must be rejected");
        assert!(err.contains("missing recipient 'p' tag"), "{err}");

        // Wrong outer p-tag (addressed to Carol, delivered to Bob) must fail.
        let wrong_p = EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), ciphertext.clone())
            .tag(Tag::public_key(carol.public_key()))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &wrong_p, BASE_NOW, 0)
            .expect_err("outer wrap with foreign p-tag must be rejected");
        assert!(err.contains("does not match local recipient"), "{err}");

        // Extra foreign outer p-tag alongside local recipient must also fail.
        let multi_p = EventBuilder::new(Kind::Custom(KIND_CALL_WRAP), ciphertext)
            .tag(Tag::public_key(bob.public_key()))
            .tag(Tag::public_key(carol.public_key()))
            .custom_created_at(Timestamp::from(BASE_NOW))
            .finalize(&ephemeral)
            .unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &multi_p, BASE_NOW, 0)
            .expect_err("outer wrap with additional foreign p-tag must be rejected");
        assert!(err.contains("does not match local recipient"), "{err}");
    }

    #[test]
    fn forwarded_inner_event_addressed_to_another_recipient_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let carol = Keys::generate();

        // Alice validly signs a Hangup addressed ONLY to Carol.
        let inner_for_carol = build_inner_call_event_builder(
            &CallSignal::Hangup {
                call_id: "call-forwarded".to_string(),
                reason: Some("completed".to_string()),
            },
            &[carol.public_key()],
            BASE_NOW,
        )
        .unwrap()
        .finalize(&alice)
        .unwrap();

        // An attacker wraps Alice's signed inner event inside a fresh outer 21059
        // addressed to Bob (`["p", bob]`).
        let forwarded_wrap =
            wrap_signed_inner_call_event(&inner_for_carol, bob.public_key(), BASE_NOW).unwrap();
        let err = unwrap_and_verify_call_wrap(&bob, &forwarded_wrap, BASE_NOW, 0)
            .expect_err("forwarded inner event not targeting Bob must be rejected");
        assert!(
            err.contains("do not include local recipient"),
            "{err}"
        );
    }

    #[test]
    fn self_copy_inner_event_without_local_p_tag_accepted() {
        let alice = Keys::generate();
        let bob = Keys::generate();

        // Bob's other device signs an Answer targeting Alice (`p = [alice]`), and wraps
        // a self-copy to Bob (`outer p = [bob]`).
        let inner_self_copy = build_inner_call_event_builder(
            &CallSignal::Answer {
                call_id: "call-self-copy".to_string(),
                sdp: "v=0\r\ns=other-device\r\n".to_string(),
            },
            &[alice.public_key()],
            BASE_NOW,
        )
        .unwrap()
        .finalize(&bob)
        .unwrap();

        let self_wrap =
            wrap_signed_inner_call_event(&inner_self_copy, bob.public_key(), BASE_NOW).unwrap();
        let verified = unwrap_and_verify_call_wrap(&bob, &self_wrap, BASE_NOW, 0)
            .expect("self-copy signed by local pubkey should be accepted");
        assert_eq!(verified.sender_pubkey, bob.public_key().to_hex());
        assert_eq!(verified.recipient_pubkeys, vec![alice.public_key().to_hex()]);
    }
}
