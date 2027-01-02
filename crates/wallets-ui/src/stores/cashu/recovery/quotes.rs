use super::super::engine_client;
use super::super::errors::CashuResult;
use super::super::internal::{
    ensure_mint_in_engine, get_non_spent_proofs_for_mint, remove_melt_quote_from_db,
    remove_mint_quote_from_db, MintNonSpentProofs,
};
use super::super::proofs::{
    dto_to_proof_data, move_proofs_to_spent, proof_data_to_dto, remove_from_pending_at_mint,
    revert_proofs_to_spendable,
};
use super::super::signals::try_acquire_mint_lock;
use super::super::types::{InFlightMeltRequest, *};
use super::*;
use crate::platform::timestamp::now_secs;
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_secret_to_y_hex, cashu_unit_sort_key, format_cashu_amount, is_auth_unit,
    normalize_cashu_unit, CashuEngineError, CashuErrorKind, CashuProofDto, CashuProofState,
    CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, HashSet};

/// Compute the subset of `proofs_used` that are truly spent after a melt quote
/// reaches `Paid`, protecting all currently `Unspent` proofs AND all non-unspent
/// protected proofs (`PendingSpent`, `Reserved`, `Pending`) from ever being
/// falsely marked `Spent`.
pub(super) fn select_paid_melt_spent_secrets(
    proofs_used: &[ProofData],
    non_spent: &MintNonSpentProofs,
) -> Vec<String> {
    let mut live_secrets: HashSet<&str> = non_spent
        .unspent
        .iter()
        .map(|p| p.secret.as_str())
        .collect();
    for s in &non_spent.protected_secrets {
        live_secrets.insert(s.as_str());
    }
    for info in &non_spent.non_unspent {
        live_secrets.insert(info.proof.secret.as_str());
    }
    proofs_used
        .iter()
        .filter(|p| !live_secrets.contains(p.secret.as_str()))
        .map(|p| p.secret.clone())
        .collect()
}

pub(super) fn is_unknown_quote_error(e: &CashuEngineError) -> bool {
    e.kind == CashuErrorKind::UnknownQuote
}

/// Returns `true` when an initial `CheckMintQuoteStatus` result should be
/// retried with NUT-20 key search: either the quote is absent locally
/// (`UnknownQuote`) OR it exists locally without a NUT-20 `secret_key`.
pub(super) fn should_retry_with_key_search(
    result: &Result<CashuMintQuoteDto, CashuEngineError>,
) -> bool {
    match result {
        Ok(quote) => !quote.has_secret_key,
        Err(e) => is_unknown_quote_error(e),
    }
}

/// Returns `true` when a mint quote is safe to delete from local DB and
/// `PENDING_MINT_QUOTES` after minting `minted_amount` sats:
/// - Single-use BOLT11 quotes are pruned once all paid funds are issued.
/// - Reusable non-BOLT11 quotes (BOLT12 offers, NUT-30 on-chain deposit
///   addresses) are kept while unexpired (`expiry == 0` or `expiry > now`),
///   and pruned only once expired with no unminted balance remaining.
pub(super) fn should_prune_mint_quote_after_mint(
    quote: &CashuMintQuoteDto,
    minted_amount: u64,
    now: u64,
) -> bool {
    let post_issued = quote.amount_issued.saturating_add(minted_amount);
    if quote.amount_paid > post_issued {
        return false;
    }
    if quote.is_bolt11() {
        true
    } else {
        quote.is_expired_at(now)
    }
}

pub(super) fn payment_method_for_unstored_quote(tracked: Option<&MintQuoteInfo>) -> &'static str {
    let Some(info) = tracked else {
        return "bolt11";
    };
    let req = info.invoice.trim();
    let lower = req.to_ascii_lowercase();
    let stripped = lower.strip_prefix("lightning:").unwrap_or(lower.as_str());
    if stripped.starts_with("lno1") {
        "bolt12"
    } else if super::super::onchain::validate_btc_address(req) {
        "onchain"
    } else {
        "bolt11"
    }
}

pub async fn recover_mint_quote(mint_url: &str, quote_id: &str) -> CashuResult<RecoveryResult> {
    let norm_mint = super::super::utils::normalize_mint_url(mint_url);
    let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
        log::debug!(
            "Skipping recover_mint_quote {} for {} - operation in progress",
            quote_id,
            norm_mint
        );
        return Ok(RecoveryResult::none());
    };
    log::info!("Recovering mint quote {} from {}", quote_id, norm_mint);
    ensure_mint_in_engine(&norm_mint).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: norm_mint.clone(),
            message: e,
        }
    })?;
    let unit_hint = super::super::signals::find_mint_quote(quote_id)
        .map(|q| normalize_cashu_unit(&q.unit));
    let initial_check: Result<CashuMintQuoteDto, CashuEngineError> =
        match engine_client::call_cashu_engine(CashuWorkerRequest::CheckMintQuoteStatus {
            mint_url: norm_mint.clone(),
            quote_id: quote_id.to_string(),
            unit: unit_hint.clone(),
            key_search_method: None,
        })
        .await
        {
            Ok(CashuWorkerResponse::MintQuote { quote }) => Ok(quote),
            Ok(other) => {
                return Err(super::super::errors::CashuWalletError::QuoteFailed {
                    message: format!("Unexpected response checking quote state: {other:?}"),
                });
            }
            Err(e) => Err(e),
        };
    let quote_state = if should_retry_with_key_search(&initial_check) {
        let method = match &initial_check {
            Ok(quote) if !quote.payment_method.trim().is_empty() => quote.payment_method.clone(),
            _ => payment_method_for_unstored_quote(
                super::super::signals::find_mint_quote(quote_id).as_ref(),
            )
            .to_string(),
        };
        log::debug!(
            "Quote {} missing locally or lacking NUT-20 secret key; trying NUT-20 key search as {}",
            quote_id,
            method
        );
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckMintQuoteStatus {
            mint_url: norm_mint.clone(),
            quote_id: quote_id.to_string(),
            unit: unit_hint.clone(),
            key_search_method: Some(method),
        })
        .await
        {
            Ok(CashuWorkerResponse::MintQuote { quote }) => quote,
            Ok(other) => {
                return Err(super::super::errors::CashuWalletError::QuoteFailed {
                    message: format!("Unexpected response in NUT-20 key search: {other:?}"),
                });
            }
            Err(err) => {
                return Err(super::super::errors::CashuWalletError::QuoteFailed {
                    message: format!("Failed to check quote state: {}", err),
                });
            }
        }
    } else {
        match initial_check {
            Ok(quote) => quote,
            Err(e) => {
                return Err(super::super::errors::CashuWalletError::QuoteFailed {
                    message: format!("Failed to check quote state: {}", e),
                });
            }
        }
    };
    let quote_unit = normalize_cashu_unit(&quote_state.unit);
    if is_auth_unit(&quote_unit) {
        return Ok(RecoveryResult::none());
    }

    match quote_state.state {
        MintQuoteState::Paid => {
            log::info!("Quote {} ({}) is paid, minting tokens...", quote_id, quote_unit);
            let proofs = match engine_client::call_cashu_engine_str(
                CashuWorkerRequest::MintFromQuote {
                    mint_url: norm_mint.clone(),
                    quote_id: quote_id.to_string(),
                    unit: Some(quote_unit.clone()),
                },
            )
            .await
            .map_err(super::super::errors::CashuWalletError::Engine)?
            {
                CashuWorkerResponse::Proofs { proofs } => proofs,
                other => {
                    return Err(super::super::errors::CashuWalletError::Engine(format!(
                        "Unexpected response minting quote: {other:?}"
                    )));
                }
            };
            let amount: u64 = proofs
                .iter()
                .map(|p| p.amount)
                .fold(0u64, |acc, amt| acc.saturating_add(amt));
            let proof_data: Vec<ProofData> = proofs.iter().map(dto_to_proof_data).collect();
            if !proof_data.is_empty() {
                match super::super::events::publish_token_event(
                    &norm_mint,
                    &quote_unit,
                    &proof_data,
                    vec![],
                    None,
                )
                .await
                {
                    Ok(event_id) => {
                        record_recovered_token(&event_id, &norm_mint, &quote_unit, &proof_data);
                        let _ = super::super::events::create_history_event_with_unit(
                            "in",
                            amount,
                            &quote_unit,
                            vec![event_id],
                            vec![],
                        )
                        .await;
                    }
                    Err(e) => {
                        log::warn!(
                            "Recovered {} for quote {} but NIP-60 publish failed ({}); leaving for orphan sync",
                            format_cashu_amount(amount, &quote_unit),
                            quote_id,
                            e
                        );
                    }
                }
            }
            if should_prune_mint_quote_after_mint(&quote_state, amount, now_secs()) {
                let _ = remove_mint_quote_from_db(quote_id).await;
                super::super::signals::PENDING_MINT_QUOTES
                    .resolve()
                    .data()
                    .write()
                    .retain(|q| q.quote_id != quote_id);
            }
            let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
            let recovered_sats = if quote_unit == "sat" { amount } else { 0 };
            let recovered_by_unit = if amount > 0 {
                vec![(quote_unit.clone(), amount)]
            } else {
                Vec::new()
            };
            Ok(RecoveryResult {
                recovered_amount: recovered_sats,
                recovered_by_unit,
                message: Some(format!(
                    "Minted {} from paid quote",
                    format_cashu_amount(amount, &quote_unit)
                )),
            })
        }
        MintQuoteState::Issued => {
            log::info!(
                "Quote {} already issued, checking for unrecorded proofs...",
                quote_id
            );
            if should_prune_mint_quote_after_mint(&quote_state, 0, now_secs()) {
                super::super::signals::PENDING_MINT_QUOTES
                    .resolve()
                    .data()
                    .write()
                    .retain(|q| q.quote_id != quote_id);
            }
            recover_unrecorded_proofs_locked(&norm_mint).await
        }
        MintQuoteState::Unpaid => {
            let expiry = quote_state.expiry;
            if expiry > 0 && now_secs() >= expiry {
                log::info!("Quote {} expired", quote_id);
                return Ok(RecoveryResult {
                    recovered_amount: 0,
                    recovered_by_unit: Vec::new(),
                    message: Some("Quote expired".to_string()),
                });
            }
            Ok(RecoveryResult::none())
        }
    }
}

pub async fn recover_melt_quote_change(
    mint_url: &str,
    quote_id: &str,
) -> CashuResult<RecoveryResult> {
    let norm_mint = super::super::utils::normalize_mint_url(mint_url);
    let Some(_lock_guard) = try_acquire_mint_lock(&norm_mint) else {
        log::debug!(
            "Skipping recover_melt_quote_change {} for {} - operation in progress",
            quote_id,
            norm_mint
        );
        return Ok(RecoveryResult::none());
    };
    log::info!(
        "Recovering melt quote change {} from {}",
        quote_id,
        norm_mint
    );
    ensure_mint_in_engine(&norm_mint).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: norm_mint.clone(),
            message: e,
        }
    })?;
    let quote_status = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::CheckMeltQuoteStatus {
            mint_url: norm_mint.clone(),
            quote_id: quote_id.to_string(),
            unit: None,
        },
    )
    .await
    .map_err(|e| super::super::errors::CashuWalletError::QuoteFailed {
        message: format!("Failed to check melt quote state: {}", e),
    })? {
        CashuWorkerResponse::MeltQuote { quote } => quote,
        other => {
            return Err(super::super::errors::CashuWalletError::QuoteFailed {
                message: format!("Unexpected response checking melt quote state: {other:?}"),
            });
        }
    };
    match quote_status.state {
        MeltQuoteState::Paid => {
            log::info!(
                "Melt quote {} paid, checking for change proofs...",
                quote_id
            );
            recover_unrecorded_proofs_locked(&norm_mint).await
        }
        MeltQuoteState::Pending => {
            log::debug!("Melt quote {} still pending", quote_id);
            Ok(RecoveryResult::none())
        }
        MeltQuoteState::Unpaid => {
            log::info!("Melt quote {} unpaid/failed", quote_id);
            Ok(RecoveryResult::none())
        }
        other => {
            log::debug!("Melt quote {} in state {:?}", quote_id, other);
            Ok(RecoveryResult::none())
        }
    }
}

pub async fn recover_all_pending_melt_quotes() -> CashuResult<MeltRecoveryResult> {
    recover_all_pending_melt_quotes_with_options(true).await
}

/// Recover in-flight melt requests, optionally skipping redundant
/// `RecoverIncompleteSagas` + per-mint orphaned quote release when the caller
/// (e.g. startup recovery in `init.rs`) has already run `recover_cdk_sagas()`.
pub(crate) async fn recover_all_pending_melt_quotes_with_options(
    run_saga_recovery: bool,
) -> CashuResult<MeltRecoveryResult> {
    use super::super::signals::{
        persist_in_flight_melt_requests, remove_in_flight_melt_request, IN_FLIGHT_MELT_REQUESTS,
    };
    log::info!("Recovering in-flight melt requests...");
    let in_flight = IN_FLIGHT_MELT_REQUESTS.peek().clone();
    let mut result = MeltRecoveryResult::default();
    let mut change_by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
    let mut saga_mints: Vec<String> = super::super::mint_mgmt::get_mints();
    for req in &in_flight {
        if !saga_mints
            .iter()
            .any(|m| super::super::utils::mint_matches(m, &req.mint_url))
        {
            saga_mints.push(req.mint_url.clone());
        }
    }
    if cashu_cdk_bridge::is_wallet_engine_ready() {
        for mint_url in saga_mints {
            let norm = super::super::utils::normalize_mint_url(&mint_url);
            let Some(_guard) = try_acquire_mint_lock(&norm) else {
                continue;
            };
            if let Ok(CashuWorkerResponse::FinalizeMelts { result: fin }) =
                engine_client::call_cashu_engine_str(CashuWorkerRequest::FinalizePendingMelts {
                    mint_url: norm.clone(),
                })
                .await
                && fin.quotes_finalized > 0
            {
                log::info!(
                    "CDK finalize_pending_melts settled {} melt(s) on {}",
                    fin.quotes_finalized,
                    norm
                );
            }
            if run_saga_recovery {
                if let Ok(CashuWorkerResponse::SagaRecovery { result: report }) =
                    engine_client::call_cashu_engine_str(
                        CashuWorkerRequest::RecoverIncompleteSagas {
                            mint_urls: vec![norm.clone()],
                        },
                    )
                    .await
                    && (report.recovered > 0 || report.compensated > 0)
                {
                    log::info!(
                        "CDK recover_incomplete_sagas on {}: recovered={}, compensated={}",
                        norm,
                        report.recovered,
                        report.compensated
                    );
                }
                super::counters::release_orphaned_mint_quote_reservations(&norm).await;
            }
        }
    }
    if in_flight.is_empty() {
        log::debug!("No in-flight melt requests to recover");
        return Ok(result);
    }
    log::info!(
        "Found {} in-flight melt requests to recover",
        in_flight.len()
    );
    for request in in_flight {
        let norm_mint = super::super::utils::normalize_mint_url(&request.mint_url);
        let now = now_secs();
        let age = now.saturating_sub(request.created_at);
        if age > IN_FLIGHT_MAX_AGE_SECS {
            log::warn!(
                "In-flight melt request {} is {} hours old, forcing cleanup",
                request.quote_id,
                age / 3600
            );
            if ensure_mint_in_engine(&norm_mint).await.is_err() {
                log::warn!(
                    "Mint {} unreachable for expired request, removing tracking",
                    request.mint_url
                );
                remove_in_flight_melt_request(&request.transaction_id);
                continue;
            }
            let dtos: Vec<CashuProofDto> =
                request.proofs_used.iter().map(proof_data_to_dto).collect();
            if !dtos.is_empty()
                && let Ok(CashuWorkerResponse::ProofStates { states }) =
                    engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
                        mint_url: norm_mint.clone(),
                        proofs: dtos,
                        fallback_individual: false,
                    })
                    .await
            {
                let spent_secrets: Vec<String> = super::super::utils::align_proof_states_by_y(
                    &request.proofs_used,
                    |p| p.secret.as_str(),
                    &states,
                )
                .into_iter()
                .filter(|(_, s)| *s == Some(CashuProofState::Spent))
                .map(|(p, _)| p.secret.clone())
                .collect();
                if !spent_secrets.is_empty() {
                    move_proofs_to_spent(&spent_secrets);
                    remove_from_pending_at_mint(&spent_secrets);
                }
            }
            remove_in_flight_melt_request(&request.transaction_id);
            result.quotes_checked += 1;
            continue;
        }
        let _guard = match try_acquire_mint_lock(&norm_mint) {
            Some(g) => g,
            None => {
                log::warn!(
                    "Mint {} busy, skipping recovery for quote {}",
                    request.mint_url,
                    request.quote_id
                );
                result
                    .errors
                    .push(format!("Mint {} busy, skipping", request.mint_url));
                continue;
            }
        };
        if let Err(e) = ensure_mint_in_engine(&norm_mint).await {
            log::warn!("Failed to get wallet for {}: {}", request.mint_url, e);
            result
                .errors
                .push(format!("Wallet error for {}: {}", request.mint_url, e));
            continue;
        }
        let req_unit = normalize_cashu_unit(&request.unit);
        let quote_status = match engine_client::call_cashu_engine_str(
            CashuWorkerRequest::CheckMeltQuoteStatus {
                mint_url: norm_mint.clone(),
                quote_id: request.quote_id.clone(),
                unit: Some(req_unit.clone()),
            },
        )
        .await
        {
            Ok(CashuWorkerResponse::MeltQuote { quote }) => quote,
            Ok(other) => {
                result.errors.push(format!(
                    "Unexpected quote {} check response: {other:?}",
                    request.quote_id
                ));
                continue;
            }
            Err(e) => {
                log::warn!("Failed to check quote {} status: {}", request.quote_id, e);
                result
                    .errors
                    .push(format!("Quote {} check failed: {}", request.quote_id, e));
                continue;
            }
        };
        let resolved_unit = normalize_cashu_unit(&quote_status.unit);
        log::info!(
            "Quote {} ({}) status: {:?}",
            request.quote_id,
            resolved_unit,
            quote_status.state
        );
        match quote_status.state {
            MeltQuoteState::Paid => {
                log::info!(
                    "Melt quote {} ({}) was paid, recovering change proofs...",
                    request.quote_id,
                    resolved_unit
                );
                match recover_melt_change_deduplicated(&norm_mint, &request).await {
                    Ok(change_amount) => {
                        if resolved_unit == "sat" {
                            result.change_recovered =
                                result.change_recovered.saturating_add(change_amount);
                        }
                        if change_amount > 0 {
                            let entry = change_by_unit_map
                                .entry(resolved_unit.clone())
                                .or_insert(0);
                            *entry = entry.saturating_add(change_amount);
                        }
                        // Fail closed if the engine cannot return the current non-spent
                        // partition: never fall back to an empty set (which would mark
                        // every proof in `request.proofs_used` as Spent) and retain
                        // `InFlightMeltRequest` for retry.
                        let non_spent = match get_non_spent_proofs_for_mint(
                            &norm_mint,
                            CashuCurrencyUnit::from_unit_str(&resolved_unit),
                        )
                        .await
                        {
                            Ok(partition) => partition,
                            Err(e) => {
                                result.quotes_checked += 1;
                                log::warn!(
                                    "Failed querying non-spent proofs after paid melt {} on {}; keeping recovery record for retry: {}",
                                    request.quote_id,
                                    norm_mint,
                                    e
                                );
                                result.errors.push(format!(
                                    "Post-melt proof partition failed for {}: {}",
                                    request.quote_id, e
                                ));
                                continue;
                            }
                        };
                        let spent_input_secrets =
                            select_paid_melt_spent_secrets(&request.proofs_used, &non_spent);
                        if !spent_input_secrets.is_empty() {
                            move_proofs_to_spent(&spent_input_secrets);
                            remove_from_pending_at_mint(&spent_input_secrets);
                        }
                        let _ = remove_melt_quote_from_db(&request.quote_id).await;
                        super::super::signals::PENDING_MELT_QUOTES
                            .resolve()
                            .data()
                            .write()
                            .retain(|q| q.quote_id != request.quote_id);
                        result.quotes_paid += 1;
                        result.quotes_checked += 1;
                        log::info!(
                            "Recovered {} change from quote {}",
                            format_cashu_amount(change_amount, &resolved_unit),
                            request.quote_id
                        );
                        remove_in_flight_melt_request(&request.transaction_id);
                        let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&norm_mint).await;
                    }
                    Err(e) => {
                        result.quotes_checked += 1;
                        log::warn!(
                            "Failed to recover change for quote {}, keeping for retry: {}",
                            request.quote_id,
                            e
                        );
                        result.errors.push(format!(
                            "Change recovery failed for {}: {}",
                            request.quote_id, e,
                        ));
                    }
                }
            }
            MeltQuoteState::Pending | MeltQuoteState::Unknown => {
                log::info!(
                    "Melt quote {} is {:?}, keeping in tracking",
                    request.quote_id,
                    quote_status.state
                );
                result.quotes_checked += 1;
            }
            MeltQuoteState::Failed | MeltQuoteState::Unpaid => {
                log::info!(
                    "Melt quote {} is {:?}, verifying proof states with mint...",
                    request.quote_id,
                    quote_status.state
                );
                let dtos: Vec<CashuProofDto> =
                    request.proofs_used.iter().map(proof_data_to_dto).collect();
                if dtos.is_empty() {
                    log::warn!("No valid proofs to check for quote {}", request.quote_id);
                    remove_in_flight_melt_request(&request.transaction_id);
                    continue;
                }
                let proof_states = match engine_client::call_cashu_engine_str(
                    CashuWorkerRequest::CheckProofsSpent {
                        mint_url: norm_mint.clone(),
                        proofs: dtos,
                        fallback_individual: false,
                    },
                )
                .await
                {
                    Ok(CashuWorkerResponse::ProofStates { states }) => states,
                    Ok(other) => {
                        result.errors.push(format!(
                            "Unexpected NUT-07 response for {}: {other:?}",
                            request.mint_url
                        ));
                        continue;
                    }
                    Err(e) => {
                        log::warn!("NUT-07 check failed for {}: {}", request.mint_url, e);
                        result.errors.push(format!(
                            "NUT-07 check failed for {}: {}",
                            request.mint_url, e,
                        ));
                        continue;
                    }
                };
                let mut unspent_secrets = Vec::new();
                let mut unspent_ys = Vec::new();
                let mut spent_secrets = Vec::new();
                let mut spent_ys = Vec::new();
                let mut pending_count = 0usize;
                let mut unresolved_count = 0usize;
                for (original_proof, state_opt) in super::super::utils::align_proof_states_by_y(
                    &request.proofs_used,
                    |p| p.secret.as_str(),
                    &proof_states,
                ) {
                    match state_opt {
                        Some(CashuProofState::Unspent) => {
                            if !matches!(
                                original_proof.state,
                                ProofState::PendingSpent | ProofState::Spent
                            ) {
                                unspent_secrets.push(original_proof.secret.clone());
                                match nostrblue_protocol::cashu_types::cashu_secret_to_y_hex(
                                    &original_proof.secret,
                                ) {
                                    Ok(y) => unspent_ys.push(y),
                                    Err(e) => {
                                        log::warn!("Failed computing Y for unspent melt proof: {e}");
                                        unresolved_count += 1;
                                    }
                                }
                            }
                        }
                        Some(CashuProofState::Spent) => {
                            spent_secrets.push(original_proof.secret.clone());
                            match nostrblue_protocol::cashu_types::cashu_secret_to_y_hex(
                                &original_proof.secret,
                            ) {
                                Ok(y) => spent_ys.push(y),
                                Err(e) => {
                                    log::warn!("Failed computing Y for spent melt proof: {e}");
                                    unresolved_count += 1;
                                }
                            }
                        }
                        Some(CashuProofState::Pending | CashuProofState::PendingSpent) => {
                            pending_count += 1;
                        }
                        Some(CashuProofState::Reserved) | None => {
                            unresolved_count += 1;
                        }
                    }
                }
                // Persist DB state BEFORE `sync_wallet_state()` runs so CDK DB
                // reloads reflect the reverted Unspent / Spent states instead of
                // overwriting in-memory signals back to Reserved/Pending (`P2-24`).
                let mut db_persist_ok = true;
                if !spent_ys.is_empty() {
                    if let Err(e) = engine_client::call_cashu_engine_str(
                        CashuWorkerRequest::MarkProofsSpentInDb {
                            mint_url: norm_mint.clone(),
                            y_hexes: spent_ys,
                        },
                    )
                    .await
                    {
                        log::warn!(
                            "Failed marking confirmed spent melt proofs in localstore for {}: {}",
                            request.quote_id,
                            e
                        );
                        result.errors.push(format!(
                            "Failed marking spent proofs in localstore for {}: {}",
                            request.quote_id, e
                        ));
                        db_persist_ok = false;
                    } else {
                        log::info!(
                            "Marking {} proofs as spent (confirmed by mint)",
                            spent_secrets.len()
                        );
                        move_proofs_to_spent(&spent_secrets);
                        remove_from_pending_at_mint(&spent_secrets);
                    }
                }
                if !unspent_ys.is_empty() {
                    if let Err(e) = engine_client::call_cashu_engine_str(
                        CashuWorkerRequest::RevertProofsUnspentInDb {
                            mint_url: norm_mint.clone(),
                            y_hexes: unspent_ys,
                        },
                    )
                    .await
                    {
                        log::warn!(
                            "Failed reverting confirmed unspent melt proofs in localstore for {}: {}",
                            request.quote_id,
                            e
                        );
                        result.errors.push(format!(
                            "Failed reverting unspent proofs in localstore for {}: {}",
                            request.quote_id, e
                        ));
                        db_persist_ok = false;
                    } else {
                        log::info!(
                            "Reverting {} proofs to spendable (confirmed unspent by mint)",
                            unspent_secrets.len()
                        );
                        revert_proofs_to_spendable(&unspent_secrets);
                        remove_from_pending_at_mint(&unspent_secrets);
                    }
                }
                if pending_count > 0 {
                    log::info!(
                        "Leaving {} proofs as pending at mint; keeping in-flight melt tracking for {}",
                        pending_count,
                        request.quote_id
                    );
                }
                if should_clear_failed_melt_tracking(pending_count, unresolved_count, db_persist_ok)
                {
                    remove_in_flight_melt_request(&request.transaction_id);
                }
                result.quotes_checked += 1;
            }
        }
    }
    let mut change_by_unit: Vec<(String, u64)> =
        change_by_unit_map.into_iter().filter(|(_, v)| *v > 0).collect();
    change_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    result.change_by_unit = change_by_unit;
    if let Err(e) = persist_in_flight_melt_requests().await {
        log::warn!(
            "Failed to persist in-flight melt requests after recovery: {}",
            e
        );
    }
    if (result.change_recovered > 0
        || !result.change_by_unit.is_empty()
        || result.quotes_checked > 0)
        && let Err(e) = cashu_cdk_bridge::sync_wallet_state().await
    {
        log::warn!("Failed to sync wallet state after melt recovery: {}", e);
    }
    log::info!(
        "In-flight melt recovery complete: {} checked, {} paid, {} sats recovered ({} unit(s)), {} errors",
        result.quotes_checked,
        result.quotes_paid,
        result.change_recovered,
        result.change_by_unit.len(),
        result.errors.len()
    );
    Ok(result)
}

pub(crate) async fn recover_melt_change_deduplicated(
    mint_url: &str,
    request: &InFlightMeltRequest,
) -> Result<u64, String> {
    use super::super::signals::WALLET_TOKENS;
    let req_unit = normalize_cashu_unit(&request.unit);
    let engine_proofs = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::GetUnspentProofs {
            mint_url: super::super::utils::normalize_mint_url(mint_url),
            unit: Some(req_unit.clone()),
        },
    )
    .await
    .map_err(|e| format!("Failed to get proofs: {}", e))?
    {
        CashuWorkerResponse::Proofs { proofs } => proofs,
        other => return Err(format!("Unexpected response getting proofs: {other:?}")),
    };
    let existing_ys: HashSet<String> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        tokens
            .iter()
            .filter(|t| super::super::events::is_published_nip60_event_id(&t.event_id))
            .flat_map(|t| {
                t.proofs
                    .iter()
                    .filter_map(|p| cashu_secret_to_y_hex(&p.secret).ok())
            })
            .collect()
    };
    let new_proofs: Vec<&CashuProofDto> = engine_proofs
        .iter()
        .filter(|p| match cashu_secret_to_y_hex(&p.secret) {
            Ok(y) => !existing_ys.contains(&y),
            Err(e) => {
                log::warn!(
                    "Y_VALUE_COMPUTATION_FAILED: proof_amount={}, error='{}' - treating as duplicate",
                    p.amount,
                    e
                );
                false
            }
        })
        .collect();
    if new_proofs.is_empty() {
        log::debug!("No new change proofs to add for quote {}", request.quote_id);
        return Ok(0);
    }
    let recovered_amount: u64 = new_proofs
        .iter()
        .map(|p| p.amount)
        .fold(0, |acc, a| acc.saturating_add(a));
    log::info!(
        "Found {} new change proofs ({}) for quote {}",
        new_proofs.len(),
        format_cashu_amount(recovered_amount, &req_unit),
        request.quote_id
    );
    let proof_data: Vec<ProofData> = new_proofs.iter().map(|p| dto_to_proof_data(p)).collect();
    match super::super::events::publish_orphaned_proofs_event(
        &request.mint_url,
        &proof_data,
        &req_unit,
    )
    .await
    {
        Ok(event_id) => {
            log::info!("Published recovered change proofs to Nostr: {}", event_id);
            super::super::proofs::register_proofs_in_event_map(&event_id, &proof_data);
            Ok(recovered_amount)
        }
        Err(e) => {
            log::warn!(
                "Failed to publish recovered change proofs to Nostr: {}. Proofs safe in CDK, will retry on next sync.",
                e
            );
            Err(format!("Nostr publish failed: {}", e))
        }
    }
}

pub fn is_quote_about_to_expire(expiry: Option<u64>) -> bool {
    const QUOTE_SAFETY_MARGIN_SECS: u64 = 30;
    match expiry {
        Some(exp) if exp > 0 => {
            let now = now_secs();
            now.saturating_add(QUOTE_SAFETY_MARGIN_SECS) >= exp
        }
        _ => false,
    }
}

pub async fn mint_all_pending_quotes() -> (usize, u64) {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        log::debug!("mint_all_pending_quotes: Cashu engine not initialized");
        return (0, 0);
    }
    let mints = cashu_cdk_bridge::list_mints().await;
    if mints.is_empty() {
        return (0, 0);
    }
    let mut wallets_checked = 0;
    let mut total_minted_sats: u64 = 0;
    for mint_url in &mints {
        let mint_url_norm = super::super::utils::normalize_mint_url(mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_url_norm) else {
            log::debug!(
                "Skipping pending mint quotes for {} - operation in progress",
                mint_url_norm
            );
            continue;
        };
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::MintAllPendingQuotesForMint {
            mint_url: mint_url_norm.clone(),
        })
        .await
        {
            Ok(CashuWorkerResponse::MintedQuotes { result: minted }) => {
                if !minted.minted_proofs.is_empty() {
                    log::info!(
                        "Minted pending quotes at {} ({} sats, {} unit group(s))",
                        mint_url,
                        minted.total_sats,
                        minted.minted_proofs.len()
                    );
                    for (unit, dtos) in minted.minted_proofs {
                        let norm_unit = normalize_cashu_unit(&unit);
                        if is_auth_unit(&norm_unit) {
                            continue;
                        }
                        let newly_minted: Vec<ProofData> =
                            dtos.iter().map(dto_to_proof_data).collect();
                        if !newly_minted.is_empty()
                            && let Err(e) = super::super::events::publish_orphaned_proofs_event(
                                &mint_url_norm,
                                &newly_minted,
                                &norm_unit,
                            )
                            .await
                        {
                            log::warn!(
                                "Failed to publish NIP-60 event for recovered pending quote proofs at {} ({}): {}",
                                mint_url,
                                norm_unit,
                                e
                            );
                        }
                    }
                    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url_norm).await;
                }
                if !minted.completed_quote_ids.is_empty() {
                    super::super::signals::PENDING_MINT_QUOTES
                        .resolve()
                        .data()
                        .write()
                        .retain(|q| !minted.completed_quote_ids.contains(&q.quote_id));
                }
                total_minted_sats = total_minted_sats.saturating_add(minted.total_sats);
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("Mint pending quotes failed for {}: {}", mint_url, e);
            }
        }
        wallets_checked += 1;
    }
    if total_minted_sats > 0 {
        log::info!(
            "Mint quote recovery: {} sats minted across {} wallet(s)",
            total_minted_sats,
            wallets_checked
        );
    }
    (wallets_checked, total_minted_sats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_method_for_unstored_quote_detects_bolt12_onchain_and_bolt11() {
        let make_info = |invoice: &str| MintQuoteInfo {
            quote_id: "q1".to_string(),
            mint_url: "https://mint.example.com".to_string(),
            amount: 1000,
            unit: "sat".to_string(),
            invoice: invoice.to_string(),
            expiry: None,
        };
        assert_eq!(
            payment_method_for_unstored_quote(Some(&make_info("lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrcgqgn3qz"))),
            "bolt12"
        );
        assert_eq!(
            payment_method_for_unstored_quote(Some(&make_info("LIGHTNING:LNO1QGSQVGNWGCG35Z6EE2H3YCZRADDM72XRFUA9"))),
            "bolt12"
        );
        assert_eq!(
            payment_method_for_unstored_quote(Some(&make_info("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"))),
            "onchain"
        );
        assert_eq!(
            payment_method_for_unstored_quote(Some(&make_info("lnbc10u1p..."))),
            "bolt11"
        );
        assert_eq!(payment_method_for_unstored_quote(None), "bolt11");
    }

    #[test]
    fn only_unknown_quote_gates_the_key_search_fallback() {
        assert!(is_unknown_quote_error(&CashuEngineError::new(
            CashuErrorKind::UnknownQuote,
            "unknown quote"
        )));
        assert!(!is_unknown_quote_error(&CashuEngineError::new(
            CashuErrorKind::Generic,
            "payment method required"
        )));
        assert!(!is_unknown_quote_error(&CashuEngineError::new(
            CashuErrorKind::MintConnection,
            "timeout"
        )));
    }

    #[test]
    fn payment_method_defaults_to_bolt11_and_derives_onchain_from_address() {
        assert_eq!(payment_method_for_unstored_quote(None), "bolt11");
        let topup = MintQuoteInfo {
            quote_id: "topup".to_string(),
            invoice: "lnbcrt100u1p test not an address but starts lnbc".to_string(),
            amount: 100,
            unit: "sat".to_string(),
            expiry: Some(0),
            mint_url: "https://mint.example.com".to_string(),
        };
        assert_eq!(payment_method_for_unstored_quote(Some(&topup)), "bolt11");
        let deposit = MintQuoteInfo {
            invoice: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
            ..topup
        };
        assert_eq!(payment_method_for_unstored_quote(Some(&deposit)), "onchain");
    }

    #[test]
    fn quote_expiry_zero_means_no_expiry() {
        assert!(!is_quote_about_to_expire(None));
        assert!(!is_quote_about_to_expire(Some(0)));
        assert!(is_quote_about_to_expire(Some(1)));
        let far_future = crate::platform::timestamp::now_secs().saturating_add(3600);
        assert!(!is_quote_about_to_expire(Some(far_future)));
    }

    #[test]
    fn select_paid_melt_spent_secrets_protects_unspent_pending_spent_and_reserved() {
        use nostrblue_protocol::cashu_types::{CashuNonSpentPartitionDto, CashuProofInfoDto};

        let mk_proof = |secret: &str, state: ProofState| ProofData {
            id: "009a1f293253e41e".to_string(),
            amount: 100,
            secret: secret.to_string(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state,
            transaction_id: None,
            state_set_at: None,
        };
        let mk_dto = |secret: &str| CashuProofDto {
            id: "009a1f293253e41e".to_string(),
            amount: 100,
            secret: secret.to_string(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: CashuProofState::Unspent,
        };
        let mk_info = |secret: &str, state: CashuProofState| CashuProofInfoDto {
            proof: mk_dto(secret),
            y_hex: cashu_secret_to_y_hex(secret).unwrap(),
            mint_url: "https://mint.example".to_string(),
            unit: "sat".to_string(),
            state,
            used_by_operation: None,
            has_spending_condition: false,
        };

        let proofs_used = vec![
            mk_proof("sec-actually-spent", ProofState::Unspent),
            mk_proof("sec-still-unspent", ProofState::Unspent),
            mk_proof("sec-pending-spent", ProofState::PendingSpent),
            mk_proof("sec-reserved", ProofState::Reserved),
            mk_proof("sec-pending", ProofState::Pending),
        ];
        let non_spent = MintNonSpentProofs::from_partition(CashuNonSpentPartitionDto {
            unspent: vec![mk_dto("sec-still-unspent")],
            non_unspent: vec![
                mk_info("sec-pending-spent", CashuProofState::PendingSpent),
                mk_info("sec-reserved", CashuProofState::Reserved),
                mk_info("sec-pending", CashuProofState::Pending),
            ],
            protected_secrets: vec![
                "sec-pending-spent".to_string(),
                "sec-reserved".to_string(),
                "sec-pending".to_string(),
            ],
        });

        let spent = select_paid_melt_spent_secrets(&proofs_used, &non_spent);
        assert_eq!(spent, vec!["sec-actually-spent".to_string()]);
    }

    #[test]
    fn should_retry_with_key_search_covers_unknown_quote_and_keyless_local_quote() {
        let mk_quote = |has_key: bool| CashuMintQuoteDto {
            quote_id: "q1".into(),
            invoice: "lnbc1".into(),
            amount: Some(100),
            unit: "sat".into(),
            expiry: 0,
            state: MintQuoteState::Paid,
            amount_paid: 100,
            amount_issued: 0,
            mint_url: "https://mint.example".into(),
            has_secret_key: has_key,
            payment_method: "bolt11".into(),
        };

        assert!(should_retry_with_key_search(&Ok(mk_quote(false))));
        assert!(!should_retry_with_key_search(&Ok(mk_quote(true))));
        assert!(should_retry_with_key_search(&Err(CashuEngineError::new(
            CashuErrorKind::UnknownQuote,
            "unknown"
        ))));
        assert!(!should_retry_with_key_search(&Err(CashuEngineError::new(
            CashuErrorKind::MintConnection,
            "offline"
        ))));
    }

    #[test]
    fn should_prune_mint_quote_after_mint_preserves_unexpired_reusable_quotes() {
        let now = 1_750_000_000u64;
        let mk = |method: &str, expiry: u64, paid: u64, issued: u64| CashuMintQuoteDto {
            quote_id: "q1".into(),
            invoice: "req".into(),
            amount: Some(100),
            unit: "sat".into(),
            expiry,
            state: MintQuoteState::Paid,
            amount_paid: paid,
            amount_issued: issued,
            mint_url: "https://mint.example".into(),
            has_secret_key: true,
            payment_method: method.into(),
        };

        // BOLT11: pruned after minting all paid sats
        assert!(should_prune_mint_quote_after_mint(
            &mk("bolt11", now + 600, 100, 0),
            100,
            now
        ));

        // BOLT12 & on-chain: never pruned while unexpired or no-expiry (0)
        for method in ["bolt12", "onchain"] {
            assert!(!should_prune_mint_quote_after_mint(
                &mk(method, now + 3600, 100, 0),
                100,
                now
            ));
            assert!(!should_prune_mint_quote_after_mint(
                &mk(method, 0, 100, 0),
                100,
                now
            ));
            // Expired with remaining unminted balance -> kept
            assert!(!should_prune_mint_quote_after_mint(
                &mk(method, now - 10, 200, 0),
                100,
                now
            ));
            // Expired and fully issued -> pruned
            assert!(should_prune_mint_quote_after_mint(
                &mk(method, now - 10, 100, 0),
                100,
                now
            ));
        }
    }

    #[test]
    fn failed_melt_tracking_only_clears_when_no_pending_or_unresolved_and_db_persisted() {
        assert!(should_clear_failed_melt_tracking(0, 0, true));
        assert!(
            !should_clear_failed_melt_tracking(1, 0, true),
            "pending proofs at mint must retain melt tracking"
        );
        assert!(
            !should_clear_failed_melt_tracking(0, 1, true),
            "unresolved proof states must retain melt tracking"
        );
        assert!(
            !should_clear_failed_melt_tracking(0, 0, false),
            "failed DB reversion persistence must retain melt tracking"
        );
    }
}

/// Gate removal of an `InFlightMeltRequest` on a failed/unpaid quote strictly on:
/// - zero proofs still `Pending`/`PendingSpent` at the mint,
/// - zero unresolved proof states, AND
/// - successful CDK localstore persistence (`RevertProofsUnspentInDb` / `MarkProofsSpentInDb`).
fn should_clear_failed_melt_tracking(
    pending_count: usize,
    unresolved_count: usize,
    db_persist_ok: bool,
) -> bool {
    pending_count == 0 && unresolved_count == 0 && db_persist_ok
}
