//! Order wire codecs (`OrderMessageContent`, Kind-16/17 tags & rumor fallback),
//! NIP-17 gift wrap sending, and cryptographic 5-rail payment proof verification.

use super::*;
use crate::stores::shop_database::composite_order_key_for_order;
use crate::utils::event::first_tag_value;
use crate::utils::nip99::sanitize_commerce_http_url;
use nostrblue_protocol::nip99_commerce::{
    is_valid_fee_lightning_address, is_valid_nostr_event_id_hex, normalize_coordinate,
    parse_commerce_extension_tag, parse_event_order_tags, sanitize_public_https_commerce_url,
    WIRE_TAG_COMMERCE_EXT,
};

/// Maximum serialized byte size permitted for the v1 structured commerce extension tag
/// (`[WIRE_TAG_COMMERCE_EXT, "1", subtype, json]`) on Kind-16 numeric types `1`..=`4` (`MKT-06`).
pub const MAX_COMMERCE_EXT_BYTES: usize = 32 * 1024;

/// Returns `true` if `rumor` carries a `WIRE_TAG_COMMERCE_EXT` tag whose JSON payload
/// exceeds [`MAX_COMMERCE_EXT_BYTES`] (`32 KiB`).
pub(super) fn has_oversized_commerce_ext_tag(rumor: &nostr::event::UnsignedEvent) -> bool {
    rumor.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some(WIRE_TAG_COMMERCE_EXT)
            && s.get(3).is_some_and(|raw| raw.len() > MAX_COMMERCE_EXT_BYTES)
    })
}

/// Per-order async mutex registry preventing concurrent double-claim races
/// when duplicate or rapid payment proofs arrive for the same composite order key.
static ORDER_VERIFY_MUTEXES: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

pub(super) fn order_verify_mutex(order_key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = ORDER_VERIFY_MUTEXES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() > 2_048 {
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(order_key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Canonicalize a shipping option coordinate (`naddr1...` or `30406:<pk>:<d>`) into
/// `30406:<lowercase_64_hex_pubkey>:<exact_case_d_tag>`.
pub(super) fn canonicalize_shipping_coord(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("naddr1"))
        && trimmed.len() > 6
        && let Ok(nip19) = Nip19Coordinate::from_bech32(trimmed)
    {
        let k = nip19.coordinate.kind.as_u16();
        let pk = nip19.coordinate.public_key.to_hex().to_ascii_lowercase();
        let d = nip19.coordinate.identifier;
        if !d.is_empty() {
            return format!("{k}:{pk}:{d}");
        }
    }
    normalize_coordinate(trimmed).unwrap_or_else(|| trimmed.to_string())
}

/// Map wire payment medium aliases into canonical market-spec medium names
/// (e.g. `"cashu"` → `"ecash"`).
pub(super) fn canonical_payment_medium(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cashu" | "ecash" => "ecash".to_string(),
        "bitcoincash" | "bch_onchain" | "bch" => "bch".to_string(),
        other => other.to_string(),
    }
}

/// Returns `true` if `raw` is a generic placeholder rail name rather than a real
/// invoice, mint URL, address, LNURL, LUD-16, or federation lock reference.
pub(super) fn is_placeholder_payment_reference(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "lightning"
            | "ecash"
            | "cashu"
            | "bitcoin"
            | "btc"
            | "onchain"
            | "bch"
            | "bch_onchain"
            | "bitcoincash"
            | "scruple"
            | "scruple_ecash"
            | "scruple_onchain"
            | "payment"
            | "manual"
            | "pay_later"
    )
}

/// Normalize a Kind-16 Type-2 PaymentRequest option into strictly 2 wire values
/// `(canonical_medium, real_reference)` for a 3-element `["payment", medium, reference]` tag,
/// collapsing legacy 4-element shapes and rejecting placeholder references.
pub(super) fn normalize_type2_payment_option(
    medium: &str,
    reference: &str,
    detail: Option<&str>,
) -> Option<(String, String)> {
    let m_low = medium.trim().to_ascii_lowercase();
    let r_trim = reference.trim();
    let d_trim = detail.map(str::trim).filter(|s| !s.is_empty());

    let (eff_medium, eff_ref) = if m_low == "scruple" && r_trim.eq_ignore_ascii_case("ecash") {
        ("scruple_ecash".to_string(), d_trim?.to_string())
    } else if m_low == "scruple" && r_trim.eq_ignore_ascii_case("onchain") {
        ("scruple_onchain".to_string(), d_trim?.to_string())
    } else if matches!(m_low.as_str(), "bch" | "bch_onchain" | "bitcoincash")
        && r_trim.eq_ignore_ascii_case("onchain")
    {
        ("bch".to_string(), d_trim?.to_string())
    } else if is_placeholder_payment_reference(r_trim) {
        (canonical_payment_medium(&m_low), d_trim?.to_string())
    } else {
        (canonical_payment_medium(&m_low), r_trim.to_string())
    };

    if eff_medium.is_empty() || is_placeholder_payment_reference(&eff_ref) {
        return None;
    }
    Some((eff_medium, eff_ref))
}

/// Validate a hosted ScruplePay settlement proof (`scruplepay_settled:<invoice_id>[:<request_id>]`).
pub(super) fn is_valid_scruplepay_settled_proof(raw: &str) -> bool {
    let Some(rest) = raw.trim().strip_prefix("scruplepay_settled:") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.is_empty() || parts.len() > 2 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty()
            && part.len() <= 128
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

/// Returns `true` if `raw` looks like a BOLT11 Lightning invoice string
/// (mainnet `lnbc`, testnet `lntb`, regtest `lnbcrt`, signet `lnbs`, with optional `lightning:` prefix).
pub(super) fn is_bolt11_string(raw: &str) -> bool {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("lightning:")
        .or_else(|| trimmed.strip_prefix("LIGHTNING:"))
        .unwrap_or(trimmed)
        .trim();
    let low = stripped.to_ascii_lowercase();
    (low.starts_with("lnbc")
        || low.starts_with("lntb")
        || low.starts_with("lnbcrt")
        || low.starts_with("lnbs"))
        && stripped.len() >= 20
        && stripped.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Returns `true` if `raw` looks like a **mainnet** BOLT11 Lightning invoice string
/// (`lnbc...`, explicitly excluding regtest `lnbcrt...` and testnet/signet prefixes).
fn is_mainnet_bolt11_string(raw: &str) -> bool {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("lightning:")
        .or_else(|| trimmed.strip_prefix("LIGHTNING:"))
        .unwrap_or(trimmed)
        .trim();
    let low = stripped.to_ascii_lowercase();
    low.starts_with("lnbc")
        && !low.starts_with("lnbcrt")
        && stripped.len() >= 20
        && stripped.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Returns `true` if `raw` looks like a **mainnet** Bitcoin on-chain address or `bitcoin:` BIP-21 URI
/// (rejecting testnet `tb1` and regtest `bcrt1` addresses — `P0-20`).
pub(super) fn looks_like_bitcoin_onchain_address(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let addr = trimmed
        .strip_prefix("bitcoin:")
        .or_else(|| trimmed.strip_prefix("BITCOIN:"))
        .map(|rest| rest.split('?').next().unwrap_or(rest))
        .unwrap_or(trimmed);
    let low = addr.to_ascii_lowercase();
    if low.starts_with("bc1") {
        return (14..=90).contains(&addr.len()) && addr.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    if (addr.starts_with('1') || addr.starts_with('3')) && (25..=35).contains(&addr.len()) {
        return addr.bytes().all(|b| {
            b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l')
        });
    }
    false
}

fn is_public_scruplepay_checkout_url(raw: &str) -> bool {
    if sanitize_public_https_commerce_url(raw).is_none() {
        return false;
    }
    matches!(
        nostrblue_protocol::scruple_uri::parse_scruple_input(raw),
        Ok(nostrblue_protocol::scruple_uri::ParsedScrupleInput::ScruplePayCheckoutUrl { .. })
    )
}

fn is_legacy_scruple_fed_ref(raw: &str) -> bool {
    let Some((fed, rest)) = raw.split_once(':') else {
        return false;
    };
    let fed_trim = fed.trim();
    if fed_trim.len() != 64 || !fed_trim.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let rest_trim = rest.trim();
    rest_trim.is_empty() || sanitize_public_https_commerce_url(rest_trim).is_some()
}

fn is_valid_btc_lightning_or_ecash_ref(med_low: Option<&str>, trimmed: &str) -> bool {
    let low = trimmed.to_ascii_lowercase();
    if is_mainnet_bolt11_string(trimmed)
        || low.starts_with("lno1")
        || low.starts_with("lnurl1")
        || low.starts_with("creq")
        || low.starts_with("cashu:")
        || looks_like_bitcoin_onchain_address(trimmed)
        || is_valid_fee_lightning_address(trimmed)
    {
        return true;
    }
    if let Some(rest) = trimmed
        .strip_prefix("lightning:")
        .or_else(|| trimmed.strip_prefix("LIGHTNING:"))
    {
        let r = rest.trim();
        let rl = r.to_ascii_lowercase();
        return is_mainnet_bolt11_string(r)
            || rl.starts_with("lno1")
            || rl.starts_with("lnurl1")
            || is_valid_fee_lightning_address(r);
    }
    // Public `https://` URLs are permitted on BTC rails ONLY as Cashu eCash mint URLs
    // with explicit `ecash`/`cashu` medium (never as a blanket wildcard — `P0-20`).
    matches!(med_low, Some("ecash" | "cashu"))
        && sanitize_public_https_commerce_url(trimmed).is_some()
        && !is_public_scruplepay_checkout_url(trimmed)
}

/// Strictly validate that a Type-2 PaymentRequest `(medium, reference)` matches the
/// order's settlement asset (`BtcSats`, `BchSats`, or `ScrupleGrains`), rejecting
/// cross-asset references, arbitrary `https://` URLs, and non-mainnet Bitcoin addresses/invoices (`P0-20`).
pub(super) fn validate_type2_payment_reference_for_asset(
    order_asset: crate::services::payments::asset::PaymentAsset,
    medium: Option<&str>,
    reference: &str,
) -> std::result::Result<(), String> {
    use crate::services::payments::asset::PaymentAsset;
    use nostrblue_protocol::scruple_uri::{parse_scruple_input, ParsedScrupleInput};

    let trimmed = reference.trim();
    if trimmed.is_empty() || is_placeholder_payment_reference(trimmed) {
        return Err("Empty or placeholder payment reference".to_string());
    }
    let med_canon = medium
        .map(canonical_payment_medium)
        .filter(|s| !s.is_empty());
    let med_str = med_canon.as_deref();

    match order_asset {
        PaymentAsset::BtcSats => {
            if matches!(
                med_str,
                Some(
                    "bch"
                        | "bch_onchain"
                        | "bitcoincash"
                        | "scruple"
                        | "scruple_ecash"
                        | "scruple_onchain"
                        | "scruplepay"
                )
            ) {
                return Err(format!(
                    "Cross-asset payment medium '{}' rejected for BTC order",
                    med_str.unwrap_or("")
                ));
            }
            if is_valid_btc_lightning_or_ecash_ref(med_str, trimmed) {
                Ok(())
            } else {
                Err("Payment request reference is not a valid mainnet BTC/Lightning/eCash rail".to_string())
            }
        }
        PaymentAsset::BchSats => {
            if let Some(m) = med_str
                && !matches!(m, "bch" | "bch_onchain" | "bitcoincash" | "onchain")
            {
                return Err(format!(
                    "Cross-asset payment medium '{m}' rejected for BCH order"
                ));
            }
            if nostrblue_protocol::bch_tips::is_valid_cashaddr(trimmed)
                || matches!(
                    nostrblue_protocol::bch_uri::parse_bch_input(trimmed),
                    Ok(nostrblue_protocol::bch_uri::ParsedBchInput::PaymentRequest { .. })
                )
            {
                Ok(())
            } else {
                Err("Payment request reference is not a valid mainnet Bitcoin Cash address or URI".to_string())
            }
        }
        PaymentAsset::ScrupleGrains => {
            if let Some(m) = med_str
                && !matches!(
                    m,
                    "scruple" | "scruple_ecash" | "scruple_onchain" | "scruplepay" | "ecash" | "onchain"
                )
            {
                return Err(format!(
                    "Cross-asset payment medium '{m}' rejected for Scruple order"
                ));
            }
            if is_public_scruplepay_checkout_url(trimmed) {
                return Ok(());
            }
            if let Ok(parsed) = parse_scruple_input(trimmed) {
                match parsed {
                    ParsedScrupleInput::EcashPaymentRequest { .. }
                    | ParsedScrupleInput::L1PaymentRequest { .. } => return Ok(()),
                    ParsedScrupleInput::ScruplePayCheckoutUrl { .. } => {
                        return Err("ScruplePay checkout URL must use a public https:// host".to_string());
                    }
                    ParsedScrupleInput::EcashToken { .. }
                    | ParsedScrupleInput::MintGatewayUrl { .. } => {
                        return Err("Unsupported Scruple payment request format".to_string());
                    }
                }
            }
            if matches!(med_str, None | Some("scruple" | "scruple_ecash" | "ecash"))
                && is_legacy_scruple_fed_ref(trimmed)
            {
                return Ok(());
            }
            Err("Payment request reference is not a valid Scruple payment rail".to_string())
        }
    }
}

/// Returns `true` if `reference` is a recognized Type-2 merchant payment request payload
/// across supported mainnet rails (NEVER accepting blanket `https://` wildcards or testnet
/// Bitcoin addresses/invoices — `P0-20`).
#[allow(dead_code)]
pub(super) fn looks_like_payment_request_reference(medium: Option<&str>, reference: &str) -> bool {
    use crate::services::payments::asset::PaymentAsset;
    validate_type2_payment_reference_for_asset(PaymentAsset::BtcSats, medium, reference).is_ok()
        || validate_type2_payment_reference_for_asset(PaymentAsset::BchSats, medium, reference)
            .is_ok()
        || validate_type2_payment_reference_for_asset(
            PaymentAsset::ScrupleGrains,
            medium,
            reference,
        )
        .is_ok()
}

/// Validate a BOLT11 invoice received in a Kind-16 Type-2 PaymentRequest:
/// verifies signature, mainnet Bitcoin network (rejecting `lnbcrt`/testnet/signet),
/// expiry against `now_secs` (60s safety margin, never `std::time`), non-zero amount
/// matching `expected_sats` when supplied, and optional `expected_payment_hash`.
pub(super) fn validate_type2_bolt11_invoice(
    raw_invoice: &str,
    expected_sats: Option<u64>,
    expected_payment_hash: Option<&str>,
    now_secs: u64,
) -> Result<lightning_invoice::Bolt11Invoice> {
    let trimmed = raw_invoice.trim();
    let stripped = trimmed
        .strip_prefix("lightning:")
        .or_else(|| trimmed.strip_prefix("LIGHTNING:"))
        .unwrap_or(trimmed)
        .trim();
    let invoice: lightning_invoice::Bolt11Invoice = stripped
        .parse()
        .map_err(|e| format!("Invalid BOLT11 invoice: {e}"))?;
    if invoice.currency() != lightning_invoice::Currency::Bitcoin {
        return Err("Not a mainnet Bitcoin invoice".to_string());
    }
    if let Some(expires_at) = invoice.expires_at()
        && expires_at.as_secs() <= now_secs.saturating_add(60)
    {
        return Err("Invoice has expired".to_string());
    }
    let Some(actual_msats) = invoice.amount_milli_satoshis().filter(|&m| m > 0) else {
        return Err("Invoice has no positive amount".to_string());
    };
    if let Some(exp_sats) = expected_sats.filter(|&s| s > 0) {
        let exp_msats = exp_sats
            .checked_mul(1_000)
            .ok_or_else(|| "Expected satoshi amount overflow".to_string())?;
        if actual_msats != exp_msats && actual_msats.div_ceil(1_000) != exp_sats {
            return Err(format!(
                "Invoice amount ({actual_msats} msats) does not match expected amount ({exp_msats} msats)"
            ));
        }
        if actual_msats > exp_msats {
            return Err(format!(
                "Invoice amount ({actual_msats} msats) exceeds expected amount ({exp_msats} msats)"
            ));
        }
    }
    if let Some(exp_hash) = expected_payment_hash
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let hash_bytes: &[u8] = invoice.payment_hash().as_ref();
        let actual_hash = hex::encode(hash_bytes);
        if !actual_hash.eq_ignore_ascii_case(exp_hash) {
            return Err(format!(
                "Invoice payment_hash ({actual_hash}) does not match expected hash ({exp_hash})"
            ));
        }
    }
    Ok(invoice)
}

fn extract_bolt11_sats_from_str(raw: &str) -> Option<u64> {
    let stripped = raw
        .trim()
        .strip_prefix("lightning:")
        .or_else(|| raw.trim().strip_prefix("LIGHTNING:"))
        .unwrap_or(raw.trim())
        .trim();
    let inv: lightning_invoice::Bolt11Invoice = stripped.parse().ok()?;
    inv.amount_milli_satoshis()
        .filter(|&m| m > 0)
        .map(|m| m.div_ceil(1_000))
}

/// Order message content structure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderMessageContent {
    /// Message type (serializes as string for compatibility).
    pub message_type: String,
    /// Order ID.
    pub order_id: String,
    /// Message payload (depends on type).
    pub payload: serde_json::Value,
    /// Timestamp.
    pub timestamp: u64,
}

impl OrderMessageContent {
    /// Get the message type as enum (supports both string and numeric `"1".."5"` formats).
    pub fn get_type(&self) -> Option<OrderMessageType> {
        if let Some(t) = OrderMessageType::from_str(&self.message_type) {
            return Some(t);
        }
        if let Ok(num) = self.message_type.parse::<u8>() {
            return OrderMessageType::from_u8(num);
        }
        None
    }

    pub fn new_order(
        order_id: &str,
        items: Vec<OrderItem>,
        shipping_address: Option<String>,
        amount_sats: u64,
        shipping_option: Option<String>,
    ) -> Self {
        Self::new_order_with_currency(
            order_id,
            items,
            shipping_address,
            amount_sats,
            None,
            None,
            None,
            shipping_option,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_order_with_currency(
        order_id: &str,
        items: Vec<OrderItem>,
        shipping_address: Option<String>,
        amount_sats: u64,
        currency: Option<&str>,
        amount_grains: Option<u64>,
        amount_bch_sats: Option<u64>,
        shipping_option: Option<String>,
    ) -> Self {
        let canonical_shipping = shipping_option
            .as_deref()
            .map(canonicalize_shipping_coord)
            .filter(|s| !s.is_empty());
        let mut payload = serde_json::json!({
            "items": items,
            "shipping_address": shipping_address,
            "amount_sats": amount_sats,
            "shipping_option": canonical_shipping,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(curr) = currency {
                obj.insert(
                    "currency".to_string(),
                    serde_json::Value::String(curr.to_string()),
                );
            }
            if let Some(grains) = amount_grains {
                obj.insert("amount_grains".to_string(), grains.into());
            }
            if let Some(bch_sats) = amount_bch_sats {
                obj.insert("amount_bch_sats".to_string(), bch_sats.into());
            }
        }
        Self {
            message_type: OrderMessageType::OrderCreation.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    /// Attach optional Event Market pickup metadata, buyer contact, or shipping quote snapshot.
    /// Note: `pickup_receipt_commitment` is a SHA-256 commitment hash; NEVER pass raw `claim_secret` here.
    pub fn with_order_extras(
        mut self,
        fulfillment_mode: Option<&str>,
        event_market_coord: Option<&str>,
        event_occurrence_coord: Option<&str>,
        pickup_claim_code: Option<&str>,
        pickup_receipt_commitment: Option<&str>,
        buyer_note: Option<&str>,
    ) -> Self {
        if let Some(obj) = self.payload.as_object_mut() {
            if let Some(fm) = fulfillment_mode.filter(|s| !s.trim().is_empty()) {
                obj.insert("fulfillment_mode".into(), fm.trim().into());
            }
            if let Some(m) = event_market_coord.filter(|s| !s.trim().is_empty()) {
                let norm = normalize_coordinate(m).unwrap_or_else(|| m.trim().to_string());
                obj.insert("event_market_coord".into(), norm.into());
            }
            if let Some(o) = event_occurrence_coord.filter(|s| !s.trim().is_empty()) {
                let norm = normalize_coordinate(o).unwrap_or_else(|| o.trim().to_string());
                obj.insert("event_occurrence_coord".into(), norm.into());
            }
            if let Some(c) = pickup_claim_code.filter(|s| !s.trim().is_empty()) {
                obj.insert("pickup_claim_code".into(), c.trim().into());
            }
            if let Some(cm) = pickup_receipt_commitment.filter(|s| !s.trim().is_empty()) {
                obj.insert(
                    "pickup_receipt_commitment".into(),
                    cm.trim().to_ascii_lowercase().into(),
                );
            }
            if let Some(n) = buyer_note.filter(|s| !s.trim().is_empty()) {
                obj.insert("note".into(), n.into());
            }
        }
        self
    }

    /// Attach an Open Markets v2 `claimRef` hash (derived from commitment without `claim_secret`).
    pub fn with_pickup_claim_ref(mut self, claim_ref: Option<&str>) -> Self {
        if let Some(obj) = self.payload.as_object_mut()
            && let Some(cref) = claim_ref.map(str::trim).filter(|s| !s.is_empty())
        {
            obj.insert("pickup_claim_ref".into(), cref.to_ascii_lowercase().into());
        }
        self
    }

    /// Attach optional buyer contact metadata (`email`, `phone`) emitted via standard
    /// `["email", ...]` / `["phone", ...]` tags (`MKT-06`).
    pub fn with_contact(mut self, email: Option<&str>, phone: Option<&str>) -> Self {
        if let Some(obj) = self.payload.as_object_mut() {
            if let Some(e) = email.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("email".into(), e.into());
            }
            if let Some(p) = phone.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("phone".into(), p.into());
            }
        }
        self
    }

    /// Attach optional delivery/status ETA emitted via standard `["eta", ...]` tag (`MKT-06`).
    #[allow(dead_code)]
    pub fn with_eta(mut self, eta: Option<&str>) -> Self {
        if let Some(obj) = self.payload.as_object_mut()
            && let Some(e) = eta.map(str::trim).filter(|s| !s.is_empty())
        {
            obj.insert("eta".into(), e.into());
        }
        self
    }

    /// Attach optional Event Market organizer fee metadata.
    pub fn with_organizer_fee(
        mut self,
        fee_sats: Option<u64>,
        fee_proof: Option<&str>,
    ) -> Self {
        if let Some(obj) = self.payload.as_object_mut() {
            if let Some(sats) = fee_sats.filter(|&v| v > 0) {
                obj.insert("organizer_fee_sats".into(), sats.into());
            }
            if let Some(proof) = fee_proof.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("organizer_fee_proof".into(), proof.into());
            }
        }
        self
    }

    #[allow(dead_code)]
    pub fn new_payment(order_id: &str, payment_method: &str, payment_proof: &str) -> Self {
        Self::new_payment_request_with_amount(order_id, payment_method, payment_proof, None, None)
    }

    /// Construct a market-spec Kind-16 Type-2 Payment Request carrying mandatory amount
    /// and a canonical 3-element payment rail reference.
    pub fn new_payment_request_with_amount(
        order_id: &str,
        payment_method: &str,
        payment_reference: &str,
        currency: Option<&str>,
        amount_minor: Option<u64>,
    ) -> Self {
        let canonical_method = canonical_payment_medium(payment_method);
        let mut payload = serde_json::json!({
            "kind": "payment_request",
            "method": canonical_method,
            "reference": payment_reference,
            "proof": payment_reference,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(curr) = currency {
                obj.insert("currency".into(), curr.into());
                if curr.eq_ignore_ascii_case("grains") {
                    if let Some(amt) = amount_minor {
                        obj.insert("amount_grains".into(), amt.into());
                    }
                } else if curr.eq_ignore_ascii_case("bch-sat") || curr.eq_ignore_ascii_case("bch_sat")
                {
                    if let Some(amt) = amount_minor {
                        obj.insert("amount_bch_sats".into(), amt.into());
                    }
                } else if let Some(amt) = amount_minor {
                    obj.insert("amount_sats".into(), amt.into());
                }
            } else if let Some(amt) = amount_minor {
                obj.insert("amount_sats".into(), amt.into());
            } else if let Some(inv_sats) = extract_bolt11_sats_from_str(payment_reference) {
                obj.insert("amount_sats".into(), inv_sats.into());
            }
        }
        Self {
            message_type: OrderMessageType::PaymentRequest.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    /// Construct a market-spec Kind-16 Type-2 Payment Request carrying multiple
    /// strictly 3-element `["payment", medium, reference]` options and mandatory `["amount", ...]`.
    pub fn new_payment_options(
        order_id: &str,
        options: Vec<OrderPaymentOption>,
        currency: Option<&str>,
        amount_minor: Option<u64>,
    ) -> Self {
        let normalized: Vec<OrderPaymentOption> = options
            .into_iter()
            .filter_map(|opt| {
                let (m, r) =
                    normalize_type2_payment_option(&opt.medium, &opt.reference, opt.detail.as_deref())?;
                Some(OrderPaymentOption {
                    medium: m,
                    reference: r,
                    detail: None,
                })
            })
            .collect();
        let first = normalized.first();
        let method = first.map(|o| o.medium.as_str()).unwrap_or("lightning");
        let reference = first.map(|o| o.reference.as_str()).unwrap_or("");
        let mut payload = serde_json::json!({
            "kind": "payment_request",
            "method": method,
            "reference": reference,
            "proof": reference,
            "payment_options": normalized,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(curr) = currency {
                obj.insert(
                    "currency".to_string(),
                    serde_json::Value::String(curr.to_string()),
                );
                if curr.eq_ignore_ascii_case("grains") {
                    if let Some(amt) = amount_minor {
                        obj.insert("amount_grains".to_string(), amt.into());
                    }
                } else if curr.eq_ignore_ascii_case("bch-sat") || curr.eq_ignore_ascii_case("bch_sat")
                {
                    if let Some(amt) = amount_minor {
                        obj.insert("amount_bch_sats".to_string(), amt.into());
                    }
                } else if let Some(amt) = amount_minor {
                    obj.insert("amount_sats".to_string(), amt.into());
                }
            } else if let Some(amt) = amount_minor {
                obj.insert("amount_sats".to_string(), amt.into());
            }
        }
        Self {
            message_type: OrderMessageType::PaymentRequest.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    pub fn new_status(order_id: &str, status: &str, message: Option<&str>) -> Self {
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({ "status": status, "message": message }),
            timestamp: now_secs(),
        }
    }

    /// Construct a causal reopen status update (`["reopens", cancel_event_id]`).
    pub fn new_reopen_status(
        order_id: &str,
        restored_status: &str,
        cancel_event_id: &str,
        message: Option<&str>,
    ) -> Self {
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "status": restored_status,
                "reopens": cancel_event_id.trim().to_ascii_lowercase(),
                "message": message,
            }),
            timestamp: now_secs(),
        }
    }

    pub fn new_shipping_with_status(
        order_id: &str,
        status: &str,
        carrier: &str,
        tracking_number: &str,
    ) -> Self {
        Self::new_shipping_with_tracking_url(order_id, status, carrier, tracking_number, None)
    }

    /// Construct a shipping update with optional validated `http(s)://` tracking URL.
    pub fn new_shipping_with_tracking_url(
        order_id: &str,
        status: &str,
        carrier: &str,
        tracking_number: &str,
        tracking_url: Option<&str>,
    ) -> Self {
        let safe_tracking_url = tracking_url.and_then(sanitize_commerce_http_url);
        let mut payload = serde_json::json!({
            "carrier": carrier,
            "tracking_number": tracking_number,
            "status": status,
        });
        if let Some(url) = safe_tracking_url
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("tracking_url".into(), url.into());
        }
        Self {
            message_type: OrderMessageType::ShippingUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    /// Construct a digital delivery ShippingUpdate carrying validated public `https://`
    /// download URL (`is_public_host`), license key, and SHA-256 content hash (`3.14-CRIT`).
    pub fn new_digital_delivery(
        order_id: &str,
        download_url: Option<String>,
        license_key: Option<String>,
        content_hash: Option<String>,
        note: Option<String>,
    ) -> Self {
        let mut obj = serde_json::Map::new();
        obj.insert("status".into(), "delivered".into());
        if let Some(safe_dl) = download_url
            .as_deref()
            .and_then(sanitize_public_https_commerce_url)
        {
            obj.insert("download_url".into(), safe_dl.into());
        }
        if let Some(lic) = license_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("license_key".into(), lic.into());
        }
        if let Some(hash) = content_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("content_hash".into(), hash.into());
        }
        if let Some(n) = note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("note".into(), n.into());
        }
        Self {
            message_type: OrderMessageType::ShippingUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::Value::Object(obj),
            timestamp: now_secs(),
        }
    }

    /// Construct an inline Kind-16 encrypted order chat message (`["type", "message"]`).
    pub fn new_chat_message(order_id: &str, text: &str, refund_request: bool) -> Self {
        Self {
            message_type: OrderMessageType::Message.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "text": text,
                "refund_request": refund_request,
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct a structured buyer Return / Refund / Exchange request (`3.14e`).
    pub fn new_return_request(
        order_id: &str,
        request_kind: ReturnRequestKind,
        reason: &str,
    ) -> Self {
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "status": "refund_requested",
                "request_type": request_kind.as_str(),
                "message": reason.trim(),
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct a merchant Accept / Decline decision for a pending return/refund/exchange request.
    pub fn new_return_resolution(order_id: &str, accepted: bool, note: Option<&str>) -> Self {
        let status = if accepted {
            "refund_accepted"
        } else {
            "refund_declined"
        };
        let resolution = if accepted { "accepted" } else { "declined" };
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "status": status,
                "resolution": resolution,
                "message": note.map(str::trim).filter(|s| !s.is_empty()),
            }),
            timestamp: now_secs(),
        }
    }
}

/// Structured buyer after-sales request category (`3.14e`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnRequestKind {
    Return,
    Refund,
    Exchange,
}

impl ReturnRequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Return => "return",
            Self::Refund => "refund",
            Self::Exchange => "exchange",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Return => "Return",
            Self::Refund => "Refund",
            Self::Exchange => "Exchange",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "return" => Some(Self::Return),
            "refund" => Some(Self::Refund),
            "exchange" => Some(Self::Exchange),
            _ => None,
        }
    }
}

/// Merchant review state for a buyer return/refund/exchange request (`3.14e`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReturnRequestResolution {
    PendingReview,
    Accepted {
        note: Option<String>,
        resolved_at: u64,
        rumor_id: String,
    },
    Declined {
        note: Option<String>,
        resolved_at: u64,
        rumor_id: String,
    },
}

/// Projected structured return/refund/exchange review record for an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderReturnRequestRecord {
    pub order_id: String,
    pub request_rumor_id: String,
    pub request_kind: ReturnRequestKind,
    pub reason: String,
    pub requested_by: String,
    pub requested_at: u64,
    pub resolution: ReturnRequestResolution,
}

/// Maximum plaintext size allowed for NIP-17 `kind:15` encrypted order file delivery (25 MiB).
pub const MAX_ORDER_ENCRYPTED_FILE_BYTES: usize = 25 * 1024 * 1024;

/// Verified NIP-17 `kind:15` AES-256-GCM encrypted digital-goods file attachment delivered
/// inside an order conversation (`3.14e`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEncryptedFileDelivery {
    pub rumor_id: String,
    pub sender_pubkey: String,
    pub created_at: u64,
    /// Public `https://` Blossom URL of the encrypted ciphertext blob.
    pub url: String,
    /// Original MIME type (`file-type` tag).
    pub file_type: String,
    /// Must be `"aes-gcm"`.
    pub encryption_algorithm: String,
    /// Hex-encoded 32-byte AES-256 key (`decryption-key` tag).
    pub decryption_key: String,
    /// Hex-encoded 12-byte (or 16-byte) AES-GCM nonce (`decryption-nonce` tag).
    pub decryption_nonce: String,
    /// Required 64-hex SHA-256 of ciphertext (`x` tag), verified BEFORE decryption.
    pub ciphertext_sha256: String,
    /// Required 64-hex SHA-256 of plaintext (`ox` tag), verified AFTER decryption.
    pub plaintext_sha256: String,
    /// Optional plaintext byte size (`size` tag).
    pub size: Option<u64>,
    /// Sanitized download filename (`filename` / `name` tag).
    pub filename: Option<String>,
    /// Optional delivery summary/note (`summary` tag).
    pub summary: Option<String>,
}

fn is_valid_hex_len(raw: &str, expected_len: usize) -> bool {
    let trimmed = raw.trim();
    trimmed.len() == expected_len && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Build an unsigned NIP-17 `kind:15` AES-GCM encrypted file rumor bound to `order_id`
/// for delivery inside a two-party order conversation.
#[allow(clippy::too_many_arguments)]
pub fn build_order_encrypted_file_rumor(
    sender_pk: PublicKey,
    recipient_pk: PublicKey,
    order_id: &str,
    uploaded_url: &str,
    file_type: &str,
    encrypted: &nostrblue_protocol::nip17_media::EncryptedNip17File,
    filename: Option<&str>,
    summary: Option<&str>,
) -> Result<nostr::event::UnsignedEvent> {
    use nostr::event::FinalizeUnsignedEvent;
    use nostrblue_protocol::nip17_media::{
        build_nip17_file_tags_with_options, Nip17FileTagOptions, KIND_ENCRYPTED_FILE_MESSAGE,
    };

    let clean_order_id = order_id.trim();
    if clean_order_id.is_empty() {
        return Err("Order ID is required for encrypted file delivery".to_string());
    }
    let safe_url = sanitize_public_https_commerce_url(uploaded_url).ok_or_else(|| {
        "Encrypted file URL must be a valid public https:// address".to_string()
    })?;
    let clean_mime = {
        let m = file_type.trim();
        if m.is_empty() {
            "application/octet-stream"
        } else {
            m
        }
    };
    let clean_summary = summary.map(str::trim).filter(|s| !s.is_empty());

    let mut tags = vec![
        Tag::public_key(recipient_pk),
        Tag::custom("order", vec![clean_order_id.to_string()]),
        Tag::custom("subject", vec![clean_order_id.to_string()]),
        Tag::custom("alt", vec!["Encrypted digital order file".to_string()]),
    ];
    tags.extend(build_nip17_file_tags_with_options(
        clean_mime,
        encrypted,
        &Nip17FileTagOptions {
            filename,
            summary: clean_summary,
            ..Default::default()
        },
    ));

    let mut rumor = EventBuilder::new(Kind::Custom(KIND_ENCRYPTED_FILE_MESSAGE), safe_url)
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    Ok(rumor)
}

/// Parse and strictly validate a NIP-17 `kind:15` encrypted order file rumor.
///
/// Fails closed (returns `None`) if:
/// - `kind != 15`
/// - `order`/`subject` order ID is missing
/// - `content` URL is not a valid public `https://` URL
/// - `encryption-algorithm != "aes-gcm"`
/// - `decryption-key` is not 32 bytes (64 hex) or `decryption-nonce` is not 12/16 bytes
/// - Either `x` (ciphertext SHA-256) or `ox` (plaintext SHA-256) is missing or not 64-hex.
pub fn parse_order_encrypted_file_rumor(
    rumor: &nostr::event::UnsignedEvent,
) -> Option<(String, OrderEncryptedFileDelivery)> {
    use nostrblue_protocol::nip17_media::{
        parse_nip17_file_attachment, KIND_ENCRYPTED_FILE_MESSAGE,
    };

    if rumor.kind.as_u16() != KIND_ENCRYPTED_FILE_MESSAGE {
        return None;
    }
    let order_id = first_tag_value(&rumor.tags, "order")
        .or_else(|| first_tag_value(&rumor.tags, "subject"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let att = parse_nip17_file_attachment(&rumor.content, &rumor.tags)?;
    let safe_url = sanitize_public_https_commerce_url(&att.url)?;
    if !att.encryption_algorithm.eq_ignore_ascii_case("aes-gcm") {
        return None;
    }
    if !is_valid_hex_len(&att.decryption_key, 64) {
        return None;
    }
    if !(is_valid_hex_len(&att.decryption_nonce, 24) || is_valid_hex_len(&att.decryption_nonce, 32))
    {
        return None;
    }
    let ciphertext_sha256 = att
        .ciphertext_sha256
        .filter(|h| is_valid_hex_len(h, 64))?
        .to_ascii_lowercase();
    let plaintext_sha256 = att
        .plaintext_sha256
        .filter(|h| is_valid_hex_len(h, 64))?
        .to_ascii_lowercase();

    let mut cloned = rumor.clone();
    cloned.ensure_id();
    let rumor_id = cloned
        .id
        .map(|id| id.to_hex().to_ascii_lowercase())
        .unwrap_or_default();

    Some((
        order_id,
        OrderEncryptedFileDelivery {
            rumor_id,
            sender_pubkey: rumor.pubkey.to_hex().to_ascii_lowercase(),
            created_at: rumor.created_at.as_secs(),
            url: safe_url,
            file_type: att.file_type,
            encryption_algorithm: "aes-gcm".to_string(),
            decryption_key: att.decryption_key.trim().to_ascii_lowercase(),
            decryption_nonce: att.decryption_nonce.trim().to_ascii_lowercase(),
            ciphertext_sha256,
            plaintext_sha256,
            size: att.size,
            filename: att.filename,
            summary: att.summary,
        },
    ))
}

/// Strictly verify ciphertext SHA-256 == `x` BEFORE decrypting, decrypt AES-256-GCM, and
/// verify plaintext SHA-256 == `ox` AFTER decrypting. Fails closed on any mismatch or
/// non-public/non-HTTPS URL.
pub fn verify_and_decrypt_order_file(
    ciphertext: &[u8],
    delivery: &OrderEncryptedFileDelivery,
) -> Result<Vec<u8>> {
    use bitcoin_hashes::sha256::Hash as Sha256;
    use nostrblue_protocol::nip17_media::{decrypt_nip17_file, Nip17FileAttachment};

    let safe_url = sanitize_public_https_commerce_url(&delivery.url).ok_or_else(|| {
        "Refusing encrypted file with non-public or non-HTTPS URL".to_string()
    })?;
    if !delivery.encryption_algorithm.eq_ignore_ascii_case("aes-gcm") {
        return Err(format!(
            "Unsupported encryption algorithm: {}",
            delivery.encryption_algorithm
        ));
    }
    if !is_valid_hex_len(&delivery.ciphertext_sha256, 64)
        || !is_valid_hex_len(&delivery.plaintext_sha256, 64)
    {
        return Err("Encrypted file delivery is missing required x/ox SHA-256 digests".to_string());
    }
    // 1. Verify ciphertext SHA-256 == `x` BEFORE decrypting.
    let actual_ciphertext_sha256 = Sha256::hash(ciphertext).to_string();
    if !actual_ciphertext_sha256.eq_ignore_ascii_case(&delivery.ciphertext_sha256) {
        return Err(format!(
            "Ciphertext integrity check failed (x mismatch: expected {}, got {})",
            delivery.ciphertext_sha256, actual_ciphertext_sha256
        ));
    }
    // 2. Decrypt via NIP-17 AES-256-GCM.
    let meta = Nip17FileAttachment {
        url: safe_url,
        file_type: delivery.file_type.clone(),
        encryption_algorithm: delivery.encryption_algorithm.clone(),
        decryption_key: delivery.decryption_key.clone(),
        decryption_nonce: delivery.decryption_nonce.clone(),
        ciphertext_sha256: Some(delivery.ciphertext_sha256.clone()),
        plaintext_sha256: Some(delivery.plaintext_sha256.clone()),
        size: delivery.size,
        filename: delivery.filename.clone(),
        summary: delivery.summary.clone(),
        ..Default::default()
    };
    let plaintext = decrypt_nip17_file(ciphertext, &meta)?;
    // 3. Verify plaintext SHA-256 == `ox` AFTER decrypting.
    let actual_plaintext_sha256 = Sha256::hash(&plaintext).to_string();
    if !actual_plaintext_sha256.eq_ignore_ascii_case(&delivery.plaintext_sha256) {
        return Err(format!(
            "Decrypted file integrity check failed (ox mismatch: expected {}, got {})",
            delivery.plaintext_sha256, actual_plaintext_sha256
        ));
    }
    Ok(plaintext)
}

/// Download a NIP-17 `kind:15` encrypted digital-goods file over public HTTPS, strictly
/// verifying `x` before decryption and `ox` after decryption.
pub async fn download_and_decrypt_order_file(
    delivery: &OrderEncryptedFileDelivery,
) -> Result<Vec<u8>> {
    let safe_url = sanitize_public_https_commerce_url(&delivery.url).ok_or_else(|| {
        "Refusing to download encrypted order file from non-public or non-HTTPS URL".to_string()
    })?;
    let ciphertext = crate::stores::media::blossom_store::download_blob_checked(
        &safe_url,
        Some(&delivery.ciphertext_sha256),
    )
    .await?;
    verify_and_decrypt_order_file(&ciphertext, delivery)
}

/// Build the market-spec tag set for a kind-16 order message (or kind-17 payment receipt)
/// from its structured content.
pub(super) fn build_order_message_tags(msg: &OrderMessageContent) -> Vec<Tag> {
    if msg.get_type() == Some(OrderMessageType::PaymentReceipt) {
        // Open Markets `kind:17` buyer PaymentReceipt framing: no `type` tag, no `expiration`
        // tag, and strictly 4-element `["payment", medium, reference, proof]` tags (`P0-20`).
        let mut tags = vec![
            Tag::custom("alt", vec!["Payment receipt".to_string()]),
            Tag::custom("subject", vec!["order-receipt".to_string()]),
            Tag::custom("order", vec![msg.order_id.clone()]),
        ];
        let mut emitted_any_payment = false;
        if let Some(opts) = msg
            .payload
            .get("payment_options")
            .and_then(|v| serde_json::from_value::<Vec<OrderPaymentOption>>(v.clone()).ok())
            && !opts.is_empty()
        {
            for opt in opts {
                let cm = canonical_payment_medium(&opt.medium);
                let ref_val = opt.reference.trim();
                let proof_val = opt.detail.as_deref().map(str::trim).unwrap_or("");
                if !cm.is_empty() && !proof_val.is_empty() {
                    let eff_ref = if ref_val.is_empty() {
                        cm.as_str()
                    } else {
                        ref_val
                    };
                    tags.push(Tag::custom(
                        "payment",
                        vec![cm.clone(), eff_ref.to_string(), proof_val.to_string()],
                    ));
                    emitted_any_payment = true;
                }
            }
        }
        if !emitted_any_payment
            && let Some(m) = msg.payload.get("method").and_then(|v| v.as_str())
        {
            let cm = canonical_payment_medium(m);
            let proof_val = msg
                .payload
                .get("proof")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if !cm.is_empty()
                && let Some(proof) = proof_val
            {
                let ref_val = msg
                    .payload
                    .get("reference")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cm.as_str());
                tags.push(Tag::custom(
                    "payment",
                    vec![cm.clone(), ref_val.to_string(), proof.to_string()],
                ));
            }
        }
        if msg
            .payload
            .get("currency")
            .and_then(|v| v.as_str())
            .is_some_and(|c| c.eq_ignore_ascii_case("grains"))
            && let Some(grains) = msg.payload.get("amount_grains").and_then(|v| v.as_u64())
        {
            tags.push(Tag::custom("amount", vec![grains.to_string()]));
            tags.push(Tag::custom("currency", vec!["grains".to_string()]));
        } else if msg
            .payload
            .get("currency")
            .and_then(|v| v.as_str())
            .is_some_and(|c| c.eq_ignore_ascii_case("bch-sat") || c.eq_ignore_ascii_case("bch_sat"))
            && let Some(bch_sats) = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64())
        {
            tags.push(Tag::custom("amount", vec![bch_sats.to_string()]));
            tags.push(Tag::custom("currency", vec!["bch-sat".to_string()]));
        } else if let Some(amt) = msg.payload.get("amount_sats").and_then(|v| v.as_u64()) {
            tags.push(Tag::custom("amount", vec![amt.to_string()]));
        }
        return tags;
    }

    let type_tag_val = msg
        .get_type()
        .map(|t| t.wire_type_tag().to_string())
        .unwrap_or_else(|| "message".to_string());
    let subject = match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => Some("Order Created"),
        Some(OrderMessageType::PaymentRequest) => Some("Payment Request"),
        Some(OrderMessageType::StatusUpdate) => Some("Order Status Update"),
        Some(OrderMessageType::ShippingUpdate) => Some("Shipping Update"),
        _ => None,
    };
    let mut tags = vec![
        Tag::custom("type", vec![type_tag_val]),
        Tag::custom("order", vec![msg.order_id.clone()]),
        Tag::custom("alt", vec!["Order message".to_string()]),
    ];
    if let Some(subj) = subject {
        tags.push(Tag::custom("subject", vec![subj.to_string()]));
    }
    match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => {
            if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("grains"))
                && let Some(grains) = msg.payload.get("amount_grains").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom("amount", vec![grains.to_string()]));
                tags.push(Tag::custom("currency", vec!["grains".to_string()]));
            } else if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("bch-sat") || c.eq_ignore_ascii_case("bch_sat"))
                && let Some(bch_sats) = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom("amount", vec![bch_sats.to_string()]));
                tags.push(Tag::custom("currency", vec!["bch-sat".to_string()]));
            } else if let Some(amt) = msg.payload.get("amount_sats").and_then(|v| v.as_u64()) {
                tags.push(Tag::custom("amount", vec![amt.to_string()]));
            }
            if let Some(items) = msg.payload.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    let coord = item.get("product_coordinate").and_then(|v| v.as_str());
                    let qty = item.get("quantity").and_then(|v| v.as_u64());
                    if let (Some(c), Some(q)) = (coord, qty) {
                        tags.push(Tag::custom("item", vec![c.to_string(), q.to_string()]));
                    }
                }
            }
            if let Some(addr) = msg.payload.get("shipping_address").and_then(|v| v.as_str())
                && !addr.is_empty()
            {
                tags.push(Tag::custom("address", vec![addr.to_string()]));
            }
            if let Some(email) = msg
                .payload
                .get("email")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.push(Tag::custom("email", vec![email.to_string()]));
            }
            if let Some(phone) = msg
                .payload
                .get("phone")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.push(Tag::custom("phone", vec![phone.to_string()]));
            }
            if let Some(ship) = msg.payload.get("shipping_option").and_then(|v| v.as_str()) {
                let canonical = canonicalize_shipping_coord(ship);
                if !canonical.is_empty() {
                    tags.push(Tag::custom("shipping", vec![canonical]));
                }
            }
            if let Some(fm) = msg.payload.get("fulfillment_mode").and_then(|v| v.as_str())
                && !fm.is_empty()
            {
                tags.push(Tag::custom("fulfillment", vec![fm.to_string()]));
            }
            if let Some(mc) = msg.payload.get("event_market_coord").and_then(|v| v.as_str())
                && !mc.is_empty()
            {
                let norm = normalize_coordinate(mc).unwrap_or_else(|| mc.to_string());
                tags.push(Tag::custom("event_market", vec![norm]));
            }
            if let Some(oc) = msg
                .payload
                .get("event_occurrence_coord")
                .and_then(|v| v.as_str())
                && !oc.is_empty()
            {
                let norm = normalize_coordinate(oc).unwrap_or_else(|| oc.to_string());
                tags.push(Tag::custom("event_occurrence", vec![norm]));
            }
            if let Some(code) = msg
                .payload
                .get("pickup_claim_code")
                .and_then(|v| v.as_str())
                && !code.is_empty()
            {
                tags.push(Tag::custom("pickup_claim_code", vec![code.to_string()]));
            }
            if let Some(cref) = msg
                .payload
                .get("pickup_claim_ref")
                .and_then(|v| v.as_str())
                && !cref.is_empty()
            {
                tags.push(Tag::custom("claim", vec![cref.to_ascii_lowercase()]));
            }
            if let Some(fee_sats) = msg
                .payload
                .get("organizer_fee_sats")
                .and_then(|v| v.as_u64())
                .filter(|&v| v > 0)
            {
                let mut fee_vals = vec![fee_sats.to_string()];
                if let Some(fp) = msg
                    .payload
                    .get("organizer_fee_proof")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    fee_vals.push(fp.to_string());
                }
                tags.push(Tag::custom("organizer_fee", fee_vals));
            }
        }
        Some(OrderMessageType::PaymentRequest) => {
            // Strictly 3-element `["payment", canonical_medium, real_reference]` tags
            // (never placeholders like "lightning"/"ecash"/"bitcoin", and "ecash" instead of "cashu").
            let mut emitted_any_payment = false;
            if let Some(opts) = msg
                .payload
                .get("payment_options")
                .and_then(|v| serde_json::from_value::<Vec<OrderPaymentOption>>(v.clone()).ok())
                && !opts.is_empty()
            {
                for opt in opts {
                    if let Some((m, r)) = normalize_type2_payment_option(
                        &opt.medium,
                        &opt.reference,
                        opt.detail.as_deref(),
                    ) {
                        tags.push(Tag::custom("payment", vec![m, r]));
                        emitted_any_payment = true;
                    }
                }
            }
            if !emitted_any_payment
                && let Some(m) = msg.payload.get("method").and_then(|v| v.as_str())
            {
                let raw_ref = msg
                    .payload
                    .get("reference")
                    .or_else(|| msg.payload.get("proof"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let raw_detail = msg.payload.get("proof").and_then(|v| v.as_str());
                if let Some((cm, cr)) = normalize_type2_payment_option(m, raw_ref, raw_detail) {
                    tags.push(Tag::custom("payment", vec![cm, cr]));
                }
            }

            // Mandatory `["amount", "<value>"]` tag on Kind-16 Type-2 PaymentRequests,
            // with explicit `["currency", "grains"|"bch-sat"]` isolation for non-BTC assets.
            let mut emitted_amount = false;
            if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("grains"))
                && let Some(grains) = msg.payload.get("amount_grains").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom("amount", vec![grains.to_string()]));
                tags.push(Tag::custom("currency", vec!["grains".to_string()]));
                emitted_amount = true;
            } else if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("bch-sat") || c.eq_ignore_ascii_case("bch_sat"))
                && let Some(bch_sats) = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom("amount", vec![bch_sats.to_string()]));
                tags.push(Tag::custom("currency", vec!["bch-sat".to_string()]));
                emitted_amount = true;
            } else if let Some(amt) = msg.payload.get("amount_sats").and_then(|v| v.as_u64()) {
                tags.push(Tag::custom("amount", vec![amt.to_string()]));
                emitted_amount = true;
            }
            if !emitted_amount {
                let fallback_sats = msg
                    .payload
                    .get("reference")
                    .or_else(|| msg.payload.get("proof"))
                    .and_then(|v| v.as_str())
                    .and_then(extract_bolt11_sats_from_str)
                    .unwrap_or(0);
                tags.push(Tag::custom("amount", vec![fallback_sats.to_string()]));
            }
            let expires_at = msg
                .payload
                .get("expiration")
                .and_then(|v| v.as_u64())
                .filter(|&ts| ts > 0)
                .unwrap_or_else(|| msg.timestamp.saturating_add(3600));
            tags.push(Tag::custom("expiration", vec![expires_at.to_string()]));
        }
        Some(OrderMessageType::StatusUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status", vec![s.to_string()]));
            }
            if let Some(reopens) = msg.payload.get("reopens").and_then(|v| v.as_str())
                && is_valid_nostr_event_id_hex(reopens)
            {
                tags.push(Tag::custom(
                    "reopens",
                    vec![reopens.trim().to_ascii_lowercase()],
                ));
            }
            if let Some(eta) = msg
                .payload
                .get("eta")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.push(Tag::custom("eta", vec![eta.to_string()]));
            }
            if let Some(rt) = msg
                .payload
                .get("request_type")
                .and_then(|v| v.as_str())
                .and_then(ReturnRequestKind::from_wire)
            {
                tags.push(Tag::custom("request_type", vec![rt.as_str().to_string()]));
            }
            if let Some(res) = msg
                .payload
                .get("resolution")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "accepted" | "declined"))
            {
                tags.push(Tag::custom("resolution", vec![res]));
            }
        }
        Some(OrderMessageType::ShippingUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status", vec![s.to_string()]));
            }
            if let Some(c) = msg.payload.get("carrier").and_then(|v| v.as_str())
                && !c.is_empty()
            {
                tags.push(Tag::custom("carrier", vec![c.to_string()]));
            }
            if let Some(t) = msg.payload.get("tracking_number").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                tags.push(Tag::custom("tracking", vec![t.to_string()]));
            }
            if let Some(tu) = msg
                .payload
                .get("tracking_url")
                .and_then(|v| v.as_str())
                .and_then(sanitize_commerce_http_url)
            {
                tags.push(Tag::custom("tracking_url", vec![tu]));
            }
            if let Some(eta) = msg
                .payload
                .get("eta")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.push(Tag::custom("eta", vec![eta.to_string()]));
            }
            if let Some(u) = msg
                .payload
                .get("download_url")
                .and_then(|v| v.as_str())
                .and_then(sanitize_public_https_commerce_url)
            {
                tags.push(Tag::custom("download", vec![u]));
            }
            if let Some(k) = msg.payload.get("license_key").and_then(|v| v.as_str())
                && !k.is_empty()
            {
                tags.push(Tag::custom("license", vec![k.to_string()]));
            }
            if let Some(h) = msg.payload.get("content_hash").and_then(|v| v.as_str())
                && !h.is_empty()
            {
                tags.push(Tag::custom("hash", vec!["sha256".to_string(), h.to_string()]));
            }
        }
        Some(OrderMessageType::Message) => {
            tags.push(Tag::custom(
                "subject",
                vec![format!("Order {} message", msg.order_id)],
            ));
            if msg
                .payload
                .get("refund_request")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                tags.push(Tag::custom("refund_request", vec!["true".to_string()]));
            }
        }
        Some(OrderMessageType::PaymentReceipt) | None => {}
    }
    tags
}

/// Dedicated `nostr.blue`-only extension tag carrying supplemental order metadata
/// (`shipping_quote_json`, `shipping_cost_minor`, `shipping_currency`,
/// `pickup_receipt_commitment`, `payment_hash`) without colliding with external
/// decoders that enforce full v1 schema validation on `WIRE_TAG_COMMERCE_EXT`.
const WIRE_TAG_NB_COMMERCE_EXT: &str = "nb_commerce";

/// Returns `true` if a Kind-16 rumor carries any Open Markets v2 Event Market
/// tags or embedded `evidence` (shared between `orders/codec.rs` and `orders/sync.rs`).
pub(super) fn has_v2_event_order_tags(rumor: &nostr::event::UnsignedEvent) -> bool {
    rumor.tags.iter().any(|t| {
        let s = t.as_slice();
        (s.first().map(String::as_str)
            == Some(nostrblue_protocol::nip99_commerce::WIRE_TAG_OPENMARKETS)
            && s.get(1).map(String::as_str) == Some("event-market-order"))
            || matches!(
                s.first().map(String::as_str),
                Some("evidence" | "event_schedule" | "event_auth" | "event_assignment")
            )
            || (matches!(
                s.first().map(String::as_str),
                Some("event_market" | "event_occurrence")
            ) && s.len() >= 3)
    })
}

/// Build Kind-16 wire `(tags, human_readable_content)` per NIP-99 / market wire interop
/// (`MKT-06`, `P1-41`):
/// - Keeps `rumor.content` strictly human-readable (buyer note, status message, or chat
///   body — empty when absent; NEVER dumps raw internal JSON into `rumor.content`).
/// - Emits `nostr.blue`-only supplemental metadata under a bounded (`<= 32 KiB`)
///   `[WIRE_TAG_NB_COMMERCE_EXT, "1", subtype, json]` tag — NEVER emitting partial JSON
///   under `WIRE_TAG_COMMERCE_EXT` so external strict v1 decoders never reject orders.
pub(super) fn build_order_message_wire_parts(msg: &OrderMessageContent) -> (Vec<Tag>, String) {
    let mut tags = build_order_message_tags(msg);
    let human_content = match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => msg
            .payload
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        Some(OrderMessageType::PaymentRequest)
        | Some(OrderMessageType::PaymentReceipt)
        | Some(OrderMessageType::StatusUpdate) => msg
            .payload
            .get("message")
            .or_else(|| msg.payload.get("note"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        Some(OrderMessageType::ShippingUpdate) => {
            let mut lines: Vec<String> = Vec::new();
            if let Some(note) = msg
                .payload
                .get("note")
                .or_else(|| msg.payload.get("message"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                lines.push(note.to_string());
            }
            // Format private digital fulfillment details into encrypted Type-4 `rumor.content`
            // so standard Open Markets clients displaying Type-4 `content` still receive the
            // download URL, license key, and SHA-256 checksum (`3.14-CRIT`).
            if let Some(dl) = msg
                .payload
                .get("download_url")
                .and_then(|v| v.as_str())
                .and_then(sanitize_public_https_commerce_url)
            {
                lines.push(format!("Download: {dl}"));
            }
            if let Some(lic) = msg
                .payload
                .get("license_key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("License: {lic}"));
            }
            if let Some(hash) = msg
                .payload
                .get("content_hash")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("SHA-256: {hash}"));
            }
            lines.join("\n")
        }
        Some(OrderMessageType::Message) => msg
            .payload
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        None => String::new(),
    };

    // Emit bounded `nb_commerce` supplemental metadata strictly for numeric Kind-16 types 1..=4.
    // Never emit partial JSON under `WIRE_TAG_COMMERCE_EXT`.
    let ext_subtype = match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => Some("order"),
        Some(OrderMessageType::PaymentRequest) => Some("payment_request"),
        Some(OrderMessageType::StatusUpdate) => Some("status_update"),
        Some(OrderMessageType::ShippingUpdate) => Some("shipping_update"),
        Some(OrderMessageType::PaymentReceipt) | Some(OrderMessageType::Message) | None => None,
    };

    if let Some(subtype) = ext_subtype {
        let mut ext_obj = serde_json::Map::new();
        match msg.get_type() {
            Some(OrderMessageType::OrderCreation) => {
                if let Some(qj) = msg
                    .payload
                    .get("shipping_quote_json")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ext_obj.insert("shipping_quote_json".into(), qj.into());
                }
                if let Some(sc) = msg
                    .payload
                    .get("shipping_cost_minor")
                    .and_then(|v| v.as_u64())
                {
                    ext_obj.insert("shipping_cost_minor".into(), sc.into());
                }
                if let Some(scur) = msg
                    .payload
                    .get("shipping_currency")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ext_obj.insert("shipping_currency".into(), scur.into());
                }
                if let Some(comm) = msg
                    .payload
                    .get("pickup_receipt_commitment")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ext_obj.insert(
                        "pickup_receipt_commitment".into(),
                        comm.to_ascii_lowercase().into(),
                    );
                }
            }
            Some(OrderMessageType::PaymentRequest) => {
                if let Some(ph) = msg
                    .payload
                    .get("payment_hash")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ext_obj.insert("payment_hash".into(), ph.to_ascii_lowercase().into());
                }
            }
            _ => {}
        }

        if !ext_obj.is_empty() {
            let mut serialized =
                serde_json::to_string(&serde_json::Value::Object(ext_obj.clone()))
                    .unwrap_or_default();
            if serialized.len() > MAX_COMMERCE_EXT_BYTES {
                // Shed verbose quote blob first if it would blow the 32 KiB wire cap.
                ext_obj.remove("shipping_quote_json");
                serialized = if ext_obj.is_empty() {
                    String::new()
                } else {
                    serde_json::to_string(&serde_json::Value::Object(ext_obj)).unwrap_or_default()
                };
            }
            if !serialized.is_empty() && serialized.len() <= MAX_COMMERCE_EXT_BYTES {
                tags.push(Tag::custom(
                    WIRE_TAG_NB_COMMERCE_EXT,
                    vec!["1".to_string(), subtype.to_string(), serialized],
                ));
            }
        }
    }

    (tags, human_content)
}

/// Parse a market-spec kind-16 order message from a rumor's tags and optional
/// structured JSON `rumor.content` (supporting numeric `1`..`4` / `"message"` / legacy `"5"` tags
/// and string-typed `order`/`payment_request`/`payment_proof`/`status_update`/
/// `shipping_update`/`receipt`/`message` JSON payloads while strictly enforcing
/// `WIRE_TAG_COMMERCE_EXT` and Open Markets v2 Event Market embedded evidence verification).
pub(super) fn parse_order_message_from_rumor(
    rumor: &nostr::event::UnsignedEvent,
) -> Option<OrderMessageContent> {
    let type_str = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.as_str());

    let content_json = rumor
        .content
        .trim()
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(rumor.content.trim()).ok())
        .flatten();
    let content_obj = content_json.as_ref().and_then(|v| v.as_object());

    // Enforce 32 KiB wire cap on v1 commerce extension tags BEFORE parsing JSON (`MKT-06`).
    if has_oversized_commerce_ext_tag(rumor) {
        log::warn!(
            "Rejecting commerce rumor with oversized extension tag (> {} bytes)",
            MAX_COMMERCE_EXT_BYTES
        );
        return None;
    }

    // Strictly enforce WIRE_TAG_COMMERCE_EXT (only valid on Kind-16 numeric 1..=4
    // with tag-vs-JSON consistency checks). Reject malformed or misplaced extension tags.
    let ext = match parse_commerce_extension_tag(rumor) {
        Ok(parsed) => parsed,
        Err(e) => {
            log::warn!("Rejecting commerce rumor with invalid extension tag: {e}");
            return None;
        }
    };

    // Cryptographically verify Open Markets v2 Event Market tags & embedded signed evidence
    // whenever v2 markers/tags or embedded evidence are present; reject malformed tags or
    // forged evidence signatures while preserving read compatibility with legacy v1 2-element
    // `["event_market", coord]` orders.
    let has_v2_event_tags = has_v2_event_order_tags(rumor);
    let parsed_event_tags = if has_v2_event_tags {
        match parse_event_order_tags(rumor) {
            Ok(parsed) => parsed,
            Err(e) => {
                log::warn!(
                    "Rejecting commerce rumor with invalid Event Market v2 tags/evidence: {e}"
                );
                return None;
            }
        }
    } else {
        None
    };

    let raw_type_lower = type_str.map(|s| s.trim().to_ascii_lowercase());
    let message_type = match type_str {
        Some(raw) => raw
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(raw))?,
        None => {
            // Fallback to JSON `type` / `message_type` when `type` tag is absent.
            let json_type = content_obj.and_then(|o| {
                o.get("type")
                    .or_else(|| o.get("message_type"))
                    .and_then(|v| v.as_str())
            })?;
            json_type
                .parse::<u8>()
                .ok()
                .and_then(OrderMessageType::from_u8)
                .or_else(|| OrderMessageType::from_str(json_type))?
        }
    };

    // Reject tag-vs-JSON type conflicts when both specify a type.
    if let (Some(tag_t), Some(json_t)) = (
        type_str,
        content_obj.and_then(|o| {
            o.get("type")
                .or_else(|| o.get("message_type"))
                .and_then(|v| v.as_str())
        }),
    ) {
        let parsed_tag = tag_t
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(tag_t));
        let parsed_json = json_t
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(json_t));
        if parsed_tag.is_some() && parsed_json.is_some() && parsed_tag != parsed_json {
            return None;
        }
    }

    let tag_order_id = first_tag_value(&rumor.tags, "order").unwrap_or_default();
    let json_order_id = content_obj
        .and_then(|o| {
            o.get("orderId")
                .or_else(|| o.get("order_id"))
                .or_else(|| o.get("id"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !tag_order_id.is_empty()
        && let Some(j_oid) = json_order_id
        && j_oid != tag_order_id
    {
        // Reject conflicting order IDs between tags and JSON body.
        return None;
    }
    let order_id = if !tag_order_id.is_empty() {
        tag_order_id
    } else {
        json_order_id.unwrap_or_default().to_string()
    };

    let mut payload = serde_json::Map::new();

    // Merge validated commerce extension payload fields (strictly Kind-16 numeric 1..=4).
    if let Some(ext_parsed) = ext
        && let Some(ext_obj) = ext_parsed.payload.as_object()
    {
        for (k, v) in ext_obj {
            match k.as_str() {
                "download_url" | "downloadUrl" => {
                    if let Some(url) = v.as_str().and_then(sanitize_commerce_http_url) {
                        payload.insert("download_url".into(), url.into());
                    }
                }
                "tracking_url" | "trackingUrl" => {
                    if let Some(url) = v.as_str().and_then(sanitize_commerce_http_url) {
                        payload.insert("tracking_url".into(), url.into());
                    }
                }
                "shipping_option" | "shippingOption" => {
                    if let Some(s) = v.as_str() {
                        let canon = canonicalize_shipping_coord(s);
                        if !canon.is_empty() {
                            payload.insert("shipping_option".into(), canon.into());
                        }
                    }
                }
                "shipping_quote_json" | "shippingQuote" => {
                    if let Some(q_str) = v.as_str().filter(|s| !s.trim().is_empty()) {
                        payload.insert("shipping_quote_json".into(), q_str.into());
                    } else if let Ok(q_str) = serde_json::to_string(v) {
                        payload.insert("shipping_quote_json".into(), q_str.into());
                    }
                }
                "shipping_cost_minor" | "shippingCostMinor" => {
                    if let Some(n) = v.as_u64() {
                        payload.insert("shipping_cost_minor".into(), n.into());
                    }
                }
                "shipping_currency" | "shippingCurrency" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert("shipping_currency".into(), s.into());
                    }
                }
                "pickup_receipt_commitment" | "pickupReceiptCommitment" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert(
                            "pickup_receipt_commitment".into(),
                            s.to_ascii_lowercase().into(),
                        );
                    }
                }
                "pickup_claim_code" | "pickupClaimCode" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert("pickup_claim_code".into(), s.into());
                    }
                }
                "pickup_claim_ref" | "pickupClaimRef" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert("pickup_claim_ref".into(), s.to_ascii_lowercase().into());
                    }
                }
                "payment_hash" | "paymentHash" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert("payment_hash".into(), s.to_ascii_lowercase().into());
                    }
                }
                "eta" | "license_key" | "content_hash" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert(k.clone(), s.into());
                    }
                }
                "organizer_fee_sats" => {
                    if let Some(n) = v.as_u64() {
                        payload.insert("organizer_fee_sats".into(), n.into());
                    }
                }
                "organizer_fee_proof" => {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        payload.insert("organizer_fee_proof".into(), s.into());
                    }
                }
                _ => {}
            }
        }
    }

    // Parse bounded `nb_commerce` supplemental metadata emitted by nostr.blue (never colliding
    // with strict external `WIRE_TAG_COMMERCE_EXT` v1 schema validation).
    if let Some(nb_tag) = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_NB_COMMERCE_EXT))
    {
        let s = nb_tag.as_slice();
        if s.len() == 4
            && s[1].trim() == "1"
            && s[3].len() <= MAX_COMMERCE_EXT_BYTES
            && let Ok(serde_json::Value::Object(nb_obj)) =
                serde_json::from_str::<serde_json::Value>(&s[3])
        {
            for (k, v) in nb_obj {
                match k.as_str() {
                    "shipping_quote_json" => {
                        if let Some(q_str) = v.as_str().filter(|q| !q.trim().is_empty()) {
                            payload.insert("shipping_quote_json".into(), q_str.into());
                        }
                    }
                    "shipping_cost_minor" => {
                        if let Some(n) = v.as_u64() {
                            payload.insert("shipping_cost_minor".into(), n.into());
                        }
                    }
                    "shipping_currency" => {
                        if let Some(cur) = v.as_str().map(str::trim).filter(|c| !c.is_empty()) {
                            payload.insert("shipping_currency".into(), cur.into());
                        }
                    }
                    "pickup_receipt_commitment" => {
                        if let Some(comm) = v.as_str().map(str::trim).filter(|c| !c.is_empty()) {
                            payload.insert(
                                "pickup_receipt_commitment".into(),
                                comm.to_ascii_lowercase().into(),
                            );
                        }
                    }
                    "payment_hash" => {
                        if let Some(ph) = v.as_str().map(str::trim).filter(|p| !p.is_empty()) {
                            payload.insert("payment_hash".into(), ph.to_ascii_lowercase().into());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Parse standard string-typed Kind-16 JSON `rumor.content` fields first (tags override if present).
    // Support both flat market-spec JSON objects AND wrapped `{ message_type, order_id, payload: {...} }`.
    let effective_json_obj = content_obj
        .and_then(|o| o.get("payload").and_then(|v| v.as_object()))
        .or(content_obj);
    if let Some(obj) = effective_json_obj {
        let json_str = |keys: &[&str]| -> Option<String> {
            for k in keys {
                if let Some(s) = obj
                    .get(*k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
            None
        };
        let json_u64 = |keys: &[&str]| -> Option<u64> {
            for k in keys {
                if let Some(v) = obj.get(*k) {
                    if let Some(n) = v.as_u64() {
                        return Some(n);
                    }
                    if let Some(n) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                        return Some(n);
                    }
                }
            }
            None
        };

        match message_type {
            OrderMessageType::OrderCreation => {
                if let Some(addr) = json_str(&["shippingAddress", "shipping_address", "address"]) {
                    payload.insert("shipping_address".into(), addr.into());
                }
                if let Some(email) = json_str(&["email", "buyerEmail", "buyer_email"]) {
                    payload.insert("email".into(), email.into());
                }
                if let Some(phone) = json_str(&["phone", "buyerPhone", "buyer_phone"]) {
                    payload.insert("phone".into(), phone.into());
                }
                if let Some(note) = json_str(&["note", "message", "text"]) {
                    payload.insert("note".into(), note.into());
                }
                if let Some(ship_opt) = json_str(&["shippingOption", "shipping_option", "shipping"])
                {
                    let canon = canonicalize_shipping_coord(&ship_opt);
                    if !canon.is_empty() {
                        payload.insert("shipping_option".into(), canon.into());
                    }
                }
                if let Some(quote_val) = obj
                    .get("shippingQuote")
                    .or_else(|| obj.get("shipping_quote"))
                    .or_else(|| obj.get("shipping_quote_json"))
                {
                    if let Some(q_str) = quote_val.as_str().filter(|s| !s.trim().is_empty()) {
                        payload.insert("shipping_quote_json".into(), q_str.into());
                    } else if let Ok(q_str) = serde_json::to_string(quote_val) {
                        payload.insert("shipping_quote_json".into(), q_str.into());
                    }
                }
                if let Some(sc) = json_u64(&["shipping_cost_minor", "shippingCostMinor"]) {
                    payload.insert("shipping_cost_minor".into(), sc.into());
                }
                if let Some(scur) = json_str(&["shipping_currency", "shippingCurrency"]) {
                    payload.insert("shipping_currency".into(), scur.into());
                }
                if let Some(curr) = json_str(&["currency"]) {
                    payload.insert("currency".into(), curr.into());
                }
                if let Some(g) = json_u64(&["amount_grains", "amountGrains"]) {
                    payload.insert("amount_grains".into(), g.into());
                }
                if let Some(b) = json_u64(&["amount_bch_sats", "amountBchSats"]) {
                    payload.insert("amount_bch_sats".into(), b.into());
                }
                if let Some(amt) = json_u64(&["amountSats", "amount_sats", "totalSats", "amount"]) {
                    payload.insert("amount_sats".into(), amt.into());
                }
                if let Some(fm) = json_str(&["fulfillment_mode", "fulfillmentMode", "fulfillment"])
                {
                    payload.insert("fulfillment_mode".into(), fm.into());
                }
                if let Some(mc) = json_str(&["event_market_coord", "eventMarketCoord"]) {
                    let norm = normalize_coordinate(&mc).unwrap_or(mc);
                    payload.insert("event_market_coord".into(), norm.into());
                }
                if let Some(oc) = json_str(&["event_occurrence_coord", "eventOccurrenceCoord"]) {
                    let norm = normalize_coordinate(&oc).unwrap_or(oc);
                    payload.insert("event_occurrence_coord".into(), norm.into());
                }
                if let Some(cc) = json_str(&["pickup_claim_code", "pickupClaimCode"]) {
                    payload.insert("pickup_claim_code".into(), cc.into());
                }
                if let Some(comm) =
                    json_str(&["pickup_receipt_commitment", "pickupReceiptCommitment"])
                {
                    payload.insert(
                        "pickup_receipt_commitment".into(),
                        comm.to_ascii_lowercase().into(),
                    );
                }
                if let Some(cref) = json_str(&["pickup_claim_ref", "pickupClaimRef", "claimRef"]) {
                    payload.insert("pickup_claim_ref".into(), cref.to_ascii_lowercase().into());
                }
                if let Some(arr) = obj.get("items").and_then(|v| v.as_array()) {
                    let parsed_items: Vec<serde_json::Value> = arr
                        .iter()
                        .filter_map(|entry| {
                            let o = entry.as_object()?;
                            let coord = o
                                .get("product_coordinate")
                                .or_else(|| o.get("productCoordinate"))
                                .or_else(|| o.get("coordinate"))
                                .or_else(|| o.get("productId"))
                                .and_then(|v| v.as_str())?
                                .trim();
                            let qty = o
                                .get("quantity")
                                .or_else(|| o.get("qty"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(1) as u32;
                            if coord.is_empty() {
                                return None;
                            }
                            Some(serde_json::json!({
                                "product_coordinate": coord,
                                "quantity": qty
                            }))
                        })
                        .collect();
                    if !parsed_items.is_empty() {
                        payload.insert("items".into(), serde_json::Value::Array(parsed_items));
                    }
                }
            }
            OrderMessageType::PaymentRequest => {
                let is_proof = raw_type_lower.as_deref() == Some("payment_proof")
                    || obj.contains_key("preimage")
                    || obj.contains_key("txid")
                    || obj.contains_key("token");
                if is_proof {
                    if let Some(preimage) = json_str(&["preimage", "paymentPreimage"]) {
                        payload.insert("proof".into(), preimage.into());
                        payload.insert("method".into(), "lightning".into());
                    } else if let Some(tok) = json_str(&["token", "proof"]) {
                        payload.insert("proof".into(), tok.into());
                    } else if let Some(txid) = json_str(&["txid", "txHash"]) {
                        payload.insert("proof".into(), txid.into());
                    }
                    if let Some(inv) = json_str(&["invoice", "bolt11", "paymentRequest"]) {
                        payload.insert("reference".into(), inv.into());
                    }
                    if let Some(ph) = json_str(&["paymentHash", "payment_hash"]) {
                        payload.insert("payment_hash".into(), ph.into());
                    }
                    if let Some(m) = json_str(&["method", "medium"]) {
                        payload.insert("method".into(), canonical_payment_medium(&m).into());
                    }
                } else {
                    payload.insert("kind".into(), "payment_request".into());
                    if let Some(inv) = json_str(&[
                        "invoice",
                        "bolt11",
                        "paymentRequest",
                        "payment_request",
                        "offer",
                        "bolt12",
                        "lnurl",
                        "lud16",
                        "address",
                        "reference",
                        "proof",
                    ]) && !is_placeholder_payment_reference(&inv)
                    {
                        payload.insert("reference".into(), inv.clone().into());
                        payload.insert("proof".into(), inv.clone().into());
                        if !payload.contains_key("method") {
                            let low = inv.to_ascii_lowercase();
                            let inferred = if is_bolt11_string(&inv)
                                || low.starts_with("lno1")
                                || low.starts_with("lnurl1")
                                || is_valid_fee_lightning_address(&inv)
                            {
                                "lightning"
                            } else if looks_like_bitcoin_onchain_address(&inv) {
                                "bitcoin"
                            } else if low.starts_with("creq") || low.starts_with("cashu:") {
                                "ecash"
                            } else if nostrblue_protocol::bch_tips::is_valid_cashaddr(&inv)
                                || low.starts_with("bitcoincash:")
                            {
                                "bch"
                            } else if low.starts_with("xsl1")
                                || low.starts_with("scruple:")
                                || low.starts_with("scruple-ecash:")
                            {
                                "scruple"
                            } else {
                                "payment"
                            };
                            payload.insert("method".into(), inferred.into());
                        }
                    }
                    if let Some(m) = json_str(&["method", "medium"]) {
                        payload.insert("method".into(), canonical_payment_medium(&m).into());
                    }
                    if let Some(ph) = json_str(&["paymentHash", "payment_hash"]) {
                        payload.insert("payment_hash".into(), ph.into());
                    }
                    if let Some(curr) = json_str(&["currency"]) {
                        payload.insert("currency".into(), curr.into());
                    }
                    if let Some(g) = json_u64(&["amount_grains", "amountGrains"]) {
                        payload.insert("amount_grains".into(), g.into());
                    }
                    if let Some(b) = json_u64(&["amount_bch_sats", "amountBchSats"]) {
                        payload.insert("amount_bch_sats".into(), b.into());
                    }
                    if let Some(amt) = json_u64(&["amountSats", "amount_sats", "amount"]) {
                        payload.insert("amount_sats".into(), amt.into());
                    }
                    if let Some(opts) = obj
                        .get("paymentOptions")
                        .or_else(|| obj.get("payment_options"))
                    {
                        payload.insert("payment_options".into(), opts.clone());
                    }
                }
            }
            OrderMessageType::PaymentReceipt => {
                payload.insert("kind".into(), "payment_receipt".into());
                if let Some(preimage) = json_str(&["preimage", "paymentPreimage", "proof"]) {
                    payload.insert("proof".into(), preimage.into());
                }
                if let Some(ph) = json_str(&["paymentHash", "payment_hash"]) {
                    payload.insert("payment_hash".into(), ph.into());
                }
                if let Some(inv) = json_str(&["invoice", "bolt11", "reference"]) {
                    payload.insert("reference".into(), inv.into());
                }
                if let Some(m) = json_str(&["method", "medium"]) {
                    payload.insert("method".into(), canonical_payment_medium(&m).into());
                }
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(amt) = json_u64(&["amountSats", "amount_sats", "amount"]) {
                    payload.insert("amount_sats".into(), amt.into());
                }
            }
            OrderMessageType::StatusUpdate => {
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(m) = json_str(&["message", "note", "reason", "text"]) {
                    payload.insert("message".into(), m.into());
                }
                if let Some(reopens) = json_str(&["reopens", "reopensEventId"]) {
                    payload.insert("reopens".into(), reopens.to_ascii_lowercase().into());
                }
                if let Some(eta) = json_str(&["eta"]) {
                    payload.insert("eta".into(), eta.into());
                }
            }
            OrderMessageType::ShippingUpdate => {
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(c) = json_str(&["carrier"]) {
                    payload.insert("carrier".into(), c.into());
                }
                if let Some(t) = json_str(&["trackingNumber", "tracking_number", "tracking"]) {
                    payload.insert("tracking_number".into(), t.into());
                }
                if let Some(url) = json_str(&["trackingUrl", "tracking_url"])
                    .and_then(|u| sanitize_commerce_http_url(&u))
                {
                    payload.insert("tracking_url".into(), url.into());
                }
                if let Some(eta) = json_str(&["eta"]) {
                    payload.insert("eta".into(), eta.into());
                }
                if let Some(dl) = json_str(&["downloadUrl", "download_url", "download"])
                    .and_then(|u| sanitize_commerce_http_url(&u))
                {
                    payload.insert("download_url".into(), dl.into());
                }
                if let Some(lic) = json_str(&["licenseKey", "license_key", "license"]) {
                    payload.insert("license_key".into(), lic.into());
                }
                if let Some(hash) = json_str(&["content_hash", "contentHash", "sha256"]) {
                    payload.insert("content_hash".into(), hash.into());
                }
                if let Some(m) = json_str(&["message", "note"]) {
                    payload.insert("message".into(), m.into());
                }
            }
            OrderMessageType::Message => {
                if let Some(text) = json_str(&["note", "text", "message"]) {
                    payload.insert("text".into(), text.into());
                }
                if let Some(rr) = obj
                    .get("refund_request")
                    .or_else(|| obj.get("refundRequest"))
                    .and_then(|v| v.as_bool())
                {
                    payload.insert("refund_request".into(), rr.into());
                }
            }
        }
    }

    // Plain human-readable `rumor.content` (non-JSON wire interop — `MKT-06`).
    let plain_content = rumor.content.trim();
    if content_json.is_none() && !plain_content.is_empty() {
        match message_type {
            OrderMessageType::OrderCreation => {
                payload
                    .entry("note")
                    .or_insert_with(|| serde_json::Value::String(plain_content.to_string()));
            }
            OrderMessageType::PaymentRequest
            | OrderMessageType::PaymentReceipt
            | OrderMessageType::StatusUpdate => {
                payload
                    .entry("message")
                    .or_insert_with(|| serde_json::Value::String(plain_content.to_string()));
            }
            OrderMessageType::ShippingUpdate => {
                payload
                    .entry("message")
                    .or_insert_with(|| serde_json::Value::String(plain_content.to_string()));
                payload
                    .entry("note")
                    .or_insert_with(|| serde_json::Value::String(plain_content.to_string()));
            }
            OrderMessageType::Message => {
                payload
                    .entry("text")
                    .or_insert_with(|| serde_json::Value::String(rumor.content.clone()));
            }
        }
    } else if message_type == OrderMessageType::Message
        && !plain_content.is_empty()
        && !payload.contains_key("text")
    {
        payload.insert("text".into(), serde_json::Value::String(rumor.content.clone()));
    }

    // Apply cryptographically verified Open Markets v2 Event Market tags (takes precedence).
    if let Some(evt_tags) = parsed_event_tags {
        payload.insert(
            "event_market_coord".into(),
            evt_tags.market_coordinate.into(),
        );
        payload.insert(
            "event_occurrence_coord".into(),
            evt_tags.occurrence_coordinate.into(),
        );
        payload.insert("fulfillment_mode".into(), evt_tags.fulfillment_mode.into());
        if let Some(cref) = evt_tags.claim_ref {
            payload.insert("pickup_claim_ref".into(), cref.to_ascii_lowercase().into());
        }
        payload.insert("event_evidence_verified".into(), true.into());
    }

    let items: Vec<serde_json::Value> = rumor
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("item"))
        .filter_map(|t| {
            let s = t.as_slice();
            let coord = s.get(1)?.as_str();
            let qty = s.get(2).and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
            Some(serde_json::json!({ "product_coordinate": coord, "quantity": qty }))
        })
        .collect();
    if !items.is_empty() {
        payload.insert("items".into(), serde_json::Value::Array(items));
    }

    // Read explicit `["currency", unit]` tag alongside 2-element `["amount", val]`
    // (preserving read compatibility with legacy 3-element `["amount", val, unit]`).
    let tag_currency = first_tag_value(&rumor.tags, "currency")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(amount_tag) = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("amount"))
    {
        let s = amount_tag.as_slice();
        if let Some(amt_str) = s.get(1)
            && let Ok(n) = amt_str.trim().parse::<u64>()
        {
            let unit = tag_currency
                .clone()
                .or_else(|| s.get(2).map(|u| u.trim().to_ascii_lowercase()));
            if matches!(unit.as_deref(), Some("grains") | Some("grain") | Some("xsl")) {
                payload.insert("currency".into(), "grains".into());
                payload.insert("amount_grains".into(), n.into());
                payload.insert("amount_sats".into(), 0u64.into());
            } else if matches!(unit.as_deref(), Some("bch-sat") | Some("bch_sat") | Some("bch")) {
                payload.insert("currency".into(), "bch-sat".into());
                payload.insert("amount_bch_sats".into(), n.into());
                payload.insert("amount_sats".into(), 0u64.into());
            } else {
                payload.insert("amount_sats".into(), n.into());
            }
        }
    }
    for (payload_key, tag_name) in [
        ("status", "status"),
        ("reopens", "reopens"),
        ("request_type", "request_type"),
        ("resolution", "resolution"),
        ("carrier", "carrier"),
        ("tracking_number", "tracking"),
        ("tracking_url", "tracking_url"),
        ("eta", "eta"),
        ("email", "email"),
        ("phone", "phone"),
        ("shipping_address", "address"),
        ("shipping_option", "shipping"),
        ("fulfillment_mode", "fulfillment"),
        ("event_market_coord", "event_market"),
        ("event_occurrence_coord", "event_occurrence"),
        ("pickup_claim_code", "pickup_claim_code"),
        ("pickup_claim_ref", "claim"),
        ("download_url", "download"),
        ("license_key", "license"),
    ] {
        if let Some(v) = first_tag_value(&rumor.tags, tag_name) {
            if matches!(payload_key, "download_url" | "tracking_url") {
                if let Some(clean) = sanitize_commerce_http_url(&v) {
                    payload.insert(payload_key.into(), clean.into());
                }
                continue;
            }
            if payload_key == "shipping_option" {
                let canon = canonicalize_shipping_coord(&v);
                if !canon.is_empty() {
                    payload.insert(payload_key.into(), canon.into());
                }
                continue;
            }
            if payload_key == "pickup_claim_ref" || payload_key == "reopens" {
                payload.insert(payload_key.into(), v.trim().to_ascii_lowercase().into());
                continue;
            }
            if matches!(payload_key, "event_market_coord" | "event_occurrence_coord") {
                let norm = normalize_coordinate(&v).unwrap_or(v);
                payload.insert(payload_key.into(), norm.into());
                continue;
            }
            payload.insert(payload_key.into(), v.into());
        }
    }
    if let Some(exp_ts) = first_tag_value(&rumor.tags, "expiration")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ts| ts > 0)
    {
        payload.insert("expiration".into(), exp_ts.into());
    }
    if let Some(hash_tag) = rumor.tags.iter().find(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("hash")
            && s.get(1).map(String::as_str) == Some("sha256")
    }) && let Some(h) = hash_tag.as_slice().get(2).filter(|s| !s.trim().is_empty())
    {
        payload.insert("content_hash".into(), h.trim().into());
    }
    if let Some(rr_val) = first_tag_value(&rumor.tags, "refund_request")
        && matches!(rr_val.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
    {
        payload.insert("refund_request".into(), true.into());
    }
    if let Some(fee_tag) = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("organizer_fee"))
    {
        let s = fee_tag.as_slice();
        if let Some(sats) = s.get(1).and_then(|v| v.trim().parse::<u64>().ok())
            && sats > 0
        {
            payload.insert("organizer_fee_sats".into(), sats.into());
        }
        if let Some(fp) = s.get(2).map(|v| v.trim()).filter(|v| !v.is_empty()) {
            payload.insert("organizer_fee_proof".into(), fp.into());
        }
    }
    if message_type == OrderMessageType::ShippingUpdate
        && !payload.contains_key("status")
        && (payload.contains_key("carrier")
            || payload.contains_key("tracking_number")
            || payload.contains_key("tracking_url"))
    {
        payload.insert("status".into(), "shipped".into());
    }
    // Extract ALL payment tags (`["payment", medium, reference, detail?]`)
    let payment_tags = nostrblue_protocol::nip99_commerce::parse_commerce_payment_tags(rumor);
    if !payment_tags.is_empty() {
        let options: Vec<OrderPaymentOption> = payment_tags
            .iter()
            .map(|p| OrderPaymentOption {
                medium: canonical_payment_medium(&p.medium),
                reference: p.reference.clone(),
                detail: p.proof.clone(),
            })
            .collect();
        if let Ok(val) = serde_json::to_value(&options) {
            payload.insert("payment_options".into(), val);
        }
    }
    if let Some(first_pay) = payment_tags.first() {
        let canon_med = canonical_payment_medium(&first_pay.medium);
        payload.insert("method".into(), canon_med.into());
        if let Some(ref detail) = first_pay.proof {
            if is_placeholder_payment_reference(&first_pay.reference) {
                payload.insert("reference".into(), detail.clone().into());
            } else {
                payload.insert("reference".into(), first_pay.reference.clone().into());
            }
            payload.insert("proof".into(), detail.clone().into());
        } else {
            payload.insert("reference".into(), first_pay.reference.clone().into());
            payload.insert("proof".into(), first_pay.reference.clone().into());
        }
    }
    if message_type == OrderMessageType::PaymentRequest
        && raw_type_lower.as_deref() != Some("payment_proof")
        && !payload.contains_key("kind")
    {
        payload.insert("kind".into(), "payment_request".into());
    }
    let out_type = if raw_type_lower.as_deref() == Some("payment_proof") {
        "payment_proof".to_string()
    } else if raw_type_lower.as_deref() == Some("payment_request") {
        payload.insert("kind".into(), "payment_request".into());
        OrderMessageType::PaymentRequest.as_str().to_string()
    } else {
        message_type.as_str().to_string()
    };
    Some(OrderMessageContent {
        message_type: out_type,
        order_id,
        payload: serde_json::Value::Object(payload),
        timestamp: rumor.created_at.as_secs(),
    })
}

/// Create and deliver NIP-17 gift-wrapped events strictly to recipient inbox relays FIRST
/// (awaiting relay ACK), then sending the optional sender self-copy (non-fatal if the
/// sender has not configured Kind-10050 inbox relays).
pub(super) async fn send_gift_wrapped_rumor(
    client: &nostr_sdk::client::Client,
    signer: &crate::stores::signer::SignerType,
    recipient_pk: PublicKey,
    sender_pk: PublicKey,
    rumor: nostr::event::UnsignedEvent,
    log_context: &str,
) -> Result<(String, String)> {
    let signer_arc = signer.as_nostr_signer();
    let receiver_urls = inbox_relay_urls(client, recipient_pk).await;
    if receiver_urls.is_empty() {
        return Err(
            "Recipient has no inbox relays (NIP-17 kind 10050); the order message \
             was not sent anywhere else."
                .to_string(),
        );
    }

    // 1. Always deliver and await relay ACK on recipient's Kind-10050 relays FIRST.
    let receiver_gift_wrap =
        crate::stores::signer::gift_wrap(&*signer_arc, recipient_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?;
    let mut strict_meta = std::collections::HashMap::new();
    strict_meta.insert(
        crate::stores::publish_queue::STRICT_TARGET.to_string(),
        "1".to_string(),
    );
    let receiver_event_id = crate::stores::publish_queue::enqueue_and_await(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::Shop,
        Some(receiver_urls),
        strict_meta,
    )
    .await
    .map_err(|e| format!("Failed to deliver {log_context} to recipient relays: {e}"))?;

    // 2. Best-effort sender self-copy AFTER recipient ACK succeeds.
    // Missing sender Kind-10050 relays or self-copy failure is non-fatal so buyers/sellers
    // without self-inbox relays can still transact cleanly.
    let sender_urls = inbox_relay_urls(client, sender_pk).await;
    if sender_urls.is_empty() {
        log::warn!(
            "Sender has no NIP-17 kind 10050 inbox relays; skipping self-copy for {log_context} \
             (recipient delivery {receiver_event_id} succeeded)"
        );
        return Ok((receiver_event_id, String::new()));
    }
    let sender_event_id = match crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor)
        .await
    {
        Ok(sender_gift_wrap) => {
            let sid = sender_gift_wrap.id.to_hex();
            if let Err(e) = crate::stores::publish_queue::enqueue_targeted(
                sender_gift_wrap,
                crate::stores::publish_queue::types::QueueEventType::Shop,
                sender_urls,
                std::collections::HashMap::new(),
            )
            .await
            {
                log::warn!(
                    "Could not queue self-copy for {log_context} (recipient delivery succeeded): {e}"
                );
                String::new()
            } else {
                sid
            }
        }
        Err(e) => {
            log::warn!(
                "Could not wrap self-copy for {log_context} (recipient delivery succeeded): {e}"
            );
            String::new()
        }
    };
    Ok((receiver_event_id, sender_event_id))
}

/// The NIP-17 inbox relay URLs of `pk` (kind 10050), as strings.
pub(super) async fn inbox_relay_urls(
    _client: &nostr_sdk::client::Client,
    pk: PublicKey,
) -> Vec<String> {
    crate::stores::dms::inbox_relay_urls_for(pk).await
}

/// Whether `sender` may send a merchant-side update for `order`.
pub fn sender_is_merchant(merchant_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(merchant_pubkey))
}

/// Whether `sender` is the authenticated buyer of `order`.
pub fn sender_is_buyer(buyer_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(buyer_pubkey))
}

/// Recompute the merchant's authoritative total from their own cached listings & shipping.
///
/// Outcome of seller-side authoritative total computation for an incoming order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SellerPriceError {
    /// Buyer requested settlement in a currency/asset incompatible with the listing
    /// (e.g. BCH sats or Scruple grains for a BTC-only listing). Reject order outright.
    CrossAssetMismatch(String),
    /// Listing, shipping option, or live FX rate is not currently cached/resolvable.
    /// Order may be stored as `price_unverified = true` and MUST NOT auto-confirm.
    Unresolved(String),
}

/// Order context required for fail-closed authoritative seller total evaluation.
#[derive(Clone, Copy)]
pub(super) struct SellerTotalContext<'a> {
    pub items: &'a [OrderItem],
    pub shipping_option: Option<&'a str>,
    pub shipping_address: Option<&'a str>,
    pub shipping_quote_json: Option<&'a str>,
    pub fulfillment_mode: Option<&'a str>,
    pub event_market_coord: Option<&'a str>,
    pub event_occurrence_coord: Option<&'a str>,
    pub event_evidence_verified: bool,
    pub order_created_at: u64,
    pub merchant_pubkey: &'a str,
    pub asset: crate::services::payments::asset::PaymentAsset,
}

/// Strictly verify whether an incoming seller order qualifies for zero-shipping
/// Event Market pickup against a resolved [`EventMarketBundle`]:
/// - Requires verified v2 Event Market order tags + signed evidence (`event_evidence_verified == true`),
///   preventing legacy 2-element `["event_market", coord]` shipping-fee bypasses.
/// - Requires `fulfillment_mode == "pickup"`, matching Open roster, matching active occurrence
///   (`occ.end_secs > order_created_at`), authorized merchant, and an active `kind 30410`
///   assignment permitting `EventFulfillmentMethod::Pickup` for EVERY physical product in the order.
pub(super) fn is_verified_event_pickup_for_bundle(
    ctx: &SellerTotalContext<'_>,
    resolved_products: &[(OrderItem, Product)],
    bundle: &super::super::events::EventMarketBundle,
) -> bool {
    use nostrblue_protocol::nip99_commerce::{
        EventAssignmentState, EventFulfillmentMethod, EventMarketStatus,
    };

    if !ctx.event_evidence_verified {
        return false;
    }
    if !ctx
        .fulfillment_mode
        .is_some_and(|m| m.eq_ignore_ascii_case("pickup"))
    {
        return false;
    }
    let Some(mkt_raw) = ctx.event_market_coord.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(occ_raw) = ctx
        .event_occurrence_coord
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let norm_mkt = normalize_shop_coord(mkt_raw);
    let norm_occ = normalize_shop_coord(occ_raw);
    if normalize_shop_coord(&bundle.roster.coordinate) != norm_mkt {
        return false;
    }
    if bundle.roster.status != EventMarketStatus::Open {
        return false;
    }
    let occ_valid = bundle
        .occurrences
        .iter()
        .any(|o| normalize_shop_coord(&o.coordinate) == norm_occ && o.end_secs > ctx.order_created_at);
    if !occ_valid {
        return false;
    }
    if !bundle
        .authorized_merchants
        .iter()
        .any(|pk| pk.eq_ignore_ascii_case(ctx.merchant_pubkey))
    {
        return false;
    }

    let physical_products: Vec<&Product> = resolved_products
        .iter()
        .filter(|(_, p)| !p.format.is_digital())
        .map(|(_, p)| p)
        .collect();
    if physical_products.is_empty() {
        return false;
    }
    physical_products.iter().all(|product| {
        let prod_coord = normalize_shop_coord(&product.coordinate);
        bundle.assignments.iter().any(|a| {
            a.state == EventAssignmentState::Active
                && a.merchant_pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey)
                && normalize_shop_coord(&a.market_coordinate) == norm_mkt
                && normalize_shop_coord(&a.occurrence_coordinate) == norm_occ
                && normalize_shop_coord(&a.product_coordinate) == prod_coord
                && a.fulfillment_methods.contains(&EventFulfillmentMethod::Pickup)
        })
    })
}

fn parse_destination_from_shipping_address(
    addr: &str,
) -> Option<nostrblue_protocol::nip99_commerce::ShippingDestination> {
    let lines: Vec<&str> = addr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Tel:") && !l.starts_with("Note:"))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let country_idx = lines
        .iter()
        .rposition(|l| l.len() == 2 && l.bytes().all(|b| b.is_ascii_alphabetic()))?;
    let country = lines[country_idx].to_ascii_uppercase();
    let (mut subdivision, mut postal_code) = (None, None);
    if country_idx > 0 {
        let parts: Vec<&str> = lines[country_idx - 1]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        match parts.as_slice() {
            [_, sub, postal] => {
                subdivision = Some((*sub).to_string());
                postal_code = Some((*postal).to_string());
            }
            [_, second] => {
                if second.chars().any(|c| c.is_ascii_digit()) {
                    postal_code = Some((*second).to_string());
                } else {
                    subdivision = Some((*second).to_string());
                }
            }
            _ => {}
        }
    }
    Some(nostrblue_protocol::nip99_commerce::ShippingDestination {
        country,
        subdivision,
        postal_code,
    })
}

pub(super) fn build_seller_shipping_rates() -> nostrblue_protocol::nip99_commerce::ShippingPricingRates {
    use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
    if dioxus::core::Runtime::try_current().is_none() {
        return nostrblue_protocol::nip99_commerce::ShippingPricingRates::default();
    }
    let btc_map = BTC_PRICES.resolve().data().peek().clone();
    let bch_map = BCH_PRICES.resolve().data().peek().clone();
    let btc_usd = btc_map.get("USD").copied().filter(|&v| v > 0.0);
    let bch_usd = bch_map.get("USD").copied().filter(|&v| v > 0.0);
    let mut fiat_usd_rates = std::collections::BTreeMap::new();
    fiat_usd_rates.insert("USD".to_string(), 1.0);
    if let Some(usd_per_btc) = btc_usd {
        for (code, fiat_per_btc) in &btc_map {
            if *fiat_per_btc > 0.0 && code != "USD" {
                fiat_usd_rates.insert(code.to_ascii_uppercase(), usd_per_btc / fiat_per_btc);
            }
        }
    }
    nostrblue_protocol::nip99_commerce::ShippingPricingRates {
        btc_usd,
        bch_usd,
        fiat_usd_rates,
    }
}

fn convert_amount_to_asset(
    amount: f64,
    currency: &str,
    asset: crate::services::payments::asset::PaymentAsset,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> Option<(u64, bool)> {
    use crate::services::payments::asset::PaymentAsset;
    use nostrblue_protocol::nip99_commerce::{
        convert_shipping_minor_exact, money_to_minor_units, normalize_currency_identity,
    };
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    if amount == 0.0 {
        return Some((0, false));
    }
    let norm = normalize_currency_identity(currency);
    let minor = money_to_minor_units(amount, &norm)?;
    let target_currency = match asset {
        PaymentAsset::BtcSats => "SATS",
        PaymentAsset::BchSats => "BCH-SAT",
        PaymentAsset::ScrupleGrains => "GRAINS",
    };
    let is_fiat = !matches!(
        norm.as_str(),
        "BTC" | "SATS" | "MSATS" | "BCH" | "BCH-SAT" | "XSL" | "GRAINS"
    );
    if let Ok(conv) = convert_shipping_minor_exact(minor, &norm, target_currency, rates) {
        return Some((conv, is_fiat));
    }
    // Fallback to crate::services::btc_price helpers when rates snapshot is empty (e.g. unit tests)
    match asset {
        PaymentAsset::BtcSats if is_fiat => {
            crate::services::btc_price::fiat_to_sats(amount, currency).map(|s| (s, true))
        }
        PaymentAsset::BchSats if is_fiat => {
            crate::services::btc_price::fiat_to_bch_sats(amount, currency).map(|s| (s, true))
        }
        _ => None,
    }
}

/// Exact breakdown of a merchant's authoritative order total separating native-asset
/// components (which MUST match with zero FX discount tolerance) from fiat-converted
/// components (which allow a small 2% live-FX slippage floor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SellerTotalBreakdown {
    pub total_minor: u64,
    pub native_minor: u64,
    pub fiat_converted_minor: u64,
}

impl SellerTotalBreakdown {
    /// Minimum acceptable buyer-claimed total:
    /// - Native crypto lines (`SAT`/`SATS`/`BTC`, `BCH`/`BCH-SAT`, `XSL`/`GRAINS`)
    ///   enforce an exact match (0% discount tolerance).
    /// - Fiat-converted lines allow up to 2% live FX slippage so minor rate movement
    ///   between checkout and receipt does not reject honest orders.
    pub fn min_acceptable_minor(&self) -> u64 {
        self.native_minor
            .saturating_add(self.fiat_converted_minor.saturating_mul(98) / 100)
    }
}

fn is_native_crypto_currency(currency: &str) -> bool {
    matches!(
        nostrblue_protocol::nip99_commerce::normalize_currency_identity(currency).as_str(),
        "BTC" | "SATS" | "MSATS" | "BCH" | "BCH-SAT" | "XSL" | "GRAINS"
    )
}

/// Pure, testable seller authoritative total evaluator operating on resolved catalog,
/// shipping option, `30405:` -> `30406:` collection shipping inheritance map, FX rates,
/// and Event Market authorization state.
pub(super) fn evaluate_authoritative_seller_total(
    ctx: &SellerTotalContext<'_>,
    resolved_products: &[(OrderItem, Product)],
    resolved_shipping: Option<&ShippingOption>,
    collection_shipping_map: &HashMap<String, Vec<String>>,
    verified_event_pickup: bool,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> std::result::Result<SellerTotalBreakdown, SellerPriceError> {
    use crate::services::payments::asset::PaymentAsset;
    use nostrblue_protocol::nip99_commerce::{
        convert_shipping_minor_exact, money_to_minor_units, quote_shipping_policy,
        QuoteItemFulfillment, ShippingPolicyQuote, ShippingQuoteItem, SHIPPING_POLICY_DTAG,
    };

    if resolved_products.is_empty() {
        return Err(SellerPriceError::Unresolved("order has no items".into()));
    }

    let mut total: u64 = 0;
    let mut native_minor: u64 = 0;
    let mut fiat_converted_minor: u64 = 0;
    let mut has_physical_items = false;

    for (item, product) in resolved_products {
        if item.quantity == 0 {
            return Err(SellerPriceError::Unresolved("item quantity is zero".into()));
        }
        if product.price_evidence_malformed {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed price evidence",
                product.title
            )));
        }
        if product.shipping_adjustments_malformed {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed shipping adjustments",
                product.title
            )));
        }
        if product
            .shipping_option_refs
            .iter()
            .any(|r| r.extra_cost_malformed)
        {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed shipping extra_cost",
                product.title
            )));
        }
        if !product.format.is_digital() {
            has_physical_items = true;
        }

        let (unit_minor, line_is_fiat) = match ctx.asset {
            PaymentAsset::ScrupleGrains => match product.price.to_grains() {
                Some(g) => (g, false),
                None => {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not Scruple (XSL/grains)",
                        product.title, product.price.currency
                    )));
                }
            },
            PaymentAsset::BchSats => {
                if let Some(native_bch) = product.price.to_bch_sats() {
                    (native_bch, false)
                } else if product.price.is_fiat() {
                    let converted = convert_amount_to_asset(
                        product.price.amount,
                        &product.price.currency,
                        PaymentAsset::BchSats,
                        rates,
                    )
                    .map(|(v, _)| v)
                    .ok_or_else(|| {
                        SellerPriceError::Unresolved(format!(
                            "BCH FX rate unavailable for {}",
                            product.price.currency
                        ))
                    })?;
                    (converted, true)
                } else {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not BCH or fiat",
                        product.title, product.price.currency
                    )));
                }
            }
            PaymentAsset::BtcSats => {
                if product.price.to_grains().is_some() || product.price.to_bch_sats().is_some() {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not BTC/sats",
                        product.title, product.price.currency
                    )));
                }
                let is_fiat = product.price.is_fiat();
                let sats = if is_fiat {
                    convert_amount_to_asset(
                        product.price.amount,
                        &product.price.currency,
                        PaymentAsset::BtcSats,
                        rates,
                    )
                    .map(|(v, _)| v)
                    .or_else(|| product.price.to_sats())
                } else {
                    product.price.to_sats().or_else(|| {
                        convert_amount_to_asset(
                            product.price.amount,
                            &product.price.currency,
                            PaymentAsset::BtcSats,
                            rates,
                        )
                        .map(|(v, _)| v)
                    })
                }
                .ok_or_else(|| {
                    SellerPriceError::Unresolved(format!(
                        "BTC FX rate unavailable for {}",
                        product.price.currency
                    ))
                })?;
                (sats, is_fiat)
            }
        };
        let line_total = unit_minor
            .checked_mul(item.quantity as u64)
            .ok_or_else(|| SellerPriceError::Unresolved("line total arithmetic overflow".into()))?;
        total = total
            .checked_add(line_total)
            .ok_or_else(|| SellerPriceError::Unresolved("order total arithmetic overflow".into()))?;
        if line_is_fiat {
            fiat_converted_minor = fiat_converted_minor
                .checked_add(line_total)
                .ok_or_else(|| {
                    SellerPriceError::Unresolved("fiat total arithmetic overflow".into())
                })?;
        } else {
            native_minor = native_minor.checked_add(line_total).ok_or_else(|| {
                SellerPriceError::Unresolved("native total arithmetic overflow".into())
            })?;
        }
    }

    let selected_ship_ref = ctx.shipping_option.map(str::trim).filter(|s| !s.is_empty());
    match selected_ship_ref {
        Some(ship_ref) => {
            let norm_ship = normalize_shop_coord(&canonicalize_shipping_coord(ship_ref));
            let Some(shipping) = resolved_shipping else {
                return Err(SellerPriceError::Unresolved(format!(
                    "shipping option '{ship_ref}' not cached locally"
                )));
            };

            // Verify shipping coordinate authorization across EVERY physical ordered item
            // (using `.all()`, matching buyer checkout semantics):
            // - Constrained physical items must reference `norm_ship` directly or via one of
            //   their `30405:` `shipping_collection_refs()` entries in `collection_shipping_map`
            //   (or use the merchant's own weight-banded policy table).
            // - Unconstrained physical items (`shipping_options` and `shipping_option_refs` both
            //   empty) may use the merchant's own flat options or weight-banded policy table.
            let is_merchant_policy_table = shipping.is_policy_table()
                && shipping.pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey)
                && shipping.d_tag == SHIPPING_POLICY_DTAG;
            let is_merchant_flat_option = !shipping.is_policy_table()
                && shipping.pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey);
            let physical_products: Vec<&Product> = resolved_products
                .iter()
                .filter(|(_, p)| !p.format.is_digital())
                .map(|(_, p)| p)
                .collect();
            let shipping_authorized = if physical_products.is_empty() {
                is_merchant_policy_table || is_merchant_flat_option
            } else {
                physical_products.iter().all(|p| {
                    if is_merchant_policy_table {
                        return true;
                    }
                    let has_constraints =
                        !p.shipping_options.is_empty() || !p.shipping_option_refs.is_empty();
                    if !has_constraints {
                        return is_merchant_flat_option;
                    }
                    let direct_ref = p.shipping_options.iter().any(|s| {
                        normalize_shop_coord(&canonicalize_shipping_coord(s)) == norm_ship
                    }) || p.shipping_option_refs.iter().any(|r| {
                        normalize_shop_coord(&canonicalize_shipping_coord(&r.coordinate))
                            == norm_ship
                    });
                    if direct_ref {
                        return true;
                    }
                    p.shipping_collection_refs().into_iter().any(|col_ref| {
                        let col_key = normalize_shop_coord(&col_ref.coordinate);
                        collection_shipping_map.get(&col_key).is_some_and(|opts| {
                            opts.iter().any(|opt| {
                                normalize_shop_coord(&canonicalize_shipping_coord(opt)) == norm_ship
                            })
                        })
                    })
                })
            };

            if !shipping_authorized {
                return Err(SellerPriceError::Unresolved(format!(
                    "shipping option '{ship_ref}' is not authorized for all physical items in order"
                )));
            }

            if let Some(ref policy) = shipping.policy_table {
                // Recompute deterministic weight-banded quote from signed policy + product weights
                // + destination + FX rates (NEVER trust buyer-claimed shipping or shortcut to 0).
                let addr_dest = ctx
                    .shipping_address
                    .and_then(parse_destination_from_shipping_address);
                let quote_dest = ctx
                    .shipping_quote_json
                    .and_then(|raw| serde_json::from_str::<ShippingPolicyQuote>(raw).ok())
                    .map(|q| q.destination);
                let destination = match (addr_dest, quote_dest) {
                    (Some(a), Some(q)) => {
                        if !a.country.eq_ignore_ascii_case(&q.country) {
                            return Err(SellerPriceError::Unresolved(
                                "shipping quote country conflicts with shipping address".into(),
                            ));
                        }
                        // Prefer structured subdivision/postal from address when present, falling back to quote
                        nostrblue_protocol::nip99_commerce::ShippingDestination {
                            country: a.country,
                            subdivision: a.subdivision.or(q.subdivision),
                            postal_code: a.postal_code.or(q.postal_code),
                        }
                    }
                    (Some(a), None) => a,
                    (None, Some(q)) => q,
                    (None, None) => {
                        return Err(SellerPriceError::Unresolved(
                            "weight-banded shipping policy requires buyer destination country"
                                .into(),
                        ));
                    }
                };

                let mut quote_items = Vec::with_capacity(resolved_products.len());
                for (item, product) in resolved_products {
                    let unit_minor = money_to_minor_units(product.price.amount, &product.price.currency)
                        .ok_or_else(|| {
                            SellerPriceError::Unresolved(format!(
                                "invalid price minor units for '{}'",
                                product.title
                            ))
                        })?;
                    let subtotal_minor = unit_minor
                        .checked_mul(item.quantity as u64)
                        .ok_or_else(|| SellerPriceError::Unresolved("subtotal overflow".into()))?;
                    quote_items.push(ShippingQuoteItem {
                        is_digital: product.format.is_digital(),
                        fulfillment: if product.format.is_digital() {
                            QuoteItemFulfillment::Digital
                        } else {
                            QuoteItemFulfillment::Shipping
                        },
                        quantity: item.quantity,
                        weight_grams: product.weight_grams(),
                        shipping_weight_allowance_grams: product
                            .shipping_adjustments
                            .as_ref()
                            .and_then(|a| a.weight_allowance_grams),
                        shipping_handling: product
                            .shipping_adjustments
                            .as_ref()
                            .and_then(|a| a.handling.clone()),
                        currency: product.price.currency.clone(),
                        subtotal_minor,
                    });
                }

                let policy_quote =
                    quote_shipping_policy(policy, &quote_items, &destination, rates).map_err(
                        |err| {
                            SellerPriceError::Unresolved(format!(
                                "weight-banded shipping quote failed ({err:?})"
                            ))
                        },
                    )?;
                let target_currency = match ctx.asset {
                    PaymentAsset::BtcSats => "SATS",
                    PaymentAsset::BchSats => "BCH-SAT",
                    PaymentAsset::ScrupleGrains => "GRAINS",
                };
                let policy_is_fiat = !is_native_crypto_currency(&policy.currency);
                let ship_cost = convert_shipping_minor_exact(
                    policy_quote.amount_minor,
                    &policy_quote.currency,
                    target_currency,
                    rates,
                )
                .map_err(|err| {
                    SellerPriceError::Unresolved(format!(
                        "shipping policy currency conversion failed ({err:?})"
                    ))
                })?;
                total = total
                    .checked_add(ship_cost)
                    .ok_or_else(|| SellerPriceError::Unresolved("shipping total overflow".into()))?;
                if policy_is_fiat {
                    fiat_converted_minor = fiat_converted_minor
                        .checked_add(ship_cost)
                        .ok_or_else(|| {
                            SellerPriceError::Unresolved("fiat shipping total overflow".into())
                        })?;
                } else {
                    native_minor = native_minor.checked_add(ship_cost).ok_or_else(|| {
                        SellerPriceError::Unresolved("native shipping total overflow".into())
                    })?;
                }
            } else {
                // Flat Kind-30406 shipping option + per-product `extra_cost`.
                let ship_is_native = is_native_crypto_currency(&shipping.currency);
                let (ship_cost, ship_is_fiat) = match ctx.asset {
                    PaymentAsset::ScrupleGrains => shipping.to_grains().map(|v| (v, false)),
                    PaymentAsset::BchSats => {
                        if let Some(native_bch) = shipping.to_bch_sats() {
                            Some((native_bch, false))
                        } else {
                            convert_amount_to_asset(
                                shipping.base_price,
                                &shipping.currency,
                                PaymentAsset::BchSats,
                                rates,
                            )
                        }
                    }
                    PaymentAsset::BtcSats => {
                        if ship_is_native {
                            shipping
                                .to_sats()
                                .map(|v| (v, false))
                                .or_else(|| {
                                    convert_amount_to_asset(
                                        shipping.base_price,
                                        &shipping.currency,
                                        PaymentAsset::BtcSats,
                                        rates,
                                    )
                                })
                        } else {
                            convert_amount_to_asset(
                                shipping.base_price,
                                &shipping.currency,
                                PaymentAsset::BtcSats,
                                rates,
                            )
                            .or_else(|| shipping.to_sats().map(|v| (v, true)))
                        }
                    }
                }
                .ok_or_else(|| {
                    SellerPriceError::Unresolved(format!(
                        "shipping option '{ship_ref}' could not be converted to settlement asset"
                    ))
                })?;
                total = total
                    .checked_add(ship_cost)
                    .ok_or_else(|| SellerPriceError::Unresolved("shipping total overflow".into()))?;
                if ship_is_fiat {
                    fiat_converted_minor = fiat_converted_minor
                        .checked_add(ship_cost)
                        .ok_or_else(|| {
                            SellerPriceError::Unresolved("fiat shipping total overflow".into())
                        })?;
                } else {
                    native_minor = native_minor.checked_add(ship_cost).ok_or_else(|| {
                        SellerPriceError::Unresolved("native shipping total overflow".into())
                    })?;
                }

                // Add per-product `extra_cost` declared on matching direct `30406:` or inherited
                // `30405:` `shipping_option` tags — strictly skipping digital items and converting
                // in `product.price.currency` (matching buyer checkout semantics).
                for (item, product) in resolved_products {
                    if product.format.is_digital() {
                        continue;
                    }
                    let extra_opt = super::super::cart::resolve_item_shipping_extra_cost(
                        product,
                        &norm_ship,
                        collection_shipping_map,
                    )
                    .map_err(SellerPriceError::Unresolved)?;
                    if let Some(extra) = extra_opt
                        && extra > 0.0
                    {
                        let extra_currency = if !product.price.currency.trim().is_empty() {
                            product.price.currency.as_str()
                        } else {
                            shipping.currency.as_str()
                        };
                        let (unit_extra, fiat) =
                            convert_amount_to_asset(extra, extra_currency, ctx.asset, rates)
                                .ok_or_else(|| {
                                    SellerPriceError::Unresolved(format!(
                                        "failed to convert extra_cost for '{}'",
                                        product.title
                                    ))
                                })?;
                        let line_extra = unit_extra
                            .checked_mul(item.quantity as u64)
                            .ok_or_else(|| {
                                SellerPriceError::Unresolved("extra_cost overflow".into())
                            })?;
                        total = total.checked_add(line_extra).ok_or_else(|| {
                            SellerPriceError::Unresolved("extra_cost total overflow".into())
                        })?;
                        if fiat {
                            fiat_converted_minor = fiat_converted_minor
                                .checked_add(line_extra)
                                .ok_or_else(|| {
                                    SellerPriceError::Unresolved("fiat extra_cost overflow".into())
                                })?;
                        } else {
                            native_minor = native_minor.checked_add(line_extra).ok_or_else(|| {
                                SellerPriceError::Unresolved("native extra_cost overflow".into())
                            })?;
                        }
                    }
                }
            }
        }
        None if has_physical_items => {
            // Legitimate Event Market pickup orders omit shipping_option and carry 0 shipping
            // ONLY once verified against authorized Event Market evidence; all other physical
            // orders omitting shipping_option MUST fail closed.
            if !verified_event_pickup {
                return Err(SellerPriceError::Unresolved(
                    "physical order omits shipping_option without verified Event Market pickup authorization"
                        .into(),
                ));
            }
        }
        None => {}
    }

    Ok(SellerTotalBreakdown {
        total_minor: total,
        native_minor,
        fiat_converted_minor,
    })
}

/// Returns `Ok(SellerTotalBreakdown)` or a fail-closed `SellerPriceError`:
/// - Native crypto lines enforce exact amount match (`0%` discount).
/// - Fiat-converted lines allow a small `2%` FX slippage floor.
pub(super) fn compute_authoritative_seller_total(
    ctx: &SellerTotalContext<'_>,
) -> std::result::Result<SellerTotalBreakdown, SellerPriceError> {
    if ctx.items.is_empty() {
        return Err(SellerPriceError::Unresolved("order has no items".into()));
    }
    let my_products = if dioxus::core::Runtime::try_current().is_some() {
        MY_PRODUCTS.peek().clone()
    } else {
        Vec::new()
    };

    let mut resolved_products = Vec::with_capacity(ctx.items.len());
    let mut collection_shipping_map: HashMap<String, Vec<String>> = HashMap::new();
    let cached_cols = if dioxus::core::Runtime::try_current().is_some() {
        super::super::cart::cached_collection_shipping_map()
    } else {
        HashMap::new()
    };
    for item in ctx.items {
        let item_coord = normalize_shop_coord(&item.product_coordinate);
        let Some(product) = my_products
            .iter()
            .find(|p| {
                normalize_shop_coord(&p.coordinate) == item_coord
                    && p.pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey)
            })
            .cloned()
            .or_else(|| get_cached_product_by_coord(&item_coord))
        else {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' not cached locally",
                item.product_coordinate
            )));
        };
        // Collect inherited Kind-30406 coordinates from cached Kind-30405 collections referenced
        // via `product.shipping_collection_refs()` (NOT unrelated display `product.collections`).
        for col_ref in product.shipping_collection_refs() {
            let norm_col = normalize_shop_coord(&col_ref.coordinate);
            if let Some(opts) = cached_cols.get(&norm_col) {
                collection_shipping_map.insert(norm_col, opts.clone());
            }
        }
        resolved_products.push((item.clone(), product));
    }

    let resolved_shipping = ctx
        .shipping_option
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| {
            let canon = canonicalize_shipping_coord(raw);
            get_cached_shipping(&canon).or_else(|| get_cached_shipping(raw))
        });

    let verified_event_pickup = ctx.event_market_coord.is_some_and(|mkt| {
        let key = normalize_shop_coord(mkt);
        dioxus::core::Runtime::try_current().is_some()
            && EVENT_MARKETS_STORE
                .resolve()
                .peek_entry(&key)
                .is_some_and(|bundle| {
                    is_verified_event_pickup_for_bundle(ctx, &resolved_products, &bundle)
                })
    });

    let rates = build_seller_shipping_rates();
    evaluate_authoritative_seller_total(
        ctx,
        &resolved_products,
        resolved_shipping.as_ref(),
        &collection_shipping_map,
        verified_event_pickup,
        &rates,
    )
}

/// Extract an issued BOLT11 invoice string from `order.payment_request` or `order.payment_options`.
pub(super) fn resolve_issued_order_bolt11(order: &ShopOrder) -> Option<String> {
    let clean_bolt11 = |raw: &str| -> Option<String> {
        let stripped = raw
            .trim()
            .strip_prefix("lightning:")
            .or_else(|| raw.trim().strip_prefix("LIGHTNING:"))
            .unwrap_or(raw.trim())
            .trim();
        is_bolt11_string(stripped).then(|| stripped.to_string())
    };
    if let Some(ref req) = order.payment_request
        && let Some(b11) = clean_bolt11(req)
    {
        return Some(b11);
    }
    for opt in &order.payment_options {
        if let Some(b11) = clean_bolt11(&opt.reference) {
            return Some(b11);
        }
        if let Some(ref detail) = opt.detail
            && let Some(b11) = clean_bolt11(detail)
        {
            return Some(b11);
        }
    }
    None
}

/// Verify an incoming NWC `LookupInvoiceResponse` for seller settlement of `expected_hash_hex`,
/// `expected_msats`, and a fresh settlement timestamp `settled_at >= min_settled_at`.
pub(super) fn is_settled_incoming_nwc_lookup(
    resp: &nostr::nips::nip47::LookupInvoiceResponse,
    expected_hash_hex: &str,
    expected_msats: u64,
    min_settled_at: u64,
) -> bool {
    use nostr::nips::nip47::{TransactionState, TransactionType};
    if let Some(tx_type) = resp.transaction_type
        && tx_type != TransactionType::Incoming
    {
        return false;
    }
    if !resp.payment_hash.trim().eq_ignore_ascii_case(expected_hash_hex) {
        return false;
    }
    if resp.amount < expected_msats {
        return false;
    }
    if !resp
        .settled_at
        .is_some_and(|t| t.as_secs() > 0 && t.as_secs() >= min_settled_at)
    {
        return false;
    }
    match resp.state {
        Some(TransactionState::Settled) | None => true,
        Some(
            TransactionState::Pending
            | TransactionState::Failed
            | TransactionState::Expired
            | TransactionState::Accepted,
        ) => false,
    }
}

/// Cryptographically / economically verify an incoming buyer payment proof across
/// Cashu, Scruple eCash, Scruple L1, BCH L1 (SPV + DSProof), and Lightning (preimage + NWC lookup).
pub(super) async fn verify_incoming_seller_payment(
    order: &ShopOrder,
    method: Option<&str>,
    proof: &str,
) -> bool {
    // Never claim/redeem bearer tokens or confirm payment on an already-Cancelled order!
    if order.status == OrderStatus::Cancelled {
        log::warn!(
            "Refusing to verify/claim payment proof on cancelled seller order {}",
            order.order_id
        );
        return false;
    }
    // Fail closed: never auto-confirm an order whose authoritative seller total could not be
    // verified against the merchant's catalog/FX/shipping rules.
    if order.price_unverified {
        log::warn!(
            "Skipping auto-verification for seller order {}: authoritative total is unverified",
            order.order_id
        );
        return false;
    }

    let order_key = composite_order_key_for_order(order);
    let norm_method = method.map(canonical_payment_medium);
    let trimmed = proof.trim();
    if trimmed.is_empty() {
        return false;
    }

    // Hosted ScruplePay settlement references (`scruplepay_settled:<invoice_id>[:<request_id>]`)
    // are settled directly into the merchant's ScruplePay store; NEVER attempt to redeem or
    // swap them locally as raw `scashA...` bearer tokens.
    if is_valid_scruplepay_settled_proof(trimmed) {
        log::info!(
            "Seller order {} received hosted ScruplePay settlement reference {} (settled on merchant ScruplePay store; skipping local token claim)",
            order.order_id,
            trimmed
        );
        return false;
    }

    // Reject cross-asset payment rail claims before attempting any wallet verification.
    if let Some(ref m) = norm_method {
        if order.is_scruple()
            && !matches!(m.as_str(), "scruple" | "scruple_ecash" | "scruple_onchain")
        {
            log::warn!(
                "Rejected mismatched rail '{}' on Scruple seller order {}",
                m,
                order.order_id
            );
            return false;
        }
        if order.is_bch() && m != "bch" {
            log::warn!(
                "Rejected mismatched rail '{}' on BCH seller order {}",
                m,
                order.order_id
            );
            return false;
        }
        if !order.is_scruple()
            && !order.is_bch()
            && matches!(
                m.as_str(),
                "scruple" | "scruple_ecash" | "scruple_onchain" | "bch"
            )
        {
            log::warn!(
                "Rejected mismatched rail '{}' on BTC seller order {}",
                m,
                order.order_id
            );
            return false;
        }
    }

    // Non-verifiable manual sentinels (except Lightning settlement sentinels checked via NWC below).
    if trimmed == "manual_bch_payment" || trimmed == "manual_scruple_payment" {
        return false;
    }

    // 1. Direct Cashu ecash token — enforce trusted mint, sat unit, sufficient amount,
    // and scoped anti-replay BEFORE swapping/claiming.
    if trimmed.starts_with("cashu") {
        #[cfg(feature = "cashu")]
        {
            if order.is_scruple() || order.is_bch() || order.amount_sats == 0 {
                return false;
            }
            use bitcoin_hashes::sha256::Hash as Sha256;
            let token_fp = format!("cashu:{}", Sha256::hash(trimmed.as_bytes()));
            if is_proof_consumed_by_other_scoped_order(&token_fp, order).await {
                log::warn!(
                    "Rejected replayed Cashu proof on seller order {}",
                    order.order_id
                );
                return false;
            }
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            match port
                .validate_and_claim_seller_cashu_token(trimmed.to_string(), order.amount_sats)
                .await
            {
                Ok(received_sats) if received_sats >= order.amount_sats => {
                    record_consumed_proof_for_order(&token_fp, &order_key).await;
                    return true;
                }
                Ok(received_sats) => {
                    log::warn!(
                        "Seller Cashu proof for order {} underpaid: received {} < expected {} sats",
                        order.order_id,
                        received_sats,
                        order.amount_sats
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Cashu proof verification failed for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "cashu"))]
        {
            return false;
        }
    }

    // 2. Scruple eCash token (`scashA...`)
    if trimmed.starts_with("scashA") {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            // Cross-order anti-replay against durable verified proofs AND verified SELLER_ORDERS
            // (never unverified buyer claims, preventing attacker tx/token DoS pollution).
            let candidate_nfs = port.extract_scruple_token_nullifiers_offline(trimmed);
            if candidate_nfs.is_empty() {
                log::warn!(
                    "Rejected malformed Scruple eCash token (no extractable nullifiers) on seller order {}",
                    order.order_id
                );
                return false;
            }
            let unique_nfs: std::collections::HashSet<&str> =
                candidate_nfs.iter().map(String::as_str).collect();
            if unique_nfs.len() != candidate_nfs.len() {
                log::warn!(
                    "Rejected Scruple eCash token with duplicate internal nullifiers on seller order {}",
                    order.order_id
                );
                return false;
            }
            for nf in &candidate_nfs {
                if is_proof_consumed_by_other_scoped_order(&format!("xsl_nf:{nf}"), order).await {
                    log::warn!(
                        "Rejected replayed Scruple eCash nullifier on seller order {}",
                        order.order_id
                    );
                    return false;
                }
            }
            let mut excluded_nullifiers: Vec<String> = Vec::new();
            if dioxus::core::Runtime::try_current().is_some() {
                for other in SELLER_ORDERS.peek().iter() {
                    if composite_order_key_for_order(other) == order_key
                        || other.payment_verified_at.is_none()
                    {
                        continue;
                    }
                    if let Some(ref other_proof) = other.payment_proof {
                        let other_trimmed = other_proof.trim();
                        if other_trimmed == trimmed {
                            log::warn!(
                                "Rejected replayed Scruple eCash token on seller order {}",
                                order.order_id
                            );
                            return false;
                        }
                        if other_trimmed.starts_with("scashA") {
                            excluded_nullifiers.extend(
                                port.extract_scruple_token_nullifiers_offline(other_trimmed),
                            );
                        }
                    }
                }
            }
            let accepted_feds: Vec<String> = order
                .scruple_ecash_option()
                .map(|(fid, _)| vec![fid])
                .unwrap_or_default();
            match port
                .receive_scruple_ecash_for_settlement(
                    trimmed.to_string(),
                    expected_grains,
                    accepted_feds,
                    excluded_nullifiers,
                )
                .await
            {
                Ok(_) => {
                    for nf in &candidate_nfs {
                        record_consumed_proof_for_order(&format!("xsl_nf:{nf}"), &order_key).await;
                    }
                    return true;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Scruple eCash verification failed for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "scruple"))]
        {
            return false;
        }
    }

    // 3. Scruple L1 on-chain TXID
    let is_scruple_l1 = order.is_scruple()
        || matches!(norm_method.as_deref(), Some("scruple_onchain") | Some("scruple"));
    if is_scruple_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            let norm_txid = trimmed.to_ascii_lowercase();
            let fp = format!("xsl_l1:{norm_txid}");
            if is_proof_consumed_by_other_scoped_order(&fp, order).await {
                log::warn!(
                    "Rejected replayed Scruple L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let excluded_txids: Vec<String> = if dioxus::core::Runtime::try_current().is_some() {
                SELLER_ORDERS
                    .peek()
                    .iter()
                    .filter(|o| {
                        composite_order_key_for_order(o) != order_key
                            && o.payment_verified_at.is_some()
                    })
                    .filter_map(|o| o.payment_proof.clone())
                    .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
                    .collect()
            } else {
                Vec::new()
            };
            if excluded_txids.iter().any(|p| p.eq_ignore_ascii_case(trimmed)) {
                log::warn!(
                    "Rejected replayed Scruple L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let expected_addr = order.scruple_l1_option().or_else(|| {
                order.payment_request.clone().filter(|a| {
                    nostrblue_protocol::scruple_tips::parse_scruple_l1_address(a).is_ok()
                })
            });
            let Some(addr) = expected_addr else {
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            let min_ts = i64::try_from(order.created_at.saturating_sub(300)).ok();
            match port
                .verify_scruple_l1_payment(
                    trimmed.to_string(),
                    addr,
                    expected_grains,
                    min_ts,
                    excluded_txids,
                )
                .await
            {
                Ok(Some((paid, true))) if paid >= expected_grains => {
                    record_consumed_proof_for_order(&fp, &order_key).await;
                    return true;
                }
                Ok(other) => {
                    log::info!(
                        "Seller Scruple L1 tx {} for order {} not yet confirmed: {:?}",
                        trimmed,
                        order.order_id,
                        other
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Scruple L1 verification error for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "scruple"))]
        {
            return false;
        }
    }

    // 4. Bitcoin Cash L1 on-chain TXID
    let is_bch_l1 = order.is_bch() || matches!(norm_method.as_deref(), Some("bch"));
    if is_bch_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "bch")]
        {
            let Some(expected_bch_sats) = order.amount_bch_sats.filter(|&s| s > 0) else {
                return false;
            };
            let norm_txid = trimmed.to_ascii_lowercase();
            let fp = format!("bch:{norm_txid}");
            if is_proof_consumed_by_other_scoped_order(&fp, order).await {
                log::warn!(
                    "Rejected replayed BCH L1 txid {} on seller order {} (durable anti-replay)",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let already_used = dioxus::core::Runtime::try_current().is_some()
                && SELLER_ORDERS.peek().iter().any(|o| {
                    composite_order_key_for_order(o) != order_key
                        && o.payment_verified_at.is_some()
                        && o.payment_proof
                            .as_deref()
                            .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
                });
            if already_used {
                log::warn!(
                    "Rejected replayed BCH L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let Some(order_bch_addr) = order.bch_onchain_option() else {
                log::info!(
                    "Seller BCH L1 tx {} for order {} requires manual merchant verification (no order-unique HD address issued)",
                    trimmed,
                    order.order_id
                );
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            let min_ts = Some(order.created_at.saturating_sub(300));
            match port
                .verify_bch_payment(
                    trimmed.to_string(),
                    vec![order_bch_addr],
                    expected_bch_sats,
                    min_ts,
                    true,
                )
                .await
            {
                Ok(v) if v.confirmed && !v.spv_merkle_verified => {
                    log::warn!(
                        "Rejected seller BCH L1 tx {} for order {}: confirmed without verified SPV Merkle proof",
                        trimmed,
                        order.order_id
                    );
                    return false;
                }
                Ok(v)
                    if v.confirmed
                        && v.spv_merkle_verified
                        && !v.double_spend_detected
                        && v.paid_sats >= expected_bch_sats =>
                {
                    record_consumed_proof_for_order(&fp, &order_key).await;
                    return true;
                }
                Ok(v) => {
                    log::info!(
                        "Seller BCH L1 tx {} for order {} not auto-confirmed (paid={}, conf={}, spv={}, dsproof={})",
                        trimmed,
                        order.order_id,
                        v.paid_sats,
                        v.confirmations,
                        v.spv_merkle_verified,
                        v.double_spend_detected
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller BCH L1 verification error for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "bch"))]
        {
            return false;
        }
    }

    // 5. Lightning verification:
    //    - 64-hex preimage matching issued BOLT11 invoice payment_hash (with NWC cross-check)
    //    - Settlement sentinels (`nwc_settled:<hash>`, `spark_settled:<hash>`, `manual_settled:<hash>`,
    //      `manual_payment`) verified directly against connected merchant NWC via `lookup_invoice`.
    if !order.is_scruple()
        && !order.is_bch()
        && order.amount_sats > 0
        && let Some(bolt11) = resolve_issued_order_bolt11(order)
        && let Ok(invoice) = bolt11.parse::<lightning_invoice::Bolt11Invoice>()
        && let Some(inv_msats) = invoice.amount_milli_satoshis()
        && let Some(expected_msats) = order.amount_sats.checked_mul(1_000)
        && inv_msats >= expected_msats
    {
        let hash_bytes: &[u8] = invoice.payment_hash().as_ref();
        let invoice_hash_hex = hex::encode(hash_bytes);
        let nwc_ready = dioxus::core::Runtime::try_current().is_some()
            && crate::stores::nwc_store::is_connected();

        // 5a. Explicit preimage check
        if trimmed.len() == 64
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(preimage_bytes) = hex::decode(trimmed)
        {
            use bitcoin_hashes::sha256::Hash as Sha256;
            let computed_hash = Sha256::hash(&preimage_bytes);
            let computed_bytes: &[u8] = computed_hash.as_ref();
            let invoice_bytes: &[u8] = invoice.payment_hash().as_ref();
            if computed_bytes == invoice_bytes {
                // If merchant NWC is connected, reject invoices NWC explicitly reports as
                // outgoing or failed/expired.
                if nwc_ready
                    && let Ok(resp) = crate::stores::nwc_store::lookup_invoice(
                        Some(bolt11.clone()),
                        Some(invoice_hash_hex.clone()),
                    )
                    .await
                    && (matches!(
                        resp.transaction_type,
                        Some(nostr::nips::nip47::TransactionType::Outgoing)
                    ) || matches!(
                        resp.state,
                        Some(
                            nostr::nips::nip47::TransactionState::Failed
                                | nostr::nips::nip47::TransactionState::Expired
                        )
                    ))
                {
                    log::warn!(
                        "Rejected Lightning preimage on seller order {}: NWC reports failed/expired/outgoing",
                        order.order_id
                    );
                    return false;
                }
                let fp = format!("ln:{invoice_hash_hex}");
                if is_proof_consumed_by_other_scoped_order(&fp, order).await {
                    log::warn!(
                        "Rejected replayed Lightning preimage on seller order {}",
                        order.order_id
                    );
                    return false;
                }
                record_consumed_proof_for_order(&fp, &order_key).await;
                return true;
            }
        }

        // 5b. NWC `lookup_invoice` settlement verification for settlement sentinels
        let sentinel_hash = trimmed
            .strip_prefix("nwc_settled:")
            .or_else(|| trimmed.strip_prefix("spark_settled:"))
            .or_else(|| trimmed.strip_prefix("manual_settled:"));
        let is_ln_sentinel = sentinel_hash.is_some() || trimmed == "manual_payment";
        if is_ln_sentinel && nwc_ready {
            if let Some(h) = sentinel_hash
                && !h.trim().eq_ignore_ascii_case(&invoice_hash_hex)
            {
                log::warn!(
                    "Seller order {} Lightning settlement hash '{}' does not match issued invoice '{}'",
                    order.order_id,
                    h,
                    invoice_hash_hex
                );
                return false;
            }
            match crate::stores::nwc_store::lookup_invoice(
                Some(bolt11),
                Some(invoice_hash_hex.clone()),
            )
            .await
            {
                Ok(resp)
                    if is_settled_incoming_nwc_lookup(
                        &resp,
                        &invoice_hash_hex,
                        expected_msats,
                        order.created_at.saturating_sub(300),
                    ) =>
                {
                    let fp = format!("ln:{invoice_hash_hex}");
                    if is_proof_consumed_by_other_scoped_order(&fp, order).await {
                        log::warn!(
                            "Rejected replayed NWC invoice settlement on seller order {}",
                            order.order_id
                        );
                        return false;
                    }
                    record_consumed_proof_for_order(&fp, &order_key).await;
                    return true;
                }
                Ok(resp) => {
                    log::info!(
                        "Seller order {} NWC lookup_invoice not settled yet (state={:?}, amount={})",
                        order.order_id,
                        resp.state,
                        resp.amount
                    );
                    return false;
                }
                Err(e) => {
                    log::debug!(
                        "Seller order {} NWC lookup_invoice error: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
    }

    false
}

/// Derive canonical durable `consumed_proofs` anti-replay fingerprints for a seller-verified
/// payment proof across all supported payment rails (Cashu, Scruple eCash/L1/ScruplePay,
/// BCH L1, Bitcoin L1, Lightning preimage/settlement sentinel/issued invoice hash — `P2-26`).
///
/// Matches the exact fingerprint keys recorded by automated `verify_incoming_seller_payment`
/// so manual and automated verification share one unified anti-replay namespace.
pub(super) fn proof_anti_replay_fingerprints(order: &ShopOrder, proof: &str) -> Vec<String> {
    use bitcoin_hashes::sha256::Hash as Sha256;

    let trimmed = proof.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let norm_method = order
        .payment_method
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase());

    if trimmed == "manual_payment"
        || trimmed == "manual_scruple_payment"
        || trimmed == "manual_bch_payment"
    {
        if !order.is_scruple()
            && !order.is_bch()
            && let Some(bolt11) = resolve_issued_order_bolt11(order)
            && let Ok(invoice) = bolt11.parse::<lightning_invoice::Bolt11Invoice>()
        {
            let hash_bytes: &[u8] = invoice.payment_hash().as_ref();
            return vec![format!("ln:{}", hex::encode(hash_bytes))];
        }
        return Vec::new();
    }

    if trimmed.starts_with("cashu") {
        return vec![format!("cashu:{}", Sha256::hash(trimmed.as_bytes()))];
    }

    if trimmed.starts_with("scashA") {
        #[cfg(feature = "scruple")]
        if let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() {
            let nfs = port.extract_scruple_token_nullifiers_offline(trimmed);
            if !nfs.is_empty() {
                return nfs.into_iter().map(|nf| format!("xsl_nf:{nf}")).collect();
            }
        }
        return vec![format!("xsl_tok:{}", Sha256::hash(trimmed.as_bytes()))];
    }

    if is_valid_scruplepay_settled_proof(trimmed) {
        return vec![format!("xsl_sp:{}", trimmed.to_ascii_lowercase())];
    }

    if let Some(sentinel_hash) = trimmed
        .strip_prefix("nwc_settled:")
        .or_else(|| trimmed.strip_prefix("spark_settled:"))
        .or_else(|| trimmed.strip_prefix("manual_settled:"))
    {
        let h = sentinel_hash.trim().to_ascii_lowercase();
        if !h.is_empty() {
            return vec![format!("ln:{h}")];
        }
    }

    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let lower = trimmed.to_ascii_lowercase();
        if order.is_scruple()
            || matches!(norm_method.as_deref(), Some("scruple_onchain") | Some("scruple"))
        {
            return vec![format!("xsl_l1:{lower}")];
        }
        if order.is_bch()
            || matches!(
                norm_method.as_deref(),
                Some("bch") | Some("bch_onchain") | Some("bitcoincash")
            )
        {
            return vec![format!("bch:{lower}")];
        }
        if matches!(
            norm_method.as_deref(),
            Some("bitcoin") | Some("btc") | Some("onchain")
        ) {
            return vec![format!("btc:{lower}")];
        }
        if let Ok(preimage_bytes) = hex::decode(&lower) {
            let computed = Sha256::hash(&preimage_bytes);
            let computed_bytes: &[u8] = computed.as_ref();
            return vec![format!("ln:{}", hex::encode(computed_bytes))];
        }
        return vec![format!("ln:{lower}")];
    }

    vec![format!("proof:{}", Sha256::hash(trimmed.as_bytes()))]
}

/// Validate payment proof format based on payment method.
pub(super) fn validate_payment_proof(payment_method: &str, payment_proof: &str) -> Result<()> {
    if payment_proof.trim().is_empty() {
        return Err("Payment proof is required".to_string());
    }
    match payment_method.trim().to_ascii_lowercase().as_str() {
        "lightning" => {
            for preimage in payment_proof.split(',') {
                let trimmed = preimage.trim();
                if trimmed == "manual_payment" {
                    continue;
                }
                if let Some(hash) = trimmed
                    .strip_prefix("nwc_settled:")
                    .or_else(|| trimmed.strip_prefix("spark_settled:"))
                    .or_else(|| trimmed.strip_prefix("manual_settled:"))
                {
                    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Err(
                            "Invalid settlement reference: expected 64 hex chars after prefix"
                                .to_string(),
                        );
                    }
                    continue;
                }
                if trimmed.len() != 64 {
                    return Err(format!(
                        "Invalid Lightning preimage length: expected 64 hex chars, got {}",
                        trimmed.len(),
                    ));
                }
                if !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("Invalid Lightning preimage: must be hexadecimal".to_string());
                }
            }
        }
        "cashu" | "ecash" => {
            if !payment_proof.trim().starts_with("cashu") {
                return Err("Invalid Cashu token format: must start with 'cashu'".to_string());
            }
        }
        "bitcoin" => {
            let trimmed = payment_proof.trim();
            if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("Invalid Bitcoin txid: expected 64 hex chars".to_string());
            }
        }
        "scruple_ecash" => {
            for token in payment_proof.split(',') {
                let trimmed = token.trim();
                if trimmed == "manual_payment"
                    || trimmed == "manual_scruple_payment"
                    || is_valid_scruplepay_settled_proof(trimmed)
                {
                    continue;
                }
                if trimmed.starts_with("scruplepay_settled:") {
                    return Err(
                        "Invalid ScruplePay settlement reference: expected scruplepay_settled:<invoice_id>[:<request_id>]"
                            .to_string(),
                    );
                }
                if !trimmed.starts_with("scashA") {
                    return Err(
                        "Invalid Scruple eCash token format: must start with 'scashA' or 'scruplepay_settled:'"
                            .to_string(),
                    );
                }
                nostrblue_protocol::scruple_tips::decode_scash_token_offline(trimmed)
                    .map_err(|e| format!("Invalid Scruple eCash token: {e}"))?;
            }
        }
        "scruple_onchain" => {
            for txid in payment_proof.split(',') {
                let trimmed = txid.trim();
                if trimmed == "manual_payment"
                    || trimmed == "manual_scruple_payment"
                    || is_valid_scruplepay_settled_proof(trimmed)
                {
                    continue;
                }
                if trimmed.starts_with("scruplepay_settled:") {
                    return Err(
                        "Invalid ScruplePay settlement reference: expected scruplepay_settled:<invoice_id>[:<request_id>]"
                            .to_string(),
                    );
                }
                if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Scruple L1 txid: expected 64 hexadecimal characters or 'scruplepay_settled:<invoice_id>'"
                            .to_string(),
                    );
                }
            }
        }
        "bch_onchain" | "bch" | "bitcoincash" => {
            for txid in payment_proof.split(',') {
                let trimmed = txid.trim();
                if trimmed == "manual_payment" || trimmed == "manual_bch_payment" {
                    continue;
                }
                if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Bitcoin Cash txid: expected 64 hexadecimal characters".to_string(),
                    );
                }
            }
        }
        "scruple" => {
            for part in payment_proof.split(',') {
                let trimmed = part.trim();
                if trimmed == "manual_payment"
                    || trimmed == "manual_scruple_payment"
                    || is_valid_scruplepay_settled_proof(trimmed)
                {
                    continue;
                }
                if trimmed.starts_with("scruplepay_settled:") {
                    return Err(
                        "Invalid ScruplePay settlement reference: expected scruplepay_settled:<invoice_id>[:<request_id>]"
                            .to_string(),
                    );
                }
                if trimmed.starts_with("scashA") {
                    nostrblue_protocol::scruple_tips::decode_scash_token_offline(trimmed)
                        .map_err(|e| format!("Invalid Scruple eCash token: {e}"))?;
                } else if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Scruple proof: expected scashA token, 64-hex L1 txid, or scruplepay_settled reference"
                            .to_string(),
                    );
                }
            }
        }
        _ => {
            log::warn!(
                "Unknown payment method '{}', skipping proof validation",
                payment_method
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod merchant_check_tests {
    use super::*;

    const MERCHANT: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    #[test]
    fn only_the_order_merchant_may_send_merchant_side_updates() {
        assert!(sender_is_merchant(MERCHANT, Some(MERCHANT)));
        assert!(sender_is_merchant(MERCHANT, Some(&MERCHANT.to_uppercase())));
        assert!(!sender_is_merchant(MERCHANT, Some(&"00".repeat(32))));
        assert!(!sender_is_merchant(MERCHANT, None));
        assert!(!sender_is_merchant("", Some(MERCHANT)));
    }

    #[test]
    fn order_chat_and_reopen_tags_round_trip() {
        let chat = OrderMessageContent::new_chat_message("ord-1", "See you at booth 3", false);
        let tags = build_order_message_tags(&chat);
        assert!(tags
            .iter()
            .any(|t| t.kind() == "type" && t.content() == Some("message")));
        assert!(!tags
            .iter()
            .any(|t| t.kind() == "type" && t.content() == Some("5")));
        assert!(!tags
            .iter()
            .any(|t| t.kind() == nostrblue_protocol::nip99_commerce::WIRE_TAG_COMMERCE_EXT));

        let real_cancel_id = "ab".repeat(32);
        let reopen = OrderMessageContent::new_reopen_status(
            "ord-1",
            "processing",
            &real_cancel_id,
            None,
        );
        let rtags = build_order_message_tags(&reopen);
        assert!(rtags
            .iter()
            .any(|t| t.kind() == "reopens" && t.content() == Some(real_cancel_id.as_str())));

        // Synthetic non-64-hex reopens IDs are NOT emitted on wire tags
        let bad_reopen = OrderMessageContent::new_reopen_status(
            "ord-1",
            "processing",
            "cancel:ord-1",
            None,
        );
        let bad_rtags = build_order_message_tags(&bad_reopen);
        assert!(!bad_rtags.iter().any(|t| t.kind() == "reopens"));
    }

    #[test]
    fn validate_payment_proof_accepts_checkout_and_scruplepay_settlement_sentinels() {
        let hash = "ab".repeat(32);
        assert!(validate_payment_proof("lightning", &format!("spark_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", &format!("manual_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", &format!("nwc_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", "manual_payment").is_ok());
        assert!(validate_payment_proof("lightning", "spark_settled:short").is_err());
        assert!(validate_payment_proof("bch_onchain", "manual_bch_payment").is_ok());
        assert!(validate_payment_proof("scruple_onchain", "manual_scruple_payment").is_ok());
        assert!(validate_payment_proof("ecash", "cashuBtesttoken").is_ok());

        // P1-27: ScruplePay 1-tap eCash and SSE on-chain settlement proofs
        assert!(
            validate_payment_proof("scruple_ecash", "scruplepay_settled:inv_123:req_456").is_ok()
        );
        assert!(validate_payment_proof("scruple_ecash", "scruplepay_settled:inv-123").is_ok());
        assert!(validate_payment_proof("scruple_onchain", "scruplepay_settled:inv_999").is_ok());
        assert!(validate_payment_proof("scruple", "scruplepay_settled:inv_999:req_1").is_ok());
        assert!(validate_payment_proof("scruple_ecash", "scruplepay_settled:").is_err());
        assert!(validate_payment_proof("scruple_ecash", "scruplepay_settled:inv:bad:extra").is_err());
        assert!(validate_payment_proof("scruple_onchain", "scruplepay_settled:bad space").is_err());
    }

    #[test]
    fn type2_payment_tags_are_strictly_3_elements_with_mandatory_amount_and_canonical_medium() {
        let pr = OrderMessageContent::new_payment_request_with_amount(
            "ord-42",
            "cashu",
            "creqAexamplemintrequest",
            Some("sat"),
            Some(25_000),
        );
        let tags = build_order_message_tags(&pr);
        let pay_tag = tags
            .iter()
            .find(|t| t.kind() == "payment")
            .expect("payment tag present");
        assert_eq!(
            pay_tag.as_slice(),
            &["payment", "ecash", "creqAexamplemintrequest"]
        );
        let amt_tag = tags
            .iter()
            .find(|t| t.kind() == "amount")
            .expect("mandatory amount tag on Type-2");
        assert_eq!(amt_tag.as_slice(), &["amount", "25000"]);

        // Placeholder reference MUST NOT be emitted as a Type-2 payment tag
        let bad_pr = OrderMessageContent::new_payment("ord-42", "lightning", "lightning");
        let bad_tags = build_order_message_tags(&bad_pr);
        assert!(!bad_tags.iter().any(|t| t.kind() == "payment"));

        // Scruple Type-2 options emit explicit ["currency", "grains"] + 3-element payment tags
        let xsl_pr = OrderMessageContent::new_payment_options(
            "ord-43",
            vec![
                OrderPaymentOption {
                    medium: "scruple".into(),
                    reference: "ecash".into(),
                    detail: Some("fed123:02abcd".into()),
                },
                OrderPaymentOption {
                    medium: "scruple".into(),
                    reference: "onchain".into(),
                    detail: Some("xsl1qqqqqqqqqqqqqqqqqqqqqqqq".into()),
                },
            ],
            Some("grains"),
            Some(500_000),
        );
        let xsl_tags = build_order_message_tags(&xsl_pr);
        assert!(xsl_tags
            .iter()
            .any(|t| t.as_slice() == ["amount", "500000"]));
        assert!(xsl_tags
            .iter()
            .any(|t| t.as_slice() == ["currency", "grains"]));
        let pay_slices: Vec<&[String]> = xsl_tags
            .iter()
            .filter(|t| t.kind() == "payment")
            .map(|t| t.as_slice())
            .collect();
        assert_eq!(pay_slices.len(), 2);
        assert_eq!(pay_slices[0], &["payment", "scruple_ecash", "fed123:02abcd"]);
        assert_eq!(
            pay_slices[1],
            &["payment", "scruple_onchain", "xsl1qqqqqqqqqqqqqqqqqqqqqqqq"]
        );
    }

    #[test]
    fn shipping_tag_canonicalizes_legacy_naddr_to_30406_coord() {
        let pk = nostr::key::PublicKey::from_hex(MERCHANT).unwrap();
        let coord = nostr::nips::nip01::Coordinate::new(Kind::Custom(30406), pk)
            .identifier("Express-EU");
        let naddr = nostr::nips::nip19::Nip19Coordinate::new(coord, Vec::new())
            .to_bech32()
            .unwrap();
        let expected = format!("30406:{MERCHANT}:Express-EU");

        let order = OrderMessageContent::new_order(
            "ord-ship-1",
            vec![OrderItem {
                product_coordinate: format!("30402:{MERCHANT}:item-1"),
                quantity: 1,
            }],
            None,
            10_000,
            Some(naddr),
        );
        let tags = build_order_message_tags(&order);
        let ship_tag = tags
            .iter()
            .find(|t| t.kind() == "shipping")
            .expect("shipping tag emitted");
        assert_eq!(ship_tag.as_slice(), &["shipping", expected.as_str()]);
    }

    #[test]
    fn download_and_tracking_urls_reject_unsafe_schemes_on_build_and_parse() {
        use nostr::event::{Kind, Tag, UnsignedEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        // Unsafe javascript:, http://, loopback/private IPs, and lightning: schemes stripped on build
        let bad_digital = OrderMessageContent::new_digital_delivery(
            "ord-dl",
            Some("javascript:alert(1)".into()),
            Some("LIC-1".into()),
            None,
            None,
        );
        assert!(bad_digital.payload.get("download_url").is_none());
        for bad_url in [
            "http://files.example.com/ebook.pdf",
            "https://127.0.0.1/ebook.pdf",
            "https://10.0.0.1/ebook.pdf",
            "https://169.254.169.254/latest",
            "https://user:pass@files.example.com/ebook.pdf",
        ] {
            let rej = OrderMessageContent::new_digital_delivery(
                "ord-dl",
                Some(bad_url.into()),
                Some("LIC-1".into()),
                None,
                None,
            );
            assert!(
                rej.payload.get("download_url").is_none(),
                "expected '{bad_url}' to be rejected"
            );
        }
        // Valid public https:// delivery formats URL, license key, and SHA-256 into Type-4 rumor.content
        let good_digital = OrderMessageContent::new_digital_delivery(
            "ord-dl",
            Some("https://files.example.com/ebook.pdf".into()),
            Some("LIC-ABCD-1234".into()),
            Some("ab".repeat(32)),
            Some("Thanks for your order!".into()),
        );
        let (dl_tags, dl_content) = build_order_message_wire_parts(&good_digital);
        assert!(dl_tags.iter().any(|t| t.as_slice() == ["download", "https://files.example.com/ebook.pdf"]));
        assert!(dl_tags.iter().any(|t| t.as_slice() == ["license", "LIC-ABCD-1234"]));
        assert!(dl_content.contains("Thanks for your order!"));
        assert!(dl_content.contains("Download: https://files.example.com/ebook.pdf"));
        assert!(dl_content.contains("License: LIC-ABCD-1234"));
        assert!(dl_content.contains(&format!("SHA-256: {}", "ab".repeat(32))));
        let bad_ship = OrderMessageContent::new_shipping_with_tracking_url(
            "ord-dl",
            "shipped",
            "UPS",
            "1Z999",
            Some("lightning:lnbc100n1p".into()),
        );
        assert!(bad_ship.payload.get("tracking_url").is_none());
        let good_ship = OrderMessageContent::new_shipping_with_tracking_url(
            "ord-dl",
            "shipped",
            "UPS",
            "1Z999",
            Some("https://ups.example/track/1Z999".into()),
        );
        assert_eq!(
            good_ship.payload.get("tracking_url").and_then(|v| v.as_str()),
            Some("https://ups.example/track/1Z999")
        );

        // Unsafe schemes stripped on inbound rumor parse too
        let keys = Keys::generate();
        let rumor = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from(1_700_000_000),
            Kind::Custom(16),
            vec![
                Tag::custom("type", vec!["4".to_string()]),
                Tag::custom("order", vec!["ord-dl".to_string()]),
                Tag::custom("download", vec!["data:text/html,evil".to_string()]),
                Tag::custom("tracking_url", vec!["bitcoin:bc1qtest".to_string()]),
            ],
            r#"{"downloadUrl":"javascript:alert(1)","trackingUrl":"file:///etc/passwd","carrier":"DHL"}"#,
        );
        let parsed = parse_order_message_from_rumor(&rumor).expect("parses shipping rumor");
        assert!(parsed.payload.get("download_url").is_none());
        assert!(parsed.payload.get("tracking_url").is_none());
    }

    #[test]
    fn commerce_ext_tag_rejected_on_chat_and_mismatched_order() {
        use nostr::event::{Kind, Tag, UnsignedEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;
        use nostrblue_protocol::nip99_commerce::WIRE_TAG_COMMERCE_EXT;

        let keys = Keys::generate();
        let bad_chat_ext = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from(1_700_000_000),
            Kind::Custom(16),
            vec![
                Tag::custom("type", vec!["message".to_string()]),
                Tag::custom("order", vec!["ord-1".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    ["1", "order", r#"{"orderId":"ord-1"}"#],
                ),
            ],
            "hello",
        );
        assert!(parse_order_message_from_rumor(&bad_chat_ext).is_none());

        let bad_mismatch_ext = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from(1_700_000_000),
            Kind::Custom(16),
            vec![
                Tag::custom("type", vec!["3".to_string()]),
                Tag::custom("order", vec!["ord-1".to_string()]),
                Tag::custom("status", vec!["confirmed".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    [
                        "1",
                        "status",
                        r#"{"orderId":"ord-1","status":"cancelled"}"#,
                    ],
                ),
            ],
            "",
        );
        assert!(parse_order_message_from_rumor(&bad_mismatch_ext).is_none());
    }

    #[test]
    fn type2_recognizes_btc_onchain_lud16_lnurl_bolt12_and_rejects_wildcards_and_testnet() {
        use crate::services::payments::asset::PaymentAsset;

        assert!(looks_like_payment_request_reference(
            Some("bitcoin"),
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"
        ));
        assert!(looks_like_payment_request_reference(
            Some("bitcoin"),
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.001"
        ));
        assert!(looks_like_payment_request_reference(
            Some("lightning"),
            "merchant@example.com"
        ));
        assert!(looks_like_payment_request_reference(
            Some("lightning"),
            "lnurl1dp68gurn8ghj7mrww4exctnv9e3k7mf0d3h82unvwqhhwctvd"
        ));
        assert!(looks_like_payment_request_reference(
            Some("lightning"),
            "lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrcgqgn3qz"
        ));
        // Regtest / testnet BOLT11 are detected by `is_bolt11_string` (so validation rejects them)
        // and MUST NOT pass `looks_like_payment_request_reference` or BTC asset checks (`P0-20`).
        assert!(is_bolt11_string("lnbcrt100n1p0testinvoicevalue00000"));
        assert!(!looks_like_payment_request_reference(
            Some("lightning"),
            "lnbcrt100n1p0testinvoicevalue00000"
        ));
        assert!(!looks_like_payment_request_reference(
            Some("bitcoin"),
            "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
        ));
        assert!(!looks_like_payment_request_reference(
            Some("bitcoin"),
            "bitcoin:tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
        ));
        assert!(!looks_like_payment_request_reference(
            Some("lightning"),
            "lightning"
        ));
        // Blanket `https://` URLs MUST be rejected (`P0-20`)
        assert!(!looks_like_payment_request_reference(
            Some("lightning"),
            "https://evil.example.com/phish"
        ));
        assert!(!looks_like_payment_request_reference(
            None,
            "https://evil.example.com/pay"
        ));
        // Public ScruplePay checkout URL accepted ONLY for Scruple orders, NEVER for BTC/BCH (`P0-20`)
        let sp_url = "https://pay.example.com/i/inv_12345";
        assert!(validate_type2_payment_reference_for_asset(
            PaymentAsset::ScrupleGrains,
            Some("scruple"),
            sp_url
        )
        .is_ok());
        assert!(validate_type2_payment_reference_for_asset(
            PaymentAsset::BtcSats,
            Some("lightning"),
            sp_url
        )
        .is_err());
        assert!(validate_type2_payment_reference_for_asset(
            PaymentAsset::BchSats,
            Some("bch"),
            sp_url
        )
        .is_err());
        // Private-host ScruplePay URL MUST be rejected even on Scruple orders
        assert!(validate_type2_payment_reference_for_asset(
            PaymentAsset::ScrupleGrains,
            Some("scruple"),
            "https://127.0.0.1/i/inv_12345"
        )
        .is_err());

        // PaymentReceipt wire framing uses 4-element `["payment", medium, ref, proof]` (Kind-17),
        // distinct from Type-2 PaymentRequest's 3-element `["payment", medium, ref]` + `expiration`.
        let receipt_msg = OrderMessageContent {
            message_type: OrderMessageType::PaymentReceipt.as_str().to_string(),
            order_id: "ord-rcpt-1".into(),
            payload: serde_json::json!({
                "method": "lightning",
                "reference": "lnbc100n1pexample",
                "proof": "ab".repeat(32),
                "amount_sats": 10_000,
            }),
            timestamp: 1_700_000_000,
        };
        let rcpt_tags = build_order_message_tags(&receipt_msg);
        assert!(!rcpt_tags.iter().any(|t| t.kind() == "type"));
        assert!(!rcpt_tags.iter().any(|t| t.kind() == "expiration"));
        let pay_tag = rcpt_tags
            .iter()
            .find(|t| t.kind() == "payment")
            .expect("payment tag emitted");
        assert_eq!(pay_tag.as_slice().len(), 4);
        assert_eq!(pay_tag.as_slice()[1], "lightning");
        assert_eq!(pay_tag.as_slice()[2], "lnbc100n1pexample");
        assert_eq!(pay_tag.as_slice()[3], "ab".repeat(32));

        // Type-2 `expiration` tag round-trips through `parse_order_message_from_rumor`
        let mut pr = OrderMessageContent::new_payment_request_with_amount(
            "ord-exp-1",
            "bitcoin",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            Some("sat"),
            Some(10_000),
        );
        pr.payload
            .as_object_mut()
            .unwrap()
            .insert("expiration".into(), 1_700_003_600u64.into());
        let (pr_tags, pr_content) = build_order_message_wire_parts(&pr);
        let keys = Keys::generate();
        let pr_rumor = nostr::event::UnsignedEvent::new(
            keys.public_key(),
            nostr::types::Timestamp::from(1_700_000_000),
            Kind::Custom(16),
            pr_tags,
            pr_content,
        );
        let parsed_pr = parse_order_message_from_rumor(&pr_rumor).expect("parses pr");
        assert_eq!(
            parsed_pr.payload.get("expiration").and_then(|v| v.as_u64()),
            Some(1_700_003_600)
        );
    }

    #[test]
    fn nwc_lookup_helper_verifies_incoming_settled_amount_and_hash() {
        use nostr::nips::nip47::{LookupInvoiceResponse, TransactionState, TransactionType};
        use nostr::types::Timestamp;

        let hash = "cc".repeat(32);
        let base = LookupInvoiceResponse {
            transaction_type: Some(TransactionType::Incoming),
            state: Some(TransactionState::Settled),
            invoice: None,
            description: None,
            description_hash: None,
            preimage: None,
            payment_hash: hash.clone(),
            amount: 50_000,
            fees_paid: 0,
            created_at: Timestamp::from(1_700_000_000),
            expires_at: None,
            settled_at: Some(Timestamp::from(1_700_000_010)),
            metadata: None,
        };
        let min_settled = 1_700_000_000u64.saturating_sub(300);
        assert!(is_settled_incoming_nwc_lookup(&base, &hash, 50_000, min_settled));
        // Underpayment fails
        assert!(!is_settled_incoming_nwc_lookup(&base, &hash, 50_001, min_settled));
        // Wrong hash fails
        assert!(!is_settled_incoming_nwc_lookup(
            &base,
            &"dd".repeat(32),
            50_000,
            min_settled
        ));
        // Outgoing tx fails
        let mut outgoing = base.clone();
        outgoing.transaction_type = Some(TransactionType::Outgoing);
        assert!(!is_settled_incoming_nwc_lookup(&outgoing, &hash, 50_000, min_settled));
        // Stale settled_at older than min_settled_at window fails (P2-44)
        let mut stale = base.clone();
        stale.settled_at = Some(Timestamp::from(min_settled.saturating_sub(1)));
        assert!(!is_settled_incoming_nwc_lookup(&stale, &hash, 50_000, min_settled));
        // Missing settled_at fails even when state == Settled (P2-44)
        let mut missing_ts = base.clone();
        missing_ts.settled_at = None;
        assert!(!is_settled_incoming_nwc_lookup(&missing_ts, &hash, 50_000, min_settled));
        // Pending tx fails
        let mut pending = base;
        pending.state = Some(TransactionState::Pending);
        assert!(!is_settled_incoming_nwc_lookup(&pending, &hash, 50_000, min_settled));
    }

    #[test]
    fn authoritative_seller_total_enforces_exact_native_btc_and_weight_banded_policy() {
        use crate::services::payments::asset::PaymentAsset;
        use crate::utils::nip99::{ProductFormat, ProductPrice, ProductType, ProductVisibility, ShippingService};
        use nostrblue_protocol::nip99_commerce::{
            ProductShippingOptionRef, ShippingDestinationRule, ShippingPolicyTable,
            ShippingPricingRates, ShippingWeightBand, ShippingZoneTable, SHIPPING_POLICY_DTAG,
        };

        let third_party = "77".repeat(32);
        let tp_ship_coord = format!("30406:{third_party}:FedEx-Express");
        let policy_coord = format!("30406:{MERCHANT}:{SHIPPING_POLICY_DTAG}");

        let product = Product {
            d_tag: "CoffeeBag".into(),
            event_id: "11".repeat(32),
            pubkey: MERCHANT.into(),
            naddr: "naddr1test".into(),
            coordinate: format!("30402:{MERCHANT}:CoffeeBag"),
            created_at: 100,
            published_at: None,
            title: "Coffee Bag".into(),
            price: ProductPrice::new(20_000.0, "sats"),
            description: None,
            summary: None,
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            stock: Some(10),
            images: Vec::new(),
            specs: Vec::new(),
            categories: Vec::new(),
            shipping_options: vec![tp_ship_coord.clone()],
            shipping_option_refs: vec![ProductShippingOptionRef {
                coordinate: tp_ship_coord.clone(),
                d_tag: Some("FedEx-Express".into()),
                extra_cost: Some(1_500.0),
                extra_cost_malformed: false,
            }],
            shipping_adjustments: None,
            shipping_adjustments_malformed: false,
            price_evidence_malformed: false,
            collections: Vec::new(),
            parent_product: None,
            location: None,
            geohash: None,
            weight: Some((500.0, "g".into())),
            dimensions: None,
            condition: None,
            download_url: None,
            license_key: None,
            content_hash: None,
            file_size: None,
            file_type: None,
            status: None,
            content_warning: None,
        };

        let item = OrderItem {
            product_coordinate: product.coordinate.clone(),
            quantity: 2,
        };
        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            bch_usd: Some(500.0),
            fiat_usd_rates: std::collections::BTreeMap::from([("USD".into(), 1.0)]),
        };

        // 1. Omitted shipping_option on physical non-pickup order MUST fail closed.
        let ctx_no_ship = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: None,
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            event_evidence_verified: false,
            order_created_at: 1_700_000_000,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        assert!(matches!(
            evaluate_authoritative_seller_total(
                &ctx_no_ship,
                &[(item.clone(), product.clone())],
                None,
                &HashMap::new(),
                false,
                &rates,
            ),
            Err(SellerPriceError::Unresolved(_))
        ));

        // 2. Verified Event Market pickup on native-SAT item has ZERO 2% discount!
        let pickup = evaluate_authoritative_seller_total(
            &ctx_no_ship,
            &[(item.clone(), product.clone())],
            None,
            &HashMap::new(),
            true,
            &rates,
        )
        .expect("verified Event Market pickup succeeds");
        assert_eq!(pickup.total_minor, 40_000);
        assert_eq!(pickup.native_minor, 40_000);
        assert_eq!(pickup.fiat_converted_minor, 0);
        assert_eq!(pickup.min_acceptable_minor(), 40_000);

        // 3. Mixed native-SAT product (40_000 exact) + USD shipping policy ($10 = 10_000 sats, 2% floor = 9_800):
        //    Native BTC item STILL gets ZERO discount (min_acceptable = 40_000 + 9_800 = 49_800, NOT 49_000)!
        let policy = ShippingPolicyTable {
            version: 2,
            title: Some("Weight Policy".into()),
            currency: "USD".into(),
            origin_country: "US".into(),
            weight_allowance_grams: 0,
            handling_minor: 0,
            domestic: Some(ShippingZoneTable {
                free_shipping_threshold_minor: None,
                rules: vec![ShippingDestinationRule {
                    country: "US".into(),
                    subdivision: None,
                    postal_prefix: None,
                    bands: vec![ShippingWeightBand {
                        max_weight_grams: 2_000,
                        price_minor: 1_000, // $10.00 = 10_000 sats @ $100k/BTC
                    }],
                }],
            }),
            international: None,
        };
        let policy_opt = ShippingOption {
            d_tag: SHIPPING_POLICY_DTAG.into(),
            event_id: "22".repeat(32),
            pubkey: MERCHANT.into(),
            naddr: "naddr1pol".into(),
            coordinate: policy_coord.clone(),
            created_at: 100,
            title: "Weight Policy".into(),
            base_price: 0.0,
            currency: "USD".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            policy_table: Some(policy),
            ..Default::default()
        };
        assert_eq!(policy_opt.to_sats(), None);
        assert_eq!(policy_opt.to_bch_sats(), None);
        assert_eq!(policy_opt.to_grains(), None);

        let ctx_policy = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: Some(&policy_coord),
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: Some("shipping"),
            event_market_coord: None,
            event_occurrence_coord: None,
            event_evidence_verified: false,
            order_created_at: 1_700_000_000,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        let policy_breakdown = evaluate_authoritative_seller_total(
            &ctx_policy,
            &[(item.clone(), product.clone())],
            Some(&policy_opt),
            &HashMap::new(),
            false,
            &rates,
        )
        .expect("weight-banded policy evaluates exact band cost");
        assert_eq!(policy_breakdown.total_minor, 50_000);
        assert_eq!(policy_breakdown.native_minor, 40_000);
        assert_eq!(policy_breakdown.fiat_converted_minor, 10_000);
        assert_eq!(policy_breakdown.min_acceptable_minor(), 49_800);

        // 4. Third-party authored flat Kind-30406 referenced by product + per-item extra_cost (all native sats).
        let tp_opt = ShippingOption {
            d_tag: "FedEx-Express".into(),
            event_id: "33".repeat(32),
            pubkey: third_party,
            naddr: "naddr1tp".into(),
            coordinate: tp_ship_coord.clone(),
            created_at: 100,
            title: "FedEx Express".into(),
            base_price: 5_000.0,
            currency: "sats".into(),
            countries: vec!["US".into()],
            service: ShippingService::Express,
            carrier: Some("FedEx".into()),
            policy_table: None,
            ..Default::default()
        };
        let ctx_tp = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: Some(&tp_ship_coord),
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: Some("shipping"),
            event_market_coord: None,
            event_occurrence_coord: None,
            event_evidence_verified: false,
            order_created_at: 1_700_000_000,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        let tp_breakdown = evaluate_authoritative_seller_total(
            &ctx_tp,
            &[(item.clone(), product)],
            Some(&tp_opt),
            &HashMap::new(),
            false,
            &rates,
        )
        .expect("third-party referenced 30406 + extra_cost succeeds");
        assert_eq!(tp_breakdown.total_minor, 40_000 + 5_000 + (1_500 * 2));
        assert_eq!(tp_breakdown.min_acceptable_minor(), tp_breakdown.total_minor);
    }

    #[test]
    fn parse_string_typed_kind16_json_rumors_and_reject_conflicts() {
        use nostr::event::{Kind, Tag, UnsignedEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let keys = Keys::generate();
        let make_rumor = |content: &str, tags: Vec<Tag>| {
            UnsignedEvent::new(
                keys.public_key(),
                Timestamp::from(1_700_000_000),
                Kind::Custom(16),
                tags,
                content,
            )
        };
        // 1. payment_request JSON rumor carries invoice in content and flags kind="payment_request"
        let pr_rumor = make_rumor(
            r#"{"invoice":"lnbc100n1ptest00000000000","amountSats":10,"note":"Pay soon"}"#,
            vec![
                Tag::custom("type", vec!["payment_request".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_pr = parse_order_message_from_rumor(&pr_rumor).expect("payment_request parses");
        assert_eq!(parsed_pr.get_type(), Some(OrderMessageType::PaymentRequest));
        assert_eq!(
            parsed_pr.payload.get("kind").and_then(|v| v.as_str()),
            Some("payment_request")
        );
        assert_eq!(
            parsed_pr.payload.get("reference").and_then(|v| v.as_str()),
            Some("lnbc100n1ptest00000000000")
        );

        // 2. shipping_update without status tag defaults to "shipped" when carrier/tracking present
        let ship_rumor = make_rumor(
            r#"{"carrier":"USPS","trackingNumber":"9400111899","trackingUrl":"https://tools.usps.com/go/TrackConfirmAction?tLabels=9400111899"}"#,
            vec![
                Tag::custom("type", vec!["shipping_update".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_ship = parse_order_message_from_rumor(&ship_rumor).expect("shipping_update parses");
        assert_eq!(parsed_ship.get_type(), Some(OrderMessageType::ShippingUpdate));
        assert_eq!(
            parsed_ship.payload.get("status").and_then(|v| v.as_str()),
            Some("shipped")
        );
        assert_eq!(
            parsed_ship.payload.get("tracking_number").and_then(|v| v.as_str()),
            Some("9400111899")
        );
        assert_eq!(
            parsed_ship.payload.get("tracking_url").and_then(|v| v.as_str()),
            Some("https://tools.usps.com/go/TrackConfirmAction?tLabels=9400111899")
        );

        // 3. receipt maps distinctly to PaymentReceipt (not Message)
        let rcpt_rumor = make_rumor(
            r#"{"preimage":"aa","paymentHash":"bb","status":"paid"}"#,
            vec![
                Tag::custom("type", vec!["receipt".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_rcpt = parse_order_message_from_rumor(&rcpt_rumor).expect("receipt parses");
        assert_eq!(parsed_rcpt.get_type(), Some(OrderMessageType::PaymentReceipt));

        // 4. Conflicting orderId between tag and JSON is rejected
        let conflict_rumor = make_rumor(
            r#"{"orderId":"ord-OTHER","status":"confirmed"}"#,
            vec![
                Tag::custom("type", vec!["status_update".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        assert!(parse_order_message_from_rumor(&conflict_rumor).is_none());

        // 5. Embedded signed Event Market evidence event verification on Kind-16 Type-1
        use nostr::event::FinalizeEvent;
        use nostrblue_protocol::nip99_commerce::{
            build_event_order_tags_v2, compute_event_assignment_d_tag, EventOrderAssignmentRef,
            EventOrderTagsInput, KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT,
            KIND_EVENT_MARKET_AUTH, WIRE_TAG_OPENMARKETS,
        };
        let org_keys = Keys::generate();
        let merch_keys = Keys::generate();
        let org_pk = org_keys.public_key().to_hex();
        let merch_pk = merch_keys.public_key().to_hex();
        let mkt_coord = format!("{KIND_EVENT_MARKET}:{org_pk}:spring-fair");
        let occ_coord = format!("31923:{org_pk}:spring-fair-day1");
        let prod_coord = format!("{KIND_PRODUCT}:{merch_pk}:coffee");
        let asg_d = compute_event_assignment_d_tag(&mkt_coord, &occ_coord, &prod_coord);
        let asg_coord = format!("{KIND_EVENT_MARKET_ASSIGNMENT}:{merch_pk}:{asg_d}");
        let signed_ev = nostr::prelude::EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(Timestamp::from(1_699_999_000))
            .tags([
                Tag::identifier("spring-fair"),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom("a", [occ_coord.clone()]),
                Tag::custom("merchant", [merch_pk.as_str(), "merchant_present", "Booth 1"]),
                Tag::custom("title", ["Spring Fair"]),
            ])
            .finalize(&org_keys)
            .unwrap();
        let occ_ev = nostr::prelude::EventBuilder::new(Kind::Custom(31923), "")
            .custom_created_at(Timestamp::from(1_699_999_000))
            .tags([
                Tag::identifier("spring-fair-day1"),
                Tag::custom("start", ["1700001000"]),
                Tag::custom("end", ["1700010000"]),
            ])
            .finalize(&org_keys)
            .unwrap();
        let auth_ev = nostr::prelude::EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .custom_created_at(Timestamp::from(1_699_999_000))
            .tags([
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-auth", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("p", [merch_pk.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("seq", ["0"]),
            ])
            .finalize(&org_keys)
            .unwrap();
        let prod_ev = nostr::prelude::EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Coffee")
            .custom_created_at(Timestamp::from(1_699_999_000))
            .tags([
                Tag::identifier("coffee"),
                Tag::custom("title", ["Coffee"]),
                Tag::custom("price", ["10000", "SATS"]),
                Tag::custom("type", ["simple", "physical"]),
            ])
            .finalize(&merch_keys)
            .unwrap();
        let asg_ev =
            nostr::prelude::EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
                .custom_created_at(Timestamp::from(1_699_999_000))
                .tags([
                    Tag::identifier(asg_d),
                    Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-assignment", "1"]),
                    Tag::custom("a", [mkt_coord.clone()]),
                    Tag::custom("a", [occ_coord.clone()]),
                    Tag::custom("a", [prod_coord.clone()]),
                    Tag::custom("state", ["active"]),
                    Tag::custom("inventory", ["tracked", "5"]),
                    Tag::custom("fulfillment", ["pickup"]),
                ])
                .finalize(&merch_keys)
                .unwrap();
        let mut evt_tags = build_event_order_tags_v2(&EventOrderTagsInput {
            market_coordinate: mkt_coord.clone(),
            market_event_id: signed_ev.id.to_hex(),
            occurrence_coordinate: occ_coord.clone(),
            occurrence_event_id: occ_ev.id.to_hex(),
            schedule_coordinate: None,
            schedule_event_id: None,
            auth_grant_event_id: Some(auth_ev.id.to_hex()),
            assignments: vec![EventOrderAssignmentRef {
                product_coordinate: prod_coord.clone(),
                assignment_coordinate: asg_coord,
                assignment_event_id: asg_ev.id.to_hex(),
            }],
            fulfillment_mode: "pickup".into(),
            claim_ref: Some("aa".repeat(32)),
            evidence_events: vec![
                signed_ev.clone(),
                occ_ev,
                auth_ev,
                asg_ev,
                prod_ev,
            ],
        })
        .expect("v2 event tags build");
        evt_tags.push(Tag::custom("type", ["1"]));
        evt_tags.push(Tag::custom("order", ["ord-evt-1"]));
        evt_tags.push(Tag::custom("item", [prod_coord.as_str(), "1"]));
        let evt_rumor = make_rumor("", evt_tags);
        let parsed_evt =
            parse_order_message_from_rumor(&evt_rumor).expect("verified event order parses");
        assert_eq!(
            parsed_evt
                .payload
                .get("event_market_coord")
                .and_then(|v| v.as_str()),
            Some(mkt_coord.as_str())
        );
        assert_eq!(
            parsed_evt
                .payload
                .get("event_evidence_verified")
                .and_then(|v| v.as_bool()),
            Some(true)
        );

        // Tampered evidence signature MUST fail closed
        let mut tampered_json: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&signed_ev).unwrap()).unwrap();
        tampered_json["content"] = serde_json::Value::String("tampered".into());
        let bad_evt_rumor = make_rumor(
            "",
            vec![
                Tag::custom("type", ["1"]),
                Tag::custom("order", ["ord-evt-bad"]),
                Tag::custom(
                    nostrblue_protocol::nip99_commerce::WIRE_TAG_OPENMARKETS,
                    ["event-market-order", "1"],
                ),
                Tag::custom("event_market", vec![mkt_coord, signed_ev.id.to_hex()]),
                Tag::custom("event_occurrence", vec![occ_coord, "33".repeat(32)]),
                Tag::custom(
                    "evidence",
                    vec![signed_ev.id.to_hex(), tampered_json.to_string()],
                ),
            ],
        );
        assert!(parse_order_message_from_rumor(&bad_evt_rumor).is_none());
    }

    #[test]
    fn kind16_wire_interop_uses_human_content_bounded_ext_tag_and_contact_eta_tags() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let merch_hex = merchant.public_key().to_hex();
        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:beans"),
            quantity: 2,
        };
        let commit_hex = "ab".repeat(32);
        let mut create_msg = OrderMessageContent::new_order(
            "ord-wire-1",
            vec![item],
            Some("123 Main St, Austin TX".into()),
            25_000,
            Some(format!("30406:{merch_hex}:us-std")),
        )
        .with_order_extras(
            None,
            None,
            None,
            None,
            Some(commit_hex.as_str()),
            Some("Leave at porch"),
        )
        .with_contact(Some("buyer@example.com"), Some("+1-555-0100"));
        if let Some(obj) = create_msg.payload.as_object_mut() {
            obj.insert("shipping_cost_minor".into(), 500u64.into());
            obj.insert("shipping_currency".into(), "USD".into());
            obj.insert(
                "shipping_quote_json".into(),
                r#"{"zone":"US","cost_minor":500}"#.into(),
            );
        }

        let (mut tags, wire_content) = build_order_message_wire_parts(&create_msg);
        // Human-readable content — NEVER raw JSON!
        assert_eq!(wire_content, "Leave at porch");
        assert!(!wire_content.starts_with('{'));
        assert!(tags.iter().any(|t| t.as_slice() == ["email", "buyer@example.com"]));
        assert!(tags.iter().any(|t| t.as_slice() == ["phone", "+1-555-0100"]));
        assert!(!tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_COMMERCE_EXT)));
        assert!(tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_NB_COMMERCE_EXT)));

        tags.push(Tag::public_key(merchant.public_key()));
        let rumor = nostr::event::UnsignedEvent::new(
            buyer.public_key(),
            Timestamp::from(1_700_000_000),
            Kind::Custom(KIND_ORDER_MESSAGE),
            tags,
            wire_content,
        );
        let parsed = parse_order_message_from_rumor(&rumor).expect("wire rumor round-trips");
        assert_eq!(
            parsed.payload.get("note").and_then(|v| v.as_str()),
            Some("Leave at porch")
        );
        assert_eq!(
            parsed.payload.get("email").and_then(|v| v.as_str()),
            Some("buyer@example.com")
        );
        assert_eq!(
            parsed.payload.get("phone").and_then(|v| v.as_str()),
            Some("+1-555-0100")
        );
        assert_eq!(
            parsed.payload.get("shipping_cost_minor").and_then(|v| v.as_u64()),
            Some(500)
        );
        assert_eq!(
            parsed.payload.get("shipping_currency").and_then(|v| v.as_str()),
            Some("USD")
        );
        assert_eq!(
            parsed.payload.get("shipping_quote_json").and_then(|v| v.as_str()),
            Some(r#"{"zone":"US","cost_minor":500}"#)
        );
        assert_eq!(
            parsed
                .payload
                .get("pickup_receipt_commitment")
                .and_then(|v| v.as_str()),
            Some("ab".repeat(32).as_str())
        );

        // ShippingUpdate with ETA + plain content round-trips without JSON content.
        let ship_msg = OrderMessageContent::new_shipping_with_tracking_url(
            "ord-wire-1",
            "shipped",
            "UPS",
            "1Z999",
            Some("https://ups.example/1Z999"),
        )
        .with_eta(Some("2026-01-05"));
        let (mut ship_tags, ship_content) = build_order_message_wire_parts(&ship_msg);
        assert!(ship_content.is_empty());
        assert!(ship_tags.iter().any(|t| t.as_slice() == ["eta", "2026-01-05"]));
        ship_tags.push(Tag::public_key(buyer.public_key()));
        let ship_rumor = nostr::event::UnsignedEvent::new(
            merchant.public_key(),
            Timestamp::from(1_700_000_010),
            Kind::Custom(KIND_ORDER_MESSAGE),
            ship_tags,
            ship_content,
        );
        let parsed_ship = parse_order_message_from_rumor(&ship_rumor).expect("shipping round-trips");
        assert_eq!(
            parsed_ship.payload.get("eta").and_then(|v| v.as_str()),
            Some("2026-01-05")
        );

        // Message with refund_request never emits WIRE_TAG_COMMERCE_EXT and keeps plain text.
        let chat_msg = OrderMessageContent::new_chat_message("ord-wire-1", "Please refund", true);
        let (mut chat_tags, chat_content) = build_order_message_wire_parts(&chat_msg);
        assert_eq!(chat_content, "Please refund");
        assert!(!chat_tags
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some(WIRE_TAG_COMMERCE_EXT)));
        chat_tags.push(Tag::public_key(merchant.public_key()));
        let chat_rumor = nostr::event::UnsignedEvent::new(
            buyer.public_key(),
            Timestamp::from(1_700_000_020),
            Kind::Custom(KIND_ORDER_MESSAGE),
            chat_tags,
            chat_content,
        );
        let parsed_chat = parse_order_message_from_rumor(&chat_rumor).expect("chat round-trips");
        assert_eq!(
            parsed_chat.payload.get("text").and_then(|v| v.as_str()),
            Some("Please refund")
        );
        assert_eq!(
            parsed_chat.payload.get("refund_request").and_then(|v| v.as_bool()),
            Some(true)
        );

        // Oversized (> 32 KiB) commerce extension tag MUST be rejected on decode.
        let huge_blob = "x".repeat(MAX_COMMERCE_EXT_BYTES + 64);
        let huge_json = format!(r#"{{"shipping_quote_json":"{huge_blob}"}}"#);
        let oversized_rumor = nostr::event::UnsignedEvent::new(
            buyer.public_key(),
            Timestamp::from(1_700_000_030),
            Kind::Custom(KIND_ORDER_MESSAGE),
            vec![
                Tag::custom("type", ["1"]),
                Tag::custom("order", ["ord-wire-1"]),
                Tag::custom(WIRE_TAG_COMMERCE_EXT, ["1", "order", huge_json.as_str()]),
            ],
            "",
        );
        assert!(parse_order_message_from_rumor(&oversized_rumor).is_none());
    }

    #[test]
    fn proof_anti_replay_fingerprints_match_rail_namespaces() {
        let bch_order = ShopOrder {
            order_id: "ord-bch".into(),
            currency: Some("bch-sat".into()),
            amount_bch_sats: Some(50_000),
            payment_method: Some("bch_onchain".into()),
            ..Default::default()
        };
        let txid = "AB".repeat(32);
        assert_eq!(
            proof_anti_replay_fingerprints(&bch_order, &txid),
            vec![format!("bch:{}", "ab".repeat(32))]
        );

        let scruple_order = ShopOrder {
            order_id: "ord-xsl".into(),
            currency: Some("grains".into()),
            amount_grains: Some(1_000),
            payment_method: Some("scruple_onchain".into()),
            ..Default::default()
        };
        assert_eq!(
            proof_anti_replay_fingerprints(&scruple_order, &txid),
            vec![format!("xsl_l1:{}", "ab".repeat(32))]
        );
        assert_eq!(
            proof_anti_replay_fingerprints(&scruple_order, "scruplepay_settled:INV_1:REQ_1"),
            vec!["xsl_sp:scruplepay_settled:inv_1:req_1".to_string()]
        );

        let ln_order = ShopOrder {
            order_id: "ord-ln".into(),
            amount_sats: 10_000,
            payment_method: Some("lightning".into()),
            ..Default::default()
        };
        let preimage = "11".repeat(32);
        let ln_fps = proof_anti_replay_fingerprints(&ln_order, &preimage);
        assert_eq!(ln_fps.len(), 1);
        assert!(ln_fps[0].starts_with("ln:"));
        assert_eq!(ln_fps[0].len(), 3 + 64);

        let cashu_fps = proof_anti_replay_fingerprints(&ln_order, "cashuBtesttoken");
        assert_eq!(cashu_fps.len(), 1);
        assert!(cashu_fps[0].starts_with("cashu:"));

        // Manual BCH sentinel MUST NOT hash into a global shared fingerprint (`P2-44`).
        assert!(proof_anti_replay_fingerprints(&bch_order, "manual_bch_payment").is_empty());
        assert!(proof_anti_replay_fingerprints(&scruple_order, "manual_scruple_payment").is_empty());
    }

    #[test]
    fn seller_flat_shipping_uses_product_currency_collection_inheritance_all_and_skips_digital() {
        use crate::services::payments::asset::PaymentAsset;
        use crate::utils::nip99::{
            ProductFormat, ProductPrice, ProductType, ProductVisibility, ShippingService,
        };
        use nostrblue_protocol::nip99_commerce::{ProductShippingOptionRef, ShippingPricingRates};

        let ship_coord = format!("30406:{MERCHANT}:us-flat");
        let other_ship = format!("30406:{MERCHANT}:eu-flat");
        let col_coord = format!("30405:{MERCHANT}:heavy-goods");
        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0), // $1.00 = 1,000 sats
            bch_usd: Some(500.0),
            fiat_usd_rates: std::collections::BTreeMap::from([("USD".into(), 1.0)]),
        };
        // Shipping base is in USD ($5 = 5,000 sats), while product price & extra_cost are in SATS!
        let flat_usd_opt = ShippingOption {
            d_tag: "us-flat".into(),
            event_id: "aa".repeat(32),
            pubkey: MERCHANT.into(),
            naddr: "naddr1flat".into(),
            coordinate: ship_coord.clone(),
            created_at: 100,
            title: "US Flat".into(),
            base_price: 5.0,
            currency: "USD".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            ..Default::default()
        };
        // Physical item priced in SATS inheriting `us-flat` via `30405:` collection with 750 SATS extra_cost.
        let phys_col_prod = Product {
            d_tag: "kettle".into(),
            event_id: "bb".repeat(32),
            pubkey: MERCHANT.into(),
            coordinate: format!("30402:{MERCHANT}:kettle"),
            title: "Kettle".into(),
            price: ProductPrice::new(10_000.0, "SATS"),
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            shipping_option_refs: vec![ProductShippingOptionRef {
                coordinate: col_coord.clone(),
                d_tag: Some("heavy-goods".into()),
                extra_cost: Some(750.0),
                extra_cost_malformed: false,
            }],
            ..Default::default()
        };
        // Unconstrained physical item (no shipping_options) aligns with buyer checkout for merchant flat option.
        let phys_unconstrained = Product {
            d_tag: "coaster".into(),
            event_id: "cc".repeat(32),
            pubkey: MERCHANT.into(),
            coordinate: format!("30402:{MERCHANT}:coaster"),
            title: "Coaster".into(),
            price: ProductPrice::new(2_000.0, "SATS"),
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            ..Default::default()
        };
        // Digital item carrying an accidental shipping ref MUST be skipped for extra_cost.
        let digital_prod = Product {
            d_tag: "manual".into(),
            event_id: "dd".repeat(32),
            pubkey: MERCHANT.into(),
            coordinate: format!("30402:{MERCHANT}:manual"),
            title: "PDF Manual".into(),
            price: ProductPrice::new(1_000.0, "SATS"),
            product_type: ProductType::Simple,
            format: ProductFormat::Digital,
            visibility: ProductVisibility::OnSale,
            shipping_option_refs: vec![ProductShippingOptionRef {
                coordinate: ship_coord.clone(),
                d_tag: Some("us-flat".into()),
                extra_cost: Some(9_999.0),
                extra_cost_malformed: false,
            }],
            ..Default::default()
        };
        // Incompatible physical item restricted strictly to `eu-flat` MUST cause `.all()` to fail closed!
        let phys_eu_only = Product {
            d_tag: "eu-item".into(),
            event_id: "ee".repeat(32),
            pubkey: MERCHANT.into(),
            coordinate: format!("30402:{MERCHANT}:eu-item"),
            title: "EU Only".into(),
            price: ProductPrice::new(3_000.0, "SATS"),
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            shipping_options: vec![other_ship.clone()],
            shipping_option_refs: vec![ProductShippingOptionRef {
                coordinate: other_ship,
                d_tag: Some("eu-flat".into()),
                extra_cost: None,
                extra_cost_malformed: false,
            }],
            ..Default::default()
        };

        let mut col_map = HashMap::new();
        col_map.insert(col_coord, vec![ship_coord.clone()]);

        let items_ok = vec![
            (
                OrderItem {
                    product_coordinate: phys_col_prod.coordinate.clone(),
                    quantity: 2,
                },
                phys_col_prod.clone(),
            ),
            (
                OrderItem {
                    product_coordinate: phys_unconstrained.coordinate.clone(),
                    quantity: 1,
                },
                phys_unconstrained,
            ),
            (
                OrderItem {
                    product_coordinate: digital_prod.coordinate.clone(),
                    quantity: 1,
                },
                digital_prod,
            ),
        ];
        let order_items: Vec<OrderItem> = items_ok.iter().map(|(i, _)| i.clone()).collect();
        let ctx = SellerTotalContext {
            items: &order_items,
            shipping_option: Some(&ship_coord),
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: Some("shipping"),
            event_market_coord: None,
            event_occurrence_coord: None,
            event_evidence_verified: false,
            order_created_at: 1_700_000_000,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        let bd = evaluate_authoritative_seller_total(
            &ctx,
            &items_ok,
            Some(&flat_usd_opt),
            &col_map,
            false,
            &rates,
        )
        .expect("mixed collection-inherited + unconstrained + digital succeeds");
        // Products: 2*10_000 + 2_000 + 1_000 = 23_000 sats (native)
        // Base shipping: $5 USD = 5_000 sats (fiat)
        // Extra cost: 2 * 750 SATS = 1_500 sats (native — NOT 750 USD = 750_000 sats, and digital 9_999 skipped!)
        assert_eq!(bd.total_minor, 23_000 + 5_000 + 1_500);
        assert_eq!(bd.native_minor, 24_500);
        assert_eq!(bd.fiat_converted_minor, 5_000);

        // Adding an EU-only physical item MUST fail closed (`.all()` rejects incompatible mixed bag).
        let mut items_bad = items_ok;
        items_bad.push((
            OrderItem {
                product_coordinate: phys_eu_only.coordinate.clone(),
                quantity: 1,
            },
            phys_eu_only,
        ));
        let bad_order_items: Vec<OrderItem> = items_bad.iter().map(|(i, _)| i.clone()).collect();
        let ctx_bad = SellerTotalContext {
            items: &bad_order_items,
            ..ctx
        };
        assert!(matches!(
            evaluate_authoritative_seller_total(
                &ctx_bad,
                &items_bad,
                Some(&flat_usd_opt),
                &col_map,
                false,
                &rates,
            ),
            Err(SellerPriceError::Unresolved(_))
        ));
    }

    #[test]
    fn event_pickup_verification_rejects_legacy_unverified_and_requires_30410_pickup() {
        use crate::services::payments::asset::PaymentAsset;
        use crate::stores::shop_store::events::{EventMarketBundle, EventMarketOccurrence};
        use crate::utils::nip99::{ProductFormat, ProductPrice, ProductType, ProductVisibility};
        use nostr::event::FinalizeEvent;
        use nostrblue_protocol::nip52::parse_calendar_event;
        use nostrblue_protocol::nip99_commerce::{
            EventAssignmentInventory, EventAssignmentState, EventFulfillmentMethod,
            EventMarketAssignment, EventMarketRoster, EventMarketStatus,
        };

        let org_keys = Keys::generate();
        let org_pk = org_keys.public_key().to_hex();
        let mkt_coord = format!("30409:{org_pk}:fair");
        let occ_coord = format!("31923:{org_pk}:fair-sat");
        let occ_ev = nostr::prelude::EventBuilder::new(Kind::Custom(31923), "")
            .tags([
                Tag::identifier("fair-sat"),
                Tag::custom("title", ["Fair Saturday"]),
                Tag::custom("start", ["1700000000"]),
                Tag::custom("end", ["1700086400"]),
            ])
            .finalize(&org_keys)
            .unwrap();
        let cal_ev = parse_calendar_event(&occ_ev).expect("valid calendar occurrence");
        let prod_coord = format!("30402:{MERCHANT}:honey");
        let product = Product {
            d_tag: "honey".into(),
            event_id: "11".repeat(32),
            pubkey: MERCHANT.into(),
            coordinate: prod_coord.clone(),
            title: "Honey".into(),
            price: ProductPrice::new(5_000.0, "SATS"),
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            ..Default::default()
        };
        let item = OrderItem {
            product_coordinate: prod_coord.clone(),
            quantity: 1,
        };
        let make_bundle = |methods: Vec<EventFulfillmentMethod>| EventMarketBundle {
            roster: EventMarketRoster {
                event_id: "22".repeat(32),
                d_tag: "fair".into(),
                coordinate: mkt_coord.clone(),
                naddr: String::new(),
                organizer_pubkey: org_pk.clone(),
                schedule_coordinate: Some(occ_coord.clone()),
                status: EventMarketStatus::Open,
                title: "Fair".into(),
                summary: None,
                description: None,
                banner: None,
                location: None,
                geohash: None,
                pickup_instructions: None,
                merchant_pubkeys: vec![MERCHANT.into()],
                merchants: Vec::new(),
                tags: Vec::new(),
                protocol_version: 2,
                prev_event_id: None,
                organizer_fee: None,
                organizer_fee_malformed: false,
                created_at: 1_699_000_000,
            },
            calendar_series: None,
            occurrences: vec![EventMarketOccurrence {
                coordinate: occ_coord.clone(),
                event: cal_ev.clone(),
                start_secs: 1_700_000_000,
                end_secs: 1_700_086_400,
            }],
            authorized_merchants: HashSet::from([MERCHANT.to_string()]),
            authorizations: Vec::new(),
            auth_transitions: Vec::new(),
            auth_states: HashMap::new(),
            auth_deletion_events: Vec::new(),
            assignments: vec![EventMarketAssignment {
                d_tag: "asg-1".into(),
                event_id: "33".repeat(32),
                coordinate: format!("30410:{MERCHANT}:asg-1"),
                created_at: 1_699_500_000,
                author_pubkey: MERCHANT.into(),
                merchant_pubkey: MERCHANT.into(),
                market_coordinate: mkt_coord.clone(),
                occurrence_coordinate: occ_coord.clone(),
                product_coordinate: prod_coord.clone(),
                state: EventAssignmentState::Active,
                inventory: EventAssignmentInventory::Tracked(5),
                fulfillment_methods: methods,
                stock_pool: None,
                is_v2: true,
            }],
            organizer_has_dm_inbox: true,
        };

        let bundle_pickup = make_bundle(vec![EventFulfillmentMethod::Pickup]);
        let bundle_shipping_only = make_bundle(vec![EventFulfillmentMethod::Shipping]);
        let resolved = vec![(item.clone(), product)];

        let base_ctx = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: None,
            shipping_address: None,
            shipping_quote_json: None,
            fulfillment_mode: Some("pickup"),
            event_market_coord: Some(&mkt_coord),
            event_occurrence_coord: Some(&occ_coord),
            event_evidence_verified: true,
            order_created_at: 1_700_000_100,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        // Verified v2 pickup with matching 30410 Pickup assignment passes
        assert!(is_verified_event_pickup_for_bundle(
            &base_ctx,
            &resolved,
            &bundle_pickup
        ));
        // Legacy 2-element `event_market` (event_evidence_verified == false) MUST NOT bypass shipping!
        let legacy_ctx = SellerTotalContext {
            event_evidence_verified: false,
            ..base_ctx
        };
        assert!(!is_verified_event_pickup_for_bundle(
            &legacy_ctx,
            &resolved,
            &bundle_pickup
        ));
        // Shipping-only 30410 assignment MUST NOT qualify for zero-shipping pickup!
        assert!(!is_verified_event_pickup_for_bundle(
            &base_ctx,
            &resolved,
            &bundle_shipping_only
        ));
        // Ended occurrence MUST NOT qualify!
        let ended_ctx = SellerTotalContext {
            order_created_at: 1_700_086_400,
            ..base_ctx
        };
        assert!(!is_verified_event_pickup_for_bundle(
            &ended_ctx,
            &resolved,
            &bundle_pickup
        ));
    }

    #[test]
    fn canonicalize_shipping_coord_handles_multibyte_utf8_without_panic() {
        // Multi-byte char crossing byte index 6 must not panic.
        assert_eq!(canonicalize_shipping_coord("naddr🦀test"), "naddr🦀test");
        assert_eq!(canonicalize_shipping_coord("ééééééé"), "ééééééé");
    }

    #[test]
    fn nip17_kind15_order_file_build_parse_and_verify_roundtrip() {
        use nostr::key::Keys;
        use nostrblue_protocol::nip17_media::encrypt_nip17_file;

        let merchant = Keys::generate();
        let buyer = Keys::generate();
        let plaintext = b"Digital workbook PDF bytes for order-42";
        let encrypted = encrypt_nip17_file(plaintext).expect("encrypt_nip17_file");

        let rumor = build_order_encrypted_file_rumor(
            merchant.public_key(),
            buyer.public_key(),
            "ord-digital-42",
            "https://blossom.example.com/abcdef0123456789.bin",
            "application/pdf",
            &encrypted,
            Some("../secret/guide.pdf"),
            Some("Order #42 workbook"),
        )
        .expect("build kind:15 rumor");

        let (parsed_oid, delivery) =
            parse_order_encrypted_file_rumor(&rumor).expect("parse kind:15 rumor");
        assert_eq!(parsed_oid, "ord-digital-42");
        assert_eq!(delivery.file_type, "application/pdf");
        assert_eq!(delivery.encryption_algorithm, "aes-gcm");
        assert_eq!(delivery.ciphertext_sha256, encrypted.ciphertext_sha256_hex);
        assert_eq!(delivery.plaintext_sha256, encrypted.plaintext_sha256_hex);
        assert_eq!(delivery.size, Some(plaintext.len() as u64));
        assert_eq!(delivery.filename.as_deref(), Some("guide.pdf"));
        assert_eq!(delivery.summary.as_deref(), Some("Order #42 workbook"));

        let decrypted = verify_and_decrypt_order_file(&encrypted.ciphertext, &delivery)
            .expect("verify x + decrypt + verify ox succeeds");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn nip17_kind15_order_file_rejects_non_https_and_missing_hashes() {
        use nostr::event::FinalizeUnsignedEvent;
        use nostr::key::Keys;
        use nostrblue_protocol::nip17_media::{encrypt_nip17_file, KIND_ENCRYPTED_FILE_MESSAGE};

        let merchant = Keys::generate();
        let buyer = Keys::generate();
        let encrypted = encrypt_nip17_file(b"payload").unwrap();

        // Non-HTTPS and private/loopback URLs MUST fail closed on build.
        assert!(build_order_encrypted_file_rumor(
            merchant.public_key(),
            buyer.public_key(),
            "ord-1",
            "http://blossom.example.com/file.bin",
            "application/octet-stream",
            &encrypted,
            None,
            None,
        )
        .is_err());
        assert!(build_order_encrypted_file_rumor(
            merchant.public_key(),
            buyer.public_key(),
            "ord-1",
            "https://127.0.0.1/file.bin",
            "application/octet-stream",
            &encrypted,
            None,
            None,
        )
        .is_err());

        // Rumor missing `ox` tag MUST be rejected on parse.
        let mut missing_ox = EventBuilder::new(
            Kind::Custom(KIND_ENCRYPTED_FILE_MESSAGE),
            "https://blossom.example.com/file.bin",
        )
        .tags([
            Tag::public_key(buyer.public_key()),
            Tag::custom("order", ["ord-1"]),
            Tag::custom("file-type", ["application/pdf"]),
            Tag::custom("encryption-algorithm", ["aes-gcm"]),
            Tag::custom("decryption-key", [encrypted.decryption_key_hex.clone()]),
            Tag::custom("decryption-nonce", [encrypted.decryption_nonce_hex.clone()]),
            Tag::custom("x", [encrypted.ciphertext_sha256_hex.clone()]),
        ])
        .finalize_unsigned(merchant.public_key());
        missing_ox.ensure_id();
        assert!(parse_order_encrypted_file_rumor(&missing_ox).is_none());
    }

    #[test]
    fn nip17_kind15_order_file_fails_closed_on_x_and_ox_mismatch() {
        use nostr::key::Keys;
        use nostrblue_protocol::nip17_media::encrypt_nip17_file;

        let merchant = Keys::generate();
        let buyer = Keys::generate();
        let encrypted = encrypt_nip17_file(b"authentic license bundle").unwrap();
        let rumor = build_order_encrypted_file_rumor(
            merchant.public_key(),
            buyer.public_key(),
            "ord-verify-1",
            "https://blossom.example.com/bundle.enc",
            "application/zip",
            &encrypted,
            Some("bundle.zip"),
            None,
        )
        .unwrap();
        let (_, delivery) = parse_order_encrypted_file_rumor(&rumor).unwrap();

        // Tampered ciphertext fails `x` verification BEFORE decryption.
        let mut tampered_ct = encrypted.ciphertext.clone();
        tampered_ct[0] ^= 0xff;
        let x_err = verify_and_decrypt_order_file(&tampered_ct, &delivery)
            .expect_err("x mismatch must fail closed");
        assert!(x_err.contains("x mismatch"));

        // Tampered `ox` digest fails AFTER decryption.
        let mut bad_ox = delivery.clone();
        bad_ox.plaintext_sha256 = "0".repeat(64);
        let ox_err = verify_and_decrypt_order_file(&encrypted.ciphertext, &bad_ox)
            .expect_err("ox mismatch must fail closed");
        assert!(ox_err.to_ascii_lowercase().contains("ox") || ox_err.contains("mismatch"));

        // Non-public URL fails closed even if ciphertext/keys are valid.
        let mut bad_url = delivery;
        bad_url.url = "https://192.168.1.5/evil.bin".to_string();
        assert!(verify_and_decrypt_order_file(&encrypted.ciphertext, &bad_url).is_err());
    }

    #[test]
    fn return_request_and_resolution_wire_roundtrip() {
        use nostr::event::FinalizeUnsignedEvent;
        use nostr::key::Keys;

        let buyer = Keys::generate();
        let merchant = Keys::generate();

        let req = OrderMessageContent::new_return_request(
            "ord-ret-1",
            ReturnRequestKind::Exchange,
            "Wrong size delivered, requesting Large",
        );
        let (mut req_tags, req_content) = build_order_message_wire_parts(&req);
        req_tags.push(Tag::public_key(merchant.public_key()));
        let mut req_rumor = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), req_content)
            .tags(req_tags)
            .finalize_unsigned(buyer.public_key());
        req_rumor.ensure_id();

        let parsed_req = parse_order_message_from_rumor(&req_rumor).expect("parse return request");
        assert_eq!(parsed_req.get_type(), Some(OrderMessageType::StatusUpdate));
        assert_eq!(
            parsed_req.payload.get("status").and_then(|v| v.as_str()),
            Some("refund_requested")
        );
        assert_eq!(
            parsed_req
                .payload
                .get("request_type")
                .and_then(|v| v.as_str()),
            Some("exchange")
        );

        let res = OrderMessageContent::new_return_resolution(
            "ord-ret-1",
            true,
            Some("Shipping replacement size Large tomorrow"),
        );
        let (mut res_tags, res_content) = build_order_message_wire_parts(&res);
        res_tags.push(Tag::public_key(buyer.public_key()));
        let mut res_rumor = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), res_content)
            .tags(res_tags)
            .finalize_unsigned(merchant.public_key());
        res_rumor.ensure_id();

        let parsed_res =
            parse_order_message_from_rumor(&res_rumor).expect("parse return resolution");
        assert_eq!(
            parsed_res.payload.get("status").and_then(|v| v.as_str()),
            Some("refund_accepted")
        );
        assert_eq!(
            parsed_res
                .payload
                .get("resolution")
                .and_then(|v| v.as_str()),
            Some("accepted")
        );
    }
}
