//! Pure-Rust Scruple `xslms1:` / `xslms1:c:` Multisig QR framing, Proof-of-Possession
//! digest builders, vault security code, and chunked animated QR reassembler.
//!
//! Zero post-quantum cryptography dependencies live here so `nostrblue-shared-ui`, Web
//! WASM main bundles, and Play Store builds can classify and reassemble `xslms1:` QR
//! streams without bundling SQIsign or STARK crates. SQIsign curve validation and PoP
//! signing/verification live in `nostrblue-scruple::onchain::multisig_qr`.
//!
//! Wire format: `xslms1:<type>:<base64url>`
//! - `<type>` in `{i, r, v, k, p}`: Invite, Response, Final Vault, Standalone Key Share,
//!   Compact PartialTx Cosign Request
//! - Base64url: RFC 4648 §5 (`A-Za-z0-9-_`), no `=` padding, canonical trailing zero bits
//! - Trailing 8-byte BLAKE3 integrity tag on every binary payload:
//!   `BLAKE3("scruple-ms-qr-v1" || type_ascii_lowercase || body_bytes)[0..8]`
//! - Chunked animated QR: `xslms1:c:<id4hex>:<seq>/<total>:<chunk>`
//! - LAN handoff pointer: `xslms1:l:<16-hex-session>@<rfc1918-ip>:<port>`

use std::fmt;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::scruple_types::{
    CosignerRole, Hash32, Network, MAX_MULTISIG_COSIGNERS, MAX_MULTISIG_POOL_SIZE, PK_LEN,
};
use crate::CompactSortExt;

/// Protocol wire version (v1 = single-address legacy vault).
pub const XSLMS_VERSION: u8 = 1;
/// Protocol wire version for rotating HD keypool vaults (v2).
pub const XSLMS_VERSION_POOL: u8 = 2;
/// Protocol wire version for metadata-bound standalone Key Share payloads (v2).
pub const XSLMS_VERSION_KEY_SHARE_V2: u8 = 2;
/// Protocol wire version for metadata-bound Proof-of-Possession pairing responses (v3).
pub const XSLMS_VERSION_POP_V3: u8 = 3;
/// Protocol URI prefix.
pub const XSLMS_PREFIX: &str = "xslms1";
/// Maximum UTF-8 byte length of a vault or cosigner label.
pub const MAX_LABEL_BYTES: usize = 32;
/// Maximum ASCII byte length of an optional private-LAN callback URL.
pub const MAX_CALLBACK_URL_BYTES: usize = 64;
/// Length of the trailing BLAKE3 integrity tag in bytes.
pub const INTEGRITY_TAG_LEN: usize = 8;
/// SQIsign Round-3 Level 1 signature length in bytes.
pub const SIG_LEN: usize = 176;
/// Scruple L1 multisig address version byte (`xsl1z...` / `Fe32::Z`).
pub const ADDR_VERSION_MULTISIG_SQISIGN_L1: u8 = 2;
/// Maximum Scruple L1 inputs or descriptors in a `CosignRequestWirePayload`.
pub const MAX_TX_IO: usize = 1_024;
/// Maximum standard Scruple L1 outputs in a `CosignRequestWirePayload`.
pub const MAX_STANDARD_TX_OUTPUTS: usize = 64;
/// Comfortable single-frame QR threshold in ASCII characters; larger payloads auto-chunk
/// via `encode_qr_frames` into `DEFAULT_QR_CHUNK_CHARS` animated `xslms1:c:` frames.
pub const MAX_SINGLE_QR_CHARS: usize = 1_200;
/// Default payload characters per chunk for animated QR (`xslms1:c:`).
pub const DEFAULT_QR_CHUNK_CHARS: usize = 360;
/// Maximum number of chunks allowed in a single animated QR transfer.
pub const MAX_QR_CHUNKS: usize = 2_048;
/// Maximum data bytes allowed in a single `xslms1:c:` QR chunk frame.
pub const MAX_QR_CHUNK_BYTES: usize = 4_096;
/// Maximum total reassembled bytes allowed across all chunks in a single animated QR transfer.
pub const MAX_QR_ASSEMBLED_BYTES: usize = 4 * 1024 * 1024;
/// Maximum overall encoded ASCII length accepted by [`MultisigQrMessage::decode`].
pub const MAX_XSLMS_PAYLOAD_CHARS: usize = 4 * 1024 * 1024;
/// Maximum encoded length for an `xslms1:i:` Invite payload.
pub const MAX_XSLMS_INVITE_CHARS: usize = 1_024;
/// Maximum encoded length for an `xslms1:k:` Standalone Key Share payload.
pub const MAX_XSLMS_KEY_SHARE_CHARS: usize = 1_024;
/// Maximum encoded length for an `xslms1:r:` Pairing Response payload.
pub const MAX_XSLMS_RESPONSE_CHARS: usize = 2_400_000;
/// Maximum encoded length for an `xslms1:v:` Final Vault payload.
pub const MAX_XSLMS_FINAL_VAULT_CHARS: usize = 4 * 1024 * 1024;
/// Maximum encoded length for an `xslms1:p:` Cosign Request payload.
pub const MAX_XSLMS_COSIGN_CHARS: usize = 4 * 1024 * 1024;
/// Maximum encoded length for an `xslms1:l:` LAN handoff pointer.
pub const MAX_LAN_HANDOFF_CHARS: usize = 64;
/// Maximum aggregate SQIsign public keys across all cosigners in a single `FinalVaultPayload`.
pub const MAX_FINAL_VAULT_TOTAL_PUBKEYS: usize = 36_000;

const QR_TAG_DOMAIN: &[u8] = b"scruple-ms-qr-v1";
const POP_RESPONSE_DOMAIN: &[u8] = b"scruple-ms-pop-v1";
const POP_RESPONSE_V2_DOMAIN: &[u8] = b"scruple-ms-pop-v2";
const POP_RESPONSE_V3_DOMAIN: &[u8] = b"scruple-ms-pop-v3";
const POP_KEY_DOMAIN: &[u8] = b"scruple-ms-key-v1";
const POP_KEY_V2_DOMAIN: &[u8] = b"scruple-ms-key-v2";
const FINGERPRINT_DOMAIN: &[u8] = b"scruple-ms-fingerprint-v1";
const CHUNK_ID_DOMAIN: &[u8] = b"scruple-ms-chunk-v1";
const MULTISIG_ADDR_V2_DOMAIN: &[u8] = b"scruple-addr-v2";

/// Classification of any `xslms1:` multisig QR payload prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultisigQrKind {
    Invite,
    Response,
    FinalVault,
    KeyShare,
    CosignRequest,
    Chunk,
    LanHandoff,
}

impl MultisigQrKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Invite => "Vault Pairing Invite (xslms1:i:)",
            Self::Response => "Cosigner Pairing Response (xslms1:r:)",
            Self::FinalVault => "Final Multisig Vault (xslms1:v:)",
            Self::KeyShare => "Cosigner Key Share (xslms1:k:)",
            Self::CosignRequest => "Multisig Cosign Request (xslms1:p:)",
            Self::Chunk => "Animated Multisig QR Frame (xslms1:c:)",
            Self::LanHandoff => "LAN Pairing Pointer (xslms1:l:)",
        }
    }
}

/// Classify a raw string by its `xslms1:<type>:` prefix without decoding the full body.
pub fn classify_xslms_qr(raw: &str) -> Option<MultisigQrKind> {
    let trimmed = raw.trim();
    let head = trimmed.as_bytes().get(..9)?;
    if !head[..7].eq_ignore_ascii_case(b"xslms1:") || head[8] != b':' {
        return None;
    }
    match head[7].to_ascii_lowercase() {
        b'i' => Some(MultisigQrKind::Invite),
        b'r' => Some(MultisigQrKind::Response),
        b'v' => Some(MultisigQrKind::FinalVault),
        b'k' => Some(MultisigQrKind::KeyShare),
        b'p' => Some(MultisigQrKind::CosignRequest),
        b'c' => Some(MultisigQrKind::Chunk),
        b'l' => Some(MultisigQrKind::LanHandoff),
        _ => None,
    }
}

/// Errors produced while encoding, decoding, or validating `xslms1:` messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultisigQrError {
    Format(String),
    Base64(String),
    UnsupportedVersion(u8),
    UnknownNetwork(u8),
    UnknownRole(u8),
    InvalidLabel(String),
    InvalidCallbackUrl(String),
    IntegrityTagMismatch,
    TrailingBytes,
    UnexpectedEof,
    InvalidParams(String),
    NetworkMismatch { expected: Network, got: Network },
    SessionMismatch,
    InvalidPublicKeyCurve,
    InvalidProofOfPossession,
    SigningFailed(String),
}

impl fmt::Display for MultisigQrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(s) => write!(f, "invalid xslms1 payload format: {s}"),
            Self::Base64(s) => write!(f, "invalid base64url encoding: {s}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported xslms1 version {v}"),
            Self::UnknownNetwork(n) => write!(f, "unknown network id {n}"),
            Self::UnknownRole(r) => write!(f, "unknown cosigner role id {r}"),
            Self::InvalidLabel(s) => write!(f, "invalid label: {s}"),
            Self::InvalidCallbackUrl(s) => write!(f, "invalid callback URL: {s}"),
            Self::IntegrityTagMismatch => {
                write!(f, "integrity tag mismatch (corrupted or tampered QR code)")
            }
            Self::TrailingBytes => write!(f, "unexpected trailing bytes in payload"),
            Self::UnexpectedEof => write!(f, "payload truncated"),
            Self::InvalidParams(s) => write!(f, "invalid multisig parameters: {s}"),
            Self::NetworkMismatch { expected, got } => write!(
                f,
                "network mismatch: payload is for {got:?}, active network is {expected:?}"
            ),
            Self::SessionMismatch => {
                write!(f, "session mismatch: QR code belongs to a different pairing session")
            }
            Self::InvalidPublicKeyCurve => write!(f, "invalid SQIsign public key curve"),
            Self::InvalidProofOfPossession => {
                write!(f, "proof-of-possession signature verification failed")
            }
            Self::SigningFailed(s) => write!(f, "signing failed: {s}"),
        }
    }
}

impl std::error::Error for MultisigQrError {}

fn blake3_domain(domain: &[u8], data: &[u8]) -> Hash32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(data);
    *hasher.finalize().as_bytes()
}

/// Encode `Network` to its canonical `xslms1:` wire byte.
pub fn network_to_wire(network: Network) -> u8 {
    match network {
        Network::Mainnet => 0,
        Network::Testnet => 1,
        Network::Devnet => 2,
    }
}

/// Decode `Network` from its canonical `xslms1:` wire byte.
pub fn network_from_wire(v: u8) -> Result<Network, MultisigQrError> {
    match v {
        0 => Ok(Network::Mainnet),
        1 => Ok(Network::Testnet),
        2 => Ok(Network::Devnet),
        other => Err(MultisigQrError::UnknownNetwork(other)),
    }
}

/// Generate a fresh non-zero 8-byte random pairing session ID from OS CSPRNG.
pub fn generate_session_id() -> Result<[u8; 8], MultisigQrError> {
    let mut id = [0u8; 8];
    loop {
        getrandom::getrandom(&mut id)
            .map_err(|e| MultisigQrError::InvalidParams(format!("CSPRNG failure: {e}")))?;
        if id != [0u8; 8] {
            return Ok(id);
        }
    }
}

/// Validate a UTF-8 vault or cosigner label (`0..=32` bytes, trimmed, no ASCII control characters).
pub fn validate_label(label: &str) -> Result<(), MultisigQrError> {
    if label != label.trim() {
        return Err(MultisigQrError::InvalidLabel(
            "label must not have leading or trailing whitespace".into(),
        ));
    }
    let bytes = label.as_bytes();
    if bytes.len() > MAX_LABEL_BYTES {
        return Err(MultisigQrError::InvalidLabel(format!(
            "label exceeds {MAX_LABEL_BYTES} UTF-8 bytes (got {})",
            bytes.len()
        )));
    }
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(MultisigQrError::InvalidLabel(
            "label must not contain ASCII control characters".into(),
        ));
    }
    Ok(())
}

/// Sanitize a user-typed label into a valid `xslms1:` label (strips ASCII control chars,
/// trims surrounding whitespace, and truncates at a valid UTF-8 char boundary to at most
/// `MAX_LABEL_BYTES` bytes).
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if (ch as u32) < 0x20 || ch == '\u{7f}' {
            continue;
        }
        if out.is_empty() && ch.is_whitespace() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_LABEL_BYTES {
            break;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

/// Returns `true` iff `ip` is strictly in RFC 1918 private IPv4 space
/// (`10.0.0.0/8`, `172.16.0.0/12`, or `192.168.0.0/16`).
pub fn is_rfc1918_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// Validate an optional private-LAN callback URL (`""` or canonical
/// `http://<rfc1918-ipv4>:<1024..=65535>/pair`, `<= 64` ASCII bytes).
pub fn validate_callback_url(url: &str) -> Result<(), MultisigQrError> {
    if url.is_empty() {
        return Ok(());
    }
    if url.len() > MAX_CALLBACK_URL_BYTES {
        return Err(MultisigQrError::InvalidCallbackUrl(format!(
            "exceeds {MAX_CALLBACK_URL_BYTES} bytes"
        )));
    }
    if !url.is_ascii() {
        return Err(MultisigQrError::InvalidCallbackUrl("must be ASCII".into()));
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| MultisigQrError::InvalidCallbackUrl("must start with http://".into()))?;
    let host_port = rest
        .strip_suffix("/pair")
        .ok_or_else(|| MultisigQrError::InvalidCallbackUrl("must end with /pair".into()))?;
    let (ip_str, port_str) = host_port
        .split_once(':')
        .ok_or_else(|| MultisigQrError::InvalidCallbackUrl("expected <ipv4>:<port>".into()))?;
    let ip: Ipv4Addr = ip_str
        .parse()
        .map_err(|_| MultisigQrError::InvalidCallbackUrl("invalid IPv4 address".into()))?;
    if !is_rfc1918_ipv4(ip) {
        return Err(MultisigQrError::InvalidCallbackUrl(
            "IPv4 address must be private RFC 1918 (10/8, 172.16/12, or 192.168/16)".into(),
        ));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| MultisigQrError::InvalidCallbackUrl("invalid port".into()))?;
    if port < 1024 {
        return Err(MultisigQrError::InvalidCallbackUrl(
            "port must be in 1024..=65535".into(),
        ));
    }
    let canonical = format!("http://{ip}:{port}/pair");
    if url != canonical {
        return Err(MultisigQrError::InvalidCallbackUrl(
            "non-canonical callback URL".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Strict RFC 4648 §5 Base64url codec (no padding, rejects non-canonical bits)
// ---------------------------------------------------------------------------

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n =
            (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8) | u32::from(input[i + 2]);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = u32::from(input[i]) << 16;
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub fn base64url_decode_strict(s: &str) -> Result<Vec<u8>, MultisigQrError> {
    let bytes = s.as_bytes();
    let rem = bytes.len() % 4;
    if rem == 1 {
        return Err(MultisigQrError::Base64("invalid base64url length".into()));
    }
    let mut vals = Vec::with_capacity(bytes.len());
    for &b in bytes {
        let v = b64url_val(b).ok_or_else(|| {
            if b == b'=' {
                MultisigQrError::Base64("padding '=' is not allowed".into())
            } else if b.is_ascii_whitespace() {
                MultisigQrError::Base64("whitespace is not allowed".into())
            } else {
                MultisigQrError::Base64(format!("invalid character 0x{b:02x}"))
            }
        })?;
        vals.push(v);
    }

    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let full = vals.len() - rem;
    let mut i = 0;
    while i < full {
        let n = (u32::from(vals[i]) << 18)
            | (u32::from(vals[i + 1]) << 12)
            | (u32::from(vals[i + 2]) << 6)
            | u32::from(vals[i + 3]);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    if rem == 2 {
        if (vals[full + 1] & 0x0f) != 0 {
            return Err(MultisigQrError::Base64(
                "non-canonical trailing bits in 2-char tail".into(),
            ));
        }
        let n = (u32::from(vals[full]) << 18) | (u32::from(vals[full + 1]) << 12);
        out.push(((n >> 16) & 0xff) as u8);
    } else if rem == 3 {
        if (vals[full + 2] & 0x03) != 0 {
            return Err(MultisigQrError::Base64(
                "non-canonical trailing bits in 3-char tail".into(),
            ));
        }
        let n = (u32::from(vals[full]) << 18)
            | (u32::from(vals[full + 1]) << 12)
            | (u32::from(vals[full + 2]) << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Cryptographic digests & human-verifiable vault security code
// ---------------------------------------------------------------------------

/// Derive a 32-byte Scruple L1 v2 multisig address hash (`BLAKE3("scruple-addr-v2" || threshold || n || pks...)`).
pub fn multisig_address_hash_wire(
    threshold: u8,
    pubkeys: &[[u8; PK_LEN]],
) -> Result<Hash32, MultisigQrError> {
    if pubkeys.is_empty() || pubkeys.len() > MAX_MULTISIG_COSIGNERS {
        return Err(MultisigQrError::InvalidParams(format!(
            "key count {} out of range 1..={MAX_MULTISIG_COSIGNERS}",
            pubkeys.len()
        )));
    }
    if threshold == 0 || usize::from(threshold) > pubkeys.len() {
        return Err(MultisigQrError::InvalidParams(format!(
            "threshold {threshold} out of range 1..={}",
            pubkeys.len()
        )));
    }
    for w in pubkeys.windows(2) {
        if w[0] >= w[1] {
            return Err(MultisigQrError::InvalidParams(
                "multisig pubkeys must be strictly sorted ascending without duplicates".into(),
            ));
        }
    }
    let mut data = Vec::with_capacity(2 + pubkeys.len() * PK_LEN);
    data.push(threshold);
    data.push(pubkeys.len() as u8);
    for pk in pubkeys {
        data.extend_from_slice(pk);
    }
    Ok(blake3_domain(MULTISIG_ADDR_V2_DOMAIN, &data))
}

/// Format a Scruple L1 v2 multisig Bech32m address (`xsl1z...` / `txsl1z...` / `dxsl1z...`).
pub fn format_multisig_bech32m(network: Network, addr_hash: &Hash32) -> Result<String, MultisigQrError> {
    let hrp = bech32::Hrp::parse(network.hrp())
        .map_err(|e| MultisigQrError::InvalidParams(format!("invalid network HRP: {e}")))?;
    bech32::segwit::encode(hrp, bech32::Fe32::Z, addr_hash)
        .map_err(|e| MultisigQrError::InvalidParams(format!("bech32m encode failed: {e}")))
}

/// Compute the 8-byte integrity tag for an `xslms1:` message.
pub fn compute_integrity_tag(type_byte: u8, body_bytes: &[u8]) -> [u8; INTEGRITY_TAG_LEN] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(QR_TAG_DOMAIN);
    hasher.update(&[type_byte]);
    hasher.update(body_bytes);
    let digest = hasher.finalize();
    let mut tag = [0u8; INTEGRITY_TAG_LEN];
    tag.copy_from_slice(&digest.as_bytes()[..INTEGRITY_TAG_LEN]);
    tag
}

/// Compute the 32-byte Proof-of-Possession digest signed by a cosigner in Response (`r`) v1.
pub fn response_pop_digest(
    network: Network,
    session_id: &[u8; 8],
    initiator_pubkey: &[u8; PK_LEN],
    cosigner_pubkey: &[u8; PK_LEN],
) -> Hash32 {
    let mut data = Vec::with_capacity(1 + 8 + PK_LEN + PK_LEN);
    data.push(network_to_wire(network));
    data.extend_from_slice(session_id);
    data.extend_from_slice(initiator_pubkey);
    data.extend_from_slice(cosigner_pubkey);
    blake3_domain(POP_RESPONSE_DOMAIN, &data)
}

/// Compute the 32-byte Proof-of-Possession digest signed by a cosigner in Response (`r`) v2.
pub fn response_pop_digest_v2(
    network: Network,
    session_id: &[u8; 8],
    initiator_pubkey: &[u8; PK_LEN],
    cosigner_pubkey: &[u8; PK_LEN],
    extra_pubkeys: &[[u8; PK_LEN]],
) -> Hash32 {
    let mut pool_hasher = blake3::Hasher::new();
    for pk in extra_pubkeys {
        pool_hasher.update(pk);
    }
    let pool_digest = *pool_hasher.finalize().as_bytes();
    let pool_size = (1usize + extra_pubkeys.len()) as u16;
    let mut data = Vec::with_capacity(1 + 8 + PK_LEN + PK_LEN + 2 + 32);
    data.push(network_to_wire(network));
    data.extend_from_slice(session_id);
    data.extend_from_slice(initiator_pubkey);
    data.extend_from_slice(cosigner_pubkey);
    data.extend_from_slice(&pool_size.to_le_bytes());
    data.extend_from_slice(&pool_digest);
    blake3_domain(POP_RESPONSE_V2_DOMAIN, &data)
}

/// Compute the 32-byte Proof-of-Possession digest signed by a cosigner in Response (`r`) v3,
/// cryptographically binding network, session, initiator key, index-0 cosigner key,
/// `cosigner_role`, sanitized `cosigner_label`, and every pre-derived key in `extra_pubkeys`.
pub fn response_pop_digest_v3(
    network: Network,
    session_id: &[u8; 8],
    initiator_pubkey: &[u8; PK_LEN],
    cosigner_pubkey: &[u8; PK_LEN],
    cosigner_role: CosignerRole,
    cosigner_label: &str,
    extra_pubkeys: &[[u8; PK_LEN]],
) -> Hash32 {
    let clean_label = sanitize_label(cosigner_label);
    let mut pool_hasher = blake3::Hasher::new();
    for pk in extra_pubkeys {
        pool_hasher.update(pk);
    }
    let pool_digest = *pool_hasher.finalize().as_bytes();
    let pool_size = (1usize + extra_pubkeys.len()) as u16;
    let mut data = Vec::with_capacity(1 + 8 + PK_LEN + PK_LEN + 1 + 1 + clean_label.len() + 2 + 32);
    data.push(network_to_wire(network));
    data.extend_from_slice(session_id);
    data.extend_from_slice(initiator_pubkey);
    data.extend_from_slice(cosigner_pubkey);
    data.push(cosigner_role.to_wire());
    data.push(clean_label.len() as u8);
    data.extend_from_slice(clean_label.as_bytes());
    data.extend_from_slice(&pool_size.to_le_bytes());
    data.extend_from_slice(&pool_digest);
    blake3_domain(POP_RESPONSE_V3_DOMAIN, &data)
}

/// Indicates whether a verified pairing Proof-of-Possession cryptographically authenticated
/// `cosigner_role` and `cosigner_label` (v3 `PairingResponse` / v2 `KeySharePayload`) or
/// verified via a legacy wire version whose PoP excluded display metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopMetadataAuth {
    Authenticated,
    UnauthenticatedLegacy,
}

/// Compute the 32-byte legacy Proof-of-Possession digest for Standalone Key Share (`k`) v1.
pub fn key_share_pop_digest(network: Network, cosigner_pubkey: &[u8; PK_LEN]) -> Hash32 {
    let mut data = Vec::with_capacity(1 + PK_LEN);
    data.push(network_to_wire(network));
    data.extend_from_slice(cosigner_pubkey);
    blake3_domain(POP_KEY_DOMAIN, &data)
}

/// Compute the 32-byte metadata-bound Proof-of-Possession digest for Standalone Key Share (`k`) v2.
pub fn key_share_pop_digest_v2(
    network: Network,
    cosigner_pubkey: &[u8; PK_LEN],
    cosigner_role: CosignerRole,
    cosigner_label: &str,
) -> Hash32 {
    let clean_label = sanitize_label(cosigner_label);
    let mut data = Vec::with_capacity(1 + PK_LEN + 1 + 1 + clean_label.len());
    data.push(network_to_wire(network));
    data.extend_from_slice(cosigner_pubkey);
    data.push(cosigner_role.to_wire());
    data.push(clean_label.len() as u8);
    data.extend_from_slice(clean_label.as_bytes());
    blake3_domain(POP_KEY_V2_DOMAIN, &data)
}

/// Compute the 8-digit human-verifiable Vault Security Code (`XXXX-XXXX`) from canonical
/// `(network, threshold, total_keys, addr_hash)`.
pub fn vault_security_code(
    network: Network,
    threshold: u8,
    total_keys: u8,
    addr_hash: &Hash32,
) -> String {
    let mut data = Vec::with_capacity(3 + 32);
    data.push(network_to_wire(network));
    data.push(threshold);
    data.push(total_keys);
    data.extend_from_slice(addr_hash);
    let fp = blake3_domain(FINGERPRINT_DOMAIN, &data);
    let hi = u32::from_be_bytes([fp[0], fp[1], fp[2], fp[3]]) % 10_000;
    let lo = u32::from_be_bytes([fp[4], fp[5], fp[6], fp[7]]) % 10_000;
    format!("{hi:04}-{lo:04}")
}

// ---------------------------------------------------------------------------
// Wire messages (`i`, `r`, `v`, `k`, `p`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultCosignerEntry {
    pub role: CosignerRole,
    pub label: String,
    /// Index-0 SQIsign public key.
    pub pubkey: [u8; PK_LEN],
    /// Optional pre-derived SQIsign public keys for indices `1..pool_size`.
    pub extra_pubkeys: Vec<[u8; PK_LEN]>,
    /// Optional extra public keys beyond `pool_size` (paper-backup reserve).
    pub backup_reserve: Vec<[u8; PK_LEN]>,
}

impl VaultCosignerEntry {
    pub fn single(role: CosignerRole, label: String, pubkey: [u8; PK_LEN]) -> Self {
        Self {
            role,
            label,
            pubkey,
            extra_pubkeys: Vec::new(),
            backup_reserve: Vec::new(),
        }
    }

    pub fn full_pool(&self) -> Vec<[u8; PK_LEN]> {
        let mut out = Vec::with_capacity(1 + self.extra_pubkeys.len());
        out.push(self.pubkey);
        out.extend_from_slice(&self.extra_pubkeys);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInvite {
    pub network: Network,
    pub session_id: [u8; 8],
    pub threshold: u8,
    pub total_keys: u8,
    pub vault_name: String,
    pub initiator_role: CosignerRole,
    pub initiator_label: String,
    pub initiator_pubkey: [u8; PK_LEN],
    pub callback_url: Option<String>,
    /// Multisig HD account number (`0` for default / v1).
    pub account: u32,
    /// Requested pre-derived address pool size (`0` or `1` = legacy v1; `>= 2` = v2).
    pub pool_size: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingResponse {
    /// Wire version (`1` = legacy single-key PoP v1; `2` = keypool PoP v2; `3` = metadata-bound PoP v3).
    pub version: u8,
    pub network: Network,
    pub session_id: [u8; 8],
    pub cosigner_role: CosignerRole,
    pub cosigner_label: String,
    pub cosigner_pubkey: [u8; PK_LEN],
    pub pop_sig: [u8; SIG_LEN],
    /// Pre-derived SQIsign public keys for indices `1..pool_size` (empty for v1).
    pub extra_pubkeys: Vec<[u8; PK_LEN]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalVaultPayload {
    pub network: Network,
    pub session_id: [u8; 8],
    pub threshold: u8,
    pub vault_name: String,
    /// Strictly sorted ascending by `pubkey` (unsigned byte order).
    pub cosigners: Vec<VaultCosignerEntry>,
    /// Multisig HD account number (`0` for default / v1).
    pub account: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySharePayload {
    /// Wire version (`1` = legacy v1 PoP; `2` = v2 metadata-bound PoP).
    pub version: u8,
    pub network: Network,
    pub cosigner_role: CosignerRole,
    pub cosigner_label: String,
    pub cosigner_pubkey: [u8; PK_LEN],
    pub pop_sig: [u8; SIG_LEN],
}

/// Pure-Rust wire representation of a multisig descriptor inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireMultisigDescriptor {
    pub threshold: u8,
    pub pubkeys: Vec<[u8; PK_LEN]>,
}

impl WireMultisigDescriptor {
    pub fn addr_hash(&self) -> Result<Hash32, MultisigQrError> {
        multisig_address_hash_wire(self.threshold, &self.pubkeys)
    }
}

/// Pure-Rust wire representation of an L1 `OutPoint` inside `xslms1:p:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireOutPoint {
    pub height: u64,
    pub tx_index: u32,
    pub out_index: u32,
}

/// Pure-Rust wire representation of an L1 `Output` inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireOutput {
    pub addr_version: u8,
    pub addr_hash: Hash32,
    pub amount: u64,
}

/// Pure-Rust wire representation of an L1 `Utxo` inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireUtxo {
    pub txid: Hash32,
    pub output: WireOutput,
    pub is_coinbase: bool,
}

/// Pure-Rust wire representation of a spent input inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirePartialInput {
    pub outpoint: WireOutPoint,
    pub utxo: WireUtxo,
}

/// Pure-Rust wire representation of a partial signature inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirePartialSig {
    pub addr_hash: Hash32,
    pub pubkey: [u8; PK_LEN],
    pub sig: [u8; SIG_LEN],
}

/// Pure-Rust wire representation of a `PartialTx` inside `xslms1:p:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirePartialTx {
    pub spent_inputs: Vec<WirePartialInput>,
    pub outputs: Vec<WireOutput>,
    pub multisig_descriptors: Vec<WireMultisigDescriptor>,
    pub signatures: Vec<WirePartialSig>,
}

/// Type `p` — Compact binary `PartialTx` cosign request / partially-signed vault spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CosignRequestWirePayload {
    pub network: Network,
    pub partial_tx: WirePartialTx,
}

/// Top-level decoded binary `xslms1:<type>:<base64url>` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultisigQrMessage {
    Invite(PairingInvite),
    Response(PairingResponse),
    FinalVault(FinalVaultPayload),
    KeyShare(KeySharePayload),
    CosignRequest(CosignRequestWirePayload),
}

// ---------------------------------------------------------------------------
// Internal canonical binary reader / writer (matches Scruple L1 LEB128 codec)
// ---------------------------------------------------------------------------

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, MultisigQrError> {
        if self.pos >= self.buf.len() {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_u16_le(&mut self) -> Result<u16, MultisigQrError> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32_le(&mut self) -> Result<u32, MultisigQrError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], MultisigQrError> {
        if self.pos + N > self.buf.len() {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let mut arr = [0u8; N];
        arr.copy_from_slice(&self.buf[self.pos..self.pos + N]);
        self.pos += N;
        Ok(arr)
    }

    fn read_varint(&mut self) -> Result<u64, MultisigQrError> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if shift > 0 && byte == 0 {
                return Err(MultisigQrError::Format("non-canonical varint".into()));
            }
            if shift == 63 && low > 1 {
                return Err(MultisigQrError::Format("varint overflow".into()));
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift > 63 {
                return Err(MultisigQrError::Format("varint overflow".into()));
            }
        }
    }

    fn read_varint_usize(&mut self, max: usize) -> Result<usize, MultisigQrError> {
        let v = self.read_varint()?;
        if v > max as u64 {
            return Err(MultisigQrError::InvalidParams(format!(
                "varint {v} exceeds max {max}"
            )));
        }
        Ok(v as usize)
    }

    fn read_label(&mut self) -> Result<String, MultisigQrError> {
        let len = self.read_u8()? as usize;
        if len > MAX_LABEL_BYTES {
            return Err(MultisigQrError::InvalidLabel(format!(
                "label length {len} > {MAX_LABEL_BYTES}"
            )));
        }
        if self.pos + len > self.buf.len() {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        let s = std::str::from_utf8(slice)
            .map_err(|_| MultisigQrError::InvalidLabel("invalid UTF-8".into()))?;
        validate_label(s)?;
        Ok(s.to_owned())
    }

    fn read_callback_url(&mut self) -> Result<Option<String>, MultisigQrError> {
        let len = self.read_u8()? as usize;
        if len > MAX_CALLBACK_URL_BYTES {
            return Err(MultisigQrError::InvalidCallbackUrl(format!(
                "length {len} > {MAX_CALLBACK_URL_BYTES}"
            )));
        }
        if self.pos + len > self.buf.len() {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        if len == 0 {
            return Ok(None);
        }
        let s = std::str::from_utf8(slice)
            .map_err(|_| MultisigQrError::InvalidCallbackUrl("invalid UTF-8".into()))?;
        validate_callback_url(s)?;
        Ok(Some(s.to_owned()))
    }

    fn ensure_eof(&self) -> Result<(), MultisigQrError> {
        if self.pos != self.buf.len() {
            return Err(MultisigQrError::TrailingBytes);
        }
        Ok(())
    }
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_label(out: &mut Vec<u8>, label: &str) -> Result<(), MultisigQrError> {
    validate_label(label)?;
    out.push(label.len() as u8);
    out.extend_from_slice(label.as_bytes());
    Ok(())
}

fn write_callback_url(out: &mut Vec<u8>, url: Option<&str>) -> Result<(), MultisigQrError> {
    match url {
        None | Some("") => {
            out.push(0);
            Ok(())
        }
        Some(u) => {
            validate_callback_url(u)?;
            out.push(u.len() as u8);
            out.extend_from_slice(u.as_bytes());
            Ok(())
        }
    }
}

fn wrap_payload(type_byte: u8, mut body: Vec<u8>) -> String {
    let tag = compute_integrity_tag(type_byte, &body);
    body.extend_from_slice(&tag);
    format!(
        "{XSLMS_PREFIX}:{}:{}",
        type_byte as char,
        base64url_encode(&body)
    )
}

fn role_from_wire(b: u8) -> Result<CosignerRole, MultisigQrError> {
    CosignerRole::from_wire(b).ok_or(MultisigQrError::UnknownRole(b))
}

impl PairingInvite {
    pub fn effective_pool_size(&self) -> u16 {
        self.pool_size.max(1)
    }

    pub fn validate(&self) -> Result<(), MultisigQrError> {
        if self.session_id == [0u8; 8] {
            return Err(MultisigQrError::InvalidParams(
                "invite session_id must be non-zero".into(),
            ));
        }
        if self.total_keys == 0 || usize::from(self.total_keys) > MAX_MULTISIG_COSIGNERS {
            return Err(MultisigQrError::InvalidParams(format!(
                "total_keys {} out of range 1..={MAX_MULTISIG_COSIGNERS}",
                self.total_keys
            )));
        }
        if self.threshold == 0 || self.threshold > self.total_keys {
            return Err(MultisigQrError::InvalidParams(format!(
                "threshold {} out of range 1..={}",
                self.threshold, self.total_keys
            )));
        }
        if u32::from(self.effective_pool_size()) > MAX_MULTISIG_POOL_SIZE {
            return Err(MultisigQrError::InvalidParams(format!(
                "pool_size {} exceeds max {MAX_MULTISIG_POOL_SIZE}",
                self.pool_size
            )));
        }
        validate_label(&self.vault_name)?;
        validate_label(&self.initiator_label)?;
        if let Some(url) = &self.callback_url {
            validate_callback_url(url)?;
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<String, MultisigQrError> {
        self.validate()?;
        let is_v2 = self.account != 0 || self.effective_pool_size() > 1;
        let mut body = Vec::with_capacity(148);
        body.push(if is_v2 {
            XSLMS_VERSION_POOL
        } else {
            XSLMS_VERSION
        });
        body.push(network_to_wire(self.network));
        body.extend_from_slice(&self.session_id);
        body.push(self.threshold);
        body.push(self.total_keys);
        write_label(&mut body, &self.vault_name)?;
        body.push(self.initiator_role.to_wire());
        write_label(&mut body, &self.initiator_label)?;
        body.extend_from_slice(&self.initiator_pubkey);
        write_callback_url(&mut body, self.callback_url.as_deref())?;
        if is_v2 {
            body.extend_from_slice(&self.account.to_le_bytes());
            body.extend_from_slice(&self.effective_pool_size().to_le_bytes());
        }
        Ok(wrap_payload(b'i', body))
    }

    fn decode_body(body: &[u8]) -> Result<Self, MultisigQrError> {
        let mut r = Reader::new(body);
        let ver = r.read_u8()?;
        if ver != XSLMS_VERSION && ver != XSLMS_VERSION_POOL {
            return Err(MultisigQrError::UnsupportedVersion(ver));
        }
        let network = network_from_wire(r.read_u8()?)?;
        let session_id = r.read_array::<8>()?;
        let threshold = r.read_u8()?;
        let total_keys = r.read_u8()?;
        let vault_name = r.read_label()?;
        let initiator_role = role_from_wire(r.read_u8()?)?;
        let initiator_label = r.read_label()?;
        let initiator_pubkey = r.read_array::<PK_LEN>()?;
        let callback_url = r.read_callback_url()?;
        let (account, pool_size) = if ver == XSLMS_VERSION_POOL {
            let acc = r.read_u32_le()?;
            let ps = r.read_u16_le()?;
            if ps == 0 {
                return Err(MultisigQrError::InvalidParams(
                    "v2 invite pool_size must be >= 1".into(),
                ));
            }
            (acc, ps)
        } else {
            (0, 1)
        };
        r.ensure_eof()?;
        let invite = Self {
            network,
            session_id,
            threshold,
            total_keys,
            vault_name,
            initiator_role,
            initiator_label,
            initiator_pubkey,
            callback_url,
            account,
            pool_size,
        };
        invite.validate()?;
        Ok(invite)
    }
}

impl PairingResponse {
    pub fn pool_size(&self) -> usize {
        1 + self.extra_pubkeys.len()
    }

    pub fn full_pubkey_pool(&self) -> Vec<[u8; PK_LEN]> {
        let mut out = Vec::with_capacity(1 + self.extra_pubkeys.len());
        out.push(self.cosigner_pubkey);
        out.extend_from_slice(&self.extra_pubkeys);
        out
    }

    pub fn validate_structure(&self) -> Result<(), MultisigQrError> {
        if self.version != XSLMS_VERSION
            && self.version != XSLMS_VERSION_POOL
            && self.version != XSLMS_VERSION_POP_V3
        {
            return Err(MultisigQrError::UnsupportedVersion(self.version));
        }
        if self.version == XSLMS_VERSION && !self.extra_pubkeys.is_empty() {
            return Err(MultisigQrError::InvalidParams(
                "v1 pairing response must not include extra_pubkeys".into(),
            ));
        }
        if self.session_id == [0u8; 8] {
            return Err(MultisigQrError::InvalidParams(
                "response session_id must be non-zero".into(),
            ));
        }
        if self.pool_size() > MAX_MULTISIG_POOL_SIZE as usize {
            return Err(MultisigQrError::InvalidParams(format!(
                "response pool_size {} exceeds max {MAX_MULTISIG_POOL_SIZE}",
                self.pool_size()
            )));
        }
        validate_label(&self.cosigner_label)?;
        Ok(())
    }

    pub fn encode(&self) -> Result<String, MultisigQrError> {
        self.validate_structure()?;
        let mut body = Vec::with_capacity(302 + self.extra_pubkeys.len() * PK_LEN);
        body.push(self.version);
        body.push(network_to_wire(self.network));
        body.extend_from_slice(&self.session_id);
        body.push(self.cosigner_role.to_wire());
        write_label(&mut body, &self.cosigner_label)?;
        body.extend_from_slice(&self.cosigner_pubkey);
        body.extend_from_slice(&self.pop_sig);
        if self.version >= XSLMS_VERSION_POOL {
            let count = u16::try_from(self.extra_pubkeys.len()).map_err(|_| {
                MultisigQrError::InvalidParams("extra_pubkeys exceeds u16::MAX".into())
            })?;
            body.extend_from_slice(&count.to_le_bytes());
            for pk in &self.extra_pubkeys {
                body.extend_from_slice(pk);
            }
        }
        Ok(wrap_payload(b'r', body))
    }

    fn decode_body(body: &[u8]) -> Result<Self, MultisigQrError> {
        let mut r = Reader::new(body);
        let ver = r.read_u8()?;
        if ver != XSLMS_VERSION && ver != XSLMS_VERSION_POOL && ver != XSLMS_VERSION_POP_V3 {
            return Err(MultisigQrError::UnsupportedVersion(ver));
        }
        let network = network_from_wire(r.read_u8()?)?;
        let session_id = r.read_array::<8>()?;
        let cosigner_role = role_from_wire(r.read_u8()?)?;
        let cosigner_label = r.read_label()?;
        let cosigner_pubkey = r.read_array::<PK_LEN>()?;
        let pop_sig = r.read_array::<SIG_LEN>()?;
        let extra_pubkeys = if ver == XSLMS_VERSION_POOL || ver == XSLMS_VERSION_POP_V3 {
            let count = r.read_u16_le()? as usize;
            if 1 + count > MAX_MULTISIG_POOL_SIZE as usize {
                return Err(MultisigQrError::InvalidParams(format!(
                    "response pool_size {} exceeds max {MAX_MULTISIG_POOL_SIZE}",
                    1 + count
                )));
            }
            let needed_bytes = count
                .checked_mul(PK_LEN)
                .ok_or(MultisigQrError::UnexpectedEof)?;
            if needed_bytes > r.remaining() {
                return Err(MultisigQrError::UnexpectedEof);
            }
            let mut extra = Vec::with_capacity(count);
            for _ in 0..count {
                extra.push(r.read_array::<PK_LEN>()?);
            }
            extra
        } else {
            Vec::new()
        };
        r.ensure_eof()?;
        let resp = Self {
            version: ver,
            network,
            session_id,
            cosigner_role,
            cosigner_label,
            cosigner_pubkey,
            pop_sig,
            extra_pubkeys,
        };
        resp.validate_structure()?;
        Ok(resp)
    }
}

impl FinalVaultPayload {
    /// Construct a canonical `FinalVaultPayload`, sorting `cosigners` strictly ascending by index-0 `pubkey`.
    pub fn new(
        network: Network,
        session_id: [u8; 8],
        threshold: u8,
        vault_name: String,
        cosigners: Vec<VaultCosignerEntry>,
    ) -> Result<Self, MultisigQrError> {
        Self::new_with_account(network, session_id, threshold, vault_name, 0, cosigners)
    }

    /// Construct a canonical `FinalVaultPayload` with an explicit multisig HD `account`.
    pub fn new_with_account(
        network: Network,
        session_id: [u8; 8],
        threshold: u8,
        vault_name: String,
        account: u32,
        mut cosigners: Vec<VaultCosignerEntry>,
    ) -> Result<Self, MultisigQrError> {
        cosigners.sort_compact_by_key(|c| c.pubkey);
        let payload = Self {
            network,
            session_id,
            threshold,
            vault_name,
            cosigners,
            account,
        };
        payload.validate()?;
        Ok(payload)
    }

    /// Return a copy with every cosigner's `backup_reserve` stripped for compact animated QR transfer.
    pub fn compact_without_backup_reserve(&self) -> Self {
        let mut clone = self.clone();
        for c in &mut clone.cosigners {
            c.backup_reserve.clear();
        }
        clone
    }

    pub fn pool_size(&self) -> u32 {
        self.cosigners
            .first()
            .map(|c| 1 + c.extra_pubkeys.len() as u32)
            .unwrap_or(1)
    }

    pub fn validate(&self) -> Result<(), MultisigQrError> {
        if self.cosigners.is_empty() || self.cosigners.len() > MAX_MULTISIG_COSIGNERS {
            return Err(MultisigQrError::InvalidParams(format!(
                "cosigner count {} out of range 1..={MAX_MULTISIG_COSIGNERS}",
                self.cosigners.len()
            )));
        }
        if self.threshold == 0 || usize::from(self.threshold) > self.cosigners.len() {
            return Err(MultisigQrError::InvalidParams(format!(
                "threshold {} out of range 1..={}",
                self.threshold,
                self.cosigners.len()
            )));
        }
        validate_label(&self.vault_name)?;
        let expected_extra = self.cosigners[0].extra_pubkeys.len();
        if 1 + expected_extra > MAX_MULTISIG_POOL_SIZE as usize {
            return Err(MultisigQrError::InvalidParams(format!(
                "vault pool_size {} exceeds max {MAX_MULTISIG_POOL_SIZE}",
                1 + expected_extra
            )));
        }
        let mut total_pubkeys = 0usize;
        for c in &self.cosigners {
            validate_label(&c.label)?;
            if c.extra_pubkeys.len() != expected_extra {
                return Err(MultisigQrError::InvalidParams(format!(
                    "mismatched cosigner pool sizes ({} vs {})",
                    1 + c.extra_pubkeys.len(),
                    1 + expected_extra
                )));
            }
            let per_cosigner = 1usize
                .saturating_add(expected_extra)
                .saturating_add(c.backup_reserve.len());
            if per_cosigner > MAX_MULTISIG_POOL_SIZE as usize {
                return Err(MultisigQrError::InvalidParams(
                    "vault pool_size + backup_reserve exceeds max".into(),
                ));
            }
            total_pubkeys = total_pubkeys.saturating_add(per_cosigner);
            if total_pubkeys > MAX_FINAL_VAULT_TOTAL_PUBKEYS {
                return Err(MultisigQrError::InvalidParams(format!(
                    "vault total public keys {total_pubkeys} exceeds max {MAX_FINAL_VAULT_TOTAL_PUBKEYS}"
                )));
            }
        }
        for w in self.cosigners.windows(2) {
            if w[0].pubkey >= w[1].pubkey {
                return Err(MultisigQrError::InvalidParams(
                    "vault cosigners must be strictly sorted ascending by pubkey without duplicates"
                        .into(),
                ));
            }
        }
        for extra_idx in 0..expected_extra {
            for (i, c_i) in self.cosigners.iter().enumerate() {
                let pk_i = c_i.extra_pubkeys[extra_idx];
                for c_j in &self.cosigners[(i + 1)..] {
                    if pk_i == c_j.extra_pubkeys[extra_idx] {
                        return Err(MultisigQrError::InvalidParams(format!(
                            "duplicate cosigner public key at rotated pool index {}",
                            extra_idx + 1
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn addr_hash(&self) -> Result<Hash32, MultisigQrError> {
        self.validate()?;
        let pubkeys: Vec<[u8; PK_LEN]> = self.cosigners.iter().map(|c| c.pubkey).collect();
        multisig_address_hash_wire(self.threshold, &pubkeys)
    }

    pub fn bech32m_address(&self) -> Result<String, MultisigQrError> {
        let hash = self.addr_hash()?;
        format_multisig_bech32m(self.network, &hash)
    }

    pub fn security_code(&self) -> Result<String, MultisigQrError> {
        let hash = self.addr_hash()?;
        Ok(vault_security_code(
            self.network,
            self.threshold,
            self.cosigners.len() as u8,
            &hash,
        ))
    }

    pub fn encode(&self) -> Result<String, MultisigQrError> {
        self.validate()?;
        let is_v2 = self.account != 0
            || self
                .cosigners
                .iter()
                .any(|c| !c.extra_pubkeys.is_empty() || !c.backup_reserve.is_empty());
        let extra_len = self.cosigners[0].extra_pubkeys.len();
        let total_reserve: usize = self.cosigners.iter().map(|c| c.backup_reserve.len()).sum();
        let mut body = Vec::with_capacity(
            64 + self.cosigners.len() * ((1 + extra_len) * PK_LEN + 24) + total_reserve * PK_LEN,
        );
        body.push(if is_v2 {
            XSLMS_VERSION_POOL
        } else {
            XSLMS_VERSION
        });
        body.push(network_to_wire(self.network));
        body.extend_from_slice(&self.session_id);
        body.push(self.threshold);
        body.push(self.cosigners.len() as u8);
        write_label(&mut body, &self.vault_name)?;
        if is_v2 {
            let pool_size_u16 = u16::try_from(1 + extra_len)
                .map_err(|_| MultisigQrError::InvalidParams("pool_size exceeds u16::MAX".into()))?;
            body.extend_from_slice(&self.account.to_le_bytes());
            body.extend_from_slice(&pool_size_u16.to_le_bytes());
            for c in &self.cosigners {
                body.push(c.role.to_wire());
                write_label(&mut body, &c.label)?;
                body.extend_from_slice(&c.pubkey);
                for pk in &c.extra_pubkeys {
                    body.extend_from_slice(pk);
                }
                let res_len = u16::try_from(c.backup_reserve.len()).map_err(|_| {
                    MultisigQrError::InvalidParams("backup_reserve exceeds u16::MAX".into())
                })?;
                body.extend_from_slice(&res_len.to_le_bytes());
                for pk in &c.backup_reserve {
                    body.extend_from_slice(pk);
                }
            }
        } else {
            for c in &self.cosigners {
                body.push(c.role.to_wire());
                write_label(&mut body, &c.label)?;
                body.extend_from_slice(&c.pubkey);
            }
        }
        Ok(wrap_payload(b'v', body))
    }

    fn decode_body(body: &[u8]) -> Result<Self, MultisigQrError> {
        let mut r = Reader::new(body);
        let ver = r.read_u8()?;
        if ver != XSLMS_VERSION && ver != XSLMS_VERSION_POOL {
            return Err(MultisigQrError::UnsupportedVersion(ver));
        }
        let network = network_from_wire(r.read_u8()?)?;
        let session_id = r.read_array::<8>()?;
        let threshold = r.read_u8()?;
        let total_keys = r.read_u8()?;
        if total_keys == 0 || usize::from(total_keys) > MAX_MULTISIG_COSIGNERS {
            return Err(MultisigQrError::InvalidParams(format!(
                "total_keys {total_keys} out of range 1..={MAX_MULTISIG_COSIGNERS}"
            )));
        }
        let vault_name = r.read_label()?;
        let (account, pool_size) = if ver == XSLMS_VERSION_POOL {
            let acc = r.read_u32_le()?;
            let ps = r.read_u16_le()? as usize;
            if ps == 0 || ps > MAX_MULTISIG_POOL_SIZE as usize {
                return Err(MultisigQrError::InvalidParams(format!(
                    "v2 vault pool_size {ps} out of range 1..={MAX_MULTISIG_POOL_SIZE}"
                )));
            }
            (acc, ps)
        } else {
            (0, 1)
        };
        let mut cosigners = Vec::with_capacity(usize::from(total_keys));
        let mut total_pubkeys = 0usize;
        for _ in 0..total_keys {
            let role = role_from_wire(r.read_u8()?)?;
            let label = r.read_label()?;
            let pubkey = r.read_array::<PK_LEN>()?;
            let (extra_pubkeys, backup_reserve) = if ver == XSLMS_VERSION_POOL {
                let extra_count = pool_size - 1;
                let extra_bytes = extra_count
                    .checked_mul(PK_LEN)
                    .ok_or(MultisigQrError::UnexpectedEof)?;
                if extra_bytes > r.remaining() {
                    return Err(MultisigQrError::UnexpectedEof);
                }
                total_pubkeys = total_pubkeys.saturating_add(pool_size);
                if total_pubkeys > MAX_FINAL_VAULT_TOTAL_PUBKEYS {
                    return Err(MultisigQrError::InvalidParams(format!(
                        "v2 vault total public keys {total_pubkeys} exceeds max {MAX_FINAL_VAULT_TOTAL_PUBKEYS}"
                    )));
                }
                let mut extra = Vec::with_capacity(extra_count);
                for _ in 0..extra_count {
                    extra.push(r.read_array::<PK_LEN>()?);
                }
                let res_count = r.read_u16_le()? as usize;
                if pool_size + res_count > MAX_MULTISIG_POOL_SIZE as usize {
                    return Err(MultisigQrError::InvalidParams(
                        "v2 vault backup_reserve exceeds max".into(),
                    ));
                }
                total_pubkeys = total_pubkeys.saturating_add(res_count);
                if total_pubkeys > MAX_FINAL_VAULT_TOTAL_PUBKEYS {
                    return Err(MultisigQrError::InvalidParams(format!(
                        "v2 vault total public keys {total_pubkeys} exceeds max {MAX_FINAL_VAULT_TOTAL_PUBKEYS}"
                    )));
                }
                let res_bytes = res_count
                    .checked_mul(PK_LEN)
                    .ok_or(MultisigQrError::UnexpectedEof)?;
                if res_bytes > r.remaining() {
                    return Err(MultisigQrError::UnexpectedEof);
                }
                let mut reserve = Vec::with_capacity(res_count);
                for _ in 0..res_count {
                    reserve.push(r.read_array::<PK_LEN>()?);
                }
                (extra, reserve)
            } else {
                total_pubkeys = total_pubkeys.saturating_add(1);
                (Vec::new(), Vec::new())
            };
            cosigners.push(VaultCosignerEntry {
                role,
                label,
                pubkey,
                extra_pubkeys,
                backup_reserve,
            });
        }
        r.ensure_eof()?;
        let payload = Self {
            network,
            session_id,
            threshold,
            vault_name,
            cosigners,
            account,
        };
        payload.validate()?;
        Ok(payload)
    }
}

impl KeySharePayload {
    pub fn encode(&self) -> Result<String, MultisigQrError> {
        if self.version != XSLMS_VERSION && self.version != XSLMS_VERSION_KEY_SHARE_V2 {
            return Err(MultisigQrError::UnsupportedVersion(self.version));
        }
        validate_label(&self.cosigner_label)?;
        let mut body = Vec::with_capacity(290);
        body.push(self.version);
        body.push(network_to_wire(self.network));
        body.push(self.cosigner_role.to_wire());
        write_label(&mut body, &self.cosigner_label)?;
        body.extend_from_slice(&self.cosigner_pubkey);
        body.extend_from_slice(&self.pop_sig);
        Ok(wrap_payload(b'k', body))
    }

    fn decode_body(body: &[u8]) -> Result<Self, MultisigQrError> {
        let mut r = Reader::new(body);
        let ver = r.read_u8()?;
        if ver != XSLMS_VERSION && ver != XSLMS_VERSION_KEY_SHARE_V2 {
            return Err(MultisigQrError::UnsupportedVersion(ver));
        }
        let network = network_from_wire(r.read_u8()?)?;
        let cosigner_role = role_from_wire(r.read_u8()?)?;
        let cosigner_label = r.read_label()?;
        let cosigner_pubkey = r.read_array::<PK_LEN>()?;
        let pop_sig = r.read_array::<SIG_LEN>()?;
        r.ensure_eof()?;
        Ok(Self {
            version: ver,
            network,
            cosigner_role,
            cosigner_label,
            cosigner_pubkey,
            pop_sig,
        })
    }
}

impl CosignRequestWirePayload {
    pub fn encode(&self) -> Result<String, MultisigQrError> {
        if self.partial_tx.spent_inputs.is_empty() || self.partial_tx.spent_inputs.len() > MAX_TX_IO
        {
            return Err(MultisigQrError::InvalidParams(
                "cosign request must have 1..=MAX_TX_IO inputs".into(),
            ));
        }
        if self.partial_tx.outputs.is_empty()
            || self.partial_tx.outputs.len() > MAX_STANDARD_TX_OUTPUTS
        {
            return Err(MultisigQrError::InvalidParams(
                "cosign request must have 1..=MAX_STANDARD_TX_OUTPUTS outputs".into(),
            ));
        }
        if self.partial_tx.multisig_descriptors.len() > MAX_TX_IO {
            return Err(MultisigQrError::InvalidParams(
                "descriptor count exceeds MAX_TX_IO".into(),
            ));
        }

        let mut body = Vec::with_capacity(640);
        body.push(XSLMS_VERSION);
        body.push(network_to_wire(self.network));

        // 1. Multisig descriptors table
        let mut desc_hashes = Vec::with_capacity(self.partial_tx.multisig_descriptors.len());
        write_varint(&mut body, self.partial_tx.multisig_descriptors.len() as u64);
        for desc in &self.partial_tx.multisig_descriptors {
            let h = desc.addr_hash()?;
            desc_hashes.push(h);
            body.push(desc.threshold);
            body.push(desc.pubkeys.len() as u8);
            for pk in &desc.pubkeys {
                body.extend_from_slice(pk);
            }
        }

        // 2. Spent inputs
        write_varint(&mut body, self.partial_tx.spent_inputs.len() as u64);
        for inp in &self.partial_tx.spent_inputs {
            write_varint(&mut body, inp.outpoint.height);
            write_varint(&mut body, u64::from(inp.outpoint.tx_index));
            write_varint(&mut body, u64::from(inp.outpoint.out_index));
            body.extend_from_slice(&inp.utxo.txid);
            let coinbase_bit = if inp.utxo.is_coinbase { 0x80u8 } else { 0x00u8 };
            let maybe_desc_idx =
                if inp.utxo.output.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1 {
                    desc_hashes
                        .iter()
                        .position(|h| h == &inp.utxo.output.addr_hash)
                        .filter(|&idx| idx < 256)
                } else {
                    None
                };
            if let Some(idx) = maybe_desc_idx {
                body.push(coinbase_bit | 0x40);
                body.push(idx as u8);
            } else {
                body.push(coinbase_bit);
                body.push(inp.utxo.output.addr_version);
                body.extend_from_slice(&inp.utxo.output.addr_hash);
            }
            write_varint(&mut body, inp.utxo.output.amount);
        }

        // 3. Outputs
        write_varint(&mut body, self.partial_tx.outputs.len() as u64);
        for out in &self.partial_tx.outputs {
            let maybe_desc_idx = if out.addr_version == ADDR_VERSION_MULTISIG_SQISIGN_L1 {
                desc_hashes
                    .iter()
                    .position(|h| h == &out.addr_hash)
                    .filter(|&idx| idx < 256)
            } else {
                None
            };
            if let Some(idx) = maybe_desc_idx {
                body.push(0x01);
                body.push(idx as u8);
            } else {
                body.push(0x00);
                body.push(out.addr_version);
                body.extend_from_slice(&out.addr_hash);
            }
            write_varint(&mut body, out.amount);
        }

        // 4. Signatures
        write_varint(&mut body, self.partial_tx.signatures.len() as u64);
        for ps in &self.partial_tx.signatures {
            let indexed = desc_hashes
                .iter()
                .enumerate()
                .filter(|(d_idx, h)| *d_idx < 256 && *h == &ps.addr_hash)
                .find_map(|(d_idx, _)| {
                    self.partial_tx.multisig_descriptors[d_idx]
                        .pubkeys
                        .iter()
                        .position(|dpk| dpk == &ps.pubkey)
                        .filter(|&k_idx| k_idx < 256)
                        .map(|k_idx| (d_idx as u8, k_idx as u8))
                });
            if let Some((d_idx, k_idx)) = indexed {
                body.push(0x01);
                body.push(d_idx);
                body.push(k_idx);
                body.extend_from_slice(&ps.sig);
            } else {
                body.push(0x00);
                body.extend_from_slice(&ps.addr_hash);
                body.extend_from_slice(&ps.pubkey);
                body.extend_from_slice(&ps.sig);
            }
        }

        Ok(wrap_payload(b'p', body))
    }

    fn decode_body(body: &[u8]) -> Result<Self, MultisigQrError> {
        let mut r = Reader::new(body);
        let ver = r.read_u8()?;
        if ver != XSLMS_VERSION {
            return Err(MultisigQrError::UnsupportedVersion(ver));
        }
        let network = network_from_wire(r.read_u8()?)?;

        // 1. Multisig descriptors (minimum wire size per descriptor: 2 + PK_LEN bytes)
        const MIN_DESC_BYTES: usize = 2 + PK_LEN;
        let desc_count = r.read_varint_usize(MAX_TX_IO)?;
        let max_possible_descs = r.remaining() / MIN_DESC_BYTES;
        if desc_count > max_possible_descs {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let mut multisig_descriptors = Vec::with_capacity(desc_count.min(max_possible_descs));
        let mut desc_hashes = Vec::with_capacity(desc_count.min(max_possible_descs));
        for _ in 0..desc_count {
            let threshold = r.read_u8()?;
            let num_keys = r.read_u8()? as usize;
            if num_keys == 0 || num_keys > MAX_MULTISIG_COSIGNERS {
                return Err(MultisigQrError::InvalidParams(format!(
                    "descriptor key count {num_keys} out of range 1..={MAX_MULTISIG_COSIGNERS}"
                )));
            }
            let max_possible_keys = r.remaining() / PK_LEN;
            if num_keys > max_possible_keys {
                return Err(MultisigQrError::UnexpectedEof);
            }
            let mut pubkeys = Vec::with_capacity(num_keys.min(max_possible_keys));
            for _ in 0..num_keys {
                pubkeys.push(r.read_array::<PK_LEN>()?);
            }
            let desc = WireMultisigDescriptor { threshold, pubkeys };
            let h = desc.addr_hash()?;
            multisig_descriptors.push(desc);
            desc_hashes.push(h);
        }

        // 2. Spent inputs (minimum wire size per input: 38 bytes)
        const MIN_INPUT_BYTES: usize = 38;
        let input_count = r.read_varint_usize(MAX_TX_IO)?;
        let max_possible_inputs = r.remaining() / MIN_INPUT_BYTES;
        if input_count > max_possible_inputs {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let mut spent_inputs = Vec::with_capacity(input_count.min(max_possible_inputs));
        for _ in 0..input_count {
            let height = r.read_varint()?;
            let tx_index = r.read_varint_usize(u32::MAX as usize)? as u32;
            let out_index = r.read_varint_usize(u32::MAX as usize)? as u32;
            let txid = r.read_array::<32>()?;
            let flags = r.read_u8()?;
            if (flags & 0x3f) != 0 {
                return Err(MultisigQrError::Format(format!(
                    "reserved bits set in input flags 0x{flags:02x}"
                )));
            }
            let is_coinbase = (flags & 0x80) != 0;
            let uses_desc_ref = (flags & 0x40) != 0;
            let (addr_version, addr_hash) = if uses_desc_ref {
                let idx = r.read_u8()? as usize;
                let h = *desc_hashes.get(idx).ok_or_else(|| {
                    MultisigQrError::InvalidParams(format!("input descriptor ref {idx} out of bounds"))
                })?;
                (ADDR_VERSION_MULTISIG_SQISIGN_L1, h)
            } else {
                let v = r.read_u8()?;
                let h = r.read_array::<32>()?;
                (v, h)
            };
            let amount = r.read_varint()?;
            spent_inputs.push(WirePartialInput {
                outpoint: WireOutPoint {
                    height,
                    tx_index,
                    out_index,
                },
                utxo: WireUtxo {
                    txid,
                    output: WireOutput {
                        addr_version,
                        addr_hash,
                        amount,
                    },
                    is_coinbase,
                },
            });
        }

        // 3. Outputs (minimum wire size per output: 3 bytes)
        const MIN_OUTPUT_BYTES: usize = 3;
        let output_count = r.read_varint_usize(MAX_STANDARD_TX_OUTPUTS)?;
        let max_possible_outputs = r.remaining() / MIN_OUTPUT_BYTES;
        if output_count > max_possible_outputs {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let mut outputs = Vec::with_capacity(output_count.min(max_possible_outputs));
        for _ in 0..output_count {
            let mode = r.read_u8()?;
            let (addr_version, addr_hash) = match mode {
                0x00 => {
                    let v = r.read_u8()?;
                    let h = r.read_array::<32>()?;
                    (v, h)
                }
                0x01 => {
                    let idx = r.read_u8()? as usize;
                    let h = *desc_hashes.get(idx).ok_or_else(|| {
                        MultisigQrError::InvalidParams(format!(
                            "output descriptor ref {idx} out of bounds"
                        ))
                    })?;
                    (ADDR_VERSION_MULTISIG_SQISIGN_L1, h)
                }
                other => {
                    return Err(MultisigQrError::Format(format!(
                        "unknown output address mode 0x{other:02x}"
                    )));
                }
            };
            let amount = r.read_varint()?;
            outputs.push(WireOutput {
                addr_version,
                addr_hash,
                amount,
            });
        }

        // 4. Signatures (minimum wire size per signature: mode 0x01 = 3 + SIG_LEN bytes)
        const MIN_SIG_BYTES: usize = 3 + SIG_LEN;
        let max_sigs = MAX_TX_IO.saturating_mul(MAX_MULTISIG_COSIGNERS);
        let sig_count = r.read_varint_usize(max_sigs)?;
        let max_possible_sigs = r.remaining() / MIN_SIG_BYTES;
        if sig_count > max_possible_sigs {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let mut signatures = Vec::with_capacity(sig_count.min(max_possible_sigs));
        for _ in 0..sig_count {
            let mode = r.read_u8()?;
            let (addr_hash, pubkey, sig) = match mode {
                0x00 => {
                    let ah = r.read_array::<32>()?;
                    let pk = r.read_array::<PK_LEN>()?;
                    let sig = r.read_array::<SIG_LEN>()?;
                    (ah, pk, sig)
                }
                0x01 => {
                    let d_idx = r.read_u8()? as usize;
                    let k_idx = r.read_u8()? as usize;
                    let sig = r.read_array::<SIG_LEN>()?;
                    let ah = *desc_hashes.get(d_idx).ok_or_else(|| {
                        MultisigQrError::InvalidParams(format!(
                            "signature descriptor ref {d_idx} out of bounds"
                        ))
                    })?;
                    let pk = *multisig_descriptors[d_idx]
                        .pubkeys
                        .get(k_idx)
                        .ok_or_else(|| {
                            MultisigQrError::InvalidParams(format!(
                                "signature pubkey ref {k_idx} out of bounds"
                            ))
                        })?;
                    (ah, pk, sig)
                }
                other => {
                    return Err(MultisigQrError::Format(format!(
                        "unknown signature mode 0x{other:02x}"
                    )));
                }
            };
            signatures.push(WirePartialSig {
                addr_hash,
                pubkey,
                sig,
            });
        }

        r.ensure_eof()?;
        Ok(Self {
            network,
            partial_tx: WirePartialTx {
                spent_inputs,
                outputs,
                multisig_descriptors,
                signatures,
            },
        })
    }
}

impl MultisigQrMessage {
    pub fn encode(&self) -> Result<String, MultisigQrError> {
        match self {
            Self::Invite(m) => m.encode(),
            Self::Response(m) => m.encode(),
            Self::FinalVault(m) => m.encode(),
            Self::KeyShare(m) => m.encode(),
            Self::CosignRequest(m) => m.encode(),
        }
    }

    /// Strictly decode an `xslms1:<type>:<base64url>` payload, enforcing per-type size caps
    /// before base64 decoding, verifying the trailing 8-byte BLAKE3 integrity tag in constant
    /// time, and rejecting padding, whitespace, non-canonical trailing bits, or trailing bytes.
    pub fn decode(raw: &str) -> Result<Self, MultisigQrError> {
        if raw.len() > MAX_XSLMS_PAYLOAD_CHARS {
            return Err(MultisigQrError::InvalidParams(format!(
                "xslms1 payload length {} exceeds max {MAX_XSLMS_PAYLOAD_CHARS}",
                raw.len()
            )));
        }
        let mut parts = raw.splitn(3, ':');
        let prefix = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing prefix".into()))?;
        let kind = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing message type".into()))?;
        let b64 = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing base64url payload".into()))?;

        if !prefix.eq_ignore_ascii_case(XSLMS_PREFIX) {
            return Err(MultisigQrError::Format(format!(
                "expected '{XSLMS_PREFIX}:' prefix"
            )));
        }
        if kind.len() != 1 {
            return Err(MultisigQrError::Format(format!(
                "invalid message type {kind:?}"
            )));
        }
        let type_byte = kind.as_bytes()[0].to_ascii_lowercase();
        let max_chars = match type_byte {
            b'i' => MAX_XSLMS_INVITE_CHARS,
            b'r' => MAX_XSLMS_RESPONSE_CHARS,
            b'v' => MAX_XSLMS_FINAL_VAULT_CHARS,
            b'k' => MAX_XSLMS_KEY_SHARE_CHARS,
            b'p' => MAX_XSLMS_COSIGN_CHARS,
            _ => {
                return Err(MultisigQrError::Format(format!(
                    "unknown message type '{}'",
                    type_byte as char
                )));
            }
        };
        if raw.len() > max_chars {
            return Err(MultisigQrError::InvalidParams(format!(
                "xslms1:{} payload length {} exceeds max {max_chars}",
                type_byte as char,
                raw.len()
            )));
        }

        let decoded = base64url_decode_strict(b64)?;
        if decoded.len() < INTEGRITY_TAG_LEN + 1 {
            return Err(MultisigQrError::UnexpectedEof);
        }
        let split = decoded.len() - INTEGRITY_TAG_LEN;
        let body = &decoded[..split];
        let tag = &decoded[split..];
        let expected_tag = compute_integrity_tag(type_byte, body);
        if !ct_eq_8(tag, &expected_tag) {
            return Err(MultisigQrError::IntegrityTagMismatch);
        }

        match type_byte {
            b'i' => Ok(Self::Invite(PairingInvite::decode_body(body)?)),
            b'r' => Ok(Self::Response(PairingResponse::decode_body(body)?)),
            b'v' => Ok(Self::FinalVault(FinalVaultPayload::decode_body(body)?)),
            b'k' => Ok(Self::KeyShare(KeySharePayload::decode_body(body)?)),
            b'p' => Ok(Self::CosignRequest(CosignRequestWirePayload::decode_body(
                body,
            )?)),
            _ => unreachable!(),
        }
    }
}

fn ct_eq_8(a: &[u8], b: &[u8; 8]) -> bool {
    if a.len() != 8 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..8 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Chunked Animated QR Framing (`xslms1:c:<id4hex>:<seq>/<total>:<chunk>`)
// ---------------------------------------------------------------------------

/// Compute the 2-byte transfer identifier for a chunked animated QR payload.
pub fn chunked_qr_transfer_id(inner_payload: &str) -> [u8; 2] {
    let h = blake3_domain(CHUNK_ID_DOMAIN, inner_payload.as_bytes());
    [h[0], h[1]]
}

/// Split an oversized `xslms1:` ASCII payload into animated QR frames
/// (`xslms1:c:<id4hex>:<seq>/<total>:<chunk>`).
pub fn encode_chunked_qr(
    inner_payload: &str,
    max_chunk_chars: usize,
) -> Result<Vec<String>, MultisigQrError> {
    if inner_payload.len() > MAX_QR_ASSEMBLED_BYTES {
        return Err(MultisigQrError::InvalidParams(format!(
            "chunked QR payload size {} exceeds max {MAX_QR_ASSEMBLED_BYTES} bytes",
            inner_payload.len()
        )));
    }
    let chunk_cap = max_chunk_chars.clamp(64, MAX_QR_CHUNK_BYTES);
    if inner_payload.len() <= chunk_cap {
        return Ok(vec![inner_payload.to_string()]);
    }
    if !inner_payload.is_ascii() {
        return Err(MultisigQrError::Format(
            "chunked QR inner payload must be ASCII".into(),
        ));
    }
    let id = chunked_qr_transfer_id(inner_payload);
    let id_hex = hex::encode(id);
    let bytes = inner_payload.as_bytes();
    let total = bytes.len().div_ceil(chunk_cap);
    if total > MAX_QR_CHUNKS {
        return Err(MultisigQrError::InvalidParams(format!(
            "payload requires {total} QR chunks, exceeding max {MAX_QR_CHUNKS}"
        )));
    }
    let mut frames = Vec::with_capacity(total);
    for (i, chunk) in bytes.chunks(chunk_cap).enumerate() {
        let chunk_str = std::str::from_utf8(chunk)
            .map_err(|_| MultisigQrError::Format("non-UTF8 chunk".into()))?;
        frames.push(format!(
            "{XSLMS_PREFIX}:c:{id_hex}:{}/{total}:{chunk_str}",
            i + 1
        ));
    }
    Ok(frames)
}

/// Encode an `xslms1:` payload into either a single static QR frame (when
/// `<= MAX_SINGLE_QR_CHARS`) or animated `xslms1:c:` frames of `DEFAULT_QR_CHUNK_CHARS`.
pub fn encode_qr_frames(inner_payload: &str) -> Result<Vec<String>, MultisigQrError> {
    if inner_payload.len() <= MAX_SINGLE_QR_CHARS {
        Ok(vec![inner_payload.to_string()])
    } else {
        encode_chunked_qr(inner_payload, DEFAULT_QR_CHUNK_CHARS)
    }
}

/// Progress snapshot returned by [`ChunkedQrAssembler::feed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedQrProgress {
    pub transfer_id: [u8; 2],
    pub received: usize,
    pub total: usize,
    pub completed: Option<String>,
}

/// Stateful reassembler for `xslms1:c:<id4hex>:<seq>/<total>:<chunk>` animated QR frames.
#[derive(Debug, Default, Clone)]
pub struct ChunkedQrAssembler {
    transfer_id: Option<[u8; 2]>,
    total: usize,
    total_bytes: usize,
    chunks: Vec<Option<String>>,
}

impl ChunkedQrAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.transfer_id = None;
        self.total = 0;
        self.total_bytes = 0;
        self.chunks.clear();
    }

    pub fn progress(&self) -> Option<(usize, usize)> {
        if self.total == 0 {
            return None;
        }
        let got = self.chunks.iter().filter(|c| c.is_some()).count();
        Some((got, self.total))
    }

    /// Returns `true` if `raw` begins with the case-insensitive chunked QR prefix `xslms1:c:`.
    pub fn is_chunk_frame(raw: &str) -> bool {
        raw.trim()
            .as_bytes()
            .get(..9)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"xslms1:c:"))
    }

    /// Ingest one scanned `xslms1:c:` frame, returning progress and `completed = Some(payload)`
    /// once all chunks have been collected and verified against `<id4hex>`.
    pub fn feed(&mut self, raw: &str) -> Result<ChunkedQrProgress, MultisigQrError> {
        let trimmed = raw.trim();
        if trimmed.len() > MAX_QR_CHUNK_BYTES + 64 {
            return Err(MultisigQrError::InvalidParams(format!(
                "QR chunk frame size {} exceeds max {} bytes",
                trimmed.len(),
                MAX_QR_CHUNK_BYTES + 64
            )));
        }
        let mut parts = trimmed.splitn(5, ':');
        let prefix = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing chunk prefix".into()))?;
        let kind = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing chunk type".into()))?;
        let id_str = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing chunk transfer id".into()))?;
        let seq_total = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing chunk seq/total".into()))?;
        let data = parts
            .next()
            .ok_or_else(|| MultisigQrError::Format("missing chunk data".into()))?;

        if !prefix.eq_ignore_ascii_case(XSLMS_PREFIX) || !kind.eq_ignore_ascii_case("c") {
            return Err(MultisigQrError::Format(
                "expected 'xslms1:c:' chunk prefix".into(),
            ));
        }
        if id_str.len() != 4 {
            return Err(MultisigQrError::Format(
                "chunk transfer id must be 4 hex chars".into(),
            ));
        }
        let id_bytes = hex::decode(id_str)
            .map_err(|_| MultisigQrError::Format("invalid hex chunk transfer id".into()))?;
        let transfer_id: [u8; 2] = id_bytes
            .try_into()
            .map_err(|_| MultisigQrError::Format("chunk transfer id must be 2 bytes".into()))?;
        let (seq_str, total_str) = seq_total
            .split_once('/')
            .ok_or_else(|| MultisigQrError::Format("expected '<seq>/<total>'".into()))?;
        let seq: usize = seq_str
            .parse()
            .map_err(|_| MultisigQrError::Format("invalid chunk seq".into()))?;
        let total: usize = total_str
            .parse()
            .map_err(|_| MultisigQrError::Format("invalid chunk total".into()))?;
        if total == 0 || total > MAX_QR_CHUNKS || seq == 0 || seq > total {
            return Err(MultisigQrError::InvalidParams(format!(
                "invalid chunk {seq}/{total} (max {MAX_QR_CHUNKS})"
            )));
        }
        if data.is_empty() || !data.is_ascii() {
            return Err(MultisigQrError::Format(
                "chunk data must be non-empty ASCII".into(),
            ));
        }
        if data.len() > MAX_QR_CHUNK_BYTES {
            return Err(MultisigQrError::InvalidParams(format!(
                "QR chunk data size {} exceeds max {MAX_QR_CHUNK_BYTES} bytes",
                data.len()
            )));
        }

        let is_new_transfer = self.transfer_id != Some(transfer_id) || self.total != total;
        let prev_total = if is_new_transfer { 0 } else { self.total_bytes };
        let prev_slot_len = if is_new_transfer {
            0
        } else {
            self.chunks[seq - 1].as_ref().map_or(0, String::len)
        };
        let next_total = prev_total
            .saturating_sub(prev_slot_len)
            .saturating_add(data.len());
        if next_total > MAX_QR_ASSEMBLED_BYTES {
            return Err(MultisigQrError::InvalidParams(format!(
                "assembled QR payload size {next_total} exceeds max {MAX_QR_ASSEMBLED_BYTES} bytes"
            )));
        }

        if is_new_transfer {
            self.transfer_id = Some(transfer_id);
            self.total = total;
            self.total_bytes = 0;
            self.chunks = vec![None; total];
        }
        self.chunks[seq - 1] = Some(data.to_string());
        self.total_bytes = next_total;
        let received = self.chunks.iter().filter(|c| c.is_some()).count();
        if received < total {
            return Ok(ChunkedQrProgress {
                transfer_id,
                received,
                total,
                completed: None,
            });
        }

        let mut assembled = String::with_capacity(self.total_bytes);
        for s in self.chunks.iter().flatten() {
            assembled.push_str(s);
        }
        let expected_id = chunked_qr_transfer_id(&assembled);
        self.reset();
        if expected_id != transfer_id {
            return Err(MultisigQrError::IntegrityTagMismatch);
        }
        Ok(ChunkedQrProgress {
            transfer_id,
            received: total,
            total,
            completed: Some(assembled),
        })
    }
}

/// Compact LAN handoff pointer (`xslms1:l:<16-hex-session>@<rfc1918-ip>:<port>`).
/// Recognized cleanly so Web/browser clients display an actionable notice to switch to
/// animated QR mode (`xslms1:c:`) instead of showing a raw parse error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanHandoffPointer {
    pub session_id: [u8; 8],
    pub ip: Ipv4Addr,
    pub port: u16,
}

impl LanHandoffPointer {
    pub fn is_handoff_qr(raw: &str) -> bool {
        raw.trim()
            .as_bytes()
            .get(..9)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"xslms1:l:"))
    }

    pub fn encode(&self) -> Result<String, MultisigQrError> {
        if self.session_id == [0u8; 8] {
            return Err(MultisigQrError::InvalidParams(
                "LAN handoff session_id must be non-zero".into(),
            ));
        }
        if !is_rfc1918_ipv4(self.ip) {
            return Err(MultisigQrError::InvalidCallbackUrl(
                "LAN handoff IP must be a private RFC 1918 IPv4 address".into(),
            ));
        }
        if self.port < 1024 {
            return Err(MultisigQrError::InvalidCallbackUrl(
                "LAN handoff port must be >= 1024".into(),
            ));
        }
        Ok(format!(
            "{XSLMS_PREFIX}:l:{}@{}:{}",
            hex::encode(self.session_id),
            self.ip,
            self.port
        ))
    }

    pub fn decode(raw: &str) -> Result<Self, MultisigQrError> {
        let trimmed = raw.trim();
        if trimmed.len() > MAX_LAN_HANDOFF_CHARS {
            return Err(MultisigQrError::InvalidParams(format!(
                "LAN handoff QR length {} exceeds max {MAX_LAN_HANDOFF_CHARS}",
                trimmed.len()
            )));
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err(MultisigQrError::Format(
                "LAN handoff QR must not contain whitespace".into(),
            ));
        }
        if !Self::is_handoff_qr(trimmed) {
            return Err(MultisigQrError::Format(
                "expected 'xslms1:l:' LAN handoff prefix".into(),
            ));
        }
        let body = &trimmed[9..];
        let (sess_hex, host_port) = body.split_once('@').ok_or_else(|| {
            MultisigQrError::Format("expected '<session_hex>@<ip>:<port>'".into())
        })?;
        if sess_hex.len() != 16 {
            return Err(MultisigQrError::Format(
                "LAN handoff session_id must be 16 hex chars".into(),
            ));
        }
        let sess_vec = hex::decode(sess_hex)
            .map_err(|_| MultisigQrError::Format("invalid hex session_id".into()))?;
        let session_id: [u8; 8] = sess_vec
            .try_into()
            .map_err(|_| MultisigQrError::Format("session_id must be 8 bytes".into()))?;
        if session_id == [0u8; 8] {
            return Err(MultisigQrError::InvalidParams(
                "LAN handoff session_id must be non-zero".into(),
            ));
        }
        let (ip_str, port_str) = host_port
            .split_once(':')
            .ok_or_else(|| MultisigQrError::InvalidCallbackUrl("missing ':port'".into()))?;
        let ip: Ipv4Addr = ip_str
            .parse()
            .map_err(|_| MultisigQrError::InvalidCallbackUrl("invalid IPv4 address".into()))?;
        if !is_rfc1918_ipv4(ip) {
            return Err(MultisigQrError::InvalidCallbackUrl(
                "LAN handoff IP must be a private RFC 1918 IPv4 address".into(),
            ));
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| MultisigQrError::InvalidCallbackUrl("invalid port".into()))?;
        if port < 1024 {
            return Err(MultisigQrError::InvalidCallbackUrl(
                "LAN handoff port must be >= 1024".into(),
            ));
        }
        if format!("{ip}:{port}") != host_port {
            return Err(MultisigQrError::InvalidCallbackUrl(
                "non-canonical LAN handoff IPv4/port".into(),
            ));
        }
        Ok(Self {
            session_id,
            ip,
            port,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_pk(seed: u8) -> [u8; PK_LEN] {
        let mut pk = [seed; PK_LEN];
        pk[0] = seed;
        pk
    }

    #[test]
    fn strict_base64url_roundtrip_and_non_canonical_rejections() {
        for len in 0..=48 {
            let data: Vec<u8> = (0..len).map(|i| (i * 29 + 7) as u8).collect();
            let enc = base64url_encode(&data);
            assert!(!enc.contains('='));
            assert_eq!(base64url_decode_strict(&enc).unwrap(), data);
        }
        assert!(base64url_decode_strict("AA==").is_err());
        assert!(base64url_decode_strict("A B").is_err());
        assert!(base64url_decode_strict("A").is_err());
        assert_eq!(base64url_decode_strict("AA").unwrap(), vec![0u8]);
        assert!(base64url_decode_strict("AB").is_err());
        assert_eq!(base64url_decode_strict("AAA").unwrap(), vec![0u8, 0u8]);
        assert!(base64url_decode_strict("AAB").is_err());
    }

    #[test]
    fn callback_url_and_lan_handoff_enforce_strict_rfc1918() {
        assert!(validate_callback_url("").is_ok());
        assert!(validate_callback_url("http://192.168.1.42:49152/pair").is_ok());
        assert!(validate_callback_url("http://10.0.0.5:1024/pair").is_ok());
        assert!(validate_callback_url("http://172.16.0.1:65535/pair").is_ok());
        assert!(validate_callback_url("http://127.0.0.1:8080/pair").is_err());
        assert!(validate_callback_url("http://8.8.8.8:8080/pair").is_err());
        assert!(validate_callback_url("http://192.168.1.42:80/pair").is_err());
        assert!(validate_callback_url("https://192.168.1.42:8080/pair").is_err());
        assert!(validate_callback_url("http://192.168.01.42:8080/pair").is_err());

        let ptr = LanHandoffPointer {
            session_id: [1, 2, 3, 4, 5, 6, 7, 8],
            ip: Ipv4Addr::new(192, 168, 1, 99),
            port: 18334,
        };
        let encoded = ptr.encode().unwrap();
        assert_eq!(classify_xslms_qr(&encoded), Some(MultisigQrKind::LanHandoff));
        assert_eq!(LanHandoffPointer::decode(&encoded).unwrap(), ptr);
        assert!(LanHandoffPointer::decode("xslms1:l:0102030405060708@8.8.8.8:18334").is_err());
        assert!(LanHandoffPointer::decode("xslms1:l:0102030405060708@192.168.1.99:80").is_err());
    }

    #[test]
    fn binary_messages_roundtrip_and_detect_single_bit_tamper() {
        let session = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        let pk1 = fake_pk(0x11);
        let pk2 = fake_pk(0x22);
        let pk3 = fake_pk(0x33);

        let invite = PairingInvite {
            network: Network::Mainnet,
            session_id: session,
            threshold: 2,
            total_keys: 3,
            vault_name: "Savings Vault".into(),
            initiator_role: CosignerRole::Desktop,
            initiator_label: "Workstation".into(),
            initiator_pubkey: pk1,
            callback_url: None,
            account: 0,
            pool_size: 20,
        };
        let i_qr = invite.encode().unwrap();
        assert_eq!(classify_xslms_qr(&i_qr), Some(MultisigQrKind::Invite));
        assert_eq!(
            MultisigQrMessage::decode(&i_qr).unwrap(),
            MultisigQrMessage::Invite(invite.clone())
        );
        // Case-insensitive prefix/type accepted.
        let i_upper = format!("XSLMS1:I:{}", &i_qr["xslms1:i:".len()..]);
        assert_eq!(
            MultisigQrMessage::decode(&i_upper).unwrap(),
            MultisigQrMessage::Invite(invite)
        );

        let resp = PairingResponse {
            version: XSLMS_VERSION_POP_V3,
            network: Network::Mainnet,
            session_id: session,
            cosigner_role: CosignerRole::Phone,
            cosigner_label: "Mobile".into(),
            cosigner_pubkey: pk2,
            pop_sig: [0xaa; SIG_LEN],
            extra_pubkeys: vec![fake_pk(0x23), fake_pk(0x24)],
        };
        let r_qr = resp.encode().unwrap();
        assert_eq!(classify_xslms_qr(&r_qr), Some(MultisigQrKind::Response));
        assert_eq!(
            MultisigQrMessage::decode(&r_qr).unwrap(),
            MultisigQrMessage::Response(resp)
        );

        let ks = KeySharePayload {
            version: XSLMS_VERSION_KEY_SHARE_V2,
            network: Network::Mainnet,
            cosigner_role: CosignerRole::Phone,
            cosigner_label: "Phone".into(),
            cosigner_pubkey: pk2,
            pop_sig: [0xbb; SIG_LEN],
        };
        let k_qr = ks.encode().unwrap();
        assert_eq!(classify_xslms_qr(&k_qr), Some(MultisigQrKind::KeyShare));
        assert_eq!(
            MultisigQrMessage::decode(&k_qr).unwrap(),
            MultisigQrMessage::KeyShare(ks)
        );

        let vault = FinalVaultPayload::new_with_account(
            Network::Mainnet,
            session,
            2,
            "Family Vault".into(),
            0,
            vec![
                VaultCosignerEntry {
                    role: CosignerRole::Phone,
                    label: "Phone".into(),
                    pubkey: pk2,
                    extra_pubkeys: vec![fake_pk(0x2a)],
                    backup_reserve: Vec::new(),
                },
                VaultCosignerEntry {
                    role: CosignerRole::Desktop,
                    label: "Desktop".into(),
                    pubkey: pk1,
                    extra_pubkeys: vec![fake_pk(0x1a)],
                    backup_reserve: Vec::new(),
                },
                VaultCosignerEntry {
                    role: CosignerRole::OfflineBackup,
                    label: "Paper Backup".into(),
                    pubkey: pk3,
                    extra_pubkeys: vec![fake_pk(0x3a)],
                    backup_reserve: vec![fake_pk(0x3b), fake_pk(0x3c)],
                },
            ],
        )
        .unwrap();
        // Verify strict ascending pubkey sort happened automatically.
        assert_eq!(vault.cosigners[0].pubkey, pk1);
        assert_eq!(vault.cosigners[1].pubkey, pk2);
        assert_eq!(vault.cosigners[2].pubkey, pk3);
        assert_eq!(vault.security_code().unwrap().len(), 9);
        assert!(vault.bech32m_address().unwrap().starts_with("xsl1z"));

        let v_qr = vault.encode().unwrap();
        assert_eq!(classify_xslms_qr(&v_qr), Some(MultisigQrKind::FinalVault));
        assert_eq!(
            MultisigQrMessage::decode(&v_qr).unwrap(),
            MultisigQrMessage::FinalVault(vault.clone())
        );

        // Compact vault strips backup_reserve while keeping identical address & security code.
        let compact = vault.compact_without_backup_reserve();
        assert_eq!(compact.security_code().unwrap(), vault.security_code().unwrap());
        assert_eq!(compact.bech32m_address().unwrap(), vault.bech32m_address().unwrap());
        assert!(compact.cosigners.iter().all(|c| c.backup_reserve.is_empty()));

        // Single-character tamper in payload MUST fail integrity tag check.
        let mut tampered = v_qr.into_bytes();
        let mid = tampered.len() / 2;
        tampered[mid] = if tampered[mid] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            MultisigQrMessage::decode(std::str::from_utf8(&tampered).unwrap()).unwrap_err(),
            MultisigQrError::IntegrityTagMismatch
        );
    }

    #[test]
    fn cosign_request_wire_roundtrip_and_compression() {
        let pk1 = fake_pk(0x11);
        let pk2 = fake_pk(0x22);
        let pk3 = fake_pk(0x33);
        let desc = WireMultisigDescriptor {
            threshold: 2,
            pubkeys: vec![pk1, pk2, pk3],
        };
        let vault_hash = desc.addr_hash().unwrap();
        let ptx = WirePartialTx {
            spent_inputs: vec![WirePartialInput {
                outpoint: WireOutPoint {
                    height: 12_345,
                    tx_index: 1,
                    out_index: 0,
                },
                utxo: WireUtxo {
                    txid: [0xab; 32],
                    output: WireOutput {
                        addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                        addr_hash: vault_hash,
                        amount: 500_000_000,
                    },
                    is_coinbase: false,
                },
            }],
            outputs: vec![
                WireOutput {
                    addr_version: 1,
                    addr_hash: [0xcd; 32],
                    amount: 100_000_000,
                },
                WireOutput {
                    addr_version: ADDR_VERSION_MULTISIG_SQISIGN_L1,
                    addr_hash: vault_hash,
                    amount: 399_999_000,
                },
            ],
            multisig_descriptors: vec![desc],
            signatures: vec![WirePartialSig {
                addr_hash: vault_hash,
                pubkey: pk1,
                sig: [0xef; SIG_LEN],
            }],
        };
        let payload = CosignRequestWirePayload {
            network: Network::Mainnet,
            partial_tx: ptx,
        };
        let qr = payload.encode().unwrap();
        assert_eq!(classify_xslms_qr(&qr), Some(MultisigQrKind::CosignRequest));
        assert!(qr.len() < 800, "expected compact xslms1:p: QR, got {}", qr.len());
        assert_eq!(
            MultisigQrMessage::decode(&qr).unwrap(),
            MultisigQrMessage::CosignRequest(payload)
        );
    }

    #[test]
    fn chunked_qr_reassembles_out_of_order_and_rejects_tamper_and_oversized() {
        let large_payload = format!("xslms1:v:{}", "A".repeat(1_500));
        let frames = encode_qr_frames(&large_payload).unwrap();
        assert!(frames.len() >= 4);
        assert!(frames.iter().all(|f| ChunkedQrAssembler::is_chunk_frame(f)));

        // Out-of-order + duplicate feeding reassembles identically.
        let mut asm = ChunkedQrAssembler::new();
        let last = frames.last().unwrap();
        let p1 = asm.feed(last).unwrap();
        assert_eq!(p1.received, 1);
        assert_eq!(p1.completed, None);
        // Duplicate frame does not double-count.
        let p_dup = asm.feed(last).unwrap();
        assert_eq!(p_dup.received, 1);
        let mut completed = None;
        for f in &frames[..frames.len() - 1] {
            let p = asm.feed(f).unwrap();
            if p.completed.is_some() {
                completed = p.completed;
            }
        }
        assert_eq!(completed.as_deref(), Some(large_payload.as_str()));

        // Tampering chunk data fails 2-byte transfer ID verification on final assembly.
        let mut bad_frames = frames.clone();
        bad_frames[0] = bad_frames[0].replacen("AAA", "BBB", 1);
        let mut asm2 = ChunkedQrAssembler::new();
        let mut saw_err = false;
        for f in &bad_frames {
            if let Err(MultisigQrError::IntegrityTagMismatch) = asm2.feed(f) {
                saw_err = true;
            }
        }
        assert!(saw_err, "tampered chunk must fail integrity check");

        // Oversized total chunks rejected.
        let mut asm3 = ChunkedQrAssembler::new();
        assert!(asm3.feed("xslms1:c:dead:1/9999:abc").is_err());
    }

    /// `W1-P1-15`: `PairingResponse` preserves wire version across v1, v2 (including pool_size == 1),
    /// and v3, rejects untrimmed labels, and `sanitize_label` always yields a valid trimmed label.
    #[test]
    fn pairing_response_preserves_wire_version_v1_v2_v3_and_enforces_trimmed_labels() {
        let session = [0xaa; 8];
        let pk = fake_pk(0x42);

        for (ver, extras) in [
            (XSLMS_VERSION, Vec::new()),
            (XSLMS_VERSION_POOL, Vec::new()),
            (XSLMS_VERSION_POOL, vec![fake_pk(0x43)]),
            (XSLMS_VERSION_POP_V3, Vec::new()),
            (XSLMS_VERSION_POP_V3, vec![fake_pk(0x44)]),
        ] {
            let resp = PairingResponse {
                version: ver,
                network: Network::Mainnet,
                session_id: session,
                cosigner_role: CosignerRole::Phone,
                cosigner_label: "Signer".into(),
                cosigner_pubkey: pk,
                pop_sig: [0x55; SIG_LEN],
                extra_pubkeys: extras,
            };
            let qr = resp.encode().unwrap();
            let decoded = match MultisigQrMessage::decode(&qr).unwrap() {
                MultisigQrMessage::Response(r) => r,
                other => panic!("expected Response, got {other:?}"),
            };
            assert_eq!(decoded.version, ver);
            assert_eq!(decoded, resp);
        }

        // v1 with extra_pubkeys MUST be rejected.
        let bad_v1 = PairingResponse {
            version: XSLMS_VERSION,
            network: Network::Mainnet,
            session_id: session,
            cosigner_role: CosignerRole::Phone,
            cosigner_label: "Signer".into(),
            cosigner_pubkey: pk,
            pop_sig: [0x55; SIG_LEN],
            extra_pubkeys: vec![fake_pk(0x45)],
        };
        assert!(bad_v1.validate_structure().is_err());

        // Untrimmed labels rejected by `validate_label`.
        assert!(validate_label(" Leading").is_err());
        assert!(validate_label("Trailing ").is_err());
        assert!(validate_label(" Both ").is_err());
        assert!(validate_label("Valid Label").is_ok());

        // `sanitize_label` strips control bytes and trims even when truncating on a space.
        let ctrl_padded = "\x01  Phone A \x7f ";
        let cleaned = sanitize_label(ctrl_padded);
        assert_eq!(cleaned, "Phone A");
        assert!(validate_label(&cleaned).is_ok());

        let boundary_space = format!("{} tail", "a".repeat(MAX_LABEL_BYTES - 1));
        let cleaned_trunc = sanitize_label(&boundary_space);
        assert_eq!(cleaned_trunc, "a".repeat(MAX_LABEL_BYTES - 1));
        assert!(validate_label(&cleaned_trunc).is_ok());
    }

    /// `W1-P1-15`: crafted `xslms1:p:` headers declaring huge counts with short bodies MUST
    /// fail fast with `UnexpectedEof` without pre-allocating multi-megabyte buffers.
    #[test]
    fn cosign_request_decode_caps_allocations_on_crafted_huge_counts() {
        // Case 1: 0 descs, 0 inputs, 0 outputs, huge sig_count = 16_384 (max_sigs) with 0 trailing bytes.
        let mut body_sigs = vec![XSLMS_VERSION, network_to_wire(Network::Mainnet), 0, 0, 0];
        write_varint(&mut body_sigs, (MAX_TX_IO * MAX_MULTISIG_COSIGNERS) as u64);
        let qr_sigs = wrap_payload(b'p', body_sigs);
        assert_eq!(
            MultisigQrMessage::decode(&qr_sigs).unwrap_err(),
            MultisigQrError::UnexpectedEof
        );

        // Case 2: huge desc_count = MAX_TX_IO with empty remainder.
        let mut body_descs = vec![XSLMS_VERSION, network_to_wire(Network::Mainnet)];
        write_varint(&mut body_descs, MAX_TX_IO as u64);
        let qr_descs = wrap_payload(b'p', body_descs);
        assert_eq!(
            MultisigQrMessage::decode(&qr_descs).unwrap_err(),
            MultisigQrError::UnexpectedEof
        );

        // Case 3: 0 descs, huge input_count = MAX_TX_IO with empty remainder.
        let mut body_inputs = vec![XSLMS_VERSION, network_to_wire(Network::Mainnet), 0];
        write_varint(&mut body_inputs, MAX_TX_IO as u64);
        let qr_inputs = wrap_payload(b'p', body_inputs);
        assert_eq!(
            MultisigQrMessage::decode(&qr_inputs).unwrap_err(),
            MultisigQrError::UnexpectedEof
        );

        // Case 4: 0 descs, 0 inputs, huge output_count = MAX_STANDARD_TX_OUTPUTS with empty remainder.
        let mut body_outputs = vec![XSLMS_VERSION, network_to_wire(Network::Mainnet), 0, 0];
        write_varint(&mut body_outputs, MAX_STANDARD_TX_OUTPUTS as u64);
        let qr_outputs = wrap_payload(b'p', body_outputs);
        assert_eq!(
            MultisigQrMessage::decode(&qr_outputs).unwrap_err(),
            MultisigQrError::UnexpectedEof
        );
    }
}
