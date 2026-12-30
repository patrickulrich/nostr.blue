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
    format_cashu_amount, is_auth_unit, normalize_cashu_unit, CashuProofDto, CashuProofInfoDto,
    CashuSpendingConditionsSpec, CashuWorkerRequest, CashuWorkerResponse,
};
use std::collections::HashSet;

/// Estimate the fee for sending a given amount in sats from a mint (strictly read-only,
/// assuming `include_fee = true` to match `send_tokens` / `send_tokens_p2pk`).
pub async fn estimate_send_fee(mint_url: String, amount: u64) -> Result<u64, String> {
    estimate_send_fee_with_options_unit(mint_url, "sat", amount, true).await
}

/// Estimate the fee for sending a given amount in `unit` from a mint (strictly read-only,
/// assuming `include_fee = true`).
pub async fn estimate_send_fee_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
) -> Result<u64, String> {
    estimate_send_fee_with_options_unit(mint_url, unit, amount, true).await
}

/// Estimate the fee for sending a given amount in sats from a mint (strictly read-only),
/// parameterized by whether the sender covers the recipient's redemption fee (`include_fee`).
pub async fn estimate_send_fee_with_options(
    mint_url: String,
    amount: u64,
    include_fee: bool,
) -> Result<u64, String> {
    estimate_send_fee_with_options_unit(mint_url, "sat", amount, include_fee).await
}

/// Estimate the fee for sending a given amount in `unit` from a mint (strictly read-only),
/// parameterized by whether the sender covers the recipient's redemption fee (`include_fee`).
pub async fn estimate_send_fee_with_options_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
    include_fee: bool,
) -> Result<u64, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth proofs cannot be sent as spendable ecash".to_string());
    }
    let all_proofs = get_proofs_for_mint_unit(&mint_url, &norm_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for this mint", norm_unit));
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {}",
            format_cashu_amount(total_available, &norm_unit)
        ));
    }
    if amount == 0 {
        return Ok(0);
    }
    let proof_dtos: Vec<CashuProofDto> = all_proofs.iter().map(proof_data_to_dto).collect();
    let fee = match engine_client::call_cashu_engine_str(CashuWorkerRequest::EstimateSendFee {
        mint_url: mint_url.clone(),
        unit: norm_unit.clone(),
        amount,
        proofs: proof_dtos,
        include_fee,
    })
    .await?
    {
        CashuWorkerResponse::U64 { value } => value,
        other => return Err(format!("Unexpected response estimating send fee: {other:?}")),
    };
    log::debug!(
        "Estimated read-only send fee for {} from {} (include_fee={}): {}",
        format_cashu_amount(amount, &norm_unit),
        mint_url,
        include_fee,
        format_cashu_amount(fee, &norm_unit)
    );
    Ok(fee)
}

/// Send ecash tokens (default `"sat"` unit).
pub async fn send_tokens(mint_url: String, amount: u64) -> Result<String, String> {
    send_tokens_with_fee_unit(mint_url, "sat", amount)
        .await
        .map(|(token, _)| token)
}

/// Send ecash tokens in an explicit currency unit.
pub async fn send_tokens_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
) -> Result<String, String> {
    send_tokens_with_fee_unit(mint_url, unit, amount)
        .await
        .map(|(token, _)| token)
}

/// Send ecash tokens in sats and return `(encoded_token, nut02_fee_sats)`.
pub async fn send_tokens_with_fee(mint_url: String, amount: u64) -> Result<(String, u64), String> {
    send_tokens_with_fee_unit(mint_url, "sat", amount).await
}

/// Send ecash tokens in `unit` and return `(encoded_token, nut02_fee_minor_units)`.
pub async fn send_tokens_with_fee_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
) -> Result<(String, u64), String> {
    let mint_url = normalize_mint_url(&mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth proofs cannot be sent as spendable ecash".to_string());
    }
    log::info!(
        "Sending {} from {}",
        format_cashu_amount(amount, &norm_unit),
        mint_url
    );
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let all_proofs = get_proofs_for_mint_unit(&mint_url, &norm_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for this mint", norm_unit));
    }
    let all_proofs = validate_proofs_with_mint(&mint_url, &norm_unit, all_proofs).await?;
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {}, Required: {}",
            format_cashu_amount(total_available, &norm_unit),
            format_cashu_amount(amount, &norm_unit),
        ));
    }
    let tx_id = format!("send_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount,
        unit: norm_unit.clone(),
        operation_type: super::types::OperationType::Send,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let result = super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_send_with_retry(&mint_url, &norm_unit, amount, all_proofs, None, false, true),
    )
    .await;
    let outcome = match result {
        Ok(r) => r,
        Err(e) => {
            super::signals::remove_in_flight_send_request(&tx_id);
            return Err(e);
        }
    };
    let SendExecutionOutcome {
        token_string,
        keep_proofs,
        non_unspent_proofs,
        protected_secrets,
        total_outflow,
        nut02_fee,
    } = outcome;
    let event_secrets = snapshot_mint_event_secrets(&mint_url, &norm_unit);
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    if let Err(e) = update_local_state_after_send(
        &mint_url,
        &norm_unit,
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
        &norm_unit,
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
        && let Err(e) = super::events::create_history_event_with_unit(
            "out",
            total_outflow,
            &norm_unit,
            valid_created,
            valid_destroyed,
        )
        .await
    {
        log::error!("Failed to create history event: {}", e);
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after send: {}", e);
    }
    Ok((token_string, nut02_fee))
}

/// Send ecash tokens locked to a recipient's public key (P2PK / NUT-11, `"sat"` unit).
pub async fn send_tokens_p2pk(
    mint_url: String,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_p2pk_with_fee_unit(
        mint_url,
        "sat",
        amount,
        recipient_pubkey,
        lock_duration_days,
        use_p2bk,
    )
    .await
    .map(|(token, _)| token)
}

/// Send ecash tokens in `unit` locked to a recipient's public key (P2PK / NUT-11).
pub async fn send_tokens_p2pk_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_p2pk_with_fee_unit(
        mint_url,
        unit,
        amount,
        recipient_pubkey,
        lock_duration_days,
        use_p2bk,
    )
    .await
    .map(|(token, _)| token)
}

/// Send ecash tokens in sats locked to a recipient's public key (P2PK / NUT-11) and
/// return `(encoded_token, nut02_fee_sats)`.
pub async fn send_tokens_p2pk_with_fee(
    mint_url: String,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<(String, u64), String> {
    send_tokens_p2pk_with_fee_unit(
        mint_url,
        "sat",
        amount,
        recipient_pubkey,
        lock_duration_days,
        use_p2bk,
    )
    .await
}

/// Send ecash tokens in `unit` locked to a recipient's public key (P2PK / NUT-11) and
/// return `(encoded_token, nut02_fee_minor_units)`.
pub async fn send_tokens_p2pk_with_fee_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<(String, u64), String> {
    let mint_url = normalize_mint_url(&mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth proofs cannot be sent as spendable ecash".to_string());
    }
    log::info!(
        "Sending {} P2PK to {} from {} (lock: {:?} days, p2bk: {})",
        format_cashu_amount(amount, &norm_unit),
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
    send_tokens_with_conditions_inner(
        mint_url,
        &norm_unit,
        amount,
        spending_conditions,
        use_p2bk,
        true,
    )
    .await
}

/// Send ecash tokens locked under custom NUT-10/11 spending conditions (`"sat"` unit).
pub async fn send_tokens_with_conditions(
    mint_url: String,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_with_conditions_inner(mint_url, "sat", amount, spending_conditions, use_p2bk, true)
        .await
        .map(|(token, _)| token)
}

/// Send ecash tokens in `unit` locked under custom NUT-10/11 spending conditions
/// (e.g. multi-unit P2PK nutzaps where the recipient's swap fee is included in the token).
pub async fn send_tokens_with_conditions_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
) -> Result<String, String> {
    send_tokens_with_conditions_inner(mint_url, unit, amount, spending_conditions, use_p2bk, true)
        .await
        .map(|(token, _)| token)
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
    send_tokens_with_conditions_inner(
        mint_url,
        "sat",
        amount,
        spending_conditions,
        use_p2bk,
        false,
    )
    .await
    .map(|(token, _)| token)
}

async fn send_tokens_with_conditions_inner(
    mint_url: String,
    unit: &str,
    amount: u64,
    spending_conditions: CashuSpendingConditionsSpec,
    use_p2bk: bool,
    include_fee: bool,
) -> Result<(String, u64), String> {
    let mint_url = normalize_mint_url(&mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth proofs cannot be sent as spendable ecash".to_string());
    }
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let all_proofs = get_proofs_for_mint_unit(&mint_url, &norm_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for this mint", norm_unit));
    }
    let all_proofs = validate_proofs_with_mint(&mint_url, &norm_unit, all_proofs).await?;
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {}, Required: {}",
            format_cashu_amount(total_available, &norm_unit),
            format_cashu_amount(amount, &norm_unit),
        ));
    }
    let tx_id = format!("send_p2pk_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount,
        unit: norm_unit.clone(),
        operation_type: super::types::OperationType::SendP2pk,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let result = super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_send_with_retry(
            &mint_url,
            &norm_unit,
            amount,
            all_proofs,
            Some(spending_conditions),
            use_p2bk,
            include_fee,
        ),
    )
    .await;
    let outcome = match result {
        Ok(r) => r,
        Err(e) => {
            super::signals::remove_in_flight_send_request(&tx_id);
            return Err(e);
        }
    };
    let SendExecutionOutcome {
        token_string,
        keep_proofs,
        non_unspent_proofs,
        protected_secrets,
        total_outflow,
        nut02_fee,
    } = outcome;
    let event_secrets = snapshot_mint_event_secrets(&mint_url, &norm_unit);
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    if let Err(e) = update_local_state_after_send(
        &mint_url,
        &norm_unit,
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
        &norm_unit,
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
        && let Err(e) = super::events::create_history_event_with_unit(
            "out",
            total_outflow,
            &norm_unit,
            valid_created,
            valid_destroyed,
        )
        .await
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
        "Conditional P2PK send complete: {} on {} (NUT-02 fee: {})",
        format_cashu_amount(amount, &norm_unit),
        mint_url,
        format_cashu_amount(nut02_fee, &norm_unit)
    );
    Ok((token_string, nut02_fee))
}

/// Get the wallet's P2PK public key for receiving locked tokens.
pub fn get_wallet_pubkey() -> Result<String, String> {
    super::nutzap::get_nutzap_p2pk_pubkey()
}

/// Get spendable proofs for a specific `(mint_url, unit)` pair.
fn get_proofs_for_mint_unit(mint_url: &str, unit: &str) -> Result<Vec<ProofData>, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    let mut all_proofs = Vec::new();
    for token in tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
    {
        for proof in &token.proofs {
            if proof.state == super::types::ProofState::Unspent {
                all_proofs.push(proof.clone());
            }
        }
    }
    Ok(all_proofs)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SendAccounting {
    actual_sent_sats: u64,
    swap_fee_sats: u64,
    nut02_fee_sats: u64,
    total_outflow_sats: u64,
    expected_change_sats: u64,
}

/// Reconcile exact satoshi outflow and expected change for a Cashu send.
///
/// Conservation law:
/// - `actual_sent_sats = sum(sent_proofs)` already includes any `OnlineTolerance`
///   overpay and any recipient redemption fee embedded when `include_fee == true`.
/// - `swap_fee_sats` is the mint swap input fee burned during send preparation
///   (0 when no swap occurred).
/// - `nut02_fee_sats` is the total NUT-02 fee paid by the sender (`swap_fee + send_fee`).
/// - `total_outflow_sats = actual_sent_sats + swap_fee_sats` equals the exact
///   wallet balance reduction (`initial_total - expected_change_sats`).
fn compute_send_accounting(
    initial_total: u64,
    sent_proofs: &[CashuProofDto],
    swap_fee_sats: u64,
    send_fee_sats: u64,
    fee_sats: u64,
) -> SendAccounting {
    let actual_sent_sats: u64 = sent_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, u64::saturating_add);
    let effective_swap_fee = if swap_fee_sats > 0 || send_fee_sats > 0 {
        swap_fee_sats
    } else {
        fee_sats
    };
    let nut02_fee_sats = fee_sats.max(swap_fee_sats.saturating_add(send_fee_sats));
    let total_outflow_sats = actual_sent_sats.saturating_add(effective_swap_fee);
    let expected_change_sats = initial_total.saturating_sub(total_outflow_sats);
    SendAccounting {
        actual_sent_sats,
        swap_fee_sats: effective_swap_fee,
        nut02_fee_sats,
        total_outflow_sats,
        expected_change_sats,
    }
}

struct SendExecutionOutcome {
    token_string: String,
    keep_proofs: Vec<ProofData>,
    non_unspent_proofs: Vec<CashuProofInfoDto>,
    protected_secrets: HashSet<String>,
    total_outflow: u64,
    nut02_fee: u64,
}

#[allow(clippy::too_many_arguments)]
async fn call_send_once(
    mint_url: &str,
    unit: &str,
    amount: u64,
    proofs: &[ProofData],
    spending_conditions: Option<CashuSpendingConditionsSpec>,
    use_p2bk: bool,
    include_fee: bool,
    signing_keys_hex: Vec<String>,
) -> Result<SendExecutionOutcome, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let exact_amount = spending_conditions.is_some();
    let proof_dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    let initial_total: u64 = proofs
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let send_res = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SendTokens {
        mint_url: normalize_mint_url(mint_url),
        unit: norm_unit.clone(),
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
    let accounting = compute_send_accounting(
        initial_total,
        &send_res.sent_proofs,
        send_res.swap_fee_sats,
        send_res.send_fee_sats,
        send_res.fee_sats,
    );
    log::info!(
        "Send complete: requested={}, token_value={}, swap_fee={}, total_outflow={}",
        format_cashu_amount(amount, &norm_unit),
        format_cashu_amount(accounting.actual_sent_sats, &norm_unit),
        format_cashu_amount(accounting.swap_fee_sats, &norm_unit),
        format_cashu_amount(accounting.total_outflow_sats, &norm_unit)
    );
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
    if actual_change != accounting.expected_change_sats {
        log::warn!(
            "Change amount mismatch ({}): expected {}, got {} (initial: {}, requested: {}, sent: {}, swap_fee: {})",
            norm_unit,
            accounting.expected_change_sats,
            actual_change,
            initial_total,
            amount,
            accounting.actual_sent_sats,
            accounting.swap_fee_sats
        );
    }
    let total_outflow = if accounting.total_outflow_sats > 0 {
        accounting.total_outflow_sats
    } else {
        amount
    };
    Ok(SendExecutionOutcome {
        token_string: send_res.token_string,
        keep_proofs,
        non_unspent_proofs: non_unspent,
        protected_secrets,
        total_outflow,
        nut02_fee: accounting.nut02_fee_sats,
    })
}

/// Execute send (bearer or P2PK/conditional) via the Cashu engine with automatic
/// `TokenAlreadySpent` retry and CDK 0.18.8 PR #2830 send-saga proof-operation
/// re-binding safeguard.
async fn execute_send_with_retry(
    mint_url: &str,
    unit: &str,
    amount: u64,
    all_proofs: Vec<ProofData>,
    spending_conditions: Option<CashuSpendingConditionsSpec>,
    use_p2bk: bool,
    include_fee: bool,
) -> Result<SendExecutionOutcome, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let signing_keys_hex = collect_p2pk_signing_keys_hex();
    match call_send_once(
        mint_url,
        &norm_unit,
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
                let (cleaned_count, cleaned_sats) =
                    cleanup_spent_proofs_internal(mint_url).await?;
                log::info!(
                    "Cleaned up {} spent proofs ({} sats), retrying {} send",
                    cleaned_count,
                    cleaned_sats,
                    norm_unit
                );
                let fresh_proofs = get_proofs_for_mint_unit(mint_url, &norm_unit)?;
                let fresh_total: u64 = fresh_proofs
                    .iter()
                    .map(|p| p.amount)
                    .try_fold(0u64, |acc, amt| acc.checked_add(amt))
                    .ok_or("Balance overflow")?;
                if fresh_total < amount {
                    return Err(format!(
                        "Insufficient funds after cleanup. Available: {}, Required: {}",
                        format_cashu_amount(fresh_total, &norm_unit),
                        format_cashu_amount(amount, &norm_unit),
                    ));
                }
                let retry_res = call_send_once(
                    mint_url,
                    &norm_unit,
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
    unit: &str,
    keep_proofs: &[ProofData],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    pending_event_id: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let norm_unit = normalize_cashu_unit(unit);
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let retained_secrets: HashSet<String> = keep_proofs.iter().map(|p| p.secret.clone()).collect();
    let del_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        true,
    );
    let mut new_event_id: Option<String> = None;
    let mut replacement_published = keep_proofs.is_empty();
    if !keep_proofs.is_empty() {
        let event_id_hex = super::events::publish_token_event(
            mint_url,
            &norm_unit,
            keep_proofs,
            del_ids,
            Some(pending_event_id.to_string()),
        )
        .await?;
        super::events::update_token_event_id(pending_event_id, &event_id_hex);
        log::info!("Queued new token event: {}", event_id_hex);
        replacement_published = !event_id_hex.starts_with("pending_");
        new_event_id = Some(event_id_hex);
    }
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
    unit: &str,
    keep_proofs: &[ProofData],
    non_unspent_proofs: &[CashuProofInfoDto],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    new_event_id: &Option<String>,
) -> Result<(), String> {
    let norm_unit = normalize_cashu_unit(unit);
    let mut tokens_to_add = Vec::new();
    if let Some(event_id) = new_event_id
        && !keep_proofs.is_empty()
    {
        tokens_to_add.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: norm_unit.clone(),
            proofs: keep_proofs.to_vec(),
            created_at: now_secs(),
        });
    }
    tokens_to_add.extend(build_preserved_non_unspent_tokens(
        mint_url,
        &norm_unit,
        event_secrets,
        non_unspent_proofs,
        protected_secrets,
    ));
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let new_sat_balance =
        super::internal::replace_mint_tokens_atomically(tokens_to_add, &all_event_ids)?;
    super::proofs::rebuild_proof_event_map();
    log::info!(
        "Local state updated after {} send. Sat balance: {} sats",
        norm_unit,
        new_sat_balance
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

    #[test]
    fn compute_send_accounting_reconciles_online_tolerance_and_include_fee_without_double_counting()
    {
        use nostrblue_protocol::cashu_types::CashuProofState;

        let mk_dto = |amount: u64, sec: &str| CashuProofDto {
            id: "009a1f293253e41e".into(),
            amount,
            secret: sec.into(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: CashuProofState::Unspent,
        };

        // 1. OnlineTolerance(1) no-swap overpay with include_fee=true:
        //    requested=10, send_fee=1, sent=[8,4]=12, swap_fee=0, initial=100 -> outflow=12, change=88
        let tol = compute_send_accounting(100, &[mk_dto(8, "a"), mk_dto(4, "b")], 0, 1, 1);
        assert_eq!(tol.actual_sent_sats, 12);
        assert_eq!(tol.swap_fee_sats, 0);
        assert_eq!(tol.nut02_fee_sats, 1);
        assert_eq!(tol.total_outflow_sats, 12);
        assert_eq!(tol.expected_change_sats, 88);

        // 2. Swap with include_fee=true:
        //    requested=10, send_fee=1 (inside sent=11), swap_fee=1 (burned), fee_sats=2, initial=100
        //    -> outflow = 11 + 1 = 12 (NOT 11 + 2 = 13!), expected_change = 88
        let swapped_inc = compute_send_accounting(100, &[mk_dto(8, "a"), mk_dto(2, "b"), mk_dto(1, "c")], 1, 1, 2);
        assert_eq!(swapped_inc.actual_sent_sats, 11);
        assert_eq!(swapped_inc.swap_fee_sats, 1);
        assert_eq!(swapped_inc.nut02_fee_sats, 2);
        assert_eq!(swapped_inc.total_outflow_sats, 12);
        assert_eq!(swapped_inc.expected_change_sats, 88);

        // 3. Exact escrow swap with include_fee=false:
        //    requested=10, send_fee=0, sent=10, swap_fee=1, fee_sats=1, initial=100
        //    -> outflow = 11, expected_change = 89
        let exact_swap = compute_send_accounting(100, &[mk_dto(8, "a"), mk_dto(2, "b")], 1, 0, 1);
        assert_eq!(exact_swap.actual_sent_sats, 10);
        assert_eq!(exact_swap.swap_fee_sats, 1);
        assert_eq!(exact_swap.nut02_fee_sats, 1);
        assert_eq!(exact_swap.total_outflow_sats, 11);
        assert_eq!(exact_swap.expected_change_sats, 89);

        // 4. Exact match with include_fee=false, no swap:
        let exact_no_swap = compute_send_accounting(100, &[mk_dto(8, "a"), mk_dto(2, "b")], 0, 0, 0);
        assert_eq!(exact_no_swap.nut02_fee_sats, 0);
        assert_eq!(exact_no_swap.total_outflow_sats, 10);
        assert_eq!(exact_no_swap.expected_change_sats, 90);
    }
}
