//! Send operations
//!
//! Functions for sending ecash tokens, including P2PK sends.
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, cleanup_spent_proofs_internal,
    collect_p2pk_signing_keys_hex, is_insufficient_funds_error_string,
    is_token_spent_error_string, parse_cashu_p2pk_pubkey, safe_nip09_deletion_event_ids,
    snapshot_mint_event_secrets, validate_proofs_with_mint, MintNonSpentProofs,
};
use super::proofs::proof_data_to_dto;
use super::signals::{try_acquire_mint_lock, WALLET_STATE, WALLET_TOKENS};
use super::types::{InFlightSendRequest, ProofData, TokenData, WalletTokensStoreStoreExt};
use super::utils::{mint_matches, normalize_mint_url};
use crate::platform::timestamp::now_secs;
use crate::stores::{cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::EventId;
use nostrblue_protocol::cashu_types::{
    cashu_secret_to_y_hex, decode_cashu_token_offline, derive_cashu_compressed_pubkey_hex,
    CashuProofDto, CashuProofInfoDto, CashuSpendingConditionsSpec, CashuWorkerRequest,
    CashuWorkerResponse,
};
use std::collections::HashSet;

/// Estimate the fee for sending a given amount from a mint (strictly read-only).
pub async fn estimate_send_fee(mint_url: String, amount: u64) -> Result<u64, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let all_proofs = get_proofs_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {} sats",
            total_available
        ));
    }
    if amount == 0 {
        return Ok(0);
    }
    let proof_dtos: Vec<CashuProofDto> = all_proofs.iter().map(proof_data_to_dto).collect();
    let fee = match engine_client::call_cashu_engine_str(CashuWorkerRequest::EstimateSendFee {
        mint_url: mint_url.clone(),
        amount,
        proofs: proof_dtos,
    })
    .await?
    {
        CashuWorkerResponse::U64 { value } => value,
        other => return Err(format!("Unexpected response estimating send fee: {other:?}")),
    };
    log::debug!(
        "Estimated read-only send fee for {} sats from {}: {} sats",
        amount,
        mint_url,
        fee
    );
    Ok(fee)
}

/// Send ecash tokens
pub async fn send_tokens(mint_url: String, amount: u64) -> Result<String, String> {
    let mint_url = normalize_mint_url(&mint_url);
    log::info!("Sending {} sats from {}", amount, mint_url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let all_proofs = get_proofs_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let all_proofs = validate_proofs_with_mint(&mint_url, all_proofs).await?;
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {} sats, Required: {} sats",
            total_available, amount,
        ));
    }
    let tx_id = format!("send_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount,
        operation_type: super::types::OperationType::Send,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let result = super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_send_with_retry(&mint_url, amount, all_proofs, None, false, true),
    )
    .await;
    let (token_string, keep_proofs, non_unspent_proofs, protected_secrets) = match result {
        Ok(r) => r,
        Err(e) => {
            super::signals::remove_in_flight_send_request(&tx_id);
            return Err(e);
        }
    };
    let event_secrets = snapshot_mint_event_secrets(&mint_url, "sat");
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    if let Err(e) = update_local_state_after_send(
        &mint_url,
        &keep_proofs,
        &non_unspent_proofs,
        &event_secrets,
        &protected_secrets,
        &Some(pending_event_id.clone()),
    ) {
        super::signals::remove_in_flight_send_request(&tx_id);
        return Err(e);
    }
    super::signals::remove_in_flight_send_request(&tx_id);
    let (new_event_id, deleted_event_ids) = match publish_send_events(
        &mint_url,
        &keep_proofs,
        &event_secrets,
        &protected_secrets,
        &pending_event_id,
    )
    .await
    {
        Ok((Some(event_id), deleted)) => (Some(event_id), deleted),
        Ok((None, deleted)) => {
            if !keep_proofs.is_empty() {
                log::error!(
                    "publish_send_events returned None but keep_proofs has {} entries",
                    keep_proofs.len()
                );
            }
            debug_assert!(
                keep_proofs.is_empty(),
                "publish_send_events returned None but keep_proofs is non-empty",
            );
            (None, deleted)
        }
        Err(e) => {
            log::warn!("Nostr publish failed: {}", e);
            (Some(pending_event_id.clone()), Vec::new())
        }
    };
    let valid_created: Vec<String> = new_event_id
        .iter()
        .filter(|id| !id.starts_with("pending_"))
        .cloned()
        .collect();
    let valid_destroyed: Vec<String> = deleted_event_ids
        .iter()
        .filter(|id| !id.starts_with("pending_") && EventId::from_hex(id).is_ok())
        .cloned()
        .collect();
    if (!valid_created.is_empty() || !valid_destroyed.is_empty())
        && let Err(e) =
            super::events::create_history_event("out", amount, valid_created, valid_destroyed).await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after send: {}", e);
    }
    Ok(token_string)
}

/// Send ecash tokens locked to a recipient's public key (P2PK / NUT-11).
pub async fn send_tokens_p2pk(
    mint_url: String,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<String, String> {
    let mint_url = normalize_mint_url(&mint_url);
    log::info!(
        "Sending {} sats P2PK to {} from {} (lock: {:?} days, p2bk: {})",
        amount,
        recipient_pubkey,
        mint_url,
        lock_duration_days,
        use_p2bk
    );
    let recipient_pubkey_hex = parse_cashu_p2pk_pubkey(&recipient_pubkey)?;
    let (locktime, refund_pubkeys_hex) = match lock_duration_days {
        Some(days) if days > 0 => {
            let lock_secs = days
                .checked_mul(86_400)
                .ok_or_else(|| "Lock duration overflow".to_string())?;
            let locktime = now_secs()
                .checked_add(lock_secs)
                .ok_or_else(|| "Locktime timestamp overflow".to_string())?;
            let sender_refund_pubkey = WALLET_STATE
                .peek()
                .as_ref()
                .and_then(|w| w.privkey.as_deref())
                .and_then(|hex| derive_cashu_compressed_pubkey_hex(hex).ok())
                .or_else(|| {
                    crate::stores::auth_store::get_pubkey()
                        .and_then(|pk| parse_cashu_p2pk_pubkey(&pk).ok())
                })
                .ok_or_else(|| {
                    "Cannot create time-locked P2PK token without a sender refund key".to_string()
                })?;
            (Some(locktime), vec![sender_refund_pubkey])
        }
        _ => (None, Vec::new()),
    };
    let spending_conditions = CashuSpendingConditionsSpec {
        data_pubkey_hex: recipient_pubkey_hex,
        locktime,
        pubkeys_hex: None,
        refund_keys_hex: if refund_pubkeys_hex.is_empty() {
            None
        } else {
            Some(refund_pubkeys_hex)
        },
        num_sigs: None,
        sig_all: false,
        num_sigs_refund: None,
    };
    send_tokens_with_conditions(mint_url, amount, spending_conditions, use_p2bk).await
}

/// Send ecash tokens locked under custom NUT-10/11 spending conditions
/// (e.g. P2PK nutzaps where the recipient's swap fee is included in the token).
pub async fn send_tokens_with_conditions(
    mint_url: String,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_with_conditions_inner(mint_url, amount, spending_conditions, use_p2bk, true).await
}

/// Send ecash tokens locked under custom NUT-10/11 spending conditions with
/// **exact** output value (`include_fee: false, exact_amount: true`).
///
/// Used for Mostro 2-of-3 Cashu escrow (`mostro` requires `sum(proofs) == order.amount`
/// exactly and rejects fee-inflated tokens with `CantDo(InvalidCashuToken)`). Mint
/// swap input fees are paid from the sender's wallet balance/change instead of
/// being added onto the locked escrow token.
pub async fn send_exact_escrow_tokens_with_conditions(
    mint_url: String,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_with_conditions_inner(mint_url, amount, spending_conditions, use_p2bk, false).await
}

async fn send_tokens_with_conditions_inner(
    mint_url: String,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
    include_fee: bool,
) -> Result<String, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let all_proofs = get_proofs_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let all_proofs = validate_proofs_with_mint(&mint_url, all_proofs).await?;
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {} sats, Required: {} sats",
            total_available, amount,
        ));
    }
    let tx_id = format!("send_p2pk_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount,
        operation_type: super::types::OperationType::SendP2pk,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let result = super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_send_with_retry(
            &mint_url,
            amount,
            all_proofs,
            Some(spending_conditions),
            use_p2bk,
            include_fee,
        ),
    )
    .await;
    let (token_string, keep_proofs, non_unspent_proofs, protected_secrets) = match result {
        Ok(r) => r,
        Err(e) => {
            super::signals::remove_in_flight_send_request(&tx_id);
            return Err(e);
        }
    };
    let event_secrets = snapshot_mint_event_secrets(&mint_url, "sat");
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    if let Err(e) = update_local_state_after_send(
        &mint_url,
        &keep_proofs,
        &non_unspent_proofs,
        &event_secrets,
        &protected_secrets,
        &Some(pending_event_id.clone()),
    ) {
        super::signals::remove_in_flight_send_request(&tx_id);
        return Err(e);
    }
    super::signals::remove_in_flight_send_request(&tx_id);
    let (new_event_id, deleted_event_ids) = match publish_send_events(
        &mint_url,
        &keep_proofs,
        &event_secrets,
        &protected_secrets,
        &pending_event_id,
    )
    .await
    {
        Ok((Some(event_id), deleted)) => (Some(event_id), deleted),
        Ok((None, deleted)) => {
            if !keep_proofs.is_empty() {
                log::error!(
                    "publish_send_events returned None but keep_proofs has {} entries",
                    keep_proofs.len()
                );
            }
            debug_assert!(
                keep_proofs.is_empty(),
                "publish_send_events returned None but keep_proofs is non-empty",
            );
            (None, deleted)
        }
        Err(e) => {
            log::warn!("Nostr P2PK publish failed: {}", e);
            (Some(pending_event_id.clone()), Vec::new())
        }
    };
    let valid_created: Vec<String> = new_event_id
        .iter()
        .filter(|id| !id.starts_with("pending_"))
        .cloned()
        .collect();
    let valid_destroyed: Vec<String> = deleted_event_ids
        .iter()
        .filter(|id| !id.starts_with("pending_") && EventId::from_hex(id).is_ok())
        .cloned()
        .collect();
    if (!valid_created.is_empty() || !valid_destroyed.is_empty())
        && let Err(e) =
            super::events::create_history_event("out", amount, valid_created, valid_destroyed).await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!(
            "Failed to sync WalletRepository state after P2PK send: {}",
            e
        );
    }
    log::info!(
        "Conditional P2PK send complete: {} sats on {}",
        amount,
        mint_url
    );
    Ok(token_string)
}

/// Get the wallet's P2PK public key for receiving locked tokens.
pub fn get_wallet_pubkey() -> Result<String, String> {
    super::nutzap::get_nutzap_p2pk_pubkey()
}

/// Get spendable satoshi proofs for a specific mint.
fn get_proofs_for_mint(mint_url: &str) -> Result<Vec<ProofData>, String> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut all_proofs = Vec::new();
    for token in tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && t.unit == "sat")
    {
        for proof in &token.proofs {
            if proof.state == super::types::ProofState::Unspent {
                all_proofs.push(proof.clone());
            }
        }
    }
    Ok(all_proofs)
}

type SendExecutionResult = (
    String,
    Vec<ProofData>,
    Vec<CashuProofInfoDto>,
    HashSet<String>,
);

async fn call_send_once(
    mint_url: &str,
    amount: u64,
    proofs: &[ProofData],
    spending_conditions: Option<CashuSpendingConditionsSpec>,
    use_p2bk: bool,
    include_fee: bool,
    signing_keys_hex: Vec<String>,
) -> Result<SendExecutionResult, String> {
    let exact_amount = spending_conditions.is_some();
    let proof_dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    let initial_total: u64 = proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let send_res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SendTokens {
        mint_url: normalize_mint_url(mint_url),
        unit: "sat".to_string(),
        amount,
        proofs: proof_dtos,
        conditions: spending_conditions,
        signing_keys_hex,
        use_p2bk,
        include_fee,
        exact_amount,
        memo: None,
        rebind_saga_operation: true,
    })
    .await?
    {
        CashuWorkerResponse::SendResult { result } => result,
        other => return Err(format!("Unexpected response sending tokens: {other:?}")),
    };
    log::info!("Send fee: {} sats", send_res.fee_sats);
    let sent_secrets: HashSet<String> = send_res
        .sent_proofs
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let MintNonSpentProofs {
        unspent,
        non_unspent,
        mut protected_secrets,
    } = MintNonSpentProofs::from_partition(send_res.non_spent);
    for s in &sent_secrets {
        protected_secrets.remove(s);
    }
    let keep_proofs: Vec<ProofData> = unspent
        .into_iter()
        .filter(|p| !sent_secrets.contains(&p.secret))
        .collect();
    let actual_change: u64 = keep_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let expected_change = initial_total
        .saturating_sub(amount)
        .saturating_sub(send_res.fee_sats);
    if actual_change != expected_change {
        log::warn!(
            "Change amount mismatch: expected {} sats, got {} sats (initial: {}, sent: {}, fee: {})",
            expected_change,
            actual_change,
            initial_total,
            amount,
            send_res.fee_sats
        );
    }
    Ok((send_res.token_string, keep_proofs, non_unspent, protected_secrets))
}

/// Execute send (bearer or P2PK/conditional) via the Cashu engine with automatic
/// `TokenAlreadySpent` retry and CDK 0.18.8 PR #2830 send-saga proof-operation
/// re-binding safeguard.
async fn execute_send_with_retry(
    mint_url: &str,
    amount: u64,
    all_proofs: Vec<ProofData>,
    spending_conditions: Option<CashuSpendingConditionsSpec>,
    use_p2bk: bool,
    include_fee: bool,
) -> Result<SendExecutionResult, String> {
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    match call_send_once(
        mint_url,
        amount,
        &all_proofs,
        spending_conditions.clone(),
        use_p2bk,
        include_fee,
        signing_keys_hex.clone(),
    )
    .await
    {
        Ok(res) => Ok(res),
        Err(e) => {
            if is_token_spent_error_string(&e) || is_insufficient_funds_error_string(&e) {
                log::warn!("Send failed ({}), cleaning up and retrying...", e);
                let (cleaned_count, cleaned_amount) =
                    cleanup_spent_proofs_internal(mint_url).await?;
                log::info!(
                    "Cleaned up {} spent proofs worth {} sats, retrying send",
                    cleaned_count,
                    cleaned_amount
                );
                let fresh_proofs = get_proofs_for_mint(mint_url)?;
                let fresh_total: u64 = fresh_proofs
                    .iter()
                    .map(|p| p.amount)
                    .try_fold(0u64, |acc, amt| acc.checked_add(amt))
                    .ok_or("Balance overflow")?;
                if fresh_total < amount {
                    return Err(format!(
                        "Insufficient funds after cleanup. Available: {} sats, Required: {} sats",
                        fresh_total, amount,
                    ));
                }
                let retry_res = call_send_once(
                    mint_url,
                    amount,
                    &fresh_proofs,
                    spending_conditions,
                    use_p2bk,
                    include_fee,
                    signing_keys_hex,
                )
                .await
                .map_err(|err| format!("Retry failed: {}", err))?;
                log::info!("Send succeeded after cleanup and retry");
                Ok(retry_res)
            } else {
                Err(format!("Failed to send: {}", e))
            }
        }
    }
}

/// Publish token and safe NIP-09 deletion events after send.
/// Returns `(new_token_event_id, nip09_deleted_event_ids)`.
async fn publish_send_events(
    mint_url: &str,
    keep_proofs: &[ProofData],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    pending_event_id: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let mut new_event_id: Option<String> = None;
    let mut replacement_published = keep_proofs.is_empty();
    if !keep_proofs.is_empty() {
        let event_id_hex = super::events::publish_token_event(
            mint_url,
            "sat",
            keep_proofs,
            all_event_ids,
            Some(pending_event_id.to_string()),
        )
        .await?;
        super::events::update_token_event_id(pending_event_id, &event_id_hex);
        log::info!("Queued new token event: {}", event_id_hex);
        replacement_published = !event_id_hex.starts_with("pending_");
        new_event_id = Some(event_id_hex);
    }
    let retained_secrets: HashSet<String> = keep_proofs.iter().map(|p| p.secret.clone()).collect();
    let nip09_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        replacement_published,
    );
    if !nip09_ids.is_empty() {
        let valid_count = nip09_ids
            .iter()
            .filter(|id| EventId::from_hex(id).is_ok())
            .count();
        super::events::publish_token_deletion(&nip09_ids, "Spent token")
            .await
            .map_err(|queue_err| {
                format!("Failed to queue send deletion event for retry: {}", queue_err)
            })?;
        let invalid_count = nip09_ids.len() - valid_count;
        if invalid_count > 0 {
            log::warn!("Skipped {} invalid event IDs in deletion", invalid_count);
        }
    }
    Ok((new_event_id, nip09_ids))
}

/// Update local state after a successful send using atomic token replacement.
fn update_local_state_after_send(
    mint_url: &str,
    keep_proofs: &[ProofData],
    non_unspent_proofs: &[CashuProofInfoDto],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    new_event_id: &Option<String>,
) -> Result<(), String> {
    let mut tokens_to_add = Vec::new();
    if let Some(event_id) = new_event_id
        && !keep_proofs.is_empty()
    {
        tokens_to_add.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: "sat".to_string(),
            proofs: keep_proofs.to_vec(),
            created_at: now_secs(),
        });
    }
    tokens_to_add.extend(build_preserved_non_unspent_tokens(
        mint_url,
        "sat",
        event_secrets,
        non_unspent_proofs,
        protected_secrets,
    ));
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let new_balance = super::signals::atomic_token_replace(tokens_to_add, &all_event_ids)?;
    super::proofs::rebuild_proof_event_map();
    log::info!(
        "Local state updated. Balance after send: {} sats",
        new_balance
    );
    Ok(())
}

/// Watch proof states to detect when sent tokens are claimed by recipient.
pub fn watch_sent_token_claims<F>(mint_url: String, y_values: Vec<String>, mut on_claimed: F)
where
    F: FnMut() + 'static,
{
    use super::ws as cashu_ws;
    use dioxus::prelude::spawn;
    if y_values.is_empty() {
        log::warn!("watch_sent_token_claims called with empty Y values");
        return;
    }
    spawn(async move {
        match cashu_ws::subscribe_to_proof_states(mint_url.clone(), y_values.clone()).await {
            Ok(mut rx) => {
                log::info!("Watching {} proof state(s) via WebSocket", y_values.len());
                while let Some(notification) = rx.recv().await {
                    if notification.state == cashu_ws::ProofState::Spent {
                        log::info!("Sent token claimed! Proof {} is now spent", notification.y);
                        on_claimed();
                        break;
                    }
                }
            }
            Err(e) => {
                log::warn!("WebSocket subscription failed for proof states: {}", e);
                poll_for_token_claims(mint_url, y_values, on_claimed).await;
            }
        }
    });
}

/// Poll proof states to detect when tokens are claimed (fallback for no WebSocket).
async fn poll_for_token_claims<F>(mint_url: String, y_values: Vec<String>, mut on_claimed: F)
where
    F: FnMut() + 'static,
{
    use super::ws as cashu_ws;
    let poll_interval_ms = 5000u32;
    let max_polls = 60;
    for poll_count in 0..max_polls {
        if poll_count > 0 {
            crate::platform::timer::sleep_ms(poll_interval_ms).await;
        }
        match cashu_ws::poll_proof_states(&mint_url, y_values.clone()).await {
            Ok(states) => {
                for state in states {
                    if state.state == cashu_ws::ProofState::Spent {
                        log::info!(
                            "Sent token claimed (via polling)! Proof {} is now spent",
                            state.y
                        );
                        on_claimed();
                        return;
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to poll proof states: {}", e);
            }
        }
    }
    log::info!(
        "Stopped watching for token claims after {} minutes",
        (max_polls * poll_interval_ms / 60000)
    );
}

/// Extract Y values from a token string for proof state tracking.
pub fn extract_y_values_from_token(token_str: &str) -> Result<Vec<String>, String> {
    let decoded = decode_cashu_token_offline(token_str)
        .map_err(|e| format!("Failed to parse token: {}", e))?;
    if decoded.secrets.is_empty() {
        return Err("Token contains no proofs".to_string());
    }
    decoded
        .secrets
        .iter()
        .map(|secret| {
            cashu_secret_to_y_hex(secret)
                .map_err(|e| format!("Failed to compute Y for secret: {}", e))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::cashu_types::derive_nutzap_p2pk_pubkey_hex;

    #[test]
    fn get_wallet_pubkey_matches_nip61_02_prefix_convention() {
        let mut odd_sk_hex = None;
        for i in 1u8..=64 {
            let sk_hex = format!("{:02x}{}", i, "cd".repeat(31));
            if derive_cashu_compressed_pubkey_hex(&sk_hex)
                .unwrap()
                .starts_with("03")
            {
                odd_sk_hex = Some(sk_hex);
                break;
            }
        }
        let sk_hex = odd_sk_hex.expect("generated odd-parity key");
        let nip61_pk = derive_nutzap_p2pk_pubkey_hex(&sk_hex).unwrap();
        assert!(nip61_pk.starts_with("02"));
        let parsed = parse_cashu_p2pk_pubkey(&nip61_pk).expect("NIP-61 02-prefixed pubkey parses");
        assert_eq!(parsed, nip61_pk);
    }
}
