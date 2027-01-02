//! DIP-03: Private Zaps
//!
//! <https://github.com/damus-io/dips/blob/master/03.md>
//!
//! A private zap hides the sender's identity from everyone except the
//! recipient. The sender's identity and optional private message live in an
//! encrypted kind-9733 event (signed by the sender's real key), which is
//! NIP-04-encrypted to the recipient and carried in the `anon` tag of the
//! public kind-9734 zap request (signed by a random ephemeral key).
//!
//! Wire format of the `anon` tag value:
//! `pzap1<bech32 ciphertext>_iv1<bech32 iv>`
//!
//! The cipher is byte-compatible with NIP-04 (ECDH shared secret +
//! AES-256-CBC/PKCS7); only the encoding differs (bech32 vs base64). This
//! lets remote signers (NIP-07/46/55) decrypt via their standard
//! `nip04_decrypt` implementations by re-encoding the payload as a NIP-04
//! content string.

use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use bech32::{self, Hrp};
use futures::future::{select, Either};
use lru::LruCache;
use rand::rngs::OsRng;
use nostr::key::SecretKey;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip57::ZapRequestData;
use super::nip57_private as nip57_v;
use nostr::event::FinalizeEvent;
use nostr::prelude::{
    Event, EventBuilder, EventId, Keys, Kind, PublicKey, RelayUrl, Tag, Timestamp,
};

const PZAP_HRP: Hrp = Hrp::parse_unchecked("pzap");
const IV_HRP: Hrp = Hrp::parse_unchecked("iv");

/// Remote signers (NIP-07/46/55) can be dismissed or hang forever; bound the
/// waits so flows always resolve.
const REMOTE_SIGN_TIMEOUT_MS: u32 = 45_000;
const REMOTE_DECRYPT_TIMEOUT_MS: u32 = 20_000;

/// Zap visibility modes offered by the zap UIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZapVisibility {
    /// Standard NIP-57 zap: public sender and public message.
    #[default]
    Public,
    /// DIP-03 anonymous zap: sender hidden from everyone (message stays public).
    Anonymous,
    /// DIP-03 private zap: sender and message visible only to the recipient.
    Private,
    /// Plain LNURL payment with zero kind-9734/9735 Nostr trace (recommended for private DM tips).
    NonZap,
}

/// How a kind-9734 zap request's `anon` tag classifies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnonKind {
    /// No `anon` tag: standard public zap request.
    None,
    /// `["anon"]` without payload: fully anonymous zap.
    Anonymous,
    /// `["anon", "<payload>"]`: DIP-03 private zap.
    Private(String),
}

/// A successfully decrypted DIP-03 private zap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedPrivateZap {
    /// Real sender pubkey (recovered from the inner kind-9733 signature).
    pub sender_pubkey: PublicKey,
    /// Optional private message (inner event `content`).
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateZapError {
    /// No signer is connected.
    NoSigner,
    /// Signing the inner kind-9733 event failed.
    Sign(String),
    /// The remote signer failed or refused the operation (dismissed NIP-07
    /// prompt, unconnected NIP-46 signer, transient signer error). The SDK
    /// surfaces all of these as an opaque backend error, so they can't be
    /// told apart from here — they stay retryable (rate-limited by a
    /// cooldown, not cached).
    Signer(String),
    /// Encryption/decryption failure (wrong key, corrupt payload, ...).
    Crypto(String),
    /// Payload structure invalid (bad bech32, wrong HRP, ...).
    Malformed(String),
    /// Remote signer did not answer in time (retryable).
    Timeout,
}

impl std::fmt::Display for PrivateZapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSigner => f.write_str("No signer available"),
            Self::Sign(e) => write!(f, "Signing failed: {e}"),
            Self::Signer(e) => write!(f, "Remote signer error: {e}"),
            Self::Crypto(e) => write!(f, "Private zap crypto error: {e}"),
            Self::Malformed(e) => write!(f, "Malformed private zap payload: {e}"),
            Self::Timeout => f.write_str("Signer timed out"),
        }
    }
}

/// Whether a decrypt failure is terminal — wrong key, corrupt payload — and
/// should be cached for the process lifetime. Transient failures (no
/// signer, remote-signer errors, timeouts) stay retryable.
fn is_terminal(err: &PrivateZapError) -> bool {
    matches!(
        err,
        PrivateZapError::Crypto(_) | PrivateZapError::Malformed(_)
    )
}

async fn with_timeout<T>(fut: impl Future<Output = T>, ms: u32) -> Result<T, PrivateZapError> {
    let timeout = crate::platform::timer::sleep_ms(ms);
    match select(Box::pin(fut), Box::pin(timeout)).await {
        Either::Left((result, _)) => Ok(result),
        Either::Right(_) => Err(PrivateZapError::Timeout),
    }
}

/// Build a DIP-03 **private** zap request (kind 9734).
///
/// The outer event is signed by a fresh random ephemeral key so the real
/// sender pubkey never appears in public data. The inner kind-9733 event is
/// signed by the *real* user key — this is how the recipient learns the
/// sender identity — and works with every signer backend (local keys,
/// NIP-07, NIP-46, NIP-55).
pub async fn build_private_zap_request(
    recipient_pubkey: PublicKey,
    relays: Vec<RelayUrl>,
    amount_msats: u64,
    message: Option<String>,
    event_id: Option<EventId>,
    event_coordinate: Option<Coordinate>,
    extra_tags: &[Tag],
) -> Result<Event, PrivateZapError> {
    let signer =
        crate::stores::signer::get_signer().ok_or(PrivateZapError::NoSigner)?;

    let mut inner_tags: Vec<Tag> = vec![Tag::public_key(recipient_pubkey)];
    if let Some(eid) = event_id {
        inner_tags.push(Tag::event(eid));
    }
    if let Some(coord) = event_coordinate.as_ref() {
        inner_tags.push(Tag::from(coord.clone()));
    }
    let inner_builder =
        EventBuilder::new(Kind::ZapPrivateMessage, message.as_deref().unwrap_or(""))
            .tags(inner_tags);
    let inner_event = sign_inner_event(&signer, inner_builder).await?;

    // Local keys derive the DIP-03 deterministic ephemeral key (hashing
    // `event.id` for event zaps and `recipient_pubkey` for profile zaps) so
    // the sender can decrypt their own sent private zaps across clients;
    // remote signers use a random ephemeral key because raw secret keys are unavailable.
    let (ephemeral_keys, custom_created_at) = match &signer {
        crate::stores::signer::SignerType::Keys(keys) => {
            let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
            let target_hex = event_id
                .map(|eid| eid.to_hex())
                .unwrap_or_else(|| recipient_pubkey.to_hex());
            let enc_sk =
                nip57_v::create_encryption_key_for_target(keys.secret_key(), &target_hex, now)
                    .map_err(|e| PrivateZapError::Crypto(e.to_string()))?;
            (Keys::new(enc_sk), Some(now))
        }
        _ => (Keys::generate(), None),
    };

    let mut data = ZapRequestData::new(recipient_pubkey, relays).amount(amount_msats);
    if let Some(eid) = event_id {
        data = data.event_id(eid);
    }
    if let Some(coord) = event_coordinate {
        data = data.event_coordinate(coord);
    }

    compose_private_zap_request_impl(
        inner_event,
        &ephemeral_keys,
        data,
        extra_tags,
        custom_created_at,
    )
}

/// Build a DIP-03 **anonymous** zap request (kind 9734): a random ephemeral
/// key signs and a bare `["anon"]` tag is attached. No user key involved.
/// The optional message is carried in the public `content` field.
pub fn build_anonymous_zap_request(
    recipient_pubkey: PublicKey,
    relays: Vec<RelayUrl>,
    amount_msats: u64,
    message: Option<String>,
    event_id: Option<EventId>,
    event_coordinate: Option<Coordinate>,
    extra_tags: &[Tag],
) -> Result<Event, PrivateZapError> {
    let mut data = ZapRequestData::new(recipient_pubkey, relays).amount(amount_msats);
    if let Some(msg) = message {
        data = data.message(msg);
    }
    if let Some(eid) = event_id {
        data = data.event_id(eid);
    }
    if let Some(coord) = event_coordinate {
        data = data.event_coordinate(coord);
    }
    nip57_v::anonymous_zap_request(data, extra_tags)
        .map_err(|e| PrivateZapError::Sign(e.to_string()))
}

/// Compose the outer kind-9734 from an already-signed inner kind-9733 event.
///
/// Pure function (no signer access) — also the unit-test entry point.
/// `extra_tags` are placed on the outer kind-9734 (e.g. `["poll_option", "0"]`
/// so public zap poll tallies can read the option without revealing the sender).
#[cfg(any(test, feature = "test-support"))]
pub fn compose_private_zap_request(
    inner_event: Event,
    ephemeral_keys: &Keys,
    data: ZapRequestData,
    extra_tags: &[Tag],
) -> Result<Event, PrivateZapError> {
    compose_private_zap_request_impl(inner_event, ephemeral_keys, data, extra_tags, None)
}

fn compose_private_zap_request_impl(
    inner_event: Event,
    ephemeral_keys: &Keys,
    data: ZapRequestData,
    extra_tags: &[Tag],
    custom_created_at: Option<Timestamp>,
) -> Result<Event, PrivateZapError> {
    let payload = nip57_v::encrypt_private_zap_message(
        &mut OsRng,
        ephemeral_keys.secret_key(),
        &data.public_key,
        inner_event.as_json(),
    )
    .map_err(|e| PrivateZapError::Crypto(e.to_string()))?;

    let mut tags: Vec<Tag> = data.into();
    tags.push(Tag::custom("anon", [payload]));
    tags.extend(extra_tags.iter().cloned());

    let mut builder = EventBuilder::new(Kind::ZapRequest, "").tags(tags);
    if let Some(ts) = custom_created_at {
        builder = builder.custom_created_at(ts);
    }
    builder
        .finalize(ephemeral_keys)
        .map_err(|e| PrivateZapError::Sign(e.to_string()))
}

async fn sign_inner_event(
    signer: &crate::stores::signer::SignerType,
    builder: EventBuilder,
) -> Result<Event, PrivateZapError> {
    use crate::stores::signer::SignerType;
    match signer {
        SignerType::Keys(keys) => {
                        builder
                .finalize(keys)
                .map_err(|e| PrivateZapError::Sign(e.to_string()))
        }
        other => {
            use nostr::event::FinalizeUnsignedEvent;
            let nostr_signer = other.as_nostr_signer();
            let public_key = with_timeout(nostr_signer.get_public_key(), REMOTE_SIGN_TIMEOUT_MS)
                .await
                .map_err(|_| PrivateZapError::Timeout)?
                .map_err(|e| PrivateZapError::Sign(e.to_string()))?;
            let unsigned = builder.finalize_unsigned(public_key);
            with_timeout(nostr_signer.sign_event(unsigned), REMOTE_SIGN_TIMEOUT_MS)
                .await
                .map_err(|_| PrivateZapError::Timeout)?
                .map_err(|e| PrivateZapError::Sign(e.to_string()))
        }
    }
}

/// Parse the kind-9734 zap request embedded in a kind-9735 receipt's
/// `description` tag.
pub fn parse_description_event(receipt: &Event) -> Option<Event> {
    let description: &str = receipt.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|value| value.as_str()) == Some("description") {
            slice.get(1).map(|value| value.as_str())
        } else {
            None
        }
    })?;
    Event::from_json(description).ok()
}

/// Classify a kind-9734 zap request by its `anon` tag.
pub fn classify_anon(zap_request: &Event) -> AnonKind {
    for tag in zap_request.tags.iter() {
        if tag.kind() == "anon" {
            // 0.44 TagStandard::Anon treated an empty msg value as `None`
            let msg = tag.content().filter(|s| !s.is_empty()).map(|s| s.to_string());
            return match msg {
                Some(payload) => AnonKind::Private(payload.clone()),
                None => AnonKind::Anonymous,
            };
        }
    }
    AnonKind::None
}

/// Re-encode a DIP-03 `anon` payload as a NIP-04 content string
/// (`<base64 ciphertext>?iv=<base64 iv>`).
///
/// The underlying cipher is identical to NIP-04, so this lets remote signers
/// (NIP-07/46/55) decrypt via the signer abstraction's `nip04_decrypt`.
pub fn anon_payload_to_nip04(anon: &str) -> Result<String, PrivateZapError> {
    let malformed = |msg: &str| PrivateZapError::Malformed(msg.to_string());
    let mut segments = anon.split('_');
    let msg_segment = segments
        .next()
        .ok_or_else(|| malformed("empty anon payload"))?;
    let iv_segment = segments
        .next()
        .ok_or_else(|| malformed("anon payload missing iv segment"))?;
    if segments.next().is_some() {
        return Err(malformed("unexpected extra segments in anon payload"));
    }

    let (msg_hrp, ciphertext) = bech32::decode(msg_segment).map_err(|e| malformed(&e.to_string()))?;
    if msg_hrp != PZAP_HRP {
        return Err(malformed(&format!(
            "expected 'pzap' HRP, found '{msg_hrp}'"
        )));
    }
    let (iv_hrp, iv) = bech32::decode(iv_segment).map_err(|e| malformed(&e.to_string()))?;
    if iv_hrp != IV_HRP {
        return Err(malformed(&format!("expected 'iv' HRP, found '{iv_hrp}'")));
    }

    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(malformed(&format!(
            "private zap ciphertext must be non-empty and 16-byte aligned (got {} bytes)",
            ciphertext.len()
        )));
    }
    if iv.len() != 16 {
        return Err(malformed(&format!(
            "private zap iv must be 16 bytes (got {} bytes)",
            iv.len()
        )));
    }

    Ok(format!(
        "{}?iv={}",
        BASE64.encode(ciphertext),
        BASE64.encode(iv)
    ))
}

/// How long a transient remote-signer failure (dismissed NIP-07 prompt,
/// signer hiccup, timeout) suppresses re-attempts for the same payload.
/// The outcome stays uncached so recovery is possible; this only rate-limits
/// the retry so repeated renders don't re-prompt endlessly.
const TRANSIENT_RETRY_COOLDOWN_MS: u64 = 60_000;

/// Returns `true` when `zap_request` was signed by the deterministic DIP-03
/// ephemeral key derived from `keys` (for either the event `e`-tag target or
/// the legacy recipient `p`-tag target). Used to gate local-key sent-zap
/// decryption on other users' profiles without attempting decryption on
/// unrelated private zaps.
pub fn is_sent_by_local_keys(keys: &Keys, zap_request: &Event) -> bool {
    let Some(recipient_pk) = first_p_tag_pubkey(zap_request) else {
        return false;
    };
    if let Some(target_event_id) = first_e_tag_id(zap_request)
        && let Ok(enc_sk) = nip57_v::create_encryption_key_for_target(
            keys.secret_key(),
            &target_event_id.to_hex(),
            zap_request.created_at,
        )
        && Keys::new(enc_sk).public_key() == zap_request.pubkey
    {
        return true;
    }
    nip57_v::create_encryption_key(keys.secret_key(), &recipient_pk, zap_request.created_at)
        .is_ok_and(|enc_sk| Keys::new(enc_sk).public_key() == zap_request.pubkey)
}

fn active_signer_pubkey(signer: &crate::stores::signer::SignerType) -> Option<PublicKey> {
    use dioxus::signals::ReadableExt;
    match signer {
        crate::stores::signer::SignerType::Keys(keys) => Some(keys.public_key()),
        _ => crate::stores::signer::SIGNER_INFO
            .peek()
            .as_ref()
            .and_then(|info| PublicKey::parse(&info.public_key).ok())
            .or_else(|| {
                crate::stores::auth_store::mirrored_pubkey()
                    .and_then(|hex| PublicKey::from_hex(&hex).ok())
            }),
    }
}

enum DecryptBackend<'a> {
    LocalKeys(&'a Keys),
    Remote(&'a dyn crate::stores::signer::BlueSigner),
}

/// Decrypt a DIP-03 private zap.
///
/// `zap_request` is the kind-9734 event parsed from the receipt's
/// `description` tag. Works with every signer backend:
/// - local keys: direct SDK decryption (no prompt)
/// - remote signers: NIP-04 decrypt of the re-encoded payload (may prompt)
///
/// Terminal outcomes are cached per composite `(signer_pk, zap_request.id,
/// zap_request.pubkey, outer_p, outer_e, outer_a, payload)` key so repeated
/// renders never trigger repeated signer prompts and replayed/forged zap
/// requests can never poison another context or account; transient outcomes
/// (dismissed prompt, timeout, no signer) stay retryable, rate-limited by
/// [`TRANSIENT_RETRY_COOLDOWN_MS`].
pub async fn decrypt_private_zap(
    zap_request: &Event,
) -> Result<DecryptedPrivateZap, PrivateZapError> {
    let session_gen = crate::stores::auth_store::session_generation();
    let signer = crate::stores::signer::get_signer().ok_or(PrivateZapError::NoSigner)?;
    let signer_pk = active_signer_pubkey(&signer).ok_or(PrivateZapError::NoSigner)?;
    match &signer {
        crate::stores::signer::SignerType::Keys(keys) => {
            decrypt_private_zap_with_backend(
                zap_request,
                DecryptBackend::LocalKeys(keys),
                signer_pk,
                || crate::stores::auth_store::session_current(session_gen),
            )
            .await
        }
        other => {
            let nostr_signer = other.as_nostr_signer();
            decrypt_private_zap_with_backend(
                zap_request,
                DecryptBackend::Remote(nostr_signer.as_ref()),
                signer_pk,
                || crate::stores::auth_store::session_current(session_gen),
            )
            .await
        }
    }
}

async fn decrypt_private_zap_with_backend(
    zap_request: &Event,
    backend: DecryptBackend<'_>,
    signer_pk: PublicKey,
    is_session_current: impl Fn() -> bool,
) -> Result<DecryptedPrivateZap, PrivateZapError> {
    if zap_request.kind != Kind::ZapRequest {
        return Err(PrivateZapError::Malformed(format!(
            "expected kind 9734 zap request, found {}",
            zap_request.kind.as_u16()
        )));
    }
    if zap_request.verify().is_err() {
        return Err(PrivateZapError::Crypto(
            "outer zap request signature invalid".to_string(),
        ));
    }
    let payload = match classify_anon(zap_request) {
        AnonKind::Private(payload) => payload,
        _ => {
            return Err(PrivateZapError::Malformed(
                "no private zap payload in anon tag".to_string(),
            ));
        }
    };
    let Some(outer_p) = first_p_tag_pubkey(zap_request) else {
        return Err(PrivateZapError::Malformed(
            "outer zap request missing recipient p-tag".to_string(),
        ));
    };

    let cache_key = PrivateZapCacheKey::new(signer_pk, zap_request, payload.clone());

    if let Some(cached) = cached_outcome(&cache_key) {
        return cached;
    }

    if transient_attempt_pending(&cache_key) {
        // A transient failure was recorded recently: surface the error
        // without re-prompting the user. Recovery stays possible once the
        // cooldown elapses (the outcome is not terminally cached).
        return Err(PrivateZapError::Signer(
            "private zap decryption recently failed; retry available shortly".to_string(),
        ));
    }

    let result = match backend {
        DecryptBackend::LocalKeys(keys) => match anon_payload_to_nip04(&payload) {
            Ok(_) => decrypt_with_keys(keys.secret_key(), zap_request),
            Err(e) => Err(e),
        },
        DecryptBackend::Remote(nostr_signer) => {
            if outer_p != signer_pk {
                return Err(PrivateZapError::Crypto(
                    "private zap recipient does not match active signer".to_string(),
                ));
            }
            match anon_payload_to_nip04(&payload) {
                Err(e) => Err(e),
                Ok(nip04_payload) => {
                    let ephemeral_pubkey = zap_request.pubkey;
                    match with_timeout(
                        nostr_signer.nip04_decrypt(&ephemeral_pubkey, &nip04_payload),
                        REMOTE_DECRYPT_TIMEOUT_MS,
                    )
                    .await
                    {
                        Err(_) => Err(PrivateZapError::Timeout),
                        // The SDK's SignerError is an opaque string: a genuine decrypt
                        // failure and a dismissed/unavailable signer are
                        // indistinguishable, so classify as transient (retryable).
                        Ok(Err(e)) => Err(PrivateZapError::Signer(e)),
                        Ok(Ok(decrypted)) => decode_inner_event(&decrypted, zap_request),
                    }
                }
            }
        }
    };

    // Re-check session generation post-await so a logout or account switch
    // during remote-signer decryption cannot cache or return stale results.
    if !is_session_current() {
        return Err(PrivateZapError::NoSigner);
    }

    match result {
        Ok(decrypted) => {
            cache_insert(cache_key, Some(decrypted.clone()));
            Ok(decrypted)
        }
        Err(e) => {
            // Only terminal failures are cached for the process lifetime;
            // transient ones are recorded with a timestamp so the cooldown
            // above suppresses prompt storms without blocking recovery.
            if is_terminal(&e) {
                cache_insert(cache_key, None);
            } else if !matches!(e, PrivateZapError::NoSigner) {
                record_transient_attempt(cache_key);
            }
            Err(e)
        }
    }
}

fn decrypt_with_keys(
    secret_key: &SecretKey,
    zap_request: &Event,
) -> Result<DecryptedPrivateZap, PrivateZapError> {
    let local_pk = Keys::new(secret_key.clone()).public_key();
    let outer_p = first_p_tag_pubkey(zap_request);
    let inner = match outer_p {
        Some(recipient_pk) if recipient_pk != local_pk => {
            nip57_v::decrypt_sent_private_zap_message(secret_key, &recipient_pk, zap_request)
                .map_err(|e| PrivateZapError::Crypto(e.to_string()))?
        }
        Some(recipient_pk) => {
            nip57_v::decrypt_received_private_zap_message(secret_key, zap_request)
                .or_else(|_| {
                    nip57_v::decrypt_sent_private_zap_message(
                        secret_key,
                        &recipient_pk,
                        zap_request,
                    )
                })
                .map_err(|e| PrivateZapError::Crypto(e.to_string()))?
        }
        None => nip57_v::decrypt_received_private_zap_message(secret_key, zap_request)
            .map_err(|e| PrivateZapError::Crypto(e.to_string()))?,
    };
    validate_inner_event(inner, zap_request)
}

fn decode_inner_event(
    json: &str,
    zap_request: &Event,
) -> Result<DecryptedPrivateZap, PrivateZapError> {
    let inner = Event::from_json(json).map_err(|e| PrivateZapError::Malformed(e.to_string()))?;
    validate_inner_event(inner, zap_request)
}

fn first_p_tag_pubkey(event: &Event) -> Option<PublicKey> {
    event
        .tags
        .iter()
        .find(|t| t.kind() == "p")
        .and_then(|t| t.content())
        .and_then(|hex| PublicKey::from_hex(hex).ok())
}

fn first_e_tag_id(event: &Event) -> Option<EventId> {
    event.tags.event_ids().next()
}

fn first_a_tag_value(event: &Event) -> Option<&str> {
    event
        .tags
        .iter()
        .find(|t| t.kind() == "a")
        .and_then(|t| t.content())
        .filter(|s| !s.is_empty())
}

fn validate_inner_event(
    inner: Event,
    zap_request: &Event,
) -> Result<DecryptedPrivateZap, PrivateZapError> {
    if inner.kind != Kind::ZapPrivateMessage {
        return Err(PrivateZapError::Malformed(format!(
            "expected kind 9733, found {}",
            inner.kind.as_u16()
        )));
    }
    if inner.verify().is_err() {
        return Err(PrivateZapError::Crypto(
            "inner event signature invalid".to_string(),
        ));
    }
    let Some(outer_p) = first_p_tag_pubkey(zap_request) else {
        return Err(PrivateZapError::Malformed(
            "outer zap request missing recipient p-tag".to_string(),
        ));
    };
    if first_p_tag_pubkey(&inner) != Some(outer_p) {
        return Err(PrivateZapError::Malformed(
            "inner kind-9733 recipient p-tag does not match outer zap request".to_string(),
        ));
    }
    let outer_e = first_e_tag_id(zap_request);
    let inner_e = first_e_tag_id(&inner);
    if inner_e != outer_e {
        return Err(PrivateZapError::Malformed(
            "inner kind-9733 event e-tag does not match outer zap request".to_string(),
        ));
    }
    let outer_a = first_a_tag_value(zap_request);
    let inner_a = first_a_tag_value(&inner);
    if (inner_a.is_some() || outer_e.is_none()) && inner_a != outer_a {
        return Err(PrivateZapError::Malformed(
            "inner kind-9733 coordinate a-tag does not match outer zap request".to_string(),
        ));
    }
    let message = {
        let trimmed = inner.content.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    Ok(DecryptedPrivateZap {
        sender_pubkey: inner.pubkey,
        message,
    })
}

/// Clear the DIP-03 private zap decryption outcome and cooldown caches.
/// Called on logout / account switch so a failure under Account A does not
/// poison decryption for Account B.
pub fn clear_private_zap_cache() {
    if let Ok(mut cache) = private_zap_cache().lock() {
        cache.clear();
    }
    if let Ok(mut attempts) = transient_attempts().lock() {
        attempts.clear();
    }
}

/// Composite key binding private-zap cache outcomes and transient cooldowns
/// to the active signer AND the full outer kind-9734 zap request context so a
/// replayed `anon` payload on a different event/ephemeral key/account can
/// neither forge a cached `Ok` nor poison another context with a cached `None`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PrivateZapCacheKey {
    signer_pk: PublicKey,
    zap_request_id: EventId,
    zap_request_pubkey: PublicKey,
    outer_p: Option<PublicKey>,
    outer_e: Option<EventId>,
    outer_a: Option<String>,
    payload: String,
}

impl PrivateZapCacheKey {
    fn new(signer_pk: PublicKey, zap_request: &Event, payload: String) -> Self {
        Self {
            signer_pk,
            zap_request_id: zap_request.id,
            zap_request_pubkey: zap_request.pubkey,
            outer_p: first_p_tag_pubkey(zap_request),
            outer_e: first_e_tag_id(zap_request),
            outer_a: first_a_tag_value(zap_request).map(str::to_string),
            payload,
        }
    }
}

fn private_zap_cache() -> &'static Mutex<LruCache<PrivateZapCacheKey, Option<DecryptedPrivateZap>>>
{
    static CACHE: OnceLock<Mutex<LruCache<PrivateZapCacheKey, Option<DecryptedPrivateZap>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(256).expect("non-zero cache capacity"),
        ))
    })
}

fn cached_outcome(key: &PrivateZapCacheKey) -> Option<Result<DecryptedPrivateZap, PrivateZapError>> {
    private_zap_cache()
        .lock()
        .ok()?
        .get(key)
        .map(|opt| match opt.clone() {
            Some(decrypted) => Ok(decrypted),
            None => Err(PrivateZapError::Crypto(
                "private zap decryption previously failed".to_string(),
            )),
        })
}

fn cache_insert(key: PrivateZapCacheKey, outcome: Option<DecryptedPrivateZap>) {
    if let Ok(mut cache) = private_zap_cache().lock() {
        cache.put(key, outcome);
    }
}

/// Last-attempt timestamps for transient (retryable) failures, keyed by
/// composite [`PrivateZapCacheKey`] — bounds re-prompt frequency without
/// caching the outcome or cross-contaminating contexts/accounts.
fn transient_attempts() -> &'static Mutex<LruCache<PrivateZapCacheKey, u64>> {
    static CACHE: OnceLock<Mutex<LruCache<PrivateZapCacheKey, u64>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(256).expect("non-zero cache capacity"),
        ))
    })
}

fn transient_attempt_pending_at(key: &PrivateZapCacheKey, now: u64) -> bool {
    match transient_attempts().lock() {
        Ok(mut cache) => match cache.get(key) {
            Some(last) => now.saturating_sub(*last) < TRANSIENT_RETRY_COOLDOWN_MS,
            None => false,
        },
        Err(_) => false,
    }
}

fn transient_attempt_pending(key: &PrivateZapCacheKey) -> bool {
    transient_attempt_pending_at(key, crate::platform::timestamp::now_millis())
}

fn record_transient_attempt(key: PrivateZapCacheKey) {
    if let Ok(mut cache) = transient_attempts().lock() {
        cache.put(key, crate::platform::timestamp::now_millis());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_relays() -> Vec<RelayUrl> {
        vec![RelayUrl::parse("wss://relay.damus.io").unwrap()]
    }

    fn signed_inner(sender: &Keys, recipient: &PublicKey, message: &str) -> Event {
                EventBuilder::new(Kind::ZapPrivateMessage, message)
            .tags(vec![Tag::public_key(*recipient)])
            .finalize(sender)
            .unwrap()
    }

    #[test]
    fn private_zap_roundtrip_via_local_keys() {
        let alice = Keys::generate(); // real sender
        let bob = Keys::generate(); // recipient
        let ephemeral = Keys::generate();
        let target_event = EventId::from_byte_array([0u8; 32]);

        let inner = EventBuilder::new(Kind::ZapPrivateMessage, "secret message")
            .tags(vec![Tag::public_key(bob.public_key()), Tag::event(target_event)])
            .finalize(&alice)
            .unwrap();
        let data = ZapRequestData::new(bob.public_key(), test_relays())
            .amount(21_000)
            .event_id(target_event);
        let outer = compose_private_zap_request(inner, &ephemeral, data, &[]).unwrap();

        // Outer shape: ephemeral signer, anon tag, valid signature.
        assert_eq!(outer.kind, Kind::ZapRequest);
        assert_eq!(outer.pubkey, ephemeral.public_key());
        assert_ne!(outer.pubkey, alice.public_key());
        assert!(outer.verify().is_ok());
        assert!(matches!(classify_anon(&outer), AnonKind::Private(_)));
        // The real sender never appears in the public event.
        assert!(!outer.as_json().contains(&alice.public_key().to_string()));

        // Recipient decrypts (local-keys SDK path).
        let decrypted = decrypt_with_keys(bob.secret_key(), &outer).unwrap();
        assert_eq!(decrypted.sender_pubkey, alice.public_key());
        assert_eq!(decrypted.message.as_deref(), Some("secret message"));

        // A different key cannot decrypt.
        let mallory = Keys::generate();
        assert!(decrypt_with_keys(mallory.secret_key(), &outer).is_err());
    }

    #[test]
    fn anon_payload_reconstruction_preserves_bytes() {
        let bob = Keys::generate();
        let ephemeral = Keys::generate();
        let payload = nip57_v::encrypt_private_zap_message(
            &mut OsRng,
            ephemeral.secret_key(),
            &bob.public_key(),
            "inner event json",
        )
        .unwrap();

        let nip04 = anon_payload_to_nip04(&payload).unwrap();
        let (ct_b64, iv_b64) = nip04.split_once("?iv=").unwrap();

        let mut segments = payload.split('_');
        let (_, ct) = bech32::decode(segments.next().unwrap()).unwrap();
        let (_, iv) = bech32::decode(segments.next().unwrap()).unwrap();

        assert_eq!(BASE64.decode(ct_b64).unwrap(), ct);
        assert_eq!(BASE64.decode(iv_b64).unwrap(), iv);
    }

    #[tokio::test]
    async fn remote_signer_path_roundtrip() {
        // The reconstructed NIP-04 payload decrypts via the decomposed signer
        // traits — the exact path NIP-07/46/55 signers take. `Keys` implements
        // the trait, so it stands in for a remote signer.
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ephemeral = Keys::generate();

        let inner = signed_inner(&alice, &bob.public_key(), "hi bob");
        let data = ZapRequestData::new(bob.public_key(), test_relays()).amount(1_000);
        let outer = compose_private_zap_request(inner, &ephemeral, data, &[]).unwrap();

        let AnonKind::Private(payload) = classify_anon(&outer) else {
            panic!("expected private anon tag");
        };
        let nip04_payload = anon_payload_to_nip04(&payload).unwrap();
        let decrypted_json = {
            use nostr::nips::nip04::AsyncNip04;
            bob.nip04_decrypt_async(&outer.pubkey, &nip04_payload)
                .await
                .unwrap()
        };
        let decrypted = decode_inner_event(&decrypted_json, &outer).unwrap();

        assert_eq!(decrypted.sender_pubkey, alice.public_key());
        assert_eq!(decrypted.message.as_deref(), Some("hi bob"));
    }

    #[test]
    fn anonymous_zap_request_classifies() {
        let bob = Keys::generate();
        let request = build_anonymous_zap_request(
            bob.public_key(),
            test_relays(),
            1_000,
            None,
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(request.kind, Kind::ZapRequest);
        assert!(request.verify().is_ok());
        assert!(matches!(classify_anon(&request), AnonKind::Anonymous));
    }

    #[test]
    fn extra_tags_survive_all_zap_visibilities() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ephemeral = Keys::generate();
        let poll_tag = Tag::custom("poll_option", ["2"]);

        // Public
        let public_req = crate::services::payments::lnurl::create_zap_request_unsigned(
            bob.public_key(),
            test_relays(),
            21_000,
            None,
            None,
            None,
            std::slice::from_ref(&poll_tag),
        )
        .finalize(&alice)
        .unwrap();
        assert_eq!(crate::utils::event::tag_value(&public_req, "poll_option").as_deref(), Some("2"));

        // Anonymous
        let anon_req = build_anonymous_zap_request(
            bob.public_key(),
            test_relays(),
            21_000,
            None,
            None,
            None,
            std::slice::from_ref(&poll_tag),
        )
        .unwrap();
        assert!(matches!(classify_anon(&anon_req), AnonKind::Anonymous));
        assert_eq!(crate::utils::event::tag_value(&anon_req, "poll_option").as_deref(), Some("2"));

        // Private (poll_option must sit on the outer kind-9734 so talliers see it)
        let inner = signed_inner(&alice, &bob.public_key(), "private poll vote");
        let data = ZapRequestData::new(bob.public_key(), test_relays()).amount(21_000);
        let priv_req =
            compose_private_zap_request(inner, &ephemeral, data, std::slice::from_ref(&poll_tag))
                .unwrap();
        assert!(matches!(classify_anon(&priv_req), AnonKind::Private(_)));
        assert_eq!(crate::utils::event::tag_value(&priv_req, "poll_option").as_deref(), Some("2"));
        let decrypted = decrypt_with_keys(bob.secret_key(), &priv_req).unwrap();
        assert_eq!(decrypted.sender_pubkey, alice.public_key());
    }

    #[test]
    fn dip03_spec_example_payload_parses() {
        // Exact `anon` payload from the DIP-03 spec example — cross-client
        // interop check for the bech32 encoding.
        const SPEC_PAYLOAD: &str = "pzap1n0pkup9fxc9w3yd2tvfr03shffrapfz8rtzu9kkq6v222jw5rgtp9myyh378gdtwptpnls8f0rv0v2dyapgt7sssu4263puepgshsj9g4u9y5lvfv9fsujlgvywsuejvftlfzcanu5fmnf2a3grlelwe8v0z4mdkyhr9mddxpswtvp7mtlc4acdys7740t0x5ej36qs5amfzwz5dpwlaf4gsl69lzhqdgc3hgt62xw4y8384a6zvsnf96l3ardkd2vkk6cm77p6v7ul3gwgjr7tra7uzpkvf4hncxp5qd75h6cdadf6n2d7edhc3dyyy7qpdka2mgqhvckhzhd2gcaux34jyw6qfk3nxhaaqs6pqkuy6z34wu2p2fvqqvg55eyqlrndjlgekm7xu08lqc3g0nje59uqu0adqerv2puypez3eck9xzupg4vxyfclk37qfqxra8nt4tk9ydc2tzhpnl4wpf7jf2nrkchknfnfgmezfyqe074dexe5mkxgw67j7zn8s24tae8tml747qnq0edw5jxsx6xfc4qhshf3man0s5duw6wm63ue8fese8c7hanqzphjna3g0ee4jgpwceqzk9jgrvf9rnkt89tkvh75qm65nvtqpud30vecwlqzdlu9fhcaj7jv89gpy32y2k828vsj7x8hmlq55rleeq23e062apenymv96tkvltv266ww6kly2q2t7k6z_iv189a0s9afn7ehz4gpeanueh56cv6t79qk";
        let nip04 = anon_payload_to_nip04(SPEC_PAYLOAD).unwrap();
        let (ct_b64, iv_b64) = nip04.split_once("?iv=").unwrap();
        // AES-256-CBC shape checks: 16-byte IV, block-aligned ciphertext.
        assert_eq!(BASE64.decode(iv_b64).unwrap().len(), 16);
        assert_eq!(BASE64.decode(ct_b64).unwrap().len() % 16, 0);
    }

    #[test]
    fn malformed_payloads_rejected() {
        assert!(anon_payload_to_nip04("pzap1abc").is_err()); // missing iv
        assert!(anon_payload_to_nip04("pzap1abc_iv1def_extra").is_err()); // extra segment
        assert!(anon_payload_to_nip04("lnurl1abc_iv1def").is_err()); // wrong msg HRP
        assert!(anon_payload_to_nip04("pzap1abc_npub1def").is_err()); // wrong iv HRP
    }

    #[test]
    fn only_crypto_and_malformed_are_terminal() {
        assert!(is_terminal(&PrivateZapError::Crypto("x".to_string())));
        assert!(is_terminal(&PrivateZapError::Malformed("x".to_string())));
        assert!(!is_terminal(&PrivateZapError::NoSigner));
        assert!(!is_terminal(&PrivateZapError::Signer("x".to_string())));
        assert!(!is_terminal(&PrivateZapError::Timeout));
        assert!(!is_terminal(&PrivateZapError::Sign("x".to_string())));
    }

    #[test]
    fn transient_cooldown_window_enforced() {
        let signer_pk = Keys::generate().public_key();
        let eph_pk = Keys::generate().public_key();
        let key = PrivateZapCacheKey {
            signer_pk,
            zap_request_id: EventId::from_byte_array([0x41; 32]),
            zap_request_pubkey: eph_pk,
            outer_p: Some(signer_pk),
            outer_e: None,
            outer_a: None,
            payload: "transient-cooldown-test-payload".to_string(),
        };
        let other_key = PrivateZapCacheKey {
            payload: "never-attempted".to_string(),
            ..key.clone()
        };
        transient_attempts()
            .lock()
            .unwrap()
            .put(key.clone(), 1_000_000);
        assert!(transient_attempt_pending_at(
            &key,
            1_000_000 + TRANSIENT_RETRY_COOLDOWN_MS - 1
        ));
        assert!(!transient_attempt_pending_at(
            &key,
            1_000_000 + TRANSIENT_RETRY_COOLDOWN_MS
        ));
        assert!(!transient_attempt_pending_at(&other_key, 1_000_000));
    }

    #[test]
    fn sender_with_local_keys_can_decrypt_own_sent_private_zap() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ts = Timestamp::from_secs(1_700_000_000);
        let enc_sk =
            nip57_v::create_encryption_key(alice.secret_key(), &bob.public_key(), ts).unwrap();
        let ephemeral = Keys::new(enc_sk);

        let inner = signed_inner(&alice, &bob.public_key(), "secret note from sender");
        let data = ZapRequestData::new(bob.public_key(), test_relays()).amount(21_000);
        let priv_req =
            compose_private_zap_request_impl(inner, &ephemeral, data, &[], Some(ts)).unwrap();

        let as_recipient = decrypt_with_keys(bob.secret_key(), &priv_req).unwrap();
        assert_eq!(as_recipient.sender_pubkey, alice.public_key());
        assert_eq!(as_recipient.message.as_deref(), Some("secret note from sender"));

        let as_sender = decrypt_with_keys(alice.secret_key(), &priv_req).unwrap();
        assert_eq!(as_sender.sender_pubkey, alice.public_key());
        assert_eq!(as_sender.message.as_deref(), Some("secret note from sender"));
    }

    #[test]
    fn event_zap_uses_event_id_derivation_and_supports_legacy_decrypt_fallback() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ts = Timestamp::from_secs(1_700_000_000);
        let note_id = EventId::from_byte_array([0x33; 32]);

        // Spec-compliant event.id derivation
        let enc_sk = nip57_v::create_encryption_key_for_target(
            alice.secret_key(),
            &note_id.to_hex(),
            ts,
        )
        .unwrap();
        let ephemeral = Keys::new(enc_sk);
        let inner = EventBuilder::new(Kind::ZapPrivateMessage, "event secret")
            .tags(vec![Tag::public_key(bob.public_key()), Tag::event(note_id)])
            .finalize(&alice)
            .unwrap();
        let data = ZapRequestData::new(bob.public_key(), test_relays())
            .amount(21_000)
            .event_id(note_id);
        let priv_req =
            compose_private_zap_request_impl(inner, &ephemeral, data, &[], Some(ts)).unwrap();
        let as_sender = decrypt_with_keys(alice.secret_key(), &priv_req).unwrap();
        assert_eq!(as_sender.message.as_deref(), Some("event secret"));

        // Legacy recipient_pubkey derivation on an event zap still decrypts for sender
        let legacy_sk =
            nip57_v::create_encryption_key(alice.secret_key(), &bob.public_key(), ts).unwrap();
        let legacy_eph = Keys::new(legacy_sk);
        let legacy_inner = EventBuilder::new(Kind::ZapPrivateMessage, "legacy secret")
            .tags(vec![Tag::public_key(bob.public_key()), Tag::event(note_id)])
            .finalize(&alice)
            .unwrap();
        let legacy_data = ZapRequestData::new(bob.public_key(), test_relays())
            .amount(21_000)
            .event_id(note_id);
        let legacy_req =
            compose_private_zap_request_impl(legacy_inner, &legacy_eph, legacy_data, &[], Some(ts))
                .unwrap();
        let legacy_as_sender = decrypt_with_keys(alice.secret_key(), &legacy_req).unwrap();
        assert_eq!(legacy_as_sender.message.as_deref(), Some("legacy secret"));
    }

    #[test]
    fn replayed_inner_event_on_different_target_is_rejected() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ephemeral = Keys::generate();
        let note_a = EventId::from_byte_array([0xAA; 32]);
        let note_b = EventId::from_byte_array([0xBB; 32]);

        let inner_for_a = EventBuilder::new(Kind::ZapPrivateMessage, "for note A")
            .tags(vec![Tag::public_key(bob.public_key()), Tag::event(note_a)])
            .finalize(&alice)
            .unwrap();
        let outer_for_b = ZapRequestData::new(bob.public_key(), test_relays())
            .amount(21_000)
            .event_id(note_b);
        let forged =
            compose_private_zap_request(inner_for_a, &ephemeral, outer_for_b, &[]).unwrap();
        assert!(matches!(
            decrypt_with_keys(bob.secret_key(), &forged),
            Err(PrivateZapError::Malformed(_))
        ));
    }

    #[test]
    fn terminal_failures_cache_as_anonymous_dead_ends() {
        let signer_pk = Keys::generate().public_key();
        let key = PrivateZapCacheKey {
            signer_pk,
            zap_request_id: EventId::from_byte_array([0x42; 32]),
            zap_request_pubkey: Keys::generate().public_key(),
            outer_p: Some(signer_pk),
            outer_e: None,
            outer_a: None,
            payload: "terminal-cache-test-payload".to_string(),
        };
        cache_insert(key.clone(), None);
        // A cached None surfaces as an error (renders as anonymous), so
        // repeated renders never re-attempt decryption.
        assert!(cached_outcome(&key).is_some_and(|outcome| outcome.is_err()));
    }

    #[test]
    fn anon_payload_to_nip04_rejects_bad_iv_and_unaligned_or_empty_ciphertext() {
        use bech32::Bech32;

        let valid_ct = bech32::encode::<Bech32>(PZAP_HRP, &[0xAAu8; 32]).unwrap();
        let valid_iv = bech32::encode::<Bech32>(IV_HRP, &[0xBBu8; 16]).unwrap();
        assert!(anon_payload_to_nip04(&format!("{valid_ct}_{valid_iv}")).is_ok());

        let empty_ct = bech32::encode::<Bech32>(PZAP_HRP, &[]).unwrap();
        assert!(matches!(
            anon_payload_to_nip04(&format!("{empty_ct}_{valid_iv}")),
            Err(PrivateZapError::Malformed(_))
        ));

        let unaligned_ct = bech32::encode::<Bech32>(PZAP_HRP, &[0xAAu8; 17]).unwrap();
        assert!(matches!(
            anon_payload_to_nip04(&format!("{unaligned_ct}_{valid_iv}")),
            Err(PrivateZapError::Malformed(_))
        ));

        let short_iv = bech32::encode::<Bech32>(IV_HRP, &[0xBBu8; 8]).unwrap();
        assert!(matches!(
            anon_payload_to_nip04(&format!("{valid_ct}_{short_iv}")),
            Err(PrivateZapError::Malformed(_))
        ));

        let long_iv = bech32::encode::<Bech32>(IV_HRP, &[0xBBu8; 32]).unwrap();
        assert!(matches!(
            anon_payload_to_nip04(&format!("{valid_ct}_{long_iv}")),
            Err(PrivateZapError::Malformed(_))
        ));
    }

    #[tokio::test]
    async fn replayed_anon_payload_cannot_bypass_tag_binding_or_poison_cache() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let ephemeral = Keys::generate();
        let mallory_ephemeral = Keys::generate();
        let note_x = EventId::from_byte_array([0x11; 32]);
        let note_y = EventId::from_byte_array([0x22; 32]);

        let inner_x = EventBuilder::new(Kind::ZapPrivateMessage, "secret for X")
            .tags(vec![Tag::public_key(bob.public_key()), Tag::event(note_x)])
            .finalize(&alice)
            .unwrap();
        let outer_x = compose_private_zap_request(
            inner_x,
            &ephemeral,
            ZapRequestData::new(bob.public_key(), test_relays())
                .amount(21_000)
                .event_id(note_x),
            &[],
        )
        .unwrap();
        let AnonKind::Private(payload_x) = classify_anon(&outer_x) else {
            panic!("expected private anon payload");
        };

        // 1. Pre-emptive cache-poisoning DoS: attacker replays `payload_x` on
        // Event Y BEFORE Bob views Alice's legitimate Event X zap.
        let forged_y_tags = vec![
            Tag::public_key(bob.public_key()),
            Tag::event(note_y),
            Tag::custom("anon", [payload_x.clone()]),
        ];
        let forged_y_same_eph = EventBuilder::new(Kind::ZapRequest, "")
            .tags(forged_y_tags.clone())
            .finalize(&ephemeral)
            .unwrap();
        assert!(
            decrypt_private_zap_with_backend(
                &forged_y_same_eph,
                DecryptBackend::LocalKeys(&bob),
                bob.public_key(),
                || true,
            )
            .await
            .is_err(),
            "forged replay with mismatched e-tag must fail"
        );

        // Genuine Event X zap must STILL decrypt (forged Event Y did not poison it).
        let decrypted_x = decrypt_private_zap_with_backend(
            &outer_x,
            DecryptBackend::LocalKeys(&bob),
            bob.public_key(),
            || true,
        )
        .await
        .expect("genuine Event X private zap must still decrypt");
        assert_eq!(decrypted_x.sender_pubkey, alice.public_key());
        assert_eq!(decrypted_x.message.as_deref(), Some("secret for X"));

        // 2. Cross-event forgery after cache warm: replaying `payload_x` in a
        // new Event Y request (same or different ephemeral key) must NOT return
        // the cached `Ok` from Event X.
        let forged_y_mallory = EventBuilder::new(Kind::ZapRequest, "")
            .tags(forged_y_tags)
            .finalize(&mallory_ephemeral)
            .unwrap();
        assert!(
            decrypt_private_zap_with_backend(
                &forged_y_mallory,
                DecryptBackend::LocalKeys(&bob),
                bob.public_key(),
                || true,
            )
            .await
            .is_err(),
            "forged replay after cache warm must not hit Event X cache entry"
        );

        // 3. Cross-account isolation: another account fails on `outer_x`
        // without poisoning Bob's cache entry.
        let charlie = Keys::generate();
        assert!(
            decrypt_private_zap_with_backend(
                &outer_x,
                DecryptBackend::LocalKeys(&charlie),
                charlie.public_key(),
                || true,
            )
            .await
            .is_err()
        );
        let still_ok = decrypt_private_zap_with_backend(
            &outer_x,
            DecryptBackend::LocalKeys(&bob),
            bob.public_key(),
            || true,
        )
        .await
        .expect("Bob's cached entry must survive Charlie's failed decrypt");
        assert_eq!(still_ok.sender_pubkey, alice.public_key());
    }

    #[tokio::test]
    async fn remote_signer_prevalidates_before_nip04_decrypt_and_checks_session_gen() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct CountingRemoteSigner {
            keys: Keys,
            nip04_calls: AtomicUsize,
            supersede_on_decrypt: Option<Arc<AtomicBool>>,
        }

        #[async_trait::async_trait]
        impl crate::stores::signer::BlueSigner for CountingRemoteSigner {
            async fn get_public_key(&self) -> Result<PublicKey, String> {
                Ok(self.keys.public_key())
            }
            async fn sign_event(
                &self,
                unsigned: nostr::event::UnsignedEvent,
            ) -> Result<Event, String> {
                self.keys.sign_event(unsigned).await
            }
            async fn nip44_encrypt(
                &self,
                key: &PublicKey,
                plaintext: &str,
            ) -> Result<String, String> {
                self.keys.nip44_encrypt(key, plaintext).await
            }
            async fn nip44_decrypt(
                &self,
                key: &PublicKey,
                payload: &str,
            ) -> Result<String, String> {
                self.keys.nip44_decrypt(key, payload).await
            }
            async fn nip04_decrypt(
                &self,
                key: &PublicKey,
                payload: &str,
            ) -> Result<String, String> {
                self.nip04_calls.fetch_add(1, Ordering::SeqCst);
                let res = self.keys.nip04_decrypt(key, payload).await;
                if let Some(flag) = &self.supersede_on_decrypt {
                    flag.store(false, Ordering::SeqCst);
                }
                res
            }
        }

        let alice = Keys::generate();
        let bob = Keys::generate();
        let charlie = Keys::generate();
        let ephemeral = Keys::generate();
        let remote = CountingRemoteSigner {
            keys: bob.clone(),
            nip04_calls: AtomicUsize::new(0),
            supersede_on_decrypt: None,
        };

        let inner = signed_inner(&alice, &bob.public_key(), "hello remote");
        let valid_outer = compose_private_zap_request(
            inner,
            &ephemeral,
            ZapRequestData::new(bob.public_key(), test_relays()).amount(1_000),
            &[],
        )
        .unwrap();
        let AnonKind::Private(valid_payload) = classify_anon(&valid_outer) else {
            panic!("expected private payload");
        };

        // 1. Wrong event kind must fail before touching remote signer.
        let wrong_kind = EventBuilder::new(Kind::TextNote, "")
            .tags(vec![
                Tag::public_key(bob.public_key()),
                Tag::custom("anon", [valid_payload.clone()]),
            ])
            .finalize(&ephemeral)
            .unwrap();
        assert!(matches!(
            decrypt_private_zap_with_backend(
                &wrong_kind,
                DecryptBackend::Remote(&remote),
                bob.public_key(),
                || true,
            )
            .await,
            Err(PrivateZapError::Malformed(_))
        ));
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 0);

        // 2. Tampered signature must fail before touching remote signer.
        let mut bad_sig = valid_outer.clone();
        bad_sig.content = "tampered".to_string();
        assert!(matches!(
            decrypt_private_zap_with_backend(
                &bad_sig,
                DecryptBackend::Remote(&remote),
                bob.public_key(),
                || true,
            )
            .await,
            Err(PrivateZapError::Crypto(_))
        ));
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 0);

        // 3. Recipient p-tag != active signer must fail before touching remote signer.
        let for_charlie = EventBuilder::new(Kind::ZapRequest, "")
            .tags(vec![
                Tag::public_key(charlie.public_key()),
                Tag::custom("anon", [valid_payload]),
            ])
            .finalize(&ephemeral)
            .unwrap();
        assert!(matches!(
            decrypt_private_zap_with_backend(
                &for_charlie,
                DecryptBackend::Remote(&remote),
                bob.public_key(),
                || true,
            )
            .await,
            Err(PrivateZapError::Crypto(_))
        ));
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 0);

        // 4. Malformed ciphertext/IV shape must fail before touching remote signer.
        let short_iv = bech32::encode::<bech32::Bech32>(IV_HRP, &[0x11u8; 8]).unwrap();
        let valid_ct = bech32::encode::<bech32::Bech32>(PZAP_HRP, &[0x22u8; 32]).unwrap();
        let bad_shape = EventBuilder::new(Kind::ZapRequest, "")
            .tags(vec![
                Tag::public_key(bob.public_key()),
                Tag::custom("anon", [format!("{valid_ct}_{short_iv}")]),
            ])
            .finalize(&ephemeral)
            .unwrap();
        assert!(matches!(
            decrypt_private_zap_with_backend(
                &bad_shape,
                DecryptBackend::Remote(&remote),
                bob.public_key(),
                || true,
            )
            .await,
            Err(PrivateZapError::Malformed(_))
        ));
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 0);

        // 5. Session superseded during remote await must return NoSigner and MUST NOT cache.
        let session_active = Arc::new(AtomicBool::new(true));
        let remote_superseding = CountingRemoteSigner {
            keys: bob.clone(),
            nip04_calls: AtomicUsize::new(0),
            supersede_on_decrypt: Some(Arc::clone(&session_active)),
        };
        assert!(matches!(
            decrypt_private_zap_with_backend(
                &valid_outer,
                DecryptBackend::Remote(&remote_superseding),
                bob.public_key(),
                || session_active.load(Ordering::SeqCst),
            )
            .await,
            Err(PrivateZapError::NoSigner)
        ));
        assert_eq!(remote_superseding.nip04_calls.load(Ordering::SeqCst), 1);

        // 6. Current session decrypts once (proving step 5 did not cache) and hits cache on second call.
        let ok = decrypt_private_zap_with_backend(
            &valid_outer,
            DecryptBackend::Remote(&remote),
            bob.public_key(),
            || true,
        )
        .await
        .expect("current session remote decrypt succeeds");
        assert_eq!(ok.sender_pubkey, alice.public_key());
        assert_eq!(ok.message.as_deref(), Some("hello remote"));
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 1);

        let ok_cached = decrypt_private_zap_with_backend(
            &valid_outer,
            DecryptBackend::Remote(&remote),
            bob.public_key(),
            || true,
        )
        .await
        .expect("cached remote decrypt succeeds");
        assert_eq!(ok_cached, ok);
        assert_eq!(remote.nip04_calls.load(Ordering::SeqCst), 1);
    }
}
