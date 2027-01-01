//! Payment requests (NUT-18)
//!
//! Functions for creating and paying payment requests.
//! Supports both Nostr transport (NIP-17 gift wrap) and HTTP transport.
//!
//! Uses `nostrblue_protocol`'s pure-Rust NUT-18/NUT-26 payment-request codec
//! and dispatches proof swaps/sends to the Cashu engine sidecar.
use dioxus::prelude::*;
use nostr::prelude::PublicKey;
use nostrblue_protocol::cashu_types::{
    decode_cashu_token_offline, format_cashu_amount, is_auth_unit, normalize_cashu_unit,
    CashuCurrencyUnit, CashuProofDto, CashuWorkerRequest, CashuWorkerResponse,
};
pub use nostrblue_protocol::nips::cashu_req::{
    CashuPaymentRequest as PaymentRequest, CashuSupportedMethod as SupportedMethod,
    CashuTransport as Transport, CashuTransportType as TransportType,
};
use std::collections::HashMap;
use std::str::FromStr;

use crate::platform::http::http_client;
/// Error message returned when a payment request is cancelled by the user.
/// This is NOT an error condition - it indicates a clean shutdown.
pub const PAYMENT_CANCELLED_MSG: &str = "Payment request cancelled";
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, collect_p2pk_signing_keys_hex, ensure_mint_in_engine,
    get_non_spent_proofs_for_mint, safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::mint_mgmt::{get_mint_unit_spendable_balance, get_mints};
use super::proofs::{dto_to_proof_data, proof_data_to_dto, register_proofs_in_event_map};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};
use super::signals::{
    try_acquire_mint_lock, PAYMENT_REQUEST_PROGRESS, PENDING_PAYMENT_REQUESTS, WALLET_TOKENS,
};
use super::types::{
    NostrPaymentWaitInfo, PaymentRequestProgress,
    ProofData, TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::utils::format::safe_slice;
use crate::utils::shorten_url;

/// Legacy NUT-18 payment request payload delivered over Nostr NIP-17 or HTTP POST.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PaymentRequestPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memo: Option<String>,
    mint: String,
    unit: String,
    proofs: Vec<serde_json::Value>,
}

/// Incoming NUT-18 payment request payload supporting both:
/// - Modern format: `{"id": "...", "token": "cashuB.../cashuA..."}`
/// - Legacy format: `{"id": "...", "memo": "...", "mint": "...", "unit": "...", "proofs": [...]}`
#[derive(Debug, Clone)]
enum IncomingPaymentPayload {
    Token {
        id: Option<String>,
        token: String,
    },
    Legacy(PaymentRequestPayload),
}

/// Parse an incoming NUT-18 payment payload JSON string, supporting both the
/// modern `{"id", "token"}` format and the legacy `{"id", "memo", "mint", "unit", "proofs"}` format.
///
/// Per NUT-18, a payload MUST NOT combine `token` with legacy payload fields
/// (`mint`, `unit`, `proofs`, `memo`); such mixed payloads are rejected.
fn parse_incoming_payment_payload(raw: &str) -> Result<IncomingPaymentPayload, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid payment payload JSON: {e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "Payment payload must be a JSON object".to_string())?;
    let has_token = obj.get("token").is_some_and(|v| !v.is_null());
    if has_token {
        for legacy_key in ["mint", "unit", "proofs", "memo"] {
            if obj.get(legacy_key).is_some_and(|v| !v.is_null()) {
                return Err(format!(
                    "Payment payload must not combine 'token' with legacy field '{legacy_key}'"
                ));
            }
        }
        let token = obj
            .get("token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Payment payload 'token' must be a non-empty string".to_string())?;
        if token
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("cashu:"))
        {
            return Err("Payment payload 'token' must not include a 'cashu:' URI prefix".to_string());
        }
        let id = match obj.get("id") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(s.clone()),
            Some(_) => return Err("Payment payload 'id' must be a string or null".to_string()),
        };
        return Ok(IncomingPaymentPayload::Token {
            id,
            token: token.to_string(),
        });
    }
    let legacy: PaymentRequestPayload = serde_json::from_value(value)
        .map_err(|e| format!("Invalid legacy payment payload: {e}"))?;
    Ok(IncomingPaymentPayload::Legacy(legacy))
}

/// Create a payment request (NUT-18, default `"sat"` unit).
///
/// Returns the request string (creqA...) and optionally NostrPaymentWaitInfo
/// if Nostr transport is enabled.
pub async fn create_payment_request(
    amount: Option<u64>,
    description: Option<String>,
    use_nostr_transport: bool,
) -> Result<(String, Option<NostrPaymentWaitInfo>), String> {
    create_payment_request_unit(amount, "sat", description, use_nostr_transport).await
}

/// Create a payment request (NUT-18) for any spendable currency unit
/// (e.g. `"sat"`, `"usd"`, `"eur"`, `"msat"`).
pub async fn create_payment_request_unit(
    amount: Option<u64>,
    unit: &str,
    description: Option<String>,
    use_nostr_transport: bool,
) -> Result<(String, Option<NostrPaymentWaitInfo>), String> {
    use nostr::nips::nip19::ToBech32;
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be requested via NUT-18".to_string());
    }
    log::info!(
        "Creating {} payment request: amount={:?}, nostr={}",
        norm_unit,
        amount,
        use_nostr_transport
    );
    let mints = get_mints();
    if mints.is_empty() {
        return Err("No mints available. Add a mint first.".to_string());
    }
    let request_id = uuid::Uuid::new_v4().to_string()[..8].to_string();
    let (transports, nostr_info): (Vec<Transport>, Option<NostrPaymentWaitInfo>) =
        if use_nostr_transport {
            let keys = nostr::key::Keys::generate();
            let relays = crate::services::profile_search::get_user_relays().await;
            if relays.is_empty() {
                return Err("No relays configured for Nostr transport".to_string());
            }
            let relay_urls: Vec<nostr::types::url::RelayUrl> = relays
                .iter()
                .filter_map(|r| nostr::types::url::RelayUrl::parse(r).ok())
                .collect();
            let nprofile = nostr::nips::nip19::Nip19Profile::new(keys.public_key(), relay_urls);
            let nprofile_str = nprofile
                .to_bech32()
                .map_err(|e| format!("Failed to encode nprofile: {}", e))?;
            let transport = Transport {
                _type: TransportType::Nostr,
                target: nprofile_str,
                tags: vec![vec!["n".to_string(), "17".to_string()]],
            };
            let wait_info = NostrPaymentWaitInfo {
                request_id: request_id.clone(),
                secret_key: keys.secret_key().clone(),
                relays,
                pubkey: keys.public_key(),
                expected_amount: amount,
                accepted_mints: mints.iter().map(|m| normalize_mint_url(m)).collect(),
                unit: CashuCurrencyUnit::from_unit_str(&norm_unit),
            };
            (vec![transport], Some(wait_info))
        } else {
            (vec![], None)
        };
    let mint_urls: Vec<String> = mints.iter().map(|m| normalize_mint_url(m)).collect();
    let request = PaymentRequest {
        payment_id: Some(request_id.clone()),
        amount,
        unit: Some(norm_unit),
        single_use: Some(true),
        mints: mint_urls,
        mint_preferred: None,
        supported_methods: Vec::new(),
        description,
        transports,
        nut10: None,
    };
    let request_string = request.to_string();
    if let Some(ref info) = nostr_info {
        PENDING_PAYMENT_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id, info.clone());
    }
    log::info!(
        "Created payment request: {}",
        safe_slice(&request_string, 50)
    );
    Ok((request_string, nostr_info))
}
/// Parse a payment request string (`creqA...` or `creqb1...`).
pub fn parse_payment_request(request_string: &str) -> Result<PaymentRequest, String> {
    let request_string = request_string.trim();
    PaymentRequest::from_str(request_string)
        .map_err(|e| format!("Failed to parse payment request: {}", e))
}
/// Refusal reason for an HTTP-transport payment target that may not be used.
///
/// `transport.target` is attacker-controlled (it is part of the NUT-18 request
/// the user is paying), and the wallet POSTs ecash proofs to it. It is allowed
/// only when it is an absolute `http`/`https` URL whose host is public. The
/// crate-wide `is_public_host` rules reject loopback, unspecified (`0.0.0.0`),
/// RFC 1918, CGNAT, link-local and unique-local hosts of both families —
/// including IPv4-mapped IPv6 literals, which a plain string blocklist lets
/// through — so the wallet cannot be used to probe internal networks (SSRF).
/// Returns `Some(reason)` when the target must be refused, `None` when allowed.
fn payment_transport_url_error(target: &str) -> Option<String> {
    use crate::utils::validation::{is_public_host, parse_http_url};
    const MAX_ECHO: usize = 100;
    let Some(parsed) = parse_http_url(target) else {
        return Some(format!(
            "Payment transport URL is not allowed: must be an absolute https URL: {}",
            safe_slice(target, MAX_ECHO)
        ));
    };
    if parsed.scheme() != "https" {
        return Some(format!(
            "Payment transport URL is not allowed: cleartext http is not permitted for bearer ecash: {}",
            safe_slice(target, MAX_ECHO)
        ));
    }
    if !is_public_host(&parsed) {
        return Some(format!(
            "Payment transport URL is not allowed: private/local addresses are not permitted: {}",
            safe_slice(parsed.host_str().unwrap_or(target), MAX_ECHO)
        ));
    }
    None
}

/// Validate an incoming NUT-18 payment payload against the active request's
/// expectations (`id`, `unit`, `accepted_mints`, non-empty `proofs`, gross amount).
fn validate_incoming_payment_payload(
    payload: &PaymentRequestPayload,
    expected_request_id: &str,
    expected_unit: &CashuCurrencyUnit,
    expected_amount: Option<u64>,
    accepted_mints: &[String],
) -> Result<u64, String> {
    if payload.id.as_deref() != Some(expected_request_id) {
        return Err(format!(
            "Payment payload ID mismatch: expected {:?}, got {:?}",
            Some(expected_request_id),
            payload.id
        ));
    }
    let payload_unit = CashuCurrencyUnit::from_unit_str(&payload.unit);
    if &payload_unit != expected_unit {
        return Err(format!(
            "Payment payload unit mismatch: expected {}, got {}",
            expected_unit, payload.unit
        ));
    }
    if payload.proofs.is_empty() {
        return Err("Payment payload contains no proofs".to_string());
    }
    if !accepted_mints.is_empty()
        && !accepted_mints.iter().any(|m| mint_matches(m, &payload.mint))
    {
        return Err(format!(
            "Payment payload mint {} is not in the accepted mints list",
            payload.mint
        ));
    }
    let mut gross_amount = 0u64;
    for proof in &payload.proofs {
        let amt = proof
            .get("amount")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "Payment payload proof missing numeric amount".to_string())?;
        gross_amount = gross_amount
            .checked_add(amt)
            .ok_or_else(|| "Payment payload amount overflow".to_string())?;
    }
    if let Some(min_amount) = expected_amount
        && gross_amount < min_amount
    {
        return Err(format!(
            "Payment payload amount {} is below requested {}",
            format_cashu_amount(gross_amount, expected_unit.as_str()),
            format_cashu_amount(min_amount, expected_unit.as_str())
        ));
    }
    Ok(gross_amount)
}

/// Resolve the currency unit for a NUT-18 / NUT-26 payment request, failing
/// closed whenever `a` (amount) or `sm` (supported methods) is present without
/// an explicit `u` (unit) per NUT-18 (`P2-25`).
pub(crate) fn resolve_payment_request_unit(request: &PaymentRequest) -> Result<String, String> {
    let explicit_unit = request
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(normalize_cashu_unit);
    match explicit_unit {
        Some(u) => Ok(u),
        None if request.amount.is_some() || !request.supported_methods.is_empty() => Err(
            "Invalid NUT-18 payment request: currency unit ('u') is required when 'a' (amount) or 'sm' (supported methods) is set"
                .to_string(),
        ),
        None => Ok("sat".to_string()),
    }
}

/// Extract `(normalized_mint_url, proof_keyset_ids)` from an incoming NUT-18
/// payment payload so receiver-side validation can compute NUT-02 input fees
/// BEFORE swapping proofs at the mint.
fn extract_incoming_mint_and_keysets(incoming: &IncomingPaymentPayload) -> Option<(String, Vec<String>)> {
    match incoming {
        IncomingPaymentPayload::Legacy(payload) => {
            let ks_ids: Vec<String> = payload
                .proofs
                .iter()
                .filter_map(|p| {
                    p.get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .collect();
            if ks_ids.len() == payload.proofs.len() {
                Some((normalize_mint_url(&payload.mint), ks_ids))
            } else {
                None
            }
        }
        IncomingPaymentPayload::Token { token, .. } => {
            decode_cashu_token_offline(token)
                .ok()
                .map(|d| (normalize_mint_url(&d.mint_url), d.proof_keyset_ids))
        }
    }
}

/// Pure NUT-18 input-fee check: verify `gross_amount - input_fee >= expected_amount`
/// when all proof keyset fees are known (`P2-25`).
fn verify_gross_minus_input_fees(
    gross_amount: u64,
    proof_keyset_ids: &[String],
    keysets: &[nostrblue_protocol::cashu_types::CashuKeysetInfoDto],
    expected_amount: Option<u64>,
    unit: &CashuCurrencyUnit,
) -> Result<u64, String> {
    let fee_by_id: HashMap<&str, u64> = keysets
        .iter()
        .map(|ks| (ks.id.as_str(), ks.input_fee_ppk))
        .collect();
    let mut ppks = Vec::with_capacity(proof_keyset_ids.len());
    for ks_id in proof_keyset_ids {
        let Some(&ppk) = fee_by_id.get(ks_id.as_str()) else {
            // Keyset fee unknown locally; caller will still enforce post-receive net amount.
            return Ok(gross_amount);
        };
        ppks.push(ppk);
    }
    let input_fee = super::keyset::nut02_fee_from_ppk(ppks);
    let net_amount = gross_amount.saturating_sub(input_fee);
    if let Some(min_amount) = expected_amount
        && net_amount < min_amount
    {
        return Err(format!(
            "Payment payload net amount {} ({} gross - {} input fee) is below requested {}",
            format_cashu_amount(net_amount, unit.as_str()),
            format_cashu_amount(gross_amount, unit.as_str()),
            format_cashu_amount(input_fee, unit.as_str()),
            format_cashu_amount(min_amount, unit.as_str()),
        ));
    }
    Ok(net_amount)
}

/// Verify post-receive net amount (after mint input fees) meets `expected_amount` (`P2-25`).
fn verify_received_net_amount(
    net_amount: u64,
    expected_amount: Option<u64>,
    unit: &CashuCurrencyUnit,
) -> Result<u64, String> {
    if let Some(min_amount) = expected_amount
        && net_amount < min_amount
    {
        return Err(format!(
            "Received net payment {} after mint input fees is below requested {}",
            format_cashu_amount(net_amount, unit.as_str()),
            format_cashu_amount(min_amount, unit.as_str()),
        ));
    }
    Ok(net_amount)
}

/// Validate either a modern `{"id", "token"}` or legacy NUT-18 incoming payload.
fn validate_incoming_payment(
    incoming: &IncomingPaymentPayload,
    expected_request_id: &str,
    expected_unit: &CashuCurrencyUnit,
    expected_amount: Option<u64>,
    accepted_mints: &[String],
) -> Result<u64, String> {
    match incoming {
        IncomingPaymentPayload::Legacy(payload) => validate_incoming_payment_payload(
            payload,
            expected_request_id,
            expected_unit,
            expected_amount,
            accepted_mints,
        ),
        IncomingPaymentPayload::Token { id, token } => {
            if id.as_deref() != Some(expected_request_id) {
                return Err(format!(
                    "Payment payload ID mismatch: expected {:?}, got {:?}",
                    Some(expected_request_id),
                    id
                ));
            }
            let decoded = decode_cashu_token_offline(token)
                .map_err(|e| format!("Invalid token in payment payload: {e}"))?;
            if &decoded.unit != expected_unit {
                return Err(format!(
                    "Payment payload unit mismatch: expected {}, got {}",
                    expected_unit, decoded.unit
                ));
            }
            if decoded.secrets.is_empty() {
                return Err("Payment payload token contains no proofs".to_string());
            }
            let mint_norm = normalize_mint_url(&decoded.mint_url);
            if !accepted_mints.is_empty()
                && !accepted_mints.iter().any(|m| mint_matches(m, &mint_norm))
            {
                return Err(format!(
                    "Payment payload mint {} is not in the accepted mints list",
                    mint_norm
                ));
            }
            if let Some(min_amount) = expected_amount
                && decoded.total_amount < min_amount
            {
                return Err(format!(
                    "Payment payload amount {} is below requested {}",
                    format_cashu_amount(decoded.total_amount, expected_unit.as_str()),
                    format_cashu_amount(min_amount, expected_unit.as_str())
                ));
            }
            Ok(decoded.total_amount)
        }
    }
}

/// Parse a NUT-18 Nostr transport target (`nprofile1...`, `npub1...`, or 64-char hex pubkey)
/// plus any explicit relay URLs carried in `nprofile` or transport tags (`["r", ...]` / `["relay", ...]`).
fn parse_nostr_transport_target(transport: &Transport) -> Result<(PublicKey, Vec<String>), String> {
    use nostr::nips::nip19::{FromBech32, Nip19Profile};
    let target = transport.target.trim();
    if target.is_empty() {
        return Err("Nostr payment transport target is empty".to_string());
    }
    let (pubkey, mut relays) = if let Ok(nprofile) = Nip19Profile::from_bech32(target) {
        let relays: Vec<String> = nprofile.relays.into_iter().map(|r| r.to_string()).collect();
        (nprofile.public_key, relays)
    } else if let Ok(pk) = PublicKey::parse(target) {
        (pk, Vec::new())
    } else {
        return Err(format!(
            "Invalid Nostr payment transport target (expected nprofile1, npub1, or hex pubkey): {}",
            safe_slice(target, 32)
        ));
    };
    for tag in &transport.tags {
        if tag.len() >= 2 && (tag[0] == "r" || tag[0] == "relay") {
            for raw_relay in &tag[1..] {
                if let Ok(parsed_url) = nostr::types::url::RelayUrl::parse(raw_relay.trim()) {
                    let url_str = parsed_url.to_string();
                    if !relays.contains(&url_str) {
                        relays.push(url_str);
                    }
                }
            }
        }
    }
    Ok((pubkey, relays))
}

/// Resolve relays for a Nostr payment transport target: prefers explicit relays
/// from `nprofile`/tags, then discovers recipient `kind:10050` DM inbox relays
/// or `kind:10002` read relays via indexers, falling back to the user's relays.
async fn resolve_nostr_transport_relays(
    pubkey: PublicKey,
    explicit_relays: Vec<String>,
) -> Result<Vec<String>, String> {
    if !explicit_relays.is_empty() {
        return Ok(explicit_relays);
    }
    if let Some(client) = crate::stores::nostr_client::get_client() {
        let filter = nostr::prelude::Filter::new()
            .author(pubkey)
            .kinds([
                nostr::prelude::Kind::InboxRelays,
                nostr::prelude::Kind::RelayList,
            ]);
        if let Ok(events) = crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            filter,
            std::time::Duration::from_secs(5),
        )
        .await
        {
            if let Some(dm_event) = events
                .iter()
                .filter(|e| {
                    e.kind == nostr::prelude::Kind::InboxRelays
                        && e.pubkey == pubkey
                        && e.verify().is_ok()
                })
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                let dm_relays = crate::stores::relay::nip65::parse_dm_relay_list(dm_event);
                if !dm_relays.is_empty() {
                    return Ok(dm_relays);
                }
            }
            if let Some(nip65_event) = events
                .iter()
                .filter(|e| {
                    e.kind == nostr::prelude::Kind::RelayList
                        && e.pubkey == pubkey
                        && e.verify().is_ok()
                })
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                let read_relays: Vec<String> =
                    crate::stores::relay::nip65::parse_relay_list_event(nip65_event)
                        .into_iter()
                        .filter(|r| r.read)
                        .map(|r| r.url)
                        .collect();
                if !read_relays.is_empty() {
                    return Ok(read_relays);
                }
            }
        }
    }
    let fallback = crate::services::profile_search::get_user_relays().await;
    if !fallback.is_empty() {
        return Ok(fallback);
    }
    Err("No relay URLs found for Nostr payment transport".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectedPaymentMint {
    mint_url: String,
    method_fee: u64,
    total_amount: u64,
}

/// Select the best wallet mint for a NUT-18 payment request, honoring:
/// - `m` + `mp` (`mint_preferred`: strict when omitted/`false`, advisory when `true`)
/// - `sm` / `mf` (`supported_methods` and lowest matching per-method fee for
///   non-preferred mints or requests with no mint list).
fn select_payment_mint(
    our_mints: &[(String, u64)],
    request_mints: &[String],
    mint_preferred: Option<bool>,
    supported_methods: &[SupportedMethod],
    mint_unit_melt_methods: &HashMap<String, Vec<String>>,
    base_amount: u64,
    unit: &str,
) -> Result<SelectedPaymentMint, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let is_strict_mints = !request_mints.is_empty() && mint_preferred != Some(true);
    let mut funded: Vec<(bool, u64, u64, String)> = Vec::new();
    let mut underfunded_best: Option<(bool, u64, u64, String)> = None;

    for (raw_mint, balance) in our_mints {
        let mint_norm = normalize_mint_url(raw_mint);
        let is_listed = !request_mints.is_empty()
            && request_mints.iter().any(|am| mint_matches(&mint_norm, am));
        if is_strict_mints && !is_listed {
            continue;
        }
        let method_fee = if supported_methods.is_empty() {
            0u64
        } else {
            let Some(mint_methods) = mint_unit_melt_methods.get(&mint_norm) else {
                continue;
            };
            let matching_fees: Vec<u64> = supported_methods
                .iter()
                .filter(|sm| {
                    let wanted = sm.method.trim().to_ascii_lowercase();
                    mint_methods.iter().any(|m| m == &wanted)
                })
                .map(|sm| sm.fee.unwrap_or(0))
                .collect();
            if matching_fees.is_empty() {
                continue;
            }
            // Per NUT-18: per-method fee applies ONLY to mints outside `m` (or any mint when `m` is empty).
            if is_listed {
                0u64
            } else {
                matching_fees.into_iter().min().unwrap_or(0)
            }
        };

        let required = base_amount
            .checked_add(method_fee)
            .ok_or_else(|| "Payment request amount + method fee overflow".to_string())?;
        if *balance >= required {
            funded.push((is_listed, method_fee, *balance, mint_norm));
        } else if underfunded_best
            .as_ref()
            .is_none_or(|(_, _, best_bal, _)| *balance > *best_bal)
        {
            underfunded_best = Some((is_listed, method_fee, *balance, mint_norm));
        }
    }

    if let Some((_, method_fee, _, mint_url)) = funded.into_iter().min_by(|a, b| {
        // Prefer listed mints first (is_listed == true), then lowest method_fee, then highest balance.
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.cmp(&a.2))
    }) {
        let total_amount = base_amount
            .checked_add(method_fee)
            .ok_or_else(|| "Payment request amount + method fee overflow".to_string())?;
        return Ok(SelectedPaymentMint {
            mint_url,
            method_fee,
            total_amount,
        });
    }

    if let Some((_, method_fee, balance, mint_url)) = underfunded_best {
        let required = base_amount.saturating_add(method_fee);
        if method_fee > 0 {
            return Err(format!(
                "Insufficient spendable balance at {}. Have: {}, need: {} ({} + {} method fee)",
                shorten_url(&mint_url, 30),
                format_cashu_amount(balance, &norm_unit),
                format_cashu_amount(required, &norm_unit),
                format_cashu_amount(base_amount, &norm_unit),
                format_cashu_amount(method_fee, &norm_unit),
            ));
        }
        return Err(format!(
            "Insufficient spendable balance at {}. Have: {}, need: {}",
            shorten_url(&mint_url, 30),
            format_cashu_amount(balance, &norm_unit),
            format_cashu_amount(required, &norm_unit),
        ));
    }

    if !supported_methods.is_empty() {
        let names: Vec<&str> = supported_methods.iter().map(|m| m.method.as_str()).collect();
        return Err(format!(
            "No compatible mint found supporting required melt methods ({})",
            names.join(", ")
        ));
    }
    Err("No compatible mint found. You don't have tokens from any of the accepted mints.".to_string())
}

/// Fetch NUT-05 supported melt method names for a specific `unit` on each candidate mint.
async fn fetch_mint_unit_melt_methods(
    mints: &[String],
    unit: &str,
) -> HashMap<String, Vec<String>> {
    let norm_unit = normalize_cashu_unit(unit);
    let mut map = HashMap::new();
    for mint in mints {
        let norm = normalize_mint_url(mint);
        if map.contains_key(&norm) {
            continue;
        }
        if let Ok(CashuWorkerResponse::MintInfo { info: Some(info) }) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
                mint_url: norm.clone(),
                read_only: false,
                proxy_url: None,
            })
            .await
        {
            super::signals::set_mint_capabilities(&norm, &info);
            let mut methods: Vec<String> = info
                .melt_methods
                .into_iter()
                .filter(|(_, u)| normalize_cashu_unit(u) == norm_unit)
                .map(|(method, _)| method)
                .collect();
            if methods.is_empty() && norm_unit == "sat" && info.supported_nuts.contains(&5) {
                methods.push("bolt11".to_string());
                if info.supports_bolt12_melt {
                    methods.push("bolt12".to_string());
                }
                if info.supports_onchain_melt {
                    methods.push("onchain".to_string());
                }
            }
            methods.sort();
            methods.dedup();
            map.insert(norm, methods);
        }
    }
    map
}
/// Build a NIP-17 gift-wrapped payment event (`Kind::GiftWrap`) carrying a
/// `Kind::PrivateDirectMessage` (14) rumor with the receiver's `p` tag,
/// authored and sealed by the sender's ephemeral keypair.
fn build_payment_gift_wrap(
    receiver: PublicKey,
    payload_json: String,
    ephemeral_keys: &nostr::key::Keys,
) -> Result<nostr::event::Event, String> {
    use nostr::event::FinalizeEvent;
    nostr::nips::nip17::PrivateDirectMessageBuilder::new(receiver, payload_json)
        .finalize(ephemeral_keys)
        .map_err(|e| format!("Failed to build gift wrap: {e}"))
}

/// Whether an unwrapped NIP-59 rumor carries a NIP-17 private direct message
/// (`Kind::PrivateDirectMessage`, kind 14).
fn is_payment_rumor_kind(kind: nostr::event::Kind) -> bool {
    kind == nostr::event::Kind::PrivateDirectMessage
}
/// Pay a payment request
///
/// Parses the request, prepares tokens, and sends via the appropriate transport.
pub async fn pay_payment_request(
    request_string: String,
    custom_amount: Option<u64>,
) -> Result<u64, String> {
    log::info!("Paying payment request");
    let request = parse_payment_request(&request_string)?;
    let req_unit = resolve_payment_request_unit(&request)?;
    if is_auth_unit(&req_unit) {
        return Err(
            "Unsupported payment request unit 'auth': NUT-22 auth proofs cannot be spent"
                .to_string(),
        );
    }
    let spending_conditions = request
        .nut10
        .as_ref()
        .map(nostrblue_protocol::cashu_types::nut10_request_to_spending_conditions)
        .transpose()?;
    let amount: u64 = match (request.amount, custom_amount) {
        (Some(amt), _) => amt,
        (None, Some(amt)) => amt,
        (None, None) => {
            return Err("Amount required but not specified in request or provided".to_string());
        }
    };
    if amount == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    // Validate transport selection and target BEFORE acquiring the mint lock or
    // reserving/confirming proofs so invalid requests never strand `PendingSpent` proofs.
    enum ValidatedTransport {
        Nostr {
            pubkey: PublicKey,
            relays: Vec<String>,
        },
        HttpPost(String),
    }
    let transport = request
        .transports
        .iter()
        .find(|t| t._type == TransportType::Nostr)
        .or_else(|| {
            request
                .transports
                .iter()
                .find(|t| t._type == TransportType::HttpPost)
        })
        .ok_or_else(|| {
            "No transport available in payment request. Cannot deliver payment.".to_string()
        })?;
    let validated_transport = match transport._type {
        TransportType::Nostr => {
            let (pubkey, explicit_relays) = parse_nostr_transport_target(transport)?;
            let relays = resolve_nostr_transport_relays(pubkey, explicit_relays).await?;
            ValidatedTransport::Nostr { pubkey, relays }
        }
        TransportType::HttpPost => {
            if let Some(reason) = payment_transport_url_error(&transport.target) {
                return Err(reason);
            }
            ValidatedTransport::HttpPost(transport.target.clone())
        }
    };
    let our_mints = get_mints();
    let our_mints_with_balances: Vec<(String, u64)> = our_mints
        .iter()
        .map(|m| (m.clone(), get_mint_unit_spendable_balance(m, &req_unit)))
        .collect();
    let mint_unit_melt_methods = if request.supported_methods.is_empty() {
        HashMap::new()
    } else {
        fetch_mint_unit_melt_methods(&our_mints, &req_unit).await
    };
    let selected = select_payment_mint(
        &our_mints_with_balances,
        &request.mints,
        request.mint_preferred,
        &request.supported_methods,
        &mint_unit_melt_methods,
        amount,
        &req_unit,
    )?;
    let mint_url = selected.mint_url;
    let send_amount = selected.total_amount;
    if selected.method_fee > 0 {
        log::info!(
            "Applying NUT-18 per-method fee of {} on unlisted mint {} (total {})",
            format_cashu_amount(selected.method_fee, &req_unit),
            mint_url,
            format_cashu_amount(send_amount, &req_unit)
        );
    }
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let event_secrets_before = snapshot_mint_event_secrets(&mint_url, &req_unit);
    let event_ids_to_delete: Vec<String> = event_secrets_before
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    let all_proofs: Vec<CashuProofDto> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        let mut all_proofs = Vec::new();
        for token in tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &mint_url) && normalize_cashu_unit(&t.unit) == req_unit)
        {
            for proof in &token.proofs {
                if proof.state == super::types::ProofState::Unspent {
                    all_proofs.push(proof_data_to_dto(proof));
                }
            }
        }
        all_proofs
    };
    ensure_mint_in_engine(&mint_url).await?;
    let signing_keys_hex = super::internal::collect_p2pk_signing_keys_hex();
    let exact_amount = spending_conditions.is_some();
    let send_res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SendTokens {
        mint_url: mint_url.clone(),
        unit: req_unit.clone(),
        amount: send_amount,
        proofs: all_proofs,
        conditions: spending_conditions,
        signing_keys_hex,
        use_p2bk: false,
        include_fee: true,
        exact_amount,
        memo: None,
        rebind_saga_operation: true,
    })
    .await?
    {
        CashuWorkerResponse::SendResult { result } => result,
        other => return Err(format!("Unexpected response preparing payment send: {other:?}")),
    };
    let actual_sent: u64 = send_res
        .sent_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let effective_swap_fee = if send_res.swap_fee_sats > 0 || send_res.send_fee_sats > 0 {
        send_res.swap_fee_sats
    } else {
        send_res.fee_sats
    };
    let history_outflow = if actual_sent > 0 {
        actual_sent.saturating_add(effective_swap_fee)
    } else {
        send_amount
    };
    let operation_id = send_res.operation_id;

    // Every step after `SendTokens` MUST route failures through `RevokeSend` +
    // NIP-60/WALLET_TOKENS reconciliation so proofs are never stranded in
    // `PendingSpent` or diverged from `WALLET_TOKENS`.
    let mut registered_pending_secrets: Vec<String> = Vec::new();
    let delivery_result: Result<Vec<String>, String> = async {
        let payload_proofs: Vec<serde_json::Value> = if !send_res.sent_proofs_json.is_empty() {
            send_res
                .sent_proofs_json
                .iter()
                .map(|raw| {
                    serde_json::from_str::<serde_json::Value>(raw)
                        .map_err(|e| format!("Failed to parse sent proof JSON: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            send_res
                .sent_proofs
                .iter()
                .map(|p| {
                    serde_json::to_value(p)
                        .map_err(|e| format!("Failed to encode sent proof JSON: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let payload = PaymentRequestPayload {
            id: request.payment_id.clone(),
            memo: None,
            mint: mint_url.clone(),
            unit: req_unit.clone(),
            proofs: payload_proofs,
        };
        let token_proof_secrets: Vec<String> = send_res
            .sent_proofs
            .iter()
            .map(|p| p.secret.clone())
            .collect();
        super::proofs::register_proofs_pending_at_mint(&token_proof_secrets);
        registered_pending_secrets = token_proof_secrets.clone();
        match &validated_transport {
            ValidatedTransport::Nostr { pubkey, relays } => {
                log::info!("Sending payment via Nostr transport");
                let ephemeral_keys = nostr::key::Keys::generate();
                let client = crate::stores::nostr_client::ephemeral::ephemeral_client(
                    Some(ephemeral_keys.clone()),
                    relays,
                    nostr_sdk::relay::RelayCapabilities::WRITE,
                )
                .await
                .map_err(|e| format!("Failed to init payment transport: {}", e))?;
                let send_res: Result<(), String> = async {
                    let payload_json = serde_json::to_string(&payload)
                        .map_err(|e| format!("Failed to serialize payload: {}", e))?;
                    let gift_wrap =
                        build_payment_gift_wrap(*pubkey, payload_json, &ephemeral_keys)?;
                    #[allow(
                        clippy::disallowed_methods,
                        reason = "ephemeral client with a throwaway key; the publish queue signs with the user's signer"
                    )]
                    let result = client
                        .send_event(&gift_wrap)
                        .broadcast()
                        .await
                        .map_err(|e| format!("Failed to send gift wrap: {}", e))?;
                    log::info!(
                        "Payment sent via Nostr: {} successes, {} failures",
                        result.success.len(),
                        result.failed.len()
                    );
                    if result.success.is_empty() {
                        return Err("Failed to deliver payment to any relay".to_string());
                    }
                    Ok(())
                }
                .await;
                client.shutdown().await;
                send_res?;
            }
            ValidatedTransport::HttpPost(target_url) => {
                log::info!("Sending payment via HTTP transport to {}", target_url);
                let client = http_client()
                    .map_err(|e| format!("HTTP client init failed: {}", e))?;
                let response = client
                    .post(target_url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| format!("HTTP request failed: {}", e))?;
                if !response.status().is_success() {
                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();
                    return Err(format!(
                        "HTTP request failed with status {}: {}",
                        status, body
                    ));
                }
                log::info!("Payment sent via HTTP");
            }
        }
        Ok(token_proof_secrets)
    }
    .await;

    let delivery_err = match delivery_result {
        Ok(token_proof_secrets) => {
            super::proofs::move_proofs_to_spent(&token_proof_secrets);
            super::proofs::remove_from_pending_at_mint(&token_proof_secrets);
            None
        }
        Err(err) => {
            log::warn!(
                "Payment request delivery failed ({}); attempting revoke_send({})",
                err,
                operation_id
            );
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::RevokeSend {
                mint_url: mint_url.clone(),
                operation_id: operation_id.clone(),
            })
            .await
            {
                Ok(CashuWorkerResponse::RevokedSend {
                    reclaimed_amount,
                    unit,
                }) => {
                    log::info!(
                        "Reclaimed {} via revoke_send after failed payment transport",
                        format_cashu_amount(reclaimed_amount, &unit)
                    );
                    if !registered_pending_secrets.is_empty() {
                        super::proofs::remove_from_pending_at_mint(&registered_pending_secrets);
                    }
                }
                Ok(other) => {
                    log::warn!(
                        "Unexpected revoke_send({}) response ({:?}); reconciling remaining unspent proofs",
                        operation_id,
                        other
                    );
                }
                Err(revoke_err) => {
                    log::warn!(
                        "revoke_send({}) could not reclaim proofs ({}); reconciling remaining unspent proofs",
                        operation_id,
                        revoke_err
                    );
                }
            }
            Some(err)
        }
    };

    // Reconcile `WALLET_TOKENS` and NIP-60 from `get_non_spent_proofs_for_mint` on
    // BOTH success and revoke/failure paths (`SendTokens` created change proofs and
    // `RevokeSend` swaps reclaimed proofs into brand-new unspent secrets), while
    // preserving any non-unspent proofs and never NIP-09 deleting protected events.
    let non_spent =
        get_non_spent_proofs_for_mint(&mint_url, CashuCurrencyUnit::from_unit_str(&req_unit))
            .await?;
    let retained_secrets: std::collections::HashSet<String> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let keep_proof_data: Vec<ProofData> = non_spent.unspent;
    let mut new_event_id: Option<String> = None;
    let mut publish_succeeded = false;
    if !keep_proof_data.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            &event_secrets_before,
            &retained_secrets,
            &non_spent.protected_secrets,
            true,
        );
        match super::events::publish_token_event(
            &mint_url,
            &req_unit,
            &keep_proof_data,
            del_candidates,
            None,
        )
        .await
        {
            Ok(id) => {
                new_event_id = Some(id);
                publish_succeeded = true;
            }
            Err(e) => {
                log::warn!(
                    "Failed to publish replacement NIP-60 token event after payment request: {}",
                    e
                );
            }
        }
    } else {
        publish_succeeded = true;
    }
    let safe_deletions = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &retained_secrets,
        &non_spent.protected_secrets,
        publish_succeeded,
    );
    if !safe_deletions.is_empty()
        && let Err(e) =
            super::events::publish_token_deletion(&safe_deletions, "Payment request spend").await
    {
        log::warn!(
            "Failed to publish deletion request for replaced payment-request tokens: {}",
            e
        );
    }
    {
        let mut replacement_tokens = build_preserved_non_unspent_tokens(
            &mint_url,
            &req_unit,
            &event_secrets_before,
            &non_spent.non_unspent,
            &non_spent.protected_secrets,
        );
        if !keep_proof_data.is_empty() {
            let event_id = new_event_id
                .clone()
                .unwrap_or_else(|| format!("pending_{}", uuid::Uuid::new_v4()));
            replacement_tokens.push(TokenData {
                event_id,
                mint: mint_url.clone(),
                unit: req_unit.clone(),
                proofs: keep_proof_data,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        if let Err(e) =
            super::internal::replace_mint_tokens_atomically(replacement_tokens, &event_ids_to_delete)
        {
            log::error!(
                "Failed to update WALLET_TOKENS after payment request: {}",
                e
            );
        }
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;

    if let Some(err) = delivery_err {
        return Err(err);
    }
    let created_ids: Vec<String> = new_event_id
        .into_iter()
        .filter(|id| super::events::is_published_nip60_event_id(id))
        .collect();
    let destroyed_ids: Vec<String> = safe_deletions
        .into_iter()
        .filter(|id| super::events::is_published_nip60_event_id(id))
        .collect();
    if let Err(e) = super::lightning::create_history_event_with_type_and_unit(
        "out",
        history_outflow,
        &req_unit,
        created_ids,
        destroyed_ids,
        Some("payment_request_pay"),
        None,
    )
    .await
    {
        log::warn!("Failed to create payment request pay history event: {}", e);
    }
    log::info!(
        "Payment request paid: {}",
        format_cashu_amount(send_amount, &req_unit)
    );
    Ok(send_amount)
}
/// Wait for a Nostr payment for a created request
///
/// Opens one REQ for the request's key and watches it (`ReqWatcher`) for
/// gift-wrapped payments, until one is received, the request is cancelled,
/// the timeout passes or the stream ends.
pub async fn wait_for_nostr_payment(request_id: String, timeout_secs: u64) -> Result<u64, String> {
    use nostr_sdk::prelude::*;
    log::info!("Waiting for Nostr payment for request: {}", request_id);
    *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::WaitingForPayment);
    let wait_info = PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&request_id)
        .cloned()
        .ok_or("No pending request found for this ID")?;
    let keys = nostr::key::Keys::new(wait_info.secret_key);
    let client = crate::stores::nostr_client::ephemeral::ephemeral_client(
        None,
        &wait_info.relays,
        nostr_sdk::relay::RelayCapabilities::READ,
    )
    .await
    .map_err(|e| format!("Failed to init payment listener: {e}"))?;
    // Filter strictly on Kind::GiftWrap; do NOT set `.since(now)` because
    // NIP-59 randomizes gift-wrap timestamps up to 48 hours into the past.
    let filter = Filter::new().kind(Kind::GiftWrap).pubkey(wait_info.pubkey);
    // The REQ for the payment, its listener attached before the REQ goes
    // out. Nothing is left open if the subscribe fails.
    let mut payment_watch = match ReqWatcher::open(
        client.clone(),
        SubTarget::Auto(filter),
        None,
        "cashu payment request",
    )
    .await
    {
        Ok(w) => w,
        Err(e) => {
            client.shutdown().await;
            return Err(format!("Failed to subscribe: {e}"));
        }
    };
    // A request can be cancelled while no payment ever arrives, so the
    // check runs between events too, not only on each one.
    let cancelled = || {
        !PENDING_PAYMENT_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&request_id)
    };
    let expected_request_id = wait_info.request_id.clone();
    let expected_unit = wait_info.unit.clone();
    let expected_amount = wait_info.expected_amount;
    let accepted_mints = wait_info.accepted_mints.clone();
    let (paid, end) = payment_watch
        .wait_polling(
            std::time::Duration::from_secs(timeout_secs),
            std::time::Duration::from_secs(5),
            cancelled,
            move |event: nostr::event::Event| {
                let keys = keys.clone();
                let expected_request_id = expected_request_id.clone();
                let expected_unit = expected_unit.clone();
                let accepted_mints = accepted_mints.clone();
                async move {
                    match crate::stores::signer::unwrap_gift_wrap_typed(&keys, &event, true).await {
                        Ok(unwrapped) => {
                            let rumor = unwrapped.rumor;
                            if !is_payment_rumor_kind(rumor.kind) {
                                log::debug!(
                                    "Ignoring gift-wrapped rumor with unexpected kind {} (expected {})",
                                    rumor.kind.as_u16(),
                                    Kind::PrivateDirectMessage.as_u16()
                                );
                                return None;
                            }
                            match parse_incoming_payment_payload(&rumor.content) {
                                Ok(incoming) => {
                                    let gross_amount = match validate_incoming_payment(
                                        &incoming,
                                        &expected_request_id,
                                        &expected_unit,
                                        expected_amount,
                                        &accepted_mints,
                                    ) {
                                        Ok(amt) => amt,
                                        Err(reason) => {
                                            log::warn!("Ignoring invalid payment payload: {}", reason);
                                            return None;
                                        }
                                    };
                                    // NUT-18 input-fee pre-check: reject dust/underpaying proofs
                                    // BEFORE claiming when the mint's keyset fees make net < requested.
                                    if expected_amount.is_some()
                                        && let Some((mint_norm, ks_ids)) =
                                            extract_incoming_mint_and_keysets(&incoming)
                                    {
                                        let keysets_res = match super::keyset::fetch_mint_keysets(
                                            &mint_norm, false, false,
                                        )
                                        .await
                                        {
                                            Ok(ks) => Ok(ks),
                                            Err(_) => {
                                                super::keyset::fetch_mint_keysets(
                                                    &mint_norm, false, true,
                                                )
                                                .await
                                            }
                                        };
                                        if let Ok(keysets) = keysets_res
                                            && let Err(reason) = verify_gross_minus_input_fees(
                                                gross_amount,
                                                &ks_ids,
                                                &keysets,
                                                expected_amount,
                                                &expected_unit,
                                            )
                                        {
                                            log::warn!(
                                                "Ignoring payment payload underpaid after input fees: {}",
                                                reason
                                            );
                                            return None;
                                        }
                                    }
                                    match incoming {
                                        IncomingPaymentPayload::Legacy(payload) => {
                                            log::info!(
                                                "Received legacy payment payload: {} proofs ({})",
                                                payload.proofs.len(),
                                                expected_unit.as_str()
                                            );
                                            match receive_payment_proofs(
                                                &payload.mint,
                                                expected_unit.as_str(),
                                                payload.proofs,
                                                payload.memo,
                                            )
                                            .await
                                            {
                                                Ok(net_amount) => match verify_received_net_amount(
                                                    net_amount,
                                                    expected_amount,
                                                    &expected_unit,
                                                ) {
                                                    Ok(verified) => Some(verified),
                                                    Err(reason) => {
                                                        log::warn!(
                                                            "Payment request not satisfied: {}",
                                                            reason
                                                        );
                                                        None
                                                    }
                                                },
                                                Err(e) => {
                                                    log::error!(
                                                        "Failed to receive payment proofs: {}",
                                                        e
                                                    );
                                                    None
                                                }
                                            }
                                        }
                                        IncomingPaymentPayload::Token { token, .. } => {
                                            log::info!("Received modern NUT-18 token payment payload");
                                            match super::receive::receive_tokens(token).await {
                                                Ok(net_amount) => match verify_received_net_amount(
                                                    net_amount,
                                                    expected_amount,
                                                    &expected_unit,
                                                ) {
                                                    Ok(verified) => Some(verified),
                                                    Err(reason) => {
                                                        log::warn!(
                                                            "Payment request not satisfied: {}",
                                                            reason
                                                        );
                                                        None
                                                    }
                                                },
                                                Err(e) => {
                                                    log::error!(
                                                        "Failed to receive payment token: {}",
                                                        e
                                                    );
                                                    None
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    log::debug!("Failed to parse payment payload: {}", e);
                                    None
                                }
                            }
                        }
                        Err(e) => {
                            log::debug!("Failed to unwrap gift wrap: {}", e);
                            None
                        }
                    }
                }
            },
        )
        .await;
    // The REQ and ephemeral relay connections are closed here whatever happened.
    payment_watch.close().await;
    client.shutdown().await;

    if !PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&request_id)
    {
        return Err(PAYMENT_CANCELLED_MSG.to_string());
    }
    match (paid, end) {
        (Some(amount), _) => {
            *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::Received {
                amount,
                unit: normalize_cashu_unit(wait_info.unit.as_str()),
            });
            PENDING_PAYMENT_REQUESTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            Ok(amount)
        }
        (_, WatchEnd::TimedOut) => {
            *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::Cancelled);
            PENDING_PAYMENT_REQUESTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            Err("Timeout waiting for payment".to_string())
        }
        // The stream ended, or the request was removed while a late
        // event was still being processed.
        _ => {
            *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::Error {
                message: "Connection closed".to_string(),
            });
            PENDING_PAYMENT_REQUESTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            Err("Connection closed while waiting for payment".to_string())
        }
    }
}
/// Receive proofs from a payment request payload via the Cashu engine.
///
/// Untrusted sender proofs are swapped directly inside the engine without
/// pre-injecting them as local `Unspent` proofs.
async fn receive_payment_proofs(
    mint_url: &str,
    unit: &str,
    raw_proofs: Vec<serde_json::Value>,
    memo: Option<String>,
) -> Result<u64, String> {
    let mint_url = normalize_mint_url(mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth proofs cannot be received into the spendable wallet".to_string());
    }
    log::info!(
        "Receiving {} {} proofs from {}",
        raw_proofs.len(),
        norm_unit,
        mint_url
    );
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    ensure_mint_in_engine(&mint_url).await?;
    let proofs_json: Vec<String> = raw_proofs
        .iter()
        .map(|p| serde_json::to_string(p).map_err(|e| format!("Failed to encode proof JSON: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    let res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::ReceiveProofsJson {
        mint_url: mint_url.clone(),
        unit: norm_unit.clone(),
        proofs_json,
        signing_keys_hex,
        preimages: vec![],
        memo,
    })
    .await?
    {
        CashuWorkerResponse::ReceiveResult { result } => result,
        other => {
            return Err(format!(
                "Unexpected response receiving payment proofs: {other:?}"
            ));
        }
    };
    let net_amount = res.amount;
    let new_proofs: Vec<ProofData> = res.new_proofs.iter().map(dto_to_proof_data).collect();
    if !new_proofs.is_empty() {
        let event_id = match super::events::publish_token_event(
            &mint_url,
            &norm_unit,
            &new_proofs,
            vec![],
            None,
        )
        .await
        {
            Ok(id) => id,
            Err(e) => {
                log::warn!(
                    "Failed to publish NIP-60 event for received payment request ({}): {}. Storing pending placeholder for orphan sync.",
                    format_cashu_amount(net_amount, &norm_unit),
                    e
                );
                format!("pending_{}", uuid::Uuid::new_v4())
            }
        };
        {
            let store = WALLET_TOKENS.resolve();
            let mut data = store.data();
            let mut tokens = data.write();
            tokens.push(TokenData {
                event_id: event_id.clone(),
                mint: mint_url.clone(),
                unit: norm_unit.clone(),
                proofs: new_proofs.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        register_proofs_in_event_map(&event_id, &new_proofs);
        if let Err(e) = super::lightning::create_history_event_with_type_and_unit(
            "in",
            net_amount,
            &norm_unit,
            if super::events::is_published_nip60_event_id(&event_id) {
                vec![event_id]
            } else {
                vec![]
            },
            vec![],
            Some("payment_request_receive"),
            None,
        )
        .await
        {
            log::warn!("Failed to create payment request receive history event: {}", e);
        }
    }
    super::signals::update_wallet_balances();
    log::info!(
        "Received {} (net) from payment request",
        format_cashu_amount(net_amount, &norm_unit)
    );
    Ok(net_amount)
}
/// Cancel waiting for a payment request
pub fn cancel_payment_request(request_id: &str) {
    PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(request_id);
    *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::Cancelled);
}

#[cfg(test)]
mod tests {
    use super::{build_payment_gift_wrap, is_payment_rumor_kind, payment_transport_url_error};
    use nostr::event::Kind;
    use nostr::key::Keys;

    #[test]
    fn payment_gift_wrap_produces_nip17_rumor_with_sender_and_receiver_p_tag() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let gift_wrap = build_payment_gift_wrap(
            recipient.public_key(),
            "{\"id\":\"req\"}".to_string(),
            &sender,
        )
        .expect("build NIP-17 gift wrap");

        assert_eq!(gift_wrap.kind, Kind::GiftWrap);
        assert!(gift_wrap.verify().is_ok());

        let unwrapped = nostr::nips::nip59::extract_rumor(&recipient, &gift_wrap)
            .expect("recipient must unwrap NIP-17 gift wrap");
        // NIP-59: receiver verifies `rumor.pubkey == seal.pubkey == sender`.
        assert_eq!(unwrapped.sender, sender.public_key());
        assert_eq!(unwrapped.rumor.pubkey, sender.public_key());
        assert_ne!(unwrapped.rumor.pubkey, recipient.public_key());
        // NIP-17: rumor must be Kind::PrivateDirectMessage (14) and tag receiver `p`.
        assert_eq!(unwrapped.rumor.kind, Kind::PrivateDirectMessage);
        assert!(is_payment_rumor_kind(unwrapped.rumor.kind));
        assert!(!is_payment_rumor_kind(Kind::TextNote));
        assert!(
            unwrapped
                .rumor
                .tags
                .public_keys()
                .any(|pk| pk == recipient.public_key()),
            "NIP-17 rumor must contain receiver `p` tag"
        );
        assert_eq!(unwrapped.rumor.content, "{\"id\":\"req\"}");
        assert!(
            unwrapped.rumor.id.is_some(),
            "rumor id must be computed before wrapping"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn payment_gift_wrap_unwraps_via_runtime_typed_unwrapper() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let gift_wrap = build_payment_gift_wrap(
            recipient.public_key(),
            "{\"id\":\"req-async\"}".to_string(),
            &sender,
        )
        .expect("build NIP-17 gift wrap");

        let unwrapped = crate::stores::signer::unwrap_gift_wrap_typed(&recipient, &gift_wrap, true)
            .await
            .expect("unwrap_gift_wrap_typed must accept NIP-17 payment gift wrap");
        assert_eq!(unwrapped.rumor.kind, Kind::PrivateDirectMessage);
        assert_eq!(unwrapped.rumor.pubkey, sender.public_key());
        assert!(
            unwrapped
                .rumor
                .tags
                .public_keys()
                .any(|pk| pk == recipient.public_key())
        );
    }

    #[test]
    fn http_payment_transport_refuses_private_and_non_http_targets() {
        let refused = [
            // Hostnames / IPv4 private & special-purpose ranges.
            "http://localhost:8080/post",
            "http://LOCALHOST:8080/post",
            "http://127.0.0.1:8080/post",
            "http://0.0.0.0/post",
            "http://10.0.0.5/post",
            "http://192.168.1.10/post",
            "http://172.16.0.1/post",
            "http://172.31.255.255/post",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/post",
            // IPv6 loopback / unspecified / link-local / unique-local.
            "http://[::1]/post",
            "http://[::]/post",
            "http://[fe80::1]/post",
            "http://[fc00::1]/post",
            "http://[fd12:3456:789a::1]/post",
            // IPv4-mapped IPv6: a plain string blocklist misses these.
            "http://[::ffff:127.0.0.1]/post",
            "http://[::ffff:10.0.0.1]/post",
            "http://[::ffff:169.254.1.1]/post",
            "http://[::ffff:100.64.0.1]/post",
            // Not an absolute http(s) URL.
            "ftp://pay.example.com/post",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "not a url",
            "/relative/post",
            "",
        ];
        for target in refused {
            let reason = payment_transport_url_error(target)
                .unwrap_or_else(|| panic!("expected {target} to be refused"));
            assert!(
                reason.starts_with("Payment transport URL is not allowed: "),
                "unexpected reason for {target}: {reason}"
            );
        }
    }

    #[test]
    fn http_payment_transport_allows_only_public_https_targets() {
        for target in [
            "https://pay.example.com/hook",
            "https://8.8.8.8/hook",
            // Just outside the private blocks.
            "https://172.15.0.1/cb",
            "https://172.32.0.1/cb",
            "https://100.128.0.1/cb",
        ] {
            assert_eq!(
                payment_transport_url_error(target),
                None,
                "expected {target} to be allowed"
            );
        }
        // Cleartext HTTP is rejected for bearer ecash even on public hosts.
        assert!(
            payment_transport_url_error("http://pay.example.com/hook").is_some(),
            "cleartext http:// must be rejected"
        );
    }

    #[test]
    fn incoming_payment_payload_parses_modern_token_and_rejects_mixed_fields() {
        use super::{
            parse_incoming_payment_payload, validate_incoming_payment, IncomingPaymentPayload,
        };
        use base64::Engine as _;
        use nostrblue_protocol::cashu_types::CashuCurrencyUnit;

        let v3_json = serde_json::json!({
            "token": [{
                "mint": "https://mint.example.com",
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": 50,
                    "secret": "sec-modern-1",
                    "C": format!("02{}", "11".repeat(32))
                }]
            }],
            "unit": "sat"
        });
        let tok = format!(
            "cashuA{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&v3_json).unwrap())
        );

        let modern_json = serde_json::json!({ "id": "req-1234", "token": tok }).to_string();
        let parsed = parse_incoming_payment_payload(&modern_json).expect("modern payload");
        assert!(matches!(parsed, IncomingPaymentPayload::Token { .. }));
        let gross = validate_incoming_payment(
            &parsed,
            "req-1234",
            &CashuCurrencyUnit::Sat,
            Some(50),
            &["https://mint.example.com".to_string()],
        )
        .expect("modern payload validates");
        assert_eq!(gross, 50);

        // Wrong mint rejected
        assert!(validate_incoming_payment(
            &parsed,
            "req-1234",
            &CashuCurrencyUnit::Sat,
            Some(50),
            &["https://other.example.com".to_string()],
        )
        .is_err());

        // Mixed token + legacy field MUST be rejected per NUT-18
        let mixed_json = serde_json::json!({
            "id": "req-1234",
            "token": tok,
            "mint": "https://mint.example.com"
        })
        .to_string();
        assert!(parse_incoming_payment_payload(&mixed_json).is_err());
    }

    #[test]
    fn nostr_transport_target_accepts_npub_hex_and_nprofile_with_tags() {
        use super::{parse_nostr_transport_target, Transport, TransportType};
        use nostr::nips::nip19::{Nip19Profile, ToBech32};

        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        let (pk, relays) = parse_nostr_transport_target(&Transport {
            _type: TransportType::Nostr,
            target: npub,
            tags: vec![
                vec!["n".into(), "17".into()],
                vec!["r".into(), "wss://relay.example.com".into()],
            ],
        })
        .expect("npub target with r tag");
        assert_eq!(pk, keys.public_key());
        assert_eq!(relays, vec!["wss://relay.example.com"]);

        let (pk_hex, relays_hex) = parse_nostr_transport_target(&Transport {
            _type: TransportType::Nostr,
            target: keys.public_key().to_hex(),
            tags: vec![],
        })
        .expect("hex target");
        assert_eq!(pk_hex, keys.public_key());
        assert!(relays_hex.is_empty());

        let nprofile = Nip19Profile::new(
            keys.public_key(),
            vec![nostr::types::url::RelayUrl::parse("wss://nprofile.example.com").unwrap()],
        )
        .to_bech32()
        .unwrap();
        let (pk_np, relays_np) = parse_nostr_transport_target(&Transport {
            _type: TransportType::Nostr,
            target: nprofile,
            tags: vec![],
        })
        .expect("nprofile target");
        assert_eq!(pk_np, keys.public_key());
        assert_eq!(relays_np, vec!["wss://nprofile.example.com"]);
    }

    #[test]
    fn select_payment_mint_honors_mint_preferred_and_supported_methods_fees() {
        use super::{select_payment_mint, SupportedMethod};
        use std::collections::HashMap;

        let mint_a = "https://mint-a.example.com".to_string();
        let mint_b = "https://mint-b.example.com".to_string();
        let ours = vec![(mint_a.clone(), 100), (mint_b.clone(), 500)];

        // Strict mint list (mp = None): only mint_a allowed; fails when amount > 100
        assert!(select_payment_mint(
            &ours,
            std::slice::from_ref(&mint_a),
            None,
            &[],
            &HashMap::new(),
            200,
            "sat",
        )
        .is_err());

        // Preferred mint list (mp = Some(true)): prefers mint_a when funded...
        let sel_pref = select_payment_mint(
            &ours,
            std::slice::from_ref(&mint_a),
            Some(true),
            &[],
            &HashMap::new(),
            50,
            "sat",
        )
        .expect("prefers listed mint when funded");
        assert_eq!(sel_pref.mint_url, mint_a);
        assert_eq!(sel_pref.method_fee, 0);

        // ...and falls back to unlisted mint_b when mint_a lacks balance
        let sel_fallback = select_payment_mint(
            &ours,
            std::slice::from_ref(&mint_a),
            Some(true),
            &[],
            &HashMap::new(),
            200,
            "sat",
        )
        .expect("falls back to unlisted mint when mp=true");
        assert_eq!(sel_fallback.mint_url, mint_b);
        assert_eq!(sel_fallback.total_amount, 200);

        // sm + mf: listed mint pays 0 method fee; unlisted mint pays lowest matching mf
        let mut melt_methods = HashMap::new();
        melt_methods.insert(mint_a.clone(), vec!["bolt11".to_string()]);
        melt_methods.insert(mint_b.clone(), vec!["onchain".to_string()]);
        let sm = vec![
            SupportedMethod {
                method: "bolt11".into(),
                fee: Some(5),
            },
            SupportedMethod {
                method: "onchain".into(),
                fee: Some(25),
            },
        ];

        // Listed mint_a pays 0 fee (even though bolt11 lists mf=5)
        let sel_listed_sm = select_payment_mint(
            &ours,
            std::slice::from_ref(&mint_a),
            Some(true),
            &sm,
            &melt_methods,
            80,
            "sat",
        )
        .expect("listed mint owes no mf");
        assert_eq!(sel_listed_sm.mint_url, mint_a);
        assert_eq!(sel_listed_sm.method_fee, 0);
        assert_eq!(sel_listed_sm.total_amount, 80);

        // Unlisted mint_b only supports onchain (mf=25) -> owes 200 + 25 = 225
        let sel_unlisted_sm = select_payment_mint(
            &ours,
            std::slice::from_ref(&mint_a),
            Some(true),
            &sm,
            &melt_methods,
            200,
            "sat",
        )
        .expect("unlisted mint applies lowest matching mf");
        assert_eq!(sel_unlisted_sm.mint_url, mint_b);
        assert_eq!(sel_unlisted_sm.method_fee, 25);
        assert_eq!(sel_unlisted_sm.total_amount, 225);

        // Mint supporting none of sm is rejected
        let bolt12_only = vec![SupportedMethod {
            method: "bolt12".into(),
            fee: Some(10),
        }];
        assert!(select_payment_mint(
            &ours,
            &[],
            None,
            &bolt12_only,
            &melt_methods,
            50,
            "sat",
        )
        .is_err());

        // Non-sat unit ("usd") formats error losslessly in USD instead of "sats"
        let usd_err = select_payment_mint(
            &[(mint_a.clone(), 150)],
            std::slice::from_ref(&mint_a),
            None,
            &[],
            &HashMap::new(),
            500,
            "usd",
        )
        .unwrap_err();
        assert!(usd_err.contains("$1.50 USD") && usd_err.contains("$5.00 USD"), "got: {usd_err}");
    }

    #[test]
    fn payment_request_p2pk_nut10_converts_and_multi_value_relay_tags_parse() {
        use super::{parse_nostr_transport_target, parse_payment_request, Transport, TransportType};
        use nostr::nips::nip19::ToBech32;
        use nostrblue_protocol::cashu_types::{
            derive_cashu_compressed_pubkey_hex, nut10_request_to_spending_conditions,
        };
        use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

        let pk1 = derive_cashu_compressed_pubkey_hex(&"11".repeat(32)).unwrap();
        let pk2 = derive_cashu_compressed_pubkey_hex(&"22".repeat(32)).unwrap();
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();

        let req = CashuPaymentRequest {
            payment_id: Some("p2pk-req-1".into()),
            amount: Some(50),
            unit: Some("sat".into()),
            mints: vec!["https://mint.example.com".into()],
            transports: vec![Transport {
                _type: TransportType::Nostr,
                target: npub,
                tags: vec![vec![
                    "r".into(),
                    "wss://r1.example.com".into(),
                    "wss://r2.example.com".into(),
                ]],
            }],
            nut10: Some(CashuNut10SecretRequest {
                kind: "P2PK".into(),
                data: pk1.clone(),
                tags: Some(vec![
                    vec!["pubkeys".into(), pk2.clone()],
                    vec!["n_sigs".into(), "2".into()],
                ]),
            }),
            ..Default::default()
        };

        for encoded in [req.to_creqa_string(), req.to_creqb_string().unwrap()] {
            let parsed = parse_payment_request(&encoded).expect("parse nut10 payment request");
            let spec = nut10_request_to_spending_conditions(parsed.nut10.as_ref().unwrap())
                .expect("P2PK nut10 converts cleanly");
            assert_eq!(spec.data_pubkey_hex, pk1);
            assert_eq!(spec.pubkeys_hex, Some(vec![pk2.clone()]));
            assert_eq!(spec.num_sigs, Some(2));

            let (pk, relays) = parse_nostr_transport_target(&parsed.transports[0]).unwrap();
            assert_eq!(pk, keys.public_key());
            assert_eq!(
                relays,
                vec!["wss://r1.example.com", "wss://r2.example.com"]
            );
        }
    }

    #[test]
    fn nut18_missing_unit_fails_closed_and_receiver_accounts_for_input_fees() {
        use super::{
            resolve_payment_request_unit, verify_gross_minus_input_fees, verify_received_net_amount,
        };
        use nostrblue_protocol::cashu_types::{CashuCurrencyUnit, CashuKeysetInfoDto};
        use nostrblue_protocol::nips::cashu_req::{CashuPaymentRequest, CashuSupportedMethod};

        // Missing `u` with `a` set -> must fail closed.
        let req_missing_unit_a = CashuPaymentRequest {
            amount: Some(100),
            unit: None,
            ..Default::default()
        };
        assert!(resolve_payment_request_unit(&req_missing_unit_a).is_err());

        // Missing `u` with `sm` set -> must fail closed.
        let req_missing_unit_sm = CashuPaymentRequest {
            amount: None,
            unit: None,
            supported_methods: vec![CashuSupportedMethod {
                method: "bolt11".into(),
                fee: Some(5),
            }],
            ..Default::default()
        };
        assert!(resolve_payment_request_unit(&req_missing_unit_sm).is_err());

        // Amountless request with no `sm` and no `u` defaults to "sat".
        let req_amountless = CashuPaymentRequest::default();
        assert_eq!(resolve_payment_request_unit(&req_amountless).unwrap(), "sat");

        // Receiver input-fee verification: 100 x 1-sat proofs at 250 ppk => 25 sat input fee => 75 sat net < 100 sat requested.
        let ks = vec![CashuKeysetInfoDto {
            id: "009a1f293253e41e".into(),
            unit: "sat".into(),
            active: true,
            input_fee_ppk: 250,
            final_expiry: None,
        }];
        let dust_ids = vec!["009a1f293253e41e".to_string(); 100];
        let err = verify_gross_minus_input_fees(
            100,
            &dust_ids,
            &ks,
            Some(100),
            &CashuCurrencyUnit::Sat,
        )
        .unwrap_err();
        assert!(err.contains("75 sats"), "got: {err}");

        // 125 sats gross with 25 sats input fee => 100 sats net >= 100 requested -> passes.
        assert_eq!(
            verify_gross_minus_input_fees(125, &dust_ids, &ks, Some(100), &CashuCurrencyUnit::Sat)
                .unwrap(),
            100
        );

        // Post-receive net amount check rejects underpaid net amounts.
        assert!(verify_received_net_amount(75, Some(100), &CashuCurrencyUnit::Sat).is_err());
        assert_eq!(
            verify_received_net_amount(100, Some(100), &CashuCurrencyUnit::Sat).unwrap(),
            100
        );
    }

    #[test]
    fn parse_incoming_payment_payload_handles_multibyte_utf8_token_prefix() {
        // Multi-byte char crossing byte index 6 must not panic.
        let payload = r#"{"token":"cashu🦀token"}"#;
        let parsed = super::parse_incoming_payment_payload(payload).expect("valid json payload");
        match parsed {
            super::IncomingPaymentPayload::Token { token, .. } => {
                assert_eq!(token, "cashu🦀token")
            }
            super::IncomingPaymentPayload::Legacy(_) => panic!("expected Token variant"),
        }
    }
}
