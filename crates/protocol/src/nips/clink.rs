//! Pure-Rust CLINK (Common Lightning Interface for Nostr Keys) protocol codec,
//! Bech32 TLV pointer parser (`noffer1…`, `ndebit1…`, `nmanage1…`), and JSON
//! wire DTOs for ephemeral kinds `21001` (Offers), `21002` (Debits), and
//! `21003` (Manage).
//!
//! Zero async, Dioxus, network, or wallet-signing dependencies so every build
//! variant can decode, validate, and serialize CLINK pointers and payloads.
//!
//! Deliberately isolated from NIP-19 entity parsing so `noffer`/`ndebit`/`nmanage`
//! prefixes do not widen app-wide NIP-19 matching.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32, Hrp};
use nostr::types::url::RelayUrl;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Ephemeral event kind for CLINK Offers (request, response, and optional receipt).
pub const CLINK_KIND_OFFER: u16 = 21001;
/// Ephemeral event kind for CLINK Debits (payment & budget request/response).
pub const CLINK_KIND_DEBIT: u16 = 21002;
/// Ephemeral event kind for CLINK Manage (delegated offer CRUD request/response).
pub const CLINK_KIND_MANAGE: u16 = 21003;

/// Protocol version tag name shared by all CLINK requests and responses.
pub const CLINK_VERSION_TAG: &str = "clink_version";
/// Current CLINK wire version value.
pub const CLINK_VERSION_CURRENT: &str = "1";

/// Maximum description length permitted in CLINK Offer requests per spec.
pub const CLINK_OFFER_MAX_DESCRIPTION_CHARS: usize = 100;

/// CLINK-local TLV field indices (separate from NIP-19 TLV assignments).
mod tlv {
    pub const PUBKEY: u8 = 0;
    pub const RELAY: u8 = 1;
    pub const POINTER: u8 = 2;
    // Offers (`noffer`)
    pub const PRICE_TYPE: u8 = 3;
    pub const PRICE: u8 = 4;
    pub const CURRENCY: u8 = 5;
    // Debits (`ndebit`)
    pub const K1: u8 = 3;
}

/// Regex matching bare CLINK pointers (`noffer1…`, `ndebit1…`, `nmanage1…`) in free text.
static CLINK_POINTER_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b(noffer1|ndebit1|nmanage1)([qpzry9x8gf2tvdw0s3jn54khce6mua7l]+)\b")
        .expect("valid CLINK pointer regex")
});

/// Pricing mode for a CLINK Offer (`noffer` TLV 3).
///
/// When TLV 3 is absent on decode, defaults to [`OfferPriceType::Spontaneous`];
/// malformed or unknown TLV 3 values fail closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfferPriceType {
    /// Fixed satoshi price encoded in TLV 4 (`0`).
    Fixed,
    /// Variable / fiat-denominated price converted to sats by the service at request time (`1`).
    Variable,
    /// Spontaneous ("pay what you want"): payer supplies `amount_sats` (`2`).
    Spontaneous,
}

impl OfferPriceType {
    pub const fn code(self) -> u8 {
        match self {
            Self::Fixed => 0,
            Self::Variable => 1,
            Self::Spontaneous => 2,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Fixed),
            1 => Some(Self::Variable),
            2 => Some(Self::Spontaneous),
            _ => None,
        }
    }
}

/// Decoded CLINK Offers pointer (`noffer1…`, kind `21001`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NOffer {
    /// 64-char lowercase hex 32-byte public key of the offer service (TLV 0).
    pub pubkey: String,
    /// Normalized `ws://` / `wss://` relay URLs where the service listens (TLV 1).
    pub relays: Vec<String>,
    /// Optional opaque offer identifier routed by the service (TLV 2).
    pub pointer: Option<String>,
    /// Offer pricing mode (TLV 3; defaults to `Spontaneous` when absent).
    pub price_type: OfferPriceType,
    /// Optional price in satoshis (TLV 4: 4-byte unsigned big-endian `u32`).
    pub price_sats: Option<u64>,
    /// Optional currency hint (TLV 5, UTF-8; dormant in current services).
    pub currency: Option<String>,
}

impl NOffer {
    pub const HRP: &'static str = "noffer";

    /// Re-encode this offer as a canonical bare `noffer1…` standard Bech32 string.
    ///
    /// Always emits TLV 3 (`price_type`) for cross-implementation decoder compatibility.
    pub fn encode(&self) -> Result<String, String> {
        let pk_bytes = decode_32_byte_hex(&self.pubkey, "offer pubkey")?;
        let mut buf = Vec::new();
        push_tlv(&mut buf, tlv::PUBKEY, &pk_bytes)?;
        for relay in &self.relays {
            if !relay.trim().is_empty() {
                push_tlv(&mut buf, tlv::RELAY, relay.trim().as_bytes())?;
            }
        }
        if let Some(ref ptr) = self.pointer {
            push_tlv(&mut buf, tlv::POINTER, ptr.as_bytes())?;
        }
        push_tlv(&mut buf, tlv::PRICE_TYPE, &[self.price_type.code()])?;
        if let Some(price) = self.price_sats {
            let price_u32 = u32::try_from(price)
                .map_err(|_| format!("CLINK offer price {price} exceeds 4-byte unsigned TLV limit"))?;
            push_tlv(&mut buf, tlv::PRICE, &price_u32.to_be_bytes())?;
        }
        if let Some(ref cur) = self.currency
            && !cur.trim().is_empty()
        {
            push_tlv(&mut buf, tlv::CURRENCY, cur.trim().as_bytes())?;
        }
        encode_bech32_standard(Self::HRP, &buf)
    }

    fn parse_tlv(bytes: &[u8]) -> Option<Self> {
        let entries = parse_tlv_entries(bytes)?;
        let pubkey = singleton_32_byte_hex(&entries, tlv::PUBKEY).ok()??;
        let relays = collect_relays(&entries)?;
        let pointer = singleton_utf8(&entries, tlv::POINTER).ok()?;
        let price_type = match singleton_tlv(&entries, tlv::PRICE_TYPE).ok()? {
            None => OfferPriceType::Spontaneous,
            Some(v) if v.len() == 1 => OfferPriceType::from_code(v[0])?,
            Some(_) => return None,
        };
        let price_sats = match singleton_tlv(&entries, tlv::PRICE).ok()? {
            None => None,
            Some(v) => {
                let arr: [u8; 4] = v.try_into().ok()?;
                Some(u64::from(u32::from_be_bytes(arr)))
            }
        };
        if price_type == OfferPriceType::Fixed && price_sats.is_none() {
            return None;
        }
        let currency = singleton_utf8(&entries, tlv::CURRENCY)
            .ok()?
            .filter(|s| !s.is_empty());
        Some(Self {
            pubkey,
            relays,
            pointer,
            price_type,
            price_sats,
            currency,
        })
    }
}

/// Decoded CLINK Debits pointer (`ndebit1…`, kind `21002`).
///
/// Either *static* (`k1 == None`, reusable spend-only wallet source) or a
/// single-use *session* pointer (`k1 == Some(64-hex)`, scan-to-pull flow).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NDebit {
    /// 64-char lowercase hex 32-byte public key of the debit service (TLV 0).
    pub pubkey: String,
    /// Normalized `ws://` / `wss://` relay URLs where the service listens (TLV 1).
    pub relays: Vec<String>,
    /// Optional opaque debit pointer identifier (TLV 2).
    pub pointer: Option<String>,
    /// Optional 32-byte single-use session id (TLV 3, 64 lowercase hex chars).
    pub k1: Option<String>,
}

impl NDebit {
    pub const HRP: &'static str = "ndebit";

    /// Returns `true` when this pointer carries a single-use session `k1`.
    pub fn is_session(&self) -> bool {
        self.k1.is_some()
    }

    /// Re-encode this debit pointer as a canonical bare `ndebit1…` standard Bech32 string.
    pub fn encode(&self) -> Result<String, String> {
        let pk_bytes = decode_32_byte_hex(&self.pubkey, "debit pubkey")?;
        let mut buf = Vec::new();
        push_tlv(&mut buf, tlv::PUBKEY, &pk_bytes)?;
        for relay in &self.relays {
            if !relay.trim().is_empty() {
                push_tlv(&mut buf, tlv::RELAY, relay.trim().as_bytes())?;
            }
        }
        if let Some(ref ptr) = self.pointer {
            push_tlv(&mut buf, tlv::POINTER, ptr.as_bytes())?;
        }
        if let Some(ref k1) = self.k1 {
            let k1_bytes = decode_32_byte_hex(k1, "debit k1 session id")?;
            push_tlv(&mut buf, tlv::K1, &k1_bytes)?;
        }
        encode_bech32_standard(Self::HRP, &buf)
    }

    fn parse_tlv(bytes: &[u8]) -> Option<Self> {
        let entries = parse_tlv_entries(bytes)?;
        let pubkey = singleton_32_byte_hex(&entries, tlv::PUBKEY).ok()??;
        let relays = collect_relays(&entries)?;
        let pointer = singleton_utf8(&entries, tlv::POINTER).ok()?;
        let k1 = singleton_32_byte_hex(&entries, tlv::K1).ok()?;
        Some(Self {
            pubkey,
            relays,
            pointer,
            k1,
        })
    }
}

/// Decoded CLINK Manage pointer (`nmanage1…`, kind `21003`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NManage {
    /// 64-char lowercase hex 32-byte public key of the wallet server (TLV 0).
    pub pubkey: String,
    /// Normalized `ws://` / `wss://` relay URLs where the server listens (TLV 1).
    pub relays: Vec<String>,
    /// Optional opaque delegation pointer identifier (TLV 2).
    pub pointer: Option<String>,
}

impl NManage {
    pub const HRP: &'static str = "nmanage";

    /// Re-encode this manage pointer as a canonical bare `nmanage1…` standard Bech32 string.
    pub fn encode(&self) -> Result<String, String> {
        let pk_bytes = decode_32_byte_hex(&self.pubkey, "manage pubkey")?;
        let mut buf = Vec::new();
        push_tlv(&mut buf, tlv::PUBKEY, &pk_bytes)?;
        for relay in &self.relays {
            if !relay.trim().is_empty() {
                push_tlv(&mut buf, tlv::RELAY, relay.trim().as_bytes())?;
            }
        }
        if let Some(ref ptr) = self.pointer {
            push_tlv(&mut buf, tlv::POINTER, ptr.as_bytes())?;
        }
        encode_bech32_standard(Self::HRP, &buf)
    }

    fn parse_tlv(bytes: &[u8]) -> Option<Self> {
        let entries = parse_tlv_entries(bytes)?;
        let pubkey = singleton_32_byte_hex(&entries, tlv::PUBKEY).ok()??;
        let relays = collect_relays(&entries)?;
        let pointer = singleton_utf8(&entries, tlv::POINTER).ok()?;
        Some(Self {
            pubkey,
            relays,
            pointer,
        })
    }
}

/// Unified decoded CLINK pointer (`noffer1…`, `ndebit1…`, or `nmanage1…`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClinkPointer {
    Offer(NOffer),
    Debit(NDebit),
    Manage(NManage),
}

impl ClinkPointer {
    pub fn pubkey(&self) -> &str {
        match self {
            Self::Offer(o) => &o.pubkey,
            Self::Debit(d) => &d.pubkey,
            Self::Manage(m) => &m.pubkey,
        }
    }

    pub fn relays(&self) -> &[String] {
        match self {
            Self::Offer(o) => &o.relays,
            Self::Debit(d) => &d.relays,
            Self::Manage(m) => &m.relays,
        }
    }

    pub fn pointer_id(&self) -> Option<&str> {
        match self {
            Self::Offer(o) => o.pointer.as_deref(),
            Self::Debit(d) => d.pointer.as_deref(),
            Self::Manage(m) => m.pointer.as_deref(),
        }
    }

    pub fn encode(&self) -> Result<String, String> {
        match self {
            Self::Offer(o) => o.encode(),
            Self::Debit(d) => d.encode(),
            Self::Manage(m) => m.encode(),
        }
    }
}

/// Standalone CLINK Bech32 pointer parser (deliberately separate from NIP-19).
pub struct ClinkPointerParser;

impl ClinkPointerParser {
    /// Parse a single CLINK pointer (`noffer1…`, `ndebit1…`, `nmanage1…`).
    ///
    /// Tolerates leading/trailing whitespace and optional `nostr:` / `lightning:` URI
    /// schemes on decode while strictly requiring a valid standard Bech32 checksum.
    pub fn parse(raw: &str) -> Option<ClinkPointer> {
        let mut cleaned = raw.trim();
        for prefix in ["nostr://", "nostr:", "lightning://", "lightning:"] {
            if let Some(rest) = crate::wallet_uri::strip_ascii_prefix_ci(cleaned, prefix) {
                cleaned = rest.trim();
                break;
            }
        }
        if cleaned.is_empty() {
            return None;
        }
        let checked = CheckedHrpstring::new::<Bech32>(cleaned).ok()?;
        checked.validate_segwit_padding().ok()?;
        let hrp = checked.hrp().as_str().to_ascii_lowercase();
        let bytes: Vec<u8> = checked.byte_iter().collect();
        if bytes.is_empty() {
            return None;
        }
        match hrp.as_str() {
            NOffer::HRP => NOffer::parse_tlv(&bytes).map(ClinkPointer::Offer),
            NDebit::HRP => NDebit::parse_tlv(&bytes).map(ClinkPointer::Debit),
            NManage::HRP => NManage::parse_tlv(&bytes).map(ClinkPointer::Manage),
            _ => None,
        }
    }

    /// Parse a single string strictly as an [`NOffer`].
    pub fn parse_offer(raw: &str) -> Option<NOffer> {
        match Self::parse(raw)? {
            ClinkPointer::Offer(o) => Some(o),
            _ => None,
        }
    }

    /// Parse a single string strictly as an [`NDebit`].
    pub fn parse_debit(raw: &str) -> Option<NDebit> {
        match Self::parse(raw)? {
            ClinkPointer::Debit(d) => Some(d),
            _ => None,
        }
    }

    /// Parse a single string strictly as an [`NManage`].
    pub fn parse_manage(raw: &str) -> Option<NManage> {
        match Self::parse(raw)? {
            ClinkPointer::Manage(m) => Some(m),
            _ => None,
        }
    }

    /// Extract and decode every valid CLINK pointer embedded in free text.
    pub fn parse_all(content: &str) -> Vec<ClinkPointer> {
        CLINK_POINTER_REGEX
            .find_iter(content)
            .filter_map(|m| Self::parse(m.as_str()))
            .collect()
    }
}

// ============================================================================
// Wire Payloads & Error Codes (Kinds 21001, 21002, 21003)
// ============================================================================

/// Inclusive satoshi range attached to `InvalidAmount` responses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SatRange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

/// Clock-skew detail attached to GFY `ExpiredRequest` (`code: 3`) responses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GfyDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_delta_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_delta_ms: Option<u64>,
}

/// Offer error codes returned in [`OfferResponse::code`].
pub mod offer_error_code {
    pub const INVALID_OFFER: u32 = 1;
    pub const TEMPORARY_FAILURE: u32 = 2;
    pub const EXPIRED_OR_MOVED: u32 = 3;
    pub const UNSUPPORTED_FEATURE: u32 = 4;
    pub const INVALID_AMOUNT: u32 = 5;
}

/// Shared GFY error codes returned in [`DebitResponse::code`] and [`ManageResponse::code`].
pub mod gfy_error_code {
    pub const REQUEST_DENIED: u32 = 1;
    pub const TEMPORARY_FAILURE: u32 = 2;
    pub const EXPIRED_REQUEST: u32 = 3;
    pub const RATE_LIMITED: u32 = 4;
    pub const INVALID_AMOUNT: u32 = 5;
    pub const INVALID_REQUEST: u32 = 6;
}

/// Decrypted request payload for CLINK Offers (`kind:21001`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OfferRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_sats: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payer_data: Option<HashMap<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zap: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl OfferRequest {
    /// Build an offer request from a decoded [`NOffer`], capping `description` at
    /// [`CLINK_OFFER_MAX_DESCRIPTION_CHARS`] Unicode scalar values per spec.
    pub fn for_offer(
        offer: &NOffer,
        amount_sats: Option<u64>,
        description: Option<&str>,
    ) -> Self {
        let capped_desc = description
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(CLINK_OFFER_MAX_DESCRIPTION_CHARS).collect::<String>());
        Self {
            offer: offer.pointer.clone(),
            amount_sats: amount_sats.or(offer.price_sats),
            payer_data: None,
            zap: None,
            expires_in_seconds: None,
            description: capped_desc,
        }
    }
}

/// Decrypted response payload from a CLINK Offers service (`kind:21001`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bolt11: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<SatRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
}

impl OfferResponse {
    pub fn is_success(&self) -> bool {
        self.bolt11
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Optional post-settlement receipt event payload (`kind:21001`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferReceipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub res: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preimage: Option<String>,
}

impl OfferReceipt {
    pub const OK: &'static str = "ok";

    pub fn is_ok(&self) -> bool {
        self.res.as_deref() == Some(Self::OK)
    }
}

/// Recurring cadence unit for a CLINK Debit budget request (`day`, `week`, or `month`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DebitFrequencyUnit {
    Day,
    Week,
    Month,
}

impl DebitFrequencyUnit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }
}

/// Recurring cadence attached to a CLINK Debit budget request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebitFrequency {
    pub number: u32,
    pub unit: DebitFrequencyUnit,
}

/// Decrypted request payload for CLINK Debits (`kind:21002`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebitRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_sats: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bolt11: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k1: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency: Option<DebitFrequency>,
}

impl DebitRequest {
    /// Build a direct BOLT11 payment request for a decoded [`NDebit`].
    pub fn pay_invoice(
        debit: &NDebit,
        bolt11: String,
        amount_sats: Option<u64>,
        description: Option<String>,
    ) -> Self {
        Self {
            pointer: debit.pointer.clone(),
            amount_sats,
            bolt11: Some(bolt11),
            description: description.filter(|s| !s.trim().is_empty()),
            k1: debit.k1.clone(),
            frequency: None,
        }
    }

    /// Build a one-time (`frequency: None`) or recurring (`frequency: Some(...)`) budget request.
    pub fn request_budget(
        debit: &NDebit,
        amount_sats: u64,
        frequency: Option<DebitFrequency>,
        description: Option<String>,
    ) -> Self {
        Self {
            pointer: debit.pointer.clone(),
            amount_sats: Some(amount_sats),
            bolt11: None,
            description: description.filter(|s| !s.trim().is_empty()),
            k1: debit.k1.clone(),
            frequency,
        }
    }
}

/// Decrypted response payload from a CLINK Debits service (`kind:21002`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebitResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub res: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preimage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<SatRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<GfyDelta>,
}

impl DebitResponse {
    pub const OK: &'static str = "ok";
    pub const GFY: &'static str = "GFY";

    pub fn is_ok(&self) -> bool {
        self.res.as_deref() == Some(Self::OK)
    }

    /// Build a human-readable failure detail line surfacing GFY `range`, `retry_after`, or `delta`.
    pub fn failure_detail(&self) -> Option<String> {
        if self.is_ok() {
            return None;
        }
        let base = self
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let extra = if let Some(ref range) = self.range {
            let min = range
                .min
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string());
            let max = range
                .max
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".to_string());
            Some(format!("allowed {min} to {max} sats"))
        } else if let Some(retry) = self.retry_after {
            Some(format!("retry after {retry}"))
        } else {
            self.delta.as_ref().and_then(|d| {
                Some(format!(
                    "clock delta {}ms (max {}ms)",
                    d.actual_delta_ms?, d.max_delta_ms?
                ))
            })
        };
        match (base, extra) {
            (Some(b), Some(e)) => Some(format!("{b} ({e})")),
            (Some(b), None) => Some(b.to_string()),
            (None, Some(e)) => Some(e),
            (None, None) => self.code.map(|c| format!("CLINK debit rejected (code {c})")),
        }
    }
}

/// Editable fields of a managed CLINK offer (`kind:21003`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_sats: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payer_data: Option<Vec<String>>,
}

/// Nested `offer` envelope used by CLINK Manage (`kind:21003`) requests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManageOffer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<OfferFields>,
}

/// Decrypted request payload for CLINK Manage (`kind:21003`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManageRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<ManageOffer>,
}

impl ManageRequest {
    pub const RESOURCE_OFFER: &'static str = "offer";
    pub const ACTION_CREATE: &'static str = "create";
    pub const ACTION_UPDATE: &'static str = "update";
    pub const ACTION_GET: &'static str = "get";
    pub const ACTION_LIST: &'static str = "list";
    pub const ACTION_DELETE: &'static str = "delete";
}

/// Managed offer returned inside [`ManageResponse::details`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noffer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_sats: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payer_data: Option<Vec<String>>,
}

fn deserialize_one_or_many_offer_data<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<OfferData>>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<OfferData>),
        One(OfferData),
    }

    let opt = Option::<OneOrMany>::deserialize(deserializer)?;
    Ok(opt.map(|v| match v {
        OneOrMany::Many(list) => list,
        OneOrMany::One(single) => vec![single],
    }))
}

/// Decrypted response payload from a CLINK Manage server (`kind:21003`).
///
/// Accepts both a single bare [`OfferData`] object (`create`/`update`/`get`) and
/// a JSON array (`list`) for `details`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManageResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub res: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_one_or_many_offer_data",
        skip_serializing_if = "Option::is_none"
    )]
    pub details: Option<Vec<OfferData>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<SatRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<GfyDelta>,
}

impl ManageResponse {
    pub const OK: &'static str = "ok";
    pub const GFY: &'static str = "GFY";

    pub fn is_ok(&self) -> bool {
        self.res.as_deref() == Some(Self::OK)
    }
}

/// Parse an advertised `clink_offer` from a `kind:0` metadata JSON body and/or
/// `["clink_offer", "noffer1…"]` tags, returning the canonical `noffer1…` string if valid.
pub fn parse_kind0_clink_offer(content: &str, tags: &[nostr::event::Tag]) -> Option<String> {
    let from_json = serde_json::from_str::<serde_json::Value>(content)
        .ok()
        .and_then(|v| v.get("clink_offer")?.as_str().map(str::to_string));
    let from_tag = tags.iter().find_map(|t| {
        let s = t.as_slice();
        if s.first().map(String::as_str) == Some("clink_offer") {
            s.get(1).cloned()
        } else {
            None
        }
    });
    let candidate = from_json
        .filter(|s| !s.trim().is_empty())
        .or_else(|| from_tag.filter(|s| !s.trim().is_empty()))?;
    let offer = ClinkPointerParser::parse_offer(&candidate)?;
    offer.encode().ok()
}

/// Parse an advertised `clink_offer` for `name` from a NIP-05 `.well-known/nostr.json`
/// JSON document, supporting both the spec's per-name map (`{"clink_offer": {"alice": "noffer1…"}}`)
/// and flat-string deployments (`{"clink_offer": "noffer1…"}`).
pub fn parse_nip05_clink_offer(nostr_json: &serde_json::Value, name: &str) -> Option<String> {
    let field = nostr_json.get("clink_offer")?;
    let raw = match field {
        serde_json::Value::String(s) => Some(s.as_str()),
        serde_json::Value::Object(map) => {
            let lower = name.to_ascii_lowercase();
            map.get(&lower)
                .or_else(|| {
                    map.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v)
                })
                .and_then(|v| v.as_str())
        }
        _ => None,
    }?;
    let offer = ClinkPointerParser::parse_offer(raw)?;
    offer.encode().ok()
}

// ============================================================================
// Internal TLV & Bech32 Helpers
// ============================================================================

fn push_tlv(buf: &mut Vec<u8>, tag: u8, value: &[u8]) -> Result<(), String> {
    let len = u8::try_from(value.len())
        .map_err(|_| format!("CLINK TLV field {tag} exceeds 255-byte limit"))?;
    buf.push(tag);
    buf.push(len);
    buf.extend_from_slice(value);
    Ok(())
}

fn parse_tlv_entries(bytes: &[u8]) -> Option<Vec<(u8, Vec<u8>)>> {
    let mut entries = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 2 > bytes.len() {
            return None;
        }
        let tag = bytes[i];
        let len = bytes[i + 1] as usize;
        i += 2;
        if i + len > bytes.len() {
            return None;
        }
        entries.push((tag, bytes[i..i + len].to_vec()));
        i += len;
    }
    Some(entries)
}

/// Return the unique value for a singleton TLV tag: `Ok(None)` when absent,
/// `Ok(Some(slice))` when present once, or `Err(())` when duplicated.
fn singleton_tlv<'a>(entries: &'a [(u8, Vec<u8>)], tag: u8) -> Result<Option<&'a [u8]>, ()> {
    let mut found: Option<&'a [u8]> = None;
    for (t, v) in entries {
        if *t == tag {
            if found.is_some() {
                return Err(());
            }
            found = Some(v.as_slice());
        }
    }
    Ok(found)
}

fn singleton_32_byte_hex(entries: &[(u8, Vec<u8>)], tag: u8) -> Result<Option<String>, ()> {
    let Some(bytes) = singleton_tlv(entries, tag)? else {
        return Ok(None);
    };
    if bytes.len() != 32 {
        return Err(());
    }
    Ok(Some(hex::encode(bytes)))
}

fn singleton_utf8(entries: &[(u8, Vec<u8>)], tag: u8) -> Result<Option<String>, ()> {
    let Some(bytes) = singleton_tlv(entries, tag)? else {
        return Ok(None);
    };
    String::from_utf8(bytes.to_vec()).map(Some).map_err(|_| ())
}

fn collect_relays(entries: &[(u8, Vec<u8>)]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for (tag, bytes) in entries {
        if *tag != tlv::RELAY {
            continue;
        }
        let raw = std::str::from_utf8(bytes).ok()?;
        if let Ok(parsed) = RelayUrl::parse(raw.trim()) {
            let normalized = parsed.as_str().trim_end_matches('/').to_string();
            if !out.contains(&normalized) {
                out.push(normalized);
            }
        }
    }
    Some(out)
}

fn decode_32_byte_hex(hex_str: &str, label: &str) -> Result<[u8; 32], String> {
    let raw = hex::decode(hex_str.trim()).map_err(|e| format!("Invalid {label} hex: {e}"))?;
    raw.try_into()
        .map_err(|_| format!("Invalid {label} length (expected 32 bytes)"))
}

fn encode_bech32_standard(hrp_str: &str, bytes: &[u8]) -> Result<String, String> {
    let hrp = Hrp::parse(hrp_str).map_err(|e| format!("Invalid CLINK HRP '{hrp_str}': {e}"))?;
    bech32::encode::<Bech32>(hrp, bytes).map_err(|e| format!("CLINK Bech32 encode failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PUBKEY: &str =
        "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
    const TEST_RELAY: &str = "wss://relay.shocknet.dev";

    // Cross-implementation Bech32 interop vectors produced by @shocknet/clink-sdk@1.5.5
    // and the public-domain CLINK demo default offer.
    const OFFER_FIXED: &str = "noffer1qszqqqzjpqpszqqzpphkven9wgkkjeqprpmhxue69uhhyetvv9ujuumgda3kkmn9wshxgetkqqs8ul5ug253hlh3n75jne0a5xmjur4urfxpzst88cnegg6ds6ka7nsx7zr9c";
    const OFFER_SPONTANEOUS: &str = "noffer1qvqsyqs9wd5x7up3qyv8wumn8ghj7un9d3shjtnndphkx6mwv46zuer9wcqzqln7n3p2jxl77x06j209lksmwtswhsdycy2pvulz09prfkr2mh6wexeyu2";
    const OFFER_VARIABLE: &str = "noffer1qszqqqqp7spszqgzq9mqzxrhwden5te0wfjkccte9eeksmmrddhx2apwv3jhvqpq0elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qhv7h2j";
    const CLINK_DEMO_DEFAULT_OFFER: &str = "noffer1qvqsyqjqxuurvwpcxc6rvvrxxsurqep5vfjk2wf4v33nsenrxumnyvesxfnrswfkvycrwdp3x93xydf5xg6rzce4vv6xgdfh8quxgct9x5erxvspremhxue69uhhgetnwskhyetvv9ujumrfva58gmnfdenjuur4vgqzpccxc30wpf78wf2q78wg3vq008fd8ygtl4qy06gstpye3h5unc47xmee6z";
    const DEBIT_WITH_POINTER: &str = "ndebit1qgyhqmmfde6x2u3dxuq3samnwvaz7tmjv4kxz7fwwd5x7cmtdejhgtnyv4mqqgr706wy92gmlmcel2ffuh76rdewp67p5nq3g9nnufu5ydxcdtwlfcg94z44";
    const DEBIT_WITHOUT_POINTER: &str = "ndebit1qyv8wumn8ghj7un9d3shjtnndphkx6mwv46zuer9wcqzqln7n3p2jxl77x06j209lksmwtswhsdycy2pvulz09prfkr2mh6wcrvl9u";
    const MANAGE_WITH_POINTER: &str = "nmanage1qgrxzurs956ryqgcwaehxw309aex2mrp0yh8x6r0vd4kuet59ejx2asqypl8a8zz4ydlauvl4y57tldpkuhqa0q6fsg5zee7y72zxnvx4h05ufx6vef";
    const MANAGE_WITHOUT_POINTER: &str = "nmanage1qyv8wumn8ghj7un9d3shjtnndphkx6mwv46zuer9wcqzqln7n3p2jxl77x06j209lksmwtswhsdycy2pvulz09prfkr2mh6wr57t3u";

    #[test]
    fn decodes_and_round_trips_interop_offers() {
        let fixed = ClinkPointerParser::parse_offer(OFFER_FIXED).expect("fixed offer");
        assert_eq!(fixed.pubkey, TEST_PUBKEY);
        assert_eq!(fixed.relays, vec![TEST_RELAY]);
        assert_eq!(fixed.pointer.as_deref(), Some("offer-id"));
        assert_eq!(fixed.price_type, OfferPriceType::Fixed);
        assert_eq!(fixed.price_sats, Some(21_000));
        let reencoded = fixed.encode().expect("re-encode");
        assert!(reencoded.starts_with("noffer1"));
        assert_eq!(ClinkPointerParser::parse_offer(&reencoded), Some(fixed));

        let spontaneous =
            ClinkPointerParser::parse_offer(OFFER_SPONTANEOUS).expect("spontaneous offer");
        assert_eq!(spontaneous.pointer.as_deref(), Some("shop1"));
        assert_eq!(spontaneous.price_type, OfferPriceType::Spontaneous);
        assert_eq!(spontaneous.price_sats, None);
        let re_spont = spontaneous.encode().expect("re-encode");
        assert_eq!(ClinkPointerParser::parse_offer(&re_spont), Some(spontaneous));

        let variable = ClinkPointerParser::parse_offer(OFFER_VARIABLE).expect("variable offer");
        assert_eq!(variable.pointer.as_deref(), Some("v"));
        assert_eq!(variable.price_type, OfferPriceType::Variable);
        assert_eq!(variable.price_sats, Some(500));
        let re_var = variable.encode().expect("re-encode");
        assert_eq!(ClinkPointerParser::parse_offer(&re_var), Some(variable));

        let demo = ClinkPointerParser::parse_offer(CLINK_DEMO_DEFAULT_OFFER).expect("demo offer");
        assert_eq!(
            demo.pubkey,
            "e306c45ee0a7c772540f1dc88b00f79d2d3910bfd4047e910584998de9c9e2be"
        );
        assert_eq!(demo.relays, vec!["wss://test-relay.lightning.pub"]);
        assert_eq!(
            demo.pointer.as_deref(),
            Some("786886460f480d4bee95dc8fc772302f896a07411bb54241c5c4d5788dae5232")
        );
        assert_eq!(demo.price_type, OfferPriceType::Spontaneous);
        assert_eq!(demo.price_sats, None);
        let re_demo = demo.encode().expect("re-encode");
        assert_eq!(ClinkPointerParser::parse_offer(&re_demo), Some(demo));
    }

    #[test]
    fn decodes_and_round_trips_interop_debits_and_manage() {
        let d1 = ClinkPointerParser::parse_debit(DEBIT_WITH_POINTER).expect("debit w/ ptr");
        assert_eq!(d1.pubkey, TEST_PUBKEY);
        assert_eq!(d1.relays, vec![TEST_RELAY]);
        assert_eq!(d1.pointer.as_deref(), Some("pointer-7"));
        assert_eq!(d1.k1, None);
        assert!(!d1.is_session());
        assert_eq!(
            ClinkPointerParser::parse_debit(&d1.encode().unwrap()),
            Some(d1)
        );

        let d2 = ClinkPointerParser::parse_debit(DEBIT_WITHOUT_POINTER).expect("debit no ptr");
        assert_eq!(d2.pubkey, TEST_PUBKEY);
        assert_eq!(d2.pointer, None);
        assert_eq!(
            ClinkPointerParser::parse_debit(&d2.encode().unwrap()),
            Some(d2)
        );

        let m1 = ClinkPointerParser::parse_manage(MANAGE_WITH_POINTER).expect("manage w/ ptr");
        assert_eq!(m1.pubkey, TEST_PUBKEY);
        assert_eq!(m1.relays, vec![TEST_RELAY]);
        assert_eq!(m1.pointer.as_deref(), Some("app-42"));
        assert_eq!(
            ClinkPointerParser::parse_manage(&m1.encode().unwrap()),
            Some(m1)
        );

        let m2 = ClinkPointerParser::parse_manage(MANAGE_WITHOUT_POINTER).expect("manage no ptr");
        assert_eq!(m2.pubkey, TEST_PUBKEY);
        assert_eq!(m2.pointer, None);
        assert_eq!(
            ClinkPointerParser::parse_manage(&m2.encode().unwrap()),
            Some(m2)
        );
    }

    #[test]
    fn offer_large_price_round_trip_is_unsigned_u32() {
        let offer = NOffer {
            pubkey: TEST_PUBKEY.to_string(),
            relays: vec![TEST_RELAY.to_string()],
            pointer: Some("whale".to_string()),
            price_type: OfferPriceType::Fixed,
            price_sats: Some(3_000_000_000),
            currency: None,
        };
        let encoded = offer.encode().expect("encode large price");
        let decoded = ClinkPointerParser::parse_offer(&encoded).expect("decode large price");
        assert_eq!(decoded.price_sats, Some(3_000_000_000));
    }

    #[test]
    fn debit_session_k1_round_trips_and_rejects_bad_length() {
        let session = NDebit {
            pubkey: TEST_PUBKEY.to_string(),
            relays: vec![TEST_RELAY.to_string()],
            pointer: Some("sess".to_string()),
            k1: Some("4c".repeat(32)),
        };
        assert!(session.is_session());
        let encoded = session.encode().expect("encode session");
        let decoded = ClinkPointerParser::parse_debit(&encoded).expect("decode session");
        assert_eq!(decoded, session);

        // Manually craft malformed ndebit with 16-byte k1 TLV (must be rejected!).
        let pk_bytes = hex::decode(TEST_PUBKEY).unwrap();
        let mut bad_buf = Vec::new();
        push_tlv(&mut bad_buf, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut bad_buf, tlv::K1, &[0x4cu8; 16]).unwrap();
        let bad_str = encode_bech32_standard(NDebit::HRP, &bad_buf).unwrap();
        assert!(ClinkPointerParser::parse(&bad_str).is_none());
    }

    #[test]
    fn parser_strips_uri_prefixes_and_rejects_bech32m_and_garbage() {
        assert!(ClinkPointerParser::parse(&format!("nostr:{OFFER_FIXED}")).is_some());
        assert!(ClinkPointerParser::parse(&format!("lightning:{OFFER_FIXED}")).is_some());
        assert!(ClinkPointerParser::parse("not-a-pointer").is_none());
        assert!(ClinkPointerParser::parse("").is_none());

        // Encode valid TLV with Bech32m checksum — MUST be rejected (CLINK is standard Bech32).
        let pk_bytes = hex::decode(TEST_PUBKEY).unwrap();
        let mut buf = Vec::new();
        push_tlv(&mut buf, tlv::PUBKEY, &pk_bytes).unwrap();
        let bech32m = bech32::encode::<bech32::Bech32m>(Hrp::parse("noffer").unwrap(), &buf)
            .expect("encode bech32m");
        assert!(ClinkPointerParser::parse(&bech32m).is_none());
    }

    #[test]
    fn wire_shape_offer_debit_and_manage_json_fixtures() {
        let offer_req: OfferRequest = serde_json::from_str(
            r#"{"offer":"coffee","amount_sats":21000,"payer_data":{},"zap":"{...}","expires_in_seconds":3600,"description":"A coffee"}"#,
        )
        .unwrap();
        assert_eq!(offer_req.offer.as_deref(), Some("coffee"));
        assert_eq!(offer_req.amount_sats, Some(21_000));

        let moved: OfferResponse = serde_json::from_str(
            r#"{"error":"Offer has been replaced or moved.","code":3,"latest":"noffer1qqsmoved"}"#,
        )
        .unwrap();
        assert!(!moved.is_success());
        assert_eq!(moved.code, Some(offer_error_code::EXPIRED_OR_MOVED));
        assert_eq!(moved.latest.as_deref(), Some("noffer1qqsmoved"));

        let range_err: OfferResponse = serde_json::from_str(
            r#"{"error":"Invalid Amount","code":5,"range":{"min":10,"max":10000000}}"#,
        )
        .unwrap();
        assert_eq!(range_err.range, Some(SatRange { min: Some(10), max: Some(10_000_000) }));

        let receipt: OfferReceipt =
            serde_json::from_str(&format!(r#"{{"res":"ok","preimage":"{}"}}"#, "ab".repeat(32)))
                .unwrap();
        assert!(receipt.is_ok());
        assert_eq!(receipt.preimage.as_deref(), Some("ab".repeat(32).as_str()));

        let budget_req: DebitRequest = serde_json::from_str(
            r#"{"pointer":"app-7","amount_sats":50000,"frequency":{"number":1,"unit":"month"},"description":"sub"}"#,
        )
        .unwrap();
        assert_eq!(budget_req.amount_sats, Some(50_000));
        assert_eq!(
            budget_req.frequency,
            Some(DebitFrequency {
                number: 1,
                unit: DebitFrequencyUnit::Month
            })
        );

        let gfy_range: DebitResponse = serde_json::from_str(
            r#"{"res":"GFY","code":5,"error":"Invalid Amount","range":{"min":1000,"max":500000}}"#,
        )
        .unwrap();
        assert!(!gfy_range.is_ok());
        let detail = gfy_range.failure_detail().unwrap();
        assert!(detail.contains("Invalid Amount") && detail.contains("1000") && detail.contains("500000"));

        let gfy_rate: DebitResponse = serde_json::from_str(
            r#"{"res":"GFY","code":4,"error":"Rate Limited","retry_after":1750000000}"#,
        )
        .unwrap();
        assert!(gfy_rate.failure_detail().unwrap().contains("1750000000"));

        let gfy_exp: DebitResponse = serde_json::from_str(
            r#"{"res":"GFY","code":3,"error":"Expired Request","delta":{"max_delta_ms":30000,"actual_delta_ms":31200}}"#,
        )
        .unwrap();
        assert_eq!(gfy_exp.delta.as_ref().and_then(|d| d.actual_delta_ms), Some(31_200));

        // ManageResponse single object coerces into 1-element vec AND array stays vec.
        let single_manage: ManageResponse = serde_json::from_str(
            r#"{"res":"ok","resource":"offer","details":{"id":"off-1","label":"Product X","price_sats":12345,"noffer":"noffer1qqsabc"}}"#,
        )
        .unwrap();
        assert!(single_manage.is_ok());
        assert_eq!(single_manage.details.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            single_manage.details.as_ref().unwrap()[0].id.as_deref(),
            Some("off-1")
        );

        let list_manage: ManageResponse = serde_json::from_str(
            r#"{"res":"ok","resource":"offer","details":[{"id":"off-1","price_sats":12345}]}"#,
        )
        .unwrap();
        assert_eq!(list_manage.details.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn description_caps_cleanly_at_100_unicode_chars() {
        let offer = ClinkPointerParser::parse_offer(OFFER_FIXED).unwrap();
        let long_emoji = "⚡".repeat(120);
        let req = OfferRequest::for_offer(&offer, None, Some(&long_emoji));
        assert_eq!(req.description.as_ref().unwrap().chars().count(), 100);
    }

    #[test]
    fn nip05_clink_offer_parses_map_and_flat_shapes() {
        let map_json = serde_json::json!({
            "names": { "alice": TEST_PUBKEY },
            "clink_offer": { "Alice": OFFER_FIXED }
        });
        assert!(parse_nip05_clink_offer(&map_json, "alice").is_some());

        let flat_json = serde_json::json!({
            "names": { "_": TEST_PUBKEY },
            "clink_offer": OFFER_SPONTANEOUS
        });
        assert!(parse_nip05_clink_offer(&flat_json, "_").is_some());
    }

    #[test]
    fn p2_16_rejects_duplicate_tlvs_bad_price_type_invalid_utf8_and_bad_bech32_padding() {
        use bech32::primitives::iter::{ByteIterExt, Fe32IterExt};
        use bech32::Fe32;

        let pk_bytes = hex::decode(TEST_PUBKEY).unwrap();
        let hrp = Hrp::parse(NOffer::HRP).unwrap();

        // 1. Unknown PRICE_TYPE code must fail closed (never downgrade to Spontaneous).
        let mut unknown_pt = Vec::new();
        push_tlv(&mut unknown_pt, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut unknown_pt, tlv::PRICE_TYPE, &[9]).unwrap();
        let encoded = encode_bech32_standard(NOffer::HRP, &unknown_pt).unwrap();
        assert!(ClinkPointerParser::parse(&encoded).is_none());

        // 2. Empty or multi-byte PRICE_TYPE must fail closed.
        for bad_pt in [&[][..], &[0u8, 1][..]] {
            let mut buf = Vec::new();
            push_tlv(&mut buf, tlv::PUBKEY, &pk_bytes).unwrap();
            push_tlv(&mut buf, tlv::PRICE_TYPE, bad_pt).unwrap();
            let s = encode_bech32_standard(NOffer::HRP, &buf).unwrap();
            assert!(ClinkPointerParser::parse(&s).is_none());
        }

        // 3. OfferPriceType::Fixed with missing PRICE must fail closed.
        let mut fixed_no_price = Vec::new();
        push_tlv(&mut fixed_no_price, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut fixed_no_price, tlv::PRICE_TYPE, &[OfferPriceType::Fixed.code()]).unwrap();
        let s = encode_bech32_standard(NOffer::HRP, &fixed_no_price).unwrap();
        assert!(ClinkPointerParser::parse(&s).is_none());

        // 4. Malformed PRICE length (len != 4) must fail closed.
        let mut bad_price_len = Vec::new();
        push_tlv(&mut bad_price_len, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut bad_price_len, tlv::PRICE_TYPE, &[OfferPriceType::Variable.code()]).unwrap();
        push_tlv(&mut bad_price_len, tlv::PRICE, &[0x01, 0x02]).unwrap();
        let s = encode_bech32_standard(NOffer::HRP, &bad_price_len).unwrap();
        assert!(ClinkPointerParser::parse(&s).is_none());

        // 5. Duplicate singleton TLVs (PUBKEY, POINTER, PRICE_TYPE, PRICE, CURRENCY, K1) fail closed.
        let mut dup_pk = Vec::new();
        push_tlv(&mut dup_pk, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut dup_pk, tlv::PUBKEY, &pk_bytes).unwrap();
        assert!(ClinkPointerParser::parse(&encode_bech32_standard(NOffer::HRP, &dup_pk).unwrap()).is_none());

        let mut dup_ptr = Vec::new();
        push_tlv(&mut dup_ptr, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut dup_ptr, tlv::POINTER, b"a").unwrap();
        push_tlv(&mut dup_ptr, tlv::POINTER, b"b").unwrap();
        assert!(ClinkPointerParser::parse(&encode_bech32_standard(NOffer::HRP, &dup_ptr).unwrap()).is_none());

        let mut dup_k1 = Vec::new();
        push_tlv(&mut dup_k1, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut dup_k1, tlv::K1, &[0x11; 32]).unwrap();
        push_tlv(&mut dup_k1, tlv::K1, &[0x22; 32]).unwrap();
        assert!(ClinkPointerParser::parse(&encode_bech32_standard(NDebit::HRP, &dup_k1).unwrap()).is_none());

        // 6. Invalid UTF-8 in text TLVs (POINTER / CURRENCY / RELAY) fails closed.
        let mut bad_utf8 = Vec::new();
        push_tlv(&mut bad_utf8, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut bad_utf8, tlv::POINTER, &[0xff, 0xfe]).unwrap();
        assert!(ClinkPointerParser::parse(&encode_bech32_standard(NOffer::HRP, &bad_utf8).unwrap()).is_none());

        let mut bad_relay_utf8 = Vec::new();
        push_tlv(&mut bad_relay_utf8, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut bad_relay_utf8, tlv::RELAY, &[0xff, 0xfe]).unwrap();
        assert!(ClinkPointerParser::parse(&encode_bech32_standard(NOffer::HRP, &bad_relay_utf8).unwrap()).is_none());

        // 7. Valid Bech32 checksum with non-zero trailing padding bits MUST be rejected.
        // 34-byte TLV (2B header + 32B pubkey): 34 * 8 = 272 bits -> 55 fe32s (275 bits) -> 3 zero pad bits.
        let mut valid_buf = Vec::new();
        push_tlv(&mut valid_buf, tlv::PUBKEY, &pk_bytes).unwrap();
        assert_eq!(valid_buf.len(), 34);
        let mut fes: Vec<Fe32> = valid_buf.iter().copied().bytes_to_fes().collect();
        assert_eq!(fes.len() * 5 % 8, 3);
        let last = fes.pop().unwrap();
        fes.push(Fe32::try_from(last.to_u8() | 0b0000_0001).unwrap());
        let non_zero_pad: String = fes.iter().copied().with_checksum::<Bech32>(&hrp).chars().collect();
        assert!(
            ClinkPointerParser::parse(&non_zero_pad).is_none(),
            "non-zero Bech32 padding bits must be rejected"
        );

        // 8. Valid Bech32 checksum with excess (>= 5) trailing padding bits MUST be rejected.
        // Appending one extra 5-bit zero character to 55 fe32s yields 56 * 5 = 280 -> wait, 280 % 8 == 0!
        // Use 35 bytes (2B + 32B + 1B? No: 36 bytes = 288 bits -> 58 fe32s (290 bits, 2 pad) + 1 zero fe32 = 59 fe32s -> 295 % 8 = 7 >= 5!).
        let mut buf_36 = Vec::new();
        push_tlv(&mut buf_36, tlv::PUBKEY, &pk_bytes).unwrap();
        push_tlv(&mut buf_36, tlv::POINTER, &[]).unwrap();
        assert_eq!(buf_36.len(), 36);
        let mut excess_fes: Vec<Fe32> = buf_36.iter().copied().bytes_to_fes().collect();
        excess_fes.push(Fe32::Q); // 59 * 5 % 8 = 7 excess padding bits
        assert_eq!(excess_fes.len() * 5 % 8, 7);
        let excess_pad: String = excess_fes
            .iter()
            .copied()
            .with_checksum::<Bech32>(&hrp)
            .chars()
            .collect();
        assert!(
            ClinkPointerParser::parse(&excess_pad).is_none(),
            "excess Bech32 padding bits (>= 5) must be rejected"
        );
    }
}
