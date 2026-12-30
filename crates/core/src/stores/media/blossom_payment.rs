//! BUD-07 payment handling: 402 `Payment Required` flows for Blossom
//! uploads/downloads (X-Lightning / X-Cashu).
//!
//! Architecture: when a preflight or request surfaces a payment challenge,
//! the failing task publishes a [`PaymentPrompt`] on a global signal and
//! *awaits* a matching [`BlossomPaymentProof`] (submitted by the payment
//! modal once the user pays), then transparently retries with the proof.
//! This keeps every existing upload/download call site unchanged.

use std::collections::HashMap;

use dioxus::prelude::*;
use nostr_blossom::client::{BlossomPaymentProof, BlossomPaymentRequest};

use crate::stores::media::blossom_uri::sanitize_server_text;

/// Hard cap on automatic payments — refused before any wallet interaction
/// (a hard-sats rail).
pub const MAX_PAYMENT_SATS: u64 = 10_000;

/// How long a pending operation waits for the user to complete payment
/// before giving up (polls the proof map below).
const PAYMENT_WAIT_SECS: u64 = 300;

/// Which Blossom operation triggered a BUD-07 `402 Payment Required` prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaymentOperation {
    #[default]
    Upload,
    Media,
    Mirror,
    Download,
    Delete,
    List,
}

impl PaymentOperation {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Media => "optimize media on",
            Self::Mirror => "mirror",
            Self::Download => "download",
            Self::Delete => "delete",
            Self::List => "list files on",
        }
    }

    /// Stable key segment for scoping `ANSWERED_PROMPTS` and proof waiters per operation.
    pub fn key_part(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Media => "media",
            Self::Mirror => "mirror",
            Self::Download => "download",
            Self::Delete => "delete",
            Self::List => "list",
        }
    }
}

/// Canonical `scheme://host[:port]` origin key preserving non-default ports.
pub fn canonical_origin(url: &nostr::types::Url) -> String {
    let serialized = url.origin().ascii_serialization();
    if serialized != "null" && !serialized.is_empty() {
        return serialized;
    }
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => url.as_str().trim_end_matches('/').to_string(),
    }
}

/// A payment challenge surfaced by a Blossom server (402).
#[derive(Clone, Debug, PartialEq)]
pub struct PaymentPrompt {
    /// Server origin the challenge came from (preserving non-default ports).
    pub server: String,
    /// Hash of the blob the payment unlocks (uploads: blob about to be
    /// sent; downloads: blob being fetched; listings: pubkey hex).
    pub sha256: String,
    /// Parsed `X-{method}` payment requests (may be empty on the web when
    /// the server does not expose them cross-origin).
    pub requests: Vec<BlossomPaymentRequest>,
    /// Sanitized `X-Reason`, display only.
    pub reason: Option<String>,
    /// Operation that triggered this 402 challenge.
    pub operation: PaymentOperation,
    /// Optional per-request discriminator (e.g. BUD-12 pagination cursor for
    /// `PaymentOperation::List`) so distinct pages never collide in
    /// `ANSWERED_PROMPTS` or `BLOSSOM_PAYMENT_PROOFS`.
    pub cursor: Option<String>,
}

impl PaymentPrompt {
    /// Scoped proof-map and pay-loop key for this `(server, sha256, operation, cursor)` tuple.
    pub fn key(&self) -> String {
        proof_key(
            &self.server,
            &self.sha256,
            self.operation,
            self.cursor.as_deref(),
        )
    }

    /// The lightning `X-Lightning` request, if advertised.
    pub fn lightning_request(&self) -> Option<&BlossomPaymentRequest> {
        self.requests
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("lightning"))
    }

    /// The cashu `X-Cashu` request, if advertised.
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub fn cashu_request(&self) -> Option<&BlossomPaymentRequest> {
        self.requests
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("cashu"))
    }
}

pub fn proof_key(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) -> String {
    match cursor.map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => format!("{server}|{sha256}|{}|{c}", operation.key_part()),
        None => format!("{server}|{sha256}|{}", operation.key_part()),
    }
}

/// The active payment challenge, rendered by the app-shell modal. The
/// pending upload/download task set this and waits on the proof map.
pub static BLOSSOM_PAYMENT_PROMPT: GlobalSignal<Option<PaymentPrompt>> = Signal::global(|| None);
/// Proofs submitted after successful payment, keyed by (server, sha256).
static BLOSSOM_PAYMENT_PROOFS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, BlossomPaymentProof>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
/// Active `wait_for_proof` waiters per `(server, sha256)` key so `submit_proof`
/// can immediately reclaim a bearer Cashu proof if the waiter already timed out
/// or unmounted.
static ACTIVE_WAITERS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, usize>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
/// Guards against a malicious server looping pay→402→prompt: at most one
/// prompt per (server, blob) per app session (a per-session prompt ledger).
static ANSWERED_PROMPTS: GlobalSignal<std::collections::HashSet<String>> =
    Signal::global(std::collections::HashSet::new);

struct WaiterGuard(String);

impl WaiterGuard {
    fn enter(key: String) -> Self {
        let mut map = ACTIVE_WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        *map.entry(key.clone()).or_insert(0) += 1;
        Self(key)
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut map = ACTIVE_WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&self.0) {
            if *count <= 1 {
                map.remove(&self.0);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Best-effort reclaim of an unspent bearer Cashu token after an upload,
/// download, or payment-wait failure. Safe even if the server already redeemed
/// the token (`TokenAlreadySpent` is ignored harmlessly).
#[cfg(feature = "cashu")]
pub async fn reclaim_unspent_cashu_proof(proof: &BlossomPaymentProof) {
    if !proof.method.eq_ignore_ascii_case("cashu") || !proof.proof.starts_with("cashuB") {
        return;
    }
    crate::lifecycle::reclaim_cashu_proof(proof.clone()).await;
}

/// No-op stub when the `cashu` feature is disabled (e.g. `playstore` builds).
#[cfg(not(feature = "cashu"))]
pub async fn reclaim_unspent_cashu_proof(_proof: &BlossomPaymentProof) {}

/// Publish a payment prompt (unless this challenge was already answered and
/// the server is asking again — that is a pay-loop, surface as failure).
pub fn prompt_for_payment(prompt: PaymentPrompt) -> bool {
    let key = prompt.key();
    if ANSWERED_PROMPTS.read().contains(&key) {
        log::warn!("Blossom server {key} re-requesting payment after proof; refusing");
        return false;
    }
    *BLOSSOM_PAYMENT_PROMPT.write() = Some(prompt);
    true
}

/// Called by the payment modal after a successful payment. Wakes the
/// pending task, which retries with the proof attached. If the waiter already
/// timed out or unmounted, immediately spawns Cashu reclaim so bearer ecash
/// is never stranded.
pub fn submit_proof(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
    proof: BlossomPaymentProof,
) {
    let key = proof_key(server, sha256, operation, cursor);
    *BLOSSOM_PAYMENT_PROMPT.write() = None;
    let has_waiter = ACTIVE_WAITERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
        .unwrap_or(0)
        > 0;
    if !has_waiter {
        log::warn!("Blossom payment proof submitted after waiter exited ({key}); attempting Cashu reclaim");
        crate::platform::spawn::spawn_forever_catch_unwind("blossom_cashu_reclaim", async move {
            reclaim_unspent_cashu_proof(&proof).await;
        });
        return;
    }
    ANSWERED_PROMPTS.write().insert(key.clone());
    BLOSSOM_PAYMENT_PROOFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, proof);
}

/// Clear a completed paid operation from `ANSWERED_PROMPTS` once the server
/// accepts the proof with a 2xx response so subsequent legitimate operations
/// on the same `(server, sha256, operation)` are not permanently blocked.
pub fn clear_answered_prompt(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) {
    let key = proof_key(server, sha256, operation, cursor);
    if dioxus::core::Runtime::try_current().is_some() {
        ANSWERED_PROMPTS.write().remove(&key);
    }
}

/// Dismiss the modal without paying.
pub fn dismiss_prompt() {
    *BLOSSOM_PAYMENT_PROMPT.write() = None;
}

/// Clear all in-memory Blossom BUD-07 payment prompts, proofs, and session
/// answer records on logout so bearer payment proofs never leak across accounts.
pub fn reset() {
    *BLOSSOM_PAYMENT_PROMPT.write() = None;
    BLOSSOM_PAYMENT_PROOFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ANSWERED_PROMPTS.write().clear();
}

#[cfg(any(test, feature = "test-support"))]
pub mod account_reset_test_hooks {
    use super::*;

    pub fn seed() {
        *BLOSSOM_PAYMENT_PROMPT.write() = Some(PaymentPrompt {
            server: "https://blossom.example".to_string(),
            sha256: "aa".repeat(32),
            requests: Vec::new(),
            reason: None,
            operation: PaymentOperation::Upload,
            cursor: None,
        });
        BLOSSOM_PAYMENT_PROOFS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
            "https://blossom.example|seed".to_string(),
            BlossomPaymentProof {
                method: "lightning".to_string(),
                proof: "00".repeat(32),
            },
        );
        ANSWERED_PROMPTS
            .write()
            .insert("https://blossom.example|seed".to_string());
    }

    pub fn is_cleared() -> bool {
        BLOSSOM_PAYMENT_PROMPT.peek().is_none()
            && BLOSSOM_PAYMENT_PROOFS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && ANSWERED_PROMPTS.peek().is_empty()
    }
}

/// Wait (poll) for a proof to appear, up to [`PAYMENT_WAIT_SECS`]. Used by
/// upload/download tasks that have surfaced a prompt; returns the proof or
/// None on timeout/dismissal.
pub async fn wait_for_proof(
    server: &str,
    sha256: &str,
    operation: PaymentOperation,
    cursor: Option<&str>,
) -> Option<BlossomPaymentProof> {
    let key = proof_key(server, sha256, operation, cursor);
    let _waiter_guard = WaiterGuard::enter(key.clone());
    let deadline = crate::platform::timestamp::now_secs() + PAYMENT_WAIT_SECS;
    loop {
        if let Some(proof) = BLOSSOM_PAYMENT_PROOFS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key)
        {
            return Some(proof);
        }
        if crate::platform::timestamp::now_secs() >= deadline
            || BLOSSOM_PAYMENT_PROMPT.read().is_none()
        {
            // Check one last time if a proof arrived right as the prompt closed;
            // if so, spawn reclaim so a late Cashu payment isn't silently lost.
            if let Some(late_proof) = BLOSSOM_PAYMENT_PROOFS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key)
            {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "blossom_late_cashu_reclaim",
                    async move {
                        reclaim_unspent_cashu_proof(&late_proof).await;
                    },
                );
            }
            return None;
        }
        crate::platform::timer::sleep_ms(400).await;
    }
}

/// Derived, verified details of a lightning payment challenge. Amountless
/// invoices are refused outright (they cannot be shown to the user safely).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightningDetails {
    pub invoice: String,
    /// Re-derived from the BOLT11 string itself, never from UI state.
    pub amount_sats: u64,
    pub memo: String,
}

fn strip_optional_header_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

/// Parse an `X-Lightning` BOLT11 request, re-deriving the amount from the
/// invoice (never trust a displayed amount — the invoice is what gets paid).
/// Refuses amountless invoices and amounts above [`MAX_PAYMENT_SATS`].
pub fn parse_lightning_request(request: &str) -> Result<LightningDetails, String> {
    let invoice = strip_optional_header_quotes(request);
    // Validate signature, Bitcoin mainnet currency, and WASM-safe expiry
    // (with 60s safety margin) via the shared BOLT11 validator.
    let inv = crate::utils::bolt11::validate_invoice(
        invoice,
        crate::utils::bolt11::InvoiceExpectation::default(),
    )?;
    let msats = inv
        .amount_milli_satoshis()
        .ok_or_else(|| "Amountless invoices are not supported".to_string())?;
    let amount_sats = msats.div_ceil(1000);
    if amount_sats == 0 {
        return Err("Invoice amount is zero".to_string());
    }
    if amount_sats > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {amount_sats} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap"
        ));
    }
    Ok(LightningDetails {
        invoice: invoice.to_string(),
        amount_sats,
        memo: sanitize_server_text(&inv.description().to_string()),
    })
}

/// Decoded NUT-24 `creqA` / NUT-26 `creqb1` cashu payment request.
/// (Outside the `cashu` feature there is no payer, so this is decode-only.)
#[cfg_attr(not(feature = "cashu"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuDetails {
    /// Requested amount in the request unit (payments only supported in sat).
    pub amount: u64,
    pub unit: String,
    /// Mints the server accepts tokens from.
    pub mints: Vec<String>,
    pub description: Option<String>,
    /// Validated NUT-10 locking condition (e.g. P2PK), preserved so the payer
    /// never silently sends unlocked bearer ecash when a lock was requested.
    pub nut10: Option<nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest>,
}

#[cfg(feature = "cashu")]
fn is_valid_nut10_p2pk_pubkey(hex_str: &str) -> bool {
    use std::str::FromStr;

    match hex_str.len() {
        64 => {
            hex_str.bytes().all(|b| b.is_ascii_hexdigit())
                && bitcoin::secp256k1::XOnlyPublicKey::from_str(hex_str).is_ok()
        }
        66 => {
            (hex_str.starts_with("02") || hex_str.starts_with("03"))
                && hex_str.bytes().all(|b| b.is_ascii_hexdigit())
                && bitcoin::secp256k1::PublicKey::from_str(hex_str).is_ok()
        }
        _ => false,
    }
}

#[cfg(feature = "cashu")]
fn validate_nut10_condition(
    cond: &nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest,
) -> Result<(), String> {
    if !cond.kind.eq_ignore_ascii_case("P2PK") {
        return Err(format!(
            "Unsupported NUT-10 locking condition '{}' in Cashu payment request",
            cond.kind
        ));
    }
    if !is_valid_nut10_p2pk_pubkey(&cond.data) {
        return Err(
            "Invalid NUT-10 P2PK public key in Cashu payment request".to_string(),
        );
    }
    if let Some(ref tags) = cond.tags {
        for tag in tags {
            let Some(key) = tag.first().map(String::as_str) else {
                return Err(
                    "Malformed empty tag in NUT-10 P2PK locking condition".to_string(),
                );
            };
            match key {
                "pubkeys" | "refund" => {
                    if tag.len() < 2
                        || !tag[1..].iter().all(|pk| is_valid_nut10_p2pk_pubkey(pk))
                    {
                        return Err(format!(
                            "Invalid NUT-10 P2PK '{key}' tag in Cashu payment request"
                        ));
                    }
                }
                "locktime" => {
                    if tag.len() != 2
                        || tag[1].parse::<u64>().ok().is_none_or(|ts| ts == 0)
                    {
                        return Err(
                            "Invalid NUT-10 P2PK 'locktime' tag in Cashu payment request"
                                .to_string(),
                        );
                    }
                }
                "n_sigs" | "n_sigs_refund" => {
                    if tag.len() != 2
                        || tag[1].parse::<u64>().ok().is_none_or(|n| n == 0)
                    {
                        return Err(format!(
                            "Invalid NUT-10 P2PK '{key}' tag in Cashu payment request"
                        ));
                    }
                }
                "sigflag" => {
                    if tag.len() != 2
                        || !matches!(tag[1].as_str(), "SIG_INPUTS" | "SIG_ALL")
                    {
                        return Err(
                            "Invalid NUT-10 P2PK 'sigflag' tag in Cashu payment request"
                                .to_string(),
                        );
                    }
                }
                other => {
                    return Err(format!(
                        "Unsupported NUT-10 P2PK tag '{other}' in Cashu payment request"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Decode a NUT-24 cashu payment request (`creqA…` CBOR+base64 or NUT-26
/// `creqb1…` bech32m TLV — both formats are NUT-24 MUSTs) via our pure-Rust
/// `nostrblue_protocol::nips::cashu_req` decoder.
/// Only sat-denominated requests with an amount and a mint list are
/// payable by this client.
#[cfg(feature = "cashu")]
pub fn decode_cashu_request(request: &str) -> Result<CashuDetails, String> {
    use nostrblue_protocol::nips::cashu_req::CashuPaymentRequest;
    use std::str::FromStr;

    let normalized = strip_optional_header_quotes(request);
    let parsed = CashuPaymentRequest::from_str(normalized)
        .map_err(|e| format!("Invalid cashu payment request: {e}"))?;
    let unit = parsed
        .unit
        .unwrap_or_else(|| "sat".to_string())
        .to_ascii_lowercase();
    if unit != "sat" {
        return Err(format!("Cashu payments in '{unit}' are not supported"));
    }
    let amount = parsed
        .amount
        .ok_or_else(|| "Cashu request has no amount".to_string())?;
    if amount == 0 {
        return Err("Cashu request amount must be positive".to_string());
    }
    if amount > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {amount} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap"
        ));
    }
    if parsed.mints.is_empty() {
        return Err("Cashu request lists no mints".to_string());
    }
    if let Some(ref cond) = parsed.nut10 {
        validate_nut10_condition(cond)?;
    }
    Ok(CashuDetails {
        amount,
        unit,
        mints: parsed.mints,
        description: parsed.description.as_deref().map(sanitize_server_text),
        nut10: parsed.nut10,
    })
}

/// Pay a cashu challenge with the local wallet: picks the first accepted
/// mint the wallet holds tokens for, sends exactly `amount` sats of ecash
/// (swap + serialize handled by the wallet store), and returns the `cashuB`
/// token for the retry header. Requires the `cashu` feature.
#[cfg(feature = "cashu")]
pub async fn pay_with_cashu(details: &CashuDetails) -> Result<BlossomPaymentProof, String> {
    if details.amount > MAX_PAYMENT_SATS {
        return Err(format!(
            "Payment of {} sats exceeds the {MAX_PAYMENT_SATS} sat safety cap",
            details.amount
        ));
    }
    crate::lifecycle::pay_blossom_cashu(
        details.mints.clone(),
        details.amount,
        details.nut10.clone(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_nut_24_creqa_example() {
        // NUT-18 §Example encoded request (in-band variant of NUT-24).
        let request = "creqApWF0gaNhdGVub3N0cmFheKlucHJvZmlsZTFxeTI4d3VtbjhnaGo3dW45ZDNzaGp0bnl2OWtoMnVld2Q5aHN6OW1od2RlbjV0ZTB3ZmprY2N0ZTljdXJ4dmVuOWVlaHFjdHJ2NWhzenJ0aHdkZW41dGUwZGVoaHh0bnZkYWtxcWd5ZGFxeTdjdXJrNDM5eWtwdGt5c3Y3dWRoZGh1NjhzdWNtMjk1YWtxZWZkZWhrZjBkNDk1Y3d1bmw1YWeBgmFuYjE3YWloYjdhOTAxNzZhYQphdWNzYXRhbYF4Imh0dHBzOi8vbm9mZWVzLnRlc3RudXQuY2FzaHUuc3BhY2U=";
        let details = decode_cashu_request(request).unwrap();
        assert_eq!(details.amount, 10);
        assert_eq!(details.unit, "sat");
        assert_eq!(details.mints, ["https://nofees.testnut.cashu.space"]);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_nut_26_creqb_example() {
        // NUT-26 §Example bech32m-encoded request: 1000 sat, one mint.
        // NUT-24 requires wallets to support BOTH creqA and creqB formats.
        let request = "CREQB1QYQQWER9D4HNZV3NQGQQSQQQQQQQQQQRAQPSQQGQQSQQZQG9QQVXSAR5WPEN5TE0D45KUAPWV4UXZMTSD3JJUCM0D5RQQRJRDANXVET9YPCXZ7TDV4H8GXHR3TQ";
        let details = decode_cashu_request(request).unwrap();
        assert_eq!(details.amount, 1000);
        assert_eq!(details.unit, "sat");
        assert_eq!(details.mints, ["https://mint.example.com"]);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_excessive_cashu_amount_upfront() {
        use base64::Engine as _;
        let mut data = Vec::new();
        let map = serde_json::json!({
            "a": MAX_PAYMENT_SATS + 1,
            "u": "sat",
            "m": ["https://mint.example"]
        });
        ciborium::into_writer(&map, &mut data).unwrap();
        let req = format!("creqA{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data));
        let err = decode_cashu_request(&req).unwrap_err();
        assert!(err.contains("safety cap"), "unexpected error: {err}");
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_non_creq_and_wrong_unit() {
        use base64::Engine as _;
        assert!(decode_cashu_request("cashuAtoken").is_err());
        // cdk's creqA parser uses the URL-safe alphabet (padding-indifferent),
        // so the test vector is URL_SAFE-encoded to match.
        let wrong_unit: String = {
            let mut data = Vec::new();
            let map = serde_json::json!({"a": 5, "u": "usd", "m": ["https://m.example"]});
            ciborium::into_writer(&map, &mut data).unwrap();
            format!(
                "creqA{}",
                base64::engine::general_purpose::URL_SAFE.encode(&data)
            )
        };
        assert!(decode_cashu_request(&wrong_unit).is_err());
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn decodes_quoted_cashu_request_and_preserves_validated_p2pk_nut10() {
        use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

        let secp = bitcoin::secp256k1::Secp256k1::new();
        let sk1 = bitcoin::secp256k1::SecretKey::from_slice(&[0x11; 32]).unwrap();
        let pk1_compressed = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk1).to_string();
        let sk2 = bitcoin::secp256k1::SecretKey::from_slice(&[0x22; 32]).unwrap();
        let (pk2_xonly, _) = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk2).x_only_public_key();
        let pk2_hex = pk2_xonly.to_string();

        let req = CashuPaymentRequest {
            amount: Some(42),
            unit: Some("sat".to_string()),
            mints: vec!["https://mint.example".to_string()],
            nut10: Some(CashuNut10SecretRequest {
                kind: "P2PK".to_string(),
                data: pk1_compressed.clone(),
                tags: Some(vec![
                    vec!["pubkeys".to_string(), pk2_hex.clone()],
                    vec!["locktime".to_string(), "1800000000".to_string()],
                    vec!["refund".to_string(), pk2_hex],
                    vec!["n_sigs".to_string(), "1".to_string()],
                    vec!["sigflag".to_string(), "SIG_INPUTS".to_string()],
                ]),
            }),
            ..Default::default()
        };
        let quoted = format!("\"{}\"", req.to_creqa_string());
        let details = decode_cashu_request(&quoted).expect("valid P2PK request should decode");
        assert_eq!(details.amount, 42);
        let nut10 = details.nut10.expect("nut10 locking condition must be preserved");
        assert_eq!(nut10.kind, "P2PK");
        assert_eq!(nut10.data, pk1_compressed);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn rejects_unsupported_or_malformed_nut10_conditions() {
        use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

        let secp = bitcoin::secp256k1::Secp256k1::new();
        let sk = bitcoin::secp256k1::SecretKey::from_slice(&[0x44; 32]).unwrap();
        let pk = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &sk).to_string();

        let make_req = |nut10: CashuNut10SecretRequest| {
            CashuPaymentRequest {
                amount: Some(15),
                unit: Some("sat".to_string()),
                mints: vec!["https://mint.example".to_string()],
                nut10: Some(nut10),
                ..Default::default()
            }
            .to_creqa_string()
        };

        // Non-P2PK (e.g. HTLC) must be rejected, never silently dropped.
        let htlc = make_req(CashuNut10SecretRequest {
            kind: "HTLC".to_string(),
            data: "aa".repeat(32),
            tags: None,
        });
        assert!(
            decode_cashu_request(&htlc)
                .unwrap_err()
                .contains("Unsupported NUT-10")
        );

        // Invalid P2PK pubkey data.
        let bad_pk = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: "not-a-pubkey".to_string(),
            tags: None,
        });
        assert!(decode_cashu_request(&bad_pk).is_err());

        // Unknown tag must be rejected so no locking condition is silently dropped.
        let unknown_tag = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["custom_lock".to_string(), "1".to_string()]]),
        });
        assert!(decode_cashu_request(&unknown_tag).is_err());

        // Invalid sigflag value.
        let bad_sigflag = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk.clone(),
            tags: Some(vec![vec!["sigflag".to_string(), "SIG_UNKNOWN".to_string()]]),
        });
        assert!(decode_cashu_request(&bad_sigflag).is_err());

        // Zero locktime.
        let zero_locktime = make_req(CashuNut10SecretRequest {
            kind: "P2PK".to_string(),
            data: pk,
            tags: Some(vec![vec!["locktime".to_string(), "0".to_string()]]),
        });
        assert!(decode_cashu_request(&zero_locktime).is_err());
    }

    #[test]
    fn amountless_lightning_invoice_refused() {
        // A well-formed but amountless invoice must be rejected, not paid.
        // (Generated offline; signature is irrelevant for this check.)
        let amountless = "lnbc1p5nnthqsp5syyhqwdgs9nvzdyy9fmr2l3x34rlyajqz6sewcgmzp09g9dh87ljspp5qqqyqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqgq9q9qyysgqfqqqqqqqqqqqqqqqsqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";
        assert!(parse_lightning_request(amountless).is_err());
    }

    fn signed_bolt11(msats: u64, created_secs: u64, expiry_secs: u64) -> String {
        use bitcoin::hashes::{sha256::Hash as Sha256, Hash as _};
        use bitcoin::secp256k1::{ecdsa::RecoverableSignature, Message, Secp256k1, SecretKey};
        use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
        let secp = Secp256k1::new();
        let secret = SecretKey::from_slice(&[0x33; 32]).unwrap();
        InvoiceBuilder::new(Currency::Bitcoin)
            .amount_milli_satoshis(msats)
            .description("blossom payment".to_string())
            .payment_hash(Sha256::hash(b"blossom-test-preimage"))
            .payment_secret(PaymentSecret([0x44; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(created_secs))
            .expiry_time(std::time::Duration::from_secs(expiry_secs))
            .min_final_cltv_expiry_delta(40)
            .build_signed(|hash: &Message| -> RecoverableSignature {
                secp.sign_ecdsa_recoverable(hash, &secret)
            })
            .unwrap()
            .to_string()
    }

    #[test]
    fn parse_lightning_request_rejects_expired_and_over_cap_and_accepts_fresh() {
        let now = crate::platform::timestamp::now_secs();
        // Expired invoice (created 2 hours ago, 1-hour expiry) -> rejected.
        let expired = signed_bolt11(10_000, now.saturating_sub(7200), 3600);
        assert!(
            parse_lightning_request(&expired).is_err(),
            "expired BOLT11 invoice must be rejected"
        );
        // Fresh invoice within cap -> accepted.
        let fresh = signed_bolt11(50_000, now, 3600);
        let parsed = parse_lightning_request(&fresh).expect("fresh invoice accepted");
        assert_eq!(parsed.amount_sats, 50);
        // Fresh invoice exceeding MAX_PAYMENT_SATS -> rejected.
        let over_cap = signed_bolt11((MAX_PAYMENT_SATS + 1) * 1000, now, 3600);
        assert!(
            parse_lightning_request(&over_cap).is_err(),
            "invoice above MAX_PAYMENT_SATS must be rejected"
        );
    }

    #[test]
    fn proof_key_includes_operation_and_cursor_and_canonical_origin_preserves_port() {
        let with_port = nostr::types::Url::parse("https://blossom.example:8443/upload").unwrap();
        assert_eq!(canonical_origin(&with_port), "https://blossom.example:8443");

        let default_port = nostr::types::Url::parse("https://blossom.example:443/upload").unwrap();
        assert_eq!(canonical_origin(&default_port), "https://blossom.example");

        let media_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Media, None);
        let upload_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Upload, None);
        let delete_key = proof_key("https://blossom.example:8443", "abc", PaymentOperation::Delete, None);
        assert_ne!(media_key, upload_key);
        assert_ne!(upload_key, delete_key);

        let list_p1 = proof_key("https://blossom.example:8443", "pk", PaymentOperation::List, None);
        let list_p2 = proof_key(
            "https://blossom.example:8443",
            "pk",
            PaymentOperation::List,
            Some("deadbeef"),
        );
        assert_ne!(list_p1, list_p2);
    }
}
