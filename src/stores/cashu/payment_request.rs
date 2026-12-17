//! Payment requests (NUT-18)
//!
//! Functions for creating and paying payment requests.
//! Supports both Nostr transport (NIP-17 gift wrap) and HTTP transport.
//!
//! Uses CDK's native PaymentRequest types for NUT-18 compliance.
use cdk::mint_url::MintUrl;
use cdk::nuts::{
    CurrencyUnit, PaymentRequest, PaymentRequestPayload as CdkPaymentRequestPayload, Transport,
    TransportType,
};
use cdk::Amount;
use dioxus::prelude::*;
use nostr::prelude::{EventId, PublicKey};
use std::str::FromStr;

use crate::platform::http::http_client;
/// Error message returned when a payment request is cancelled by the user.
/// This is NOT an error condition - it indicates a clean shutdown.
pub const PAYMENT_CANCELLED_MSG: &str = "Payment request cancelled";
use super::internal::create_ephemeral_wallet;
use super::mint_mgmt::{get_mint_spendable_balance, get_mints};
use super::proofs::{
    cdk_proof_to_proof_data, proof_data_to_cdk_proof, register_proofs_in_event_map,
};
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

/// Create a payment request (NUT-18)
///
/// Returns the request string (creqA...) and optionally NostrPaymentWaitInfo
/// if Nostr transport is enabled.
///
/// Uses CDK's PaymentRequest builder for NUT-18 compliance.
pub async fn create_payment_request(
    amount: Option<u64>,
    description: Option<String>,
    use_nostr_transport: bool,
) -> Result<(String, Option<NostrPaymentWaitInfo>), String> {
    use nostr::nips::nip19::ToBech32;
    log::info!(
        "Creating payment request: amount={:?}, nostr={}",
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
            let transport = Transport::builder()
                .transport_type(TransportType::Nostr)
                .target(nprofile_str)
                .tags(vec![vec!["n".to_string(), "17".to_string()]])
                .build()
                .map_err(|e| format!("Failed to build transport: {}", e))?;
            let wait_info = NostrPaymentWaitInfo {
                request_id: request_id.clone(),
                secret_key: keys.secret_key().clone(),
                relays,
                pubkey: keys.public_key(),
                expected_amount: amount,
                accepted_mints: mints.iter().map(|m| normalize_mint_url(m)).collect(),
                unit: CurrencyUnit::Sat,
            };
            (vec![transport], Some(wait_info))
        } else {
            (vec![], None)
        };
    let mint_urls: Vec<MintUrl> = mints
        .iter()
        .filter_map(|m| MintUrl::from_str(m).ok())
        .collect();
    let mut builder = PaymentRequest::builder()
        .payment_id(&request_id)
        .unit(CurrencyUnit::Sat)
        .single_use(true)
        .mints(mint_urls);
    if let Some(amt) = amount {
        builder = builder.amount(Amount::from(amt));
    }
    if let Some(desc) = description {
        builder = builder.description(desc);
    }
    if !transports.is_empty() {
        builder = builder.transports(transports);
    }
    let request = builder.build();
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
/// Parse a payment request string (creqA...)
///
/// Uses CDK's PaymentRequest FromStr implementation for NUT-18 compliance.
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
    payload: &CdkPaymentRequestPayload,
    expected_request_id: &str,
    expected_unit: &CurrencyUnit,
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
    if &payload.unit != expected_unit {
        return Err(format!(
            "Payment payload unit mismatch: expected {}, got {}",
            expected_unit, payload.unit
        ));
    }
    if payload.proofs.is_empty() {
        return Err("Payment payload contains no proofs".to_string());
    }
    let mint_str = payload.mint.to_string();
    if !accepted_mints.is_empty()
        && !accepted_mints.iter().any(|m| mint_matches(m, &mint_str))
    {
        return Err(format!(
            "Payment payload mint {} is not in the accepted mints list",
            mint_str
        ));
    }
    let gross_amount: u64 = payload
        .proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or_else(|| "Payment payload amount overflow".to_string())?;
    if let Some(min_sats) = expected_amount
        && gross_amount < min_sats
    {
        return Err(format!(
            "Payment payload amount {} sats is below requested {} sats",
            gross_amount, min_sats
        ));
    }
    Ok(gross_amount)
}
/// Build the kind-14 rumor that carries the payment payload inside a gift wrap.
///
/// NIP-59 requires the rumor to be authored by the *sender*: the receiver
/// checks `rumor.pubkey == seal.pubkey`, and the seal is signed by the
/// sender's ephemeral key. `sender` must therefore be exactly the key that
/// signs the gift wrap; authoring it with the recipient's key makes every
/// conforming client reject the payment.
fn build_payment_rumor(payload_json: String, sender: PublicKey) -> nostr::event::UnsignedEvent {
    use nostr::event::FinalizeUnsignedEvent;
    let mut rumor = nostr::event::EventBuilder::new(nostr::event::Kind::from_u16(14), payload_json)
        .finalize_unsigned(sender);
    rumor.ensure_id();
    rumor
}
/// Pay a payment request
///
/// Parses the request, prepares tokens, and sends via the appropriate transport.
/// Uses CDK's PaymentRequest type for NUT-18 compliance.
pub async fn pay_payment_request(
    request_string: String,
    custom_amount: Option<u64>,
) -> Result<u64, String> {
    use nostr::nips::nip19::Nip19Profile;
    use nostr::nips::nip19::FromBech32;
    log::info!("Paying payment request");
    let request = parse_payment_request(&request_string)?;
    if let Some(ref unit) = request.unit
        && *unit != CurrencyUnit::Sat
    {
        return Err(format!(
            "Unsupported payment request unit '{}': only 'sat' is supported",
            unit
        ));
    }
    if request.nut10.is_some() {
        return Err(
            "Payment requests with NUT-10 spending conditions are not supported yet".to_string(),
        );
    }
    let amount: u64 = match (request.amount, custom_amount) {
        (Some(amt), _) => u64::from(amt),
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
        Nostr(Nip19Profile),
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
            let nprofile = Nip19Profile::from_bech32(&transport.target)
                .map_err(|e| format!("Invalid nprofile: {}", e))?;
            if nprofile.relays.is_empty() {
                return Err(
                    "Nostr payment transport nprofile has no relay URLs".to_string(),
                );
            }
            ValidatedTransport::Nostr(nprofile)
        }
        TransportType::HttpPost => {
            if let Some(reason) = payment_transport_url_error(&transport.target) {
                return Err(reason);
            }
            ValidatedTransport::HttpPost(transport.target.clone())
        }
    };
    let our_mints = get_mints();
    let compatible_mint = if !request.mints.is_empty() {
        let accepted_strings: Vec<String> = request.mints.iter().map(|m| m.to_string()).collect();
        our_mints
            .iter()
            .find(|m| accepted_strings.iter().any(|am| mint_matches(m, am)))
            .cloned()
    } else {
        our_mints.first().cloned()
    };
    let mint_url = compatible_mint
        .ok_or("No compatible mint found. You don't have tokens from any of the accepted mints.")?;
    let balance = get_mint_spendable_balance(&mint_url);
    if balance < amount {
        return Err(format!(
            "Insufficient spendable balance at {}. Have: {} sats, need: {} sats",
            shorten_url(&mint_url, 30),
            balance,
            amount,
        ));
    }
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let (all_proofs, event_ids_to_delete) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &mint_url))
            .collect();
        let mut all_proofs = Vec::new();
        let mut event_ids = Vec::new();
        for token in &mint_tokens {
            event_ids.push(token.event_id.clone());
            for proof in &token.proofs {
                all_proofs.push(proof_data_to_cdk_proof(proof)?);
            }
        }
        (all_proofs, event_ids)
    };
    let wallet = create_ephemeral_wallet(&mint_url, all_proofs).await?;
    let prepared = wallet
        .prepare_send(
            cdk::Amount::from(amount),
            cdk::wallet::SendOptions {
                include_fee: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| format!("Failed to prepare send: {}", e))?;
    let operation_id = prepared.operation_id();
    let token = prepared
        .confirm(None)
        .await
        .map_err(|e| format!("Failed to confirm send: {}", e))?;

    // Every step after `confirm()` MUST route failures through `revoke_send` +
    // NIP-60/WALLET_TOKENS reconciliation so proofs are never stranded in
    // `PendingSpent` or diverged from `WALLET_TOKENS`.
    let delivery_result: Result<Vec<String>, String> = async {
        let keysets_info = super::keyset::wallet_keyset_infos(&wallet)
            .await
            .map_err(|e| format!("Failed to get keysets: {}", e))?;
        let proofs = token
            .proofs(&keysets_info)
            .map_err(|e| format!("Failed to extract proofs from token: {}", e))?;
        let mint_url_parsed =
            MintUrl::from_str(&mint_url).map_err(|e| format!("Invalid mint URL: {}", e))?;
        let payload = CdkPaymentRequestPayload {
            id: request.payment_id.clone(),
            memo: None,
            mint: mint_url_parsed,
            unit: CurrencyUnit::Sat,
            proofs: proofs.clone(),
        };
        let token_proof_secrets: Vec<String> =
            proofs.iter().map(|p| p.secret.to_string()).collect();
        super::proofs::register_proofs_pending_at_mint(&token_proof_secrets);
        match &validated_transport {
            ValidatedTransport::Nostr(nprofile) => {
                log::info!("Sending payment via Nostr transport");
                let ephemeral_keys = nostr::key::Keys::generate();
                let relay_urls: Vec<String> = nprofile
                    .relays
                    .iter()
                    .map(|r| r.to_string())
                    .collect();
                let client = crate::stores::nostr_client::ephemeral::ephemeral_client(
                    ephemeral_keys.clone(),
                    &relay_urls,
                    nostr_sdk::relay::RelayCapabilities::WRITE,
                )
                .await
                .map_err(|e| format!("Failed to init payment transport: {}", e))?;
                let payload_json = serde_json::to_string(&payload)
                    .map_err(|e| format!("Failed to serialize payload: {}", e))?;
                let rumor = build_payment_rumor(payload_json, ephemeral_keys.public_key());
                let gift_wrap = {
                    use nostr::event::FinalizeEventAsync;
                    nostr::nips::nip59::GiftWrapBuilder::new(nprofile.public_key, rumor)
                        .finalize_async(&ephemeral_keys)
                        .await
                        .map_err(|e| format!("Failed to send gift wrap: {}", e))?
                };
                #[allow(
                    clippy::disallowed_methods,
                    reason = "ephemeral client with a throwaway key; the publish queue signs with the user's signer"
                )]
                let result = client
                    .send_event(&gift_wrap)
                    .to(nprofile.relays.clone())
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
            None
        }
        Err(err) => {
            log::warn!(
                "Payment request delivery failed ({}); attempting wallet.revoke_send({})",
                err,
                operation_id
            );
            match wallet.revoke_send(operation_id).await {
                Ok(reclaimed) => {
                    log::info!(
                        "Reclaimed {} sats via revoke_send after failed payment transport",
                        u64::from(reclaimed)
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

    // Reconcile `WALLET_TOKENS` and NIP-60 from `wallet.get_unspent_proofs()` on
    // BOTH success and revoke/failure paths (`confirm()` created change proofs
    // and `revoke_send()` swaps reclaimed proofs into brand-new unspent secrets).
    let keep_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to get remaining proofs: {}", e))?;
    let mut new_event_id: Option<String> = None;
    let mut publish_succeeded = false;
    if !keep_proofs.is_empty() {
        let proof_data: Vec<ProofData> = keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
        match super::events::publish_token_event(
            &mint_url,
            "sat",
            &proof_data,
            event_ids_to_delete.clone(),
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
    }
    // Only delete prior NIP-60 token events from relays when either no change
    // proofs remain OR the replacement token event was published cleanly.
    if !event_ids_to_delete.is_empty() && (keep_proofs.is_empty() || publish_succeeded) {
        let deleted: Vec<EventId> = event_ids_to_delete
            .iter()
            .filter_map(|id| EventId::parse(id).ok())
            .collect();
        if let Err(e) = super::events::publish_deletion_request(&deleted, "").await {
            log::warn!(
                "Failed to publish deletion request for replaced payment-request tokens: {}",
                e
            );
        }
    }
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.retain(|t| !event_ids_to_delete.contains(&t.event_id));
        if !keep_proofs.is_empty() {
            let proof_data: Vec<ProofData> =
                keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
            let event_id =
                new_event_id.unwrap_or_else(|| format!("pending_{}", uuid::Uuid::new_v4()));
            tokens.push(TokenData {
                event_id: event_id.clone(),
                mint: mint_url,
                unit: "sat".to_string(),
                proofs: proof_data.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
            register_proofs_in_event_map(&event_id, &proof_data);
        }
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();

    if let Some(err) = delivery_err {
        return Err(err);
    }
    log::info!("Payment request paid: {} sats", amount);
    Ok(amount)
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
        keys.clone(),
        &wait_info.relays,
        nostr_sdk::relay::RelayCapabilities::READ,
    )
    .await
    .map_err(|e| format!("Failed to init payment listener: {e}"))?;
    let filter = Filter::new().pubkey(wait_info.pubkey);
    // The REQ for the payment, its listener attached before the REQ goes
    // out. Nothing is left open if the subscribe fails.
    let mut payment_watch = ReqWatcher::open(
        client,
        SubTarget::Auto(filter),
        None,
        "cashu payment request",
    )
    .await
    .map_err(|e| format!("Failed to subscribe: {e}"))?;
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
                    match nostr::nips::nip59::UnwrappedGift::from_gift_wrap_async(&keys, &event)
                        .await
                    {
                        Ok(unwrapped) => {
                            let rumor = unwrapped.rumor;
                            match serde_json::from_str::<CdkPaymentRequestPayload>(&rumor.content) {
                                Ok(payload) => {
                                    if let Err(reason) = validate_incoming_payment_payload(
                                        &payload,
                                        &expected_request_id,
                                        &expected_unit,
                                        expected_amount,
                                        &accepted_mints,
                                    ) {
                                        log::warn!("Ignoring invalid payment payload: {}", reason);
                                        return None;
                                    }
                                    log::info!(
                                        "Received payment payload: {} proofs",
                                        payload.proofs.len()
                                    );
                                    let mint_str = payload.mint.to_string();
                                    match receive_payment_proofs(
                                        &mint_str,
                                        payload.proofs,
                                        payload.memo,
                                    )
                                    .await
                                    {
                                        Ok(net_amount) => Some(net_amount),
                                        Err(e) => {
                                            log::error!("Failed to receive payment proofs: {}", e);
                                            None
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
    // The REQ is closed here whatever happened.
    payment_watch.close().await;

    if !PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&request_id)
    {
        return Err(PAYMENT_CANCELLED_MSG.to_string());
    }
    match (paid, end) {
        (Some(amount), _) => {
            *PAYMENT_REQUEST_PROGRESS.write() =
                Some(PaymentRequestProgress::Received { amount });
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
/// Receive proofs from a payment request payload via `wallet.receive_proofs`.
///
/// Passes `vec![]` to `create_ephemeral_wallet` so untrusted sender proofs are
/// never pre-injected into `SHARED_LOCALSTORE` as `State::Unspent` before the
/// mint validates and swaps them into fresh proofs.
async fn receive_payment_proofs(
    mint_url: &str,
    cdk_proofs: Vec<cdk::nuts::Proof>,
    memo: Option<String>,
) -> Result<u64, String> {
    let mint_url = normalize_mint_url(mint_url);
    log::info!("Receiving {} proofs from {}", cdk_proofs.len(), mint_url);
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let pre_receive_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();
    let p2pk_signing_keys = super::internal::collect_p2pk_signing_keys().await;
    let receive_opts = cdk::wallet::ReceiveOptions {
        p2pk_signing_keys,
        ..Default::default()
    };
    let amount_received = wallet
        .receive_proofs(cdk_proofs, receive_opts, memo, None)
        .await
        .map_err(|e| format!("Failed to receive payment proofs: {}", e))?;
    let net_sats = u64::from(amount_received);
    let all_unspent = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to read received proofs from localstore: {}", e))?;
    let new_proofs: Vec<ProofData> = all_unspent
        .iter()
        .filter(|p| !pre_receive_secrets.contains(&p.secret.to_string()))
        .map(cdk_proof_to_proof_data)
        .collect();
    if !new_proofs.is_empty() {
        let event_id = match super::events::publish_token_event(
            &mint_url,
            "sat",
            &new_proofs,
            vec![],
            None,
        )
        .await
        {
            Ok(id) => id,
            Err(e) => {
                log::warn!(
                    "Failed to publish NIP-60 event for received payment request ({} sats): {}. Storing pending placeholder for orphan sync.",
                    net_sats,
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
                unit: "sat".to_string(),
                proofs: new_proofs.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
            register_proofs_in_event_map(&event_id, &new_proofs);
        }
        if let Err(e) = super::lightning::create_history_event_with_type(
            "in",
            net_sats,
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
    log::info!("Received {} sats (net) from payment request", net_sats);
    Ok(net_sats)
}
/// Cancel waiting for a payment request
pub fn cancel_payment_request(request_id: &str) {
    PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(request_id);
    *PAYMENT_REQUEST_PROGRESS.write() = Some(PaymentRequestProgress::Cancelled);
}
/// Alias for API compatibility
pub fn cancel_payment_request_wait(request_id: &str) {
    cancel_payment_request(request_id);
}

#[cfg(test)]
mod tests {
    use super::{build_payment_rumor, payment_transport_url_error};
    use nostr::key::Keys;

    #[test]
    fn payment_rumor_is_authored_by_the_sender_not_the_recipient() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let rumor = build_payment_rumor("{\"id\":\"req\"}".to_string(), sender.public_key());
        // NIP-59: a receiver accepts the rumor only if `rumor.pubkey` equals the
        // seal's pubkey, and the seal is signed by the sender's ephemeral key.
        assert_eq!(rumor.pubkey, sender.public_key());
        assert_ne!(rumor.pubkey, recipient.public_key());
        assert_eq!(rumor.kind, nostr::event::Kind::from_u16(14));
        assert_eq!(rumor.content, "{\"id\":\"req\"}");
        assert!(
            rumor.id.is_some(),
            "rumor id must be computed before wrapping"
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
}
