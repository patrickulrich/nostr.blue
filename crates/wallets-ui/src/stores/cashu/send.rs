//! Send operations
//!
//! Functions for sending ecash tokens, including P2PK sends.
use super::internal::{
    build_preserved_non_unspent_tokens, cleanup_spent_proofs_internal, collect_p2pk_signing_keys,
    create_ephemeral_wallet, get_non_spent_proofs_for_mint, is_insufficient_funds_error_string,
    is_token_spent_error_string, parse_cashu_p2pk_pubkey, rebind_send_saga_proof_operation,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, validate_proofs_with_mint,
    MintNonSpentProofs,
};
use super::proofs::{cdk_proof_to_proof_data, proof_data_to_cdk_proof};
use super::signals::{try_acquire_mint_lock, WALLET_STATE, WALLET_TOKENS};
use super::types::{
    InFlightSendRequest, ProofData, TokenData,
    WalletTokensStoreStoreExt,
};
use crate::platform::timestamp::now_secs;
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::EventId;
/// Estimate the fee for sending a given amount from a mint (strictly read-only).
///
/// Uses CDK 0.18.8's read-only proof-selection and keyset-fee APIs directly on the
/// cached wallet without calling `prepare_send` or mutating `localstore` (no proof
/// reservations, no sagas, no ephemeral wallet writes).
pub async fn estimate_send_fee(mint_url: String, amount: u64) -> Result<u64, String> {
    use cdk::Amount;
    use cdk_common::wallet::KeysetLoadPolicy;
    let mint_url = normalize_mint_url(&mint_url);
    let all_proofs = get_proofs_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| u64::from(p.amount))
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
    let wallet = cashu_cdk_bridge::get_wallet(&mint_url).await?;
    let keysets = wallet
        .keysets(KeysetLoadPolicy::CacheThenNetwork)
        .await
        .map_err(|e| format!("Failed to load mint keysets: {e}"))?;
    let active_keyset_ids: Vec<cdk::nuts::Id> = keysets
        .iter()
        .filter(|k| k.active == Some(true))
        .map(|k| k.id)
        .collect();
    let fees_and_amounts = wallet
        .get_keyset_fees_and_amounts()
        .await
        .map_err(|e| format!("Failed to load keyset fees: {e}"))?;
    let active_id = active_keyset_ids
        .first()
        .copied()
        .or_else(|| keysets.first().map(|k| k.id))
        .ok_or_else(|| "Mint has no active keysets".to_string())?;
    let active_fee_and_amounts = fees_and_amounts
        .get(&active_id)
        .ok_or_else(|| "Missing fee schedule for active keyset".to_string())?;

    // Recipient fee when `include_fee: true` (splitting target amount across active denominations).
    let send_split = Amount::from(amount)
        .split_with_fee(active_fee_and_amounts)
        .map_err(|e| format!("Failed to estimate send split: {e}"))?;
    let send_fee = wallet
        .get_keyset_count_fee(&active_id, send_split.len() as u64)
        .await
        .map_err(|e| format!("Failed to estimate send fee: {e}"))?;
    let target_with_send_fee = Amount::from(amount)
        .checked_add(send_fee)
        .ok_or("Send amount + fee overflow")?;

    let selected = cdk::Wallet::select_proofs(
        target_with_send_fee,
        all_proofs,
        &active_keyset_ids,
        &fees_and_amounts,
        true,
    )
    .map_err(|e| format!("Failed to estimate fee: {e}"))?;
    let selected_total: u64 = selected
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Selected proof balance overflow")?;
    let selected_input_fee = wallet
        .get_proofs_fee(&selected)
        .await
        .map_err(|e| format!("Failed to calculate input fee: {e}"))?
        .total;

    // Match `SendKind::OnlineTolerance(Amount::from(1))`: if selected proofs already match
    // `amount + send_fee` within 1 sat tolerance, no swap is needed; otherwise we pay the
    // swap input fee plus the recipient send fee.
    let target_u64 = u64::from(target_with_send_fee);
    let fee = if selected_total >= target_u64 && selected_total <= target_u64.saturating_add(1) {
        u64::from(selected_input_fee)
    } else {
        u64::from(selected_input_fee).saturating_add(u64::from(send_fee))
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
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {} sats, Required: {} sats",
            total_available, amount,
        ));
    }
    let tx_id = format!("send_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.to_string()).collect();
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
        execute_send_with_retry(&mint_url, amount, all_proofs, None, false),
    )
    .await;
    let (token_string, keep_proofs, non_unspent_proofs, protected_secrets) = match result {
        Ok(r) => r,
        Err(e) => {
            super::signals::remove_in_flight_send_request(&tx_id);
            return Err(e);
        }
    };
    // Re-read active event IDs + secrets AFTER retry so any TokenAlreadySpent cleanup
    // event created inside execute_send_with_retry is accounted for, and never NIP-09
    // delete an event that still holds Reserved/Pending/PendingSpent proofs.
    let event_secrets = snapshot_mint_event_secrets(&mint_url);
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
/// Send ecash tokens locked to a recipient's public key (P2PK / NUT-11)
///
/// This creates tokens that can only be spent by the holder of the corresponding
/// private key. The recipient can be specified as:
/// - A hex pubkey (64 chars)
/// - An npub (bech32 encoded)
pub async fn send_tokens_p2pk(
    mint_url: String,
    amount: u64,
    recipient_pubkey: String,
    lock_duration_days: Option<u64>,
    use_p2bk: bool,
) -> Result<String, String> {
    use cdk::nuts::{Conditions, SpendingConditions};
    let mint_url = normalize_mint_url(&mint_url);
    log::info!(
        "Sending {} sats P2PK to {} from {} (lock: {:?} days, p2bk: {})",
        amount,
        recipient_pubkey,
        mint_url,
        lock_duration_days,
        use_p2bk
    );
    let cdk_pubkey = parse_cashu_p2pk_pubkey(&recipient_pubkey)?;
    let conditions = match lock_duration_days {
        Some(days) if days > 0 => {
            let lock_secs = days
                .checked_mul(86_400)
                .ok_or_else(|| "Lock duration overflow".to_string())?;
            let locktime = now_secs()
                .checked_add(lock_secs)
                .ok_or_else(|| "Locktime timestamp overflow".to_string())?;
            // Per NUT-11, locktime with `refund_keys: None` sets required_sigs = 0
            // (anyone-can-spend after expiry). Always bind a sender refund pubkey
            // (preferring the wallet's NIP-60 P2PK key so NIP-07/46/55 signers can
            // always reclaim expired tokens).
            let sender_refund_pubkey = WALLET_STATE
                .peek()
                .as_ref()
                .and_then(|w| w.privkey.as_deref())
                .and_then(|hex| cdk::nuts::SecretKey::from_hex(hex).ok())
                .map(|sk| sk.public_key())
                .or_else(|| {
                    crate::stores::auth_store::get_pubkey()
                        .and_then(|pk| parse_cashu_p2pk_pubkey(&pk).ok())
                })
                .ok_or_else(|| {
                    "Cannot create time-locked P2PK token without a sender refund key".to_string()
                })?;
            Some(
                Conditions::new(
                    Some(locktime),
                    None,
                    Some(vec![sender_refund_pubkey]),
                    None,
                    None,
                    None,
                )
                .map_err(|e| format!("Invalid P2PK locktime conditions: {}", e))?,
            )
        }
        _ => None,
    };
    let spending_conditions = SpendingConditions::new_p2pk(cdk_pubkey, conditions);
    send_tokens_with_conditions(mint_url, amount, spending_conditions, use_p2bk).await
}

/// Send ecash tokens locked under custom NUT-10/11 [`SpendingConditions`]
/// (e.g. 2-of-3 P2PK multisig with seller-recovery locktime for Mostro Cashu escrow).
pub async fn send_tokens_with_conditions(
    mint_url: String,
    amount: u64,
    spending_conditions: cdk::nuts::SpendingConditions,
    use_p2bk: bool,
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
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Balance overflow")?;
    if total_available < amount {
        return Err(format!(
            "Insufficient funds. Available: {} sats, Required: {} sats",
            total_available, amount,
        ));
    }
    let tx_id = format!("send_p2pk_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = all_proofs.iter().map(|p| p.secret.to_string()).collect();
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
    // Re-read active event IDs + secrets AFTER retry so any TokenAlreadySpent cleanup
    // event is accounted for and events holding Reserved/Pending proofs are never NIP-09 deleted.
    let event_secrets = snapshot_mint_event_secrets(&mint_url);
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
///
/// Standardized on NIP-61's canonical `"02" + x_only` 66-char compressed pubkey
/// format (`get_nutzap_p2pk_pubkey()`).
pub fn get_wallet_pubkey() -> Result<String, String> {
    super::nutzap::get_nutzap_p2pk_pubkey()
}
/// Get spendable satoshi CDK proofs for a specific mint
fn get_proofs_for_mint(mint_url: &str) -> Result<Vec<cdk::nuts::Proof>, String> {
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
                all_proofs.push(proof_data_to_cdk_proof(proof)?);
            }
        }
    }
    Ok(all_proofs)
}
type SendExecutionResult = (
    String,
    Vec<cdk::nuts::Proof>,
    Vec<cdk::types::ProofInfo>,
    std::collections::HashSet<String>,
);

/// Execute send (bearer or P2PK/conditional) via CDK's native `Wallet::prepare_send`
/// with automatic `TokenAlreadySpent` retry and the CDK 0.18.8 PR #2830 send-saga
/// proof-operation re-binding safeguard.
///
/// Returns `(token_string, unspent_keep_proofs, non_unspent_proofs, protected_reserved_or_pending_secrets)`.
async fn execute_send_with_retry(
    mint_url: &str,
    amount: u64,
    all_proofs: Vec<cdk::nuts::Proof>,
    spending_conditions: Option<cdk::nuts::SpendingConditions>,
    use_p2bk: bool,
) -> Result<SendExecutionResult, String> {
    use cdk::nuts::CurrencyUnit;
    use cdk::wallet::{SendKind, SendOptions};
    use cdk::Amount;
    let send_kind = if spending_conditions.is_some() {
        SendKind::OnlineExact
    } else {
        SendKind::OnlineTolerance(Amount::from(1))
    };
    let p2pk_signing_keys = collect_p2pk_signing_keys().await;
    let result = async {
        let wallet = create_ephemeral_wallet(mint_url, all_proofs.clone()).await?;
        let prepared = wallet
            .prepare_send(
                Amount::from(amount),
                SendOptions {
                    conditions: spending_conditions.clone(),
                    include_fee: true,
                    send_kind,
                    use_p2bk,
                    p2pk_signing_keys: p2pk_signing_keys.clone(),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        let operation_id = prepared.operation_id();
        let fee = u64::from(prepared.fee());
        log::info!("Send fee: {} sats", fee);
        let token = prepared.confirm(None).await.map_err(|e| e.to_string())?;
        let mint_keysets = super::signals::SHARED_LOCALSTORE
            .read()
            .clone()
            .map(|db| (db, wallet.mint_url.clone()));
        let keysets_info = match mint_keysets {
            Some((db, url)) => cdk_common::database::WalletDatabase::get_mint_keysets(&*db, url)
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let sent_proofs = token
            .proofs(&keysets_info)
            .map_err(|e| format!("Failed to extract sent proofs from token: {e}"))?;
        if let Err(e) = rebind_send_saga_proof_operation(operation_id, &sent_proofs).await {
            log::warn!("Send saga PR #2830 rebind warning: {e}");
        }
        let sent_secrets: std::collections::HashSet<String> = sent_proofs
            .into_iter()
            .map(|p| p.secret.to_string())
            .collect();
        let MintNonSpentProofs {
            unspent,
            non_unspent,
            mut protected_secrets,
        } = get_non_spent_proofs_for_mint(mint_url, CurrencyUnit::Sat).await?;
        // Sent proofs sit as PendingSpent in localstore until claimed by the recipient;
        // exclude them from `keep_proofs` AND from `protected_secrets` so the spent
        // input event can be superseded cleanly while other in-flight proofs remain protected.
        for s in &sent_secrets {
            protected_secrets.remove(s);
        }
        let keep_proofs: Vec<cdk::nuts::Proof> = unspent
            .into_iter()
            .filter(|p| !sent_secrets.contains(&p.secret.to_string()))
            .collect();
        let initial_total: u64 = all_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        let actual_change: u64 = keep_proofs
            .iter()
            .map(|p| u64::from(p.amount))
            .fold(0u64, |acc, amt| acc.saturating_add(amt));
        let expected_change = initial_total.saturating_sub(amount).saturating_sub(fee);
        if actual_change != expected_change {
            log::warn!(
                "Change amount mismatch: expected {} sats, got {} sats (initial: {}, sent: {}, fee: {})",
                expected_change, actual_change, initial_total, amount, fee
            );
        }
        Ok::<
            (
                cdk::nuts::Token,
                Vec<cdk::nuts::Proof>,
                Vec<cdk::types::ProofInfo>,
                std::collections::HashSet<String>,
            ),
            String,
        >((token, keep_proofs, non_unspent, protected_secrets))
    }
        .await;
    match result {
        Ok((token, proofs, non_unspent, protected)) => {
            Ok((token.to_string(), proofs, non_unspent, protected))
        }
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
                    .map(|p| u64::from(p.amount))
                    .try_fold(0u64, |acc, amt| acc.checked_add(amt))
                    .ok_or("Balance overflow")?;
                if fresh_total < amount {
                    return Err(format!(
                        "Insufficient funds after cleanup. Available: {} sats, Required: {} sats",
                        fresh_total, amount,
                    ));
                }
                let wallet = create_ephemeral_wallet(mint_url, fresh_proofs).await?;
                let prepared = wallet
                    .prepare_send(
                        Amount::from(amount),
                        SendOptions {
                            conditions: spending_conditions,
                            include_fee: true,
                            send_kind,
                            use_p2bk,
                            p2pk_signing_keys,
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(|e| format!("Retry failed: {}", e))?;
                let operation_id = prepared.operation_id();
                let fee = u64::from(prepared.fee());
                let token = prepared
                    .confirm(None)
                    .await
                    .map_err(|e| format!("Retry confirm failed: {}", e))?;
                let mint_keysets = super::signals::SHARED_LOCALSTORE
                    .read()
                    .clone()
                    .map(|db| (db, wallet.mint_url.clone()));
                let keysets_info = match mint_keysets {
                    Some((db, url)) => cdk_common::database::WalletDatabase::get_mint_keysets(&*db, url)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                let sent_proofs = token
                    .proofs(&keysets_info)
                    .map_err(|e| format!("Failed to extract sent proofs from retry token: {e}"))?;
                if let Err(e) = rebind_send_saga_proof_operation(operation_id, &sent_proofs).await {
                    log::warn!("Send saga PR #2830 retry rebind warning: {e}");
                }
                let sent_secrets: std::collections::HashSet<String> = sent_proofs
                    .into_iter()
                    .map(|p| p.secret.to_string())
                    .collect();
                let MintNonSpentProofs {
                    unspent,
                    non_unspent,
                    mut protected_secrets,
                } = get_non_spent_proofs_for_mint(mint_url, CurrencyUnit::Sat).await?;
                for s in &sent_secrets {
                    protected_secrets.remove(s);
                }
                let keep_proofs: Vec<cdk::nuts::Proof> = unspent
                    .into_iter()
                    .filter(|p| !sent_secrets.contains(&p.secret.to_string()))
                    .collect();
                let actual_change: u64 = keep_proofs
                    .iter()
                    .map(|p| u64::from(p.amount))
                    .fold(0u64, |acc, amt| acc.saturating_add(amt));
                let expected_change = fresh_total.saturating_sub(amount).saturating_sub(fee);
                if actual_change != expected_change {
                    log::warn!(
                        "Change amount mismatch (retry): expected {} sats, got {} sats (initial: {}, sent: {}, fee: {})",
                        expected_change, actual_change, fresh_total, amount, fee
                    );
                }
                log::info!("Send succeeded after cleanup and retry");
                Ok((token.to_string(), keep_proofs, non_unspent, protected_secrets))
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
    keep_proofs: &[cdk::nuts::Proof],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &std::collections::HashSet<String>,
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
        let proof_data: Vec<ProofData> = keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
        let event_id_hex = super::events::publish_token_event(
            mint_url,
            "sat",
            &proof_data,
            all_event_ids,
            Some(pending_event_id.to_string()),
        )
        .await?;
        super::events::update_token_event_id(pending_event_id, &event_id_hex);
        log::info!("Queued new token event: {}", event_id_hex);
        replacement_published = !event_id_hex.starts_with("pending_");
        new_event_id = Some(event_id_hex);
    }
    let retained_secrets: std::collections::HashSet<String> =
        keep_proofs.iter().map(|p| p.secret.to_string()).collect();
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
/// Update local state after a successful send using atomic token replacement
///
/// Uses crash-safe atomic replacement: add new tokens BEFORE deleting old ones.
/// This ensures worst case on crash is duplicate tokens (recoverable), never lost tokens.
fn update_local_state_after_send(
    mint_url: &str,
    keep_proofs: &[cdk::nuts::Proof],
    non_unspent_proofs: &[cdk::types::ProofInfo],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &std::collections::HashSet<String>,
    new_event_id: &Option<String>,
) -> Result<(), String> {
    let mut tokens_to_add = Vec::new();
    if let Some(event_id) = new_event_id
        && !keep_proofs.is_empty()
    {
        let keep_proof_data: Vec<ProofData> =
            keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
        tokens_to_add.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: "sat".to_string(),
            proofs: keep_proof_data,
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
/// Watch proof states to detect when sent tokens are claimed by recipient
///
/// This uses NUT-17 WebSocket subscriptions (or polling fallback) to monitor
/// when the proofs in a sent token are spent by the recipient.
///
/// # Arguments
/// * `mint_url` - The mint URL where tokens were sent from
/// * `y_values` - The Y values (proof secrets) of the sent proofs
/// * `on_claimed` - Callback function invoked when tokens are claimed
///
/// # Example
/// ```ignore
/// // After sending tokens, extract Y values and watch for claims
/// let y_values = extract_y_values_from_token(&token);
/// watch_sent_token_claims(mint_url, y_values, || {
///     log::info!("Tokens were claimed by recipient!");
/// });
/// ```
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
/// Poll proof states to detect when tokens are claimed (fallback for no WebSocket)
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
/// Extract Y values from a token string for proof state tracking
///
/// Y values are computed as hash_to_curve(secret) for each proof.
/// These can be used to check proof state via NUT-07 or subscribe via NUT-17.
pub fn extract_y_values_from_token(token_str: &str) -> Result<Vec<String>, String> {
    use cdk::dhke::hash_to_curve;
    use cdk::nuts::Token;
    let token: Token = token_str
        .parse()
        .map_err(|e| format!("Failed to parse token: {}", e))?;
    let secrets: Vec<cdk::secret::Secret> = match &token {
        Token::TokenV3(v3) => v3
            .token
            .iter()
            .flat_map(|t| t.proofs.iter().map(|p| p.secret.clone()))
            .collect(),
        Token::TokenV4(v4) => v4
            .token
            .iter()
            .flat_map(|t| t.proofs.iter().map(|p| p.secret.clone()))
            .collect(),
    };
    if secrets.is_empty() {
        return Err("Token contains no proofs".to_string());
    }
    let y_values: Result<Vec<String>, String> = secrets
        .iter()
        .map(|secret| {
            hash_to_curve(secret.as_bytes())
                .map(|y| y.to_string())
                .map_err(|e| format!("Failed to compute Y for secret: {}", e))
        })
        .collect();
    y_values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_wallet_pubkey_matches_nip61_02_prefix_convention() {
        let mut odd_sk = None;
        for _ in 0..64 {
            let sk = cdk::nuts::SecretKey::generate();
            if sk.public_key().to_hex().starts_with("03") {
                odd_sk = Some(sk);
                break;
            }
        }
        let sk = odd_sk.expect("generated odd-parity key");
        let x_only = sk.public_key().x_only_public_key();
        let nip61_pk = format!("02{}", hex::encode(x_only.serialize()));
        let parsed = parse_cashu_p2pk_pubkey(&nip61_pk).expect("NIP-61 02-prefixed pubkey parses");
        assert_eq!(parsed.x_only_public_key(), x_only);
    }
}
