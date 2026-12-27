//! Cross-mint transfers
//!
//! Functions for transferring tokens between mints via Lightning.
use super::internal::{
    build_preserved_non_unspent_tokens, create_ephemeral_wallet, get_non_spent_proofs_for_mint,
    get_or_create_wallet, safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::lightning::{melt_outcome, MeltOutcome};
use super::mint_mgmt::get_mint_spendable_balance;
use super::proofs::{
    cdk_proof_to_proof_data, proof_data_to_cdk_proof, register_proofs_in_event_map,
};
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, try_acquire_mint_lock, TRANSFER_PROGRESS, WALLET_TOKENS,
};
use super::types::{
    InFlightMeltRequest, PendingMintQuotesStoreStoreExt, ProofData, TokenData, TransferProgress,
    TransferResult, WalletTokensStoreStoreExt,
};
use super::utils::normalize_mint_url;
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
    let source_balance = get_mint_spendable_balance(&source_mint);
    if source_balance < amount {
        let error = format!(
            "Insufficient spendable balance at source mint. Have: {} sats, need: {} sats",
            source_balance, amount,
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    // Acquire per-mint locks in canonical sorted order so concurrent
    // opposite-direction transfers do not fail spuriously.
    let (first_mint, second_mint) = if source_mint < target_mint {
        (&source_mint, &target_mint)
    } else {
        (&target_mint, &source_mint)
    };
    let _first_lock = try_acquire_mint_lock(first_mint).ok_or_else(|| {
        let error = format!("Another operation is in progress for mint: {}", first_mint);
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    let _second_lock = try_acquire_mint_lock(second_mint).ok_or_else(|| {
        let error = format!("Another operation is in progress for mint: {}", second_mint);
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
    let invoice_expectation = crate::utils::bolt11::InvoiceExpectation::for_sats(amount)
        .inspect_err(|e| {
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed { error: e.clone() });
        })?;
    if let Err(e) =
        crate::utils::bolt11::validate_invoice(&mint_quote.request, invoice_expectation)
    {
        let error = format!("Target mint returned invalid invoice: {}", e);
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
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
    if u64::from(melt_quote.amount) != amount {
        let error = format!(
            "Source mint melt quote amount mismatch: expected {} sats, got {} sats",
            amount,
            u64::from(melt_quote.amount)
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let fee_estimate = u64::from(melt_quote.fee_reserve);
    let total_needed = amount.checked_add(fee_estimate).ok_or_else(|| {
        let error = "Transfer amount + fee overflow".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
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
    let event_secrets_before = snapshot_mint_event_secrets(&source_mint);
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
                if proof.state == super::types::ProofState::Unspent {
                    all_proofs.push(proof_data_to_cdk_proof(proof)?);
                }
            }
        }
        (all_proofs, event_ids)
    };
    // Persist crash-recovery record BEFORE `prepare_melt` reserves proofs.
    let tx_id = format!("transfer_melt_{}", uuid::Uuid::new_v4());
    let in_flight = InFlightMeltRequest {
        transaction_id: tx_id.clone(),
        mint_url: source_mint.clone(),
        quote_id: melt_quote.id.clone(),
        proofs_used: all_proofs.iter().map(cdk_proof_to_proof_data).collect(),
        amount,
        fee_reserve: fee_estimate,
        created_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = persist_single_in_flight_request(&in_flight).await {
        let error = format!("Cannot proceed with transfer: failed to persist recovery data: {}", e);
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    add_in_flight_melt_request(in_flight);

    let wallet_with_proofs = match create_ephemeral_wallet(&source_mint, all_proofs).await {
        Ok(w) => w,
        Err(e) => {
            remove_in_flight_melt_request(&tx_id);
            let _ = persist_in_flight_melt_requests().await;
            let error = format!("Failed to initialize source wallet: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    let prepared = match wallet_with_proofs
        .prepare_melt(&melt_quote.id, std::collections::HashMap::new())
        .await
    {
        Ok(p) => p,
        Err(e) => {
            remove_in_flight_melt_request(&tx_id);
            let _ = persist_in_flight_melt_requests().await;
            let error = format!("Transfer melt prepare failed: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    let finalized = match prepared.confirm().await {
        Ok(f) => f,
        Err(e) => {
            if melt_outcome(&source_mint, &melt_quote.id).await == MeltOutcome::Settled {
                remove_in_flight_melt_request(&tx_id);
                let _ = persist_in_flight_melt_requests().await;
            }
            let error = format!("Transfer melt confirm failed: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    let paid = finalized.state() == cdk::nuts::MeltQuoteState::Paid;
    let fee_paid = u64::from(finalized.fee_paid());
    log::info!("Melt result: paid={}, fee_paid={} sats", paid, fee_paid);
    if !paid {
        if melt_outcome(&source_mint, &melt_quote.id).await == MeltOutcome::Settled {
            remove_in_flight_melt_request(&tx_id);
            let _ = persist_in_flight_melt_requests().await;
        }
        let error = "Lightning payment failed".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    // Immediately reconcile source mint state (local + NIP-60) right after the
    // source melt confirms, BEFORE polling target mint, so a polling timeout or
    // transient error at the target never strands source change proofs or leaves
    // spent source token events undeleted.
    let source_non_spent =
        get_non_spent_proofs_for_mint(&source_mint, cdk::nuts::CurrencyUnit::Sat).await?;
    let source_retained_secrets: std::collections::HashSet<String> = source_non_spent
        .unspent
        .iter()
        .map(|p| p.secret.to_string())
        .collect();
    let source_unspent_data: Vec<ProofData> = source_non_spent
        .unspent
        .iter()
        .map(cdk_proof_to_proof_data)
        .collect();
    let mut source_new_event_id: Option<String> = None;
    let mut source_replacement_published = false;
    if !source_unspent_data.is_empty() {
        let del_candidates = safe_nip09_deletion_event_ids(
            &event_secrets_before,
            &source_retained_secrets,
            &source_non_spent.protected_secrets,
            true,
        );
        match super::events::publish_token_event(
            &source_mint,
            "sat",
            &source_unspent_data,
            del_candidates,
            None,
        )
        .await
        {
            Ok(event_id) => {
                source_new_event_id = Some(event_id);
                source_replacement_published = true;
                log::info!("Queued source token event: {:?}", source_new_event_id);
            }
            Err(e) => {
                log::warn!("Failed to publish source change token event after melt: {}", e);
            }
        }
    } else {
        source_replacement_published = true;
    }
    // Never delete prior NIP-60 token events that still contain protected
    // non-unspent proofs (e.g., pending sends), or retained proofs when
    // replacement publication failed.
    let safe_source_deletions = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &source_retained_secrets,
        &source_non_spent.protected_secrets,
        source_replacement_published,
    );
    if !safe_source_deletions.is_empty() {
        let deleted: Vec<EventId> = safe_source_deletions
            .iter()
            .filter_map(|id| EventId::parse(id).ok())
            .collect();
        if !deleted.is_empty()
            && let Err(queue_err) = super::events::publish_deletion_request(&deleted, "").await
        {
            log::warn!(
                "Failed to queue transfer source deletion event: {}",
                queue_err
            );
        }
    }
    let localstore = super::signals::SHARED_LOCALSTORE.peek().clone();
    if let Some(ls) = localstore {
        use cdk_common::database::WalletDatabase;
        let _ = ls.remove_melt_quote(&melt_quote.id).await;
    }
    // Source melt reconciled; clear in-flight recovery record.
    remove_in_flight_melt_request(&tx_id);
    if let Err(persist_err) = persist_in_flight_melt_requests().await {
        log::warn!(
            "Failed to persist transfer in-flight melt cleanup for tx_id={}: {}",
            tx_id,
            persist_err
        );
    }
    {
        let mut replacement_tokens = build_preserved_non_unspent_tokens(
            &source_mint,
            "sat",
            &event_secrets_before,
            &source_non_spent.non_unspent,
            &source_non_spent.protected_secrets,
        );
        if !source_unspent_data.is_empty() {
            let event_id = source_new_event_id
                .clone()
                .unwrap_or_else(|| format!("pending_{}", uuid::Uuid::new_v4()));
            replacement_tokens.push(TokenData {
                event_id,
                mint: source_mint.clone(),
                unit: "sat".to_string(),
                proofs: source_unspent_data,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        if let Err(e) =
            super::signals::atomic_token_replace(replacement_tokens, &event_ids_to_delete)
        {
            log::error!("Failed to replace source WALLET_TOKENS after transfer melt: {}", e);
        }
    }
    super::proofs::rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&source_mint).await;
    let source_created = source_new_event_id
        .as_ref()
        .filter(|id| super::events::is_published_nip60_event_id(id))
        .cloned()
        .into_iter()
        .collect::<Vec<_>>();
    let source_destroyed: Vec<String> = safe_source_deletions
        .iter()
        .filter(|id| super::events::is_published_nip60_event_id(id))
        .cloned()
        .collect();
    if let Err(e) = super::lightning::create_history_event_with_type(
        "out",
        amount.saturating_add(fee_paid),
        source_created,
        source_destroyed,
        Some("cross_mint_transfer_out"),
        None,
    )
    .await
    {
        log::warn!("Failed to create transfer-out history event: {}", e);
    }
    log::info!("Payment sent, waiting for mint quote to be paid");
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::WaitingForPayment);
    let max_attempts = 60;
    let mut mint_quote_paid = false;
    for attempt in 0..max_attempts {
        match target_wallet.check_mint_quote_status(&mint_quote.id).await {
            Ok(state) => {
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
            }
            Err(e) => {
                // Tolerate transient poll errors after source melt has already paid
                // so a temporary network hiccup never aborts minting at the target.
                log::warn!(
                    "Transient error polling transfer target quote {} (attempt {}/{}): {}",
                    mint_quote.id,
                    attempt + 1,
                    max_attempts,
                    e
                );
            }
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
    let target_proof_data: Vec<ProofData> =
        target_proofs.iter().map(cdk_proof_to_proof_data).collect();
    // Never abort after target proofs are minted; fall back to a `pending_*`
    // placeholder so `WALLET_TOKENS` reflects the funds and orphan sync retries NIP-60.
    let target_event_id: String =
        match super::events::publish_token_event(&target_mint, "sat", &target_proof_data, vec![], None)
            .await
        {
            Ok(event_id) => {
                log::info!("Queued target token event: {}", event_id);
                event_id
            }
            Err(e) => {
                log::warn!(
                    "Failed to publish NIP-60 target token event after transfer mint ({} sats): {}. Recording pending placeholder for orphan sync.",
                    amount_received,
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
            event_id: target_event_id.clone(),
            mint: target_mint.clone(),
            unit: "sat".to_string(),
            proofs: target_proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
        register_proofs_in_event_map(&target_event_id, &target_proof_data);
    }
    let localstore = super::signals::SHARED_LOCALSTORE.peek().clone();
    if let Some(ls) = localstore {
        use cdk_common::database::WalletDatabase;
        let _ = ls.remove_mint_quote(&mint_quote.id).await;
    }
    super::signals::PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != mint_quote.id);
    super::signals::update_wallet_balances();
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mints(&[
        source_mint.clone(),
        target_mint.clone(),
    ])
    .await;
    if super::events::is_published_nip60_event_id(&target_event_id)
        && let Err(e) = super::lightning::create_history_event_with_type(
            "in",
            amount_received,
            vec![target_event_id],
            vec![],
            Some("cross_mint_transfer_in"),
            None,
        )
        .await
    {
        log::warn!("Failed to create transfer-in history event: {}", e);
    }
    let amount_sent = amount.saturating_add(fee_paid);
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
    let localstore = super::signals::SHARED_LOCALSTORE.peek().clone();
    let estimate_res: Result<(u64, u64), String> = async {
        let invoice_expectation = crate::utils::bolt11::InvoiceExpectation::for_sats(amount)?;
        crate::utils::bolt11::validate_invoice(&mint_quote.request, invoice_expectation)
            .map_err(|e| format!("Target mint returned invalid invoice: {}", e))?;
        let source_wallet = get_or_create_wallet(&source_mint).await?;
        let melt_quote = source_wallet
            .melt_quote(
                cdk::nuts::PaymentMethod::BOLT11,
                mint_quote.request.clone(),
                None,
                None,
            )
            .await
            .map_err(|e| format!("Failed to create melt quote: {}", e))?;
        let quote_amount = u64::from(melt_quote.amount);
        let fee_estimate = u64::from(melt_quote.fee_reserve);
        if let Some(ref ls) = localstore {
            use cdk_common::database::WalletDatabase;
            let _ = ls.remove_melt_quote(&melt_quote.id).await;
        }
        if quote_amount != amount {
            return Err(format!(
                "Source mint melt quote amount mismatch: expected {} sats, got {} sats",
                amount, quote_amount
            ));
        }
        let total_needed = amount
            .checked_add(fee_estimate)
            .ok_or_else(|| "Transfer fee estimate overflow".to_string())?;
        log::info!(
            "Transfer fee estimate: {} sats (total needed: {} sats)",
            fee_estimate,
            total_needed
        );
        Ok((fee_estimate, amount))
    }
    .await;
    // Always remove the throwaway preview mint quote from localstore so
    // `mint_all_pending_quotes()` / recovery does not accumulate stale preview rows.
    if let Some(ref ls) = localstore {
        use cdk_common::database::WalletDatabase;
        let _ = ls.remove_mint_quote(&mint_quote.id).await;
    }
    estimate_res
}
