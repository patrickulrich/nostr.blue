//! Cross-mint transfers
//!
//! Functions for transferring tokens between mints via Lightning.
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, ensure_mint_in_engine, remove_melt_quote_from_db,
    remove_mint_quote_from_db, safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
    MintNonSpentProofs,
};
use super::lightning::{melt_outcome, MeltOutcome};
use super::mint_mgmt::get_mint_unit_spendable_balance;
use super::proofs::{dto_to_proof_data, proof_data_to_dto, register_proofs_in_event_map};
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, try_acquire_mint_lock, TRANSFER_PROGRESS, WALLET_TOKENS,
};
use super::types::{
    InFlightMeltRequest, MeltQuoteState, MintQuoteInfo, MintQuoteState,
    PendingMintQuotesStoreStoreExt, ProofData, TokenData, TransferProgress, TransferResult,
    WalletTokensStoreStoreExt,
};
use super::utils::normalize_mint_url;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, is_auth_unit, normalize_cashu_unit, CashuProofDto, CashuWorkerRequest,
    CashuWorkerResponse,
};

/// Quote preview returned by [`estimate_transfer_fees_unit`], supporting both
/// same-unit transfers and cross-unit FX transfers (e.g. `sat -> usd`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferQuotePreview {
    pub source_unit: String,
    pub target_unit: String,
    pub target_amount: u64,
    pub source_amount: u64,
    pub fee_reserve: u64,
    /// Intermediate Lightning invoice amount in sats (when present in the BOLT11).
    pub invoice_sats: Option<u64>,
}

pub async fn transfer_between_mints(
    source_mint: String,
    target_mint: String,
    amount: u64,
) -> Result<TransferResult, String> {
    transfer_between_mints_unit(source_mint, "sat", target_mint, "sat", amount).await
}

/// Transfer tokens between mints (or between distinct units on the same mint)
/// via Lightning.
pub async fn transfer_between_mints_unit(
    source_mint: String,
    source_unit: &str,
    target_mint: String,
    target_unit: &str,
    target_amount: u64,
) -> Result<TransferResult, String> {
    let source_mint = normalize_mint_url(&source_mint);
    let target_mint = normalize_mint_url(&target_mint);
    let src_unit = normalize_cashu_unit(source_unit);
    let dst_unit = normalize_cashu_unit(target_unit);
    if is_auth_unit(&src_unit) || is_auth_unit(&dst_unit) {
        let error = "NUT-22 auth unit cannot be transferred".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    log::info!(
        "Starting cross-mint transfer: {} ({} -> {}) from {} to {}",
        format_cashu_amount(target_amount, &dst_unit),
        src_unit,
        dst_unit,
        source_mint,
        target_mint
    );
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMintQuote);
    if source_mint == target_mint && src_unit == dst_unit {
        let error = "Source and target mints must be different".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    if target_amount == 0 {
        let error = "Amount must be greater than 0".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let source_balance = get_mint_unit_spendable_balance(&source_mint, &src_unit);
    if src_unit == dst_unit && source_balance < target_amount {
        let error = format!(
            "Insufficient spendable balance at source mint. Have: {}, need: {}",
            format_cashu_amount(source_balance, &src_unit),
            format_cashu_amount(target_amount, &src_unit),
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let _locks = if source_mint == target_mint {
        let lock = try_acquire_mint_lock(&source_mint).ok_or_else(|| {
            let error = format!("Another operation is in progress for mint: {}", source_mint);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
        vec![lock]
    } else {
        let (first_mint, second_mint) = if source_mint < target_mint {
            (&source_mint, &target_mint)
        } else {
            (&target_mint, &source_mint)
        };
        let first_lock = try_acquire_mint_lock(first_mint).ok_or_else(|| {
            let error = format!("Another operation is in progress for mint: {}", first_mint);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
        let second_lock = try_acquire_mint_lock(second_mint).ok_or_else(|| {
            let error = format!("Another operation is in progress for mint: {}", second_mint);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
        vec![first_lock, second_lock]
    };
    log::info!(
        "Creating mint quote at target mint for {}",
        format_cashu_amount(target_amount, &dst_unit)
    );
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMintQuote);
    ensure_mint_in_engine(&target_mint).await?;
    let mint_quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMintQuote {
        mint_url: target_mint.clone(),
        unit: dst_unit.clone(),
        amount: target_amount,
        description: None,
    })
    .await
    {
        Ok(CashuWorkerResponse::MintQuote { quote }) => quote,
        Ok(other) => {
            let error = format!("Unexpected response creating mint quote at target: {other:?}");
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
        Err(e) => {
            let error = format!("Failed to create mint quote at target: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    if dst_unit == "sat" {
        let invoice_expectation = crate::utils::bolt11::InvoiceExpectation::for_sats(target_amount)
            .inspect_err(|e| {
                *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed { error: e.clone() });
            })?;
        if let Err(e) =
            crate::utils::bolt11::validate_invoice(&mint_quote.invoice, invoice_expectation)
        {
            let error = format!("Target mint returned invalid invoice: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    } else {
        let parsed = crate::utils::bolt11::validate_invoice(
            &mint_quote.invoice,
            crate::utils::bolt11::InvoiceExpectation::default(),
        )
        .map_err(|e| {
            let error = format!("Target mint returned invalid invoice: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            error
        })?;
        if parsed.amount_milli_satoshis().is_none_or(|msat| msat == 0) {
            let error = "Target mint returned an amountless or zero-value Lightning invoice"
                .to_string();
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    }
    log::info!(
        "Mint quote created: {} ({})",
        mint_quote.quote_id,
        dst_unit
    );
    let pending_mint_quote = MintQuoteInfo::from_dto(&mint_quote);
    super::signals::PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .push(pending_mint_quote);
    if let Err(e) = super::events::publish_quote_event_with_unit(
        &mint_quote.quote_id,
        &target_mint,
        &dst_unit,
        14,
    )
    .await
    {
        log::warn!(
            "Failed to publish NIP-60 kind-7374 for transfer target quote: {}",
            e
        );
    }
    log::info!("Creating {} melt quote at source mint", src_unit);
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::CreatingMeltQuote);
    ensure_mint_in_engine(&source_mint).await?;
    let melt_quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
        mint_url: source_mint.clone(),
        unit: src_unit.clone(),
        invoice: mint_quote.invoice.clone(),
        is_bolt12: false,
        amountless_msat: None,
        mpp_amount_msat: None,
    })
    .await
    {
        Ok(CashuWorkerResponse::MeltQuote { quote }) => quote,
        Ok(other) => {
            let error = format!("Unexpected response creating melt quote at source: {other:?}");
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
        Err(e) => {
            let error = format!("Failed to create melt quote at source: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    if src_unit == "sat" && dst_unit == "sat" && melt_quote.amount != target_amount {
        let error = format!(
            "Source mint melt quote amount mismatch: expected {} sats, got {} sats",
            target_amount, melt_quote.amount
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let source_amount = melt_quote.amount;
    if source_amount == 0 {
        let error = "Source mint returned a zero-amount melt quote".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let fee_estimate = melt_quote.fee_reserve;
    let total_needed = source_amount.checked_add(fee_estimate).ok_or_else(|| {
        let error = "Transfer amount + fee overflow".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        error
    })?;
    log::info!(
        "Melt quote created: {}, source amount: {}, fee reserve: {}",
        melt_quote.quote_id,
        format_cashu_amount(source_amount, &src_unit),
        format_cashu_amount(fee_estimate, &src_unit)
    );
    if source_balance < total_needed {
        let error = format!(
            "Insufficient balance including fees. Have: {}, need: {} (amount: {} + fee: {})",
            format_cashu_amount(source_balance, &src_unit),
            format_cashu_amount(total_needed, &src_unit),
            format_cashu_amount(source_amount, &src_unit),
            format_cashu_amount(fee_estimate, &src_unit),
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::QuotesReady {
        amount: source_amount,
        fee_estimate,
        source_unit: src_unit.clone(),
        target_unit: dst_unit.clone(),
    });
    log::info!("Preparing {} proofs for melt", src_unit);
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Melting);
    let event_secrets_before = snapshot_mint_event_secrets(&source_mint, &src_unit);
    let (all_proofs, event_ids_to_delete) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| {
                super::utils::mint_matches(&t.mint, &source_mint)
                    && normalize_cashu_unit(&t.unit) == src_unit
            })
            .collect();
        let mut all_proofs = Vec::new();
        let mut event_ids = Vec::new();
        for token in &mint_tokens {
            event_ids.push(token.event_id.clone());
            for proof in &token.proofs {
                if proof.state == super::types::ProofState::Unspent {
                    all_proofs.push(proof.clone());
                }
            }
        }
        (all_proofs, event_ids)
    };
    let tx_id = format!("transfer_melt_{}", uuid::Uuid::new_v4());
    let in_flight = InFlightMeltRequest {
        transaction_id: tx_id.clone(),
        mint_url: source_mint.clone(),
        quote_id: melt_quote.quote_id.clone(),
        proofs_used: all_proofs.clone(),
        amount: source_amount,
        fee_reserve: fee_estimate,
        unit: src_unit.clone(),
        created_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = persist_single_in_flight_request(&in_flight).await {
        let error = format!(
            "Cannot proceed with transfer: failed to persist recovery data: {}",
            e
        );
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    add_in_flight_melt_request(in_flight);

    let proof_dtos: Vec<CashuProofDto> = all_proofs.iter().map(proof_data_to_dto).collect();
    let outcome = match engine_client::call_cashu_engine_str(CashuWorkerRequest::ExecuteMelt {
        mint_url: source_mint.clone(),
        quote_id: melt_quote.quote_id.clone(),
        unit: Some(src_unit.clone()),
        proofs: proof_dtos,
    })
    .await
    {
        Ok(CashuWorkerResponse::MeltOutcome { outcome }) => outcome,
        Ok(other) => {
            let error = format!("Unexpected response executing transfer melt: {other:?}");
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
        Err(e) => {
            if melt_outcome(&source_mint, &melt_quote.quote_id).await == MeltOutcome::Settled {
                remove_in_flight_melt_request(&tx_id);
                let _ = persist_in_flight_melt_requests().await;
            }
            let error = format!("Transfer melt failed: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    let paid = outcome.state == MeltQuoteState::Paid;
    let fee_paid = outcome.fee_paid;
    log::info!(
        "Melt result: paid={}, fee_paid={}",
        paid,
        format_cashu_amount(fee_paid, &src_unit)
    );
    if !paid {
        if melt_outcome(&source_mint, &melt_quote.quote_id).await == MeltOutcome::Settled {
            remove_in_flight_melt_request(&tx_id);
            let _ = persist_in_flight_melt_requests().await;
        }
        let error = "Lightning payment failed".to_string();
        *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }

    let source_non_spent = MintNonSpentProofs::from_partition(outcome.non_spent);
    let source_retained_secrets: std::collections::HashSet<String> = source_non_spent
        .unspent
        .iter()
        .map(|p| p.secret.clone())
        .collect();
    let source_unspent_data = source_non_spent.unspent;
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
            &src_unit,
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
    let safe_source_deletions = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &source_retained_secrets,
        &source_non_spent.protected_secrets,
        source_replacement_published,
    );
    if !safe_source_deletions.is_empty()
        && let Err(queue_err) =
            super::events::publish_token_deletion(&safe_source_deletions, "Cross-mint transfer")
                .await
    {
        log::warn!(
            "Failed to queue transfer source deletion event: {}",
            queue_err
        );
    }
    let _ = remove_melt_quote_from_db(&melt_quote.quote_id).await;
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
            &src_unit,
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
                unit: src_unit.clone(),
                proofs: source_unspent_data,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        if let Err(e) =
            super::internal::replace_mint_tokens_atomically(replacement_tokens, &event_ids_to_delete)
        {
            log::error!(
                "Failed to replace source WALLET_TOKENS after transfer melt: {}",
                e
            );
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
    if let Err(e) = super::lightning::create_history_event_with_type_and_unit(
        "out",
        source_amount.saturating_add(fee_paid),
        &src_unit,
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
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckMintQuoteStatus {
            mint_url: target_mint.clone(),
            quote_id: mint_quote.quote_id.clone(),
            unit: Some(dst_unit.clone()),
            key_search_method: None,
        })
        .await
        {
            Ok(CashuWorkerResponse::MintQuote { quote: state }) => {
                if state.state == MintQuoteState::Paid {
                    mint_quote_paid = true;
                    log::info!("Mint quote is paid after {} attempts", attempt + 1);
                    break;
                }
                if state.state == MintQuoteState::Issued {
                    let error = "Mint quote was already issued".to_string();
                    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                        error: error.clone(),
                    });
                    return Err(error);
                }
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!(
                    "Transient error polling transfer target quote {} (attempt {}/{}): {}",
                    mint_quote.quote_id,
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
    log::info!("Minting {} tokens at target mint", dst_unit);
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Minting);
    let target_dtos = match engine_client::call_cashu_engine_str(CashuWorkerRequest::MintFromQuote {
        mint_url: target_mint.clone(),
        quote_id: mint_quote.quote_id.clone(),
        unit: Some(dst_unit.clone()),
    })
    .await
    {
        Ok(CashuWorkerResponse::Proofs { proofs }) => proofs,
        Ok(other) => {
            let error = format!("Unexpected response minting tokens at target: {other:?}");
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
        Err(e) => {
            let error = format!("Failed to mint tokens at target: {}", e);
            *TRANSFER_PROGRESS.write() = Some(TransferProgress::Failed {
                error: error.clone(),
            });
            return Err(error);
        }
    };
    let amount_received: u64 = target_dtos
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Amount overflow")?;
    log::info!(
        "Minted {} at target mint ({} proofs)",
        format_cashu_amount(amount_received, &dst_unit),
        target_dtos.len()
    );
    let target_proof_data: Vec<ProofData> = target_dtos.iter().map(dto_to_proof_data).collect();
    let target_event_id: String = match super::events::publish_token_event(
        &target_mint,
        &dst_unit,
        &target_proof_data,
        vec![],
        None,
    )
    .await
    {
        Ok(event_id) => {
            log::info!("Queued target token event: {}", event_id);
            event_id
        }
        Err(e) => {
            log::warn!(
                "Failed to publish NIP-60 target token event after transfer mint ({}): {}. Recording pending placeholder for orphan sync.",
                format_cashu_amount(amount_received, &dst_unit),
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
            unit: dst_unit.clone(),
            proofs: target_proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
    }
    register_proofs_in_event_map(&target_event_id, &target_proof_data);
    let _ = remove_mint_quote_from_db(&mint_quote.quote_id).await;
    super::signals::PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != mint_quote.quote_id);
    super::signals::update_wallet_balances();
    let _ = crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mints(&[
        source_mint.clone(),
        target_mint.clone(),
    ])
    .await;
    if super::events::is_published_nip60_event_id(&target_event_id)
        && let Err(e) = super::lightning::create_history_event_with_type_and_unit(
            "in",
            amount_received,
            &dst_unit,
            vec![target_event_id],
            vec![],
            Some("cross_mint_transfer_in"),
            None,
        )
        .await
    {
        log::warn!("Failed to create transfer-in history event: {}", e);
    }
    let amount_sent = source_amount.saturating_add(fee_paid);
    let result = TransferResult {
        amount_sent,
        amount_received,
        fees_paid: fee_paid,
        source_unit: src_unit.clone(),
        target_unit: dst_unit.clone(),
    };
    log::info!(
        "Transfer complete: sent {}, received {}, fees {}",
        format_cashu_amount(amount_sent, &src_unit),
        format_cashu_amount(amount_received, &dst_unit),
        format_cashu_amount(fee_paid, &src_unit)
    );
    *TRANSFER_PROGRESS.write() = Some(TransferProgress::Completed {
        amount_received,
        fees_paid: fee_paid,
        source_unit: src_unit,
        target_unit: dst_unit,
    });
    Ok(result)
}

/// Estimate fees for a cross-mint transfer (`"sat"` -> `"sat"`).
pub async fn estimate_transfer_fees(
    source_mint: String,
    target_mint: String,
    amount: u64,
) -> Result<(u64, u64), String> {
    let preview =
        estimate_transfer_fees_unit(source_mint, "sat", target_mint, "sat", amount).await?;
    Ok((preview.fee_reserve, preview.source_amount))
}

/// Estimate fees and FX quote amounts for a cross-mint or cross-unit transfer.
pub async fn estimate_transfer_fees_unit(
    source_mint: String,
    source_unit: &str,
    target_mint: String,
    target_unit: &str,
    target_amount: u64,
) -> Result<TransferQuotePreview, String> {
    let source_mint = normalize_mint_url(&source_mint);
    let target_mint = normalize_mint_url(&target_mint);
    let src_unit = normalize_cashu_unit(source_unit);
    let dst_unit = normalize_cashu_unit(target_unit);
    if is_auth_unit(&src_unit) || is_auth_unit(&dst_unit) {
        return Err("NUT-22 auth unit cannot be transferred".to_string());
    }
    log::info!(
        "Estimating transfer fees: {} ({} -> {}) from {} to {}",
        format_cashu_amount(target_amount, &dst_unit),
        src_unit,
        dst_unit,
        source_mint,
        target_mint
    );
    if source_mint == target_mint && src_unit == dst_unit {
        return Err("Source and target mints must be different".to_string());
    }
    if target_amount == 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    ensure_mint_in_engine(&target_mint).await?;
    let mint_quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMintQuote {
        mint_url: target_mint.clone(),
        unit: dst_unit.clone(),
        amount: target_amount,
        description: None,
    })
    .await
    .map_err(|e| format!("Failed to create mint quote: {}", e))?
    {
        CashuWorkerResponse::MintQuote { quote } => quote,
        other => return Err(format!("Unexpected response creating mint quote: {other:?}")),
    };
    let estimate_res: Result<TransferQuotePreview, String> = async {
        let invoice_sats = if dst_unit == "sat" {
            let invoice_expectation =
                crate::utils::bolt11::InvoiceExpectation::for_sats(target_amount)?;
            crate::utils::bolt11::validate_invoice(&mint_quote.invoice, invoice_expectation)
                .map_err(|e| format!("Target mint returned invalid invoice: {}", e))?;
            Some(target_amount)
        } else {
            let parsed = crate::utils::bolt11::validate_invoice(
                &mint_quote.invoice,
                crate::utils::bolt11::InvoiceExpectation::default(),
            )
            .map_err(|e| format!("Target mint returned invalid invoice: {}", e))?;
            let msats = parsed.amount_milli_satoshis().filter(|&m| m > 0).ok_or_else(|| {
                "Target mint returned an amountless or zero-value Lightning invoice".to_string()
            })?;
            Some(msats / 1000)
        };
        ensure_mint_in_engine(&source_mint).await?;
        let melt_quote =
            match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
                mint_url: source_mint.clone(),
                unit: src_unit.clone(),
                invoice: mint_quote.invoice.clone(),
                is_bolt12: false,
                amountless_msat: None,
                mpp_amount_msat: None,
            })
            .await
            .map_err(|e| format!("Failed to create melt quote: {}", e))?
            {
                CashuWorkerResponse::MeltQuote { quote } => quote,
                other => {
                    return Err(format!("Unexpected response creating melt quote: {other:?}"));
                }
            };
        let quote_amount = melt_quote.amount;
        let fee_estimate = melt_quote.fee_reserve;
        let _ = remove_melt_quote_from_db(&melt_quote.quote_id).await;
        if src_unit == "sat" && dst_unit == "sat" && quote_amount != target_amount {
            return Err(format!(
                "Source mint melt quote amount mismatch: expected {} sats, got {} sats",
                target_amount, quote_amount
            ));
        }
        if quote_amount == 0 {
            return Err("Source mint returned a zero-amount melt quote".to_string());
        }
        let total_needed = quote_amount
            .checked_add(fee_estimate)
            .ok_or_else(|| "Transfer fee estimate overflow".to_string())?;
        log::info!(
            "Transfer fee estimate: {} (total needed: {})",
            format_cashu_amount(fee_estimate, &src_unit),
            format_cashu_amount(total_needed, &src_unit)
        );
        Ok(TransferQuotePreview {
            source_unit: src_unit.clone(),
            target_unit: dst_unit.clone(),
            target_amount,
            source_amount: quote_amount,
            fee_reserve: fee_estimate,
            invoice_sats,
        })
    }
    .await;
    let _ = remove_mint_quote_from_db(&mint_quote.quote_id).await;
    estimate_res
}
