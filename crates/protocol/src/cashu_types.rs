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

use crate::nips::cashu_req::{cbor_decode, CashuNut10SecretRequest, CborValue};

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

/// Canonical serde default for legacy Cashu wire payloads omitting `unit`.
pub fn default_unit_sat() -> String {
    "sat".to_string()
}

/// Normalize a Cashu currency unit string (`""` / `"SAT"` -> `"sat"`, `"USD"` -> `"usd"`).
pub fn normalize_cashu_unit(unit: &str) -> String {
    let trimmed = unit.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "sat".to_string()
    } else {
        trimmed
    }
}

/// Returns `true` for NUT-22 blind-auth token units (`"auth"`), which are
/// authentication credentials rather than spendable monetary balances.
pub fn is_auth_unit(unit: &str) -> bool {
    unit.trim().eq_ignore_ascii_case("auth")
}

/// Deterministic display ordering key for Cashu currency units (`sat` first, then
/// `msat`, major fiat units, and remaining custom units alphabetically).
pub fn cashu_unit_sort_key(unit: &str) -> (u8, String) {
    let norm = normalize_cashu_unit(unit);
    let rank = match norm.as_str() {
        "sat" => 0,
        "msat" => 1,
        "usd" => 2,
        "eur" => 3,
        "gbp" => 4,
        "cad" => 5,
        "aud" => 6,
        "chf" => 7,
        "jpy" => 8,
        "cny" => 9,
        "brl" => 10,
        "mxn" => 11,
        _ => 12,
    };
    (rank, norm)
}

/// Display & precision metadata for a Cashu currency unit (NUT-00).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CashuUnitMeta {
    /// Number of base-10 fractional digits represented by 1 minor unit (`0` for `sat`/`msat`/`jpy`, `2` for cents).
    pub decimals: u8,
    /// Leading currency symbol (`"$"` for `usd`, `"€"` for `eur`, `""` for `sat`/`msat`/custom).
    pub symbol: &'static str,
    /// Uppercase currency code for well-known units (`Some("USD")`, `Some("SAT")`, etc.).
    pub code_upper: Option<&'static str>,
    /// Singular unit suffix for integer-counted units (`Some("sat")`, `Some("msat")`).
    pub singular: Option<&'static str>,
    /// Plural unit suffix for integer-counted units (`Some("sats")`, `Some("msats")`).
    pub plural: Option<&'static str>,
}

/// Return lossless precision & formatting metadata for a Cashu unit.
pub fn cashu_unit_meta(unit: &str) -> CashuUnitMeta {
    match normalize_cashu_unit(unit).as_str() {
        "sat" => CashuUnitMeta {
            decimals: 0,
            symbol: "",
            code_upper: Some("SAT"),
            singular: Some("sat"),
            plural: Some("sats"),
        },
        "msat" => CashuUnitMeta {
            decimals: 0,
            symbol: "",
            code_upper: Some("MSAT"),
            singular: Some("msat"),
            plural: Some("msats"),
        },
        "usd" => CashuUnitMeta {
            decimals: 2,
            symbol: "$",
            code_upper: Some("USD"),
            singular: None,
            plural: None,
        },
        "eur" => CashuUnitMeta {
            decimals: 2,
            symbol: "€",
            code_upper: Some("EUR"),
            singular: None,
            plural: None,
        },
        "gbp" => CashuUnitMeta {
            decimals: 2,
            symbol: "£",
            code_upper: Some("GBP"),
            singular: None,
            plural: None,
        },
        "cad" => CashuUnitMeta {
            decimals: 2,
            symbol: "CA$",
            code_upper: Some("CAD"),
            singular: None,
            plural: None,
        },
        "aud" => CashuUnitMeta {
            decimals: 2,
            symbol: "A$",
            code_upper: Some("AUD"),
            singular: None,
            plural: None,
        },
        "chf" => CashuUnitMeta {
            decimals: 2,
            symbol: "",
            code_upper: Some("CHF"),
            singular: None,
            plural: None,
        },
        "jpy" => CashuUnitMeta {
            decimals: 0,
            symbol: "¥",
            code_upper: Some("JPY"),
            singular: None,
            plural: None,
        },
        "cny" => CashuUnitMeta {
            decimals: 2,
            symbol: "¥",
            code_upper: Some("CNY"),
            singular: None,
            plural: None,
        },
        "brl" => CashuUnitMeta {
            decimals: 2,
            symbol: "R$",
            code_upper: Some("BRL"),
            singular: None,
            plural: None,
        },
        "mxn" => CashuUnitMeta {
            decimals: 2,
            symbol: "MX$",
            code_upper: Some("MXN"),
            singular: None,
            plural: None,
        },
        _ => CashuUnitMeta {
            decimals: 0,
            symbol: "",
            code_upper: None,
            singular: None,
            plural: None,
        },
    }
}

/// Human-readable unit pill/badge label (`"sats"`, `"msat"`, `"USD"`, `"EUR"`, `"CUSTOM"`).
pub fn format_cashu_unit_label(unit: &str) -> String {
    let norm = normalize_cashu_unit(unit);
    match norm.as_str() {
        "sat" => "sats".to_string(),
        "msat" => "msat".to_string(),
        _ => norm.to_ascii_uppercase(),
    }
}

/// Lossless integer formatting for a Cashu minor-unit amount (zero `f64`).
///
/// Examples:
/// - `(1_500, "sat")` -> `"1,500 sats"`
/// - `(1, "sat")` -> `"1 sat"`
/// - `(2_000, "msat")` -> `"2,000 msat"`
/// - `(1_250, "usd")` -> `"$12.50 USD"`
/// - `(500, "eur")` -> `"€5.00 EUR"`
/// - `(42, "chf")` -> `"0.42 CHF"`
/// - `(1_000, "jpy")` -> `"¥1,000 JPY"`
/// - `(42, "points")` -> `"42 POINTS"`
pub fn format_cashu_amount(amount: u64, unit: &str) -> String {
    let norm = normalize_cashu_unit(unit);
    let meta = cashu_unit_meta(&norm);
    if norm == "sat" {
        let suffix = if amount == 1 { "sat" } else { "sats" };
        return format!("{} {suffix}", crate::nip99_commerce::format_int_commas(amount));
    }
    if norm == "msat" {
        return format!("{} msat", crate::nip99_commerce::format_int_commas(amount));
    }
    let code = meta
        .code_upper
        .map(str::to_string)
        .unwrap_or_else(|| norm.to_ascii_uppercase());
    if meta.decimals == 0 {
        format!(
            "{}{} {code}",
            meta.symbol,
            crate::nip99_commerce::format_int_commas(amount)
        )
    } else {
        let scale = 10u64.pow(meta.decimals as u32);
        let whole = amount / scale;
        let frac = amount % scale;
        let width = meta.decimals as usize;
        format!(
            "{}{}.{:0width$} {code}",
            meta.symbol,
            crate::nip99_commerce::format_int_commas(whole),
            frac,
            width = width
        )
    }
}

/// Compact lossless Cashu amount string for tight chips/pills (`"$12.50"`, `"€5.00"`, `"1,500 sats"`).
pub fn format_cashu_amount_short(amount: u64, unit: &str) -> String {
    let norm = normalize_cashu_unit(unit);
    let meta = cashu_unit_meta(&norm);
    if !meta.symbol.is_empty() {
        if meta.decimals == 0 {
            return format!(
                "{}{}",
                meta.symbol,
                crate::nip99_commerce::format_int_commas(amount)
            );
        }
        let scale = 10u64.pow(meta.decimals as u32);
        let whole = amount / scale;
        let frac = amount % scale;
        let width = meta.decimals as usize;
        return format!(
            "{}{}.{:0width$}",
            meta.symbol,
            crate::nip99_commerce::format_int_commas(whole),
            frac,
            width = width
        );
    }
    format_cashu_amount(amount, &norm)
}

/// Plain numeric input string for populating form fields (e.g., 25%/50%/Max buttons)
/// without thousands separators or currency codes (`525, "usd"` -> `"5.25"`, `1000, "sat"` -> `"1000"`).
pub fn format_cashu_input_value(amount: u64, unit: &str) -> String {
    let meta = cashu_unit_meta(unit);
    if meta.decimals == 0 {
        amount.to_string()
    } else {
        let scale = 10u64.pow(meta.decimals as u32);
        let whole = amount / scale;
        let frac = amount % scale;
        let width = meta.decimals as usize;
        format!("{whole}.{frac:0width$}")
    }
}

/// Strict, lossless integer parser from user decimal input into Cashu minor units (zero `f64`).
///
/// Accepts optional leading currency symbols (`$`, `€`, `£`, `¥`) and `,`/`_` thousands
/// separators; rejects zero, negative values, fractional sats, excess decimal places,
/// and `u64` overflow.
pub fn parse_cashu_amount_input(raw: &str, unit: &str) -> Result<u64, String> {
    let norm = normalize_cashu_unit(unit);
    let meta = cashu_unit_meta(&norm);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter an amount".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Amount cannot be negative".to_string());
    }
    // Strip optional leading currency symbol prefix if pasted (e.g., "$12.50", "CA$5.00").
    let mut cleaned = trimmed;
    if !meta.symbol.is_empty()
        && let Some(rest) = cleaned.strip_prefix(meta.symbol)
    {
        cleaned = rest.trim_start();
    } else {
        for sym in ["CA$", "A$", "R$", "MX$", "$", "€", "£", "¥"] {
            if let Some(rest) = cleaned.strip_prefix(sym) {
                cleaned = rest.trim_start();
                break;
            }
        }
    }
    let stripped: String = cleaned
        .chars()
        .filter(|&c| c != ',' && c != '_')
        .collect();
    let stripped = stripped.trim();
    if stripped.is_empty() {
        return Err("Enter a valid amount".to_string());
    }
    if stripped.starts_with('-') || stripped.starts_with('+') {
        return Err("Enter a positive amount without sign".to_string());
    }

    if meta.decimals == 0 {
        if stripped.contains('.') {
            return Err(format!(
                "Whole numbers only for {}",
                format_cashu_unit_label(&norm)
            ));
        }
        if !stripped.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Enter digits only".to_string());
        }
        let value = stripped
            .parse::<u64>()
            .map_err(|_| "Amount is too large".to_string())?;
        if value == 0 {
            return Err("Amount must be greater than 0".to_string());
        }
        return Ok(value);
    }

    let decimals = meta.decimals as usize;
    let scale = 10u64.pow(meta.decimals as u32);
    let mut parts = stripped.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_str = parts.next();
    if parts.next().is_some() {
        return Err("Invalid decimal amount".to_string());
    }
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err("Enter a valid amount".to_string());
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Enter a valid numeric amount".to_string());
    }
    let whole: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| "Amount is too large".to_string())?
    };
    let frac: u64 = match frac_str {
        None | Some("") => 0,
        Some(f) => {
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Enter a valid numeric amount".to_string());
            }
            if f.len() > decimals {
                return Err(format!(
                    "At most {decimals} decimal places allowed for {}",
                    format_cashu_unit_label(&norm)
                ));
            }
            let mut padded = f.to_string();
            while padded.len() < decimals {
                padded.push('0');
            }
            padded
                .parse::<u64>()
                .map_err(|_| "Invalid fractional amount".to_string())?
        }
    };
    let total = whole
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac))
        .ok_or_else(|| "Amount is too large".to_string())?;
    if total == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    Ok(total)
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

fn default_payment_method_bolt11() -> String {
    "bolt11".to_string()
}

fn default_true() -> bool {
    true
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
    /// Payment method wire name (`"bolt11"`, `"bolt12"`, `"onchain"`, or custom).
    #[serde(default = "default_payment_method_bolt11")]
    pub payment_method: String,
    /// Currency unit of the quote (e.g. `"sat"`, `"usd"`, `"eur"`, `"msat"`).
    #[serde(default = "default_unit_sat")]
    pub unit: String,
}

impl CashuMintQuoteDto {
    /// Returns `true` when this quote uses single-use BOLT11.
    pub fn is_bolt11(&self) -> bool {
        let trimmed = self.payment_method.trim();
        trimmed.is_empty() || trimmed.eq_ignore_ascii_case("bolt11")
    }

    /// Returns `true` when the quote carries a non-zero expiry timestamp at or before `now_secs`.
    pub fn is_expired_at(&self, now_secs: u64) -> bool {
        self.expiry > 0 && self.expiry <= now_secs
    }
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
    /// Payment method of the quote (`"bolt11"`, `"bolt12"`, `"onchain"`, ...).
    #[serde(default = "default_payment_method_bolt11")]
    pub payment_method: String,
    /// Currency unit of the quote (e.g. `"sat"`, `"usd"`, `"eur"`, `"msat"`).
    #[serde(default = "default_unit_sat")]
    pub unit: String,
}

impl CashuMeltQuoteDto {
    /// Returns `true` when this melt quote uses NUT-25 BOLT12.
    pub fn is_bolt12(&self) -> bool {
        self.payment_method.trim().eq_ignore_ascii_case("bolt12")
    }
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
    /// NUT-04 supported mint `(method, unit)` pairs (lowercase), empty when minting is disabled.
    #[serde(default)]
    pub mint_methods: Vec<(String, String)>,
    /// NUT-05 supported melt `(method, unit)` pairs (lowercase), empty when melting is disabled.
    #[serde(default)]
    pub melt_methods: Vec<(String, String)>,
    /// NUT-15 supported multi-path payment `(method, unit)` pairs (lowercase).
    #[serde(default)]
    pub mpp_methods: Vec<(String, String)>,
    /// Distinct non-`auth` currency units advertised across NUT-04/05/15 (sorted deterministically).
    #[serde(default)]
    pub supported_units: Vec<String>,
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
    /// Total fee (`swap_fee_sats + send_fee_sats`) reported by the send preparation,
    /// denominated in minor units of [`Self::unit`].
    pub fee_sats: u64,
    /// Swap input fee paid to the mint during send preparation (0 when no swap occurred).
    /// Unlike `send_fee_sats` (which is embedded inside `sent_proofs`), this fee is
    /// burned at the mint and must be added to `sum(sent_proofs)` for outflow & change accounting.
    #[serde(default)]
    pub swap_fee_sats: u64,
    /// Recipient redemption fee embedded inside `sent_proofs` when `include_fee == true`.
    #[serde(default)]
    pub send_fee_sats: u64,
    #[serde(default)]
    pub non_spent: CashuNonSpentPartitionDto,
    /// Currency unit of the sent proofs and fees (e.g. `"sat"`, `"usd"`, `"eur"`).
    #[serde(default = "default_unit_sat")]
    pub unit: String,
}

impl CashuSendResultDto {
    /// Unit-agnostic accessor for the total send fee (in minor units of `self.unit`).
    pub fn fee(&self) -> u64 {
        self.fee_sats
    }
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
    /// Currency unit of the previewed melt quote and fees.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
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
    /// Currency unit of the melted quote and change partition.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
}

/// Input leg for concurrent multi-mint MPP melt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMppLegInput {
    pub mint_url: String,
    pub quote_id: String,
    pub amount: u64,
    pub fee_reserve: u64,
    /// Currency unit for this MPP melt leg.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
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
    /// Currency unit for this MPP melt leg.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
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
    /// Amount in minor units of [`Self::unit`] (field name kept as `amount_sats` for wire compat).
    pub amount_sats: u64,
    pub memo: Option<String>,
    pub created_at: u64,
    pub is_bearer: bool,
    /// Currency unit of the pending send saga.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
}

/// Native pending transaction entry for `recovery_union`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuNativePendingTxDto {
    pub mint_url: String,
    pub quote_id: Option<String>,
    pub direction_incoming: bool,
    /// Currency unit of the pending native transaction.
    #[serde(default = "default_unit_sat")]
    pub unit: String,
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
    /// Newly discovered unspent sats added during this restore (strictly `"sat"` unit).
    pub total_unspent_sats: u64,
    /// Total unspent sats observed across the mint's full NUT-09 scan (strictly `"sat"` unit).
    #[serde(default)]
    pub total_scanned_unspent_sats: u64,
    /// Newly discovered unspent minor-unit totals per currency unit (sorted deterministically, excludes `"auth"`).
    #[serde(default)]
    pub unspent_by_unit: Vec<(String, u64)>,
    pub errors: Vec<String>,
}

/// Result of minting all unissued quotes for a mint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuMintedQuotesDto {
    /// Total newly minted `"sat"` proofs (never adds non-sat units).
    pub total_sats: u64,
    pub minted_proofs: Vec<(String, Vec<CashuProofDto>)>,
    /// Newly minted minor-unit totals per currency unit.
    #[serde(default)]
    pub minted_by_unit: Vec<(String, u64)>,
    pub completed_quote_ids: Vec<String>,
}

/// Result of finalizing pending melts for a mint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashuFinalizeMeltsDto {
    pub quotes_finalized: usize,
    /// Sat-only change proofs (legacy field; prefer [`Self::change_by_unit`] for multi-unit).
    pub change_proofs: Vec<CashuProofDto>,
    /// Change proofs grouped by currency unit (`(unit, proofs)`).
    #[serde(default)]
    pub change_by_unit: Vec<(String, Vec<CashuProofDto>)>,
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
    if trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("npub1"))
        && trimmed.len() > 5
    {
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

/// Verify whether a Cashu NUT-28 Pay-to-Blinded-Key (P2BK) locked pubkey
/// (`blinded_pubkey_hex`) unblinds to `privkey_hex`'s x-only public key under
/// ephemeral key `ephemeral_pubkey_hex` at `canonical_slot` (`0..=10`).
///
/// Mirrors NUT-28 (`ecdh_kdf` + BIP-340 parity-aware unblinding) in pure
/// `secp256k1` + `sha2` without pulling `cdk` into main WASM targets.
pub fn verify_cashu_p2bk_lock_hex(
    privkey_hex: &str,
    ephemeral_pubkey_hex: &str,
    blinded_pubkey_hex: &str,
    canonical_slot: u8,
) -> bool {
    if canonical_slot > 10 {
        return false;
    }
    let Ok(sk_bytes) = hex::decode(privkey_hex.trim()).map(zeroize::Zeroizing::new) else {
        return false;
    };
    let Ok(sk) = SecretKey::from_slice(&sk_bytes) else {
        return false;
    };
    let Ok(ephemeral_bytes) = hex::decode(ephemeral_pubkey_hex.trim()) else {
        return false;
    };
    let Ok(ephemeral_pk) = PublicKey::from_slice(&ephemeral_bytes) else {
        return false;
    };
    let Ok(blinded_bytes) = hex::decode(blinded_pubkey_hex.trim()) else {
        return false;
    };
    let Ok(blinded_pk) = PublicKey::from_slice(&blinded_bytes) else {
        return false;
    };

    let secp = Secp256k1::new();
    let Ok(sk_scalar) = secp256k1::Scalar::from_be_bytes(sk.secret_bytes()) else {
        return false;
    };
    // Shared point Z = privkey * E; x_only(Z) is invariant to receiver parity.
    let Ok(shared) = ephemeral_pk.mul_tweak(&secp, &sk_scalar) else {
        return false;
    };
    let (z_xonly, _) = shared.x_only_public_key();
    let z_x = z_xonly.serialize();

    // NUT-28 KDF: SHA256("Cashu_P2BK_v1" || x_only(Z) || canonical_slot),
    // retrying once with a trailing 0xFF byte if the digest is out of scalar range.
    let mut hasher = Sha256::new();
    hasher.update(b"Cashu_P2BK_v1");
    hasher.update(z_x);
    hasher.update([canonical_slot]);
    let digest1: [u8; 32] = hasher.clone().finalize().into();
    let r = match SecretKey::from_slice(&digest1) {
        Ok(r) => r,
        Err(_) => {
            hasher.update([0xFF]);
            let digest2: [u8; 32] = hasher.finalize().into();
            let Ok(r) = SecretKey::from_slice(&digest2) else {
                return false;
            };
            r
        }
    };

    // Unblind P = P' - r*G and verify x-only coordinates and derivable signing key.
    let r_pk_neg = PublicKey::from_secret_key(&secp, &r).negate(&secp);
    let Ok(unblinded) = blinded_pk.combine(&r_pk_neg) else {
        return false;
    };
    let (unblinded_xonly, unblinded_parity) = unblinded.x_only_public_key();
    let (our_xonly, our_parity) = PublicKey::from_secret_key(&secp, &sk).x_only_public_key();
    if unblinded_xonly != our_xonly {
        return false;
    }
    let Ok(r_scalar) = secp256k1::Scalar::from_be_bytes(r.secret_bytes()) else {
        return false;
    };
    let base_sk = if our_parity == unblinded_parity {
        sk
    } else {
        sk.negate()
    };
    base_sk.add_tweak(&r_scalar).is_ok()
}

/// Maximum number of locking pubkey slots supported by NUT-10 / NUT-28 (`0x00..=0x0A`).
pub const CASHU_MAX_LOCKING_SLOTS: usize = 11;

/// Validate and convert a NUT-18 / NUT-26 `CashuNut10SecretRequest` into a
/// `CashuSpendingConditionsSpec` for P2PK spending conditions.
///
/// Enforces NUT-10 / NUT-11 / NUT-28 constraints:
/// - Rejects non-P2PK kinds, unknown tags, malformed/empty tags, and duplicate tag keys.
/// - Rejects duplicate x-only pubkeys within `pubkeys` or within `refund`.
/// - Rejects `refund` or `n_sigs_refund` without a positive `locktime`, and rejects
///   `n_sigs_refund` without `refund` keys.
/// - Enforces `1 <= n_sigs <= unique_spend_keys` and `1 <= n_sigs_refund <= unique_refund_keys`.
/// - Caps total locking slots (`1 + pubkeys.len() + refund_keys.len()`) at `CASHU_MAX_LOCKING_SLOTS`.
pub fn nut10_request_to_spending_conditions(
    req: &CashuNut10SecretRequest,
) -> Result<CashuSpendingConditionsSpec, String> {
    if !req.kind.trim().eq_ignore_ascii_case("P2PK") {
        return Err(format!(
            "Unsupported NUT-10 spending condition kind '{}': only P2PK is supported",
            req.kind
        ));
    }
    let data_pubkey_hex = parse_cashu_p2pk_pubkey_hex(&req.data)
        .map_err(|e| format!("Invalid NUT-10 P2PK data pubkey: {e}"))?;
    let mut locktime: Option<u64> = None;
    let mut pubkeys_hex: Vec<String> = Vec::new();
    let mut refund_keys_hex: Vec<String> = Vec::new();
    let mut num_sigs: Option<u64> = None;
    let mut num_sigs_refund: Option<u64> = None;
    let mut sig_all = false;
    let mut seen_pubkeys = false;
    let mut seen_refund = false;
    let mut seen_sigflag = false;

    if let Some(ref tags) = req.tags {
        for tag in tags {
            if tag.is_empty() {
                return Err("Malformed empty NUT-10 P2PK tag".to_string());
            }
            match tag[0].as_str() {
                "pubkeys" => {
                    if seen_pubkeys {
                        return Err("Duplicate NUT-10 P2PK 'pubkeys' tag".to_string());
                    }
                    if tag.len() < 2 {
                        return Err(
                            "NUT-10 P2PK 'pubkeys' tag requires at least one key".to_string()
                        );
                    }
                    seen_pubkeys = true;
                    let mut seen_xonly = std::collections::HashSet::new();
                    for raw_pk in &tag[1..] {
                        let parsed = parse_cashu_p2pk_pubkey_hex(raw_pk)
                            .map_err(|e| format!("Invalid pubkey in NUT-10 'pubkeys' tag: {e}"))?;
                        if !seen_xonly.insert(parsed[2..].to_string()) {
                            return Err(
                                "Duplicate public key in NUT-10 P2PK 'pubkeys' tag".to_string()
                            );
                        }
                        pubkeys_hex.push(parsed);
                    }
                }
                "refund" => {
                    if seen_refund {
                        return Err("Duplicate NUT-10 P2PK 'refund' tag".to_string());
                    }
                    if tag.len() < 2 {
                        return Err(
                            "NUT-10 P2PK 'refund' tag requires at least one key".to_string()
                        );
                    }
                    seen_refund = true;
                    let mut seen_xonly = std::collections::HashSet::new();
                    for raw_pk in &tag[1..] {
                        let parsed = parse_cashu_p2pk_pubkey_hex(raw_pk)
                            .map_err(|e| format!("Invalid pubkey in NUT-10 'refund' tag: {e}"))?;
                        if !seen_xonly.insert(parsed[2..].to_string()) {
                            return Err(
                                "Duplicate public key in NUT-10 P2PK 'refund' tag".to_string()
                            );
                        }
                        refund_keys_hex.push(parsed);
                    }
                }
                "locktime" => {
                    if tag.len() != 2 || locktime.is_some() {
                        return Err("Invalid or duplicate NUT-10 P2PK 'locktime' tag".to_string());
                    }
                    let lt = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 locktime '{}'", tag[1]))?;
                    if lt == 0 {
                        return Err("NUT-10 locktime must be greater than 0".to_string());
                    }
                    locktime = Some(lt);
                }
                "n_sigs" => {
                    if tag.len() != 2 || num_sigs.is_some() {
                        return Err("Invalid or duplicate NUT-10 P2PK 'n_sigs' tag".to_string());
                    }
                    let n = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 n_sigs '{}'", tag[1]))?;
                    if n == 0 {
                        return Err("NUT-10 n_sigs must be at least 1".to_string());
                    }
                    num_sigs = Some(n);
                }
                "n_sigs_refund" => {
                    if tag.len() != 2 || num_sigs_refund.is_some() {
                        return Err(
                            "Invalid or duplicate NUT-10 P2PK 'n_sigs_refund' tag".to_string()
                        );
                    }
                    let n = tag[1]
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("Invalid NUT-10 n_sigs_refund '{}'", tag[1]))?;
                    if n == 0 {
                        return Err("NUT-10 n_sigs_refund must be at least 1".to_string());
                    }
                    num_sigs_refund = Some(n);
                }
                "sigflag" => {
                    if tag.len() != 2 || seen_sigflag {
                        return Err("Invalid or duplicate NUT-10 P2PK 'sigflag' tag".to_string());
                    }
                    seen_sigflag = true;
                    match tag[1].trim() {
                        "SIG_INPUTS" => sig_all = false,
                        "SIG_ALL" => sig_all = true,
                        other => {
                            return Err(format!("Unsupported NUT-10 sigflag '{other}'"));
                        }
                    }
                }
                unknown => {
                    return Err(format!("Unsupported NUT-10 P2PK tag '{unknown}'"));
                }
            }
        }
    }

    if !refund_keys_hex.is_empty() && locktime.is_none() {
        return Err("NUT-10 P2PK 'refund' tag requires a 'locktime' tag".to_string());
    }
    if num_sigs_refund.is_some() && locktime.is_none() {
        return Err("NUT-10 P2PK 'n_sigs_refund' tag requires a 'locktime' tag".to_string());
    }
    if num_sigs_refund.is_some() && refund_keys_hex.is_empty() {
        return Err("NUT-10 P2PK 'n_sigs_refund' tag requires a 'refund' tag".to_string());
    }

    let total_slots = 1usize
        .saturating_add(pubkeys_hex.len())
        .saturating_add(refund_keys_hex.len());
    if total_slots > CASHU_MAX_LOCKING_SLOTS {
        return Err(format!(
            "NUT-10 P2PK exceeds maximum {CASHU_MAX_LOCKING_SLOTS} locking slots (got {total_slots})"
        ));
    }

    let mut spend_xonly = std::collections::HashSet::with_capacity(1 + pubkeys_hex.len());
    spend_xonly.insert(&data_pubkey_hex[2..]);
    for pk in &pubkeys_hex {
        spend_xonly.insert(&pk[2..]);
    }
    let unique_spend_keys = spend_xonly.len() as u64;
    if let Some(n) = num_sigs
        && n > unique_spend_keys
    {
        return Err(format!(
            "NUT-10 P2PK n_sigs ({n}) exceeds available unique spend pubkeys ({unique_spend_keys})"
        ));
    }
    let unique_refund_keys = refund_keys_hex.len() as u64;
    if let Some(n) = num_sigs_refund
        && n > unique_refund_keys
    {
        return Err(format!(
            "NUT-10 P2PK n_sigs_refund ({n}) exceeds available unique refund pubkeys ({unique_refund_keys})"
        ));
    }

    Ok(CashuSpendingConditionsSpec {
        data_pubkey_hex,
        locktime,
        pubkeys_hex: (!pubkeys_hex.is_empty()).then_some(pubkeys_hex),
        refund_keys_hex: (!refund_keys_hex.is_empty()).then_some(refund_keys_hex),
        num_sigs,
        sig_all,
        num_sigs_refund,
    })
}

/// Parse a raw Cashu proof secret JSON string (`["P2PK", {"nonce": "...", "data": "...", "tags": [...]}]`)
/// into a validated NUT-10 / NUT-11 [`CashuSpendingConditionsSpec`].
///
/// Rejects arbitrary non-NUT-10 strings, non-P2PK kinds, malformed JSON, empty nonces,
/// and invalid/duplicate pubkeys or locktime tags.
pub fn parse_nut10_p2pk_secret(secret: &str) -> Result<CashuSpendingConditionsSpec, String> {
    let val: serde_json::Value = serde_json::from_str(secret.trim())
        .map_err(|e| format!("Proof secret is not a valid NUT-10 JSON tuple: {e}"))?;
    let arr = val
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| "Proof secret must be a 2-element NUT-10 JSON array".to_string())?;
    let kind = arr[0]
        .as_str()
        .ok_or_else(|| "NUT-10 secret kind must be a string".to_string())?;
    let obj = arr[1]
        .as_object()
        .ok_or_else(|| "NUT-10 secret payload must be a JSON object".to_string())?;
    let nonce = obj
        .get("nonce")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if nonce.is_empty() {
        return Err("NUT-10 P2PK secret is missing a non-empty nonce".to_string());
    }
    let data = obj
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "NUT-10 P2PK secret is missing 'data' pubkey".to_string())?
        .to_string();
    let tags = match obj.get("tags") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(serde_json::Value::Array(raw_tags)) => {
            let mut out = Vec::with_capacity(raw_tags.len());
            for raw_tag in raw_tags {
                let items = raw_tag
                    .as_array()
                    .ok_or_else(|| "NUT-10 tag entry must be an array of strings".to_string())?;
                let mut row = Vec::with_capacity(items.len());
                for item in items {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "NUT-10 tag elements must be strings".to_string())?;
                    row.push(s.to_string());
                }
                out.push(row);
            }
            out
        }
        Some(_) => return Err("NUT-10 'tags' field must be an array".to_string()),
    };
    nut10_request_to_spending_conditions(&CashuNut10SecretRequest {
        kind: kind.to_string(),
        data,
        tags: (!tags.is_empty()).then_some(tags),
    })
}

/// Extract canonical lowercase 64-hex x-only pubkey from any Cashu P2PK key format
/// (`npub1…`, 64-char x-only hex, or 66-char compressed SEC1 hex).
pub fn cashu_p2pk_xonly_hex(input: &str) -> Result<String, String> {
    let compressed = parse_cashu_p2pk_pubkey_hex(input)?;
    Ok(compressed[2..].to_string())
}

/// Validate a decoded Cashu escrow token's NUT-11 2-of-3 P2PK structure across ALL proofs:
/// - Non-empty proof list with zero duplicate proof secrets (preventing oracle replay / inflation).
/// - Currency unit is `Sat` (and explicit unit if present is `Sat`).
/// - Every proof secret parses as a valid NUT-10 `["P2PK", ...]` secret with:
///   - `sig_all == false` (`SIG_INPUTS`)
///   - `num_sigs == Some(2)`
///   - Exact 3 unique x-only spend pubkeys matching `{buyer_pk, seller_pk, node_pk}` (blocking
///     `02||x` / `03||x` parity-twin spoofing)
///   - Positive `locktime` (and `>= min_locktime_secs` when supplied)
///   - Valid `refund` tag locked exclusively to `seller_pk` (by x-only pubkey).
/// - Optional canonical mint URL and exact satoshi amount checks.
#[allow(clippy::too_many_arguments)]
pub fn validate_escrow_token_2of3_structure(
    decoded: &DecodedCashuTokenOffline,
    buyer_pk: &str,
    seller_pk: &str,
    node_pk: &str,
    expected_mint_url: Option<&str>,
    expected_sats: Option<u64>,
    min_locktime_secs: Option<u64>,
) -> Result<(), String> {
    if decoded.secrets.is_empty() {
        return Err("Cashu escrow token contains no proofs.".to_string());
    }
    if decoded.unit != CashuCurrencyUnit::Sat {
        return Err(format!(
            "Cashu escrow token must be denominated in sat (got {}).",
            decoded.unit.as_str()
        ));
    }
    if let Some(exp_sats) = expected_sats
        && decoded.total_amount != exp_sats
    {
        return Err(format!(
            "Cashu escrow token amount ({} sats) does not match expected {} sats.",
            decoded.total_amount, exp_sats
        ));
    }
    if let Some(exp_mint) = expected_mint_url {
        let exp_canon = canonicalize_escrow_mint_url(exp_mint)?;
        let tok_canon = canonicalize_escrow_mint_url(&decoded.mint_url)?;
        if tok_canon != exp_canon {
            return Err(format!(
                "Cashu escrow mint mismatch: token is from {tok_canon}, expected {exp_canon}."
            ));
        }
    }

    let buyer_x = cashu_p2pk_xonly_hex(buyer_pk)?;
    let seller_x = cashu_p2pk_xonly_hex(seller_pk)?;
    let node_x = cashu_p2pk_xonly_hex(node_pk)?;
    let mut expected_set = std::collections::HashSet::with_capacity(3);
    expected_set.insert(buyer_x);
    expected_set.insert(seller_x.clone());
    expected_set.insert(node_x);
    if expected_set.len() != 3 {
        return Err("Escrow 2-of-3 keys {buyer, seller, node} must be 3 distinct x-only pubkeys.".to_string());
    }

    let mut seen_secrets = std::collections::HashSet::with_capacity(decoded.secrets.len());
    for (idx, secret) in decoded.secrets.iter().enumerate() {
        if !seen_secrets.insert(secret.as_str()) {
            return Err(format!(
                "Cashu escrow token contains a duplicate proof secret at index {idx}."
            ));
        }
        let cond = parse_nut10_p2pk_secret(secret)
            .map_err(|e| format!("Proof {idx} is not a valid NUT-11 P2PK escrow secret: {e}"))?;
        if cond.sig_all {
            return Err(format!(
                "Proof {idx} uses SIG_ALL; 2-of-3 escrow requires SIG_INPUTS."
            ));
        }
        if cond.num_sigs != Some(2) {
            return Err(format!(
                "Proof {idx} must require n_sigs == 2 (got {:?}).",
                cond.num_sigs
            ));
        }
        let mut proof_keys = std::collections::HashSet::with_capacity(3);
        let mut raw_key_count = 1usize;
        proof_keys.insert(cond.data_pubkey_hex[2..].to_string());
        if let Some(ref extra) = cond.pubkeys_hex {
            raw_key_count += extra.len();
            for pk in extra {
                proof_keys.insert(pk[2..].to_string());
            }
        }
        if raw_key_count != 3 || proof_keys != expected_set {
            return Err(format!(
                "Proof {idx} P2PK keys do not match the trade's exact 2-of-3 {{buyer, seller, node}} set."
            ));
        }
        let locktime = cond
            .locktime
            .filter(|&lt| lt > 0)
            .ok_or_else(|| format!("Proof {idx} is missing a positive NUT-11 locktime."))?;
        if let Some(min_lt) = min_locktime_secs
            && locktime < min_lt
        {
            return Err(format!(
                "Proof {idx} locktime ({locktime}) is earlier than required minimum ({min_lt})."
            ));
        }
        let refund_keys = cond
            .refund_keys_hex
            .as_ref()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| format!("Proof {idx} is missing a seller refund key."))?;
        if refund_keys.len() != 1 || refund_keys[0][2..] != seller_x {
            return Err(format!(
                "Proof {idx} refund key does not match the seller's trade pubkey."
            ));
        }
    }
    Ok(())
}

static SECP_SIGNING: std::sync::LazyLock<Secp256k1<secp256k1::SignOnly>> =
    std::sync::LazyLock::new(Secp256k1::signing_only);

/// Sign a Cashu NUT-11 message (`SHA256(msg)` + BIP-340 Schnorr) matching `cdk::nuts::SecretKey::sign`.
pub fn sign_cashu_message_schnorr(privkey_hex: &str, msg: &[u8]) -> Result<String, String> {
    let bytes = hex::decode(privkey_hex.trim())
        .map_err(|e| format!("Invalid secret key hex: {e}"))?;
    let sk = SecretKey::from_slice(&bytes).map_err(|e| format!("Invalid secret key: {e}"))?;
    let keypair = Keypair::from_secret_key(&SECP_SIGNING, &sk);
    let digest: [u8; 32] = Sha256::digest(msg).into();
    let sig = SECP_SIGNING.sign_schnorr_no_aux_rand(&digest, &keypair);
    Ok(sig.to_string())
}

/// Derive lowercase 64-hex x-only public key from a 32-byte hex secret key.
pub fn secret_key_hex_to_xonly_pubkey_hex(privkey_hex: &str) -> Result<String, String> {
    let bytes = hex::decode(privkey_hex.trim())
        .map_err(|e| format!("Invalid secret key hex: {e}"))?;
    let sk = SecretKey::from_slice(&bytes).map_err(|e| format!("Invalid secret key: {e}"))?;
    let keypair = Keypair::from_secret_key(&SECP_SIGNING, &sk);
    let (xonly, _parity) = keypair.x_only_public_key();
    Ok(hex::encode(xonly.serialize()))
}

/// Maximum canonical byte length accepted for an escrow Cashu mint URL.
pub const MAX_ESCROW_MINT_URL_LEN: usize = 512;

/// Parse and canonicalize a Cashu escrow mint URL strictly offline:
/// - Rejects empty strings and URLs exceeding [`MAX_ESCROW_MINT_URL_LEN`] bytes.
/// - Requires `https://` and a globally routable public host via [`crate::validation::is_public_host`]
///   (rejecting loopback, RFC 1918 private, link-local/IMDS, CGNAT, ULA, and `.local`/`.localhost`).
/// - Rejects missing host, embedded credentials (`user:pass@`), query strings, and fragments.
/// - Normalizes scheme/host case, strips default ports (`:443`), and drops trailing `/`.
pub fn canonicalize_escrow_mint_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Cashu mint URL is required.".into());
    }
    if trimmed.len() > MAX_ESCROW_MINT_URL_LEN {
        return Err(format!(
            "Cashu mint URL exceeds maximum length of {MAX_ESCROW_MINT_URL_LEN} bytes."
        ));
    }
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("Invalid Cashu mint URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "Cashu mint URL must use https:// (got scheme '{}').",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "Cashu mint URL must include a host.".to_string())?;
    if !crate::validation::is_public_host(&parsed) {
        return Err(format!(
            "Cashu mint URL host '{host}' must be a public routable host (private/loopback/local addresses are not allowed)."
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Cashu mint URL must not contain credentials.".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Cashu mint URL must not contain a query string or fragment.".into());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Decoded offline summary of a Cashu V3 (`cashuA…`) or V4 (`cashuB…`) token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCashuTokenOffline {
    pub mint_url: String,
    /// Effective currency unit (defaults to `Sat` when omitted in non-strict contexts).
    pub unit: CashuCurrencyUnit,
    /// Explicitly encoded currency unit (`None` when `"unit"` / `"u"` was absent or blank).
    pub explicit_unit: Option<CashuCurrencyUnit>,
    pub memo: Option<String>,
    pub total_amount: u64,
    pub secrets: Vec<String>,
    /// Keyset ID per proof in token order (hex string for both V3 and V4 tokens).
    pub proof_keyset_ids: Vec<String>,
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
        let mut proof_keyset_ids = Vec::new();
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
            if proofs.is_empty() {
                return Err("cashuA entry has empty 'proofs' array".into());
            }
            for p in proofs {
                let ks_id = p
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("cashuA proof missing 'id' (keyset id)")?;
                let amt = p
                    .get("amount")
                    .and_then(|v| v.as_u64())
                    .ok_or("cashuA proof missing 'amount'")?;
                let sec = p
                    .get("secret")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or("cashuA proof missing 'secret'")?;
                let _c_sig = p
                    .get("C")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("cashuA proof missing 'C' (signature)")?;
                if !seen.insert(sec.to_string()) {
                    return Err("Duplicate proof in cashuA token".into());
                }
                total_amount = total_amount
                    .checked_add(amt)
                    .ok_or("cashuA token amount overflow")?;
                secrets.push(sec.to_string());
                proof_keyset_ids.push(ks_id.trim().to_string());
            }
        }
        if secrets.is_empty() {
            return Err("cashuA token contains no proofs".into());
        }
        let explicit_unit = json
            .get("unit")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(CashuCurrencyUnit::from_unit_str);
        let unit = explicit_unit.clone().unwrap_or_default();
        let memo = json
            .get("memo")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        return Ok(DecodedCashuTokenOffline {
            mint_url: mint_url.ok_or("cashuA missing mint URL")?,
            unit,
            explicit_unit,
            memo,
            total_amount,
            secrets,
            proof_keyset_ids,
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
        let explicit_unit = cbor
            .map_get_str("u")
            .and_then(CborValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(CashuCurrencyUnit::from_unit_str);
        let unit = explicit_unit.clone().unwrap_or_default();
        let memo = cbor
            .map_get_str("d")
            .and_then(CborValue::as_str)
            .map(str::to_string);
        let groups = cbor
            .map_get_str("t")
            .and_then(CborValue::as_array)
            .ok_or("cashuB missing 't' (token groups)")?;
        if groups.is_empty() {
            return Err("cashuB token groups array is empty".into());
        }
        let mut total_amount = 0u64;
        let mut secrets = Vec::new();
        let mut proof_keyset_ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for g in groups {
            let keyset_id = g
                .map_get_str("i")
                .and_then(CborValue::as_bytes)
                .filter(|b| !b.is_empty())
                .ok_or("cashuB group missing 'i' (keyset id)")?;
            let keyset_id_hex = hex::encode(keyset_id);
            let proofs = g
                .map_get_str("p")
                .and_then(CborValue::as_array)
                .ok_or("cashuB group missing 'p' (proofs)")?;
            if proofs.is_empty() {
                return Err("cashuB group has empty 'p' (proofs)".into());
            }
            for p in proofs {
                let amt = p
                    .map_get_str("a")
                    .and_then(CborValue::as_u64)
                    .ok_or("cashuB proof missing 'a' (amount)")?;
                let sec = p
                    .map_get_str("s")
                    .and_then(CborValue::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or("cashuB proof missing 's' (secret)")?;
                let _c_sig = p
                    .map_get_str("c")
                    .and_then(CborValue::as_bytes)
                    .filter(|b| b.len() == 33)
                    .ok_or("cashuB proof missing or invalid 'c' (signature)")?;
                if !seen.insert(sec.to_string()) {
                    return Err("Duplicate proof in cashuB token".into());
                }
                total_amount = total_amount
                    .checked_add(amt)
                    .ok_or("cashuB token amount overflow")?;
                secrets.push(sec.to_string());
                proof_keyset_ids.push(keyset_id_hex.clone());
            }
        }
        if secrets.is_empty() {
            return Err("cashuB token contains no proofs".into());
        }
        return Ok(DecodedCashuTokenOffline {
            mint_url,
            unit,
            explicit_unit,
            memo,
            total_amount,
            secrets,
            proof_keyset_ids,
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
        /// Optional explicit list of currency units to register; when empty, the engine
        /// inspects cached/remote mint info and registers all non-`auth` units (defaulting to `sat`).
        #[serde(default)]
        units: Vec<String>,
    },
    RemoveMint {
        mint_url: String,
    },
    ListMints,
    /// Sat-only unspent balance per mint (preserves legacy Bitcoin-only consumers).
    GetBalances,
    /// Unspent balances per `(mint_url, unit, amount)` across all non-`auth` units.
    GetBalancesByUnit,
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
        #[serde(default = "default_unit_sat")]
        unit: String,
        amount: u64,
        proofs: Vec<CashuProofDto>,
        #[serde(default = "default_true")]
        include_fee: bool,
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
        #[serde(default)]
        expected_sats: Option<u64>,
    },

    // --- Lightning Mint / Melt & MPP ---
    CreateMintQuote {
        mint_url: String,
        #[serde(default = "default_unit_sat")]
        unit: String,
        amount: u64,
        description: Option<String>,
    },
    CheckMintQuoteStatus {
        mint_url: String,
        quote_id: String,
        /// Optional method for NUT-20 key search fallback (`"bolt11"` or `"onchain"`).
        key_search_method: Option<String>,
        /// Optional unit hint (engine resolves authoritatively from localstore when stored).
        #[serde(default)]
        unit: Option<String>,
    },
    MintFromQuote {
        mint_url: String,
        quote_id: String,
        /// Optional unit hint (engine resolves authoritatively from localstore when stored).
        #[serde(default)]
        unit: Option<String>,
    },
    CreateMeltQuote {
        mint_url: String,
        #[serde(default = "default_unit_sat")]
        unit: String,
        invoice: String,
        is_bolt12: bool,
        amountless_msat: Option<u64>,
        mpp_amount_msat: Option<u64>,
    },
    CheckMeltQuoteStatus {
        mint_url: String,
        quote_id: String,
        /// Optional unit hint (engine resolves authoritatively from localstore when stored).
        #[serde(default)]
        unit: Option<String>,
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
        /// Optional unit hint (engine resolves authoritatively from localstore when stored).
        #[serde(default)]
        unit: Option<String>,
    },
    ExecuteMppMelt {
        legs: Vec<CashuMppLegInput>,
    },

    // --- NUT-30 On-Chain ---
    CreateOnchainDepositQuote {
        mint_url: String,
        #[serde(default = "default_unit_sat")]
        unit: String,
        amount: Option<u64>,
    },
    CheckOnchainDeposit {
        mint_url: String,
        quote_id: String,
        #[serde(default)]
        unit: Option<String>,
    },
    MintOnchainDeposit {
        mint_url: String,
        quote_id: String,
        #[serde(default)]
        unit: Option<String>,
    },
    GetOnchainMeltFeeOptions {
        mint_url: String,
        #[serde(default = "default_unit_sat")]
        unit: String,
        address: String,
        amount_sats: u64,
    },
    SelectOnchainMeltQuote {
        mint_url: String,
        #[serde(default = "default_unit_sat")]
        unit: String,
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
    ReleaseOrphanedMintQuoteReservations {
        #[serde(default)]
        mint_url: Option<String>,
    },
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
        #[serde(default)]
        unit: Option<String>,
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
    UnitBalances { balances: Vec<(String, String, u64)> },
    RevokedSend {
        reclaimed_amount: u64,
        #[serde(default = "default_unit_sat")]
        unit: String,
    },
    PendingProofsChecked {
        total_sats: u64,
        #[serde(default)]
        by_unit: Vec<(String, u64)>,
    },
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
#[allow(clippy::large_enum_variant)]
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

    #[test]
    fn verify_cashu_p2bk_lock_hex_handles_even_and_odd_parity_and_rejects_mismatches() {
        let secp = Secp256k1::new();
        let base_sk = SecretKey::from_slice(&[0x11u8; 32]).expect("base sk");
        // Guarantee we test BOTH even (`02`) and odd (`03`) receiver secret keys
        // locked against the canonical `02<x>` NIP-61 pubkey.
        let neg_sk = base_sk.negate();
        let pk_a = PublicKey::from_secret_key(&secp, &base_sk);
        let pk_b = PublicKey::from_secret_key(&secp, &neg_sk);
        assert_ne!(pk_a.serialize()[0], pk_b.serialize()[0]);

        let ephemeral_sk = SecretKey::from_slice(&[0x22u8; 32]).expect("ephemeral sk");
        let ephemeral_pk = PublicKey::from_secret_key(&secp, &ephemeral_sk);
        let ephemeral_pk_hex = hex::encode(ephemeral_pk.serialize());
        let wrong_sk_hex = "33".repeat(32);

        let blind_for = |target_pk: &PublicKey, slot: u8| -> String {
            let e_scalar = secp256k1::Scalar::from_be_bytes(ephemeral_sk.secret_bytes()).unwrap();
            let shared = target_pk.mul_tweak(&secp, &e_scalar).unwrap();
            let (z_xonly, _) = shared.x_only_public_key();
            let mut hasher = Sha256::new();
            hasher.update(b"Cashu_P2BK_v1");
            hasher.update(z_xonly.serialize());
            hasher.update([slot]);
            let d1: [u8; 32] = hasher.clone().finalize().into();
            let r = SecretKey::from_slice(&d1).unwrap_or_else(|_| {
                hasher.update([0xFF]);
                let d2: [u8; 32] = hasher.finalize().into();
                SecretKey::from_slice(&d2).unwrap()
            });
            let blinded = target_pk
                .combine(&PublicKey::from_secret_key(&secp, &r))
                .unwrap();
            hex::encode(blinded.serialize())
        };

        for receiver_sk in [base_sk, neg_sk] {
            let sk_hex = hex::encode(receiver_sk.secret_bytes());
            // Sender locks to canonical `02<x>` NIP-61 pubkey.
            let nip61_pk_hex = derive_nutzap_p2pk_pubkey_hex(&sk_hex).unwrap();
            let nip61_pk = PublicKey::from_slice(&hex::decode(&nip61_pk_hex).unwrap()).unwrap();
            let blinded_hex = blind_for(&nip61_pk, 0);

            assert!(verify_cashu_p2bk_lock_hex(
                &sk_hex,
                &ephemeral_pk_hex,
                &blinded_hex,
                0
            ));
            // Wrong slot, out-of-range slot, wrong secret key, and malformed hex must fail.
            assert!(!verify_cashu_p2bk_lock_hex(
                &sk_hex,
                &ephemeral_pk_hex,
                &blinded_hex,
                1
            ));
            assert!(!verify_cashu_p2bk_lock_hex(
                &sk_hex,
                &ephemeral_pk_hex,
                &blinded_hex,
                11
            ));
            assert!(!verify_cashu_p2bk_lock_hex(
                &wrong_sk_hex,
                &ephemeral_pk_hex,
                &blinded_hex,
                0
            ));
            assert!(!verify_cashu_p2bk_lock_hex(
                &sk_hex,
                "not-hex",
                &blinded_hex,
                0
            ));
        }
    }

    #[test]
    fn decode_cashu_token_offline_rejects_empty_proofs_and_missing_id_or_c() {
        use crate::nips::cashu_req::cbor_encode;

        let encode_v3 = |v: serde_json::Value| -> String {
            format!(
                "cashuA{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(serde_json::to_vec(&v).unwrap())
            )
        };
        let encode_v4 = |v: CborValue| -> String {
            let mut raw = Vec::new();
            cbor_encode(&v, &mut raw);
            format!(
                "cashuB{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
            )
        };

        // V3: empty proofs array rejected
        let v3_empty = encode_v3(serde_json::json!({
            "token": [{"mint": "https://mint.example", "proofs": []}],
            "unit": "sat"
        }));
        assert!(decode_cashu_token_offline(&v3_empty).is_err());

        // V3: missing "id" rejected
        let v3_no_id = encode_v3(serde_json::json!({
            "token": [{
                "mint": "https://mint.example",
                "proofs": [{"amount": 8, "secret": "s1", "C": format!("02{}", "11".repeat(32))}]
            }]
        }));
        assert!(decode_cashu_token_offline(&v3_no_id).is_err());

        // V3: missing "C" rejected
        let v3_no_c = encode_v3(serde_json::json!({
            "token": [{
                "mint": "https://mint.example",
                "proofs": [{"id": "009a1f293253e41e", "amount": 8, "secret": "s1"}]
            }]
        }));
        assert!(decode_cashu_token_offline(&v3_no_c).is_err());

        // V4: empty "t" groups rejected
        let v4_empty_t = encode_v4(CborValue::Map(vec![
            (CborValue::Text("m".into()), CborValue::Text("https://v4.mint".into())),
            (CborValue::Text("t".into()), CborValue::Array(vec![])),
        ]));
        assert!(decode_cashu_token_offline(&v4_empty_t).is_err());

        // V4: empty "p" proofs rejected
        let v4_empty_p = encode_v4(CborValue::Map(vec![
            (CborValue::Text("m".into()), CborValue::Text("https://v4.mint".into())),
            (
                CborValue::Text("t".into()),
                CborValue::Array(vec![CborValue::Map(vec![
                    (CborValue::Text("i".into()), CborValue::Bytes(vec![0; 8])),
                    (CborValue::Text("p".into()), CborValue::Array(vec![])),
                ])]),
            ),
        ]));
        assert!(decode_cashu_token_offline(&v4_empty_p).is_err());

        // V4: missing "i" (keyset id) rejected
        let v4_no_i = encode_v4(CborValue::Map(vec![
            (CborValue::Text("m".into()), CborValue::Text("https://v4.mint".into())),
            (
                CborValue::Text("t".into()),
                CborValue::Array(vec![CborValue::Map(vec![(
                    CborValue::Text("p".into()),
                    CborValue::Array(vec![CborValue::Map(vec![
                        (CborValue::Text("a".into()), CborValue::Unsigned(4)),
                        (CborValue::Text("s".into()), CborValue::Text("sec".into())),
                        (CborValue::Text("c".into()), CborValue::Bytes(vec![2u8; 33])),
                    ])]),
                )])]),
            ),
        ]));
        assert!(decode_cashu_token_offline(&v4_no_i).is_err());

        // V4: missing "c" (signature) and short "c" rejected
        for bad_c in [None, Some(vec![2u8; 16])] {
            let mut proof_fields = vec![
                (CborValue::Text("a".into()), CborValue::Unsigned(4)),
                (CborValue::Text("s".into()), CborValue::Text("sec".into())),
            ];
            if let Some(c_bytes) = bad_c {
                proof_fields.push((CborValue::Text("c".into()), CborValue::Bytes(c_bytes)));
            }
            let v4_bad_c = encode_v4(CborValue::Map(vec![
                (CborValue::Text("m".into()), CborValue::Text("https://v4.mint".into())),
                (
                    CborValue::Text("t".into()),
                    CborValue::Array(vec![CborValue::Map(vec![
                        (CborValue::Text("i".into()), CborValue::Bytes(vec![0; 8])),
                        (
                            CborValue::Text("p".into()),
                            CborValue::Array(vec![CborValue::Map(proof_fields)]),
                        ),
                    ])]),
                ),
            ]));
            assert!(decode_cashu_token_offline(&v4_bad_c).is_err());
        }
    }

    #[test]
    fn nut10_request_to_spending_conditions_enforces_hardened_rules() {
        let mk_pk = |byte: u8| -> String {
            derive_cashu_compressed_pubkey_hex(&format!("{byte:02x}{}", "ab".repeat(31))).unwrap()
        };
        let pk1 = mk_pk(1);
        let pk2 = mk_pk(2);
        let pk3 = mk_pk(3);
        let rf1 = mk_pk(4);
        let rf2 = mk_pk(5);

        // 1. Valid multisig + locktime + refund passes
        let valid = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["pubkeys".into(), pk2.clone(), pk3.clone()],
                vec!["n_sigs".into(), "2".into()],
                vec!["locktime".into(), "1900000000".into()],
                vec!["refund".into(), rf1.clone(), rf2.clone()],
                vec!["n_sigs_refund".into(), "2".into()],
                vec!["sigflag".into(), "SIG_ALL".into()],
            ]),
        };
        let spec = nut10_request_to_spending_conditions(&valid).expect("valid P2PK nut10");
        assert_eq!(spec.data_pubkey_hex, pk1);
        assert_eq!(spec.pubkeys_hex.as_ref().unwrap().len(), 2);
        assert_eq!(spec.refund_keys_hex.as_ref().unwrap().len(), 2);
        assert_eq!(spec.num_sigs, Some(2));
        assert_eq!(spec.num_sigs_refund, Some(2));
        assert!(spec.sig_all);

        // 2. Duplicate "pubkeys" or "refund" tags rejected
        let dup_pubkeys = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["pubkeys".into(), pk2.clone()],
                vec!["pubkeys".into(), pk3.clone()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&dup_pubkeys).is_err());

        let dup_refund = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["locktime".into(), "1900000000".into()],
                vec!["refund".into(), rf1.clone()],
                vec!["refund".into(), rf2.clone()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&dup_refund).is_err());

        // 3. Refund without locktime rejected
        let refund_no_locktime = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![vec!["refund".into(), rf1.clone()]]),
        };
        assert!(nut10_request_to_spending_conditions(&refund_no_locktime).is_err());

        // 4. n_sigs_refund without refund keys rejected
        let n_sigs_refund_no_refund = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["locktime".into(), "1900000000".into()],
                vec!["n_sigs_refund".into(), "1".into()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&n_sigs_refund_no_refund).is_err());

        // 5. Impossible n_sigs (> unique spend keys) and n_sigs_refund (> refund keys) rejected
        let too_many_sigs = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["pubkeys".into(), pk2.clone()],
                vec!["n_sigs".into(), "3".into()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&too_many_sigs).is_err());

        // Repeated data pubkey inside pubkeys does not add a second unique signer
        let repeated_data_key = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["pubkeys".into(), pk1.clone()],
                vec!["n_sigs".into(), "2".into()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&repeated_data_key).is_err());

        let too_many_refund_sigs = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![
                vec!["locktime".into(), "1900000000".into()],
                vec!["refund".into(), rf1.clone()],
                vec!["n_sigs_refund".into(), "2".into()],
            ]),
        };
        assert!(nut10_request_to_spending_conditions(&too_many_refund_sigs).is_err());

        // 6. Exceeding CASHU_MAX_LOCKING_SLOTS (11 total = 1 data + 11 pubkeys = 12) rejected
        let mut eleven_pubkeys = vec!["pubkeys".to_string()];
        for i in 10u8..21u8 {
            eleven_pubkeys.push(mk_pk(i));
        }
        let too_many_slots = CashuNut10SecretRequest {
            kind: "P2PK".into(),
            data: pk1.clone(),
            tags: Some(vec![eleven_pubkeys]),
        };
        assert!(nut10_request_to_spending_conditions(&too_many_slots).is_err());

        // 7. Non-P2PK kind (HTLC) rejected
        let htlc = CashuNut10SecretRequest {
            kind: "HTLC".into(),
            data: "11".repeat(32),
            tags: None,
        };
        assert!(nut10_request_to_spending_conditions(&htlc).is_err());
    }

    #[test]
    fn worker_request_serde_defaults_remain_backwards_compatible() {
        // Legacy wire payload without mint_url deserializes cleanly to None
        let rel: CashuWorkerRequest =
            serde_json::from_str(r#"{"op":"release_orphaned_mint_quote_reservations"}"#)
                .expect("legacy release request");
        assert!(matches!(
            rel,
            CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations { mint_url: None }
        ));

        // Legacy EstimateSendFee without include_fee/unit defaults to include_fee=true, unit="sat"
        let est: CashuWorkerRequest = serde_json::from_str(
            r#"{"op":"estimate_send_fee","mint_url":"https://m.example","amount":10,"proofs":[]}"#,
        )
        .expect("legacy estimate request");
        assert!(matches!(
            est,
            CashuWorkerRequest::EstimateSendFee {
                include_fee: true,
                ref unit,
                ..
            } if unit == "sat"
        ));

        // Legacy AddMint without units defaults to empty vec
        let add: CashuWorkerRequest =
            serde_json::from_str(r#"{"op":"add_mint","mint_url":"https://m.example"}"#)
                .expect("legacy add_mint");
        assert!(matches!(
            add,
            CashuWorkerRequest::AddMint { ref units, .. } if units.is_empty()
        ));

        // Legacy CreateMintQuote / CreateMeltQuote / GetUnspentProofs default unit cleanly
        let mq: CashuWorkerRequest = serde_json::from_str(
            r#"{"op":"create_mint_quote","mint_url":"https://m.example","amount":100,"description":null}"#,
        )
        .expect("legacy create_mint_quote");
        assert!(matches!(
            mq,
            CashuWorkerRequest::CreateMintQuote { ref unit, .. } if unit == "sat"
        ));
        let uq: CashuWorkerRequest =
            serde_json::from_str(r#"{"op":"get_unspent_proofs","mint_url":"https://m.example"}"#)
                .expect("legacy get_unspent_proofs");
        assert!(matches!(
            uq,
            CashuWorkerRequest::GetUnspentProofs { unit: None, .. }
        ));
    }

    #[test]
    fn cashu_unit_normalization_ordering_and_auth_detection() {
        assert_eq!(normalize_cashu_unit(""), "sat");
        assert_eq!(normalize_cashu_unit("  SAT "), "sat");
        assert_eq!(normalize_cashu_unit("USD"), "usd");
        assert_eq!(normalize_cashu_unit("Eur"), "eur");
        assert!(is_auth_unit("auth"));
        assert!(is_auth_unit(" AUTH "));
        assert!(!is_auth_unit("sat"));
        assert!(!is_auth_unit("usd"));

        let mut units = vec!["zzz", "eur", "sat", "usd", "msat", "aaa"];
        units.sort_by_key(|u| cashu_unit_sort_key(u));
        assert_eq!(units, vec!["sat", "msat", "usd", "eur", "aaa", "zzz"]);
    }

    #[test]
    fn cashu_amount_lossless_formatting_and_input_parsing() {
        assert_eq!(format_cashu_amount(0, "sat"), "0 sats");
        assert_eq!(format_cashu_amount(1, "sat"), "1 sat");
        assert_eq!(format_cashu_amount(1_500, "SAT"), "1,500 sats");
        assert_eq!(format_cashu_amount(2_000, "msat"), "2,000 msat");
        assert_eq!(format_cashu_amount(1_250, "usd"), "$12.50 USD");
        assert_eq!(format_cashu_amount(5, "usd"), "$0.05 USD");
        assert_eq!(format_cashu_amount(100_000, "USD"), "$1,000.00 USD");
        assert_eq!(format_cashu_amount(1_005, "eur"), "€10.05 EUR");
        assert_eq!(format_cashu_amount(500, "gbp"), "£5.00 GBP");
        assert_eq!(format_cashu_amount(42, "chf"), "0.42 CHF");
        assert_eq!(format_cashu_amount(1_000, "jpy"), "¥1,000 JPY");
        assert_eq!(format_cashu_amount(42, "points"), "42 POINTS");

        assert_eq!(format_cashu_amount_short(1_250, "usd"), "$12.50");
        assert_eq!(format_cashu_amount_short(500, "eur"), "€5.00");
        assert_eq!(format_cashu_amount_short(1_500, "sat"), "1,500 sats");

        assert_eq!(format_cashu_input_value(525, "usd"), "5.25");
        assert_eq!(format_cashu_input_value(5, "usd"), "0.05");
        assert_eq!(format_cashu_input_value(1_500, "sat"), "1500");

        // Exact decimal parsing without f64
        assert_eq!(parse_cashu_amount_input("1000", "sat"), Ok(1_000));
        assert_eq!(parse_cashu_amount_input("1,000", "sat"), Ok(1_000));
        assert_eq!(parse_cashu_amount_input("5", "usd"), Ok(500));
        assert_eq!(parse_cashu_amount_input("5.2", "usd"), Ok(520));
        assert_eq!(parse_cashu_amount_input("5.25", "usd"), Ok(525));
        assert_eq!(parse_cashu_amount_input(".05", "usd"), Ok(5));
        assert_eq!(parse_cashu_amount_input("5.", "usd"), Ok(500));
        assert_eq!(parse_cashu_amount_input("$1,234.56", "usd"), Ok(123_456));
        assert_eq!(parse_cashu_amount_input("€19.99", "eur"), Ok(1_999));
        // Classic IEEE-754 float trap: 19.99 * 100.0 = 1998.9999999999998
        assert_eq!(parse_cashu_amount_input("19.99", "usd"), Ok(1_999));
        assert_eq!(parse_cashu_amount_input("0.29", "usd"), Ok(29));
        assert_eq!(parse_cashu_amount_input("99999999999999.99", "usd"), Ok(9_999_999_999_999_999));

        // Rejections
        assert!(parse_cashu_amount_input("", "sat").is_err());
        assert!(parse_cashu_amount_input("0", "sat").is_err());
        assert!(parse_cashu_amount_input("1.5", "sat").is_err());
        assert!(parse_cashu_amount_input("0.00", "usd").is_err());
        assert!(parse_cashu_amount_input("1.234", "usd").is_err());
        assert!(parse_cashu_amount_input("-5", "usd").is_err());
        assert!(parse_cashu_amount_input(".", "usd").is_err());
        assert!(parse_cashu_amount_input("1.2.3", "usd").is_err());
        assert!(parse_cashu_amount_input("999999999999999999999", "usd").is_err());
    }

    #[test]
    fn cashu_melt_quote_dto_payment_method_roundtrips_and_defaults_legacy_to_bolt11() {
        let bolt12_dto = CashuMeltQuoteDto {
            quote_id: "q-b12".into(),
            invoice: "lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrcgq".into(),
            amount: 100,
            fee_reserve: 2,
            expiry: 1_800_000_000,
            state: CashuMeltQuoteState::Unpaid,
            payment_proof: None,
            mint_url: "https://mint.example.com".into(),
            payment_method: "bolt12".into(),
            unit: "sat".into(),
        };
        assert!(bolt12_dto.is_bolt12());
        let json = serde_json::to_string(&bolt12_dto).unwrap();
        let parsed: CashuMeltQuoteDto = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.payment_method, "bolt12");
        assert!(parsed.is_bolt12());

        // Legacy serialized payload without `payment_method` defaults to `"bolt11"`.
        let legacy_json = serde_json::json!({
            "quote_id": "q-legacy",
            "invoice": "lnbc100n1...",
            "amount": 100,
            "fee_reserve": 2,
            "expiry": 1_800_000_000u64,
            "state": "UNPAID",
            "payment_proof": null,
            "mint_url": "https://mint.example.com",
            "unit": "sat"
        });
        let legacy: CashuMeltQuoteDto = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.payment_method, "bolt11");
        assert!(!legacy.is_bolt12());
    }

    #[test]
    fn decode_cashu_token_offline_preserves_explicit_unit_and_canonicalizes_escrow_mints() {
        let body_no_unit = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": 10,
                    "secret": "sec-no-unit",
                    "C": format!("02{}", "11".repeat(32))
                }]
            }]
        });
        let tok_no_unit = format!(
            "cashuA{}",
            GeneralPurpose::new(&alphabet::URL_SAFE, GeneralPurposeConfig::new())
                .encode(serde_json::to_vec(&body_no_unit).unwrap())
        );
        let decoded = decode_cashu_token_offline(&tok_no_unit).unwrap();
        assert_eq!(decoded.unit, CashuCurrencyUnit::Sat);
        assert_eq!(decoded.explicit_unit, None);
        assert_eq!(decoded.proof_keyset_ids, vec!["009a1f293253e41e"]);

        let body_sat = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": 10,
                    "secret": "sec-sat",
                    "C": format!("02{}", "11".repeat(32))
                }]
            }],
            "unit": "sat"
        });
        let tok_sat = format!(
            "cashuA{}",
            GeneralPurpose::new(&alphabet::URL_SAFE, GeneralPurposeConfig::new())
                .encode(serde_json::to_vec(&body_sat).unwrap())
        );
        let decoded_sat = decode_cashu_token_offline(&tok_sat).unwrap();
        assert_eq!(decoded_sat.explicit_unit, Some(CashuCurrencyUnit::Sat));

        assert_eq!(
            canonicalize_escrow_mint_url("HTTPS://Mint.Example.com:443/").unwrap(),
            "https://mint.example.com"
        );
        // SSRF protection: loopback, RFC 1918 private, link-local/IMDS, ULA, and local hosts must be rejected.
        for ssrf_url in [
            "http://127.0.0.1:3338/",
            "http://localhost:3338/",
            "http://[::1]:3338/",
            "https://127.0.0.1:3338/",
            "https://localhost/",
            "https://[::1]/",
            "https://10.0.0.1/",
            "https://172.16.0.1/",
            "https://192.168.1.1/",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/",
            "https://[fc00::1]/",
            "https://[fe80::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://mint.local/",
            "http://127.0.0.1.evil.com/",
        ] {
            assert!(
                canonicalize_escrow_mint_url(ssrf_url).is_err(),
                "expected SSRF rejection for {ssrf_url}"
            );
        }
        assert!(canonicalize_escrow_mint_url("https://user:pass@mint.example.com").is_err());
        assert!(canonicalize_escrow_mint_url("https://mint.example.com/?a=1").is_err());
        assert!(canonicalize_escrow_mint_url("https://mint.example.com/#frag").is_err());
        assert!(canonicalize_escrow_mint_url("http://mint.example.com").is_err());
        let too_long = format!("https://{}.example.com", "a".repeat(MAX_ESCROW_MINT_URL_LEN));
        assert!(canonicalize_escrow_mint_url(&too_long).is_err());
    }

    #[test]
    fn validate_escrow_token_2of3_structure_enforces_p2pk_invariants() {
        let mk_xonly = |byte: u8| -> String {
            let sk_hex = format!("{byte:02x}{}", "cd".repeat(31));
            secret_key_hex_to_xonly_pubkey_hex(&sk_hex).unwrap()
        };
        let buyer_x = mk_xonly(1);
        let seller_x = mk_xonly(2);
        let node_x = mk_xonly(3);
        let attacker_x = mk_xonly(4);
        let p_b = format!("02{buyer_x}");
        let p_b_odd = format!("03{buyer_x}");
        let p_s = format!("02{seller_x}");
        let p_m = format!("02{node_x}");
        let p_att = format!("02{attacker_x}");

        let mk_decoded = |secrets: Vec<String>, total_amount: u64| DecodedCashuTokenOffline {
            mint_url: "https://mint.example.com/".to_string(),
            unit: CashuCurrencyUnit::Sat,
            explicit_unit: Some(CashuCurrencyUnit::Sat),
            memo: None,
            total_amount,
            proof_keyset_ids: vec!["009a1f293253e41e".to_string(); secrets.len()],
            secrets,
        };
        let mk_secret = |nonce: &str, data: &str, tags: Vec<Vec<&str>>| -> String {
            serde_json::json!([
                "P2PK",
                {
                    "nonce": nonce,
                    "data": data,
                    "tags": tags
                }
            ])
            .to_string()
        };

        let valid_s1 = mk_secret(
            "n1",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", "1800003600"],
                vec!["refund", &p_s],
                vec!["sigflag", "SIG_INPUTS"],
            ],
        );
        let valid_s2 = mk_secret(
            "n2",
            &p_m,
            vec![
                vec!["pubkeys", &p_b, &p_s],
                vec!["n_sigs", "2"],
                vec!["locktime", "1800007200"],
                vec!["refund", &p_s],
            ],
        );

        // Valid 2-of-3 passes both Track B/C (min_locktime_secs = None) and Track A (Some floor).
        let valid_decoded = mk_decoded(vec![valid_s1.clone(), valid_s2.clone()], 10_000);
        assert!(validate_escrow_token_2of3_structure(
            &valid_decoded,
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://MINT.example.com:443"),
            Some(10_000),
            None,
        )
        .is_ok());
        assert!(validate_escrow_token_2of3_structure(
            &valid_decoded,
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            Some(1_800_000_000),
        )
        .is_ok());
        // Track A min locktime floor rejects proofs earlier than required floor.
        assert!(validate_escrow_token_2of3_structure(
            &valid_decoded,
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            Some(1_800_005_000),
        )
        .is_err());

        // Parity-twin spoofing (`02||x_B` + `03||x_B` filling 2 of the 3 slots) rejected.
        let parity_twin_in_pubkeys = mk_secret(
            "n-twin-1",
            &p_b,
            vec![
                vec!["pubkeys", &p_b_odd, &p_s],
                vec!["n_sigs", "2"],
                vec!["locktime", "1800003600"],
                vec!["refund", &p_s],
            ],
        );
        assert!(validate_escrow_token_2of3_structure(
            &mk_decoded(vec![parity_twin_in_pubkeys], 10_000),
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            None,
        )
        .is_err());
        let parity_twin_extra_slot = mk_secret(
            "n-twin-2",
            &p_b,
            vec![
                vec!["pubkeys", &p_b_odd, &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", "1800003600"],
                vec!["refund", &p_s],
            ],
        );
        assert!(validate_escrow_token_2of3_structure(
            &mk_decoded(vec![parity_twin_extra_slot], 10_000),
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            None,
        )
        .is_err());

        // Duplicate proof secrets rejected (prevents oracle replay / inflation).
        let dup_secret_err = validate_escrow_token_2of3_structure(
            &mk_decoded(vec![valid_s1.clone(), valid_s1.clone()], 10_000),
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            None,
        )
        .unwrap_err();
        assert!(dup_secret_err.contains("duplicate proof secret"), "got: {dup_secret_err}");

        // SIG_ALL rejected.
        let sig_all = mk_secret(
            "n-sigall",
            &p_b,
            vec![
                vec!["pubkeys", &p_s, &p_m],
                vec!["n_sigs", "2"],
                vec!["locktime", "1800003600"],
                vec!["refund", &p_s],
                vec!["sigflag", "SIG_ALL"],
            ],
        );
        assert!(validate_escrow_token_2of3_structure(
            &mk_decoded(vec![sig_all], 10_000),
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            None,
        )
        .is_err());

        // Wrong refund key (buyer or attacker instead of seller) rejected.
        for bad_refund in [&p_b, &p_att] {
            let wrong_refund = mk_secret(
                "n-badref",
                &p_b,
                vec![
                    vec!["pubkeys", &p_s, &p_m],
                    vec!["n_sigs", "2"],
                    vec!["locktime", "1800003600"],
                    vec!["refund", bad_refund],
                ],
            );
            assert!(validate_escrow_token_2of3_structure(
                &mk_decoded(vec![wrong_refund], 10_000),
                &buyer_x,
                &seller_x,
                &node_x,
                Some("https://mint.example.com"),
                Some(10_000),
                None,
            )
            .is_err());
        }

        // Arbitrary Nostr event preimage `[0, ...]` rejected (signing oracle blocked).
        let nostr_preimage = format!("[0,\"{buyer_x}\",1700000000,1,[],\"forged\"]");
        assert!(validate_escrow_token_2of3_structure(
            &mk_decoded(vec![nostr_preimage], 10_000),
            &buyer_x,
            &seller_x,
            &node_x,
            Some("https://mint.example.com"),
            Some(10_000),
            None,
        )
        .is_err());
    }

    #[test]
    fn parse_cashu_p2pk_pubkey_hex_does_not_panic_on_multibyte_utf8() {
        // Multi-byte char crossing byte index 5 must return Err rather than panicking.
        assert!(parse_cashu_p2pk_pubkey_hex("éééééé").is_err());
        assert!(parse_cashu_p2pk_pubkey_hex("abcd🦀efgh").is_err());
    }
}
