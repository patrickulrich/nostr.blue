//! Pure-Rust Cashu wire DTOs, offline token parser (`cashuA`/`cashuB`), NUT-00
//! `hash_to_curve`, NUT-11 P2PK/Schnorr helpers, and Web Worker RPC protocol
//! shared across `nostrblue-cashu-engine`, `nostrblue-cashu-wasm`, and
//! `nostrblue-wallets-ui`.
//!
//! Zero `cdk`, `cashu`, `cdk-common`, `ciborium`, or `lightning` dependencies.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::{alphabet, Engine as _};
use secp256k1::{Keypair, Parity, PublicKey, Secp256k1, SecretKey, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::nips::cashu_req::{cbor_decode, CborValue};

// ============================================================================
// Core Cashu Enums & Value Types
// ============================================================================

/// Cashu currency unit (CDK-free mirror of `cdk::nuts::CurrencyUnit`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CashuCurrencyUnit {
    #[default]
    Sat,
    Msat,
    Usd,
    Eur,
    Auth,
    Custom(String),
}

impl CashuCurrencyUnit {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Sat => "sat",
            Self::Msat => "msat",
            Self::Usd => "usd",
            Self::Eur => "eur",
            Self::Auth => "auth",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn from_unit_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sat" | "" => Self::Sat,
            "msat" => Self::Msat,
            "usd" => Self::Usd,
            "eur" => Self::Eur,
            "auth" => Self::Auth,
            other => Self::Custom(other.to_string()),
        }
    }
}

impl fmt::Display for CashuCurrencyUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CashuCurrencyUnit {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::from_unit_str(s))
    }
}

/// Proof state enum aligned with CDK's `State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CashuProofState {
    #[default]
    Unspent,
    Pending,
    Reserved,
    PendingSpent,
    Spent,
}

impl CashuProofState {
    pub fn is_spendable(&self) -> bool {
        matches!(self, Self::Unspent)
    }

    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending | Self::Reserved | Self::PendingSpent)
    }
}

/// Mint quote state (CDK-free mirror of `cdk::nuts::MintQuoteState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CashuMintQuoteState {
    Unpaid,
    Paid,
    Issued,
}

/// Melt quote state (CDK-free mirror of `cdk::nuts::MeltQuoteState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CashuMeltQuoteState {
    Unpaid,
    Pending,
    Paid,
    Unknown,
    Failed,
}

/// DLEQ proof data (NUT-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuDleqData {
    pub e: String,
    pub s: String,
    pub r: String,
}

/// Serializable Cashu proof DTO (NIP-60 / Worker wire format).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuProofDto {
    #[serde(default)]
    pub id: String,
    pub amount: u64,
    pub secret: String,
    #[serde(default, rename = "C", alias = "c")]
    pub c: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dleq: Option<CashuDleqData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2pk_e: Option<String>,
    #[serde(default)]
    pub state: CashuProofState,
}

impl fmt::Debug for CashuProofDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CashuProofDto")
            .field("id", &self.id)
            .field("amount", &self.amount)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// Serializable CDK `ProofInfo` DTO (includes mint URL, unit, state, operation ID, spending condition flag).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuProofInfoDto {
    pub proof: CashuProofDto,
    pub y_hex: String,
    pub mint_url: String,
    pub state: CashuProofState,
    pub unit: String,
    pub used_by_operation: Option<String>,
    pub has_spending_condition: bool,
}

/// Partitioned non-spent proofs for a mint (strictly unspent vs protected in-flight).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuNonSpentPartitionDto {
    pub unspent: Vec<CashuProofDto>,
    pub non_unspent: Vec<CashuProofInfoDto>,
    pub protected_secrets: Vec<String>,
}

/// Mint quote wire DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMintQuoteDto {
    pub quote_id: String,
    pub invoice: String,
    pub amount: Option<u64>,
    pub expiry: u64,
    pub state: CashuMintQuoteState,
    pub amount_paid: u64,
    pub amount_issued: u64,
    pub mint_url: String,
    pub has_secret_key: bool,
}

/// Melt quote wire DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMeltQuoteDto {
    pub quote_id: String,
    pub invoice: String,
    pub amount: u64,
    pub fee_reserve: u64,
    pub expiry: u64,
    pub state: CashuMeltQuoteState,
    pub payment_proof: Option<String>,
    pub mint_url: String,
}

/// Mint info wire DTO.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMintInfoDto {
    pub name: Option<String>,
    pub description: Option<String>,
    pub description_long: Option<String>,
    pub supported_nuts: Vec<u8>,
    pub contact: Vec<(String, String)>,
    pub motd: Option<String>,
    pub version: Option<String>,
    pub supports_mpp: bool,
    pub supports_nut07: bool,
    pub supports_onchain_mint: bool,
    pub supports_onchain_melt: bool,
    pub supports_bolt12_melt: bool,
    /// NUT-05 supported melt `(method, unit)` pairs (lowercase), empty when melting is disabled.
    #[serde(default)]
    pub melt_methods: Vec<(String, String)>,
}

/// Keyset info wire DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuKeysetInfoDto {
    pub id: String,
    pub unit: String,
    pub active: bool,
    pub input_fee_ppk: u64,
    pub final_expiry: Option<u64>,
}

/// NUT-11 / NUT-10 spending conditions specification sent to the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuSpendingConditionsSpec {
    /// Primary 66-char compressed hex P2PK pubkey.
    pub data_pubkey_hex: String,
    pub locktime: Option<u64>,
    pub pubkeys_hex: Option<Vec<String>>,
    pub refund_keys_hex: Option<Vec<String>>,
    pub num_sigs: Option<u64>,
    /// `"SIG_INPUTS"` (default) or `"SIG_ALL"`.
    pub sig_all: bool,
    pub num_sigs_refund: Option<u64>,
}

/// Result of preparing/confirming a send inside the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuSendResultDto {
    pub token_string: String,
    pub operation_id: String,
    pub sent_proofs: Vec<CashuProofDto>,
    /// Canonical CDK JSON serialization for each sent proof (used by NIP-61 `proof` tags
    /// and NUT-18 payment-request payloads).
    #[serde(default)]
    pub sent_proofs_json: Vec<String>,
    pub fee_sats: u64,
    #[serde(default)]
    pub non_spent: CashuNonSpentPartitionDto,
}

/// Result of receiving a token or proofs inside the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuReceiveResultDto {
    pub amount: u64,
    pub mint_url: String,
    pub unit: String,
    pub new_proofs: Vec<CashuProofDto>,
}

/// P2PK lock summary inside a token preview.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuP2pkLockDto {
    pub lock_pubkey_hex: String,
    pub is_ours: bool,
    pub is_p2bk: bool,
}

/// Preview metadata for an incoming Cashu token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuTokenPreviewDto {
    pub mint_url: String,
    pub value: u64,
    pub unit: String,
    pub memo: Option<String>,
    pub redeem_fee: Option<u64>,
    pub proof_count: usize,
    pub is_new_mint: bool,
    pub p2pk_locked: Option<CashuP2pkLockDto>,
}

/// Melt fee preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMeltFeePreviewDto {
    pub quote_amount: u64,
    pub fee_reserve: u64,
    pub swap_fee: u64,
    pub input_fee: u64,
    pub total_fee: u64,
    pub total_max_fee: u64,
    pub total_deducted: u64,
}

/// Finalized melt outcome from the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMeltOutcomeDto {
    pub state: CashuMeltQuoteState,
    pub amount: u64,
    pub fee_paid: u64,
    pub preimage: Option<String>,
    #[serde(default)]
    pub non_spent: CashuNonSpentPartitionDto,
}

/// Input leg for concurrent multi-mint MPP melt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMppLegInput {
    pub mint_url: String,
    pub quote_id: String,
    pub amount: u64,
    pub fee_reserve: u64,
}

/// Per-leg result from concurrent MPP melt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMppLegResult {
    pub mint_url: String,
    pub quote_id: String,
    pub paid: bool,
    pub amount: u64,
    pub fee_paid: u64,
    pub preimage: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub proofs_used: Vec<CashuProofDto>,
}

/// NUT-30 on-chain melt fee option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuOnchainFeeOptionDto {
    pub quote_id: String,
    pub fee_index: u64,
    pub fee_reserve_sats: u64,
    pub estimated_blocks: u32,
}

/// NUT-07 proof state entry keyed by `Y` point hex.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuProofStateEntry {
    pub y_hex: String,
    pub state: CashuProofState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<String>,
}

/// Pending outbound send saga summary for Wallet Health UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuPendingSendSagaDto {
    pub operation_id: String,
    pub mint_url: String,
    pub amount_sats: u64,
    pub memo: Option<String>,
    pub created_at: u64,
    pub is_bearer: bool,
}

/// Native pending transaction entry for `recovery_union`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuNativePendingTxDto {
    pub mint_url: String,
    pub quote_id: Option<String>,
    pub direction_incoming: bool,
}

/// Saga recovery counts returned by the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuSagaRecoveryDto {
    pub wallets_checked: usize,
    pub recovered: usize,
    pub compensated: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// Result of NUT-09 seed restore for one mint (across its unit wallets).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMintRestoreDto {
    pub restored_by_unit: Vec<(String, Vec<CashuProofDto>)>,
    pub total_unspent_sats: u64,
    pub errors: Vec<String>,
}

/// Result of minting all unissued quotes for a mint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMintedQuotesDto {
    pub total_sats: u64,
    pub minted_proofs: Vec<(String, Vec<CashuProofDto>)>,
    pub completed_quote_ids: Vec<String>,
}

/// Result of finalizing pending melts for a mint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuFinalizeMeltsDto {
    pub quotes_finalized: usize,
    pub change_proofs: Vec<CashuProofDto>,
}

/// Wallet health snapshot data loaded from engine localstore.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuHealthStoreSnapshotDto {
    pub incomplete_saga_count: usize,
    pub saga_created_at: HashMap<String, u64>,
    pub pending_sends: Vec<CashuPendingSendSagaDto>,
    pub non_unspent_proofs: Vec<CashuProofInfoDto>,
}

/// Structured Cashu engine error kind (preserves CDK error semantics across Worker IPC).
#[derive(Clone, Debug, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CashuErrorKind {
    Generic,
    TokenAlreadySpent,
    TokenPending,
    P2pkConditionsNotMet,
    UnknownQuote,
    InsufficientFunds,
    MintConnection,
    Database,
    NotInitialized,
}

/// Serializable error returned across `CashuWorkerOutcome::Err`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuEngineError {
    pub kind: CashuErrorKind,
    pub message: String,
}

impl CashuEngineError {
    pub fn new(kind: CashuErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn generic(message: impl Into<String>) -> Self {
        Self::new(CashuErrorKind::Generic, message)
    }

    pub fn is_token_already_spent(&self) -> bool {
        if self.kind == CashuErrorKind::TokenAlreadySpent {
            return true;
        }
        if self.kind == CashuErrorKind::TokenPending {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("already spent") || lower.contains("already redeemed")
    }

    pub fn is_token_pending(&self) -> bool {
        if self.kind == CashuErrorKind::TokenPending {
            return true;
        }
        if self.kind == CashuErrorKind::TokenAlreadySpent {
            return false;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("token pending")
            || lower.contains("proof pending")
            || lower.contains("token is pending")
    }

    pub fn is_p2pk_unlock_error(&self) -> bool {
        if self.kind == CashuErrorKind::P2pkConditionsNotMet {
            return true;
        }
        let lower = self.message.to_ascii_lowercase();
        lower.contains("p2pk")
            || lower.contains("spending conditions not met")
            || lower.contains("signature missing or invalid")
    }
}

impl fmt::Display for CashuEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

// ============================================================================
// Pure-Rust Cashu Crypto & Offline Token Parsing (NUT-00 / NUT-11)
// ============================================================================

const HASH_TO_CURVE_DOMAIN: &[u8] = b"Secp256k1_HashToCurve_Cashu_";

/// NUT-00 `hash_to_curve(message)`: returns the 33-byte compressed SEC1 point `Y`.
pub fn cashu_hash_to_curve(message: &[u8]) -> Result<[u8; 33], String> {
    let mut h = Sha256::new();
    h.update(HASH_TO_CURVE_DOMAIN);
    h.update(message);
    let msg_hash: [u8; 32] = h.finalize().into();

    for counter in 0u32..65_536 {
        let mut h2 = Sha256::new();
        h2.update(msg_hash);
        h2.update(counter.to_le_bytes());
        let candidate: [u8; 32] = h2.finalize().into();
        if let Ok(xonly) = XOnlyPublicKey::from_slice(&candidate) {
            let pk = PublicKey::from_x_only_public_key(xonly, Parity::Even);
            return Ok(pk.serialize());
        }
    }
    Err("Failed to find valid secp256k1 point in hash_to_curve".into())
}

/// Compute lowercase hex `Y` point for a Cashu proof secret string.
pub fn cashu_secret_to_y_hex(secret: &str) -> Result<String, String> {
    cashu_hash_to_curve(secret.as_bytes()).map(hex::encode)
}

/// Parse a Nostr pubkey (`npub1…`, 64-char x-only hex, or 66-char compressed SEC1 hex)
/// into a canonical 66-char lowercase compressed SEC1 hex pubkey (`02…`/`03…`).
pub fn parse_cashu_p2pk_pubkey_hex(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Empty P2PK public key".into());
    }
    if trimmed.len() > 5 && trimmed[..5].eq_ignore_ascii_case("npub1") {
        let pk = <nostr::key::PublicKey as nostr::nips::nip19::FromBech32>::from_bech32(trimmed)
            .map_err(|e| format!("Invalid npub public key: {e}"))?;
        let candidate = format!("02{}", pk.to_hex());
        let bytes = hex::decode(&candidate).map_err(|e| format!("Invalid pubkey hex: {e}"))?;
        PublicKey::from_slice(&bytes).map_err(|e| format!("Invalid secp256k1 pubkey: {e}"))?;
        return Ok(candidate);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() == 64 && lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        let candidate = format!("02{lower}");
        let bytes = hex::decode(&candidate).map_err(|e| format!("Invalid pubkey hex: {e}"))?;
        PublicKey::from_slice(&bytes).map_err(|e| format!("Invalid secp256k1 pubkey: {e}"))?;
        return Ok(candidate);
    }
    if lower.len() == 66 && lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(&lower).map_err(|e| format!("Invalid pubkey hex: {e}"))?;
        let pk = PublicKey::from_slice(&bytes)
            .map_err(|e| format!("Invalid compressed secp256k1 pubkey: {e}"))?;
        return Ok(hex::encode(pk.serialize()));
    }
    Err(format!(
        "Invalid P2PK public key format (expected npub, 64-char hex, or 66-char compressed hex; got {} chars)",
        trimmed.len()
    ))
}

/// Validate a 66-char compressed secp256k1 pubkey hex string.
pub fn is_valid_compressed_secp256k1_pubkey_hex(hex_str: &str) -> bool {
    let trimmed = hex_str.trim();
    if trimmed.len() != 66 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    hex::decode(trimmed)
        .ok()
        .and_then(|b| PublicKey::from_slice(&b).ok())
        .is_some()
}

/// Derive the 66-char compressed pubkey (`02`/`03` + 32-byte x) from a 64-char hex secret key.
pub fn derive_cashu_compressed_pubkey_hex(privkey_hex: &str) -> Result<String, String> {
    let bytes = hex::decode(privkey_hex.trim())
        .map_err(|e| format!("Invalid secret key hex: {e}"))?;
    let sk = SecretKey::from_slice(&bytes).map_err(|e| format!("Invalid secret key: {e}"))?;
    let secp = Secp256k1::new();
    let pk = PublicKey::from_secret_key(&secp, &sk);
    Ok(hex::encode(pk.serialize()))
}

/// Derive the NIP-61 P2PK pubkey (`02` + 32-byte x-only hex) from a 64-char hex secret key.
pub fn derive_nutzap_p2pk_pubkey_hex(privkey_hex: &str) -> Result<String, String> {
    let bytes = hex::decode(privkey_hex.trim())
        .map_err(|e| format!("Invalid wallet privkey hex: {e}"))?;
    let sk = SecretKey::from_slice(&bytes).map_err(|e| format!("Invalid wallet privkey: {e}"))?;
    let secp = Secp256k1::new();
    let pk = PublicKey::from_secret_key(&secp, &sk);
    let (xonly, _) = pk.x_only_public_key();
    Ok(format!("02{}", hex::encode(xonly.serialize())))
}

/// Sign a Cashu NUT-11 message (`SHA256(msg)` + BIP-340 Schnorr) matching `cdk::nuts::SecretKey::sign`.
pub fn sign_cashu_message_schnorr(privkey_hex: &str, msg: &[u8]) -> Result<String, String> {
    let bytes = hex::decode(privkey_hex.trim())
        .map_err(|e| format!("Invalid secret key hex: {e}"))?;
    let sk = SecretKey::from_slice(&bytes).map_err(|e| format!("Invalid secret key: {e}"))?;
    let secp = Secp256k1::new();
    let keypair = Keypair::from_secret_key(&secp, &sk);
    let digest: [u8; 32] = Sha256::digest(msg).into();
    let sig = secp.sign_schnorr_no_aux_rand(&digest, &keypair);
    Ok(sig.to_string())
}

/// Decoded offline summary of a Cashu V3 (`cashuA…`) or V4 (`cashuB…`) token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCashuTokenOffline {
    pub mint_url: String,
    pub unit: CashuCurrencyUnit,
    pub memo: Option<String>,
    pub total_amount: u64,
    pub secrets: Vec<String>,
}

/// Strip an optional NUT-00 `cashu:` (or `cashu://`) URI scheme prefix
/// case-insensitively without modifying bare `cashuA…` / `cashuB…` tokens.
pub fn strip_cashu_uri_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cashu:"))
    {
        let rest = &trimmed[6..];
        rest.strip_prefix("//").unwrap_or(rest)
    } else {
        trimmed
    }
}

/// Decode a Cashu V3 (`cashuA…`) or V4 (`cashuB…`) token strictly offline without `cdk`.
/// Accepts an optional NUT-00 `cashu:` / `cashu://` URI prefix.
pub fn decode_cashu_token_offline(raw: &str) -> Result<DecodedCashuTokenOffline, String> {
    let cleaned_all: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let cleaned = strip_cashu_uri_prefix(&cleaned_all);
    if cleaned.is_empty() {
        return Err("Token string is empty".into());
    }
    let cfg = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);

    if let Some(b64) = cleaned.strip_prefix("cashuA") {
        let bytes = GeneralPurpose::new(&alphabet::URL_SAFE, cfg)
            .decode(b64)
            .or_else(|_| GeneralPurpose::new(&alphabet::STANDARD, cfg).decode(b64))
            .map_err(|e| format!("Invalid cashuA base64: {e}"))?;
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("Invalid cashuA JSON: {e}"))?;
        let token_arr = json
            .get("token")
            .and_then(|v| v.as_array())
            .ok_or("cashuA missing 'token' array")?;
        if token_arr.is_empty() {
            return Err("cashuA token array is empty".into());
        }
        let mut mint_url: Option<String> = None;
        let mut total_amount = 0u64;
        let mut secrets = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in token_arr {
            let m = entry
                .get("mint")
                .and_then(|v| v.as_str())
                .ok_or("cashuA entry missing 'mint'")?;
            match &mint_url {
                None => mint_url = Some(m.to_string()),
                Some(prev) if prev != m => {
                    return Err("Multi-mint cashuA tokens are unsupported".into());
                }
                _ => {}
            }
            let proofs = entry
                .get("proofs")
                .and_then(|v| v.as_array())
                .ok_or("cashuA entry missing 'proofs'")?;
            for p in proofs {
                let amt = p
                    .get("amount")
                    .and_then(|v| v.as_u64())
                    .ok_or("cashuA proof missing 'amount'")?;
                let sec = p
                    .get("secret")
                    .and_then(|v| v.as_str())
                    .ok_or("cashuA proof missing 'secret'")?;
                if !seen.insert(sec.to_string()) {
                    return Err("Duplicate proof in cashuA token".into());
                }
                total_amount = total_amount
                    .checked_add(amt)
                    .ok_or("cashuA token amount overflow")?;
                secrets.push(sec.to_string());
            }
        }
        let unit = json
            .get("unit")
            .and_then(|v| v.as_str())
            .map(CashuCurrencyUnit::from_unit_str)
            .unwrap_or_default();
        let memo = json
            .get("memo")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        return Ok(DecodedCashuTokenOffline {
            mint_url: mint_url.ok_or("cashuA missing mint URL")?,
            unit,
            memo,
            total_amount,
            secrets,
        });
    }

    if let Some(b64) = cleaned.strip_prefix("cashuB") {
        let bytes = GeneralPurpose::new(&alphabet::URL_SAFE, cfg)
            .decode(b64)
            .or_else(|_| GeneralPurpose::new(&alphabet::STANDARD, cfg).decode(b64))
            .map_err(|e| format!("Invalid cashuB base64: {e}"))?;
        let cbor = cbor_decode(&bytes).map_err(|e| format!("Invalid cashuB CBOR: {e}"))?;
        let mint_url = cbor
            .map_get_str("m")
            .and_then(CborValue::as_str)
            .ok_or("cashuB missing 'm' (mint URL)")?
            .to_string();
        let unit = cbor
            .map_get_str("u")
            .and_then(CborValue::as_str)
            .map(CashuCurrencyUnit::from_unit_str)
            .unwrap_or_default();
        let memo = cbor
            .map_get_str("d")
            .and_then(CborValue::as_str)
            .map(str::to_string);
        let groups = cbor
            .map_get_str("t")
            .and_then(CborValue::as_array)
            .ok_or("cashuB missing 't' (token groups)")?;
        let mut total_amount = 0u64;
        let mut secrets = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for g in groups {
            let proofs = g
                .map_get_str("p")
                .and_then(CborValue::as_array)
                .ok_or("cashuB group missing 'p' (proofs)")?;
            for p in proofs {
                let amt = p
                    .map_get_str("a")
                    .and_then(CborValue::as_u64)
                    .ok_or("cashuB proof missing 'a' (amount)")?;
                let sec = p
                    .map_get_str("s")
                    .and_then(CborValue::as_str)
                    .ok_or("cashuB proof missing 's' (secret)")?;
                if !seen.insert(sec.to_string()) {
                    return Err("Duplicate proof in cashuB token".into());
                }
                total_amount = total_amount
                    .checked_add(amt)
                    .ok_or("cashuB token amount overflow")?;
                secrets.push(sec.to_string());
            }
        }
        return Ok(DecodedCashuTokenOffline {
            mint_url,
            unit,
            memo,
            total_amount,
            secrets,
        });
    }

    Err("Invalid token format: must start with 'cashuA' or 'cashuB'".into())
}

// ============================================================================
// Cashu Engine Worker RPC Protocol
// ============================================================================

/// RPC requests dispatched from `crates/wallets-ui::stores::cashu` to either the
/// native in-process `CashuEngineHost` (`cashu_native`) or the lazy Web Worker
/// `/cashu-worker.js` (`crates/cashu-wasm`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CashuWorkerRequest {
    // --- Lifecycle & Localstore ---
    Init {
        seed_hex: String,
        account_pubkey_hex: Option<String>,
        seed_tag: Option<String>,
        initial_mints: Vec<String>,
        proxy_url: Option<String>,
        /// Native data directory path (unused on wasm32).
        data_dir: Option<String>,
        /// Web host `localStorage` already recorded global legacy DB claim.
        legacy_claimed_on_host: bool,
        /// Web host `localStorage` already recorded legacy per-account claim.
        legacy_per_account_claimed_on_host: bool,
    },
    Close,
    HasMint {
        mint_url: String,
    },
    AddMint {
        mint_url: String,
    },
    RemoveMint {
        mint_url: String,
    },
    ListMints,
    GetBalances,
    ListAllNonSpentProofs,
    GetNonSpentPartition {
        mint_url: String,
        unit: String,
    },
    GetLocalProofStates,
    InjectProofs {
        mint_url: String,
        #[serde(default)]
        unit: String,
        proofs: Vec<CashuProofDto>,
        #[serde(default)]
        validate_format: bool,
    },
    RemoveMintQuote {
        quote_id: String,
    },
    RemoveMeltQuote {
        quote_id: String,
    },
    // Localstore JSON extra KV slots (sync_state, pending_events, pending_mint_secrets,
    // in_flight_melts, nutzap_settings, pending_nutzaps)
    LoadExtraJson {
        slot: String,
    },
    SaveExtraJson {
        slot: String,
        json: String,
    },
    RemovePendingEvent {
        event_id: String,
    },

    // --- Mint Info, Validation, Keysets & Counters ---
    FetchMintInfo {
        mint_url: String,
        read_only: bool,
        proxy_url: Option<String>,
    },
    FetchMintKeysets {
        mint_url: String,
        read_only: bool,
        #[serde(default)]
        cache_only: bool,
        proxy_url: Option<String>,
    },
    CheckKeysetCollisions {
        new_mint_url: String,
        extra_known_keysets: HashMap<String, String>,
        proxy_url: Option<String>,
    },
    BackupMintCounters {
        mint_url: String,
    },
    RestoreMintCounters {
        mint_url: String,
        counters: Vec<(String, u64)>,
    },

    // --- Send, Swap, Build Token ---
    EstimateSendFee {
        mint_url: String,
        amount: u64,
        proofs: Vec<CashuProofDto>,
    },
    SendTokens {
        mint_url: String,
        #[serde(default)]
        unit: String,
        amount: u64,
        proofs: Vec<CashuProofDto>,
        conditions: Option<CashuSpendingConditionsSpec>,
        signing_keys_hex: Vec<String>,
        use_p2bk: bool,
        include_fee: bool,
        exact_amount: bool,
        memo: Option<String>,
        rebind_saga_operation: bool,
    },
    RevokeSend {
        mint_url: String,
        operation_id: String,
    },
    CheckSendStatus {
        mint_url: String,
        operation_id: String,
    },
    SwapProofs {
        mint_url: String,
        #[serde(default)]
        unit: String,
        proofs: Vec<CashuProofDto>,
        amount: Option<u64>,
        conditions: Option<CashuSpendingConditionsSpec>,
        include_fee: bool,
        batch_size: usize,
        #[serde(default)]
        split_target_none: bool,
    },
    BuildTokenFromProofs {
        mint_url: String,
        proofs: Vec<CashuProofDto>,
        memo: Option<String>,
        unit: String,
    },

    // --- Receive, Preview, Mostro Escrow ---
    PreviewToken {
        token_str: String,
        our_pubkeys_hex: Vec<String>,
        signing_keys_hex: Vec<String>,
    },
    ReceiveToken {
        token_str: String,
        signing_keys_hex: Vec<String>,
        preimages: Vec<String>,
        /// When `true`, enforce `Wallet::verify_token_dleq` on all token proofs before redeeming.
        #[serde(default)]
        verify_dleq: bool,
    },
    ReceiveProofs {
        mint_url: String,
        #[serde(default)]
        unit: String,
        proofs: Vec<CashuProofDto>,
        signing_keys_hex: Vec<String>,
        preimages: Vec<String>,
        memo: Option<String>,
    },
    ReceiveProofsJson {
        mint_url: String,
        #[serde(default)]
        unit: String,
        proofs_json: Vec<String>,
        signing_keys_hex: Vec<String>,
        preimages: Vec<String>,
        memo: Option<String>,
    },
    SweepEscrowToken {
        token_str: String,
        external_sigs: Vec<(String, String)>,
        trade_secret_hex: String,
        mint_url_hint: Option<String>,
        signing_keys_hex: Vec<String>,
    },

    // --- Lightning Mint / Melt & MPP ---
    CreateMintQuote {
        mint_url: String,
        amount: u64,
        description: Option<String>,
    },
    CheckMintQuoteStatus {
        mint_url: String,
        quote_id: String,
        /// Optional method for NUT-20 key search fallback (`"bolt11"` or `"onchain"`).
        key_search_method: Option<String>,
    },
    MintFromQuote {
        mint_url: String,
        quote_id: String,
    },
    CreateMeltQuote {
        mint_url: String,
        invoice: String,
        is_bolt12: bool,
        amountless_msat: Option<u64>,
        mpp_amount_msat: Option<u64>,
    },
    CheckMeltQuoteStatus {
        mint_url: String,
        quote_id: String,
    },
    PreviewMeltFees {
        mint_url: String,
        quote_id: String,
        proofs: Vec<CashuProofDto>,
    },
    ExecuteMelt {
        mint_url: String,
        quote_id: String,
        proofs: Vec<CashuProofDto>,
    },
    ExecuteMppMelt {
        legs: Vec<CashuMppLegInput>,
    },

    // --- NUT-30 On-Chain ---
    CreateOnchainDepositQuote {
        mint_url: String,
        amount: Option<u64>,
    },
    CheckOnchainDeposit {
        mint_url: String,
        quote_id: String,
    },
    MintOnchainDeposit {
        mint_url: String,
        quote_id: String,
    },
    GetOnchainMeltFeeOptions {
        mint_url: String,
        address: String,
        amount_sats: u64,
    },
    SelectOnchainMeltQuote {
        mint_url: String,
        address: String,
        amount_sats: u64,
        fee_option: CashuOnchainFeeOptionDto,
    },

    // --- NUT-07 / NUT-09 / Sagas / Recovery ---
    CheckProofsSpent {
        mint_url: String,
        proofs: Vec<CashuProofDto>,
        fallback_individual: bool,
    },
    CheckProofStatesByYs {
        mint_url: String,
        y_hexes: Vec<String>,
        proxy_url: Option<String>,
    },
    CheckAllPendingProofs {
        mint_url: String,
    },
    RecoverIncompleteSagas {
        mint_urls: Vec<String>,
    },
    ReleaseOrphanedMintQuoteReservations,
    MintAllPendingQuotesForMint {
        mint_url: String,
    },
    FinalizePendingMelts {
        mint_url: String,
    },
    RestoreWalletProofs {
        mint_url: String,
    },
    GetUnspentProofs {
        mint_url: String,
    },
    GetAllWalletsUnspentProofs,
    LoadWalletHealthSnapshot,
    ListPendingNativeTransactions,
    MarkProofsSpentInDb {
        mint_url: String,
        y_hexes: Vec<String>,
    },
    RevertProofsUnspentInDb {
        mint_url: String,
        y_hexes: Vec<String>,
    },
    UpdateProofStatesInDb {
        mint_url: String,
        y_hexes: Vec<String>,
        state: CashuProofState,
    },
}

/// Typed response returned by `CashuEngineHost::dispatch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CashuWorkerResponse {
    Unit,
    InitOutcome {
        legacy_claim_stamp: Option<String>,
    },
    Bool { value: bool },
    U64 { value: u64 },
    String { value: String },
    StringOpt { value: Option<String> },
    Strings { values: Vec<String> },
    Balances { balances: Vec<(String, u64)> },
    ProofInfos { proofs: Vec<CashuProofInfoDto> },
    Proofs { proofs: Vec<CashuProofDto> },
    AllWalletsProofs { wallets: Vec<(String, String, Vec<CashuProofDto>)> },
    NonSpentPartition { partition: CashuNonSpentPartitionDto },
    LocalProofStates {
        non_unspent: HashMap<String, CashuProofState>,
        spent_secrets: Vec<String>,
    },
    MintInfo { info: Option<CashuMintInfoDto> },
    Keysets { keysets: Vec<CashuKeysetInfoDto> },
    KeysetCollisions { collisions: Vec<(String, String)> },
    Counters { counters: Vec<(String, u64)> },
    SendResult { result: CashuSendResultDto },
    SendClaimed { claimed: bool },
    TokenPreview { preview: CashuTokenPreviewDto },
    ReceiveResult { result: CashuReceiveResultDto },
    MintQuote { quote: CashuMintQuoteDto },
    MeltQuote { quote: CashuMeltQuoteDto },
    MeltFeePreview { preview: CashuMeltFeePreviewDto },
    MeltOutcome { outcome: CashuMeltOutcomeDto },
    MppMeltResults { legs: Vec<CashuMppLegResult> },
    OnchainFeeOptions { options: Vec<CashuOnchainFeeOptionDto> },
    ProofStates { states: Vec<CashuProofStateEntry> },
    SagaRecovery { result: CashuSagaRecoveryDto },
    MintedQuotes { result: CashuMintedQuotesDto },
    FinalizeMelts { result: CashuFinalizeMeltsDto },
    MintRestore { result: CashuMintRestoreDto },
    HealthSnapshot { snapshot: CashuHealthStoreSnapshotDto },
    PendingNativeTxs { txs: Vec<CashuNativePendingTxDto> },
}

/// Top-level RPC result envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CashuWorkerOutcome {
    Ok { response: CashuWorkerResponse },
    Err { error: CashuEngineError },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_to_curve_is_deterministic_valid_compressed_point() {
        let y = cashu_hash_to_curve(b"test-secret-001").expect("hash_to_curve");
        assert_eq!(y[0], 0x02);
        assert!(PublicKey::from_slice(&y).is_ok());
        assert_eq!(y, cashu_hash_to_curve(b"test-secret-001").unwrap());
    }

    #[test]
    fn decode_cashu_v3_and_v4_offline() {
        // V3 JSON token
        let v3_json = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [
                    {"id": "009a1f293253e41e", "amount": 8, "secret": "sec1", "C": "02".to_string() + &"11".repeat(32)},
                    {"id": "009a1f293253e41e", "amount": 4, "secret": "sec2", "C": "02".to_string() + &"22".repeat(32)}
                ]
            }],
            "unit": "sat",
            "memo": "coffee"
        });
        let v3_tok = format!(
            "cashuA{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&v3_json).unwrap())
        );
        let parsed = decode_cashu_token_offline(&v3_tok).expect("decode v3");
        assert_eq!(parsed.mint_url, "https://mint.example.com");
        assert_eq!(parsed.unit, CashuCurrencyUnit::Sat);
        assert_eq!(parsed.memo.as_deref(), Some("coffee"));
        assert_eq!(parsed.total_amount, 12);
        assert_eq!(parsed.secrets, vec!["sec1", "sec2"]);

        // V4 CBOR token
        use crate::nips::cashu_req::cbor_encode;
        let v4_cbor = CborValue::Map(vec![
            (CborValue::Text("m".into()), CborValue::Text("https://v4.mint".into())),
            (CborValue::Text("u".into()), CborValue::Text("sat".into())),
            (CborValue::Text("d".into()), CborValue::Text("hello".into())),
            (
                CborValue::Text("t".into()),
                CborValue::Array(vec![CborValue::Map(vec![
                    (CborValue::Text("i".into()), CborValue::Bytes(vec![0, 1, 2, 3, 4, 5, 6, 7])),
                    (
                        CborValue::Text("p".into()),
                        CborValue::Array(vec![CborValue::Map(vec![
                            (CborValue::Text("a".into()), CborValue::Unsigned(21)),
                            (CborValue::Text("s".into()), CborValue::Text("v4-sec".into())),
                            (CborValue::Text("c".into()), CborValue::Bytes(vec![2u8; 33])),
                        ])]),
                    ),
                ])]),
            ),
        ]);
        let mut raw = Vec::new();
        cbor_encode(&v4_cbor, &mut raw);
        let v4_tok = format!(
            "cashuB{}",
            base64::engine::general_purpose::URL_SAFE.encode(raw)
        );
        let parsed_v4 = decode_cashu_token_offline(&v4_tok).expect("decode v4");
        assert_eq!(parsed_v4.mint_url, "https://v4.mint");
        assert_eq!(parsed_v4.unit, CashuCurrencyUnit::Sat);
        assert_eq!(parsed_v4.memo.as_deref(), Some("hello"));
        assert_eq!(parsed_v4.total_amount, 21);
        assert_eq!(parsed_v4.secrets, vec!["v4-sec"]);

        // NUT-00 cashu: / CASHU:// URI prefixes must be stripped transparently
        let with_scheme_v3 = format!("cashu:{v3_tok}");
        let with_upper_slash_v4 = format!("  CASHU://{v4_tok}\n");
        assert_eq!(
            decode_cashu_token_offline(&with_scheme_v3).expect("decode cashu: V3"),
            parsed
        );
        assert_eq!(
            decode_cashu_token_offline(&with_upper_slash_v4).expect("decode CASHU:// V4"),
            parsed_v4
        );
        assert_eq!(strip_cashu_uri_prefix("cashu:cashuAabc"), "cashuAabc");
        assert_eq!(strip_cashu_uri_prefix("CASHU://cashuBxyz"), "cashuBxyz");
        assert_eq!(strip_cashu_uri_prefix("cashuAabc"), "cashuAabc");
    }

    #[test]
    fn p2pk_derivation_and_schnorr_sign_work() {
        let sk_hex = "11".repeat(32);
        let pk = derive_cashu_compressed_pubkey_hex(&sk_hex).expect("derive pk");
        assert_eq!(pk.len(), 66);
        assert!(is_valid_compressed_secp256k1_pubkey_hex(&pk));
        let nutzap_pk = derive_nutzap_p2pk_pubkey_hex(&sk_hex).expect("nutzap pk");
        assert!(nutzap_pk.starts_with("02"));
        assert_eq!(nutzap_pk.len(), 66);
        let sig = sign_cashu_message_schnorr(&sk_hex, b"secret-msg").expect("sign");
        assert_eq!(sig.len(), 128);
    }

    #[test]
    fn parse_cashu_p2pk_pubkey_hex_accepts_xonly_compressed_and_npub() {
        use nostr::nips::nip19::ToBech32;

        let sk_hex = "11".repeat(32);
        let compressed = derive_cashu_compressed_pubkey_hex(&sk_hex).expect("derive compressed");
        assert_eq!(compressed.len(), 66);
        let xonly_hex = &compressed[2..];
        assert_eq!(xonly_hex.len(), 64);

        // 64-char x-only hex (lowercase & uppercase + whitespace) -> canonical "02" + lowercase
        let from_xonly = parse_cashu_p2pk_pubkey_hex(xonly_hex).expect("64-char x-only hex");
        assert_eq!(from_xonly, format!("02{xonly_hex}"));
        let from_upper_xonly = parse_cashu_p2pk_pubkey_hex(&format!("  {}  ", xonly_hex.to_ascii_uppercase()))
            .expect("uppercase 64-char x-only hex");
        assert_eq!(from_upper_xonly, format!("02{xonly_hex}"));

        // 66-char compressed hex (both 02 and 03 prefixes)
        let from_compressed = parse_cashu_p2pk_pubkey_hex(&compressed).expect("66-char compressed");
        assert_eq!(from_compressed, compressed);
        let odd_compressed = format!("03{xonly_hex}");
        let from_odd = parse_cashu_p2pk_pubkey_hex(&odd_compressed).expect("03-prefixed compressed");
        assert_eq!(from_odd, odd_compressed);

        // npub1... (lowercase and uppercase)
        let nostr_pk = nostr::key::PublicKey::from_hex(xonly_hex).expect("nostr pk");
        let npub = nostr_pk.to_bech32().expect("to_bech32");
        assert_eq!(
            parse_cashu_p2pk_pubkey_hex(&npub).expect("npub1"),
            format!("02{xonly_hex}")
        );
        assert_eq!(
            parse_cashu_p2pk_pubkey_hex(&npub.to_ascii_uppercase()).expect("NPUB1"),
            format!("02{xonly_hex}")
        );

        // Invalid inputs rejected
        assert!(parse_cashu_p2pk_pubkey_hex("").is_err());
        assert!(parse_cashu_p2pk_pubkey_hex("1234").is_err());
        assert!(parse_cashu_p2pk_pubkey_hex(&format!("04{xonly_hex}")).is_err());
        assert!(parse_cashu_p2pk_pubkey_hex(&"zz".repeat(32)).is_err());
        assert!(parse_cashu_p2pk_pubkey_hex(&"ff".repeat(32)).is_err());
    }
}
