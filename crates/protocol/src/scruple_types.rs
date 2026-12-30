//! Pure-Rust Scruple (`XSL` / `℈`) DTOs, offline token/URL/nullifier helpers,
//! and Web Worker RPC protocol shared across `nostrblue-scruple`, `nostrblue-scruple-wasm`,
//! `nostrblue-wallets-ui`, and root UI components.
//!
//! Zero post-quantum crypto dependencies (`scruple-cash-core`, `sqisign-rs`,
//! `sqisign-verify`, `fips204`, `scruple-cash-zk`) live here so Web WASM main
//! bundles and Play Store builds pay zero bytes for Scruple cryptographic engines.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};

/// 32-byte BLAKE3 hash / secret / commitment / federation ID.
pub type Hash32 = [u8; 32];

/// Default Scruple mainnet federation gateway URL ("The Nostr Mint").
pub const DEFAULT_FEDERATION_URL: &str = "https://scruple.grownostr.org";
/// Display name for the default Scruple mainnet federation.
pub const DEFAULT_FEDERATION_NAME: &str = "The Nostr Mint";
/// Default Scruple mainnet Electrum HTTP JSON-RPC URL.
pub const DEFAULT_ELECTRUM_URL: &str = "https://electrum.scruple.money";
/// Default Scruple mainnet Block Explorer base URL.
pub const DEFAULT_EXPLORER_URL: &str = "https://explorer.scruple.money";
/// Mainnet coinbase maturity in blocks.
pub const MAINNET_COINBASE_MATURITY: u64 = 24;
/// Deterministic SQIsign HD account for SIP-0002 user P2PK / Nostr tip lock keys.
pub const USER_LOCK_SQISIGN_ACCOUNT: u32 = 2;
/// Minimum Scruple L1 UTXO / recipient dust floor in grains (`0.00005 XSL`).
pub const L1_DUST_FLOOR_GRAINS: u64 = 5_000;
/// Minimum L1 relay fee rate in grains per byte.
pub const MIN_RELAY_FEE_PER_BYTE: u64 = 1;
/// Number of grains in `1 XSL` (`10^8`).
pub const GRAINS_PER_SCRUPLE: u64 = 100_000_000;
/// Maximum input notes in a single SIP-0002 STARK swap/melt proof.
pub const MAX_SWAP_INPUTS: usize = 4;
/// SQIsign Round-3 Level 1 public key byte length.
pub const PK_LEN: usize = 83;
/// Default BIP-39 gap limit for SIP-0002 privacy-preserving `/v1/restore` scans.
pub const DEFAULT_RESTORE_GAP_LIMIT: u32 = 200;
/// Scruple L1 maximum block size in bytes (`1 MB`).
pub const MAX_BLOCK_SIZE_BYTES: usize = 1_000_000;
/// Quiet-mempool threshold (`500 KB` = half a block).
pub const QUIET_MEMPOOL_BYTES: usize = MAX_BLOCK_SIZE_BYTES / 2;
/// Maximum automatic preset multiplier above minimum relay fee.
pub const MAX_AUTO_FEE_MULTIPLIER: u64 = 100;
/// Absolute high-fee warning threshold (`0.01 XSL = 1,000,000 grains`).
pub const HIGH_FEE_ABSOLUTE_GRAINS: u64 = GRAINS_PER_SCRUPLE / 100;

const TOKEN_PREFIX: &str = "scashA";
const TOKEN_VERSION_V1: u8 = 0x01;
const TOKEN_CHECKSUM_LEN: usize = 4;
const MAX_URL_LEN: usize = 256;
const MAX_MEMO_LEN: usize = 256;
const MAX_LOCK_DESC_LEN: usize = 512;
const MAX_TOKEN_NOTES: usize = 256;
const MAX_TREE_LEAVES: u32 = 1 << 28;
const MAX_NOTE_AMOUNT: u64 = 1 << 62;
const NOTE_FLAG_HAS_LOCK_DESCRIPTOR: u8 = 0x01;
const LOCK_TAG_P2PK: u8 = 0x01;
const LOCK_TAG_HTLC: u8 = 0x02;
const P2PK_LOCK_WIRE_LEN: usize = 1 + PK_LEN + 8 + PK_LEN;
const HTLC_LOCK_WIRE_LEN: usize = 1 + 32 + PK_LEN + 8 + PK_LEN;
const MAX_GATEWAY_URL_LEN: usize = 256;

const DOMAIN_TOKEN: &[u8] = b"scruple-ecash-token-v1";
const DOMAIN_NOTE_ID: &[u8] = b"scruple-ecash-noteid-v1";
const DOMAIN_COMMITMENT: &[u8] = b"scruple-ecash-cm-v1";
const DOMAIN_NULLIFIER: &[u8] = b"scruple-ecash-nf-v1";
const DOMAIN_P2PK: &[u8] = b"scruple-ecash-p2pk-v1";
const DOMAIN_HTLC: &[u8] = b"scruple-ecash-htlc-v1";
const BEARER_LOCK_HASH: Hash32 = [0u8; 32];

// ============================================================================
// Core Wire Enums (matching scruple-cash-core serde schemas)
// ============================================================================

/// Scruple L1 network identifier (`mainnet`, `testnet`, `devnet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    Mainnet,
    Testnet,
    Devnet,
}

impl Network {
    /// Canonical BIP-350 Bech32m human-readable prefix (`"xsl"`, `"txsl"`, `"dxsl"`).
    pub const fn hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "xsl",
            Self::Testnet => "txsl",
            Self::Devnet => "dxsl",
        }
    }
}

/// Operational status of a federation (`ACTIVE` or `MIGRATING` during guardian rotation grace).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FederationStatus {
    Active,
    Migrating,
}

/// Lifecycle state of an L1 -> eCash mint quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MintQuoteState {
    Unpaid,
    SeenMempool,
    Paid,
    Issued,
    Expired,
    DoubleSpendDetected,
}

/// Melt withdrawal speed (`batched` or `immediate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeltSpeed {
    Batched,
    Immediate,
}

/// Normative SIP-0002 v1.1 confirmation-atomic melt state machine (§6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MeltState {
    Unpaid,
    Pending,
    AwaitingRefill,
    Broadcast,
    Confirmed,
    Refunded,
    Expired,
}

// ============================================================================
// Structured Error Type (Serializable across Worker IPC)
// ============================================================================

pub type ScrupleResult<T> = Result<T, ScrupleError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrupleError {
    Transport(String),
    CorsBlocked {
        url: String,
        detail: String,
    },
    Api {
        status: u16,
        code: u32,
        detail: String,
    },
    MintAuthFailed(String),
    LegacyUnboundQuote(String),
    InvalidFederation(String),
    UnknownFederation(String),
    InvalidAttestation(String),
    InvalidSubtree(String),
    InsufficientFunds {
        available: u64,
        required: u64,
    },
    DustOutput {
        amount: u64,
        dust_floor: u64,
    },
    SoftBalanceCapExceeded {
        current: u64,
        incoming: u64,
        cap: u64,
    },
    Crypto(String),
    Htlc(String),
    Storage(String),
    Prover(String),
    Electrum {
        method: String,
        code: Option<i64>,
        message: String,
    },
    NetworkMismatch {
        expected: String,
        actual: String,
    },
    InvalidArgument(String),
    InvalidResponse(String),
    /// Post-WAL network timeout, 5xx, or dropped response where funds are locked in
    /// `PendingSend` / `PendingOutgoing` and the server may have committed the operation.
    /// Callers MUST NOT auto-retry (Payment Coordinator Safety Invariant #3).
    OutcomeAmbiguous {
        detail: String,
        recovery_ref: Option<String>,
    },
}

impl ScrupleError {
    pub fn is_ambiguous(&self) -> bool {
        matches!(self, Self::OutcomeAmbiguous { .. })
    }
}

impl fmt::Display for ScrupleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(msg) => write!(f, "network transport error: {msg}"),
            Self::CorsBlocked { url, detail } => {
                write!(f, "browser CORS blocked request to {url}: {detail}")
            }
            Self::Api {
                status,
                code,
                detail,
            } => write!(f, "federation API error (HTTP {status}, code {code}): {detail}"),
            Self::MintAuthFailed(msg) => {
                write!(f, "mint claim authentication failed (code 1007): {msg}")
            }
            Self::LegacyUnboundQuote(msg) => write!(
                f,
                "legacy unbound mint quote cannot be claimed with SQIsign signature: {msg}"
            ),
            Self::InvalidFederation(msg) => write!(f, "invalid federation metadata: {msg}"),
            Self::UnknownFederation(msg) => write!(f, "unknown federation: {msg}"),
            Self::InvalidAttestation(msg) => {
                write!(f, "invalid ML-DSA-65 guardian attestation: {msg}")
            }
            Self::InvalidSubtree(msg) => write!(f, "invalid Merkle subtree proof: {msg}"),
            Self::InsufficientFunds {
                available,
                required,
            } => write!(
                f,
                "insufficient funds: available {available} grains, required {required} grains"
            ),
            Self::DustOutput { amount, dust_floor } => write!(
                f,
                "amount {amount} grains is below dust floor ({dust_floor} grains)"
            ),
            Self::SoftBalanceCapExceeded {
                current,
                incoming,
                cap,
            } => write!(
                f,
                "federation soft balance cap exceeded ({current} + {incoming} > {cap} grains)"
            ),
            Self::Crypto(msg) => write!(f, "cryptographic error: {msg}"),
            Self::Htlc(msg) => write!(f, "HTLC error: {msg}"),
            Self::Storage(msg) => write!(f, "encrypted storage error: {msg}"),
            Self::Prover(msg) => write!(f, "STARK prover error: {msg}"),
            Self::Electrum {
                method, message, ..
            } => write!(f, "electrum RPC error ({method}): {message}"),
            Self::NetworkMismatch { expected, actual } => {
                write!(f, "network mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::InvalidResponse(msg) => write!(f, "invalid response: {msg}"),
            Self::OutcomeAmbiguous { detail, .. } => {
                write!(f, "ambiguous post-submit outcome (do NOT auto-retry): {detail}")
            }
        }
    }
}

impl std::error::Error for ScrupleError {}

// ============================================================================
// Pure URL / SSRF / Electrum Validation Helpers
// ============================================================================

/// Policy controlling which non-HTTPS schemes are permitted during URL validation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayUrlPolicy {
    /// Allow `http://*.onion` (only when a SOCKS5/Tor proxy is active).
    pub allow_onion_http: bool,
    /// Allow plaintext `http://localhost` / `http://127.0.0.1` / `http://[::1]` (tests/devnet only).
    pub allow_loopback_http: bool,
}

impl GatewayUrlPolicy {
    pub const fn strict_mainnet(allow_onion_http: bool) -> Self {
        Self {
            allow_onion_http,
            allow_loopback_http: false,
        }
    }
}

/// Returns `true` if `ip` is NOT globally routable (loopback, RFC1918, CGNAT, link-local,
/// ULA, unspecified, multicast, documentation, benchmarking, or IPv4-mapped non-public).
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_non_public_ipv6(v6),
    }
}

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_unspecified()
        || o[0] == 0
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 240
}

fn is_non_public_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_non_public_ipv4(mapped);
    }
    #[allow(deprecated)]
    if let Some(compat) = v6.to_ipv4() {
        return is_non_public_ipv4(compat);
    }
    let segs = v6.segments();
    let is_nat64 = (segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001);
    let is_6to4_non_public = segs[0] == 0x2002 && {
        let embedded = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
        );
        is_non_public_ipv4(embedded)
    };
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;

    v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] & 0xffc0) == 0xfec0
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
        || is_nat64
        || is_6to4_non_public
        || is_teredo
}

/// Strictly validate and canonicalize a federation gateway URL against RFC 3986 and SSRF rules.
pub fn validate_untrusted_gateway_url(raw: &str, policy: GatewayUrlPolicy) -> ScrupleResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_GATEWAY_URL_LEN {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL is empty or exceeds maximum length".into(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b >= 0x7f || b == b'\\' || b == b'?' || b == b'#')
    {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL contains disallowed characters, query, or fragment".into(),
        ));
    }

    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| ScrupleError::InvalidArgument("gateway URL missing scheme".into()))?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" {
        return Err(ScrupleError::InvalidArgument(format!(
            "unsupported gateway URL scheme '{scheme_lower}'"
        )));
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL missing host".into(),
        ));
    }
    if authority.contains('@') {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL must not contain userinfo credentials".into(),
        ));
    }

    let (raw_host, port_opt): (&str, Option<u16>) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']').ok_or_else(|| {
            ScrupleError::InvalidArgument("unclosed IPv6 literal in gateway URL".into())
        })?;
        let ipv6_str = &after_open[..close];
        let trailing = &after_open[close + 1..];
        let port = if trailing.is_empty() {
            None
        } else if let Some(p) = trailing.strip_prefix(':') {
            let parsed = p
                .parse::<u16>()
                .map_err(|_| ScrupleError::InvalidArgument("invalid port in gateway URL".into()))?;
            if parsed == 0 {
                return Err(ScrupleError::InvalidArgument("port 0 is not allowed".into()));
            }
            Some(parsed)
        } else {
            return Err(ScrupleError::InvalidArgument(
                "malformed IPv6 authority in gateway URL".into(),
            ));
        };
        (ipv6_str, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(ScrupleError::InvalidArgument(
                "unbracketed IPv6 address in gateway URL".into(),
            ));
        }
        let parsed = p
            .parse::<u16>()
            .map_err(|_| ScrupleError::InvalidArgument("invalid port in gateway URL".into()))?;
        if parsed == 0 {
            return Err(ScrupleError::InvalidArgument("port 0 is not allowed".into()));
        }
        (h, Some(parsed))
    } else {
        (authority, None)
    };

    let host_lower = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return Err(ScrupleError::InvalidArgument("empty gateway host".into()));
    }

    let is_onion = host_lower.ends_with(".onion") && host_lower.len() > ".onion".len();
    let is_loopback_name = host_lower == "localhost" || host_lower.ends_with(".localhost");

    let canonical_host = if let Ok(v6) = host_lower.parse::<Ipv6Addr>() {
        if v6.is_loopback() {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "loopback gateway IPv6 address is not permitted on mainnet".into(),
                ));
            }
        } else if is_non_public_ipv6(v6) {
            return Err(ScrupleError::InvalidArgument(
                "non-public IPv6 gateway host rejected (SSRF protection)".into(),
            ));
        }
        format!("[{v6}]")
    } else if let Ok(v4) = host_lower.parse::<Ipv4Addr>() {
        if v4.is_loopback() {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "loopback gateway IPv4 address is not permitted on mainnet".into(),
                ));
            }
        } else if is_non_public_ipv4(v4) {
            return Err(ScrupleError::InvalidArgument(
                "non-public IPv4 gateway host rejected (SSRF protection)".into(),
            ));
        }
        v4.to_string()
    } else {
        if !host_lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            || host_lower.contains("..")
            || host_lower.starts_with('-')
            || host_lower.ends_with('-')
        {
            return Err(ScrupleError::InvalidArgument(
                "invalid hostname characters in gateway URL".into(),
            ));
        }
        if is_loopback_name {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "localhost gateway is not permitted on mainnet".into(),
                ));
            }
        } else {
            if !host_lower.contains('.') {
                return Err(ScrupleError::InvalidArgument(
                    "single-label gateway hostname rejected".into(),
                ));
            }
            if host_lower.ends_with(".local")
                || host_lower.ends_with(".internal")
                || host_lower.ends_with(".home.arpa")
                || host_lower.ends_with(".lan")
                || host_lower.ends_with(".corp")
            {
                return Err(ScrupleError::InvalidArgument(
                    "private/internal domain gateway host rejected (SSRF protection)".into(),
                ));
            }
        }
        host_lower.clone()
    };

    if scheme_lower == "http" {
        let allowed_onion = is_onion && policy.allow_onion_http;
        let allowed_loopback = policy.allow_loopback_http
            && (is_loopback_name
                || host_lower.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
                || host_lower.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()));
        if !allowed_onion && !allowed_loopback {
            return Err(ScrupleError::InvalidArgument(
                "gateway URL must use https:// (or http://*.onion when Tor proxy is active)"
                    .into(),
            ));
        }
    }

    let canonical_path = canonicalize_path(raw_path)?;

    let default_port = if scheme_lower == "https" { 443 } else { 80 };
    let port_suffix = match port_opt {
        Some(p) if p != default_port => format!(":{p}"),
        _ => String::new(),
    };

    Ok(format!("{scheme_lower}://{canonical_host}{port_suffix}{canonical_path}"))
}

fn canonicalize_path(raw_path: &str) -> ScrupleResult<String> {
    if raw_path.is_empty() || raw_path == "/" {
        return Ok(String::new());
    }
    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    let mut normalized = String::with_capacity(raw_path.len());
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(ScrupleError::InvalidArgument(
                    "malformed percent-encoding in gateway URL path".into(),
                ));
            }
            let hi = (bytes[i + 1] as char).to_digit(16).unwrap_or(0);
            let lo = (bytes[i + 2] as char).to_digit(16).unwrap_or(0);
            let val = ((hi << 4) | lo) as u8;
            if val == b'/' || val == b'\\' || val == 0 {
                return Err(ScrupleError::InvalidArgument(
                    "encoded path separator rejected in gateway URL".into(),
                ));
            }
            if val.is_ascii_alphanumeric() || matches!(val, b'-' | b'.' | b'_' | b'~') {
                normalized.push(val as char);
            } else {
                normalized.push('%');
                normalized.push((bytes[i + 1] as char).to_ascii_uppercase());
                normalized.push((bytes[i + 2] as char).to_ascii_uppercase());
            }
            i += 3;
        } else {
            normalized.push(bytes[i] as char);
            i += 1;
        }
    }

    let mut clean_segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return Err(ScrupleError::InvalidArgument(
                "dot-segment path traversal rejected in gateway URL".into(),
            ));
        }
        clean_segments.push(seg);
    }
    if clean_segments.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("/{}", clean_segments.join("/")))
    }
}

/// Convenience wrapper for canonicalizing trusted/configured guardian URLs.
pub fn canonicalize_guardian_url(
    raw: &str,
    allow_onion_http: bool,
    allow_loopback: bool,
) -> Option<String> {
    validate_untrusted_gateway_url(
        raw,
        GatewayUrlPolicy {
            allow_onion_http,
            allow_loopback_http: allow_loopback,
        },
    )
    .ok()
}

/// Extract the clean display host (e.g. `"scruple.grownostr.org"`) from a gateway URL.
pub fn clean_host_label(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// Validate a `scruple-electrum` HTTP JSON-RPC endpoint URL (permits loopback + `.onion`).
pub fn validate_electrum_url(url: &str, _network: Network) -> ScrupleResult<String> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "Electrum URL cannot be empty".into(),
        ));
    }
    let policy = GatewayUrlPolicy {
        allow_loopback_http: true,
        allow_onion_http: true,
    };
    validate_untrusted_gateway_url(trimmed, policy)
}

// ============================================================================
// Pure BLAKE3 Nullifier, Genesis Hash, and Offline TokenV1 Decoder/Encoder
// ============================================================================

fn blake3_domain(domain: &[u8], data: &[u8]) -> Hash32 {
    let mut h = blake3::Hasher::new();
    h.update(domain);
    h.update(data);
    *h.finalize().as_bytes()
}

/// Compute SIP-0002 note nullifier:
/// `BLAKE3("scruple-ecash-nf-v1" || fed_id || u32_le(tree_id) || cm || secret)`.
pub fn compute_nullifier(fed_id: &Hash32, tree_id: u32, cm: &Hash32, secret: &Hash32) -> Hash32 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_NULLIFIER);
    hasher.update(fed_id);
    hasher.update(&tree_id.to_le_bytes());
    hasher.update(cm);
    hasher.update(secret);
    *hasher.finalize().as_bytes()
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Deterministic genesis block hash (`BLAKE3("scruple-header-v1", header_85_bytes)`) for
/// Scruple Mainnet, Testnet, and Devnet — matching consensus `genesis_block` bit-for-bit.
pub fn expected_genesis_hash(network: Network) -> Hash32 {
    const BLOCK_VERSION: u8 = 1;
    const BLOCK_HEADER_BYTES: usize = 85;
    const ADDR_VERSION_SQISIGN_L1: u8 = 1;

    let (seed, timestamp, initial_target_bits): (&[u8], u64, u32) = match network {
        Network::Mainnet => (b"scruple-mainnet-genesis-v1", 1_796_421_600, 0x1e0f_ffff),
        Network::Testnet => (b"scruple-testnet-genesis-v1", 1_796_256_000, 0x1f0f_ffff),
        Network::Devnet => (b"scruple-devnet-genesis-v1", 1_796_256_000, 0x200f_ffff),
    };
    let mut commit_data = Vec::with_capacity(seed.len() + 8);
    commit_data.extend_from_slice(seed);
    commit_data.extend_from_slice(&timestamp.to_le_bytes());
    let commitment = blake3_domain(b"scruple-genesis-v1", &commit_data);

    // Canonical coinbase transaction bytes (identical for body and full tx on coinbase).
    let mut cb_bytes = Vec::with_capacity(64);
    cb_bytes.push(1); // coinbase flag
    write_varint(&mut cb_bytes, 0); // coinbase height 0
    write_varint(&mut cb_bytes, 1); // 1 output
    cb_bytes.push(ADDR_VERSION_SQISIGN_L1);
    cb_bytes.extend_from_slice(&commitment);
    write_varint(&mut cb_bytes, GRAINS_PER_SCRUPLE);

    let txid = blake3_domain(b"scruple-txid-v1", &cb_bytes);
    let wtxid = blake3_domain(b"scruple-wtxid-v1", &cb_bytes);
    let tx_root = blake3_domain(b"scruple-merkle-leaf", &txid);
    let wt_root = blake3_domain(b"scruple-merkle-leaf", &wtxid);
    let mut combined = [0u8; 64];
    combined[..32].copy_from_slice(&tx_root);
    combined[32..].copy_from_slice(&wt_root);
    let merkle_root = blake3_domain(b"scruple-block-root-v1", &combined);

    let mut header = [0u8; BLOCK_HEADER_BYTES];
    header[0] = BLOCK_VERSION;
    header[1..33].copy_from_slice(&commitment);
    header[33..65].copy_from_slice(&merkle_root);
    header[65..73].copy_from_slice(&timestamp.to_le_bytes());
    header[73..77].copy_from_slice(&initial_target_bits.to_le_bytes());
    header[77..85].copy_from_slice(&0u64.to_le_bytes());
    blake3_domain(b"scruple-header-v1", &header)
}

/// Decoded output extracted directly from raw canonical Scruple L1 transaction bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedScrupleL1Output {
    pub addr_version: u8,
    pub addr_hash: Hash32,
    pub amount: u64,
}

fn read_varint_slice(bytes: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = *bytes
            .get(*pos)
            .ok_or_else(|| "unexpected EOF reading Scruple varint".to_string())?;
        *pos += 1;
        if shift == 63 && b > 1 {
            return Err("Scruple varint overflow".to_string());
        }
        result |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            // Reject non-canonical (overlong) varint encodings so body bytes match canonical txid.
            if shift > 0 && b == 0 {
                return Err("non-canonical Scruple varint".to_string());
            }
            return Ok(result);
        }
        shift += 7;
    }
    Err("Scruple varint exceeds 10 bytes".to_string())
}

/// Decode a raw hex-encoded Scruple L1 transaction body and compute its canonical
/// non-malleable `txid = BLAKE3("scruple-txid-v1", body_bytes)` alongside all outputs.
///
/// Used by stateless Electrum verification (`services-api`) so JSON `outputs` can never
/// be forged independently of `txid`.
pub fn decode_scruple_l1_tx_body_and_txid(
    raw_hex: &str,
) -> Result<(Hash32, Vec<DecodedScrupleL1Output>), String> {
    const MAX_TX_IO: usize = 1_024;
    const MAX_TX_SIZE: usize = 100_000;

    let raw = hex::decode(raw_hex.trim())
        .map_err(|e| format!("invalid raw Scruple transaction hex: {e}"))?;
    if raw.is_empty() || raw.len() > MAX_TX_SIZE {
        return Err(format!("raw Scruple transaction size {} out of bounds", raw.len()));
    }
    let mut pos = 0usize;
    let flag = *raw.get(pos).ok_or("empty raw Scruple transaction")?;
    pos += 1;
    let is_coinbase = match flag {
        1 => {
            let _height = read_varint_slice(&raw, &mut pos)?;
            true
        }
        0 => {
            let in_len = usize::try_from(read_varint_slice(&raw, &mut pos)?)
                .map_err(|_| "Scruple tx input count overflow".to_string())?;
            if in_len > MAX_TX_IO {
                return Err(format!("Scruple tx input count {in_len} exceeds {MAX_TX_IO}"));
            }
            for _ in 0..in_len {
                let _height = read_varint_slice(&raw, &mut pos)?;
                let tx_idx = read_varint_slice(&raw, &mut pos)?;
                let out_idx = read_varint_slice(&raw, &mut pos)?;
                if tx_idx > u64::from(u32::MAX) || out_idx > u64::from(u32::MAX) {
                    return Err("Scruple tx outpoint index exceeds u32".to_string());
                }
            }
            false
        }
        _ => return Err(format!("invalid Scruple tx type flag {flag}")),
    };

    let out_len = usize::try_from(read_varint_slice(&raw, &mut pos)?)
        .map_err(|_| "Scruple tx output count overflow".to_string())?;
    if out_len > MAX_TX_IO {
        return Err(format!("Scruple tx output count {out_len} exceeds {MAX_TX_IO}"));
    }
    let mut outputs = Vec::with_capacity(out_len.min(64));
    for _ in 0..out_len {
        let addr_version = *raw
            .get(pos)
            .ok_or_else(|| "unexpected EOF reading output addr_version".to_string())?;
        pos += 1;
        let hash_end = pos
            .checked_add(32)
            .filter(|&e| e <= raw.len())
            .ok_or_else(|| "unexpected EOF reading output addr_hash".to_string())?;
        let mut addr_hash = [0u8; 32];
        addr_hash.copy_from_slice(&raw[pos..hash_end]);
        pos = hash_end;
        let amount = read_varint_slice(&raw, &mut pos)?;
        outputs.push(DecodedScrupleL1Output {
            addr_version,
            addr_hash,
            amount,
        });
    }
    let body_end = pos;
    if is_coinbase && body_end != raw.len() {
        return Err("trailing bytes in coinbase Scruple transaction".to_string());
    }
    let txid = blake3_domain(b"scruple-txid-v1", &raw[..body_end]);
    Ok((txid, outputs))
}

/// Parsed lock descriptor on a `CompactNote` (Bearer, P2PK, or HTLC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecodedLock {
    Bearer,
    P2pk {
        receiver_pk_hex: String,
        locktime: u64,
        refund_pk_hex: String,
        lock_hash_hex: String,
    },
    Htlc {
        htlc_digest_hex: String,
        receiver_pk_hex: String,
        locktime: u64,
        refund_pk_hex: String,
        lock_hash_hex: String,
    },
}

/// Offline-inspected note inside a `scashA...` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedScrupleNote {
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount_grains: u64,
    pub secret_hex: String,
    pub commitment_hex: String,
    pub nullifier_hex: String,
    pub lock_hash_hex: String,
    pub lock: DecodedLock,
}

/// Offline-inspected `scashA...` (`TokenV1`) payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedScrupleToken {
    pub version: u8,
    pub suite_id: u8,
    pub fed_id_hex: String,
    pub gateway_url: String,
    pub memo: String,
    pub total_grains: u64,
    pub notes: Vec<DecodedScrupleNote>,
}

/// Strip optional URI prefixes (`scruple://ecash/`, `scruple:ecash:`, `scash:`, etc.).
pub fn strip_token_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("scruple://ecash/")
        .or_else(|| trimmed.strip_prefix("scruple:ecash:"))
        .or_else(|| trimmed.strip_prefix("scruple:"))
        .or_else(|| trimmed.strip_prefix("ecash:"))
        .or_else(|| trimmed.strip_prefix("scash:"))
        .unwrap_or(trimmed)
}

struct StrictCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> StrictCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_u8(&mut self) -> ScrupleResult<u8> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| ScrupleError::InvalidArgument("unexpected EOF reading u8".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_exact(&mut self, len: usize) -> ScrupleResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| ScrupleError::InvalidArgument("length overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| ScrupleError::InvalidArgument("unexpected EOF".into()))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_array<const N: usize>(&mut self) -> ScrupleResult<[u8; N]> {
        let slice = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_varint(&mut self) -> ScrupleResult<u64> {
        let mut value: u64 = 0;
        let mut shift: u32 = 0;
        let mut bytes_read = 0usize;
        loop {
            let b = self.read_u8()?;
            bytes_read += 1;
            if bytes_read > 10 {
                return Err(ScrupleError::InvalidArgument(
                    "varint exceeds 10 bytes".into(),
                ));
            }
            if bytes_read == 10 && b > 1 {
                return Err(ScrupleError::InvalidArgument("varint u64 overflow".into()));
            }
            if bytes_read > 1 && b == 0 {
                return Err(ScrupleError::InvalidArgument(
                    "overlong non-canonical LEB128 varint".into(),
                ));
            }
            value |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn read_varint_usize(&mut self, max: usize) -> ScrupleResult<usize> {
        let v = self.read_varint()?;
        let n = usize::try_from(v)
            .map_err(|_| ScrupleError::InvalidArgument("varint exceeds usize".into()))?;
        if n > max {
            return Err(ScrupleError::InvalidArgument(format!(
                "varint {n} exceeds max {max}"
            )));
        }
        Ok(n)
    }

    fn read_varint_u32(&mut self, max: u32) -> ScrupleResult<u32> {
        let v = self.read_varint()?;
        let n = u32::try_from(v)
            .map_err(|_| ScrupleError::InvalidArgument("varint exceeds u32".into()))?;
        if n > max {
            return Err(ScrupleError::InvalidArgument(format!(
                "varint {n} exceeds max {max}"
            )));
        }
        Ok(n)
    }

    fn ensure_eof(&self) -> ScrupleResult<()> {
        if self.pos != self.buf.len() {
            return Err(ScrupleError::InvalidArgument(format!(
                "trailing {} bytes in TokenV1 payload",
                self.buf.len() - self.pos
            )));
        }
        Ok(())
    }
}

fn decode_lock_descriptor(raw: &[u8]) -> ScrupleResult<(DecodedLock, Hash32)> {
    let tag = *raw
        .first()
        .ok_or_else(|| ScrupleError::InvalidArgument("empty lock descriptor".into()))?;
    match tag {
        LOCK_TAG_P2PK => {
            if raw.len() != P2PK_LOCK_WIRE_LEN {
                return Err(ScrupleError::InvalidArgument(format!(
                    "invalid P2pkLock length {} (expected {P2PK_LOCK_WIRE_LEN})",
                    raw.len()
                )));
            }
            let receiver_pk = &raw[1..1 + PK_LEN];
            let locktime = u64::from_le_bytes(
                raw[1 + PK_LEN..1 + PK_LEN + 8]
                    .try_into()
                    .expect("8 bytes"),
            );
            let refund_pk = &raw[1 + PK_LEN + 8..];
            let mut h = blake3::Hasher::new();
            h.update(DOMAIN_P2PK);
            h.update(receiver_pk);
            h.update(&locktime.to_le_bytes());
            h.update(refund_pk);
            let lh = *h.finalize().as_bytes();
            Ok((
                DecodedLock::P2pk {
                    receiver_pk_hex: hex::encode(receiver_pk),
                    locktime,
                    refund_pk_hex: hex::encode(refund_pk),
                    lock_hash_hex: hex::encode(lh),
                },
                lh,
            ))
        }
        LOCK_TAG_HTLC => {
            if raw.len() != HTLC_LOCK_WIRE_LEN {
                return Err(ScrupleError::InvalidArgument(format!(
                    "invalid HtlcLock length {} (expected {HTLC_LOCK_WIRE_LEN})",
                    raw.len()
                )));
            }
            let htlc_digest = &raw[1..33];
            let receiver_pk = &raw[33..33 + PK_LEN];
            let locktime = u64::from_le_bytes(
                raw[33 + PK_LEN..33 + PK_LEN + 8]
                    .try_into()
                    .expect("8 bytes"),
            );
            let refund_pk = &raw[33 + PK_LEN + 8..];
            let mut h = blake3::Hasher::new();
            h.update(DOMAIN_HTLC);
            h.update(htlc_digest);
            h.update(receiver_pk);
            h.update(&locktime.to_le_bytes());
            h.update(refund_pk);
            let lh = *h.finalize().as_bytes();
            Ok((
                DecodedLock::Htlc {
                    htlc_digest_hex: hex::encode(htlc_digest),
                    receiver_pk_hex: hex::encode(receiver_pk),
                    locktime,
                    refund_pk_hex: hex::encode(refund_pk),
                    lock_hash_hex: hex::encode(lh),
                },
                lh,
            ))
        }
        other => Err(ScrupleError::InvalidArgument(format!(
            "unsupported lock descriptor tag 0x{other:02x}"
        ))),
    }
}

/// Strictly decode and inspect a `scashA...` token offline (verifying prefix,
/// unpadded base64url, trailing 4-byte BLAKE3 checksum, canonical LEB128 varints,
/// Bearer/P2PK/HTLC lock descriptors, and per-note commitments/nullifiers).
pub fn decode_token_offline(raw: &str) -> ScrupleResult<DecodedScrupleToken> {
    let stripped = strip_token_uri_prefix(raw);
    let encoded = stripped
        .strip_prefix(TOKEN_PREFIX)
        .ok_or_else(|| ScrupleError::InvalidArgument("token must start with 'scashA'".into()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|e| ScrupleError::InvalidArgument(format!("invalid base64url token: {e}")))?;
    if bytes.len() < TOKEN_CHECKSUM_LEN + 36 {
        return Err(ScrupleError::InvalidArgument(
            "token payload is too short".into(),
        ));
    }
    let (payload, checksum) = bytes.split_at(bytes.len() - TOKEN_CHECKSUM_LEN);
    let expected = blake3_domain(DOMAIN_TOKEN, payload);
    if checksum != &expected[..TOKEN_CHECKSUM_LEN] {
        return Err(ScrupleError::InvalidArgument(
            "token BLAKE3 checksum mismatch".into(),
        ));
    }

    let mut cur = StrictCursor::new(payload);
    let version = cur.read_u8()?;
    if version != TOKEN_VERSION_V1 {
        return Err(ScrupleError::InvalidArgument(format!(
            "unsupported TokenV1 version 0x{version:02x}"
        )));
    }
    let suite_id = cur.read_u8()?;
    if suite_id == 0 {
        return Err(ScrupleError::InvalidArgument(
            "invalid TokenV1 suite_id 0x00".into(),
        ));
    }
    let fed_id = cur.read_array::<32>()?;
    let url_len = cur.read_varint_usize(MAX_URL_LEN)?;
    let gateway_url = std::str::from_utf8(cur.read_exact(url_len)?)
        .map_err(|_| ScrupleError::InvalidArgument("gateway_url is not valid UTF-8".into()))?
        .to_string();
    let memo_len = cur.read_varint_usize(MAX_MEMO_LEN)?;
    let memo = std::str::from_utf8(cur.read_exact(memo_len)?)
        .map_err(|_| ScrupleError::InvalidArgument("memo is not valid UTF-8".into()))?
        .to_string();
    let note_count = cur.read_varint_usize(MAX_TOKEN_NOTES)?;
    if note_count == 0 {
        return Err(ScrupleError::InvalidArgument(
            "TokenV1 must contain at least 1 note".into(),
        ));
    }

    let mut total_grains = 0u64;
    let mut notes = Vec::with_capacity(note_count);
    for _ in 0..note_count {
        let tree_id = cur.read_varint_u32(u32::MAX)?;
        let leaf_index = cur.read_varint_u32(MAX_TREE_LEAVES - 1)?;
        let amount = cur.read_varint()?;
        if amount == 0 || amount >= MAX_NOTE_AMOUNT {
            return Err(ScrupleError::InvalidArgument(format!(
                "note amount {amount} out of valid SIP-0002 bounds"
            )));
        }
        let flags = cur.read_u8()?;
        if (flags & !NOTE_FLAG_HAS_LOCK_DESCRIPTOR) != 0 {
            return Err(ScrupleError::InvalidArgument(format!(
                "reserved CompactNote flag bits set: 0x{flags:02x}"
            )));
        }
        let secret = cur.read_array::<32>()?;
        let (lock, lock_hash) = if (flags & NOTE_FLAG_HAS_LOCK_DESCRIPTOR) != 0 {
            let lock_len = cur.read_varint_usize(MAX_LOCK_DESC_LEN)?;
            if lock_len == 0 {
                return Err(ScrupleError::InvalidArgument(
                    "has_lock_descriptor flag set with lock_len == 0".into(),
                ));
            }
            let raw_lock = cur.read_exact(lock_len)?;
            decode_lock_descriptor(raw_lock)?
        } else {
            (DecodedLock::Bearer, BEARER_LOCK_HASH)
        };

        total_grains = total_grains
            .checked_add(amount)
            .ok_or_else(|| ScrupleError::InvalidArgument("token amount overflow".into()))?;
        let note_id = blake3_domain(DOMAIN_NOTE_ID, &secret);
        let mut cm_h = blake3::Hasher::new();
        cm_h.update(DOMAIN_COMMITMENT);
        cm_h.update(&fed_id);
        cm_h.update(&tree_id.to_le_bytes());
        cm_h.update(&amount.to_le_bytes());
        cm_h.update(&lock_hash);
        cm_h.update(&note_id);
        let cm = *cm_h.finalize().as_bytes();
        let nf = compute_nullifier(&fed_id, tree_id, &cm, &secret);

        notes.push(DecodedScrupleNote {
            tree_id,
            leaf_index,
            amount_grains: amount,
            secret_hex: hex::encode(secret),
            commitment_hex: hex::encode(cm),
            nullifier_hex: hex::encode(nf),
            lock_hash_hex: hex::encode(lock_hash),
            lock,
        });
    }
    cur.ensure_eof()?;

    Ok(DecodedScrupleToken {
        version,
        suite_id,
        fed_id_hex: hex::encode(fed_id),
        gateway_url,
        memo,
        total_grains,
        notes,
    })
}

/// Pure-Rust wire encoder for a `P2pkLock` descriptor (`175` bytes).
pub fn encode_p2pk_lock_bytes(
    receiver_pk: &[u8; PK_LEN],
    locktime: u64,
    refund_pk: &[u8; PK_LEN],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(P2PK_LOCK_WIRE_LEN);
    out.push(LOCK_TAG_P2PK);
    out.extend_from_slice(receiver_pk);
    out.extend_from_slice(&locktime.to_le_bytes());
    out.extend_from_slice(refund_pk);
    out
}

/// Pure-Rust `TokenV1` (`scashA...`) compact note input for offline token construction & tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactNoteInput {
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount: u64,
    pub secret: Hash32,
    pub lock_desc: Option<Vec<u8>>,
}

/// Pure-Rust SIP-0002 `TokenV1` (`scashA...`) encoder matching `scruple_cash_core::TokenV1`.
pub fn encode_scash_token_v1(
    fed_id: Hash32,
    gateway_url: &str,
    memo: &str,
    notes: &[CompactNoteInput],
) -> ScrupleResult<String> {
    if notes.is_empty() || notes.len() > MAX_TOKEN_NOTES {
        return Err(ScrupleError::InvalidArgument(
            "TokenV1 note count out of range".into(),
        ));
    }
    let mut payload = Vec::with_capacity(64 + notes.len() * 64);
    payload.push(TOKEN_VERSION_V1);
    payload.push(1); // SUITE_PQ_STARK_BLAKE3
    payload.extend_from_slice(&fed_id);
    write_varint(&mut payload, gateway_url.len() as u64);
    payload.extend_from_slice(gateway_url.as_bytes());
    write_varint(&mut payload, memo.len() as u64);
    payload.extend_from_slice(memo.as_bytes());
    write_varint(&mut payload, notes.len() as u64);
    for n in notes {
        write_varint(&mut payload, u64::from(n.tree_id));
        write_varint(&mut payload, u64::from(n.leaf_index));
        write_varint(&mut payload, n.amount);
        let flags = if n.lock_desc.is_some() {
            NOTE_FLAG_HAS_LOCK_DESCRIPTOR
        } else {
            0
        };
        payload.push(flags);
        payload.extend_from_slice(&n.secret);
        if let Some(ref lock_bytes) = n.lock_desc {
            write_varint(&mut payload, lock_bytes.len() as u64);
            payload.extend_from_slice(lock_bytes);
        }
    }
    let checksum = blake3_domain(DOMAIN_TOKEN, &payload);
    payload.extend_from_slice(&checksum[..TOKEN_CHECKSUM_LEN]);
    Ok(format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(&payload)))
}

// ============================================================================
// Pure Fee & OutPoint Helpers
// ============================================================================

/// Returns `true` when `fee` is suspiciously high relative to the send: more than `5%` of
/// `amount` OR more than [`HIGH_FEE_ABSOLUTE_GRAINS`] (`0.01 XSL`).
pub fn is_high_fee(fee: u64, amount: u64) -> bool {
    if fee > HIGH_FEE_ABSOLUTE_GRAINS {
        return true;
    }
    (fee as u128) * 20 > amount as u128
}

/// Canonical Scruple L1 outpoint (`height`, `tx_index`, `out_index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutPoint {
    pub height: u64,
    pub tx_index: u32,
    pub out_index: u32,
}

/// Canonical string key `"height:tx_index:out_index"` for freezing/identifying UTXOs.
pub fn outpoint_key(op: &OutPoint) -> String {
    format!("{}:{}:{}", op.height, op.tx_index, op.out_index)
}

/// One bucket returned by `mempool.get_fee_histogram`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FeeHistogramEntry {
    pub fee_rate_per_byte: f64,
    pub bytes: u64,
}

/// Live L1 fee-rate presets in `grains/byte` (`Eco` / `Normal` / `Priority`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeRatePresets {
    pub min: u64,
    pub normal: u64,
    pub priority: u64,
    pub mempool_txs: usize,
    pub mempool_bytes: u64,
}

impl Default for FeeRatePresets {
    fn default() -> Self {
        let min = MIN_RELAY_FEE_PER_BYTE.max(1);
        Self {
            min,
            normal: (min.saturating_mul(2)).max(2),
            priority: (min.saturating_mul(5)).max(5),
            mempool_txs: 0,
            mempool_bytes: 0,
        }
    }
}

// ============================================================================
// Shared eCash & L1 On-Chain UI / Engine DTOs
// ============================================================================

/// Kind of user-facing eCash transaction history row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EcashTxKind {
    MintDeposit,
    Receive,
    SendBearer,
    SendTip,
    MeltWithdraw,
    TreeMigration,
    Consolidation,
    Reclaim,
    Restored,
}

/// Lifecycle status of a locally created outgoing bearer `scashA...` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutgoingTokenStatus {
    Unclaimed,
    Claimed,
    Reclaimed,
}

/// Lightweight persisted eCash activity log entry for `/scruplewallet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcashTxRecord {
    pub id: String,
    pub kind: EcashTxKind,
    pub fed_id_hex: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub timestamp: u64,
    #[serde(default)]
    pub memo: String,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub counterparty_pubkey: Option<String>,
}

/// Maximum sendable / withdrawable estimate accounting for STARK input limits & auto-consolidation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaxAmountQuote {
    pub max_grains: u64,
    pub estimated_fee_grains: u64,
    pub requires_consolidation: bool,
    pub consolidation_steps: usize,
}

/// Maximum sendable and withdrawable quotes per joined federation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedMaxQuotes {
    pub send_max: MaxAmountQuote,
    pub withdraw_batched_max: MaxAmountQuote,
    pub withdraw_immediate_max: MaxAmountQuote,
}

/// Summary of wallet balances & custody policy for one joined federation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationBalance {
    pub federation_id: String,
    pub network: Network,
    pub unspent_grains: u64,
    pub pending_send_grains: u64,
    pub pending_melt_grains: u64,
    pub soft_balance_cap_grains: u64,
    pub unspent_note_count: usize,
    pub retired_tree_note_count: usize,
    pub retired_tree_grains: u64,
    pub guardian_urls: Vec<String>,
    pub cors_proxy_url: Option<String>,
    pub swap_fee_grains: u64,
    pub status: FederationStatus,
    pub custody_threshold: u16,
    pub custody_guardians_total: u16,
    pub active_tree_id: u32,
    pub retired_tree_count: usize,
    pub earliest_retired_sunset_unix: Option<u64>,
    pub min_mint_grains: u64,
    pub max_mint_grains: u64,
    pub min_melt_grains: u64,
    pub max_melt_grains: u64,
    pub standard_confirmations: u64,
    pub needs_consolidation: bool,
    #[serde(default)]
    pub max_single_send_grains: u64,
}

/// Secret-free summary of a received/claimed eCash note returned to UI callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcashNote {
    pub id: String,
    pub fed_id_hex: String,
    pub tree_id: u32,
    pub leaf_index: u32,
    pub amount: u64,
}

/// Secret-free summary of a SIP-0002 L1 -> eCash deposit quote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MintQuote {
    pub quote_id: String,
    pub address: String,
    pub amount_grains: u64,
    pub credited_grains: u64,
    pub confirmations: u64,
    pub required_confirmations: u64,
    pub state: MintQuoteState,
    pub expiry_unix: u64,
    pub monitor_until_unix: u64,
    #[serde(default)]
    pub l1_txid: Option<String>,
}

/// Result of creating an outgoing `scashA...` bearer or P2PK token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendResult {
    pub token: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub fed_id_hex: String,
    pub request_id: String,
}

/// Structured result of receiving an incoming `scashA...` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiveOutcome {
    pub note: EcashNote,
    pub already_claimed_previously: bool,
    #[serde(default)]
    pub swap_fee_grains: u64,
    /// Aggregate freshly claimed grains across all chunks (never counts already-claimed notes).
    #[serde(default)]
    pub total_received_grains: u64,
    /// True if a multi-chunk token contained at least one already-claimed chunk alongside fresh chunks.
    #[serde(default)]
    pub partial_replay_detected: bool,
}

/// Optional Nostr tip metadata threaded into `receive_token*` so claiming a `kind:9322`
/// tip writes one authoritative Activity record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TipActivityContext {
    pub event_id: String,
    pub sender_pubkey: String,
    pub comment: String,
    pub created_at: u64,
}

/// Summary returned by `recover_pending` / `sync_all`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySummary {
    pub recovered_sends: Vec<SendResult>,
    pub recovered_mints: Vec<String>,
    #[serde(default)]
    pub recovered_mint_amounts: Vec<(String, u64)>,
    pub recovered_receives: Vec<String>,
    pub recovered_melts: Vec<String>,
    pub errors: Vec<String>,
    #[serde(default)]
    pub blocked_mint_failures: Vec<(String, String, ScrupleError)>,
}

/// Summary returned by `restore_ecash_federation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub federation_id: String,
    pub trees_scanned: Vec<u32>,
    pub total_hints_found: usize,
    pub unspent_notes_restored: usize,
    pub restored_balance_grains: u64,
    pub next_counters: BTreeMap<u32, u32>,
}

/// Encrypted B12 recovery snapshot for a minted P2PK tip awaiting Nostr relay publish.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredUnsentTipRecord {
    pub id: String,
    pub recipient_pubkey: String,
    pub fed_id: String,
    pub amount_grains: u64,
    #[serde(default)]
    pub comment: String,
    pub token: String,
    #[serde(default)]
    pub salt_hex: Option<String>,
    #[serde(default)]
    pub gateway_url: Option<String>,
    #[serde(default)]
    pub locktime: u64,
    #[serde(default)]
    pub anonymous: bool,
    pub created_at: u64,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub target_event_id: Option<String>,
    #[serde(default)]
    pub target_coordinate: Option<String>,
    #[serde(default)]
    pub target_kind: Option<u16>,
}

impl fmt::Debug for StoredUnsentTipRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredUnsentTipRecord")
            .field("id", &self.id)
            .field("recipient_pubkey", &self.recipient_pubkey)
            .field("amount_grains", &self.amount_grains)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Encrypted Merchant ScruplePay Store Connector record.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayMerchantConnectorRecord {
    pub base_url: String,
    pub store_id: String,
    pub api_key: String,
    #[serde(default)]
    pub store_name: Option<String>,
}

impl fmt::Debug for ScruplePayMerchantConnectorRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScruplePayMerchantConnectorRecord")
            .field("base_url", &self.base_url)
            .field("store_id", &self.store_id)
            .field("store_name", &self.store_name)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// Aggregated Scruple L1 wallet balance summary (in `grains`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1BalanceSummary {
    pub confirmed_mature_grains: u64,
    pub confirmed_immature_grains: u64,
    pub frozen_grains: u64,
    pub unconfirmed_outgoing_grains: u64,
    pub spendable_grains: u64,
    pub total_grains: u64,
    pub utxo_count: usize,
}

/// Fee estimation preview for an L1 send transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1FeeEstimate {
    pub fee_grains: u64,
    pub fee_rate_per_byte: u64,
    pub estimated_bytes: usize,
    pub input_count: usize,
    pub change_grains: u64,
    pub sendable_amount_grains: u64,
    #[serde(default)]
    pub dust_absorbed_grains: u64,
    #[serde(default)]
    pub skipped_utxo_count: usize,
}

/// Lifecycle state of a locally tracked outgoing L1 transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingTxStatus {
    #[default]
    Mempool,
    Confirmed,
    Replaced {
        by_txid: String,
    },
    DroppedReorg,
    AbandonedLocally,
}

impl PendingTxStatus {
    pub fn locks_inputs(&self) -> bool {
        matches!(self, Self::Mempool)
    }
}

/// Result of broadcasting an L1 on-chain transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnChainSendResult {
    pub txid: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub change_grains: u64,
    pub raw_tx_hex: String,
}

/// Unspent L1 output tracked by the wallet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendableUtxo {
    pub outpoint: OutPoint,
    pub txid: String,
    pub addr_version: u8,
    pub addr_hash_hex: String,
    pub hd_index: u32,
    pub amount_grains: u64,
    pub is_coinbase: bool,
    pub mature: bool,
    pub spent_in_mempool: bool,
}

/// Deduplicated L1 transaction history entry across all wallet addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressHistoryEntry {
    pub txid: String,
    pub height: Option<u64>,
    pub timestamp: Option<u64>,
    pub net_delta_grains: i64,
    pub fee_grains: Option<u64>,
    pub confirmed: bool,
}

/// Active 0-conf double-spend fraud proof reported by `scruple-electrum`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubleSpendProofSummary {
    pub outpoint: OutPoint,
    pub original_txid: String,
    pub conflicting_txid: Option<String>,
    pub raw_hex: Option<String>,
    #[serde(default)]
    pub affected_addresses: Vec<String>,
}

/// Record of a locally broadcast unconfirmed transaction eligible for FSS-RBF fee bump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingBroadcastTx {
    pub txid: String,
    pub raw_tx_hex: String,
    pub inputs: Vec<SpendableUtxo>,
    pub change_hd_index: Option<u32>,
    pub change_addr_hash_hex: Option<String>,
    pub fee_grains: u64,
    pub created_at_secs: u64,
    #[serde(default)]
    pub missing_mempool_syncs: u32,
    #[serde(default)]
    pub fast_fluff: bool,
    #[serde(default)]
    pub recipient_addresses: Vec<String>,
    #[serde(default)]
    pub status: PendingTxStatus,
}

/// Detailed L1 payment verification outcome (fails closed on 0-conf double-spend alerts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1PaymentVerification {
    pub txid: String,
    pub paid_grains: u64,
    pub confirmations: u32,
    pub confirmed: bool,
    pub double_spend_detected: bool,
    pub block_height: Option<u64>,
    pub spv_merkle_verified: bool,
}

/// Result of initiating a 1-click L1 On-Chain -> SIP-0002 eCash deposit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeDepositResult {
    pub fed_id_hex: String,
    pub quote_id: String,
    pub vault_address: String,
    pub l1_send: OnChainSendResult,
}

/// Result of initiating a 1-click SIP-0002 eCash -> L1 On-Chain withdrawal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeWithdrawResult {
    pub fed_id_hex: String,
    pub receive_address: String,
    pub receive_hd_index: u32,
    pub quote_id: String,
    pub melt_amount_grains: u64,
    pub fee_reserve_grains: u64,
    pub change_grains: u64,
    pub state: MeltState,
}

/// Role of a cosigner key inside a multisig vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CosignerRole {
    Desktop,
    Phone,
    OfflineBackup,
    Other,
}

/// UI summary of a saved M-of-N multisig vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultisigVaultSummary {
    pub id: String,
    pub name: String,
    pub threshold: u8,
    pub total_cosigners: usize,
    pub pool_size: u32,
    pub account: u32,
    pub bech32m_address: String,
    pub security_code: String,
    pub is_local_cosigner: bool,
    pub balance_grains: u64,
    pub utxo_count: usize,
    pub cosigner_labels: Vec<String>,
}

/// Single output inspection inside an offline `PartialTx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxOutputInspection {
    pub addr_version: u8,
    pub addr_hash_hex: String,
    pub address_bech32m: String,
    pub amount_grains: u64,
    pub is_vault_change: bool,
}

/// Per-address signature progress for a `PartialTx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxSigProgress {
    pub address_bech32m: String,
    pub addr_hash_hex: String,
    pub valid_sigs: usize,
    pub required_sigs: usize,
}

/// Complete human-auditable inspection result for an offline `PartialTx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialTxInspection {
    pub txid_hex: String,
    pub sighash_hex: String,
    pub estimated_bytes: usize,
    pub total_in_grains: u64,
    pub total_out_grains: u64,
    pub fee_grains: u64,
    pub high_fee_warning: bool,
    pub outputs: Vec<PartialTxOutputInspection>,
    pub sig_progress: Vec<PartialTxSigProgress>,
    pub is_ready_to_finalize: bool,
}

// ============================================================================
// Projected Engine Snapshot (Secret-Free UI State)
// ============================================================================

/// Secret-free snapshot of one pending L1 -> eCash deposit quote from the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMintQuoteSnapshot {
    pub fed_id: String,
    pub quote: MintQuote,
    pub created_at: u64,
}

/// Secret-free snapshot of one pending eCash -> L1 withdrawal quote from the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMeltSnapshot {
    pub quote_id: String,
    pub fed_id: String,
    pub target_address: String,
    pub amount_grains: u64,
    pub fee_reserve_grains: u64,
    pub state: MeltState,
    pub submitted: bool,
    pub l1_txid: Option<String>,
    pub created_at: u64,
}

/// Secret-free snapshot of one pending write-ahead send/migration/consolidation op.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSendSnapshot {
    pub request_id: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub memo: String,
    pub is_migration: bool,
    pub is_consolidation: bool,
}

/// Secret-free metadata snapshot of a locally created outgoing bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingTokenSnapshot {
    pub id: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub memo: String,
    pub created_at: u64,
    pub status: OutgoingTokenStatus,
}

/// Secret-free metadata snapshot of a persisted stranded Nostr Scruple Tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsentScrupleTipSnapshot {
    pub id: String,
    pub recipient_pubkey: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub comment: String,
    pub locktime: u64,
    pub created_at: u64,
    pub last_error: String,
    pub target_event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
}

/// Secret-free summary of the optional encrypted Merchant ScruplePay Connector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayMerchantSummary {
    pub base_url: String,
    pub store_id: String,
    pub store_name: Option<String>,
}

/// Complete secret-free projected UI snapshot emitted after every Scruple engine state change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleProjectedSnapshot {
    pub owner_pubkey: String,
    pub federations: Vec<FederationBalance>,
    pub ecash_history: Vec<EcashTxRecord>,
    pub pending_mint_quotes: Vec<PendingMintQuoteSnapshot>,
    pub pending_melts: Vec<PendingMeltSnapshot>,
    pub pending_sends: Vec<PendingSendSnapshot>,
    pub has_pending_receives: bool,
    pub outgoing_tokens: Vec<OutgoingTokenSnapshot>,
    pub max_quotes: BTreeMap<String, FedMaxQuotes>,
    pub l1_balance: L1BalanceSummary,
    pub current_l1_address: String,
    pub l1_utxos: Vec<SpendableUtxo>,
    pub l1_frozen_outpoints: Vec<String>,
    pub l1_pending_txs: Vec<PendingBroadcastTx>,
    pub l1_dsproofs: Vec<DoubleSpendProofSummary>,
    pub l1_network_dsproof_count: usize,
    pub l1_fee_presets: FeeRatePresets,
    pub l1_utxo_labels: BTreeMap<String, String>,
    pub l1_address_labels: BTreeMap<String, String>,
    pub l1_multisig_vaults: Vec<MultisigVaultSummary>,
    pub my_multisig_pubkey_hex: String,
    pub l1_chain_height: u64,
    pub l1_history: Vec<AddressHistoryEntry>,
    pub tip_sqisign_pk: String,
    pub all_tip_sqisign_pks: Vec<String>,
    pub unsent_tips: Vec<UnsentScrupleTipSnapshot>,
    pub scruplepay_connector: Option<ScruplePayMerchantSummary>,
    pub last_sync_secs: u64,
    pub ecash_counter_hwm: BTreeMap<String, u32>,
    pub mint_claim_counter_hwm: BTreeMap<String, u32>,
    pub l1_next_receive_hwm: u32,
    pub l1_next_change_hwm: u32,
    /// Active SIP-0003 sub-seed slot (`Some(idx >= 1)`) when isolated from the raw 24-word root seed.
    #[serde(default)]
    pub subseed_index: Option<u32>,
}

// ============================================================================
// Mode-2 Observer Tip Verification & Unified Worker RPC Contract
// ============================================================================

/// One queued Mode-1-valid `kind:9322` tip note to verify against its federation's
/// ML-DSA-65 attested Merkle subtree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserverTipVerifyItem {
    pub fed_id_hex: String,
    pub gateway_url: String,
    pub tree_id: u32,
    pub leaf_index: u32,
    pub cm_hex: String,
}

/// Push event emitted asynchronously from `/scruple-worker.js` to the UI thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScrupleWorkerPushEvent {
    ProvingState {
        in_progress: bool,
        detail: Option<String>,
    },
    OperationLabel {
        label: String,
    },
}

/// Request sent to `ScrupleEngineHost` (in-process on `scruple_native` or via
/// `/scruple-worker.js` on Web WASM).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ScrupleWorkerRequest {
    Warmup,
    Shutdown,
    Init {
        owner_pubkey: String,
        mnemonic: String,
        electrum_url: String,
        default_cors_proxy_url: Option<String>,
        cors_proxies: BTreeMap<String, String>,
        soft_balance_cap_grains: Option<u64>,
        default_mint_dismissed: bool,
        allow_onion_http: bool,
        ecash_counter_hwm: BTreeMap<String, u32>,
        mint_claim_counter_hwm: BTreeMap<String, u32>,
        l1_next_receive_hwm: u32,
        l1_next_change_hwm: u32,
        legacy_unsent_tips: Vec<StoredUnsentTipRecord>,
        skip_mint_quote_ids: Vec<String>,
        /// Optional SIP-0003 child sub-seed slot index (`>= 1`) derived from `mnemonic`.
        #[serde(default)]
        subseed_index: Option<u32>,
        /// Optional portable SIP-0003 `xslsubA...` sub-seed envelope (takes precedence over `mnemonic` for eCash).
        #[serde(default)]
        subseed_token: Option<String>,
    },
    EnsureFreshAndSnapshot {
        owner_pubkey: String,
    },
    ApplyPrefs {
        allow_onion_http: bool,
        default_cors_proxy_url: Option<String>,
        ecash_counter_hwm: BTreeMap<String, u32>,
        mint_claim_counter_hwm: BTreeMap<String, u32>,
        l1_next_receive_hwm: u32,
        l1_next_change_hwm: u32,
    },
    SyncAll {
        skip_mint_quote_ids: Vec<String>,
    },
    RecoverPending {
        skip_mint_quote_ids: Vec<String>,
        active_watch_quote_ids: Option<Vec<String>>,
    },
    SyncOnchain,
    SyncIncremental {
        changed_addr_hashes: Option<Vec<String>>,
        include_pending_mints: bool,
        skip_mint_quote_ids: Vec<String>,
        active_watch_quote_ids: Option<Vec<String>>,
    },
    PrioritizedWsAddrHashes {
        limit: usize,
    },
    JoinFederation {
        canonical_url: String,
        #[serde(default)]
        additional_urls: Vec<String>,
        effective_cors_proxy: Option<String>,
        #[serde(default)]
        expected_fed_id_hex: Option<String>,
    },
    RemoveFederation {
        fed_id_hex: String,
    },
    SetSoftBalanceCap {
        fed_id_hex: String,
        cap_grains: u64,
    },
    GetFederationReserves {
        fed_id_hex: String,
    },
    SetDefaultCorsProxy {
        cors_proxy_url: Option<String>,
    },
    SetFederationCorsProxy {
        fed_id_hex: String,
        cors_proxy_url: Option<String>,
    },
    SetElectrumUrl {
        url: String,
    },
    SetUtxoLabel {
        op_key: String,
        label: String,
    },
    SetUtxoFrozen {
        op_key: String,
        frozen: bool,
    },
    SetAddressLabel {
        address: String,
        label: String,
    },
    ClearStaleL1Pending {
        txid: String,
    },
    ClearAllStaleL1Pending,
    AllocateReceiveAddress,
    EstimateL1Fee {
        amount_grains: Option<u64>,
        fee_rate_override: Option<u64>,
        selected_outpoints: Option<Vec<String>>,
    },
    SendL1 {
        recipient_address: String,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
        selected_outpoints: Option<Vec<String>>,
    },
    SendL1Batch {
        recipients: Vec<(String, u64)>,
        fee_rate_override: Option<u64>,
        fast_fluff: bool,
    },
    SendL1MaxFitting {
        recipient_address: String,
        fee_rate_override: Option<u64>,
        selected_outpoints: Option<Vec<String>>,
        fast_fluff: bool,
    },
    BumpL1TxFee {
        old_txid: String,
        additional_fee_grains: u64,
    },
    SendEcashBearer {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
        memo: String,
    },
    SendEcashP2pk {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
        receiver_pk_hex: String,
        locktime: u64,
        secret_override_hex: Option<String>,
        memo: String,
    },
    ReceiveEcashToken {
        raw_token: String,
        bypass_soft_cap: bool,
    },
    ReceiveEcashTokenWithTipContext {
        raw_token: String,
        tip_ctx: TipActivityContext,
    },
    ReceiveEcashTokensBatchWithTipContexts {
        raw_tokens: Vec<String>,
        tip_ctxs: Vec<TipActivityContext>,
    },
    ClaimHtlcToken {
        raw_token: String,
        preimage_hex: Option<String>,
    },
    RefundHtlcToken {
        raw_token: String,
    },
    RequestMintQuote {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
    },
    BridgeDepositL1ToEcash {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
        fee_rate_override: Option<u64>,
    },
    PayMintQuoteFromL1 {
        quote_id: String,
        fee_rate_override: Option<u64>,
    },
    GetOutgoingTokenSecret {
        outgoing_id: String,
    },
    ConsolidateEcashNotes {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
    },
    ReclaimOutgoingToken {
        outgoing_id: String,
    },
    ReclaimExpiredP2pkToken {
        raw_token: String,
    },
    RotateTipLockKey,
    PollMintQuoteNow {
        fed_id_hex: String,
        quote_id: String,
    },
    ClaimMintQuoteNow {
        fed_id_hex: String,
        quote_id: String,
    },
    DismissPendingMintQuote {
        quote_id: String,
    },
    BridgeWithdrawEcashToL1 {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
        speed: MeltSpeed,
    },
    RestoreEcashFederation {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
    },
    MigrateRetiredEcashNotes {
        fed_id_hex: String,
    },
    FullWalletRestore {
        owner_pubkey: String,
        mnemonic: String,
        validated_urls: Vec<String>,
        electrum_url: String,
        default_cors_proxy_url: Option<String>,
        cors_proxies: BTreeMap<String, String>,
        soft_balance_cap_grains: Option<u64>,
        allow_onion_http: bool,
        ecash_counter_hwm: BTreeMap<String, u32>,
        mint_claim_counter_hwm: BTreeMap<String, u32>,
        l1_next_receive_hwm: u32,
        l1_next_change_hwm: u32,
        #[serde(default)]
        subseed_index: Option<u32>,
    },
    MergeHistoricalTipActivity {
        records: Vec<EcashTxRecord>,
    },
    RecordActivityDedup {
        record: EcashTxRecord,
    },
    UpsertStoredUnsentTip {
        record: StoredUnsentTipRecord,
    },
    RemoveStoredUnsentTip {
        id: String,
    },
    GetStoredUnsentTip {
        id: String,
    },
    SetScruplePayMerchantConnector {
        record: Option<ScruplePayMerchantConnectorRecord>,
    },
    GetScruplePayMerchantConnector,
    VerifyL1PaymentDetailed {
        electrum_url: String,
        txid: String,
        expected_address: String,
        min_amount_grains: u64,
        min_timestamp_secs: Option<i64>,
        excluded_txids: Vec<String>,
    },
    ImportMultisigVaultBackup {
        json: String,
    },
    ExportMultisigVaultBackup {
        vault_id: String,
    },
    RemoveMultisigVault {
        vault_id: String,
    },
    RefreshMultisigVaultBalance {
        vault_id: String,
    },
    ProposeMultisigPartialTx {
        vault_id: String,
        to_address: String,
        amount_grains: u64,
        fee_rate: Option<u64>,
    },
    InspectMultisigPartialTx {
        json: String,
    },
    SignMultisigPartialTx {
        json: String,
    },
    MergeMultisigPartialTxs {
        base_json: String,
        other_json: String,
    },
    BroadcastMultisigPartialTx {
        json: String,
        fast_fluff: bool,
    },
    VerifyObserverTipBatch {
        items: Vec<ObserverTipVerifyItem>,
        allow_onion_http: bool,
        default_cors_proxy_url: Option<String>,
        cors_proxies: BTreeMap<String, String>,
    },
    ClearObserverCache,
}

/// Response returned from `ScrupleEngineHost`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScrupleWorkerResponse {
    Ok,
    Snapshot {
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    SnapshotOpt {
        snapshot: Option<Box<ScrupleProjectedSnapshot>>,
    },
    InitResult {
        snapshot: Box<ScrupleProjectedSnapshot>,
        migrated_legacy_unsent_tips: bool,
        recovery: RecoverySummary,
        startup_warning: Option<ScrupleError>,
    },
    RecoveryWithSnapshot {
        summary: RecoverySummary,
        snapshot: Box<ScrupleProjectedSnapshot>,
        last_warning: Option<ScrupleError>,
    },
    StringValue {
        value: String,
    },
    StringList {
        values: Vec<String>,
    },
    JsonValue {
        value: serde_json::Value,
    },
    StringWithSnapshot {
        value: String,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    BoolWithSnapshot {
        value: bool,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    UsizeWithSnapshot {
        value: usize,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    AllocateAddressResult {
        address: String,
        addr_hash_hex: String,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    L1FeeEstimate {
        estimate: L1FeeEstimate,
    },
    OnChainSendWithSnapshot {
        result: OnChainSendResult,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    OnChainMaxFittingWithSnapshot {
        result: OnChainSendResult,
        skipped_utxo_count: usize,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    SendResultWithSnapshot {
        result: SendResult,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    ReceiveOutcomeWithSnapshot {
        outcome: ReceiveOutcome,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    NoteWithSnapshot {
        note: EcashNote,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    MintQuoteWithSnapshot {
        quote: MintQuote,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    BridgeDepositWithSnapshot {
        result: BridgeDepositResult,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    PayMintQuoteResult {
        result: OnChainSendResult,
        vault_address: String,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    RotateTipKeyResult {
        new_pk: String,
        prev_pks: Vec<String>,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    BridgeWithdrawWithSnapshot {
        result: BridgeWithdrawResult,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    RestoreWithSnapshot {
        summary: RestoreSummary,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    FullRestoreResult {
        mints_scanned: usize,
        mints_failed: Vec<(String, String)>,
        ecash_notes_restored: usize,
        ecash_grains_restored: u64,
        l1_utxos_found: usize,
        l1_spendable_grains: u64,
        warnings: Vec<String>,
        owned_sqisign_pks: Vec<String>,
        joined_fed_ids: Vec<String>,
        snapshot: Option<Box<ScrupleProjectedSnapshot>>,
    },
    StoredUnsentTip {
        record: StoredUnsentTipRecord,
    },
    ScruplePayMerchantConnector {
        record: Option<ScruplePayMerchantConnectorRecord>,
    },
    L1PaymentVerification {
        verification: Option<L1PaymentVerification>,
    },
    MultisigBalanceWithSnapshot {
        balance_grains: u64,
        utxo_count: usize,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    ProposedPartialTx {
        json: String,
        inspection: PartialTxInspection,
    },
    PartialTxInspection {
        inspection: PartialTxInspection,
    },
    SignedPartialTx {
        json: String,
        added_sigs: usize,
        inspection: PartialTxInspection,
    },
    ObserverTipVerifyResult {
        verified_cms_hex: Vec<String>,
        failed_keys: Vec<String>,
    },
}

/// Wire envelope returned by `scruple_wasm_call` so typed `ScrupleError` (including
/// `OutcomeAmbiguous` and `Api { status: 401, code: 1007 }` and `CorsBlocked`) survives
/// Worker JSON IPC without string-matching loss.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScrupleWorkerOutcome {
    Ok {
        response: ScrupleWorkerResponse,
    },
    Err {
        error: ScrupleError,
        #[serde(default)]
        snapshot: Option<Box<ScrupleProjectedSnapshot>>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_bearer_and_p2pk_tokens_offline() {
        let fed = [0x42u8; 32];
        let rx = [0x77u8; PK_LEN];
        let rf = [0x88u8; PK_LEN];
        let p2pk_bytes = encode_p2pk_lock_bytes(&rx, 1_800_000_000, &rf);
        let tok = encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "hello",
            &[
                CompactNoteInput {
                    tree_id: 0,
                    leaf_index: 5,
                    amount: 12_345,
                    secret: [0x11u8; 32],
                    lock_desc: None,
                },
                CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 9,
                    amount: 50_000,
                    secret: [0x22u8; 32],
                    lock_desc: Some(p2pk_bytes),
                },
            ],
        )
        .unwrap();
        assert!(tok.starts_with("scashA"));
        let decoded = decode_token_offline(&format!("scash:{tok}")).unwrap();
        assert_eq!(decoded.total_grains, 62_345);
        assert_eq!(decoded.fed_id_hex, hex::encode(fed));
        assert_eq!(decoded.memo, "hello");
        assert_eq!(decoded.notes.len(), 2);
        assert_eq!(decoded.notes[0].lock, DecodedLock::Bearer);
        match &decoded.notes[1].lock {
            DecodedLock::P2pk {
                receiver_pk_hex,
                locktime,
                refund_pk_hex,
                ..
            } => {
                assert_eq!(receiver_pk_hex, &hex::encode(rx));
                assert_eq!(*locktime, 1_800_000_000);
                assert_eq!(refund_pk_hex, &hex::encode(rf));
            }
            other => panic!("expected P2pk lock, got {other:?}"),
        }
    }

    #[test]
    fn decodes_htlc_lock_offline() {
        let fed = [0x33u8; 32];
        let digest = [0xaa; 32];
        let rx = [0xbb; PK_LEN];
        let rf = [0xcc; PK_LEN];
        let mut htlc_bytes = Vec::with_capacity(HTLC_LOCK_WIRE_LEN);
        htlc_bytes.push(LOCK_TAG_HTLC);
        htlc_bytes.extend_from_slice(&digest);
        htlc_bytes.extend_from_slice(&rx);
        htlc_bytes.extend_from_slice(&1_900_000_000u64.to_le_bytes());
        htlc_bytes.extend_from_slice(&rf);

        let tok = encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "",
            &[CompactNoteInput {
                tree_id: 0,
                leaf_index: 3,
                amount: 9_000,
                secret: [0x44u8; 32],
                lock_desc: Some(htlc_bytes),
            }],
        )
        .unwrap();
        let decoded = decode_token_offline(&tok).unwrap();
        assert_eq!(decoded.notes.len(), 1);
        match &decoded.notes[0].lock {
            DecodedLock::Htlc {
                htlc_digest_hex,
                receiver_pk_hex,
                locktime,
                refund_pk_hex,
                ..
            } => {
                assert_eq!(htlc_digest_hex, &hex::encode(digest));
                assert_eq!(receiver_pk_hex, &hex::encode(rx));
                assert_eq!(*locktime, 1_900_000_000);
                assert_eq!(refund_pk_hex, &hex::encode(rf));
            }
            other => panic!("expected Htlc lock, got {other:?}"),
        }
    }

    #[test]
    fn validates_gateway_and_electrum_urls() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        assert_eq!(
            validate_untrusted_gateway_url("HTTPS://SCRUPLE.GrowNostr.org:443/", p).unwrap(),
            "https://scruple.grownostr.org"
        );
        assert!(validate_untrusted_gateway_url("https://127.0.0.1", p).is_err());
        assert!(validate_untrusted_gateway_url("http://scruple.grownostr.org", p).is_err());
        assert_eq!(
            validate_electrum_url("https://electrum.scruple.money/", Network::Mainnet).unwrap(),
            "https://electrum.scruple.money"
        );
        assert!(validate_electrum_url("http://evil.example.com", Network::Mainnet).is_err());
    }
}
