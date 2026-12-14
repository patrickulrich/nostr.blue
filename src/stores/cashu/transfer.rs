//! Cross-mint transfers
//!
//! Functions for transferring tokens between mints via Lightning.
use super::internal::{create_ephemeral_wallet, get_or_create_wallet};
use super::mint_mgmt::get_mint_balance;
use super::proofs::{
    cdk_proof_to_proof_data, proof_data_to_cdk_proof, register_proofs_in_event_map,
};
use super::signals::{try_acquire_mint_lock, TRANSFER_PROGRESS, WALLET_TOKENS};
use super::types::{
    PendingMintQuotesStoreStoreExt, ProofData, TokenData, TransferProgress, TransferResult,
    WalletTokensStoreStoreExt,
};
use super::utils::normalize_mint_url;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr::prelude::EventId;
/// Transfer tokens from one mint to another via Lightning
///
/// This performs a melt at the source mint and mint at the target mint,
/// effectively moving tokens between mints via Lightning payment.
pub async fn transfer_between_mints(
    source_mint: String,
    target_mint: String,
    amount: u64,
) -> Result<TransferResult, String> {
    use cdk::Amount;
    let source_mint = normalize_mint_url(&source_mint);
    let target_mint = normalize_mint_url(&target_mint);
    log::info!(
        "Starting cross-mint transfer: {} sats from {} to {}",
        amount,
        source_mint,
        target_mint
    );
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMintQuote);
    if source_mint == target_mint {
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: "Source and target mints must be different".to_string(),
        });
        return Err("Source and target mints must be different".to_string());
    }
    if amount == 0 {
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: "Amount must be greater than 0".to_string(),
        });
        return Err("Amount must be greater than 0".to_string());
    }
    let source_balance = get_mint_balance(&source_mint);
    if source_balance < amount {
        let error = format!(
            "Insufficient balance at source mint. Have: {} sats, need: {} sats",
            source_balance, amount,
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let _source_lock = try_acquire_mint_lock(&source_mint).ok_or_else(|| {
        let error = format!(
            "Another operation is in progress for source mint: {}",
            source_mint,
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    let _target_lock = try_acquire_mint_lock(&target_mint).ok_or_else(|| {
        let error = format!(
            "Another operation is in progress for target mint: {}",
            target_mint,
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    log::info!("Creating mint quote at target mint for {} sats", amount);
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMintQuote);
    let target_wallet = get_or_create_wallet(&target_mint).await?;
    let mint_quote = target_wallet
        .mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(Amount::from(amount)), None, None)
        .await
        .map_err(|e| {
            let error = format!("Failed to create mint quote at target: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
    log::info!("Mint quote created: {}", mint_quote.id);
    // Register target mint quote immediately so recovery can claim paid quotes
    // if polling times out or the app crashes after source melt settles.
    let pending_mint_quote = super::types::MintQuoteInfo::from_cdk(&mint_quote, target_mint.clone());
    super::signals::PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .push(pending_mint_quote);
    if let Err(e) = super::events::publish_quote_event(
        &mint_quote.id,
        &target_mint,
        14,
    )
    .await
    {
        log::warn!("Failed to publish NIP-60 kind-7374 for transfer target quote: {}", e);
    }
    log::info!("Creating melt quote at source mint");
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMeltQuote);
    let source_wallet = get_or_create_wallet(&source_mint).await?;
    let melt_quote = source_wallet
        .melt_quote(cdk::nuts::PaymentMethod::BOLT11, mint_quote.request.clone(), None, None)
        .await
        .map_err(|e| {
            let error = format!("Failed to create melt quote at source: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
    let fee_estimate = u64::from(melt_quote.fee_reserve);
    let total_needed = amount + fee_estimate;
    log::info!(
        "Melt quote created: {}, fee reserve: {} sats",
        melt_quote.id,
        fee_estimate
    );
    if source_balance < total_needed {
        let error = format!(
            "Insufficient balance including fees. Have: {} sats, need: {} sats (amount: {} + fee: {})",
            source_balance,
            total_needed,
            amount,
            fee_estimate,
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::QuotesReady {
        amount,
        fee_estimate,
    });
    log::info!("Preparing proofs for melt");
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Melting);
    let (all_proofs, event_ids_to_delete) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| super::utils::mint_matches(&t.mint, &source_mint))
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
    let wallet_with_proofs = create_ephemeral_wallet(&source_mint, all_proofs).await?;
    let prepared = wallet_with_proofs.prepare_melt(&melt_quote.id, std::collections::HashMap::new()).await.map_err(|e| {
        let error = format!("Transfer melt prepare failed: {}", e);
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    let finalized = prepared.confirm().await.map_err(|e| {
        let error = format!("Transfer melt confirm failed: {}", e);
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    let paid = finalized.state() == cdk::nuts::MeltQuoteState::Paid;
    let fee_paid = u64::from(finalized.fee_paid());
    log::info!("Melt result: paid={}, fee_paid={} sats", paid, fee_paid);
    if !paid {
        let error = "Lightning payment failed".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let source_keep_proofs = wallet_with_proofs
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to get remaining proofs: {}", e))?;
    // Immediately reconcile source mint state (local + NIP-60) right after the
    // source melt confirms, BEFORE polling target mint, so a polling timeout or
    // transient error at the target never strands source change proofs or leaves
    // spent source token events undeleted.
    let mut source_new_event_id: Option<String> = None;
    if !source_keep_proofs.is_empty() {
        let proof_data: Vec<ProofData> = source_keep_proofs
            .iter()
            .map(cdk_proof_to_proof_data)
            .collect();
        match super::events::publish_token_event(
            &source_mint,
            "sat",
            &proof_data,
            event_ids_to_delete.clone(),
            None,
        )
        .await
        {
            Ok(event_id) => {
                source_new_event_id = Some(event_id);
                log::info!("Queued source token event: {:?}", source_new_event_id);
            }
            Err(e) => {
                log::warn!("Failed to publish source change token event after melt: {}", e);
            }
        }
    }
    if !event_ids_to_delete.is_empty() {
        let deleted: Vec<EventId> = event_ids_to_delete
            .iter()
            .filter_map(|id| EventId::parse(id).ok())
            .collect();
        if !deleted.is_empty() {
            if let Err(queue_err) = super::events::publish_deletion_request(&deleted, "").await {
                log::warn!("Failed to queue transfer source deletion event: {}", queue_err);
            }
        }
    }
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.retain(|t| !event_ids_to_delete.contains(&t.event_id));
        if !source_keep_proofs.is_empty() {
            let proof_data: Vec<ProofData> = source_keep_proofs
                .iter()
                .map(cdk_proof_to_proof_data)
                .collect();
            let event_id = source_new_event_id.clone().unwrap_or_else(|| {
                format!(
                    "pending_{}",
                    uuid::Uuid::new_v4(),
                )
            });
            tokens.push(TokenData {
                event_id: event_id.clone(),
                mint: source_mint.clone(),
                unit: "sat".to_string(),
                proofs: proof_data.clone(),
                created_at: crate::platform::timestamp::now_secs(),
            });
            register_proofs_in_event_map(&event_id, &proof_data);
        }
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    log::info!("Payment sent, waiting for mint quote to be paid");
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::WaitingForPayment);
    let max_attempts = 60;
    let mut mint_quote_paid = false;
    for attempt in 0..max_attempts {
        let state = target_wallet
            .check_mint_quote_status(&mint_quote.id)
            .await
            .map_err(|e| format!("Failed to check mint quote status: {}", e))?;
        if state.state == cdk::nuts::MintQuoteState::Paid {
            mint_quote_paid = true;
            log::info!("Mint quote is paid after {} attempts", attempt + 1);
            break;
        }
        if state.state == cdk::nuts::MintQuoteState::Issued {
            let error = "Mint quote was already issued".to_string();
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
        crate::platform::timer::sleep_ms(2000).await;
    }
    if !mint_quote_paid {
        let error = "Timeout waiting for Lightning payment confirmation".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    log::info!("Minting tokens at target mint");
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Minting);
    let target_proofs = target_wallet
        .mint(&mint_quote.id, cdk::amount::SplitTarget::default(), None)
        .await
        .map_err(|e| {
            let error = format!("Failed to mint tokens at target: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
    let amount_received: u64 = target_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Amount overflow")?;
    log::info!(
        "Minted {} sats at target mint ({} proofs)",
        amount_received,
        target_proofs.len()
    );
    super::events::wallet_signer().await?;
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let target_new_event_id: String = {
        let proof_data: Vec<ProofData> =
            target_proofs.iter().map(cdk_proof_to_proof_data).collect();
        let event_id =
            super::events::publish_token_event(&target_mint, "sat", &proof_data, vec![], None)
                .await?;
        log::info!("Queued target token event: {}", event_id);
        event_id
    };
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        let target_proof_data: Vec<ProofData> =
            target_proofs.iter().map(cdk_proof_to_proof_data).collect();
        let target_event_id = target_new_event_id.clone();
        tokens.push(TokenData {
            event_id: target_event_id.clone(),
            mint: target_mint.clone(),
            unit: "sat".to_string(),
            proofs: target_proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
        register_proofs_in_event_map(&target_event_id, &target_proof_data);
    }
    super::signals::PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != mint_quote.id);
    super::signals::update_wallet_balances();
    let amount_sent = amount + fee_paid;
    let result = TransferResult {
        amount_sent,
        amount_received,
        fees_paid: fee_paid,
    };
    log::info!(
        "Transfer complete: sent {} sats, received {} sats, fees {} sats",
        amount_sent,
        amount_received,
        fee_paid
    );
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Completed {
        amount_received,
        fees_paid: fee_paid,
    });
    Ok(result)
}
/// Estimate fees for a cross-mint transfer
///
/// Creates quotes at both mints to determine the fee reserve that would be required.
/// Returns (fee_estimate, amount).
pub async fn estimate_transfer_fees(
    source_mint: String,
    target_mint: String,
    amount: u64,
) -> Result<(u64, u64), String> {
    use cdk::Amount;
    let source_mint = normalize_mint_url(&source_mint);
    let target_mint = normalize_mint_url(&target_mint);
    log::info!(
        "Estimating transfer fees: {} sats from {} to {}",
        amount,
        source_mint,
        target_mint
    );
    if source_mint == target_mint {
        return Err("Source and target mints must be different".to_string());
    }
    if amount == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    let target_wallet = get_or_create_wallet(&target_mint).await?;
    let mint_quote = target_wallet
        .mint_quote(cdk::nuts::PaymentMethod::BOLT11, Some(Amount::from(amount)), None, None)
        .await
        .map_err(|e| format!("Failed to create mint quote: {}", e))?;
    let source_wallet = get_or_create_wallet(&source_mint).await?;
    let melt_quote = source_wallet
        .melt_quote(cdk::nuts::PaymentMethod::BOLT11, mint_quote.request.clone(), None, None)
        .await
        .map_err(|e| format!("Failed to create melt quote: {}", e))?;
    let fee_estimate = u64::from(melt_quote.fee_reserve);
    let total_needed = amount + fee_estimate;
    log::info!(
        "Transfer fee estimate: {} sats (total needed: {} sats)",
        fee_estimate,
        total_needed
    );
    Ok((fee_estimate, amount))
}
