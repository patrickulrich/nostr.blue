//! MIP-05 `marmot-push-v2` (`kinds 446–449`) post-quantum push token encryption,
//! MLS leaf-signed gossip record codecs, `8 + 1` CSPRNG-padded anonymous trigger
//! envelopes, anti-downgrade policy, and `pending_confirmation` suppression.
//!
//! Runs strictly inside `crates/marmot` (native Desktop/Android) and
//! `crates/marmot-wasm` (`/marmot-worker.js` lazy Web Worker sidecar) — NEVER in
//! `main.wasm`.
//!
//! Key invariants:
//! - `0xF2E3` (`PUSH_NOTIFICATIONS_V2_CAPABILITY`) is advertised strictly as a
//!   **per-leaf capability** in `LeafNode.capabilities.extensions` and NEVER
//!   enters `GroupContext` / `RequiredCapabilities`.
//! - Token encryption uses `XWingDraft06` (`0x647a`, ML-KEM-768 + X25519) /
//!   `HKDF-SHA384` / `ChaCha20Poly1305` HPKE Base Mode producing exact `2,170 B`
//!   fixed-size chunks (`kem_id[2] || server_key_id[8] || enc[1120] || ct[1040]`).
//! - Owner authentication uses MLS leaf `SignWithLabel("MarmotPushRecordV2", ...)`
//!   via `cgka_engine::Engine::sign_push_record_v2` (zero Nostr signer prompts).
//! - Trigger batches pack at most `8` real chunks + `1` CSPRNG `2,170 B` padding
//!   chunk (`MIP05_V2_TRIGGER_BATCH_SIZE = 9`) inside anonymous NIP-59 `kind 446`
//!   rumors tagged `[["v", "marmot-push-v2"]]`.
//! - Anti-downgrade forbids v1 tokens inside PQ (`0x0020`) or `0x8011` groups.
//! - Token gossip (`447–449`) is forbidden for `pending_confirmation` groups.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cgka_engine::is_post_quantum_ciphersuite_id;
use cgka_engine::provider::new_crypto;
pub use cgka_traits::push_notifications::{
    PUSH_NOTIFICATIONS_V2_CAPABILITY as PUSH_NOTIFICATIONS_V2_MLS_CAPABILITY,
    PUSH_NOTIFICATIONS_V2_FEATURE, PUSH_PLATFORM_APNS_BYTE, PUSH_PLATFORM_FCM_BYTE,
    PushRecordTypeV2, PushSignedRecordV2, PushSignedRecordV2Payload,
    format_push_token_fingerprint, local_push_token_fingerprint_v1, push_token_fingerprint_v1,
    push_token_fingerprint_v1_str, push_v2_have_prefix, record_digest_v2,
};
use nostr::event::{
    Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag, UnsignedEvent,
};
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip44::{self, Version as Nip44Version};
use nostrblue_protocol::marmot_types::validate_nostr_relay_url;
use openmls_traits::crypto::OpenMlsCrypto;
use openmls_traits::types::{
    HpkeAeadType, HpkeCiphertext, HpkeConfig, HpkeKdfType, HpkeKemType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use transport_nostr_peeler::fuzzed_rumor_timestamp;
use zeroize::Zeroizing;

/// Custom MLS extension code point (`0xF2E3`) advertised strictly on `LeafNode`
/// capabilities (NEVER in `GroupContext` / `RequiredCapabilities`).
pub const PUSH_NOTIFICATIONS_V2_CAPABILITY: u16 =
    cgka_traits::push_notifications::PUSH_NOTIFICATIONS_V2_EXTENSION_TYPE;

/// Hybrid post-quantum `XWingDraft06` (`MLKEM768-X25519`) HPKE KEM identifier.
pub const XWING_DRAFT06_KEM_ID: u16 = cgka_traits::push_notifications::PUSH_V2_KEM_ID;

/// Exact byte length of one `marmot-push-v2` `EncryptedTokenV2` chunk:
/// `kem_id[2] || server_key_id[8] || enc[1120] || ciphertext[1040]`.
pub const MIP05_V2_CHUNK_BYTES: usize =
    cgka_traits::push_notifications::PUSH_ENCRYPTED_TOKEN_V2_LEN;

/// Maximum chunks carried in one NIP-59 `kind 446` trigger gift wrap
/// (`8` real `2,170 B` chunks + `1` CSPRNG `2,170 B` padding chunk = `19,530 B`).
pub const MIP05_V2_TRIGGER_BATCH_SIZE: usize = 9;

/// Maximum real token chunks per `kind 446` trigger batch (`8`).
pub const MIP05_V2_MAX_REAL_CHUNKS_PER_BATCH: usize = MIP05_V2_TRIGGER_BATCH_SIZE - 1;

/// MIP-05 anonymous push notification trigger rumor kind (`446`).
pub const KIND_MIP05_TRIGGER: u16 = 446;
/// MIP-05 MLS-internal push token update / announce / repair-ask kind (`447`),
/// aliased directly to canonical MDK `MARMOT_APP_EVENT_KIND_PUSH_TOKEN_UPDATE`.
pub const KIND_MIP05_TOKEN_UPDATE: u16 =
    cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_UPDATE as u16;
/// MIP-05 MLS-internal push token list gossip response kind (`448`),
/// aliased directly to canonical MDK `MARMOT_APP_EVENT_KIND_PUSH_TOKEN_LIST`.
pub const KIND_MIP05_TOKEN_LIST: u16 =
    cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_LIST as u16;
/// MIP-05 MLS-internal push token removal gossip kind (`449`),
/// aliased directly to canonical MDK `MARMOT_APP_EVENT_KIND_PUSH_TOKEN_REMOVAL`.
pub const KIND_MIP05_TOKEN_REMOVAL: u16 =
    cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_REMOVAL as u16;
/// Alias for [`KIND_MIP05_TOKEN_REMOVAL`] (`449`).
pub const KIND_MIP05_TOKEN_REMOVE: u16 = KIND_MIP05_TOKEN_REMOVAL;

/// Wire version string carried in `kind 446` `["v", "marmot-push-v2"]` tags and
/// `447`/`448`/`449` JSON payloads.
pub const MIP05_V2_VERSION_TAG: &str = "marmot-push-v2";

/// Byte length of an `XWingDraft06` HPKE recipient public key (`1,184 + 32`).
pub const MIP05_V2_SERVER_KEM_PK_LEN: usize = 1_216;
/// Byte length of an `XWingDraft06` HPKE seed/private key.
pub const MIP05_V2_SERVER_KEM_SK_LEN: usize = 32;
/// Byte length of `server_key_id`.
pub const MIP05_V2_SERVER_KEY_ID_LEN: usize = 8;
/// Byte length of an `XWingDraft06` HPKE encapsulated key (`1,088 + 32`).
pub const MIP05_V2_ENC_LEN: usize = 1_120;
/// Fixed padded plaintext length inside `EncryptedTokenV2`.
pub const MIP05_V2_PLAINTEXT_LEN: usize = 1_024;
/// ChaCha20-Poly1305 ciphertext + 16-byte authentication tag length.
pub const MIP05_V2_CIPHERTEXT_LEN: usize = MIP05_V2_PLAINTEXT_LEN + 16;
/// Maximum raw platform token byte length (`1024 - 1 platform - 2 len`).
pub const MIP05_V2_MAX_TOKEN_LEN: usize = MIP05_V2_PLAINTEXT_LEN - 3;

const SERVER_KEY_ID_DOMAIN: &[u8] = b"marmot-push-server-key-v2";
const HPKE_INFO_DOMAIN: &[u8] = b"marmot-push-token-v2";
const HPKE_INFO_LEN: usize = 62;
const MAX_TRIGGER_CHUNKS_PROTOCOL: usize = 32;

const fn xwing_hpke_config() -> HpkeConfig {
    HpkeConfig(
        HpkeKemType::XWingKemDraft6,
        HpkeKdfType::HkdfSha384,
        HpkeAeadType::ChaCha20Poly1305,
    )
}

/// Platform identifier encoded in `EncryptedTokenV2` plaintext byte `0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushPlatformV2 {
    Apns,
    Fcm,
}

impl PushPlatformV2 {
    pub const fn platform_byte(self) -> u8 {
        match self {
            Self::Apns => PUSH_PLATFORM_APNS_BYTE,
            Self::Fcm => PUSH_PLATFORM_FCM_BYTE,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apns => "apns",
            Self::Fcm => "fcm",
        }
    }

    pub fn from_byte(byte: u8) -> Result<Self, String> {
        match byte {
            PUSH_PLATFORM_APNS_BYTE => Ok(Self::Apns),
            PUSH_PLATFORM_FCM_BYTE => Ok(Self::Fcm),
            _ => Err(format!("Unsupported MIP-05 push platform byte: 0x{byte:02x}")),
        }
    }

    /// Strict lowercase parser matching canonical MIP-05 encoding.
    pub fn parse_strict(raw: &str) -> Result<Self, String> {
        match raw {
            "apns" => Ok(Self::Apns),
            "fcm" => Ok(Self::Fcm),
            _ => Err(format!("Unsupported MIP-05 push platform '{raw}' (expected 'apns' or 'fcm')")),
        }
    }
}

/// User-configured MIP-05 `marmot-push-v2` push server KEM configuration.
///
/// Neutral and disabled (`None`) until explicitly configured by the user.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushServerKemConfig {
    pub server_pubkey_hex: String,
    pub server_kem_pk_hex: String,
    pub server_key_id_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_hint: Option<String>,
}

/// Validated binary form of [`PushServerKemConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedPushServerKemConfig {
    pub server_pubkey: PublicKey,
    pub server_pubkey_bytes: [u8; 32],
    pub server_kem_pk: Vec<u8>,
    pub server_key_id: [u8; MIP05_V2_SERVER_KEY_ID_LEN],
    pub relay_hint: Option<String>,
}

impl PushServerKemConfig {
    /// Construct an optional config from settings fields; returns `None` when
    /// either the server pubkey or server KEM public key is absent/blank.
    pub fn from_optional(
        server_pubkey_hex: Option<&str>,
        server_kem_pk_hex: Option<&str>,
        server_key_id_hex: Option<&str>,
        relay_hint: Option<&str>,
    ) -> Option<Self> {
        let pk = server_pubkey_hex?.trim();
        let kem = server_kem_pk_hex?.trim();
        if pk.is_empty() || kem.is_empty() {
            return None;
        }
        Some(Self {
            server_pubkey_hex: pk.to_string(),
            server_kem_pk_hex: kem.to_string(),
            server_key_id_hex: server_key_id_hex.map(str::trim).unwrap_or_default().to_string(),
            relay_hint: relay_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        })
    }

    pub fn is_configured(&self) -> bool {
        !self.server_pubkey_hex.trim().is_empty() && !self.server_kem_pk_hex.trim().is_empty()
    }

    /// Parse and validate all fields, deriving or verifying `server_key_id`
    /// against `server_kem_pk` and checking any optional `relay_hint`.
    pub fn validate(&self) -> Result<ValidatedPushServerKemConfig, String> {
        let server_pubkey = PublicKey::parse(self.server_pubkey_hex.trim())
            .map_err(|e| format!("Invalid MIP-05 server pubkey: {e}"))?;
        let server_pubkey_bytes = server_pubkey.to_bytes();

        let server_kem_pk = hex::decode(self.server_kem_pk_hex.trim())
            .map_err(|e| format!("Invalid MIP-05 server KEM public key hex: {e}"))?;
        let derived_key_id = derive_server_key_id(&server_kem_pk)?;

        let trimmed_id = self.server_key_id_hex.trim();
        if !trimmed_id.is_empty() {
            let provided_bytes = hex::decode(trimmed_id)
                .map_err(|e| format!("Invalid MIP-05 server_key_id hex: {e}"))?;
            if provided_bytes.len() != MIP05_V2_SERVER_KEY_ID_LEN {
                return Err(format!(
                    "MIP-05 server_key_id must be {MIP05_V2_SERVER_KEY_ID_LEN} bytes (16 hex chars)"
                ));
            }
            if provided_bytes.as_slice() != derived_key_id.as_slice() {
                return Err(
                    "MIP-05 server_key_id does not match SHA-256 derivation of server_kem_pk"
                        .to_string(),
                );
            }
        }

        let relay_hint = match self.relay_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(hint) => {
                validate_nostr_relay_url(hint)?;
                Some(hint.to_string())
            }
            None => None,
        };

        // Perform a trial XWingDraft06 (0x647a) HPKE Base Mode seal verifying
        // `enc.len() == 1,120` so malformed ML-KEM-768 polynomial coefficients
        // (`>= 3329`) are rejected fail-closed at config save time.
        let trial_info = build_hpke_info(&server_pubkey_bytes, &derived_key_id);
        let crypto = new_crypto();
        let trial_sealed = crypto
            .hpke_seal(xwing_hpke_config(), &server_kem_pk, &trial_info, &[], &[])
            .map_err(|e| {
                format!("Invalid MIP-05 XWingDraft06 server KEM public key (trial HPKE seal failed): {e}")
            })?;
        let enc_len = trial_sealed.kem_output.as_slice().len();
        if enc_len != MIP05_V2_ENC_LEN {
            return Err(format!(
                "Invalid MIP-05 XWingDraft06 server KEM public key: trial seal enc length {enc_len} != {MIP05_V2_ENC_LEN}"
            ));
        }

        Ok(ValidatedPushServerKemConfig {
            server_pubkey,
            server_pubkey_bytes,
            server_kem_pk,
            server_key_id: derived_key_id,
            relay_hint,
        })
    }
}

// ---------------------------------------------------------------------------
// Policy guards: Anti-downgrade & pending_confirmation suppression
// ---------------------------------------------------------------------------

/// Wire version negotiated for a group's MIP-05 token gossip (`447–449`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushGossipVersion {
    V1,
    V2,
}

/// Whether legacy `marmot-push-v1` tokens are permitted in a group with the
/// given MLS ciphersuite and `0x8011` (`AccountIdentityProofV3`) requirement.
///
/// Strict anti-downgrade rule: **v1 tokens are FORBIDDEN** in any post-quantum
/// ciphersuite (`0x0020`, etc.) or `0x8011` extended group.
pub fn is_v1_token_allowed_for_group(ciphersuite_id: u16, requires_0x8011: bool) -> bool {
    !is_post_quantum_ciphersuite_id(ciphersuite_id) && !requires_0x8011
}

/// Enforce the anti-downgrade policy for inbound or outbound push token gossip.
pub fn enforce_push_gossip_version(
    version: PushGossipVersion,
    ciphersuite_id: u16,
    requires_0x8011: bool,
) -> Result<(), String> {
    if version == PushGossipVersion::V1
        && !is_v1_token_allowed_for_group(ciphersuite_id, requires_0x8011)
    {
        return Err(format!(
            "Anti-downgrade violation: marmot-push-v1 tokens are forbidden in PQ/0x8011 group (ciphersuite=0x{ciphersuite_id:04x}, requires_0x8011={requires_0x8011})"
        ));
    }
    Ok(())
}

/// Enforce that push token gossip (`447–449`) is NEVER emitted for groups
/// awaiting explicit invitation acceptance (`pending_confirmation == true`) or
/// for disbanded / removed groups.
pub fn ensure_gossip_allowed_for_group(
    pending_confirmation: bool,
    is_disbanded: bool,
    is_removed: bool,
) -> Result<(), String> {
    if pending_confirmation {
        return Err(
            "MIP-05 token gossip is forbidden for groups with pending_confirmation = true"
                .to_string(),
        );
    }
    if is_disbanded || is_removed {
        return Err(
            "MIP-05 token gossip is forbidden for disbanded or removed groups".to_string(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// XWingDraft06 (0x647a) HPKE encrypt / decrypt (exact 2,170 B chunks)
// ---------------------------------------------------------------------------

/// Derive the canonical 8-byte `server_key_id`:
/// `SHA-256("marmot-push-server-key-v2" || 0x647a_u16_be || server_kem_pk[1216])[..8]`.
pub fn derive_server_key_id(server_kem_pk: &[u8]) -> Result<[u8; MIP05_V2_SERVER_KEY_ID_LEN], String> {
    if server_kem_pk.len() != MIP05_V2_SERVER_KEM_PK_LEN {
        return Err(format!(
            "MIP-05 XWingDraft06 server KEM public key must be {MIP05_V2_SERVER_KEM_PK_LEN} bytes (got {})",
            server_kem_pk.len()
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(SERVER_KEY_ID_DOMAIN);
    hasher.update(XWING_DRAFT06_KEM_ID.to_be_bytes());
    hasher.update(server_kem_pk);
    let digest = hasher.finalize();
    let mut key_id = [0u8; MIP05_V2_SERVER_KEY_ID_LEN];
    key_id.copy_from_slice(&digest[..MIP05_V2_SERVER_KEY_ID_LEN]);
    Ok(key_id)
}

/// Derive the canonical lowercase 16-char hex `server_key_id` from a
/// hex-encoded `1,216`-byte `XWingDraft06` server KEM public key.
pub fn derive_server_key_id_hex(server_kem_pk_hex: &str) -> Result<String, String> {
    let server_kem_pk = hex::decode(server_kem_pk_hex.trim())
        .map_err(|e| format!("Invalid MIP-05 server KEM public key hex: {e}"))?;
    let key_id = derive_server_key_id(&server_kem_pk)?;
    Ok(hex::encode(key_id))
}

/// Build the canonical 62-byte HPKE `info` binding context:
/// `"marmot-push-token-v2" || 0x647a_u16_be || server_pubkey[32] || server_key_id[8]`.
pub fn build_hpke_info(
    server_pubkey: &[u8; 32],
    server_key_id: &[u8; MIP05_V2_SERVER_KEY_ID_LEN],
) -> [u8; HPKE_INFO_LEN] {
    let mut info = [0u8; HPKE_INFO_LEN];
    let domain_len = HPKE_INFO_DOMAIN.len();
    info[..domain_len].copy_from_slice(HPKE_INFO_DOMAIN);
    info[domain_len..domain_len + 2].copy_from_slice(&XWING_DRAFT06_KEM_ID.to_be_bytes());
    info[domain_len + 2..domain_len + 34].copy_from_slice(server_pubkey);
    info[domain_len + 34..].copy_from_slice(server_key_id);
    info
}

/// Parse the leading `(kem_id, server_key_id)` header of an exact `2,170 B`
/// `EncryptedTokenV2` chunk.
pub fn parse_encrypted_token_v2_header(
    chunk: &[u8],
) -> Result<(u16, [u8; MIP05_V2_SERVER_KEY_ID_LEN]), String> {
    if chunk.len() != MIP05_V2_CHUNK_BYTES {
        return Err(format!(
            "EncryptedTokenV2 chunk must be exactly {MIP05_V2_CHUNK_BYTES} bytes (got {})",
            chunk.len()
        ));
    }
    let kem_id = u16::from_be_bytes([chunk[0], chunk[1]]);
    let mut server_key_id = [0u8; MIP05_V2_SERVER_KEY_ID_LEN];
    server_key_id.copy_from_slice(&chunk[2..2 + MIP05_V2_SERVER_KEY_ID_LEN]);
    Ok((kem_id, server_key_id))
}

/// Derive a fresh `XWingDraft06` (`0x647a`) server HPKE keypair `(sk[32], pk[1216])`
/// using OS CSPRNG entropy and OpenMLS's `RustCrypto` provider.
pub fn generate_xwing_server_keypair() -> Result<(Zeroizing<Vec<u8>>, Vec<u8>), String> {
    let mut ikm = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(ikm.as_mut())
        .map_err(|e| format!("OS entropy failed for XWingDraft06 keygen: {e}"))?;
    let crypto = new_crypto();
    let kp = crypto
        .derive_hpke_keypair(xwing_hpke_config(), ikm.as_ref())
        .map_err(|e| format!("XWingDraft06 HPKE keypair derivation failed: {e}"))?;
    if kp.public.len() != MIP05_V2_SERVER_KEM_PK_LEN {
        return Err(format!(
            "Unexpected XWingDraft06 public key length: {}",
            kp.public.len()
        ));
    }
    Ok((Zeroizing::new(kp.private.to_vec()), kp.public))
}

/// Encrypt a platform device token into an exact `2,170`-byte `EncryptedTokenV2`
/// chunk using `XWingDraft06` (`0x647a`) / `HKDF-SHA384` / `ChaCha20Poly1305`
/// HPKE Base Mode.
pub fn encrypt_token_v2(
    platform: PushPlatformV2,
    token_bytes: &[u8],
    config: &PushServerKemConfig,
) -> Result<[u8; MIP05_V2_CHUNK_BYTES], String> {
    if token_bytes.is_empty() || token_bytes.len() > MIP05_V2_MAX_TOKEN_LEN {
        return Err(format!(
            "MIP-05 push token length must be 1..={MIP05_V2_MAX_TOKEN_LEN} bytes (got {})",
            token_bytes.len()
        ));
    }
    let validated = config.validate()?;
    let info = build_hpke_info(&validated.server_pubkey_bytes, &validated.server_key_id);

    let mut plaintext = Zeroizing::new([0u8; MIP05_V2_PLAINTEXT_LEN]);
    plaintext[0] = platform.platform_byte();
    let token_len = u16::try_from(token_bytes.len())
        .map_err(|_| "MIP-05 push token length overflow".to_string())?;
    plaintext[1..3].copy_from_slice(&token_len.to_be_bytes());
    plaintext[3..3 + token_bytes.len()].copy_from_slice(token_bytes);
    getrandom::getrandom(&mut plaintext[3 + token_bytes.len()..])
        .map_err(|e| format!("OS entropy failed for MIP-05 token padding: {e}"))?;

    let crypto = new_crypto();
    let sealed = crypto
        .hpke_seal(
            xwing_hpke_config(),
            &validated.server_kem_pk,
            &info,
            &[],
            plaintext.as_slice(),
        )
        .map_err(|e| format!("XWingDraft06 HPKE seal failed: {e}"))?;

    let enc = sealed.kem_output.as_slice();
    let ct = sealed.ciphertext.as_slice();
    if enc.len() != MIP05_V2_ENC_LEN || ct.len() != MIP05_V2_CIPHERTEXT_LEN {
        return Err(format!(
            "XWingDraft06 HPKE seal returned unexpected sizes (enc={}, ct={})",
            enc.len(),
            ct.len()
        ));
    }

    let mut chunk = [0u8; MIP05_V2_CHUNK_BYTES];
    chunk[0..2].copy_from_slice(&XWING_DRAFT06_KEM_ID.to_be_bytes());
    chunk[2..10].copy_from_slice(&validated.server_key_id);
    chunk[10..10 + MIP05_V2_ENC_LEN].copy_from_slice(enc);
    chunk[10 + MIP05_V2_ENC_LEN..].copy_from_slice(ct);
    Ok(chunk)
}

/// Decrypt and validate an exact `2,170`-byte `EncryptedTokenV2` chunk using
/// the push server's `XWingDraft06` private key.
pub fn decrypt_token_v2(
    chunk: &[u8],
    server_pubkey_hex: &str,
    server_kem_sk: &[u8],
    server_kem_pk: &[u8],
) -> Result<(PushPlatformV2, Vec<u8>), String> {
    let (kem_id, blob_key_id) = parse_encrypted_token_v2_header(chunk)?;
    if kem_id != XWING_DRAFT06_KEM_ID {
        return Err(format!(
            "Unsupported MIP-05 KEM ID: 0x{kem_id:04x} (expected 0x{XWING_DRAFT06_KEM_ID:04x})"
        ));
    }
    let expected_key_id = derive_server_key_id(server_kem_pk)?;
    if blob_key_id != expected_key_id {
        return Err("EncryptedTokenV2 server_key_id mismatch".to_string());
    }
    if server_kem_sk.len() != MIP05_V2_SERVER_KEM_SK_LEN {
        return Err(format!(
            "XWingDraft06 private key must be {MIP05_V2_SERVER_KEM_SK_LEN} bytes (got {})",
            server_kem_sk.len()
        ));
    }
    let server_pubkey = PublicKey::parse(server_pubkey_hex.trim())
        .map_err(|e| format!("Invalid server pubkey: {e}"))?;
    let info = build_hpke_info(&server_pubkey.to_bytes(), &expected_key_id);

    let enc = &chunk[10..10 + MIP05_V2_ENC_LEN];
    let ct = &chunk[10 + MIP05_V2_ENC_LEN..];
    let hpke_ct = HpkeCiphertext {
        kem_output: enc.to_vec().into(),
        ciphertext: ct.to_vec().into(),
    };

    let crypto = new_crypto();
    let plaintext = Zeroizing::new(
        crypto
            .hpke_open(xwing_hpke_config(), &hpke_ct, server_kem_sk, &info, &[])
            .map_err(|e| format!("XWingDraft06 HPKE open failed: {e}"))?,
    );
    if plaintext.len() != MIP05_V2_PLAINTEXT_LEN {
        return Err(format!(
            "Unexpected decrypted MIP-05 plaintext length: {}",
            plaintext.len()
        ));
    }
    let platform = PushPlatformV2::from_byte(plaintext[0])?;
    let token_len = usize::from(u16::from_be_bytes([plaintext[1], plaintext[2]]));
    if token_len == 0 || token_len > MIP05_V2_MAX_TOKEN_LEN {
        return Err(format!("Invalid decrypted MIP-05 token length: {token_len}"));
    }
    Ok((platform, plaintext[3..3 + token_len].to_vec()))
}

// ---------------------------------------------------------------------------
// 8 + 1 CSPRNG-padded trigger batching & anonymous NIP-59 kind 446 wrapping
// ---------------------------------------------------------------------------

/// Split real `2,170`-byte `EncryptedTokenV2` chunks into NIP-59 trigger batches
/// of at most `8` real chunks + `1` fresh CSPRNG `2,170`-byte padding chunk
/// (`<= 9` chunks per trigger gift wrap, keeping every event safely below 64 KiB).
pub fn build_padded_trigger_batches_v2(
    real_chunks: &[[u8; MIP05_V2_CHUNK_BYTES]],
) -> Result<Vec<Vec<[u8; MIP05_V2_CHUNK_BYTES]>>, String> {
    if real_chunks.is_empty() {
        return Err("At least one encrypted token chunk is required to build a trigger".to_string());
    }
    let mut batches = Vec::with_capacity(real_chunks.len().div_ceil(MIP05_V2_MAX_REAL_CHUNKS_PER_BATCH));
    for slice in real_chunks.chunks(MIP05_V2_MAX_REAL_CHUNKS_PER_BATCH) {
        let mut padding = [0u8; MIP05_V2_CHUNK_BYTES];
        getrandom::getrandom(&mut padding)
            .map_err(|e| format!("OS entropy failed for MIP-05 trigger padding chunk: {e}"))?;
        let mut batch = Vec::with_capacity(slice.len() + 1);
        batch.extend_from_slice(slice);
        batch.push(padding);
        batches.push(batch);
    }
    Ok(batches)
}

/// Encode `1..=32` exact `2,170`-byte chunks into base64 `kind 446` rumor content.
pub fn encode_trigger_rumor_content_v2(
    chunks: &[[u8; MIP05_V2_CHUNK_BYTES]],
) -> Result<String, String> {
    if chunks.is_empty() || chunks.len() > MAX_TRIGGER_CHUNKS_PROTOCOL {
        return Err(format!(
            "MIP-05 v2 trigger requires 1..={MAX_TRIGGER_CHUNKS_PROTOCOL} chunks (got {})",
            chunks.len()
        ));
    }
    let mut raw = Vec::with_capacity(chunks.len() * MIP05_V2_CHUNK_BYTES);
    for chunk in chunks {
        raw.extend_from_slice(chunk);
    }
    Ok(BASE64_STANDARD.encode(&raw))
}

/// Decode base64 `kind 446` rumor content back into exact `2,170`-byte chunks.
pub fn decode_trigger_rumor_content_v2(
    content: &str,
) -> Result<Vec<[u8; MIP05_V2_CHUNK_BYTES]>, String> {
    let bytes = BASE64_STANDARD
        .decode(content.trim().as_bytes())
        .map_err(|e| format!("Invalid base64 in MIP-05 trigger rumor: {e}"))?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(MIP05_V2_CHUNK_BYTES) {
        return Err(format!(
            "MIP-05 v2 trigger payload length ({}) must be a positive multiple of {MIP05_V2_CHUNK_BYTES}",
            bytes.len()
        ));
    }
    let count = bytes.len() / MIP05_V2_CHUNK_BYTES;
    if count > MAX_TRIGGER_CHUNKS_PROTOCOL {
        return Err(format!(
            "MIP-05 v2 trigger chunk count ({count}) exceeds protocol max ({MAX_TRIGGER_CHUNKS_PROTOCOL})"
        ));
    }
    let (chunk_slice, _rem) = bytes.as_chunks::<MIP05_V2_CHUNK_BYTES>();
    Ok(chunk_slice.to_vec())
}

/// Build an unsigned anonymous `marmot-push-v2` `kind 446` trigger rumor
/// carrying only `[["v", "marmot-push-v2"]]`.
pub fn build_trigger_rumor_v2(
    ephemeral_seal_pubkey: PublicKey,
    chunks: &[[u8; MIP05_V2_CHUNK_BYTES]],
    now_secs: u64,
) -> Result<UnsignedEvent, String> {
    let content = encode_trigger_rumor_content_v2(chunks)?;
    let mut rumor = EventBuilder::new(Kind::Custom(KIND_MIP05_TRIGGER), content)
        .tags([Tag::custom("v", [MIP05_V2_VERSION_TAG])])
        .custom_created_at(fuzzed_rumor_timestamp(now_secs))
        .finalize_unsigned(ephemeral_seal_pubkey);
    rumor.ensure_id();
    Ok(rumor)
}

/// Wrap one batch of chunks into an anonymous NIP-59 `kind 1059` gift wrap
/// targeting `server_pubkey` using fresh ephemeral seal + wrap keys (zero
/// Nostr account signer interaction and zero sender metadata leakage).
pub fn build_trigger_gift_wrap_v2(
    server_pubkey: PublicKey,
    chunks: &[[u8; MIP05_V2_CHUNK_BYTES]],
    now_secs: u64,
) -> Result<Event, String> {
    let seal_keys = Keys::generate();
    let wrap_keys = Keys::generate();
    let rumor = build_trigger_rumor_v2(seal_keys.public_key(), chunks, now_secs)?;
    let rumor_json = serde_json::to_string(&rumor)
        .map_err(|e| format!("Failed serializing MIP-05 trigger rumor: {e}"))?;

    let seal_content = nip44::encrypt(
        seal_keys.secret_key(),
        &server_pubkey,
        &rumor_json,
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 seal encryption failed for MIP-05 trigger: {e}"))?;
    let seal = EventBuilder::new(Kind::Seal, seal_content)
        .custom_created_at(fuzzed_rumor_timestamp(now_secs))
        .finalize(&seal_keys)
        .map_err(|e| format!("Failed signing MIP-05 trigger seal: {e}"))?;

    let wrap_content = nip44::encrypt(
        wrap_keys.secret_key(),
        &server_pubkey,
        seal.as_json(),
        Nip44Version::V2,
    )
    .map_err(|e| format!("NIP-44 wrap encryption failed for MIP-05 trigger: {e}"))?;
    EventBuilder::new(Kind::GiftWrap, wrap_content)
        .tag(Tag::public_key(server_pubkey))
        .custom_created_at(fuzzed_rumor_timestamp(now_secs))
        .finalize(&wrap_keys)
        .map_err(|e| format!("Failed signing MIP-05 trigger gift wrap: {e}"))
}

/// Split `real_chunks` into `8 + 1` CSPRNG-padded batches and wrap each batch
/// into an independent anonymous NIP-59 `kind 1059` gift wrap carrying a
/// `[["v", "marmot-push-v2"]]`-tagged `kind 446` trigger rumor.
pub fn build_padded_trigger_gift_wraps_v2(
    server_pubkey_hex: &str,
    real_chunks: &[[u8; MIP05_V2_CHUNK_BYTES]],
    now_secs: u64,
) -> Result<Vec<Event>, String> {
    let server_pubkey = PublicKey::parse(server_pubkey_hex.trim())
        .map_err(|e| format!("Invalid MIP-05 server pubkey: {e}"))?;
    let batches = build_padded_trigger_batches_v2(real_chunks)?;
    let mut wraps = Vec::with_capacity(batches.len());
    for batch in &batches {
        wraps.push(build_trigger_gift_wrap_v2(server_pubkey, batch, now_secs)?);
    }
    Ok(wraps)
}

// ---------------------------------------------------------------------------
// JSON wire payloads for MLS-internal gossip kinds 447 / 448 / 449
// ---------------------------------------------------------------------------

/// One serialized token entry inside a `marmot-push-v2` `kind 447` / `448` message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenGossipEntryV2 {
    pub member_id_hex: String,
    pub leaf_index: u32,
    pub leaf_instance_id_hex: String,
    pub platform: String,
    pub token_fingerprint: String,
    pub server_pubkey_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_hint: Option<String>,
    /// Base64-encoded `2,170`-byte `EncryptedTokenV2`.
    pub encrypted_token: String,
    pub owner_ts: u64,
    /// Base64-encoded MLS leaf `SignWithLabel("MarmotPushRecordV2", ...)` signature.
    pub owner_sig: String,
}

/// Encode the canonical 8-byte `have` prefix of a `record_digest_v2` as a
/// 12-character standard Base64 string matching MDK `push_have_element`.
pub fn push_have_element_v2(digest: &[u8; 32]) -> String {
    let prefix = push_v2_have_prefix(digest);
    BASE64_STANDARD.encode(prefix)
}

/// Serialized `marmot-push-v2` `kind 447` announce payload.
/// Always serializes `"have": [...]` (even when empty `[]`) so MDK peers
/// distinguish a fresh-join / repair-ask announce from a bare self-update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenAnnouncePayloadV2 {
    pub v: String,
    #[serde(default)]
    pub tokens: Vec<PushTokenGossipEntryV2>,
    #[serde(default)]
    pub have: Vec<String>,
}

/// Serialized `marmot-push-v2` `kind 448` token snapshot gossip payload (no `have` field).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenGossipPayloadV2 {
    pub v: String,
    #[serde(default)]
    pub tokens: Vec<PushTokenGossipEntryV2>,
}

/// One serialized removal entry inside a `marmot-push-v2` `kind 449` message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenRemovalEntryV2 {
    pub member_id_hex: String,
    pub leaf_index: u32,
    pub leaf_instance_id_hex: String,
    pub platform: String,
    pub token_fingerprint: String,
    pub server_pubkey_hex: String,
    pub owner_ts: u64,
    pub owner_sig: String,
}

/// Serialized `marmot-push-v2` `kind 449` token removal payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenRemovalPayloadV2 {
    pub v: String,
    #[serde(default)]
    pub removals: Vec<PushTokenRemovalEntryV2>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facade::app_feature_registry;
    use crate::mdk_facade::MdkAccountSession;
    use cgka_engine::push_v2::PushRecordV2VerificationInput;
    use nostrblue_protocol::marmot_types::{
        CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, LoadedMarmotPartitions,
    };

    const TEST_NOW: u64 = 1_770_000_000;

    fn init_ready_session(keys: &Keys, now: u64) -> MdkAccountSession {
        let pk_hex = keys.public_key().to_hex();
        let (mut session, init) =
            MdkAccountSession::init(&pk_hex, &LoadedMarmotPartitions::default(), now)
                .expect("init session");
        let signed: Vec<Event> = init
            .needs_proofs
            .into_iter()
            .map(|u| nostr::event::SignEvent::sign_event(keys, u).expect("sign proof"))
            .collect();
        let res = session
            .supply_signed_proofs(signed, init.proof_created_at)
            .expect("supply proofs");
        assert!(res.ready);
        session
    }

    #[test]
    fn capability_0xf2e3_is_leaf_only_and_rejected_from_required_capabilities() {
        assert_eq!(PUSH_NOTIFICATIONS_V2_CAPABILITY, 0xF2E3);
        let registry = app_feature_registry();
        let req = registry
            .get(&PUSH_NOTIFICATIONS_V2_FEATURE)
            .expect("0xF2E3 push v2 feature registered");
        assert_eq!(req.requires, PUSH_NOTIFICATIONS_V2_MLS_CAPABILITY);
        assert_eq!(req.level, cgka_traits::capabilities::RequirementLevel::Optional);

        // In a real created group, all leaves advertise 0xF2E3 while
        // GroupContext required_extensions omits 0xF2E3.
        let alice_keys = Keys::generate();
        let mut alice = init_ready_session(&alice_keys, TEST_NOW);
        let created = alice
            .create_group(
                "Push V2 Test".to_string(),
                String::new(),
                vec!["wss://relay.example.org".to_string()],
                vec![],
                vec![],
                vec![],
                Some(CIPHERSUITE_PQ_0X0020),
                None,
                vec![],
                TEST_NOW + 1,
            )
            .expect("create PQ group");
        let gid_hex = created.summary.mls_group_id_hex.clone();

        let ctx = alice
            .group_push_v2_context(&gid_hex)
            .expect("group push v2 context");
        assert!(ctx.is_pq_ciphersuite);
        assert!(ctx.all_leaves_advertise_push_v2);
        assert!(ctx.own_leaf_instance_id.is_some());

        let diag = alice.get_group_diagnostics(&gid_hex).expect("diagnostics");
        assert!(
            !diag
                .required_extensions
                .contains(&PUSH_NOTIFICATIONS_V2_CAPABILITY),
            "0xF2E3 must NEVER appear in GroupContext required_extensions"
        );
    }

    #[test]
    fn xwing_draft06_2170_byte_chunk_round_trip_and_tamper_rejection() {
        let server_keys = Keys::generate();
        let (server_sk, server_pk) = generate_xwing_server_keypair().expect("XWing keygen");
        assert_eq!(server_sk.len(), MIP05_V2_SERVER_KEM_SK_LEN);
        assert_eq!(server_pk.len(), MIP05_V2_SERVER_KEM_PK_LEN);

        let key_id = derive_server_key_id(&server_pk).expect("server_key_id");
        let cfg = PushServerKemConfig {
            server_pubkey_hex: server_keys.public_key().to_hex(),
            server_kem_pk_hex: hex::encode(&server_pk),
            server_key_id_hex: hex::encode(key_id),
            relay_hint: Some("wss://push-relay.example.org".to_string()),
        };

        let raw_token = b"fcm-token-0123456789abcdef-xwing-pq";
        let chunk = encrypt_token_v2(PushPlatformV2::Fcm, raw_token, &cfg).expect("encrypt v2");
        assert_eq!(chunk.len(), MIP05_V2_CHUNK_BYTES);

        let (kem_id, header_key_id) = parse_encrypted_token_v2_header(&chunk).expect("header");
        assert_eq!(kem_id, XWING_DRAFT06_KEM_ID);
        assert_eq!(header_key_id, key_id);

        let (platform, decrypted) = decrypt_token_v2(
            &chunk,
            &cfg.server_pubkey_hex,
            server_sk.as_slice(),
            &server_pk,
        )
        .expect("decrypt v2");
        assert_eq!(platform, PushPlatformV2::Fcm);
        assert_eq!(decrypted, raw_token);

        // Tampering any ciphertext byte must fail AEAD authentication.
        let mut tampered = chunk;
        tampered[MIP05_V2_CHUNK_BYTES - 1] ^= 0xFF;
        assert!(
            decrypt_token_v2(
                &tampered,
                &cfg.server_pubkey_hex,
                server_sk.as_slice(),
                &server_pk,
            )
            .is_err()
        );

        // Wrong server pubkey binds HPKE info and must fail.
        let other_server = Keys::generate().public_key().to_hex();
        assert!(
            decrypt_token_v2(&chunk, &other_server, server_sk.as_slice(), &server_pk).is_err()
        );
    }

    #[test]
    fn trigger_8_plus_1_csprng_padding_and_nip59_kind_446_round_trip() {
        let server_keys = Keys::generate();
        let (server_sk, server_pk) = generate_xwing_server_keypair().expect("XWing keygen");
        let cfg = PushServerKemConfig {
            server_pubkey_hex: server_keys.public_key().to_hex(),
            server_kem_pk_hex: hex::encode(&server_pk),
            server_key_id_hex: String::new(),
            relay_hint: None,
        };

        // 10 real chunks split into [8 + 1 padding = 9] and [2 + 1 padding = 3].
        let mut real_chunks = Vec::with_capacity(10);
        for i in 0..10u8 {
            let tok = format!("device-token-{i}");
            real_chunks.push(
                encrypt_token_v2(PushPlatformV2::Apns, tok.as_bytes(), &cfg).expect("encrypt"),
            );
        }
        let batches = build_padded_trigger_batches_v2(&real_chunks).expect("batches");
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), MIP05_V2_TRIGGER_BATCH_SIZE); // 8 + 1 = 9
        assert_eq!(batches[1].len(), 3); // 2 + 1 = 3

        let wraps =
            build_padded_trigger_gift_wraps_v2(&cfg.server_pubkey_hex, &real_chunks, TEST_NOW)
                .expect("gift wraps");
        assert_eq!(wraps.len(), 2);

        // Verify the server can unwrap the first 9-chunk gift wrap and inspect tags + chunks.
        let wrap0 = &wraps[0];
        assert_eq!(wrap0.kind, Kind::GiftWrap);
        assert!(wrap0.verify().is_ok());
        assert!(wrap0.as_json().len() < 65_536, "9-chunk wrap must fit under 64 KiB");

        let seal_json = nip44::decrypt(server_keys.secret_key(), &wrap0.pubkey, &wrap0.content)
            .expect("decrypt seal");
        let seal = Event::from_json(&seal_json).expect("parse seal");
        assert_eq!(seal.kind, Kind::Seal);
        assert!(seal.verify().is_ok());

        let rumor_json = nip44::decrypt(server_keys.secret_key(), &seal.pubkey, &seal.content)
            .expect("decrypt rumor");
        let rumor = UnsignedEvent::from_json(&rumor_json).expect("parse rumor");
        assert_eq!(rumor.kind.as_u16(), KIND_MIP05_TRIGGER);
        assert_eq!(rumor.tags.len(), 1);
        assert_eq!(
            rumor.tags[0].as_slice(),
            &["v".to_string(), MIP05_V2_VERSION_TAG.to_string()][..]
        );

        let decoded_chunks = decode_trigger_rumor_content_v2(&rumor.content).expect("decode chunks");
        assert_eq!(decoded_chunks.len(), MIP05_V2_TRIGGER_BATCH_SIZE);

        // First 8 chunks decrypt cleanly; 9th chunk is CSPRNG padding and fails decryption.
        for (idx, chunk) in decoded_chunks.iter().take(8).enumerate() {
            let (plat, tok) = decrypt_token_v2(
                chunk,
                &cfg.server_pubkey_hex,
                server_sk.as_slice(),
                &server_pk,
            )
            .expect("real chunk decrypts");
            assert_eq!(plat, PushPlatformV2::Apns);
            assert_eq!(tok, format!("device-token-{idx}").as_bytes());
        }
        assert!(
            decrypt_token_v2(
                &decoded_chunks[8],
                &cfg.server_pubkey_hex,
                server_sk.as_slice(),
                &server_pk,
            )
            .is_err(),
            "9th CSPRNG padding chunk must not decrypt"
        );
    }

    #[test]
    fn mls_leaf_sign_and_verify_push_record_v2_without_nostr_signer() {
        let alice_keys = Keys::generate();
        let mut alice = init_ready_session(&alice_keys, TEST_NOW);
        let created = alice
            .create_group(
                "Leaf Sign V2".to_string(),
                String::new(),
                vec!["wss://relay.example.org".to_string()],
                vec![],
                vec![],
                vec![],
                Some(CIPHERSUITE_PQ_0X0020),
                None,
                vec![],
                TEST_NOW + 1,
            )
            .expect("create group");
        let gid_hex = created.summary.mls_group_id_hex.clone();
        let gid_bytes = hex::decode(&gid_hex).unwrap();

        let server_keys = Keys::generate();
        let (_, server_pk) = generate_xwing_server_keypair().expect("XWing keygen");
        let cfg = PushServerKemConfig {
            server_pubkey_hex: server_keys.public_key().to_hex(),
            server_kem_pk_hex: hex::encode(&server_pk),
            server_key_id_hex: String::new(),
            relay_hint: Some("wss://push.example.org".to_string()),
        };
        let enc_chunk = encrypt_token_v2(PushPlatformV2::Fcm, b"tok-mls-leaf", &cfg).unwrap();
        let member_bytes = alice_keys.public_key().to_bytes();
        let fp = push_token_fingerprint_v1(
            &gid_bytes,
            &member_bytes,
            PUSH_PLATFORM_FCM_BYTE,
            b"tok-mls-leaf",
        )
        .unwrap();

        let signed = alice
            .sign_push_record_v2(
                &gid_hex,
                PUSH_PLATFORM_FCM_BYTE,
                &cfg.server_pubkey_hex,
                fp,
                TEST_NOW + 2,
                PushSignedRecordV2Payload::Token {
                    relay_hint: cfg.relay_hint.as_deref(),
                    encrypted_token: &enc_chunk,
                },
            )
            .expect("MLS leaf sign_push_record_v2 succeeds with zero Nostr signer calls");

        let verify_input = PushRecordV2VerificationInput {
            member_id: member_bytes,
            leaf_index: signed.leaf_index,
            leaf_instance_id: signed.leaf_instance_id,
            platform: PUSH_PLATFORM_FCM_BYTE,
            server_pubkey: server_keys.public_key().to_bytes(),
            token_fingerprint: fp,
            owner_ts: TEST_NOW + 2,
            payload: PushSignedRecordV2Payload::Token {
                relay_hint: cfg.relay_hint.as_deref(),
                encrypted_token: &enc_chunk,
            },
        };
        let verified = alice
            .verify_push_record_v2(&gid_hex, &verify_input, &signed.owner_sig)
            .expect("verify call")
            .expect("signature must verify against canonical ratchet tree");
        assert_eq!(verified.record_digest_v2, signed.record_digest_v2);
        assert_eq!(verified.leaf_sig_key_hash, signed.leaf_sig_key_hash);
    }

    #[test]
    fn anti_downgrade_forbids_v1_in_pq_and_0x8011_groups() {
        // PQ 0x0020 group: v1 forbidden even if requires_0x8011=false
        assert!(!is_v1_token_allowed_for_group(CIPHERSUITE_PQ_0X0020, false));
        assert!(enforce_push_gossip_version(PushGossipVersion::V1, CIPHERSUITE_PQ_0X0020, false).is_err());
        assert!(enforce_push_gossip_version(PushGossipVersion::V2, CIPHERSUITE_PQ_0X0020, false).is_ok());

        // Classical 0x0001 group requiring 0x8011: v1 forbidden
        assert!(!is_v1_token_allowed_for_group(CIPHERSUITE_CLASSICAL_0X0001, true));
        assert!(enforce_push_gossip_version(PushGossipVersion::V1, CIPHERSUITE_CLASSICAL_0X0001, true).is_err());
        assert!(enforce_push_gossip_version(PushGossipVersion::V2, CIPHERSUITE_CLASSICAL_0X0001, true).is_ok());

        // Classical legacy group without 0x8011: both v1 and v2 allowed
        assert!(is_v1_token_allowed_for_group(CIPHERSUITE_CLASSICAL_0X0001, false));
        assert!(enforce_push_gossip_version(PushGossipVersion::V1, CIPHERSUITE_CLASSICAL_0X0001, false).is_ok());
    }

    #[test]
    fn pending_confirmation_suppresses_token_gossip() {
        assert!(ensure_gossip_allowed_for_group(true, false, false).is_err());
        assert!(ensure_gossip_allowed_for_group(false, true, false).is_err());
        assert!(ensure_gossip_allowed_for_group(false, false, true).is_err());
        assert!(ensure_gossip_allowed_for_group(false, false, false).is_ok());
    }

    #[test]
    fn mip05_kind_constants_match_canonical_mdk_values() {
        assert_eq!(KIND_MIP05_TRIGGER, 446);
        assert_eq!(
            u64::from(KIND_MIP05_TOKEN_UPDATE),
            cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_UPDATE
        );
        assert_eq!(KIND_MIP05_TOKEN_UPDATE, 447);
        assert_eq!(
            u64::from(KIND_MIP05_TOKEN_LIST),
            cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_LIST
        );
        assert_eq!(KIND_MIP05_TOKEN_LIST, 448);
        assert_eq!(
            u64::from(KIND_MIP05_TOKEN_REMOVAL),
            cgka_traits::push_notifications::MARMOT_APP_EVENT_KIND_PUSH_TOKEN_REMOVAL
        );
        assert_eq!(KIND_MIP05_TOKEN_REMOVAL, 449);
        assert_eq!(KIND_MIP05_TOKEN_REMOVE, 449);
    }

    #[test]
    fn validate_rejects_malformed_ml_kem_768_coefficients_via_trial_seal() {
        let server_keys = Keys::generate();
        // Every 12-bit ML-KEM-768 polynomial coefficient in 0xFF..FF is 4095 >= 3329.
        let malformed_kem_pk = vec![0xFFu8; MIP05_V2_SERVER_KEM_PK_LEN];
        let bad_cfg = PushServerKemConfig {
            server_pubkey_hex: server_keys.public_key().to_hex(),
            server_kem_pk_hex: hex::encode(&malformed_kem_pk),
            server_key_id_hex: String::new(),
            relay_hint: None,
        };
        let err = bad_cfg
            .validate()
            .expect_err("malformed ML-KEM-768 public key must fail trial XWingDraft06 HPKE seal");
        assert!(
            err.contains("trial HPKE seal") || err.contains("Invalid MIP-05"),
            "unexpected error: {err}"
        );

        // A genuine generated XWingDraft06 keypair passes trial seal validation.
        let (_sk, good_pk) = generate_xwing_server_keypair().expect("XWing keygen");
        let good_cfg = PushServerKemConfig {
            server_pubkey_hex: server_keys.public_key().to_hex(),
            server_kem_pk_hex: hex::encode(&good_pk),
            server_key_id_hex: String::new(),
            relay_hint: Some("wss://push.example.org".to_string()),
        };
        let validated = good_cfg.validate().expect("valid XWing key passes trial seal");
        assert_eq!(validated.server_kem_pk.len(), MIP05_V2_SERVER_KEM_PK_LEN);
    }
}
