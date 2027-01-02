//! Canonical inner `kind 473` (`bring_history`) encrypted history bundle &
//! delivery inside the `0x800e` account device group.
//!
//! Wire format & cryptographic invariants:
//! - Inner Nostr event kind: `473` (`KIND_HISTORY_DELIVERY`), max content `32,768 B`.
//! - Canonical JSON:
//!   `{"v":1,"from":"<slot>","to":"<slot>","chat":"<gid>","sealed":"<b64>","bundle":"<b64>" | "blossom":["<server>",...]}`.
//! - `sealed`: 32-byte one-use ChaCha20-Poly1305 key || 32-byte ciphertext SHA-256,
//!   HPKE-sealed to the recipient device's `DeviceEntryV1.history_key` under the
//!   device group's ciphersuite with domain context
//!   `encode_component_vectors(&[b"marmot history delivery v1", from_slot, to_slot, chat])`.
//! - Bundle payload: ChaCha20-Poly1305 with all-zero 12-byte nonce and AAD
//!   `"marmot history bundle v1"`, JSON `v: 1` (single group) or `v: 2` (with
//!   `lineage` up to 64 `ReInitLink` hops), carrying per-event `epoch`, `retention`,
//!   moderation `grant`, and per-file `keys: [{ciphertext_sha256, key}]` — NEVER
//!   raw epoch media exporter secrets.
//! - Inline ceiling: `23,552 B` classical / `22,528 B` PQ, max `8` inline bundles;
//!   overflow via `1..=4` Blossom servers up to `16 × 8 MiB` chunks.

use super::*;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Canonical inner Nostr event kind for device-to-device history delivery.
pub const KIND_HISTORY_DELIVERY: u16 = 473;
/// Maximum byte length of a `kind 473` JSON content payload.
pub const MAX_HISTORY_DELIVERY_CONTENT_BYTES: usize = 32_768;
/// Maximum inline history bundle plaintext size for classical ciphersuites (`0x0001`).
pub const INLINE_BUNDLE_MAX_PLAINTEXT: usize = 23_552;
/// Maximum inline history bundle plaintext size for post-quantum ciphersuites (`0x0020`).
pub const INLINE_BUNDLE_MAX_PLAINTEXT_PQ: usize = 22_528;
/// Maximum number of inline history bundles permitted for a single chat transfer.
pub const MAX_INLINE_BUNDLES: usize = 8;
/// Maximum number of Blossom-hosted overflow bundles permitted for a single chat transfer.
pub const MAX_BLOSSOM_BUNDLES: usize = 16;
/// Maximum plaintext bytes for a single Blossom-hosted history bundle chunk (`8 MiB`).
pub const HISTORY_BUNDLE_MAX_PLAINTEXT: usize = 8 * 1024 * 1024;
/// Maximum number of Blossom server URLs carried in an overflow `kind 473` payload.
pub const MAX_BLOSSOM_SERVERS: usize = 4;
/// Maximum number of `ReInitLink` hops carried in a `v: 2` history bundle lineage.
pub const MAX_REINIT_LINKS: usize = 64;
/// ChaCha20-Poly1305 AEAD associated data for history bundles.
pub const HISTORY_BUNDLE_AAD: &[u8] = b"marmot history bundle v1";
/// Domain-separation purpose string for sealing `(key || ciphertext_sha256)`.
pub const HISTORY_DELIVERY_PURPOSE: &[u8] = b"marmot history delivery v1";
/// Byte length of the one-use ChaCha20-Poly1305 bundle key.
pub const HISTORY_BUNDLE_KEY_LEN: usize = 32;
/// Byte length of the bundle ciphertext SHA-256 digest.
pub const HISTORY_BUNDLE_HASH_LEN: usize = 32;
/// Byte length of the plaintext sealed to the recipient's history key (`key || sha256`).
pub const HISTORY_SEALED_PLAINTEXT_LEN: usize = HISTORY_BUNDLE_KEY_LEN + HISTORY_BUNDLE_HASH_LEN;
/// Poly1305 authentication tag length.
const CHACHA20_POLY1305_TAG_LEN: usize = 16;

/// Internal tag marker instructing `encrypt_group_app_event` to build & seal a
/// canonical `kind 473` `HistoryDelivery` inside the engine/worker.
pub const INTERNAL_HISTORY_BUILD_TAG: &str = "nb_history_build";
/// Internal tag marker instructing `encrypt_group_app_event` to seal a Blossom
/// overflow `HistoryBundle` (`<= 8 MiB`) inside the engine/worker without
/// running `ChaCha20Poly1305` on the main UI thread.
pub const INTERNAL_HISTORY_SEAL_BLOSSOM_TAG: &str = "nb_history_seal_blossom";
/// Internal tag marker instructing `encrypt_group_app_event` to open a downloaded
/// Blossom overflow history bundle inside the engine/worker without putting
/// `ChaCha20Poly1305` on the main UI thread.
pub const INTERNAL_HISTORY_OPEN_BLOSSOM_TAG: &str = "nb_history_open_blossom";
/// Largest integer accepted by MDK history bundles (`2^53 - 1`).
pub const HISTORY_MAX_INTEGER: u64 = 9_007_199_254_740_991;

/// Maximum inline bundle plaintext ceiling for the device group's ciphersuite.
pub fn inline_bundle_max_plaintext(ciphersuite_id: u16) -> usize {
    if is_post_quantum_ciphersuite_id(ciphersuite_id) {
        INLINE_BUNDLE_MAX_PLAINTEXT_PQ
    } else {
        INLINE_BUNDLE_MAX_PLAINTEXT
    }
}

/// Canonical domain-separated context passed to `Engine::seal_history_for_ciphersuite`
/// and `Engine::open_history_for_ciphersuite`.
pub fn delivery_context(from: &DeviceSlotId, to: &DeviceSlotId, chat: &[u8]) -> Vec<u8> {
    encode_component_vectors(&[
        HISTORY_DELIVERY_PURPOSE,
        from.as_slice(),
        to.as_slice(),
        chat,
    ])
}

/// Pack `(key, ciphertext_sha256)` into the canonical 64-byte sealed plaintext.
pub fn pack_sealed_key_and_hash(
    key: &[u8; HISTORY_BUNDLE_KEY_LEN],
    ciphertext_sha256: &[u8; HISTORY_BUNDLE_HASH_LEN],
) -> Zeroizing<[u8; HISTORY_SEALED_PLAINTEXT_LEN]> {
    let mut buf = Zeroizing::new([0u8; HISTORY_SEALED_PLAINTEXT_LEN]);
    buf[..HISTORY_BUNDLE_KEY_LEN].copy_from_slice(key);
    buf[HISTORY_BUNDLE_KEY_LEN..].copy_from_slice(ciphertext_sha256);
    buf
}

/// Unpack the canonical 64-byte sealed plaintext into `(key, ciphertext_sha256)`.
pub fn unpack_sealed_key_and_hash(
    plain: &[u8],
) -> Result<(Zeroizing<[u8; HISTORY_BUNDLE_KEY_LEN]>, [u8; HISTORY_BUNDLE_HASH_LEN]), String> {
    if plain.len() != HISTORY_SEALED_PLAINTEXT_LEN {
        return Err(format!(
            "invalid sealed history plaintext length {} (expected {HISTORY_SEALED_PLAINTEXT_LEN})",
            plain.len()
        ));
    }
    let mut key = Zeroizing::new([0u8; HISTORY_BUNDLE_KEY_LEN]);
    let mut hash = [0u8; HISTORY_BUNDLE_HASH_LEN];
    key.copy_from_slice(&plain[..HISTORY_BUNDLE_KEY_LEN]);
    hash.copy_from_slice(&plain[HISTORY_BUNDLE_KEY_LEN..]);
    Ok((key, hash))
}

/// A message's position in chat order: `(epoch, created_at, id)` matching MDK
/// `marmot_app::history_bundle::ChatPosition`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPosition {
    pub epoch: u64,
    pub at: u64,
    pub id: String,
}

/// One MLS `ReInit` hop matching MDK `marmot_app::history_bundle::ReInitLink`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReInitLink {
    pub predecessor: String,
    pub successor: String,
    pub old_epoch: u64,
    pub ciphersuite: u16,
}

/// Verify that `links` form a valid, cycle-free chain of `ReInit` hops from
/// `from_chat` to `to_chat` (oldest first, `<= MAX_REINIT_LINKS` hops).
pub fn links_lead(from_chat: &str, links: &[ReInitLink], to_chat: &str) -> bool {
    if links.is_empty() || links.len() > MAX_REINIT_LINKS {
        return false;
    }
    let mut seen = BTreeSet::from([from_chat]);
    let mut at = from_chat;
    for link in links {
        if validate_lower_hex("lineage.predecessor", &link.predecessor, None).is_err()
            || validate_lower_hex("lineage.successor", &link.successor, None).is_err()
            || link.predecessor == link.successor
            || link.old_epoch > HISTORY_MAX_INTEGER
            || link.predecessor != at
            || !seen.insert(link.successor.as_str())
        {
            return false;
        }
        at = link.successor.as_str();
    }
    at == to_chat
}

/// Per-file decryption key bound strictly to one encrypted attachment's ciphertext
/// SHA-256 digest — NEVER a raw epoch media exporter secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileKey {
    pub ciphertext_sha256: String,
    pub key: String,
}

impl std::fmt::Debug for FileKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileKey")
            .field("ciphertext_sha256", &self.ciphertext_sha256)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl Drop for FileKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl ZeroizeOnDrop for FileKey {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundledEvent {
    pub event: serde_json::Value,
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<FileKey>>,
}

/// Canonical `HistoryBundle` matching MDK `marmot_app::history_bundle::HistoryBundle`:
/// - `v: 1`: `{"v":1,"chat":...,"from":P,"to":P,"events":[E,...]}`
/// - `v: 2`: `{"v":2,"chat":...,"from":P,"to":P,"events":[E,...],"lineage":[R,...]}`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryBundle {
    pub v: u64,
    pub chat: String,
    pub from: ChatPosition,
    pub to: ChatPosition,
    pub events: Vec<BundledEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Vec<ReInitLink>>,
}

fn validate_lower_hex(field: &str, value: &str, exact_bytes: Option<usize>) -> Result<Vec<u8>, String> {
    if value.is_empty() || value.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(format!("{field} must be non-empty lowercase hex"));
    }
    let decoded = hex::decode(value).map_err(|e| format!("invalid hex in {field}: {e}"))?;
    if let Some(expected) = exact_bytes
        && decoded.len() != expected
    {
        return Err(format!(
            "{field} must decode to {expected} bytes (got {})",
            decoded.len()
        ));
    }
    Ok(decoded)
}

fn validate_file_key_material(key_str: &str) -> Result<[u8; 32], String> {
    let trimmed = key_str.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(trimmed).map_err(|e| format!("invalid hex file key: {e}"))?;
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        return Ok(out);
    }
    let decoded = BASE64_STANDARD
        .decode(trimmed.as_bytes())
        .map_err(|e| format!("invalid base64 file key: {e}"))?;
    if decoded.len() != 32 {
        return Err(format!(
            "per-file key must be exactly 32 bytes (got {})",
            decoded.len()
        ));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

impl ChatPosition {
    pub fn validate(&self, field: &str) -> Result<(), String> {
        if self.epoch > HISTORY_MAX_INTEGER || self.at > HISTORY_MAX_INTEGER {
            return Err(format!("{field} integer exceeds JS safe integer bound"));
        }
        validate_lower_hex(&format!("{field}.id"), &self.id, Some(32))?;
        Ok(())
    }

    pub fn from_bundled_event(ev: &BundledEvent) -> Option<Self> {
        let obj = ev.event.as_object()?;
        let id = obj.get("id")?.as_str()?.trim().to_ascii_lowercase();
        let at = obj.get("created_at").and_then(|v| v.as_u64()).unwrap_or(0);
        Some(Self {
            epoch: ev.epoch,
            at,
            id,
        })
    }
}

impl HistoryBundle {
    pub fn validate(&self) -> Result<(), String> {
        match self.v {
            1 => {
                if self.lineage.is_some() {
                    return Err("history bundle v1 must not include ReInit lineage".to_string());
                }
            }
            2 => {
                let Some(ref lineage) = self.lineage else {
                    return Err("history bundle v2 must include ReInit lineage".to_string());
                };
                if lineage.is_empty() {
                    return Err("history bundle v2 must include at least one ReInitLink".to_string());
                }
                if lineage.len() > MAX_REINIT_LINKS {
                    return Err(format!(
                        "history bundle v2 lineage exceeds maximum of {MAX_REINIT_LINKS} hops"
                    ));
                }
                let mut seen = BTreeSet::from([self.chat.as_str()]);
                let mut at = self.chat.as_str();
                for link in lineage {
                    validate_lower_hex("lineage.predecessor", &link.predecessor, None)?;
                    validate_lower_hex("lineage.successor", &link.successor, None)?;
                    if link.predecessor == link.successor {
                        return Err("history bundle ReInitLink self-loop rejected".to_string());
                    }
                    if link.old_epoch > HISTORY_MAX_INTEGER {
                        return Err("history bundle ReInitLink old_epoch exceeds bound".to_string());
                    }
                    if link.predecessor != at || !seen.insert(link.successor.as_str()) {
                        return Err("history bundle v2 lineage does not form a valid chain from chat".to_string());
                    }
                    at = link.successor.as_str();
                }
            }
            other => {
                return Err(format!("unsupported history bundle version {other}"));
            }
        }
        validate_lower_hex("chat", &self.chat, None)?;
        self.from.validate("from")?;
        self.to.validate("to")?;
        if self.from > self.to {
            return Err("history bundle from position must not exceed to position".to_string());
        }
        for ev in &self.events {
            if !ev.event.is_object() {
                return Err("bundled event payload must be a JSON object".to_string());
            }
            if ev.epoch > HISTORY_MAX_INTEGER {
                return Err("bundled event epoch exceeds bound".to_string());
            }
            if let Some(ret) = ev.retention
                && ret > HISTORY_MAX_INTEGER
            {
                return Err("bundled event retention exceeds bound".to_string());
            }
            if let Some(ref keys) = ev.keys {
                if keys.is_empty() {
                    return Err("bundled event keys array must be omitted when empty".to_string());
                }
                for fk in keys {
                    validate_lower_hex("keys.ciphertext_sha256", &fk.ciphertext_sha256, Some(32))?;
                    validate_file_key_material(&fk.key)?;
                }
            }
        }
        Ok(())
    }
}

/// Sealed ChaCha20-Poly1305 history bundle ready for inline `kind 473` inclusion
/// or Blossom upload.
pub struct SealedHistoryBundle {
    pub key: Zeroizing<[u8; HISTORY_BUNDLE_KEY_LEN]>,
    pub ciphertext: Vec<u8>,
    pub ciphertext_sha256: [u8; HISTORY_BUNDLE_HASH_LEN],
}

/// Encrypt a validated [`HistoryBundle`] using a fresh 32-byte one-use
/// ChaCha20-Poly1305 key, all-zero 12-byte nonce, and AAD `"marmot history bundle v1"`.
pub fn seal_history_bundle(
    bundle: &HistoryBundle,
    max_plaintext_bytes: usize,
) -> Result<SealedHistoryBundle, String> {
    bundle.validate()?;
    let plaintext = serde_json::to_vec(bundle)
        .map_err(|e| format!("failed serializing HistoryBundle: {e}"))?;
    let cap = max_plaintext_bytes.min(HISTORY_BUNDLE_MAX_PLAINTEXT);
    if plaintext.len() > cap {
        return Err(format!(
            "history bundle plaintext ({} B) exceeds limit ({cap} B)",
            plaintext.len()
        ));
    }
    let mut key = Zeroizing::new([0u8; HISTORY_BUNDLE_KEY_LEN]);
    getrandom::getrandom(key.as_mut())
        .map_err(|e| format!("entropy error generating history bundle key: {e}"))?;
    let cipher = ChaCha20Poly1305::new(key.as_slice().into());
    let zero_nonce = Nonce::from_slice(&[0u8; 12]);
    let ciphertext = cipher
        .encrypt(
            zero_nonce,
            Payload {
                msg: &plaintext,
                aad: HISTORY_BUNDLE_AAD,
            },
        )
        .map_err(|_| "ChaCha20-Poly1305 history bundle encryption failed".to_string())?;
    let ciphertext_sha256: [u8; HISTORY_BUNDLE_HASH_LEN] = Sha256::digest(&ciphertext).into();
    Ok(SealedHistoryBundle {
        key,
        ciphertext,
        ciphertext_sha256,
    })
}

/// Verify SHA-256 and decrypt a ChaCha20-Poly1305 history bundle using all-zero
/// 12-byte nonce and AAD `"marmot history bundle v1"`.
pub fn open_history_bundle(
    key: &[u8; HISTORY_BUNDLE_KEY_LEN],
    expected_ciphertext_sha256: &[u8; HISTORY_BUNDLE_HASH_LEN],
    ciphertext: &[u8],
    max_plaintext_bytes: usize,
) -> Result<HistoryBundle, String> {
    let cap = max_plaintext_bytes.min(HISTORY_BUNDLE_MAX_PLAINTEXT);
    let max_ct = cap.saturating_add(CHACHA20_POLY1305_TAG_LEN);
    if ciphertext.len() < CHACHA20_POLY1305_TAG_LEN || ciphertext.len() > max_ct {
        return Err(format!(
            "history bundle ciphertext length {} outside bounds [{CHACHA20_POLY1305_TAG_LEN}, {max_ct}]",
            ciphertext.len()
        ));
    }
    let actual_sha: [u8; HISTORY_BUNDLE_HASH_LEN] = Sha256::digest(ciphertext).into();
    if actual_sha != *expected_ciphertext_sha256 {
        return Err("history bundle ciphertext SHA-256 mismatch".to_string());
    }
    let cipher = ChaCha20Poly1305::new(key.as_slice().into());
    let zero_nonce = Nonce::from_slice(&[0u8; 12]);
    let plaintext = cipher
        .decrypt(
            zero_nonce,
            Payload {
                msg: ciphertext,
                aad: HISTORY_BUNDLE_AAD,
            },
        )
        .map_err(|_| "ChaCha20-Poly1305 history bundle authentication failed".to_string())?;
    if plaintext.len() > cap {
        return Err(format!(
            "decrypted history bundle ({} B) exceeds limit ({cap} B)",
            plaintext.len()
        ));
    }
    let bundle: HistoryBundle = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("invalid decrypted HistoryBundle JSON: {e}"))?;
    bundle.validate()?;
    Ok(bundle)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryDeliveryPayload {
    Inline(Vec<u8>),
    Blossom(Vec<String>),
}

/// Canonical inner `kind 473` history delivery envelope inside the `0x800e` device group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryDelivery {
    pub v: u8,
    pub from: DeviceSlotId,
    pub to: DeviceSlotId,
    pub chat: Vec<u8>,
    pub sealed: Vec<u8>,
    pub payload: HistoryDeliveryPayload,
}

#[derive(Serialize)]
struct WireHistoryDeliveryInline<'a> {
    v: u8,
    from: String,
    to: String,
    chat: String,
    sealed: String,
    bundle: String,
    #[serde(skip_serializing)]
    _marker: std::marker::PhantomData<&'a ()>,
}

#[derive(Serialize)]
struct WireHistoryDeliveryBlossom<'a> {
    v: u8,
    from: String,
    to: String,
    chat: String,
    sealed: String,
    blossom: &'a [String],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireHistoryDeliveryDecode {
    v: u8,
    from: String,
    to: String,
    chat: String,
    sealed: String,
    #[serde(default)]
    bundle: Option<String>,
    #[serde(default)]
    blossom: Option<Vec<String>>,
}

fn validate_history_blossom_servers(servers: &[String]) -> Result<Vec<String>, String> {
    if servers.is_empty() || servers.len() > MAX_BLOSSOM_SERVERS {
        return Err(format!(
            "history delivery blossom list must contain 1..={MAX_BLOSSOM_SERVERS} servers"
        ));
    }
    let mut normalized = Vec::with_capacity(servers.len());
    for raw in servers {
        let valid = nostrblue_protocol::validation::validate_blossom_server_url(raw)
            .map_err(|e| format!("invalid Blossom server URL in kind 473 delivery: {e}"))?;
        if !normalized.contains(&valid) {
            normalized.push(valid);
        }
    }
    if normalized.is_empty() {
        return Err("history delivery blossom list contains no valid HTTPS servers".to_string());
    }
    Ok(normalized)
}

impl HistoryDelivery {
    pub fn encode_canonical(&self) -> Result<String, String> {
        if self.v != 1 {
            return Err(format!("unsupported kind 473 delivery version {}", self.v));
        }
        if self.from == self.to {
            return Err("kind 473 delivery from and to slots must differ".to_string());
        }
        if self.chat.is_empty() || self.sealed.is_empty() {
            return Err("kind 473 delivery requires non-empty chat and sealed fields".to_string());
        }
        let from = hex::encode(self.from);
        let to = hex::encode(self.to);
        let chat = hex::encode(&self.chat);
        let sealed = BASE64_STANDARD.encode(&self.sealed);
        let json = match &self.payload {
            HistoryDeliveryPayload::Inline(ct) => {
                if ct.is_empty() {
                    return Err("kind 473 inline bundle must be non-empty".to_string());
                }
                let wire = WireHistoryDeliveryInline {
                    v: self.v,
                    from,
                    to,
                    chat,
                    sealed,
                    bundle: BASE64_STANDARD.encode(ct),
                    _marker: std::marker::PhantomData,
                };
                serde_json::to_string(&wire)
                    .map_err(|e| format!("failed encoding kind 473 delivery: {e}"))?
            }
            HistoryDeliveryPayload::Blossom(servers) => {
                let valid_servers = validate_history_blossom_servers(servers)?;
                let wire = WireHistoryDeliveryBlossom {
                    v: self.v,
                    from,
                    to,
                    chat,
                    sealed,
                    blossom: &valid_servers,
                };
                serde_json::to_string(&wire)
                    .map_err(|e| format!("failed encoding kind 473 delivery: {e}"))?
            }
        };
        if json.len() > MAX_HISTORY_DELIVERY_CONTENT_BYTES {
            return Err(format!(
                "kind 473 delivery JSON ({} B) exceeds maximum ({MAX_HISTORY_DELIVERY_CONTENT_BYTES} B)",
                json.len()
            ));
        }
        Ok(json)
    }

    pub fn decode_canonical(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_HISTORY_DELIVERY_CONTENT_BYTES {
            return Err(format!(
                "kind 473 delivery JSON ({} B) exceeds maximum ({MAX_HISTORY_DELIVERY_CONTENT_BYTES} B)",
                raw.len()
            ));
        }
        let wire: WireHistoryDeliveryDecode = serde_json::from_str(raw)
            .map_err(|e| format!("invalid kind 473 delivery JSON: {e}"))?;
        if wire.v != 1 {
            return Err(format!("unsupported kind 473 delivery version {}", wire.v));
        }
        let from_vec = validate_lower_hex("from", &wire.from, Some(32))?;
        let to_vec = validate_lower_hex("to", &wire.to, Some(32))?;
        let mut from = [0u8; 32];
        let mut to = [0u8; 32];
        from.copy_from_slice(&from_vec);
        to.copy_from_slice(&to_vec);
        if from == to {
            return Err("kind 473 delivery from and to slots must differ".to_string());
        }
        let chat = validate_lower_hex("chat", &wire.chat, None)?;
        let sealed = BASE64_STANDARD
            .decode(wire.sealed.as_bytes())
            .map_err(|e| format!("invalid base64 in kind 473 sealed: {e}"))?;
        if sealed.is_empty() {
            return Err("kind 473 sealed payload must be non-empty".to_string());
        }
        let payload = match (wire.bundle, wire.blossom) {
            (Some(b64), None) => {
                let ct = BASE64_STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|e| format!("invalid base64 in kind 473 bundle: {e}"))?;
                if ct.is_empty() {
                    return Err("kind 473 inline bundle must be non-empty".to_string());
                }
                HistoryDeliveryPayload::Inline(ct)
            }
            (None, Some(servers)) => {
                let valid = validate_history_blossom_servers(&servers)?;
                HistoryDeliveryPayload::Blossom(valid)
            }
            (Some(_), Some(_)) => {
                return Err(
                    "kind 473 delivery must carry either bundle or blossom, not both".to_string(),
                );
            }
            (None, None) => {
                return Err("kind 473 delivery missing both bundle and blossom".to_string());
            }
        };
        Ok(Self {
            v: wire.v,
            from,
            to,
            chat,
            sealed,
            payload,
        })
    }
}

/// Output of [`partition_history_bundles`]: either `1..=8` inline bundles fitting
/// the ciphersuite ceiling, or `1..=16` Blossom overflow chunks (`<= 8 MiB` each).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryPartitionPlan {
    Inline(Vec<HistoryBundle>),
    Blossom(Vec<HistoryBundle>),
}

fn bundle_bounds(events: &[BundledEvent], fallback: &ChatPosition) -> (ChatPosition, ChatPosition) {
    let mut from: Option<ChatPosition> = None;
    let mut to: Option<ChatPosition> = None;
    for ev in events {
        if let Some(pos) = ChatPosition::from_bundled_event(ev) {
            if from.as_ref().is_none_or(|f| pos < *f) {
                from = Some(pos.clone());
            }
            if to.as_ref().is_none_or(|t| pos > *t) {
                to = Some(pos);
            }
        }
    }
    (
        from.unwrap_or_else(|| fallback.clone()),
        to.unwrap_or_else(|| fallback.clone()),
    )
}

fn chunk_events_into_bundles(
    v: u64,
    chat: &str,
    fallback_pos: &ChatPosition,
    lineage: &[ReInitLink],
    events: &[BundledEvent],
    max_plaintext: usize,
    max_bundles: usize,
) -> Option<Vec<HistoryBundle>> {
    let lineage_opt = (!lineage.is_empty()).then(|| lineage.to_vec());
    if events.is_empty() {
        let single = HistoryBundle {
            v,
            chat: chat.to_string(),
            from: fallback_pos.clone(),
            to: fallback_pos.clone(),
            events: Vec::new(),
            lineage: lineage_opt,
        };
        let len = serde_json::to_vec(&single).ok()?.len();
        return (len <= max_plaintext).then(|| vec![single]);
    }
    let mut bundles: Vec<HistoryBundle> = Vec::new();
    let mut current: Vec<BundledEvent> = Vec::new();

    for ev in events {
        current.push(ev.clone());
        let (from, to) = bundle_bounds(&current, fallback_pos);
        let candidate = HistoryBundle {
            v,
            chat: chat.to_string(),
            from,
            to,
            events: current.clone(),
            lineage: lineage_opt.clone(),
        };
        let serialized_len = serde_json::to_vec(&candidate).ok()?.len();
        if serialized_len <= max_plaintext {
            continue;
        }
        // Current event pushed this chunk over the ceiling.
        let popped = current.pop()?;
        if current.is_empty() {
            // Even a single event exceeds `max_plaintext`.
            return None;
        }
        let (chunk_from, chunk_to) = bundle_bounds(&current, fallback_pos);
        bundles.push(HistoryBundle {
            v,
            chat: chat.to_string(),
            from: chunk_from,
            to: chunk_to,
            events: std::mem::take(&mut current),
            lineage: lineage_opt.clone(),
        });
        if bundles.len() >= max_bundles {
            return None;
        }
        current.push(popped);
        let (s_from, s_to) = bundle_bounds(&current, fallback_pos);
        let single_check = HistoryBundle {
            v,
            chat: chat.to_string(),
            from: s_from,
            to: s_to,
            events: current.clone(),
            lineage: lineage_opt.clone(),
        };
        if serde_json::to_vec(&single_check).ok()?.len() > max_plaintext {
            return None;
        }
    }
    if !current.is_empty() {
        if bundles.len() >= max_bundles {
            return None;
        }
        let (chunk_from, chunk_to) = bundle_bounds(&current, fallback_pos);
        bundles.push(HistoryBundle {
            v,
            chat: chat.to_string(),
            from: chunk_from,
            to: chunk_to,
            events: current,
            lineage: lineage_opt,
        });
    }
    Some(bundles)
}

/// Partition `events` into canonical inline `kind 473` bundles (`<= 8` × `23,552 B`
/// classical / `22,528 B` PQ) or overflow Blossom chunks (`<= 16` × `8 MiB`).
pub fn partition_history_bundles(
    chat: &str,
    fallback_pos: ChatPosition,
    lineage: Vec<ReInitLink>,
    events: Vec<BundledEvent>,
    ciphersuite_id: u16,
) -> Result<HistoryPartitionPlan, String> {
    if lineage.len() > MAX_REINIT_LINKS {
        return Err(format!(
            "history bundle lineage exceeds maximum of {MAX_REINIT_LINKS} hops"
        ));
    }
    let v = if lineage.is_empty() { 1u64 } else { 2u64 };
    let inline_cap = inline_bundle_max_plaintext(ciphersuite_id);
    if let Some(inline) = chunk_events_into_bundles(
        v,
        chat,
        &fallback_pos,
        &lineage,
        &events,
        inline_cap,
        MAX_INLINE_BUNDLES,
    ) {
        for b in &inline {
            b.validate()?;
        }
        return Ok(HistoryPartitionPlan::Inline(inline));
    }
    let blossom = chunk_events_into_bundles(
        v,
        chat,
        &fallback_pos,
        &lineage,
        &events,
        HISTORY_BUNDLE_MAX_PLAINTEXT,
        MAX_BLOSSOM_BUNDLES,
    )
    .ok_or_else(|| {
        format!(
            "history transfer exceeds maximum Blossom budget ({MAX_BLOSSOM_BUNDLES} × 8 MiB)"
        )
    })?;
    for b in &blossom {
        b.validate()?;
    }
    Ok(HistoryPartitionPlan::Blossom(blossom))
}

/// Internal request serialized into `EncryptGroupAppEvent { inner_kind: 473 }`
/// with `INTERNAL_HISTORY_SEAL_BLOSSOM_TAG` so the engine/worker seals a
/// Blossom-overflow `HistoryBundle` (`<= 8 MiB`) and returns the ciphertext +
/// one-use key + SHA-256 for upload.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SealBlossomHistorySpec {
    pub bundle: HistoryBundle,
}

/// Internal request serialized into `EncryptGroupAppEvent { inner_kind: 473 }`
/// when `marmot_store` asks the engine/worker to seal & emit a `kind 473` delivery.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryDeliveryBuildSpec {
    pub to_slot_hex: String,
    #[serde(default)]
    pub bundle: Option<HistoryBundle>,
    #[serde(default)]
    pub blossom_chat_hex: Option<String>,
    #[serde(default)]
    pub blossom_key_hex: Option<String>,
    #[serde(default)]
    pub blossom_ciphertext_sha256_hex: Option<String>,
    #[serde(default)]
    pub blossom_servers: Vec<String>,
}

/// Internal opened Blossom overflow descriptor surfaced in `MarmotDrainedEffects.messages`
/// (`kind = 473`) when a receiving device opens a `blossom`-variant `kind 473` delivery.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenedBlossomHistoryDescriptor {
    pub chat_hex: String,
    pub from_slot_hex: String,
    pub key_b64: String,
    pub ciphertext_sha256_hex: String,
    pub blossom_servers: Vec<String>,
}

/// Internal request serialized into `EncryptGroupAppEvent { inner_kind: 473 }`
/// with `INTERNAL_HISTORY_OPEN_BLOSSOM_TAG` so the worker decrypts a downloaded
/// Blossom history bundle and returns its imported messages.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenBlossomHistorySpec {
    pub chat_hex: String,
    pub key_b64: String,
    pub ciphertext_sha256_hex: String,
    pub ciphertext_b64: String,
}

pub(super) fn bundled_event_to_decrypted_message(
    chat_gid_hex: &str,
    nostr_group_id_hex: &str,
    fallback_sender_hex: &str,
    bundled: &BundledEvent,
) -> Option<DecryptedMarmotMessage> {
    let obj = bundled.event.as_object()?;
    let event_id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let sender_pubkey_hex = obj
        .get("pubkey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_sender_hex)
        .to_ascii_lowercase();
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_u64())
        .and_then(|k| u16::try_from(k).ok())
        .unwrap_or(9);
    let created_at = obj
        .get("created_at")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let content = obj
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut tags: Vec<Vec<String>> = obj
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.as_array().map(|vals| {
                        vals.iter()
                            .filter_map(|s| s.as_str().map(str::to_string))
                            .collect::<Vec<String>>()
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    // Preserve per-file decryption keys on imported attachments WITHOUT ever
    // populating raw epoch `media_secret_hex`.
    if let Some(ref keys) = bundled.keys {
        for fk in keys {
            tags.push(vec![
                "marmot_file_key".to_string(),
                fk.ciphertext_sha256.clone(),
                fk.key.clone(),
            ]);
        }
    }

    let retention_seconds = bundled.retention.unwrap_or(0);
    let expires_at = (retention_seconds > 0 && created_at > 0)
        .then(|| created_at.saturating_add(retention_seconds));

    Some(DecryptedMarmotMessage {
        event_id,
        outer_event_id: String::new(),
        mls_group_id_hex: chat_gid_hex.to_ascii_lowercase(),
        nostr_group_id_hex: nostr_group_id_hex.to_string(),
        sender_pubkey_hex,
        kind,
        tags,
        content,
        created_at,
        epoch: bundled.epoch,
        expires_at,
        retention_seconds,
        moderation_grant: bundled.grant,
        invalidated: false,
        origin_commit_id: None,
        // NEVER import raw epoch media exporter secrets via history delivery.
        media_secret_hex: None,
    })
}

/// Resolve the target conversation group ID for a validated `HistoryBundle`
/// delivered for `delivery_chat_hex`:
/// - `v == 1`: `bundle.chat` MUST equal `delivery_chat_hex`.
/// - `v == 2`: `bundle.lineage` MUST lead from `bundle.chat` to `delivery_chat_hex`,
///   routing pre-`ReInit` messages directly into the active successor conversation.
fn bundle_matches_delivery_chat(bundle: &HistoryBundle, delivery_chat_hex: &str) -> bool {
    let delivery_lower = delivery_chat_hex.trim().to_ascii_lowercase();
    match bundle.v {
        1 => bundle.chat.eq_ignore_ascii_case(&delivery_lower) && bundle.lineage.is_none(),
        2 => bundle
            .lineage
            .as_deref()
            .is_some_and(|links| links_lead(&bundle.chat, links, &delivery_lower)),
        _ => false,
    }
}

impl MdkAccountSession {
    /// Build, seal, and encrypt a canonical inner `kind 473` `HistoryDelivery`
    /// inside the trusted `0x800e` device group (`device_group_id_hex`).
    pub fn build_encrypted_history_delivery(
        &mut self,
        device_group_id_hex: &str,
        spec: HistoryDeliveryBuildSpec,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        let now = self.refresh_now(now_secs);
        let dg_gid = parse_group_id(device_group_id_hex)?;
        let to_slot: DeviceSlotId = parse_hex_32("to_slot_hex", &spec.to_slot_hex)?;
        if to_slot == self.primary_kp_slot {
            return Err("cannot deliver chat history to this device's own slot".to_string());
        }

        let (roster, dg_suite) = {
            let engine = self.engine()?;
            let bytes = engine
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|e| format!("failed reading device roster: {e}"))?
                .ok_or_else(|| "device group is missing 0x800e DeviceRoster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)
                .map_err(|e| format!("failed decoding device roster: {e}"))?;
            let suite = engine
                .group_ciphersuite(&dg_gid)
                .map_err(|e| format!("failed reading device group ciphersuite: {e}"))?;
            (roster, suite)
        };

        let target_entry = roster
            .devices
            .get(&to_slot)
            .ok_or_else(|| "target device slot not found in 0x800e DeviceRoster".to_string())?;
        let recipient_history_key = target_entry
            .history_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                "target device has not published a history_key in 0x800e DeviceRoster".to_string()
            })?;

        let (chat_bytes, bundle_key, ciphertext_sha256, payload) = if let Some(bundle) = spec.bundle {
            let max_inline = inline_bundle_max_plaintext(u16::from(dg_suite));
            let sealed_bundle = seal_history_bundle(&bundle, max_inline)?;
            // For `v: 2` ReInit-lineage bundles, `delivery.chat` names the active
            // successor group at the end of `lineage` so the newly linked device
            // matches it to the chat it joined.
            let delivery_chat_hex = bundle
                .lineage
                .as_ref()
                .and_then(|links| links.last().map(|l| l.successor.as_str()))
                .unwrap_or(bundle.chat.as_str());
            let chat = validate_lower_hex("bundle.chat", delivery_chat_hex, None)?;
            (
                chat,
                sealed_bundle.key,
                sealed_bundle.ciphertext_sha256,
                HistoryDeliveryPayload::Inline(sealed_bundle.ciphertext),
            )
        } else {
            let chat_hex = spec
                .blossom_chat_hex
                .as_deref()
                .ok_or_else(|| "missing bundle or blossom_chat_hex in history spec".to_string())?;
            let key_hex = spec
                .blossom_key_hex
                .as_deref()
                .ok_or_else(|| "missing blossom_key_hex in history spec".to_string())?;
            let sha_hex = spec
                .blossom_ciphertext_sha256_hex
                .as_deref()
                .ok_or_else(|| "missing blossom_ciphertext_sha256_hex in history spec".to_string())?;
            let chat = validate_lower_hex("blossom_chat_hex", chat_hex, None)?;
            let key_vec = validate_lower_hex("blossom_key_hex", key_hex, Some(32))?;
            let sha_vec = validate_lower_hex("blossom_ciphertext_sha256_hex", sha_hex, Some(32))?;
            let mut key = Zeroizing::new([0u8; 32]);
            let mut sha = [0u8; 32];
            key.copy_from_slice(&key_vec);
            sha.copy_from_slice(&sha_vec);
            let valid_servers = validate_history_blossom_servers(&spec.blossom_servers)?;
            (
                chat,
                key,
                sha,
                HistoryDeliveryPayload::Blossom(valid_servers),
            )
        };

        let ctx = delivery_context(&self.primary_kp_slot, &to_slot, &chat_bytes);
        let sealed_plain = pack_sealed_key_and_hash(&bundle_key, &ciphertext_sha256);
        let sealed = self
            .engine()?
            .seal_history_for_ciphersuite(recipient_history_key, &ctx, sealed_plain.as_slice(), dg_suite)
            .map_err(|e| format!("failed sealing history key: {e}"))?
            .ok_or_else(|| "recipient history_key incompatible with device group ciphersuite".to_string())?;

        let delivery = HistoryDelivery {
            v: 1,
            from: self.primary_kp_slot,
            to: to_slot,
            chat: chat_bytes,
            sealed,
            payload,
        };
        let canonical_json = delivery.encode_canonical()?;
        self.encrypt_group_app_event(
            device_group_id_hex,
            KIND_HISTORY_DELIVERY,
            canonical_json,
            Vec::new(),
            now,
            None,
            None,
            None,
        )
    }

    /// Seal a Blossom overflow `HistoryBundle` (`<= 8 MiB`) inside the engine/worker
    /// and return `{"key_hex","ciphertext_sha256_hex","ciphertext_b64"}` in
    /// `local_msg.content` so the caller can upload the ciphertext to Blossom and
    /// then emit a `blossom`-variant `kind 473` delivery.
    pub fn seal_blossom_history_bundle_for_upload(
        &mut self,
        spec: SealBlossomHistorySpec,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        let now = self.refresh_now(now_secs);
        let sealed = seal_history_bundle(&spec.bundle, HISTORY_BUNDLE_MAX_PLAINTEXT)?;
        let content = serde_json::to_string(&serde_json::json!({
            "key_hex": hex::encode(sealed.key.as_slice()),
            "ciphertext_sha256_hex": hex::encode(sealed.ciphertext_sha256),
            "ciphertext_b64": BASE64_STANDARD.encode(&sealed.ciphertext),
        }))
        .map_err(|e| format!("failed serializing sealed Blossom history bundle: {e}"))?;
        let delivery_chat_hex = spec
            .bundle
            .lineage
            .as_ref()
            .and_then(|links| links.last().map(|l| l.successor.as_str()))
            .unwrap_or(spec.bundle.chat.as_str())
            .to_ascii_lowercase();
        Ok(MarmotEncryptedAppResult {
            outer_event: None,
            local_msg: Some(DecryptedMarmotMessage {
                event_id: hex::encode(sealed.ciphertext_sha256),
                outer_event_id: String::new(),
                mls_group_id_hex: delivery_chat_hex,
                nostr_group_id_hex: String::new(),
                sender_pubkey_hex: self.pubkey_hex.clone(),
                kind: KIND_HISTORY_DELIVERY,
                tags: Vec::new(),
                content,
                created_at: now,
                epoch: 0,
                expires_at: None,
                retention_seconds: 0,
                moderation_grant: None,
                invalidated: false,
                origin_commit_id: None,
                media_secret_hex: None,
            }),
            queued_intent_id_hex: None,
            group_relays: Vec::new(),
            identity_pubkey_hex: self.pubkey_hex.clone(),
            partition_ops: Vec::new(),
            effects: MarmotDrainedEffects::default(),
        })
    }

    /// Decrypt a Blossom-downloaded overflow history bundle inside the engine/worker
    /// and return its imported [`DecryptedMarmotMessage`] items via `effects.messages`.
    pub fn open_downloaded_blossom_history(
        &mut self,
        _device_group_id_hex: &str,
        spec: OpenBlossomHistorySpec,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        let now = self.refresh_now(now_secs);
        let key_bytes = BASE64_STANDARD
            .decode(spec.key_b64.as_bytes())
            .map_err(|e| format!("invalid Blossom history key_b64: {e}"))?;
        if key_bytes.len() != HISTORY_BUNDLE_KEY_LEN {
            return Err("invalid Blossom history key length".to_string());
        }
        let mut key = Zeroizing::new([0u8; HISTORY_BUNDLE_KEY_LEN]);
        key.copy_from_slice(&key_bytes);

        let sha_vec = validate_lower_hex(
            "ciphertext_sha256_hex",
            &spec.ciphertext_sha256_hex,
            Some(HISTORY_BUNDLE_HASH_LEN),
        )?;
        let mut expected_sha = [0u8; HISTORY_BUNDLE_HASH_LEN];
        expected_sha.copy_from_slice(&sha_vec);

        let ciphertext = BASE64_STANDARD
            .decode(spec.ciphertext_b64.as_bytes())
            .map_err(|e| format!("invalid Blossom history ciphertext_b64: {e}"))?;
        let bundle = open_history_bundle(
            &key,
            &expected_sha,
            &ciphertext,
            HISTORY_BUNDLE_MAX_PLAINTEXT,
        )?;
        if !bundle_matches_delivery_chat(&bundle, &spec.chat_hex) {
            return Err("Blossom history bundle chat ID / lineage mismatch".to_string());
        }
        let target_chat_hex = spec.chat_hex.trim().to_ascii_lowercase();
        let nostr_gid = parse_group_id(&target_chat_hex)
            .ok()
            .and_then(|gid| self.extract_group_summary(&gid).ok())
            .map(|s| s.nostr_group_id_hex)
            .unwrap_or_default();
        let mut effects = self.drain_effects(now)?;
        for ev in &bundle.events {
            if let Some(msg) = bundled_event_to_decrypted_message(
                &target_chat_hex,
                &nostr_gid,
                &self.pubkey_hex,
                ev,
            ) {
                effects.messages.push(msg);
            }
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotEncryptedAppResult {
            outer_event: None,
            local_msg: None,
            queued_intent_id_hex: None,
            group_relays: Vec::new(),
            identity_pubkey_hex: self.pubkey_hex.clone(),
            partition_ops,
            effects,
        })
    }

    /// Handle an authenticated inbound inner `kind 473` history delivery received
    /// inside the trusted `0x800e` device group.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_incoming_history_delivery(
        &mut self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        dg_suite: Ciphersuite,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        app_ev: &MarmotAppEvent,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        let Ok(delivery) = HistoryDelivery::decode_canonical(&app_ev.content) else {
            return true;
        };
        if delivery.to != self.primary_kp_slot
            || !self.verify_device_group_sender(
                device_group_id,
                roster,
                epoch,
                sender_leaf_index,
                &delivery.from,
            )
        {
            return true;
        }
        let ctx = delivery_context(&delivery.from, &delivery.to, &delivery.chat);
        let opened = match self.engine().and_then(|e| {
            e.open_history_for_ciphersuite(&ctx, &delivery.sealed, dg_suite)
                .map_err(|err| err.to_string())
        }) {
            Ok(Some(secret)) => secret,
            _ => return true,
        };
        let Ok((bundle_key, expected_sha)) = unpack_sealed_key_and_hash(opened.as_slice()) else {
            return true;
        };
        let chat_hex = hex::encode(&delivery.chat);
        let nostr_gid = parse_group_id(&chat_hex)
            .ok()
            .and_then(|gid| self.extract_group_summary(&gid).ok())
            .map(|s| s.nostr_group_id_hex)
            .unwrap_or_default();

        match delivery.payload {
            HistoryDeliveryPayload::Inline(ct) => {
                let max_inline = inline_bundle_max_plaintext(u16::from(dg_suite));
                let Ok(bundle) = open_history_bundle(&bundle_key, &expected_sha, &ct, max_inline)
                else {
                    return true;
                };
                if !bundle_matches_delivery_chat(&bundle, &chat_hex) {
                    return true;
                }
                let mut imported_ids = Vec::new();
                for ev in &bundle.events {
                    if let Some(msg) = bundled_event_to_decrypted_message(
                        &chat_hex,
                        &nostr_gid,
                        &self.pubkey_hex,
                        ev,
                    ) {
                        imported_ids.push(msg.event_id.clone());
                        effects.messages.push(msg);
                    }
                }
                if !imported_ids.is_empty() {
                    let from_slot_hex = hex::encode(delivery.from);
                    let label = roster
                        .devices
                        .get(&delivery.from)
                        .map(|d| d.label.clone())
                        .filter(|l| !l.trim().is_empty());
                    effects.imported_history_batches.push(MarmotHistoryImportBatch {
                        mls_group_id_hex: chat_hex,
                        provenance: MarmotHistoryImportProvenance::Device {
                            slot_id_hex: from_slot_hex,
                            label,
                        },
                        message_ids: imported_ids,
                        imported_at: now_secs,
                        in_progress: false,
                    });
                }
                true
            }
            HistoryDeliveryPayload::Blossom(servers) => {
                let from_slot_hex = hex::encode(delivery.from);
                let label = roster
                    .devices
                    .get(&delivery.from)
                    .map(|d| d.label.clone())
                    .filter(|l| !l.trim().is_empty());
                let desc = OpenedBlossomHistoryDescriptor {
                    chat_hex: chat_hex.clone(),
                    from_slot_hex: from_slot_hex.clone(),
                    key_b64: BASE64_STANDARD.encode(bundle_key.as_slice()),
                    ciphertext_sha256_hex: hex::encode(expected_sha),
                    blossom_servers: servers,
                };
                if let Ok(content) = serde_json::to_string(&desc) {
                    let dg_hex = hex::encode(device_group_id.as_slice());
                    effects.imported_history_batches.push(MarmotHistoryImportBatch {
                        mls_group_id_hex: chat_hex.clone(),
                        provenance: MarmotHistoryImportProvenance::Device {
                            slot_id_hex: from_slot_hex,
                            label,
                        },
                        message_ids: Vec::new(),
                        imported_at: now_secs,
                        in_progress: true,
                    });
                    effects.messages.push(DecryptedMarmotMessage {
                        event_id: app_ev.id.clone(),
                        outer_event_id: String::new(),
                        mls_group_id_hex: dg_hex,
                        nostr_group_id_hex: String::new(),
                        sender_pubkey_hex: self.pubkey_hex.clone(),
                        kind: KIND_HISTORY_DELIVERY,
                        tags: vec![vec!["nb_blossom_history".to_string(), chat_hex]],
                        content,
                        created_at: now_secs,
                        epoch: epoch.0,
                        expires_at: None,
                        retention_seconds: 0,
                        moderation_grant: None,
                        invalidated: false,
                        origin_commit_id: None,
                        media_secret_hex: None,
                    });
                }
                true
            }
        }
    }
}

/// JSON-friendly wrapper for WASM sidecar exports: seal a `HistoryBundle` JSON
/// string and return `{"key_hex","ciphertext_sha256_hex","ciphertext_b64"}`.
pub fn seal_history_bundle_json(
    bundle_json: &str,
    max_plaintext_bytes: usize,
) -> Result<String, String> {
    let bundle: HistoryBundle = serde_json::from_str(bundle_json)
        .map_err(|e| format!("invalid HistoryBundle JSON: {e}"))?;
    let sealed = seal_history_bundle(&bundle, max_plaintext_bytes)?;
    serde_json::to_string(&serde_json::json!({
        "key_hex": hex::encode(sealed.key.as_slice()),
        "ciphertext_sha256_hex": hex::encode(sealed.ciphertext_sha256),
        "ciphertext_b64": BASE64_STANDARD.encode(&sealed.ciphertext),
    }))
    .map_err(|e| format!("failed serializing sealed bundle JSON: {e}"))
}

/// JSON-friendly wrapper for WASM sidecar exports: verify SHA-256 and open a
/// base64-encoded ChaCha20-Poly1305 history bundle, returning validated JSON.
pub fn open_history_bundle_json(
    key_hex: &str,
    expected_sha256_hex: &str,
    ciphertext_b64: &str,
    max_plaintext_bytes: usize,
) -> Result<String, String> {
    let key_vec = validate_lower_hex("key_hex", key_hex, Some(HISTORY_BUNDLE_KEY_LEN))?;
    let sha_vec = validate_lower_hex(
        "expected_sha256_hex",
        expected_sha256_hex,
        Some(HISTORY_BUNDLE_HASH_LEN),
    )?;
    let mut key = Zeroizing::new([0u8; HISTORY_BUNDLE_KEY_LEN]);
    let mut sha = [0u8; HISTORY_BUNDLE_HASH_LEN];
    key.copy_from_slice(&key_vec);
    sha.copy_from_slice(&sha_vec);
    let ct = BASE64_STANDARD
        .decode(ciphertext_b64.as_bytes())
        .map_err(|e| format!("invalid ciphertext_b64: {e}"))?;
    let bundle = open_history_bundle(&key, &sha, &ct, max_plaintext_bytes)?;
    serde_json::to_string(&bundle).map_err(|e| format!("failed serializing opened bundle: {e}"))
}

/// Validate a canonical `kind 473` delivery JSON string and return normalized
/// metadata (`v`, `from`, `to`, `chat`, `mode`) as JSON.
pub fn validate_history_delivery_json(delivery_json: &str) -> Result<String, String> {
    let delivery = HistoryDelivery::decode_canonical(delivery_json)?;
    let mode = match &delivery.payload {
        HistoryDeliveryPayload::Inline(_) => "inline",
        HistoryDeliveryPayload::Blossom(_) => "blossom",
    };
    serde_json::to_string(&serde_json::json!({
        "v": delivery.v,
        "from": hex::encode(delivery.from),
        "to": hex::encode(delivery.to),
        "chat": hex::encode(&delivery.chat),
        "mode": mode,
    }))
    .map_err(|e| format!("failed serializing delivery summary: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event(id_byte: u8, body: &str, with_file_key: bool) -> BundledEvent {
        let keys = with_file_key.then(|| {
            vec![FileKey {
                ciphertext_sha256: hex::encode([id_byte; 32]),
                key: hex::encode([id_byte.wrapping_add(1); 32]),
            }]
        });
        BundledEvent {
            event: serde_json::json!({
                "id": hex::encode([id_byte; 32]),
                "pubkey": hex::encode([0x11u8; 32]),
                "created_at": 1_750_000_000u64 + u64::from(id_byte),
                "kind": 9u16,
                "tags": [],
                "content": body,
            }),
            epoch: 4,
            retention: Some(86_400),
            grant: Some(true),
            keys,
        }
    }

    #[test]
    fn v1_bundle_seal_open_round_trip_and_tamper_rejection() {
        let chat = hex::encode([0xaa; 32]);
        let ev = sample_event(1, "hello from history", true);
        let pos = ChatPosition::from_bundled_event(&ev).expect("pos");
        let bundle = HistoryBundle {
            v: 1,
            chat: chat.clone(),
            from: pos.clone(),
            to: pos,
            events: vec![ev],
            lineage: None,
        };

        let sealed = seal_history_bundle(&bundle, INLINE_BUNDLE_MAX_PLAINTEXT).expect("seal v1");
        let opened = open_history_bundle(
            &sealed.key,
            &sealed.ciphertext_sha256,
            &sealed.ciphertext,
            INLINE_BUNDLE_MAX_PLAINTEXT,
        )
        .expect("open v1");
        assert_eq!(opened, bundle);

        // Tampering ciphertext fails SHA-256 verification before AEAD open.
        let mut tampered = sealed.ciphertext.clone();
        tampered[0] ^= 0x01;
        assert!(
            open_history_bundle(
                &sealed.key,
                &sealed.ciphertext_sha256,
                &tampered,
                INLINE_BUNDLE_MAX_PLAINTEXT,
            )
            .is_err()
        );

        // Wrong key fails AEAD authentication even with matching SHA-256.
        let mut wrong_key = *sealed.key;
        wrong_key[0] ^= 0xff;
        assert!(
            open_history_bundle(
                &wrong_key,
                &sealed.ciphertext_sha256,
                &sealed.ciphertext,
                INLINE_BUNDLE_MAX_PLAINTEXT,
            )
            .is_err()
        );

        // Converted message never carries a raw epoch media_secret_hex.
        let converted = bundled_event_to_decrypted_message(
            &chat,
            &hex::encode([0xbb; 32]),
            &hex::encode([0x11; 32]),
            &opened.events[0],
        )
        .expect("converted message");
        assert!(converted.media_secret_hex.is_none());
        assert_eq!(converted.moderation_grant, Some(true));
        assert_eq!(converted.retention_seconds, 86_400);
        assert_eq!(converted.expires_at, Some(1_750_000_001 + 86_400));
        assert!(converted.tags.iter().any(|t| t[0] == "marmot_file_key"));
    }

    #[test]
    fn v2_bundle_lineage_cap_64_and_chain_routing_enforced() {
        let make_links = |count: usize| -> Vec<ReInitLink> {
            (0..count)
                .map(|i| {
                    let mut p = [0u8; 32];
                    let mut s = [0u8; 32];
                    p[0] = i as u8;
                    s[0] = (i + 1) as u8;
                    ReInitLink {
                        predecessor: hex::encode(p),
                        successor: hex::encode(s),
                        old_epoch: i as u64 + 1,
                        ciphersuite: CIPHERSUITE_PQ_0X0020,
                    }
                })
                .collect()
        };

        let links_64 = make_links(MAX_REINIT_LINKS);
        let chat_start = links_64.first().unwrap().predecessor.clone();
        let chat_end = links_64.last().unwrap().successor.clone();
        let ev = sample_event(2, "post-reinit", false);
        let pos = ChatPosition::from_bundled_event(&ev).expect("pos");

        let ok_v2 = HistoryBundle {
            v: 2,
            chat: chat_start.clone(),
            from: pos.clone(),
            to: pos.clone(),
            events: vec![ev],
            lineage: Some(links_64),
        };
        assert!(bundle_matches_delivery_chat(&ok_v2, &chat_end));
        assert!(!bundle_matches_delivery_chat(&ok_v2, &chat_start));
        let sealed = seal_history_bundle(&ok_v2, INLINE_BUNDLE_MAX_PLAINTEXT).expect("64 hops ok");
        let opened = open_history_bundle(
            &sealed.key,
            &sealed.ciphertext_sha256,
            &sealed.ciphertext,
            INLINE_BUNDLE_MAX_PLAINTEXT,
        )
        .expect("open 64-hop v2");
        assert_eq!(opened.lineage.as_ref().map(Vec::len), Some(MAX_REINIT_LINKS));

        let too_many = HistoryBundle {
            v: 2,
            chat: chat_start,
            from: pos.clone(),
            to: pos,
            events: Vec::new(),
            lineage: Some(make_links(MAX_REINIT_LINKS + 1)),
        };
        assert!(seal_history_bundle(&too_many, HISTORY_BUNDLE_MAX_PLAINTEXT).is_err());
    }

    #[test]
    fn per_file_key_isolation_rejects_raw_epoch_media_exporter_fields() {
        let forbidden_json = r#"{
            "v": 1,
            "chat": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "from": {"epoch": 1, "at": 1750000000, "id": "1111111111111111111111111111111111111111111111111111111111111111"},
            "to": {"epoch": 1, "at": 1750000000, "id": "1111111111111111111111111111111111111111111111111111111111111111"},
            "events": [{
                "event": {"id": "1111111111111111111111111111111111111111111111111111111111111111", "kind": 9, "content": "hi", "tags": []},
                "epoch": 1,
                "media_exporter_secret": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }]
        }"#;
        assert!(serde_json::from_str::<HistoryBundle>(forbidden_json).is_err());

        // Short / invalid per-file key is also rejected.
        let pos = ChatPosition {
            epoch: 1,
            at: 1_750_000_000,
            id: hex::encode([1u8; 32]),
        };
        let bad_fk = HistoryBundle {
            v: 1,
            chat: hex::encode([0xaa; 32]),
            from: pos.clone(),
            to: pos,
            events: vec![BundledEvent {
                event: serde_json::json!({"id": hex::encode([1u8; 32]), "kind": 9, "content": "x", "tags": []}),
                epoch: 1,
                retention: None,
                grant: None,
                keys: Some(vec![FileKey {
                    ciphertext_sha256: hex::encode([2u8; 32]),
                    key: BASE64_STANDARD.encode([0u8; 16]),
                }]),
            }],
            lineage: None,
        };
        assert!(bad_fk.validate().is_err());
    }

    #[test]
    fn inline_ceilings_and_blossom_overflow_partitioning() {
        assert_eq!(
            inline_bundle_max_plaintext(CIPHERSUITE_CLASSICAL_0X0001),
            INLINE_BUNDLE_MAX_PLAINTEXT
        );
        assert_eq!(
            inline_bundle_max_plaintext(CIPHERSUITE_PQ_0X0020),
            INLINE_BUNDLE_MAX_PLAINTEXT_PQ
        );
        assert_eq!(INLINE_BUNDLE_MAX_PLAINTEXT, 23_552);
        assert_eq!(INLINE_BUNDLE_MAX_PLAINTEXT_PQ, 22_528);

        let chat = hex::encode([0xdd; 32]);
        let pos = ChatPosition {
            epoch: 3,
            at: 1_750_000_000,
            id: hex::encode([1u8; 32]),
        };
        // Small set fits inline.
        let small = vec![sample_event(1, "small msg", false)];
        let plan = partition_history_bundles(
            &chat,
            pos.clone(),
            Vec::new(),
            small,
            CIPHERSUITE_PQ_0X0020,
        )
        .expect("inline plan");
        assert!(matches!(plan, HistoryPartitionPlan::Inline(ref b) if b.len() == 1));

        // Payload exceeding 8 × 22,528 B spills cleanly into Blossom overflow.
        let large_body = "x".repeat(20_000);
        let many: Vec<BundledEvent> = (0..10u8)
            .map(|i| sample_event(i + 1, &large_body, false))
            .collect();
        let overflow = partition_history_bundles(
            &chat,
            pos,
            Vec::new(),
            many,
            CIPHERSUITE_PQ_0X0020,
        )
        .expect("blossom overflow plan");
        assert!(matches!(overflow, HistoryPartitionPlan::Blossom(ref b) if !b.is_empty() && b.len() <= MAX_BLOSSOM_BUNDLES));
    }

    #[test]
    fn canonical_kind_473_delivery_validation_and_size_bounds() {
        let from = [0x11u8; 32];
        let to = [0x22u8; 32];
        let chat = vec![0x33u8; 32];

        // Context binds domain purpose, from, to, and chat distinctly.
        let ctx_a = delivery_context(&from, &to, &chat);
        let ctx_b = delivery_context(&to, &from, &chat);
        assert_ne!(ctx_a, ctx_b);

        // Inline canonical round-trip.
        let inline = HistoryDelivery {
            v: 1,
            from,
            to,
            chat: chat.clone(),
            sealed: vec![0x44u8; 96],
            payload: HistoryDeliveryPayload::Inline(vec![0x55u8; 128]),
        };
        let encoded = inline.encode_canonical().expect("encode inline");
        assert!(encoded.len() <= MAX_HISTORY_DELIVERY_CONTENT_BYTES);
        assert_eq!(HistoryDelivery::decode_canonical(&encoded).unwrap(), inline);

        // Blossom overflow round-trip.
        let blossom = HistoryDelivery {
            v: 1,
            from,
            to,
            chat: chat.clone(),
            sealed: vec![0x44u8; 96],
            payload: HistoryDeliveryPayload::Blossom(vec![
                "https://blossom.example.com".to_string(),
            ]),
        };
        let b_json = blossom.encode_canonical().expect("encode blossom");
        assert_eq!(HistoryDelivery::decode_canonical(&b_json).unwrap(), blossom);

        // Reject > 4 Blossom servers.
        let too_many_servers = HistoryDelivery {
            v: 1,
            from,
            to,
            chat: chat.clone(),
            sealed: vec![0x44u8; 96],
            payload: HistoryDeliveryPayload::Blossom(vec![
                "https://b1.example.com".to_string(),
                "https://b2.example.com".to_string(),
                "https://b3.example.com".to_string(),
                "https://b4.example.com".to_string(),
                "https://b5.example.com".to_string(),
            ]),
        };
        assert!(too_many_servers.encode_canonical().is_err());

        // Reject payloads exceeding 32,768 B.
        let oversized = HistoryDelivery {
            v: 1,
            from,
            to,
            chat,
            sealed: vec![0x44u8; 96],
            payload: HistoryDeliveryPayload::Inline(vec![0x55u8; 25_000]),
        };
        assert!(oversized.encode_canonical().is_err());

        // Reject having both `bundle` and `blossom`.
        let both_json = format!(
            r#"{{"v":1,"from":"{}","to":"{}","chat":"{}","sealed":"AA==","bundle":"AA==","blossom":["https://blossom.example.com"]}}"#,
            hex::encode(from),
            hex::encode(to),
            hex::encode([0x33u8; 32]),
        );
        assert!(HistoryDelivery::decode_canonical(&both_json).is_err());
    }
}
