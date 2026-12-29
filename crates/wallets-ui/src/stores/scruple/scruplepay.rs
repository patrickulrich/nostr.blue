//! Clean-room ScruplePay Hosted Checkout REST + SSE client & optional Merchant Store Connector (`P2-1`, `P2-2`).
//!
//! Security & fund-safety invariants:
//! - Strict URL & DNS SSRF validation (`validate_untrusted_gateway_url` + `resolve_and_validate_public_host` + DNS pinning)
//! - Zero HTTP redirects (`Policy::none()` on Native; `RequestRedirect::Error` on Web WASM) to prevent 307 bearer-token exfiltration
//! - Bounded response caps: `256 KiB` JSON responses, `64 KiB` SSE line buffers, hard SSE lifetime (`expires_at + 15m`)
//! - Exact eCash failure & timeout reconciliation sequence:
//!   1. Definite pre-swap rejections (`ECASH_UNDERPAID`, `INVOICE_EXPIRED`, `ECASH_UNTRUSTED_MINT`, `ECASH_LOCKED_TOKEN_UNSUPPORTED`, etc.) -> immediate bearer token auto-reclaim
//!   2. Ambiguous timeout / 5xx -> poll `GET /checkout/{id}` (2 retries) first; if still unsettled, attempt reclaim; if reclaim sees `4002`/spent, re-poll `GET /checkout/{id}` once more to distinguish late settlement from conflict
//!   3. `409 ECASH_CONFLICT_AFTER_SWAP` -> archive & return `receipt.request_id` for merchant refund reconciliation
//! - Merchant `sp_...` API keys live strictly inside the encrypted eCash vault (never in `GlobalStore` or plaintext storage).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nostrblue_protocol::scruple_tips::parse_scruple_l1_address;
#[cfg(not(target_arch = "wasm32"))]
use nostrblue_protocol::scruple_types::is_non_public_ip;
use nostrblue_protocol::scruple_types::{
    validate_untrusted_gateway_url, EcashTxKind, EcashTxRecord,
    GatewayUrlPolicy, OnChainSendResult, ScruplePayMerchantConnectorRecord, ScrupleWorkerOutcome,
    ScrupleWorkerRequest, ScrupleWorkerResponse,
};
use serde::{Deserialize, Serialize};

use super::engine_client::{call_scruple_engine, call_scruple_engine_result};
use super::init::{
    apply_snapshot_to_signals, record_scruple_error, run_detached_wallet_op,
};
use super::signals::ScruplePayMerchantSummary;
use crate::stores::auth_store;

/// Hard maximum JSON payload size for ScruplePay checkout/merchant REST responses (`256 KiB`).
pub const MAX_SCRUPLEPAY_JSON_BYTES: usize = 256 * 1024;
/// Hard maximum line buffer size for ScruplePay SSE streams (`64 KiB`).
pub const MAX_SCRUPLEPAY_SSE_LINE_BYTES: usize = 64 * 1024;
/// Extra SSE grace window past `expires_at` (`15 minutes`).
pub const SCRUPLEPAY_SSE_POST_EXPIRY_GRACE_SECS: u64 = 15 * 60;

const CHECKOUT_HTTP_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayAcceptedMint {
    pub federation_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub swap_fee_grains: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayEcashDetails {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub accepted_mints: Vec<ScruplePayAcceptedMint>,
    #[serde(default)]
    pub amount_grains: u64,
    #[serde(default)]
    pub memo: Option<String>,
    #[serde(default)]
    pub payment_request_uri: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayCheckoutSnapshot {
    pub id: String,
    #[serde(default)]
    pub store_name: String,
    #[serde(default)]
    pub order_id: Option<String>,
    #[serde(default)]
    pub amount_grains: u64,
    #[serde(default)]
    pub amount_xsl: Option<String>,
    #[serde(default)]
    pub received_grains: u64,
    #[serde(default)]
    pub default_payment_method: Option<String>,
    #[serde(default)]
    pub ecash_enabled: bool,
    #[serde(default)]
    pub onchain_enabled: bool,
    #[serde(default)]
    pub paid_method: Option<String>,
    #[serde(default)]
    pub ecash: Option<ScruplePayEcashDetails>,
    #[serde(default)]
    pub payment_address: Option<String>,
    #[serde(default)]
    pub payment_uri: Option<String>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub confirmations: u32,
    #[serde(default)]
    pub required_confirmations: u32,
    #[serde(default)]
    pub double_spend_detected: bool,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub expires_at_unix: Option<u64>,
}

impl ScruplePayCheckoutSnapshot {
    pub fn is_settled(&self) -> bool {
        self.status.eq_ignore_ascii_case("settled")
    }

    /// Returns `true` only when the checkout server explicitly reports this
    /// invoice as settled by eCash (not a concurrent L1/on-chain payment).
    pub fn is_settled_by_ecash(&self) -> bool {
        self.is_settled()
            && self
                .paid_method
                .as_deref()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("ecash"))
    }

    pub fn is_expired_or_invalid(&self) -> bool {
        let s = self.status.to_ascii_lowercase();
        s == "expired" || s == "invalid"
    }

    /// Effective expiry Unix timestamp (seconds), falling back to `now + 15m` when absent.
    pub fn effective_expiry_unix(&self) -> u64 {
        if let Some(ts) = self.expires_at_unix.filter(|&v| v > 0) {
            return ts;
        }
        if let Some(ref iso) = self.expires_at
            && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(iso.trim())
            && dt.timestamp() > 0
        {
            return dt.timestamp() as u64;
        }
        crate::platform::timestamp::now_secs().saturating_add(900)
    }

    pub fn ecash_mints(&self) -> &[ScruplePayAcceptedMint] {
        self.ecash
            .as_ref()
            .map(|e| e.accepted_mints.as_slice())
            .unwrap_or(&[])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScruplePayEcashReceipt {
    #[serde(default)]
    pub federation_id: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub gross_grains: u64,
    #[serde(default)]
    pub fee_grains: u64,
    #[serde(default)]
    pub net_grains: u64,
    #[serde(default)]
    pub settled_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct ScruplePayEcashSubmitResponse {
    #[serde(default)]
    pub invoice: Option<ScruplePayCheckoutSnapshot>,
    #[serde(default)]
    pub receipt: Option<ScruplePayEcashReceipt>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ScruplePayNestedError {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub receipt: Option<ScruplePayEcashReceipt>,
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum ScruplePayErrorField {
    Nested(ScruplePayNestedError),
    Flat(String),
}

#[derive(Clone, Debug, Deserialize)]
struct ScruplePayErrorBody {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub error: Option<ScruplePayErrorField>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub receipt: Option<ScruplePayEcashReceipt>,
    #[serde(default)]
    pub request_id: Option<String>,
}

impl ScruplePayErrorBody {
    fn code(&self) -> Option<String> {
        let nested = match self.error.as_ref() {
            Some(ScruplePayErrorField::Nested(n)) => n.code.as_deref(),
            _ => None,
        };
        nested
            .or(self.code.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn message(&self) -> Option<String> {
        let from_err = match self.error.as_ref() {
            Some(ScruplePayErrorField::Nested(n)) => n.message.as_deref(),
            Some(ScruplePayErrorField::Flat(s)) => Some(s.as_str()),
            None => None,
        };
        from_err
            .or(self.message.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn receipt(&self) -> Option<ScruplePayEcashReceipt> {
        match self.error.as_ref() {
            Some(ScruplePayErrorField::Nested(n)) if n.receipt.is_some() => n.receipt.clone(),
            _ => self.receipt.clone(),
        }
    }

    fn request_id(&self) -> Option<String> {
        let nested_rcpt = match self.error.as_ref() {
            Some(ScruplePayErrorField::Nested(n)) => {
                n.receipt
                    .as_ref()
                    .map(|r| r.request_id.as_str())
                    .or(n.request_id.as_deref())
            }
            _ => None,
        };
        nested_rcpt
            .or_else(|| self.receipt.as_ref().map(|r| r.request_id.as_str()))
            .or(self.request_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
}

/// Structured outcome of submitting a ScruplePay eCash checkout payment.
#[derive(Clone, Debug)]
pub enum ScruplePayEcashOutcome {
    Settled {
        snapshot: Option<Box<ScruplePayCheckoutSnapshot>>,
        receipt: Option<ScruplePayEcashReceipt>,
        reconciled_after_timeout: bool,
    },
    ConflictAfterSwap {
        request_id: String,
        detail: String,
    },
    RejectedAndReclaimed {
        code: String,
        detail: String,
        reclaimed_grains: u64,
    },
    RejectedReclaimPending {
        code: String,
        detail: String,
        reclaim_error: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
struct StoreProbeResponse {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub store_name: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

#[cfg(feature = "marketplace")]
#[derive(Clone, Debug, Deserialize)]
pub struct CreatedMerchantInvoice {
    pub id: String,
    #[serde(default)]
    pub checkout_url: Option<String>,
}

fn validate_invoice_id(invoice_id: &str) -> Result<String, String> {
    let trimmed = invoice_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid ScruplePay invoice ID".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_store_id(store_id: &str) -> Result<String, String> {
    let trimmed = store_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid ScruplePay store ID".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validate a ScruplePay origin URL strictly against mainnet HTTPS/Tor & SSRF rules.
pub fn validate_scruplepay_origin(origin: &str) -> Result<String, String> {
    let allow_onion = crate::platform::http::is_proxy_active();
    validate_untrusted_gateway_url(origin, GatewayUrlPolicy::strict_mainnet(allow_onion))
        .map_err(|e| format!("Invalid ScruplePay origin: {e}"))
}

/// Execute a bounded, zero-redirect, DNS-pinned (on native) HTTP JSON request to ScruplePay.
async fn scruplepay_http_json(
    method: &str,
    url: &str,
    body_json: Option<&str>,
    bearer_token: Option<&str>,
) -> Result<(u16, Vec<u8>), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let (status, _retry, body) = crate::platform::http::send_no_redirect_wasm_with_auth(
            method,
            url,
            body_json,
            bearer_token,
            CHECKOUT_HTTP_TIMEOUT,
            MAX_SCRUPLEPAY_JSON_BYTES,
        )
        .await
        .map_err(|e| {
            let low = e.to_ascii_lowercase();
            if low.contains("failed to fetch") || low.contains("typeerror") || low.contains("cors") {
                format!(
                    "Browser could not reach ScruplePay endpoint ({e}). Ensure the server allows CORS or try the Desktop/Android FOSS app."
                )
            } else {
                e
            }
        })?;
        Ok((status, body))
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let parsed = url::Url::parse(url).map_err(|e| format!("Invalid ScruplePay URL: {e}"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "ScruplePay URL missing host".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let client = if host.ends_with(".onion") {
            if !crate::platform::http::is_proxy_active() {
                return Err(
                    "Tor/SOCKS5 proxy must be enabled to reach .onion ScruplePay hosts".into(),
                );
            }
            crate::platform::http::http_client()?
        } else if crate::platform::http::is_full_proxy_active() {
            // Route through SOCKS5h remote DNS without leaking hostnames via host OS clearnet DNS.
            crate::platform::http::http_client()?
        } else {
            let addrs = crate::platform::http::resolve_and_validate_public_host(
                host,
                port,
                is_non_public_ip,
            )
            .await?;
            crate::platform::http::pinned_http_client(host, &addrs, false, CHECKOUT_HTTP_TIMEOUT)?
        };

        let mut req = match method {
            "POST" => client.post(url),
            _ => client.get(url),
        };
        if let Some(body) = body_json {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        if let Some(tok) = bearer_token {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        let mut resp = req
            .send()
            .await
            .map_err(|e| format!("ScruplePay request failed: {e}"))?;
        let status = resp.status().as_u16();
        if let Some(cl) = resp.content_length()
            && cl > MAX_SCRUPLEPAY_JSON_BYTES as u64
        {
            return Err(format!(
                "ScruplePay response exceeds maximum allowed size ({cl} > {MAX_SCRUPLEPAY_JSON_BYTES} bytes)"
            ));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Failed reading ScruplePay response: {e}"))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_SCRUPLEPAY_JSON_BYTES {
                return Err(format!(
                    "ScruplePay response exceeded maximum allowed size ({MAX_SCRUPLEPAY_JSON_BYTES} bytes)"
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok((status, buf))
    }
}

/// Fetch `GET <origin>/api/v1/checkout/<invoice_id>` with strict SSRF, zero-redirect, and `256 KiB` cap.
pub async fn fetch_checkout_snapshot(
    origin: &str,
    invoice_id: &str,
) -> Result<ScruplePayCheckoutSnapshot, String> {
    let canon_origin = validate_scruplepay_origin(origin)?;
    let clean_id = validate_invoice_id(invoice_id)?;
    let url = format!("{canon_origin}/api/v1/checkout/{clean_id}");
    let (status, body) = scruplepay_http_json("GET", &url, None, None).await?;
    if (300..400).contains(&status) {
        return Err(format!(
            "Blocked HTTP {status} redirect from ScruplePay checkout server"
        ));
    }
    if !(200..300).contains(&status) {
        let msg = parse_error_summary(&body, status);
        return Err(msg);
    }
    let snap: ScruplePayCheckoutSnapshot = serde_json::from_slice(&body)
        .map_err(|e| format!("Malformed ScruplePay checkout JSON: {e}"))?;
    if let Some(ref addr) = snap.payment_address
        && !addr.trim().is_empty()
    {
        let (hrp, _, _) = parse_scruple_l1_address(addr.trim())
            .map_err(|e| format!("Checkout returned invalid Bech32m L1 address: {e}"))?;
        if hrp != "xsl" {
            return Err(format!(
                "Checkout returned non-mainnet Scruple address prefix '{hrp}'"
            ));
        }
    }
    Ok(snap)
}

fn parse_error_summary(body: &[u8], status: u16) -> String {
    if let Ok(eb) = serde_json::from_slice::<ScruplePayErrorBody>(body) {
        let code = eb.code().unwrap_or_default();
        let msg = eb.message().unwrap_or_else(|| format!("HTTP {status}"));
        if code.is_empty() {
            format!("ScruplePay error (HTTP {status}): {msg}")
        } else {
            format!("ScruplePay {code} (HTTP {status}): {msg}")
        }
    } else {
        format!("ScruplePay returned HTTP {status}")
    }
}

/// Returns `true` when `code` is a definite pre-swap ScruplePay rejection (customer token untouched).
pub(crate) fn is_definite_preswap_rejection(code: &str, status: u16) -> bool {
    matches!(
        code,
        "ECASH_UNDERPAID"
            | "INVOICE_EXPIRED"
            | "INVOICE_ALREADY_PAID"
            | "ECASH_UNTRUSTED_MINT"
            | "ECASH_LOCKED_TOKEN_UNSUPPORTED"
            | "ECASH_INVALID_TOKEN"
            | "ECASH_NOT_ENABLED"
            | "INVOICE_NOT_PAYABLE"
            | "INVOICE_NOT_FOUND"
    ) || status == 400
        || status == 404
}

fn is_already_spent_reclaim_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("4002")
        || low.contains("already spent")
        || low.contains("already been claimed")
        || low.contains("already claimed")
        || low.contains("double spend")
}

/// One-tap ScruplePay eCash checkout settlement with exact failure & timeout reconciliation (`P2-1`):
/// - Runs inside a detached root task (`P0-24`) so closing the modal mid-flight NEVER strands funds.
/// - Mints an unlocked bearer `scashA...` token for exact `amount_grains` (auto-consolidating into 1 note on active tree).
/// - Submits `POST <origin>/api/v1/checkout/<invoice_id>/ecash` with zero redirects.
/// - Auto-reclaims on definite pre-swap rejection, polls-then-reclaims on ambiguous timeout/5xx,
///   archives `409 ECASH_CONFLICT_AFTER_SWAP` receipt IDs, and logs settled cryptographic receipts into Activity.
pub async fn submit_checkout_ecash_payment(
    origin: String,
    invoice_id: String,
    fed_id_hex: String,
    amount_grains: u64,
    memo: String,
) -> Result<ScruplePayEcashOutcome, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruplepay_submit_ecash", async move {
        let canon_origin = validate_scruplepay_origin(&origin)?;
        let clean_id = validate_invoice_id(&invoice_id)?;
        if amount_grains == 0 {
            return Err("Invoice amount must be greater than 0 grains".into());
        }

        // 1. Construct unlocked bearer token for exact `amount_grains` (`send_ecash_bearer_typed`
        //    auto-consolidates if needed and outputs a 1-note unlocked bearer token on active tree).
        let sent = super::init::send_ecash_bearer_typed(
            Some(fed_id_hex.as_str()),
            amount_grains,
            &memo,
        )
        .await
        .map_err(|e| e.to_string())?;

        // 2. Submit bearer token to `POST /api/v1/checkout/{id}/ecash` with zero redirects.
        let post_url = format!("{canon_origin}/api/v1/checkout/{clean_id}/ecash");
        let payload = serde_json::json!({ "token": sent.token }).to_string();
        let http_res = scruplepay_http_json("POST", &post_url, Some(&payload), None).await;

        match http_res {
            Ok((status, body)) if (200..300).contains(&status) => {
                let parsed = serde_json::from_slice::<ScruplePayEcashSubmitResponse>(&body).ok();
                let receipt = parsed.as_ref().and_then(|r| r.receipt.clone());
                let snapshot = parsed.and_then(|r| r.invoice);
                if let Some(ref rcpt) = receipt {
                    record_scruplepay_receipt_activity(
                        session_gen,
                        &canon_origin,
                        &clean_id,
                        rcpt,
                        false,
                    )
                    .await;
                }
                Ok(ScruplePayEcashOutcome::Settled {
                    snapshot: snapshot.map(Box::new),
                    receipt,
                    reconciled_after_timeout: false,
                })
            }
            Ok((status, body)) => {
                let eb = serde_json::from_slice::<ScruplePayErrorBody>(&body).ok();
                let code = eb
                    .as_ref()
                    .and_then(ScruplePayErrorBody::code)
                    .unwrap_or_else(|| format!("HTTP_{status}"));
                let detail = parse_error_summary(&body, status);

                // Case 3: `409 ECASH_CONFLICT_AFTER_SWAP` — archive receipt.request_id for refund.
                if status == 409 && code == "ECASH_CONFLICT_AFTER_SWAP" {
                    let req_id = eb
                        .as_ref()
                        .and_then(ScruplePayErrorBody::request_id)
                        .unwrap_or_else(|| format!("conflict_{clean_id}"));
                    let rcpt = eb
                        .as_ref()
                        .and_then(ScruplePayErrorBody::receipt)
                        .unwrap_or(ScruplePayEcashReceipt {
                            federation_id: sent.fed_id_hex.clone(),
                            request_id: req_id.clone(),
                            gross_grains: amount_grains,
                            fee_grains: sent.fee_grains,
                            net_grains: amount_grains.saturating_sub(sent.fee_grains),
                            settled_at: None,
                        });
                    record_scruplepay_receipt_activity(
                        session_gen,
                        &canon_origin,
                        &clean_id,
                        &rcpt,
                        true,
                    )
                    .await;
                    return Ok(ScruplePayEcashOutcome::ConflictAfterSwap {
                        request_id: req_id,
                        detail,
                    });
                }

                // Case 1: Definite pre-swap rejection -> auto-reclaim bearer token immediately.
                if is_definite_preswap_rejection(&code, status) {
                    return match super::init::receive_ecash_token(&sent.token).await {
                        Ok(note) => Ok(ScruplePayEcashOutcome::RejectedAndReclaimed {
                            code,
                            detail,
                            reclaimed_grains: note.amount,
                        }),
                        Err(reclaim_err) => Ok(ScruplePayEcashOutcome::RejectedReclaimPending {
                            code,
                            detail,
                            reclaim_error: reclaim_err,
                        }),
                    };
                }

                // Case 2: Ambiguous 5xx / 409 / unknown -> poll GET /checkout/{id} (2 retries) first!
                reconcile_ambiguous_ecash_checkout(
                    session_gen,
                    &canon_origin,
                    &clean_id,
                    &sent.token,
                    &sent.fed_id_hex,
                    amount_grains,
                    &code,
                    &detail,
                )
                .await
            }
            Err(net_err) => {
                // Case 2: Ambiguous network timeout / disconnect -> poll GET /checkout/{id} first!
                reconcile_ambiguous_ecash_checkout(
                    session_gen,
                    &canon_origin,
                    &clean_id,
                    &sent.token,
                    &sent.fed_id_hex,
                    amount_grains,
                    "NETWORK_TIMEOUT",
                    &net_err,
                )
                .await
            }
        }
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_ambiguous_ecash_checkout(
    session_gen: u64,
    origin: &str,
    invoice_id: &str,
    raw_token: &str,
    fed_id_hex: &str,
    amount_grains: u64,
    code: &str,
    detail: &str,
) -> Result<ScruplePayEcashOutcome, String> {
    // Step 2a: Poll `GET /checkout/{id}` up to 2 times in case merchant settled right as connection dropped.
    for attempt in 0..2u32 {
        if attempt > 0 {
            crate::platform::timer::sleep_ms(750).await;
        }
        if let Ok(snap) = fetch_checkout_snapshot(origin, invoice_id).await
            && snap.is_settled_by_ecash()
        {
            let synthetic = ScruplePayEcashReceipt {
                federation_id: fed_id_hex.to_string(),
                request_id: format!("settled_{invoice_id}"),
                gross_grains: amount_grains,
                fee_grains: 0,
                net_grains: amount_grains,
                settled_at: None,
            };
            record_scruplepay_receipt_activity(session_gen, origin, invoice_id, &synthetic, false)
                .await;
            return Ok(ScruplePayEcashOutcome::Settled {
                snapshot: Some(Box::new(snap)),
                receipt: Some(synthetic),
                reconciled_after_timeout: true,
            });
        }
    }

    // Step 2b: Invoice not yet reported settled -> attempt bearer token auto-reclaim.
    match super::init::receive_ecash_token(raw_token).await {
        Ok(note) => Ok(ScruplePayEcashOutcome::RejectedAndReclaimed {
            code: code.to_string(),
            detail: detail.to_string(),
            reclaimed_grains: note.amount,
        }),
        Err(reclaim_err) if is_already_spent_reclaim_err(&reclaim_err) => {
            // Step 2c: Reclaim returned 4002/already-spent -> poll GET /checkout/{id} one final time
            // to distinguish late settlement from conflict-after-swap!
            if let Ok(snap) = fetch_checkout_snapshot(origin, invoice_id).await
                && snap.is_settled_by_ecash()
            {
                let synthetic = ScruplePayEcashReceipt {
                    federation_id: fed_id_hex.to_string(),
                    request_id: format!("settled_{invoice_id}"),
                    gross_grains: amount_grains,
                    fee_grains: 0,
                    net_grains: amount_grains,
                    settled_at: None,
                };
                record_scruplepay_receipt_activity(
                    session_gen,
                    origin,
                    invoice_id,
                    &synthetic,
                    false,
                )
                .await;
                return Ok(ScruplePayEcashOutcome::Settled {
                    snapshot: Some(Box::new(snap)),
                    receipt: Some(synthetic),
                    reconciled_after_timeout: true,
                });
            }
            Ok(ScruplePayEcashOutcome::ConflictAfterSwap {
                request_id: format!("conflict_{invoice_id}"),
                detail: format!(
                    "Token was spent on the mint during an ambiguous response ({detail}), but the checkout server has not marked invoice {invoice_id} settled. Contact the merchant with invoice ID {invoice_id}."
                ),
            })
        }
        Err(reclaim_err) => Ok(ScruplePayEcashOutcome::RejectedReclaimPending {
            code: code.to_string(),
            detail: detail.to_string(),
            reclaim_error: format!(
                "{reclaim_err} (your outgoing bearer token remains saved under Spending → Waiting for 1-tap Reclaim)"
            ),
        }),
    }
}

async fn record_scruplepay_receipt_activity(
    session_gen: u64,
    origin: &str,
    invoice_id: &str,
    receipt: &ScruplePayEcashReceipt,
    conflict: bool,
) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    let memo = if conflict {
        format!(
            "ScruplePay conflict-after-swap ({origin}, invoice {invoice_id}, receipt {})",
            receipt.request_id
        )
    } else {
        format!(
            "ScruplePay checkout settled ({origin}, invoice {invoice_id}, receipt {})",
            receipt.request_id
        )
    };
    if let ScrupleWorkerOutcome::Ok {
        response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snapshot) },
    } = call_scruple_engine(ScrupleWorkerRequest::RecordActivityDedup {
        record: EcashTxRecord {
            id: format!("scruplepay:{invoice_id}:{}", receipt.request_id),
            kind: EcashTxKind::SendBearer,
            fed_id_hex: receipt.federation_id.clone(),
            amount_grains: receipt.gross_grains,
            fee_grains: receipt.fee_grains,
            timestamp: crate::platform::timestamp::now_secs(),
            memo,
            reference: Some(receipt.request_id.clone()),
            counterparty_pubkey: None,
        },
    })
    .await
        && auth_store::session_current(session_gen)
    {
        apply_snapshot_to_signals(*snapshot);
    }
}

/// One-tap ScruplePay L1 On-Chain checkout payment (strict Bech32m + `fast_fluff = true` for 0-conf POS).
pub async fn pay_checkout_l1(
    payment_address: &str,
    amount_grains: u64,
) -> Result<OnChainSendResult, String> {
    let (hrp, _, _) = parse_scruple_l1_address(payment_address.trim())?;
    if hrp != "xsl" {
        return Err("Only mainnet Scruple Bech32m addresses (xsl1...) are supported".into());
    }
    super::init::send_l1_with_options(payment_address.trim(), amount_grains, None, true).await
}

/// Handle returned by [`start_checkout_sse_stream`] — dropping or calling `stop()` aborts the
/// live SSE connection immediately (used on modal close/unmount).
pub struct ScruplePaySseHandle {
    cancelled: Arc<AtomicBool>,
}

impl ScruplePaySseHandle {
    pub fn stop(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl Drop for ScruplePaySseHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stream live invoice status updates from `GET <origin>/api/v1/checkout/<invoice_id>/events` (`P2-1`):
/// - Web WASM: browser `EventSource` with `64 KiB` payload cap and hard lifetime `expires_at + 15m`
/// - Native: `crates/platform/src/http.rs::streaming_http_client()` with strict zero-redirect,
///   `64 KiB` line buffer cap, and hard lifetime `expires_at + 15m`.
pub fn start_checkout_sse_stream<F>(
    origin: String,
    invoice_id: String,
    expires_at_unix: u64,
    mut on_snapshot: F,
) -> ScruplePaySseHandle
where
    F: FnMut(ScruplePayCheckoutSnapshot) + 'static,
{
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancelled);
    let hard_deadline_unix = expires_at_unix.saturating_add(SCRUPLEPAY_SSE_POST_EXPIRY_GRACE_SECS);

    #[cfg(target_arch = "wasm32")]
    {
        crate::platform::spawn::spawn_forever_catch_unwind("scruplepay_sse_wasm", async move {
            use js_sys::{Array, Function, Reflect};
            use wasm_bindgen::closure::Closure;
            use wasm_bindgen::{JsCast, JsValue};
            use web_sys::{EventTarget, MessageEvent};

            let Ok(canon_origin) = validate_scruplepay_origin(&origin) else {
                return;
            };
            let Ok(clean_id) = validate_invoice_id(&invoice_id) else {
                return;
            };
            let sse_url = format!("{canon_origin}/api/v1/checkout/{clean_id}/events");
            let Ok(es_ctor_val) = Reflect::get(&js_sys::global(), &JsValue::from_str("EventSource"))
            else {
                return;
            };
            let Ok(es_ctor) = es_ctor_val.dyn_into::<Function>() else {
                return;
            };
            let args = Array::of1(&JsValue::from_str(&sse_url));
            let Ok(es_val) = Reflect::construct(&es_ctor, &args) else {
                return;
            };
            let Ok(es_target) = es_val.clone().dyn_into::<EventTarget>() else {
                return;
            };
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<ScruplePayCheckoutSnapshot>();
            let tx_inv = tx.clone();
            let on_inv = Closure::wrap(Box::new(move |ev: MessageEvent| {
                if let Some(s) = ev.data().as_string()
                    && s.len() <= MAX_SCRUPLEPAY_SSE_LINE_BYTES
                    && let Ok(snap) = serde_json::from_str::<ScruplePayCheckoutSnapshot>(&s)
                {
                    let _ = tx_inv.unbounded_send(snap);
                }
            }) as Box<dyn FnMut(MessageEvent)>);
            let _ = es_target
                .add_event_listener_with_callback("invoice", on_inv.as_ref().unchecked_ref());
            let _ = es_target
                .add_event_listener_with_callback("message", on_inv.as_ref().unchecked_ref());

            loop {
                if cancel_flag.load(Ordering::SeqCst)
                    || crate::platform::timestamp::now_secs() >= hard_deadline_unix
                {
                    break;
                }
                use futures::FutureExt;
                use futures::StreamExt;
                let next_ev = rx.next().fuse();
                let tick = crate::platform::timer::sleep_ms(1000).fuse();
                futures::pin_mut!(next_ev, tick);
                futures::select! {
                    maybe_snap = next_ev => {
                        match maybe_snap {
                            Some(snap) => {
                                let done = snap.is_settled() || snap.is_expired_or_invalid();
                                on_snapshot(snap);
                                if done {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = tick => {}
                }
            }
            let _ = es_target
                .remove_event_listener_with_callback("invoice", on_inv.as_ref().unchecked_ref());
            let _ = es_target
                .remove_event_listener_with_callback("message", on_inv.as_ref().unchecked_ref());
            if let Ok(close_fn_val) = Reflect::get(&es_val, &JsValue::from_str("close"))
                && let Ok(close_fn) = close_fn_val.dyn_into::<Function>()
            {
                let _ = close_fn.call0(&es_val);
            }
            drop(on_inv);
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::platform::spawn::spawn_forever_catch_unwind("scruplepay_sse_native", async move {
            let Ok(canon_origin) = validate_scruplepay_origin(&origin) else {
                return;
            };
            let Ok(clean_id) = validate_invoice_id(&invoice_id) else {
                return;
            };
            let sse_url = format!("{canon_origin}/api/v1/checkout/{clean_id}/events");
            let Ok(parsed) = url::Url::parse(&sse_url) else {
                return;
            };
            let Some(host) = parsed.host_str() else {
                return;
            };
            let port = parsed.port_or_known_default().unwrap_or(443);
            let client = if host.ends_with(".onion") || crate::platform::http::is_full_proxy_active() {
                let Ok(c) = crate::platform::http::streaming_http_client() else {
                    return;
                };
                c
            } else {
                let Ok(addrs) = crate::platform::http::resolve_and_validate_public_host(
                    host,
                    port,
                    is_non_public_ip,
                )
                .await
                else {
                    return;
                };
                let Ok(c) = crate::platform::http::pinned_streaming_http_client(host, &addrs) else {
                    return;
                };
                c
            };
            let Ok(mut resp) = client
                .get(&sse_url)
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .send()
                .await
            else {
                return;
            };
            if !resp.status().is_success() {
                return;
            }

            let mut line_buf = Vec::<u8>::new();
            let mut data_accum = String::new();
            while !cancel_flag.load(Ordering::SeqCst)
                && crate::platform::timestamp::now_secs() < hard_deadline_unix
            {
                let chunk = match tokio::time::timeout(Duration::from_secs(20), resp.chunk()).await
                {
                    Ok(Ok(Some(c))) => c,
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) => break,
                    Err(_) => continue,
                };
                for &b in &chunk {
                    if b == b'\n' {
                        let line = String::from_utf8_lossy(&line_buf)
                            .trim_end_matches('\r')
                            .to_string();
                        line_buf.clear();
                        if line.is_empty() {
                            if !data_accum.is_empty() {
                                if let Ok(snap) =
                                    serde_json::from_str::<ScruplePayCheckoutSnapshot>(&data_accum)
                                {
                                    let done = snap.is_settled() || snap.is_expired_or_invalid();
                                    on_snapshot(snap);
                                    if done {
                                        return;
                                    }
                                }
                                data_accum.clear();
                            }
                        } else if let Some(rest) = line.strip_prefix("data:") {
                            let piece = rest.trim_start();
                            if data_accum.len().saturating_add(piece.len())
                                <= MAX_SCRUPLEPAY_SSE_LINE_BYTES
                            {
                                if !data_accum.is_empty() {
                                    data_accum.push('\n');
                                }
                                data_accum.push_str(piece);
                            } else {
                                data_accum.clear();
                            }
                        }
                    } else if line_buf.len() < MAX_SCRUPLEPAY_SSE_LINE_BYTES {
                        line_buf.push(b);
                    } else {
                        // Oversized line -> drop cleanly rather than unbounded memory growth.
                        line_buf.clear();
                    }
                }
            }
        });
    }

    ScruplePaySseHandle { cancelled }
}

// ===========================================================================
// Optional Merchant ScruplePay Store Connector (`P2-2`)
// ===========================================================================

/// Probe and persist an encrypted Merchant ScruplePay Store Connector (`P2-2`).
///
/// Validates HTTPS-only `base_url` (or `.onion` via Tor), checks `api_key.starts_with("sp_")`,
/// probes `GET /api/v1/stores/{store_id}` rejecting unexpected over-privileged admin scopes,
/// and saves credentials strictly inside the encrypted eCash vault.
pub async fn save_merchant_scruplepay_connector(
    base_url: String,
    store_id: String,
    api_key: String,
) -> Result<ScruplePayMerchantSummary, String> {
    let session_gen = auth_store::session_generation();
    let canon_url = validate_scruplepay_origin(&base_url)?;
    let clean_store_id = validate_store_id(&store_id)?;
    let clean_key = api_key.trim().to_string();
    if !clean_key.starts_with("sp_") || clean_key.len() < 12 {
        return Err(
            "ScruplePay Merchant API key must be a scoped store key starting with 'sp_'".into(),
        );
    }

    let probe_url = format!("{canon_url}/api/v1/stores/{clean_store_id}");
    let (status, body) = scruplepay_http_json("GET", &probe_url, None, Some(&clean_key)).await?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Could not verify ScruplePay store connector ({})",
            parse_error_summary(&body, status)
        ));
    }

    let probed = serde_json::from_slice::<StoreProbeResponse>(&body).ok();
    if let Some(scopes) = probed.as_ref().and_then(|p| p.scopes.as_ref()) {
        const ALLOWED_SCOPES: &[&str] = &["invoices:write", "invoices:read", "store:read"];
        let unexpected: Vec<&str> = scopes
            .iter()
            .map(String::as_str)
            .filter(|s| !ALLOWED_SCOPES.contains(s))
            .collect();
        if !unexpected.is_empty() {
            return Err(format!(
                "API key has over-privileged scope(s) ({}). Create a least-privilege key scoped strictly to invoices:write, invoices:read, and store:read.",
                unexpected.join(", ")
            ));
        }
    }

    let store_name = probed.and_then(|p| p.name.or(p.store_name));
    let record = ScruplePayMerchantConnectorRecord {
        base_url: canon_url.clone(),
        store_id: clean_store_id.clone(),
        api_key: clean_key,
        store_name: store_name.clone(),
    };
    let summary = ScruplePayMerchantSummary {
        base_url: canon_url,
        store_id: clean_store_id,
        store_name,
    };

    if !auth_store::session_current(session_gen) {
        return Err("Account session changed while saving ScruplePay connector".into());
    }
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::SetScruplePayMerchantConnector {
            record: Some(record),
        },
        apply_snapshot_to_signals,
    )
    .await
    .map_err(|e| record_scruple_error(&e))?;
    if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
        && auth_store::session_current(session_gen)
    {
        apply_snapshot_to_signals(*snapshot);
    }
    Ok(summary)
}

/// Remove the encrypted Merchant ScruplePay Connector from the vault.
pub async fn clear_merchant_scruplepay_connector() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".into());
    }
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::SetScruplePayMerchantConnector { record: None },
        apply_snapshot_to_signals,
    )
    .await
    .map_err(|e| record_scruple_error(&e))?;
    if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
        && auth_store::session_current(session_gen)
    {
        apply_snapshot_to_signals(*snapshot);
    }
    Ok(())
}

/// Create a live ScruplePay invoice (`POST /api/v1/stores/{store_id}/invoices`) for a Marketplace
/// order using the merchant's encrypted vault connector, returning the hosted `https://<host>/i/<id>` URL.
#[cfg(feature = "marketplace")]
pub async fn create_merchant_scruplepay_invoice(
    order_id: &str,
    amount_grains: u64,
    description: &str,
) -> Result<(String, String), String> {
    if amount_grains < 2 {
        return Err("ScruplePay invoice amount must be at least 2 grains".into());
    }
    let connector = match call_scruple_engine_result(
        ScrupleWorkerRequest::GetScruplePayMerchantConnector,
        apply_snapshot_to_signals,
    )
    .await
    .map_err(|e| e.to_string())?
    {
        ScrupleWorkerResponse::ScruplePayMerchantConnector { record: Some(rec) } => rec,
        _ => {
            return Err(
                "No Merchant ScruplePay Connector configured (set it up in Scruple Wallet → Settings)"
                    .to_string(),
            );
        }
    };
    let canon_url = validate_scruplepay_origin(&connector.base_url)?;
    let clean_store_id = validate_store_id(&connector.store_id)?;
    let url = format!("{canon_url}/api/v1/stores/{clean_store_id}/invoices");
    let methods: Vec<&str> = if amount_grains >= nostrblue_protocol::scruple_types::L1_DUST_FLOOR_GRAINS {
        vec!["ecash", "onchain"]
    } else {
        vec!["ecash"]
    };
    let payload = serde_json::json!({
        "amount_grains": amount_grains,
        "order_id": order_id,
        "description": description,
        "payment_methods": methods,
        "default_payment_method": "ecash",
        "expiry_secs": 900,
    })
    .to_string();

    let (status, body) =
        scruplepay_http_json("POST", &url, Some(&payload), Some(&connector.api_key)).await?;
    if !(200..300).contains(&status) {
        return Err(parse_error_summary(&body, status));
    }
    let created: CreatedMerchantInvoice = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid ScruplePay invoice creation response: {e}"))?;
    let clean_inv = validate_invoice_id(&created.id)?;
    let checkout_url = created
        .checkout_url
        .filter(|u| {
            nostrblue_protocol::scruple_uri::parse_scruple_input(u)
                .ok()
                .is_some_and(|p| {
                    matches!(
                        p,
                        nostrblue_protocol::scruple_uri::ParsedScrupleInput::ScruplePayCheckoutUrl { .. }
                    )
                })
        })
        .unwrap_or_else(|| format!("{canon_url}/i/{clean_inv}"));
    Ok((clean_inv, checkout_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_preswap_rejections_distinct_from_conflict_after_swap() {
        assert!(is_definite_preswap_rejection("ECASH_UNDERPAID", 400));
        assert!(is_definite_preswap_rejection("INVOICE_EXPIRED", 409));
        assert!(is_definite_preswap_rejection("ECASH_UNTRUSTED_MINT", 400));
        assert!(is_definite_preswap_rejection(
            "ECASH_LOCKED_TOKEN_UNSUPPORTED",
            400
        ));
        assert!(!is_definite_preswap_rejection(
            "ECASH_CONFLICT_AFTER_SWAP",
            409
        ));
        assert!(!is_definite_preswap_rejection("INTERNAL_ERROR", 500));
    }

    #[test]
    fn rejects_invalid_scruplepay_origin_and_invoice_ids() {
        assert!(validate_scruplepay_origin("http://pay.example.com").is_err());
        assert!(validate_scruplepay_origin("https://127.0.0.1:8443").is_err());
        assert!(validate_scruplepay_origin("https://user:pass@pay.example.com").is_err());
        assert_eq!(
            validate_scruplepay_origin("https://pay.example.com/").unwrap(),
            "https://pay.example.com"
        );
        assert!(validate_invoice_id("../admin").is_err());
        assert!(validate_invoice_id("inv_8f3a2c9e").is_ok());
    }

    #[test]
    fn parses_nested_and_flat_scruplepay_409_error_envelopes() {
        let nested_conflict = br#"{
            "error": {
                "code": "ECASH_CONFLICT_AFTER_SWAP",
                "message": "Invoice already settled via onchain while ecash swap completed",
                "request_id": "req_refund_123",
                "receipt": {
                    "federation_id": "abcd",
                    "request_id": "req_receipt_999",
                    "gross_grains": 10000,
                    "fee_grains": 10,
                    "net_grains": 9990
                }
            }
        }"#;
        let eb: ScruplePayErrorBody =
            serde_json::from_slice(nested_conflict).expect("nested 409 parses");
        assert_eq!(eb.code().as_deref(), Some("ECASH_CONFLICT_AFTER_SWAP"));
        assert_eq!(eb.request_id().as_deref(), Some("req_receipt_999"));
        assert!(eb.receipt().is_some());
        assert!(!is_definite_preswap_rejection(
            eb.code().as_deref().unwrap(),
            409
        ));

        let nested_already_paid = br#"{
            "error": {
                "code": "INVOICE_ALREADY_PAID",
                "message": "Invoice was already paid"
            }
        }"#;
        let eb2: ScruplePayErrorBody =
            serde_json::from_slice(nested_already_paid).expect("nested already paid parses");
        assert_eq!(eb2.code().as_deref(), Some("INVOICE_ALREADY_PAID"));
        assert!(is_definite_preswap_rejection(
            eb2.code().as_deref().unwrap(),
            409
        ));

        let flat_legacy = br#"{"code":"INVOICE_EXPIRED","error":"Expired","request_id":"r1"}"#;
        let eb3: ScruplePayErrorBody =
            serde_json::from_slice(flat_legacy).expect("flat legacy parses");
        assert_eq!(eb3.code().as_deref(), Some("INVOICE_EXPIRED"));
        assert_eq!(eb3.message().as_deref(), Some("Expired"));
        assert_eq!(eb3.request_id().as_deref(), Some("r1"));
    }

    #[test]
    fn settled_by_ecash_rejects_onchain_settled_snapshot() {
        let onchain_snap: ScruplePayCheckoutSnapshot = serde_json::from_str(
            r#"{"id":"inv_1","status":"settled","paid_method":"onchain"}"#,
        )
        .unwrap();
        assert!(onchain_snap.is_settled());
        assert!(!onchain_snap.is_settled_by_ecash());

        let ecash_snap: ScruplePayCheckoutSnapshot = serde_json::from_str(
            r#"{"id":"inv_2","status":"settled","paid_method":"ecash"}"#,
        )
        .unwrap();
        assert!(ecash_snap.is_settled_by_ecash());
    }
}
