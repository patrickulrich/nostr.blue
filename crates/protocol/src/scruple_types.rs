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
use zeroize::Zeroizing;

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
/// Maximum UTF-8 byte length of `TokenV1.gateway_url` per SIP-0002.
pub const MAX_URL_LEN: usize = 256;
/// Maximum UTF-8 byte length of `TokenV1.memo` per SIP-0002.
pub const MAX_MEMO_LEN: usize = 256;
/// Maximum ASCII byte length of a SIP-0003 compartment `storage_namespace`.
pub const MAX_STORAGE_NAMESPACE_LEN: usize = 64;
const MAX_LOCK_DESC_LEN: usize = 512;
const MAX_TOKEN_NOTES: usize = 256;
const MAX_TREE_LEAVES: u32 = 1 << 28;
const MAX_NOTE_AMOUNT: u64 = 1 << 62;
const NOTE_FLAG_HAS_LOCK_DESCRIPTOR: u8 = 0x01;
/// Wire tag for `LockDescriptor::P2pk`.
pub const LOCK_TAG_P2PK: u8 = 0x01;
/// Wire tag for `LockDescriptor::Htlc` (BLAKE3 HTLC).
pub const LOCK_TAG_HTLC: u8 = 0x02;
/// Wire tag for `LockDescriptor::HtlcSha256` (Lightning-compatible SHA-256 HTLC).
pub const LOCK_TAG_HTLC_SHA256: u8 = 0x03;
/// Minimum safety margin (5 minutes) for newly created outgoing HTLC locktimes.
pub const MIN_HTLC_LOCKTIME_MARGIN_SECS: u64 = 300;
/// Maximum allowed offset (30 days) for newly created outgoing HTLC locktimes.
pub const MAX_HTLC_LOCKTIME_OFFSET_SECS: u64 = 30 * 24 * 3600;
/// SIP-0003 portable sub-seed envelope prefix (`xslsubA...`).
pub const SUBSEED_TOKEN_PREFIX: &str = "xslsubA";
/// Exact ASCII character length of a canonical SIP-0003 §3.4 `xslsubA...` envelope.
pub const SUBSEED_TOKEN_LEN: usize = 105;
/// Normative SIP-0003 `SubSeedV1` wire version byte.
pub const SUBSEED_TOKEN_VERSION_V1: u8 = 0x01;
/// Normative SIP-0003 checksum domain separator.
pub const DOMAIN_SUBSEED_TOKEN: &[u8] = b"scruple-subseed-token-v1";
/// Default rotating keypool size for new local M-of-N multisig vaults.
pub const DEFAULT_MULTISIG_POOL_SIZE: u32 = 20;
/// Default extra paper-backup reserve keys beyond `pool_size`.
pub const DEFAULT_MULTISIG_BACKUP_RESERVE: u32 = 40;
/// Maximum cosigners in a Scruple L1 M-of-N multisig descriptor (`1 <= M <= N <= 15`).
pub const MAX_MULTISIG_COSIGNERS: usize = 15;
/// Upper bound on rotating keypool size accepted by QR/RPC validation.
pub const MAX_MULTISIG_POOL_SIZE: u32 = 500;
/// Upper bound on extra backup reserve keys accepted by QR/RPC validation.
pub const MAX_MULTISIG_BACKUP_RESERVE: u32 = 500;
const P2PK_LOCK_WIRE_LEN: usize = 1 + PK_LEN + 8 + PK_LEN;
const HTLC_LOCK_WIRE_LEN: usize = 1 + 32 + PK_LEN + 8 + PK_LEN;
const MAX_GATEWAY_URL_LEN: usize = 256;

const DOMAIN_TOKEN: &[u8] = b"scruple-ecash-token-v1";
const DOMAIN_NOTE_ID: &[u8] = b"scruple-ecash-noteid-v1";
const DOMAIN_COMMITMENT: &[u8] = b"scruple-ecash-cm-v1";
const DOMAIN_NULLIFIER: &[u8] = b"scruple-ecash-nf-v1";
const DOMAIN_P2PK: &[u8] = b"scruple-ecash-p2pk-v1";
const DOMAIN_HTLC: &[u8] = b"scruple-ecash-htlc-v1";
const DOMAIN_HTLC_SHA256: &[u8] = b"scruple-ecash-htlc-sha256-v1";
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
    // RFC 2765 SIIT IPv4-translated prefix ::ffff:0:0:0/96.
    let is_ipv4_translated = segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0;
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
        || is_ipv4_translated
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
            || host_lower.starts_with('.')
            || host_lower.contains("..")
            || host_lower.starts_with('-')
            || host_lower.ends_with('-')
            || host_lower
                .split('.')
                .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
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
            // Reject numeric-leading TLDs (closing WHATWG/POSIX non-canonical IPv4 forms
            // like `127.1`, `0177.0.0.1`, `0x7f.0.0.1`, `169.254.43518`, `127.0.0.0x1`).
            // Valid DNS TLDs (including `xn--` punycode) never start with an ASCII digit.
            let tld = host_lower.rsplit('.').next().unwrap_or("");
            if tld.is_empty() || tld.as_bytes()[0].is_ascii_digit() {
                return Err(ScrupleError::InvalidArgument(
                    "numeric-TLD gateway host rejected (SSRF protection)".into(),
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

/// Truncate `s` to at most `max_bytes` UTF-8 bytes without splitting a multi-byte character.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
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

/// Parsed lock descriptor on a `CompactNote` (Bearer, P2PK, BLAKE3 HTLC, or SHA-256 HTLC).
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
    HtlcSha256 {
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

const TOKEN_URI_PREFIXES: &[&str] = &[
    "scruple://ecash/",
    "scruple:ecash:",
    "scruple:",
    "ecash:",
    "scash://",
    "scash:",
];

/// Strip surrounding whitespace and any supported URI prefix (`scruple://ecash/`,
/// `scruple:ecash:`, `scruple:`, `ecash:`, `scash://`, `scash:`) case-insensitively
/// in a loop so mixed-case or nested prefixes normalize cleanly.
pub fn strip_token_uri_prefix(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        let mut stripped = false;
        for prefix in TOKEN_URI_PREFIXES {
            if let Some(rest) = crate::wallet_uri::strip_ascii_prefix_ci(s, prefix) {
                s = rest.trim_start_matches('/').trim();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    s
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
        LOCK_TAG_HTLC | LOCK_TAG_HTLC_SHA256 => {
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
            let domain = if tag == LOCK_TAG_HTLC_SHA256 {
                DOMAIN_HTLC_SHA256
            } else {
                DOMAIN_HTLC
            };
            let mut h = blake3::Hasher::new();
            h.update(domain);
            h.update(htlc_digest);
            h.update(receiver_pk);
            h.update(&locktime.to_le_bytes());
            h.update(refund_pk);
            let lh = *h.finalize().as_bytes();
            let decoded = if tag == LOCK_TAG_HTLC_SHA256 {
                DecodedLock::HtlcSha256 {
                    htlc_digest_hex: hex::encode(htlc_digest),
                    receiver_pk_hex: hex::encode(receiver_pk),
                    locktime,
                    refund_pk_hex: hex::encode(refund_pk),
                    lock_hash_hex: hex::encode(lh),
                }
            } else {
                DecodedLock::Htlc {
                    htlc_digest_hex: hex::encode(htlc_digest),
                    receiver_pk_hex: hex::encode(receiver_pk),
                    locktime,
                    refund_pk_hex: hex::encode(refund_pk),
                    lock_hash_hex: hex::encode(lh),
                }
            };
            Ok((decoded, lh))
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
    let mut seen_positions = std::collections::HashSet::<(u32, u32)>::with_capacity(note_count);
    let mut seen_secrets = std::collections::HashSet::<[u8; 32]>::with_capacity(note_count);
    let mut seen_cms = std::collections::HashSet::<[u8; 32]>::with_capacity(note_count);
    let mut seen_nfs = std::collections::HashSet::<[u8; 32]>::with_capacity(note_count);
    for _ in 0..note_count {
        let tree_id = cur.read_varint_u32(u32::MAX)?;
        let leaf_index = cur.read_varint_u32(MAX_TREE_LEAVES - 1)?;
        if !seen_positions.insert((tree_id, leaf_index)) {
            return Err(ScrupleError::InvalidArgument(format!(
                "duplicate note position (tree_id={tree_id}, leaf_index={leaf_index}) in TokenV1"
            )));
        }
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
        if !seen_secrets.insert(secret) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note secret in TokenV1".into(),
            ));
        }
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
        if !seen_cms.insert(cm) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note commitment in TokenV1".into(),
            ));
        }
        let nf = compute_nullifier(&fed_id, tree_id, &cm, &secret);
        if !seen_nfs.insert(nf) {
            return Err(ScrupleError::InvalidArgument(
                "duplicate note nullifier in TokenV1".into(),
            ));
        }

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
    /// Quorum-verified supported conditional lock descriptor tags (`0x01`, `0x02`, `0x03`, ...).
    #[serde(default)]
    pub supported_lock_tags: Vec<u8>,
    /// Whether guardian quorum advertises HTLC preimage disclosure on `/v1/checkstate`.
    #[serde(default)]
    pub htlc_preimage_disclosure: bool,
    /// Latest ML-DSA-65 attested federation consensus `epoch_timestamp` (seconds, `0` if unsynced).
    #[serde(default)]
    pub synced_epoch_timestamp: u64,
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
    /// Authoritative local outbox record ID when an outgoing bearer token was recorded.
    #[serde(default)]
    pub outgoing_id: Option<String>,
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
    #[serde(default)]
    pub unclaimed_sent_tokens_restored: usize,
    #[serde(default)]
    pub unclaimed_sent_grains: u64,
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

impl Drop for StoredUnsentTipRecord {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
        if let Some(ref mut salt) = self.salt_hex {
            salt.zeroize();
        }
    }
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

impl CosignerRole {
    /// Canonical `xslms1:` wire byte for this cosigner role.
    pub fn to_wire(self) -> u8 {
        match self {
            Self::Desktop => 0,
            Self::Phone => 1,
            Self::OfflineBackup => 2,
            Self::Other => 3,
        }
    }

    /// Decode a canonical `xslms1:` wire byte into a [`CosignerRole`].
    pub fn from_wire(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Desktop),
            1 => Some(Self::Phone),
            2 => Some(Self::OfflineBackup),
            3 => Some(Self::Other),
            _ => None,
        }
    }

    /// Human-friendly display name for wizard and vault cards.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Phone => "Phone / Mobile",
            Self::OfflineBackup => "Offline Paper Backup",
            Self::Other => "Other Cosigner",
        }
    }
}

/// Hash algorithm for SIP-0002 post-quantum HTLC locks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HtlcHashAlgorithm {
    /// Native SIP-0002 BLAKE3 HTLC (`0x02`).
    #[default]
    Blake3,
    /// Cross-chain / Lightning-compatible SHA-256 HTLC (`0x03`).
    Sha256,
}

impl HtlcHashAlgorithm {
    /// Wire lock descriptor tag (`0x02` for BLAKE3, `0x03` for SHA-256).
    pub fn lock_tag(self) -> u8 {
        match self {
            Self::Blake3 => LOCK_TAG_HTLC,
            Self::Sha256 => LOCK_TAG_HTLC_SHA256,
        }
    }

    /// Concise badge label for UI display.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Blake3 => "BLAKE3",
            Self::Sha256 => "SHA-256",
        }
    }

    /// Full UI label including wire tag.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Blake3 => "BLAKE3 (0x02 · Native)",
            Self::Sha256 => "SHA-256 (0x03 · Lightning Atomic Swap)",
        }
    }
}

/// Secret-free metadata of a locally generated HTLC invoice (preimage stays encrypted in vault).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcInvoiceSummary {
    pub htlc_digest_hex: String,
    #[serde(default)]
    pub fed_id: Option<String>,
    pub amount_grains: u64,
    #[serde(default)]
    pub hash_alg: HtlcHashAlgorithm,
    #[serde(default)]
    pub memo: String,
    pub created_at: u64,
    #[serde(default)]
    pub claimed: bool,
}

/// One-time return payload from `CreateHtlcInvoice` so the receiver can copy the preimage once
/// for atomic swap coordination before scrubbing it from UI memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedHtlcInvoice {
    pub htlc_digest_hex: String,
    pub preimage_hex: String,
    pub receiver_pk_hex: String,
    pub hash_alg: HtlcHashAlgorithm,
    pub amount_grains: u64,
    pub memo: String,
}

/// Return payload from `CreateHtlcNote` (outgoing HTLC-locked `scashA...` note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedHtlcNote {
    pub token: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub htlc_digest_hex: String,
    pub hash_alg: HtlcHashAlgorithm,
    pub locktime: u64,
    #[serde(default)]
    pub outgoing_id: Option<String>,
}

/// Input descriptor for one cosigner slot when creating a local M-of-N multisig vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultCosignerInput {
    pub role: CosignerRole,
    pub label: String,
    pub pubkeys_hex: Vec<String>,
    #[serde(default)]
    pub backup_reserve_hex: Vec<String>,
}

/// Secret-free summary of a decoded or generated `xslms1:i:` pairing invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingInviteSummary {
    pub network: Network,
    pub session_id_hex: String,
    pub threshold: u8,
    pub total_keys: u8,
    pub vault_name: String,
    pub initiator_role: CosignerRole,
    pub initiator_label: String,
    pub initiator_pubkey_hex: String,
    pub account: u32,
    pub pool_size: u32,
    #[serde(default)]
    pub callback_url: Option<String>,
}

/// Cryptographically verified cosigner key material extracted from `xslms1:r:` or `xslms1:k:`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedCosignerQr {
    pub role: CosignerRole,
    pub label: String,
    pub pubkeys_hex: Vec<String>,
    #[serde(default)]
    pub backup_reserve_hex: Vec<String>,
    pub pool_size: u32,
    pub from_pairing_response: bool,
}

/// One-time summary of a volatile RAM-only paper-backup cosigner key generated during vault setup.
/// The private seed is held solely in volatile worker RAM and scrubbed on drop or `ClearEphemeralBackupKeys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EphemeralBackupKeySummary {
    pub backup_id: String,
    pub mnemonic_phrase: String,
    pub pubkey_hex: String,
    pub pubkeys_hex: Vec<String>,
    #[serde(default)]
    pub backup_reserve_hex: Vec<String>,
    /// Three distinct 1-based word indices (`1..=24`) for the user paper-backup confirmation quiz.
    pub verify_word_indices: [usize; 3],
}

/// Secret-free preview of a decoded `xslms1:v:` final vault payload before importing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalVaultQrPreview {
    pub vault_name: String,
    pub threshold: u8,
    pub total_cosigners: usize,
    pub pool_size: u32,
    pub account: u32,
    pub bech32m_address: String,
    pub security_code: String,
    pub cosigner_labels: Vec<String>,
    pub is_local_cosigner: bool,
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

/// Secret-free metadata snapshot of a locally created outgoing bearer or HTLC token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingTokenSnapshot {
    pub id: String,
    pub fed_id: String,
    pub amount_grains: u64,
    pub fee_grains: u64,
    pub memo: String,
    pub created_at: u64,
    pub status: OutgoingTokenStatus,
    /// `true` when this outgoing token carries a lock descriptor (e.g. HTLC).
    #[serde(default)]
    pub has_lock_descriptor: bool,
    /// Hash algorithm when this outgoing token is an HTLC (`0x02` BLAKE3 or `0x03` SHA-256).
    #[serde(default)]
    pub htlc_hash_alg: Option<HtlcHashAlgorithm>,
    /// Refund locktime (Unix seconds) when this outgoing token is locked with a locktime.
    #[serde(default)]
    pub locktime: Option<u64>,
    /// 64-hex payment hash digest when this outgoing token is an HTLC.
    #[serde(default)]
    pub htlc_digest_hex: Option<String>,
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

fn default_next_subseed_index_snap() -> u32 {
    1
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
    /// Active compartment storage namespace (`None` = root, `Some("sub{idx}")` = derived, `Some("imp_{cid}")` = imported).
    #[serde(default)]
    pub storage_namespace: Option<String>,
    /// `true` when the active compartment was opened from an imported standalone `xslsubA...` token.
    #[serde(default)]
    pub is_imported_subseed: bool,
    /// Next sequential SIP-0003 slot index tracked on the Root wallet (`>= 1`).
    #[serde(default = "default_next_subseed_index_snap")]
    pub next_subseed_index: u32,
    /// SIP-0003 §3.5 post-restore gate: when `true`, the user must confirm the next starting slot
    /// before `AllocateNextSubSeedToken` will hand out a new sequential compartment.
    #[serde(default)]
    pub subseed_index_needs_confirmation: bool,
    /// Secret-free summaries of locally generated HTLC invoices (preimages stay in encrypted vault).
    #[serde(default)]
    pub htlc_invoices: Vec<HtlcInvoiceSummary>,
}

// ============================================================================
// SIP-0003 Sub-Seed Compartment Metadata & Offline Envelope Inspector
// ============================================================================

/// Identifies which SIP-0003 compartment is active or targeted for switching.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScrupleCompartmentRef {
    /// Primary wallet opened directly from the account's 24-word root Funding Key.
    #[default]
    Root,
    /// Deterministic SIP-0003 child slot (`index >= 1`) derived on demand from the 24-word root key.
    Derived { index: u32 },
    /// Standalone imported `xslsubA...` envelope stored per-account in `platform::secure_storage`.
    Imported {
        compartment_id: String,
        subseed_index: u32,
    },
}

impl ScrupleCompartmentRef {
    pub fn is_root(&self) -> bool {
        matches!(self, Self::Root)
    }

    pub fn is_sub_seed(&self) -> bool {
        !self.is_root()
    }

    pub fn is_imported(&self) -> bool {
        matches!(self, Self::Imported { .. })
    }

    pub fn subseed_index(&self) -> Option<u32> {
        match self {
            Self::Root => None,
            Self::Derived { index } => Some(*index),
            Self::Imported { subseed_index, .. } => Some(*subseed_index),
        }
    }

    /// Canonical isolated vault namespace (`None` for Root, `Some("sub{i}")` for Derived,
    /// `Some("imp_{cid}")` for Imported).
    pub fn storage_namespace(&self) -> Option<String> {
        match self {
            Self::Root => None,
            Self::Derived { index } => Some(format!("sub{index}")),
            Self::Imported { compartment_id, .. } => Some(format!("imp_{compartment_id}")),
        }
    }

    /// Concise UI badge label (never includes any secret material).
    pub fn short_label(&self) -> String {
        match self {
            Self::Root => "Root Wallet".to_string(),
            Self::Derived { index } => format!("Slot #{index}"),
            Self::Imported { subseed_index, .. } => format!("Imported #{subseed_index}"),
        }
    }
}

/// Non-secret user-facing compartment metadata (labels, slot index, short fingerprint).
/// Never stores raw `xslsubA...` tokens or seed bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleCompartmentMeta {
    pub target: ScrupleCompartmentRef,
    pub label: String,
    pub fingerprint_hex: String,
    pub created_at: u64,
    #[serde(default)]
    pub archived: bool,
}

/// Secret-free metadata extracted offline from a valid SIP-0003 §3.4 `xslsubA...` token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectedSubSeedToken {
    pub subseed_index: u32,
    /// 8-character lowercase hex compartment fingerprint (derived via domain-separated BLAKE3).
    pub fingerprint_hex: String,
    /// 16-character lowercase hex opaque namespace ID (`imp_{compartment_id_hex}`).
    pub compartment_id_hex: String,
}

/// Pure-Rust offline SIP-0003 §3.4 `xslsubA...` envelope validator and secret-free inspector.
///
/// Strictly enforces every SIP-0003 §3.4 rule without retaining or returning raw seed bytes:
/// - Exact `"xslsubA"` prefix and exact 105-character ASCII length (rejects leading/trailing whitespace)
/// - Canonical unpadded Base64url (rejects `+`, `/`, `=`, and non-zero trailing bits)
/// - 4-byte `BLAKE3("scruple-subseed-token-v1" || payload)[0..4]` checksum verified BEFORE version/index/seed
/// - Version byte `0x01`, `subseed_index >= 1`, non-all-zero 64-byte sub-seed
/// - Temporary decoded byte buffer is wrapped in `Zeroizing` and scrubbed on drop
pub fn inspect_sub_seed_token_offline(raw: &str) -> Result<InspectedSubSeedToken, String> {
    let b64 = raw
        .strip_prefix(SUBSEED_TOKEN_PREFIX)
        .ok_or_else(|| "expected prefix 'xslsubA'".to_string())?;
    if raw.len() != SUBSEED_TOKEN_LEN {
        return Err("wrong length".to_string());
    }
    const PAYLOAD_LEN: usize = 1 + 4 + 64;
    const FRAMED_LEN: usize = PAYLOAD_LEN + 4;
    let mut framed = Zeroizing::new(Vec::with_capacity(base64::decoded_len_estimate(b64.len())));
    URL_SAFE_NO_PAD
        .decode_vec(b64, &mut framed)
        .map_err(|_| "not canonical unpadded Base64url".to_string())?;
    if framed.len() != FRAMED_LEN {
        return Err("wrong length".to_string());
    }
    let (payload, checksum) = framed.split_at(PAYLOAD_LEN);
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_SUBSEED_TOKEN);
    hasher.update(payload);
    let expected = hasher.finalize();
    let expected_bytes = &expected.as_bytes()[..4];
    let mut diff = 0u8;
    for i in 0..4 {
        diff |= checksum[i] ^ expected_bytes[i];
    }
    if diff != 0 {
        return Err("checksum mismatch".to_string());
    }
    if payload[0] != SUBSEED_TOKEN_VERSION_V1 {
        return Err("unsupported version".to_string());
    }
    let mut idx_bytes = [0u8; 4];
    idx_bytes.copy_from_slice(&payload[1..5]);
    let subseed_index = u32::from_le_bytes(idx_bytes);
    if subseed_index == 0 {
        return Err("SIP-0003 sub-seed index 0 is forbidden (must be >= 1)".to_string());
    }
    let sub_seed = &payload[5..PAYLOAD_LEN];
    if sub_seed.iter().all(|&b| b == 0) {
        return Err("sub-seed is all zero".to_string());
    }

    // Hash the seed first so neither fingerprint nor compartment_id exposes raw seed material.
    let seed_hash = Zeroizing::new(*blake3::hash(sub_seed).as_bytes());
    let mut fp_hasher = blake3::Hasher::new();
    fp_hasher.update(b"scruple-compartment-fp-v1");
    fp_hasher.update(&[payload[0]]);
    fp_hasher.update(&idx_bytes);
    fp_hasher.update(seed_hash.as_ref());
    let fp_out = fp_hasher.finalize();
    let fingerprint_hex = hex::encode(&fp_out.as_bytes()[..4]);

    let mut cid_hasher = blake3::Hasher::new();
    cid_hasher.update(b"scruple-compartment-id-v1");
    cid_hasher.update(&idx_bytes);
    cid_hasher.update(seed_hash.as_ref());
    let cid_out = cid_hasher.finalize();
    let compartment_id_hex = hex::encode(&cid_out.as_bytes()[..8]);

    Ok(InspectedSubSeedToken {
        subseed_index,
        fingerprint_hex,
        compartment_id_hex,
    })
}

// ============================================================================
// SIP-0003 Compartment Storage Namespaces, Key Derivation & Restore Commit Markers
// ============================================================================

/// Canonical vault live & staging keys for one `(owner_pubkey, storage_namespace)` compartment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleVaultKeySet {
    #[serde(default)]
    pub storage_namespace: Option<String>,
    pub ecash_key: String,
    pub l1_key: String,
    pub ecash_stage_key: String,
    pub l1_stage_key: String,
}

/// JSON crash-recovery commit marker persisted during staged `FullWalletRestore` promotion
/// so interrupted sub-seed restores can ONLY promote their own compartment and can NEVER
/// overwrite the primary root vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrupleRestoreCommitMarker {
    #[serde(default)]
    pub storage_namespace: Option<String>,
    pub ecash_key: String,
    pub l1_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecash_stage_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l1_stage_key: Option<String>,
}

/// Sanitize a Scruple vault blob key to safe ASCII identifier characters.
pub fn sanitize_scruple_blob_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Strictly validate an optional SIP-0003 compartment `storage_namespace`:
/// - `None` -> `Ok(None)` (primary root compartment)
/// - `Some(ns)` -> 1..=64 ASCII bytes, starting with `[a-zA-Z0-9]` (preventing `_{ns}` from
///   colliding with `__bak`/`__rev`), containing only `[a-zA-Z0-9_-]`, and never containing
///   `"__"` (preventing collisions with IndexedDB `__bak`/`__rev` companions or path/suffix injection).
pub fn validate_storage_namespace(ns: Option<&str>) -> ScrupleResult<Option<String>> {
    let Some(raw) = ns else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "storage_namespace must be non-empty when specified".into(),
        ));
    }
    if raw.len() > MAX_STORAGE_NAMESPACE_LEN {
        return Err(ScrupleError::InvalidArgument(format!(
            "storage_namespace length {} exceeds maximum {MAX_STORAGE_NAMESPACE_LEN}",
            raw.len()
        )));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(ScrupleError::InvalidArgument(
            "storage_namespace must start with an ASCII letter or digit".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err(ScrupleError::InvalidArgument(
            "storage_namespace may only contain ASCII [a-zA-Z0-9_-]".into(),
        ));
    }
    if raw.contains("__") {
        return Err(ScrupleError::InvalidArgument(
            "storage_namespace must not contain '__'".into(),
        ));
    }
    Ok(Some(raw.to_string()))
}

/// Derive canonical live and restore-staging vault storage keys for `(owner_pubkey, storage_namespace)`.
pub fn scruple_vault_keys(
    owner_pubkey: &str,
    storage_namespace: Option<&str>,
) -> ScrupleResult<ScrupleVaultKeySet> {
    let pk = owner_pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "owner_pubkey must not be empty".into(),
        ));
    }
    let validated_ns = validate_storage_namespace(storage_namespace)?;
    let suffix = validated_ns
        .as_deref()
        .map(|s| format!("_{s}"))
        .unwrap_or_default();
    Ok(ScrupleVaultKeySet {
        storage_namespace: validated_ns,
        ecash_key: format!("scruple_ecash_{pk}{suffix}"),
        l1_key: format!("scruple_onchain_{pk}{suffix}"),
        ecash_stage_key: format!("scruple_ecash_restore_stage_{pk}{suffix}"),
        l1_stage_key: format!("scruple_onchain_restore_stage_{pk}{suffix}"),
    })
}

/// Derive the namespace-scoped `platform::storage` key for a restore commit marker.
pub fn scruple_restore_commit_marker_key(
    owner_pubkey: &str,
    storage_namespace: Option<&str>,
) -> ScrupleResult<String> {
    let pk = owner_pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "owner_pubkey must not be empty".into(),
        ));
    }
    let validated_ns = validate_storage_namespace(storage_namespace)?;
    Ok(match validated_ns {
        Some(ns) => format!("nostr_blue_scruple_restore_commit_{pk}_{ns}"),
        None => format!("nostr_blue_scruple_restore_commit_{pk}"),
    })
}

/// Infer and validate the `storage_namespace` encoded inside a live eCash vault key
/// (`scruple_ecash_{pk}` -> `None`, `scruple_ecash_{pk}_{ns}` -> `Some(ns)`).
pub fn infer_storage_namespace_from_live_key(
    owner_pubkey: &str,
    ecash_live_key: &str,
) -> ScrupleResult<Option<String>> {
    let pk = owner_pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "owner_pubkey must not be empty".into(),
        ));
    }
    let root_key = format!("scruple_ecash_{pk}");
    if ecash_live_key == root_key {
        return Ok(None);
    }
    let prefix = format!("{root_key}_");
    if let Some(rem) = ecash_live_key.strip_prefix(&prefix) {
        return validate_storage_namespace(Some(rem));
    }
    Err(ScrupleError::InvalidArgument(format!(
        "eCash live vault key does not belong to owner {pk}"
    )))
}

/// Infer and validate the `storage_namespace` encoded inside a restore staging key
/// (`scruple_{ecash,onchain}_restore_stage_{pk}[_{ns}]`).
pub fn infer_storage_namespace_from_stage_key(
    owner_pubkey: &str,
    stage_key: &str,
) -> ScrupleResult<Option<String>> {
    let pk = owner_pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "owner_pubkey must not be empty".into(),
        ));
    }
    for kind in ["ecash", "onchain"] {
        let root_stage = format!("scruple_{kind}_restore_stage_{pk}");
        if stage_key == root_stage {
            return Ok(None);
        }
        let prefix = format!("{root_stage}_");
        if let Some(rem) = stage_key.strip_prefix(&prefix) {
            return validate_storage_namespace(Some(rem));
        }
    }
    Err(ScrupleError::InvalidArgument(format!(
        "restore staging key does not belong to owner {pk}"
    )))
}

/// Verify that a parsed JSON [`ScrupleRestoreCommitMarker`] strictly matches the expected
/// `(owner_pubkey, expected_namespace)` live and staging keys before promoting any staged blobs.
pub fn validate_restore_commit_marker(
    owner_pubkey: &str,
    expected_namespace: Option<&str>,
    marker: &ScrupleRestoreCommitMarker,
) -> ScrupleResult<ScrupleVaultKeySet> {
    let expected = scruple_vault_keys(owner_pubkey, expected_namespace)?;
    if marker.storage_namespace != expected.storage_namespace {
        return Err(ScrupleError::InvalidArgument(
            "restore commit marker storage_namespace mismatch".into(),
        ));
    }
    if marker.ecash_key != expected.ecash_key || marker.l1_key != expected.l1_key {
        return Err(ScrupleError::InvalidArgument(
            "restore commit marker live vault keys mismatch".into(),
        ));
    }
    if let Some(ref es) = marker.ecash_stage_key
        && es != &expected.ecash_stage_key
    {
        return Err(ScrupleError::InvalidArgument(
            "restore commit marker ecash_stage_key mismatch".into(),
        ));
    }
    if let Some(ref ls) = marker.l1_stage_key
        && ls != &expected.l1_stage_key
    {
        return Err(ScrupleError::InvalidArgument(
            "restore commit marker l1_stage_key mismatch".into(),
        ));
    }
    Ok(expected)
}

/// Returns `true` when an IndexedDB key or native file stem belongs to `owner_pubkey`'s Scruple
/// storage (matching root blobs, `_sub*` / `_imp_*` compartments, restore staging blobs, and
/// `__bak`/`__rev` companions, without ever matching a distinct account's keys).
pub fn matches_scruple_account_blob_key(key: &str, owner_pubkey: &str) -> bool {
    let pk = sanitize_scruple_blob_key(&owner_pubkey.trim().to_ascii_lowercase());
    if pk.is_empty() {
        return false;
    }
    let is_stage_key = key.starts_with("scruple_ecash_restore_stage_")
        || key.starts_with("scruple_onchain_restore_stage_");
    let suffixes: &[&str] = if is_stage_key {
        &["ecash_restore_stage", "onchain_restore_stage"]
    } else {
        &["ecash", "onchain"]
    };
    for suffix in suffixes {
        let base = sanitize_scruple_blob_key(&format!("scruple_{suffix}_{pk}"));
        if key == base || key.starts_with(&format!("{base}_")) {
            return true;
        }
    }
    false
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
        /// Optional portable SIP-0003 `xslsubA...` sub-seed envelope (takes precedence over `mnemonic` for both eCash and L1).
        #[serde(default)]
        subseed_token: Option<String>,
        /// Optional compartment storage namespace (`None` = root, `Some("sub{idx}")` = derived, `Some("imp_{cid}")` = imported).
        #[serde(default)]
        storage_namespace: Option<String>,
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
    DismissOutgoingToken {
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
        /// Optional portable SIP-0003 `xslsubA...` sub-seed envelope to restore standalone without `mnemonic`.
        #[serde(default)]
        subseed_token: Option<String>,
        /// Optional compartment storage namespace (`None` = root, `Some("sub{idx}")` = derived, `Some("imp_{cid}")` = imported).
        #[serde(default)]
        storage_namespace: Option<String>,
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
    // ── SIP-0003 Sub-Seed Compartment RPCs ─────────────────────────────────
    DeriveSubSeedToken {
        index: u32,
    },
    AllocateNextSubSeedToken,
    ConfirmNextSubseedIndex {
        next_index: u32,
    },
    ExportActiveSubSeedToken,
    // ── `xslms1:` Multisig QR Ceremony & Local M-of-N Vault Wizard RPCs ────
    ExportCosignerKeyShareQr {
        role: CosignerRole,
        label: String,
        account: u32,
        pool_size: u32,
    },
    CreatePairingInviteQr {
        vault_name: String,
        threshold: u8,
        total_keys: u8,
        initiator_role: CosignerRole,
        initiator_label: String,
        account: u32,
        pool_size: u32,
    },
    RespondToPairingInviteQr {
        invite_qr: String,
        role: CosignerRole,
        label: String,
    },
    VerifyCosignerQr {
        qr: String,
        #[serde(default)]
        expected_session_id_hex: Option<String>,
        #[serde(default)]
        expected_initiator_pk_hex: Option<String>,
        #[serde(default)]
        expected_pool_size: Option<u32>,
    },
    GenerateEphemeralBackupKey {
        account: u32,
        pool_size: u32,
        backup_reserve: u32,
    },
    ClearEphemeralBackupKeys,
    CreateMultisigVault {
        name: String,
        threshold: u8,
        account: u32,
        pool_size: u32,
        #[serde(default)]
        session_id_hex: Option<String>,
        cosigners: Vec<CreateVaultCosignerInput>,
        #[serde(default)]
        ephemeral_backup_ids: Vec<String>,
    },
    ExportFinalVaultQr {
        vault_id: String,
        compact: bool,
    },
    PreviewFinalVaultQr {
        qr: String,
    },
    ImportFinalVaultQr {
        qr: String,
    },
    EncodePartialTxQr {
        partial_tx_json: String,
    },
    DecodePartialTxQr {
        qr: String,
    },
    // ── Outgoing HTLC Creation & Invoice Management RPCs ───────────────────
    CreateHtlcInvoice {
        fed_id_hex: Option<String>,
        amount_grains: u64,
        hash_alg: HtlcHashAlgorithm,
        memo: String,
    },
    CreateHtlcNote {
        fed_id_hex: Option<String>,
        default_federation_id: Option<String>,
        amount_grains: u64,
        receiver_pk_hex: String,
        htlc_digest_hex: String,
        hash_alg: HtlcHashAlgorithm,
        locktime_offset_secs: u64,
        memo: String,
    },
    DeleteHtlcInvoice {
        htlc_digest_hex: String,
    },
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
        snapshot: Box<ScrupleProjectedSnapshot>,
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
    // ── SIP-0003 Sub-Seed Responses ────────────────────────────────────────
    SubSeedToken {
        index: u32,
        token: String,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    // ── `xslms1:` Multisig QR Responses ────────────────────────────────────
    QrPayload {
        raw: String,
        frames: Vec<String>,
    },
    PairingInviteCreated {
        raw: String,
        frames: Vec<String>,
        summary: PairingInviteSummary,
    },
    PairingResponseCreated {
        raw: String,
        frames: Vec<String>,
        invite: PairingInviteSummary,
        local_pubkey_hex: String,
    },
    VerifiedCosignerQr {
        cosigner: VerifiedCosignerQr,
    },
    EphemeralBackupKeyCreated {
        summary: EphemeralBackupKeySummary,
    },
    FinalVaultCreated {
        vault_id: String,
        security_code: String,
        compact_qr_raw: String,
        compact_qr_frames: Vec<String>,
        backup_json: String,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    FinalVaultQrPreview {
        preview: FinalVaultQrPreview,
    },
    DecodedPartialTxQr {
        partial_tx_json: String,
        inspection: PartialTxInspection,
    },
    // ── HTLC Responses ─────────────────────────────────────────────────────
    HtlcInvoiceCreated {
        invoice: CreatedHtlcInvoice,
        snapshot: Box<ScrupleProjectedSnapshot>,
    },
    HtlcNoteCreated {
        result: CreatedHtlcNote,
        snapshot: Box<ScrupleProjectedSnapshot>,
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

    #[test]
    fn rejects_obfuscated_numeric_ipv4_ipv4_translated_and_leading_dot_ssrf() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        for bad in [
            "https://127.1",
            "https://0177.0.0.1",
            "https://0x7f.0.0.1",
            "https://169.254.43518",
            "https://127.0.0.0x1",
            "https://[::ffff:0:127.0.0.1]",
            "https://[::ffff:0:7f00:1]",
            "https://.example.com",
            "https://a.-bad.example.com",
            "https://a.bad-.example.com",
        ] {
            assert!(
                validate_untrusted_gateway_url(bad, p).is_err(),
                "expected obfuscated/SSRF URL to be rejected: {bad}"
            );
        }
        assert!(is_non_public_ip(
            "::ffff:0:127.0.0.1".parse::<IpAddr>().unwrap()
        ));
        assert!(is_non_public_ip(
            "::ffff:0:7f00:1".parse::<IpAddr>().unwrap()
        ));
        for good in [
            "https://g1.mint.example.com",
            "https://xn--bcher-kva.example",
            "https://example.xn--p1ai",
        ] {
            assert!(
                validate_untrusted_gateway_url(good, p).is_ok(),
                "expected valid domain to be accepted: {good}"
            );
        }
    }

    #[test]
    fn truncate_utf8_bytes_respects_char_boundaries() {
        assert_eq!(truncate_utf8_bytes("hello", 10), "hello");
        assert_eq!(truncate_utf8_bytes("abcdef", 4), "abcd");
        assert_eq!(truncate_utf8_bytes("a€b", 3), "a");
        assert_eq!(truncate_utf8_bytes("a€b", 4), "a€");
        let crabs = "🦀".repeat(70);
        assert_eq!(truncate_utf8_bytes(&crabs, MAX_MEMO_LEN).len(), 256);
        let offset_crabs = format!("x{}", "🦀".repeat(70));
        assert_eq!(truncate_utf8_bytes(&offset_crabs, MAX_MEMO_LEN).len(), 253);
    }

    #[test]
    fn decodes_htlc_sha256_lock_offline_and_rejects_unknown_lock_tags() {
        let fed = [0x33u8; 32];
        let digest = [0xaa; 32];
        let rx = [0xbb; PK_LEN];
        let rf = [0xcc; PK_LEN];

        let build_htlc = |tag: u8| {
            let mut bytes = Vec::with_capacity(HTLC_LOCK_WIRE_LEN);
            bytes.push(tag);
            bytes.extend_from_slice(&digest);
            bytes.extend_from_slice(&rx);
            bytes.extend_from_slice(&1_900_000_000u64.to_le_bytes());
            bytes.extend_from_slice(&rf);
            bytes
        };

        let blake3_tok = encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "",
            &[CompactNoteInput {
                tree_id: 0,
                leaf_index: 3,
                amount: 9_000,
                secret: [0x44u8; 32],
                lock_desc: Some(build_htlc(LOCK_TAG_HTLC)),
            }],
        )
        .unwrap();
        let sha_tok = encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "",
            &[CompactNoteInput {
                tree_id: 0,
                leaf_index: 3,
                amount: 9_000,
                secret: [0x44u8; 32],
                lock_desc: Some(build_htlc(LOCK_TAG_HTLC_SHA256)),
            }],
        )
        .unwrap();

        let dec_blake3 = decode_token_offline(&blake3_tok).unwrap();
        let dec_sha = decode_token_offline(&sha_tok).unwrap();
        match &dec_sha.notes[0].lock {
            DecodedLock::HtlcSha256 {
                htlc_digest_hex,
                receiver_pk_hex,
                locktime,
                refund_pk_hex,
                lock_hash_hex,
            } => {
                assert_eq!(htlc_digest_hex, &hex::encode(digest));
                assert_eq!(receiver_pk_hex, &hex::encode(rx));
                assert_eq!(*locktime, 1_900_000_000);
                assert_eq!(refund_pk_hex, &hex::encode(rf));
                // Domain separation: 0x03 lock_hash MUST differ from 0x02 lock_hash for identical fields.
                assert_ne!(lock_hash_hex, &dec_blake3.notes[0].lock_hash_hex);
            }
            other => panic!("expected HtlcSha256 lock, got {other:?}"),
        }

        // Unknown future lock tag 0x04 MUST fail closed rather than decoding as Bearer.
        let unknown_tok = encode_scash_token_v1(
            fed,
            "https://scruple.grownostr.org",
            "",
            &[CompactNoteInput {
                tree_id: 0,
                leaf_index: 4,
                amount: 9_000,
                secret: [0x55u8; 32],
                lock_desc: Some(build_htlc(0x04)),
            }],
        )
        .unwrap();
        let err = decode_token_offline(&unknown_tok).unwrap_err();
        assert!(err.to_string().contains("unsupported lock descriptor tag 0x04"));
    }

    #[test]
    fn strip_token_uri_prefix_handles_mixed_case_and_nested_prefixes() {
        assert_eq!(strip_token_uri_prefix("  scashAabc123  "), "scashAabc123");
        assert_eq!(strip_token_uri_prefix("SCASH:scashAabc123"), "scashAabc123");
        assert_eq!(strip_token_uri_prefix("SCASH://scashAabc123"), "scashAabc123");
        assert_eq!(
            strip_token_uri_prefix("SCRUPLE://ECASH/scashAabc123"),
            "scashAabc123"
        );
        assert_eq!(
            strip_token_uri_prefix("ScRuPlE:eCaSh:scashAabc123"),
            "scashAabc123"
        );
        assert_eq!(
            strip_token_uri_prefix("scruple://ecash/scash:ecash:scashAabc123"),
            "scashAabc123"
        );
    }

    #[test]
    fn storage_namespace_validation_rejects_injection_and_suffix_collisions() {
        assert_eq!(validate_storage_namespace(None).unwrap(), None);
        assert_eq!(
            validate_storage_namespace(Some("sub1")).unwrap(),
            Some("sub1".to_string())
        );
        assert_eq!(
            validate_storage_namespace(Some("imp_a1b2c3d4")).unwrap(),
            Some("imp_a1b2c3d4".to_string())
        );
        assert_eq!(
            validate_storage_namespace(Some("slot-42_A")).unwrap(),
            Some("slot-42_A".to_string())
        );

        let max_len_ok = "a".repeat(MAX_STORAGE_NAMESPACE_LEN);
        assert!(validate_storage_namespace(Some(&max_len_ok)).is_ok());

        for bad in [
            "",
            " ",
            "sub1 ",
            " sub1",
            "_bak",
            "_rev",
            "-sub1",
            "sub1__bak",
            "sub1__rev",
            "sub1.bak",
            "sub1.staging",
            "sub1.rev",
            "../root",
            "a/b",
            "a\\b",
            "sub:1",
            &"a".repeat(MAX_STORAGE_NAMESPACE_LEN + 1),
        ] {
            assert!(
                validate_storage_namespace(Some(bad)).is_err(),
                "storage_namespace {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn scruple_account_blob_key_matcher_covers_subseed_and_imported_compartments() {
        let pk = "a".repeat(64);
        let other_pk = "b".repeat(64);

        for owned in [
            format!("scruple_ecash_{pk}"),
            format!("scruple_ecash_{pk}__bak"),
            format!("scruple_ecash_{pk}__rev"),
            format!("scruple_onchain_{pk}"),
            format!("scruple_onchain_{pk}__bak"),
            format!("scruple_ecash_{pk}_sub1"),
            format!("scruple_ecash_{pk}_sub1__bak"),
            format!("scruple_ecash_{pk}_sub1__rev"),
            format!("scruple_onchain_{pk}_sub2"),
            format!("scruple_ecash_{pk}_imp_deadbeef"),
            format!("scruple_onchain_{pk}_imp_deadbeef__bak"),
            format!("scruple_ecash_restore_stage_{pk}"),
            format!("scruple_ecash_restore_stage_{pk}_sub1"),
            format!("scruple_onchain_restore_stage_{pk}_imp_deadbeef"),
        ] {
            assert!(
                matches_scruple_account_blob_key(&owned, &pk),
                "expected owned blob key {owned} to match"
            );
            assert!(
                !matches_scruple_account_blob_key(&owned, &other_pk),
                "key {owned} must not match another account"
            );
        }

        // Prefix-similar short account keys must never collide either.
        assert!(!matches_scruple_account_blob_key("scruple_ecash_alice2", "alice"));
        assert!(!matches_scruple_account_blob_key(
            "scruple_ecash_alice2_sub1",
            "alice"
        ));
        assert!(!matches_scruple_account_blob_key(
            "scruple_ecash_restore_stage_other",
            "restore"
        ));
    }

    #[test]
    fn restore_commit_marker_validation_enforces_namespace_isolation() {
        let pk = "c".repeat(64);
        let sub_keys = scruple_vault_keys(&pk, Some("sub1")).unwrap();
        let root_keys = scruple_vault_keys(&pk, None).unwrap();

        let valid_sub = ScrupleRestoreCommitMarker {
            storage_namespace: Some("sub1".into()),
            ecash_key: sub_keys.ecash_key.clone(),
            l1_key: sub_keys.l1_key.clone(),
            ecash_stage_key: Some(sub_keys.ecash_stage_key.clone()),
            l1_stage_key: Some(sub_keys.l1_stage_key.clone()),
        };
        assert_eq!(
            validate_restore_commit_marker(&pk, Some("sub1"), &valid_sub).unwrap(),
            sub_keys
        );
        // Sub-seed marker MUST fail when checked against root namespace!
        assert!(validate_restore_commit_marker(&pk, None, &valid_sub).is_err());

        // Tampered marker claiming sub1 namespace but pointing at root live vault MUST fail!
        let tampered = ScrupleRestoreCommitMarker {
            storage_namespace: Some("sub1".into()),
            ecash_key: root_keys.ecash_key.clone(),
            l1_key: root_keys.l1_key.clone(),
            ecash_stage_key: Some(sub_keys.ecash_stage_key.clone()),
            l1_stage_key: Some(sub_keys.l1_stage_key.clone()),
        };
        assert!(validate_restore_commit_marker(&pk, Some("sub1"), &tampered).is_err());
    }

    #[test]
    fn sip_0003_offline_inspector_matches_normative_vectors_and_rejects_malformed() {
        // SIP-0003 §3.6 normative test vectors
        const A1_TOKEN: &str = "xslsubAAQEAAABWn92CGnkCjd5NnzggqBeK-VCu4gHnmEUoxdy41lWLnFqzkd39vEQDiKW2KiwXiFR9dQGTaC92OHe0ypmtXupYToe9lA";
        const A2_TOKEN: &str = "xslsubAAQIAAADF_R6LnR3tNFOzh9aXx6QHNLUphCUkiGmoU0qOZR6igwEVDuf5Bgq-XQ8LJyLBJpsqGGlvi-PhBLpqaA7kvzQpDPVsOg";
        const B1_TOKEN: &str = "xslsubAAQEAAADdpX_NsIenK_CIWQ_HLRGyCgtodNE-VFvfCY84YGHNXLWcRfBX9mbMQwZggJTZOcRZyI6kpfeihbg7KWuUha0QA87XVQ";

        let a1 = inspect_sub_seed_token_offline(A1_TOKEN).expect("vector A1");
        let a2 = inspect_sub_seed_token_offline(A2_TOKEN).expect("vector A2");
        let b1 = inspect_sub_seed_token_offline(B1_TOKEN).expect("vector B1");
        assert_eq!(a1.subseed_index, 1);
        assert_eq!(a2.subseed_index, 2);
        assert_eq!(b1.subseed_index, 1);
        assert_eq!(a1.fingerprint_hex.len(), 8);
        assert_eq!(a1.compartment_id_hex.len(), 16);
        // Same slot index from different master seeds MUST produce distinct fingerprints & IDs.
        assert_ne!(a1.fingerprint_hex, b1.fingerprint_hex);
        assert_ne!(a1.compartment_id_hex, b1.compartment_id_hex);
        assert!(validate_storage_namespace(Some(&format!("imp_{}", a1.compartment_id_hex))).is_ok());

        // Strict no-trimming: leading/trailing whitespace MUST be rejected.
        assert!(inspect_sub_seed_token_offline(&format!(" {A1_TOKEN}")).is_err());
        assert!(inspect_sub_seed_token_offline(&format!("{A1_TOKEN}\n")).is_err());
        assert!(inspect_sub_seed_token_offline(&format!("{A1_TOKEN} ")).is_err());

        // Non-canonical trailing bits / standard base64 chars rejected.
        let non_canon = format!("{}B", &A1_TOKEN[..104]);
        assert_eq!(
            inspect_sub_seed_token_offline(&non_canon).unwrap_err(),
            "not canonical unpadded Base64url"
        );
        assert_eq!(
            inspect_sub_seed_token_offline(&A1_TOKEN.replace('-', "+")).unwrap_err(),
            "not canonical unpadded Base64url"
        );

        // Helper to craft a valid-checksum payload to verify checks behind checksum.
        let craft = |version: u8, idx: u32, seed: [u8; 64]| -> String {
            let mut payload = Vec::with_capacity(69);
            payload.push(version);
            payload.extend_from_slice(&idx.to_le_bytes());
            payload.extend_from_slice(&seed);
            let mut h = blake3::Hasher::new();
            h.update(DOMAIN_SUBSEED_TOKEN);
            h.update(&payload);
            let cs = h.finalize();
            let mut framed = payload;
            framed.extend_from_slice(&cs.as_bytes()[..4]);
            format!("{SUBSEED_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(framed))
        };

        // Checksum mismatch MUST trigger before version check.
        let mut bad_ver_bad_cs = craft(0x02, 1, [0x22; 64]).into_bytes();
        let last_idx = bad_ver_bad_cs.len() - 2;
        bad_ver_bad_cs[last_idx] = if bad_ver_bad_cs[last_idx] == b'Q' { b'g' } else { b'Q' };
        assert_eq!(
            inspect_sub_seed_token_offline(std::str::from_utf8(&bad_ver_bad_cs).unwrap()).unwrap_err(),
            "checksum mismatch"
        );

        // Unsupported version with valid checksum.
        assert_eq!(
            inspect_sub_seed_token_offline(&craft(0x02, 1, [0x22; 64])).unwrap_err(),
            "unsupported version"
        );
        // Slot 0 forbidden.
        assert!(
            inspect_sub_seed_token_offline(&craft(0x01, 0, [0x22; 64]))
                .unwrap_err()
                .contains("index 0")
        );
        // All-zero seed rejected.
        assert_eq!(
            inspect_sub_seed_token_offline(&craft(0x01, 1, [0x00; 64])).unwrap_err(),
            "sub-seed is all zero"
        );
    }

    #[test]
    fn htlc_hash_algorithm_tags_and_bolt11_sha256_vector() {
        use sha2::{Digest, Sha256};

        assert_eq!(HtlcHashAlgorithm::Blake3.lock_tag(), LOCK_TAG_HTLC);
        assert_eq!(HtlcHashAlgorithm::Sha256.lock_tag(), LOCK_TAG_HTLC_SHA256);

        // Standard BOLT-11 / SHA-256 payment hash vector: SHA-256(32 bytes of 0x00).
        let preimage = [0u8; 32];
        let digest: [u8; 32] = Sha256::digest(preimage).into();
        assert_eq!(
            hex::encode(digest),
            "66687aadf862bd776c8fc18b8e9f8e20089714856ee233b3902a591d0d5f2925"
        );
    }

    #[test]
    fn decode_token_offline_rejects_duplicate_positions_and_secrets() {
        let fed_id = [0x11u8; 32];
        let dup_pos = encode_scash_token_v1(
            fed_id,
            "https://mint.example.org",
            "",
            &[
                CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 7,
                    amount: 500,
                    secret: [0x22u8; 32],
                    lock_desc: None,
                },
                CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 7,
                    amount: 500,
                    secret: [0x33u8; 32],
                    lock_desc: None,
                },
            ],
        )
        .expect("encode dup_pos");
        assert!(
            decode_token_offline(&dup_pos)
                .unwrap_err()
                .to_string()
                .contains("duplicate note position")
        );

        let dup_secret = encode_scash_token_v1(
            fed_id,
            "https://mint.example.org",
            "",
            &[
                CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 7,
                    amount: 500,
                    secret: [0x22u8; 32],
                    lock_desc: None,
                },
                CompactNoteInput {
                    tree_id: 1,
                    leaf_index: 8,
                    amount: 500,
                    secret: [0x22u8; 32],
                    lock_desc: None,
                },
            ],
        )
        .expect("encode dup_secret");
        assert!(
            decode_token_offline(&dup_secret)
                .unwrap_err()
                .to_string()
                .contains("duplicate note secret")
        );
    }
}
