#![allow(unused_imports)]
use super::super::errors::CashuResult;
use super::super::events::fetch_tokens;
use super::super::history::fetch_history;
use super::super::init::is_wallet_initialized;
use super::super::internal::inject_nip60_proofs_to_cdk;
use super::super::mint_mgmt::get_mints;
use super::super::proofs::{
    cleanup_old_pending_at_mint, get_all_proofs_for_mint, get_pending_transactions,
    is_proof_pending_at_mint, move_proofs_to_spent, proof_data_to_cdk_proof,
    register_proofs_pending_at_mint, remove_from_pending_at_mint, revert_proofs_to_spendable,
    update_transaction_status,
};
use super::super::signals::{try_acquire_mint_lock, MAX_SYNC_INPUT_SIZE, PENDING_MELT_QUOTES, PENDING_MINT_QUOTES};
use super::super::types::{InFlightMeltRequest, *};
use super::*;
use crate::platform::timestamp::now_secs;
use crate::utils::format::safe_slice;
use cdk::nuts::State;
use dioxus::prelude::*;

/// Gate for the NUT-20 key-search fallback in [`recover_mint_quote`].
///
/// Only `UnknownQuote` (no local quote row — wallet restored from seed or
/// migrated across devices) should trigger the key search: every other
/// `check_mint_quote_status` error (network, mint refusal, …) is a real
/// failure the caller must see, not a missing-row case a re-fetch could fix.
pub(super) fn is_unknown_quote_error(e: &cdk::error::Error) -> bool {
    matches!(e, cdk::error::Error::UnknownQuote)
}

/// Payment method to hand cdk when re-fetching an unstored mint quote.
///
/// nostr.blue only ever creates BOLT11 topup quotes (lightning.rs) and
/// on-chain deposit quotes (NUT-30, onchain.rs — whose tracked
/// `MintQuoteInfo` carries the destination BTC address in `invoice`). When
/// the quote is still tracked in `PENDING_MINT_QUOTES`, classify by that
/// request string; untracked quotes (fresh restore, empty signal) default
/// to BOLT11 — the standard topup path (on-chain deposits only exist on
/// mints advertising NUT-30).
pub(super) fn payment_method_for_unstored_quote(
    tracked: Option<&MintQuoteInfo>,
) -> cdk::nuts::PaymentMethod {
    use cdk_common::nut00::KnownMethod;
    match tracked {
        Some(info) if super::super::onchain::validate_btc_address(info.invoice.trim()) => {
            cdk::nuts::PaymentMethod::Known(KnownMethod::Onchain)
        }
        _ => cdk::nuts::PaymentMethod::BOLT11,
    }
}

/// Recover a mint quote (incomplete topup)
///
/// Checks the quote state at the mint and:
/// - If PAID: Mints the tokens that were paid for
/// - If ISSUED: Checks for unrecorded proofs
/// - If UNPAID + expired: Marks as failed
pub async fn recover_mint_quote(mint_url: &str, quote_id: &str) -> CashuResult<RecoveryResult> {
    use crate::stores::cashu_cdk_bridge;
    use cdk::nuts::MintQuoteState;
    log::info!("Recovering mint quote {} from {}", quote_id, mint_url);
    let wallet = cashu_cdk_bridge::get_wallet(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let quote_state = match wallet.check_mint_quote_status(quote_id).await {
        Ok(state) => state,
        Err(e) if is_unknown_quote_error(&e) => {
            // A wallet restored from seed (or migrated across devices) has
            // no local quote row — and its NUT-20 signing key sits at an
            // unknown derivation counter. cdk's key-search variant derives
            // locking keys at successive counters to reclaim the quote from
            // the mint (NUT-30 on-chain deposits depend on this).
            //
            // The payment method is mandatory here: for unstored quotes cdk
            // rejects `None` with `PaymentMethodRequired` *before any
            // network call* — deterministically re-failing exactly the case
            // this fallback exists for.
            let method = payment_method_for_unstored_quote(
                super::super::signals::find_mint_quote(quote_id).as_ref(),
            );
            log::debug!(
                "Quote {} not found locally ({}); trying NUT-20 key search as {}",
                quote_id,
                e,
                method.as_str()
            );
            let recovered = wallet
                .fetch_mint_quote_with_key_search(quote_id, Some(method), 20)
                .await
                .map_err(|e| {
                    super::super::errors::CashuWalletError::QuoteFailed {
                        message: format!("Failed to check quote state: {}", e),
                    }
                })?;
            // A key-search miss still returns Ok with `secret_key == None`;
            // proceeding would fail the later `mint()` with an opaque NUT-20
            // unlock error at the mint. Stop here with an actionable message.
            if recovered.secret_key.is_none() {
                return Err(super::super::errors::CashuWalletError::QuoteFailed {
                    message: "quote recovered but signing key not found — try restoring with a \
                              larger key search"
                        .to_string(),
                });
            }
            recovered
        }
        Err(e) => {
            // Non-UnknownQuote failures (network, mint refusal, …) are real
            // errors — propagate them instead of masking them behind a key
            // search that cannot help.
            return Err(super::super::errors::CashuWalletError::QuoteFailed {
                message: format!("Failed to check quote state: {}", e),
            });
        }
    };
    #[allow(unreachable_patterns)]
    match quote_state.state {
        MintQuoteState::Paid => {
            log::info!("Quote {} is paid, minting tokens...", quote_id);
            let proofs = wallet
                .mint(quote_id, cdk::amount::SplitTarget::default(), None)
                .await
                .map_err(super::super::errors::CashuWalletError::Cdk)?;
            let amount: u64 = proofs
                .iter()
                .map(|p| u64::from(p.amount))
                .fold(0u64, |acc, amt| acc.saturating_add(amt));
            let _ = cashu_cdk_bridge::sync_wallet_state().await;
            Ok(RecoveryResult {
                recovered_amount: amount,
                message: Some(format!("Minted {} sats from paid quote", amount)),
            })
        }
        MintQuoteState::Issued => {
            log::info!(
                "Quote {} already issued, checking for unrecorded proofs...",
                quote_id
            );
            recover_unrecorded_proofs(mint_url).await
        }
        MintQuoteState::Unpaid => {
            let expiry = quote_state.expiry;
            if expiry > 0 {
                let now = crate::platform::timestamp::now_secs();
                if now >= expiry {
                    log::info!("Quote {} expired", quote_id);
                    return Ok(RecoveryResult {
                        recovered_amount: 0,
                        message: Some("Quote expired".to_string()),
                    });
                }
            }
            Ok(RecoveryResult::none())
        }
        _ => {
            log::debug!(
                "Quote {} in state {:?}, nothing to recover",
                quote_id,
                quote_state.state
            );
            Ok(RecoveryResult::none())
        }
    }
}
/// Recover change from a melt quote (incomplete lightning payment)
///
/// If the melt was paid, checks for change proofs we might not have recorded.
pub async fn recover_melt_quote_change(
    mint_url: &str,
    quote_id: &str,
) -> CashuResult<RecoveryResult> {
    use crate::stores::cashu_cdk_bridge;
    use cdk::nuts::MeltQuoteState;
    log::info!(
        "Recovering melt quote change {} from {}",
        quote_id,
        mint_url
    );
    let wallet = cashu_cdk_bridge::get_wallet(mint_url).await.map_err(|e| {
        super::super::errors::CashuWalletError::MintConnection {
            mint_url: mint_url.to_string(),
            message: e,
        }
    })?;
    let quote_status = wallet.check_melt_quote_status(quote_id).await.map_err(|e| {
        super::super::errors::CashuWalletError::QuoteFailed {
            message: format!("Failed to check melt quote state: {}", e),
        }
    })?;
    #[allow(unreachable_patterns)]
    match quote_status.state {
        MeltQuoteState::Paid => {
            log::info!(
                "Melt quote {} paid, checking for change proofs...",
                quote_id
            );
            recover_unrecorded_proofs(mint_url).await
        }
        MeltQuoteState::Pending => {
            log::debug!("Melt quote {} still pending", quote_id);
            Ok(RecoveryResult::none())
        }
        MeltQuoteState::Unpaid => {
            log::info!("Melt quote {} unpaid/failed", quote_id);
            Ok(RecoveryResult::none())
        }
        _ => {
            log::debug!("Melt quote {} in state {:?}", quote_id, quote_status.state);
            Ok(RecoveryResult::none())
        }
    }
}

/// Recover all pending (in-flight) melt quotes on startup
///
/// SAFETY: This function MUST verify proof states with mint (NUT-07) before
/// reverting ANY proofs. Never assume proofs are unspent based on quote state alone.
///
/// CDK MeltQuoteState values: Unpaid, Paid, Pending, Failed, Unknown
///
/// This is called during startup to recover from crashes that occurred during
/// melt operations. The in-flight melt requests contain the exact proofs used
/// and quote IDs needed for recovery.
pub async fn recover_all_pending_melt_quotes() -> CashuResult<MeltRecoveryResult> {
    use super::super::signals::{
        persist_in_flight_melt_requests, remove_in_flight_melt_request, IN_FLIGHT_MELT_REQUESTS,
    };
    use crate::stores::cashu_cdk_bridge;
    use cdk::nuts::MeltQuoteState;
    log::info!("Recovering in-flight melt requests...");
    let in_flight = IN_FLIGHT_MELT_REQUESTS.read().clone();
    if in_flight.is_empty() {
        log::debug!("No in-flight melt requests to recover");
        return Ok(MeltRecoveryResult::default());
    }
    log::info!(
        "Found {} in-flight melt requests to recover",
        in_flight.len()
    );
    let mut result = MeltRecoveryResult::default();
    for request in in_flight {
        let now = now_secs();
        let age = now.saturating_sub(request.created_at);
        if age > IN_FLIGHT_MAX_AGE_SECS {
            log::warn!(
                "In-flight melt request {} is {} hours old, forcing cleanup",
                request.quote_id,
                age / 3600
            );
            let wallet = match cashu_cdk_bridge::get_wallet(&request.mint_url).await {
                Ok(w) => w,
                Err(_) => {
                    log::warn!(
                        "Mint {} unreachable for expired request, removing tracking",
                        request.mint_url
                    );
                    remove_in_flight_melt_request(&request.transaction_id);
                    continue;
                }
            };
            let valid_pairs: Vec<(&ProofData, cdk::nuts::Proof)> = request
                .proofs_used
                .iter()
                .filter_map(|p| proof_data_to_cdk_proof(p).ok().map(|cdk_p| (p, cdk_p)))
                .collect();
            if !valid_pairs.is_empty() {
                let cdk_proofs: Vec<_> =
                    valid_pairs.iter().map(|(_, cdk_p)| cdk_p.clone()).collect();
                if let Ok(states) = wallet.check_proofs_spent(cdk_proofs.clone()).await {
                    let aligned = super::super::utils::align_cdk_proof_states(&cdk_proofs, &states);
                    let spent_secrets: Vec<_> = valid_pairs
                        .iter()
                        .zip(aligned.iter())
                        .filter(|(_, (_, s))| *s == Some(State::Spent))
                        .map(|((original, _), _)| original.secret.clone())
                        .collect();
                    if !spent_secrets.is_empty() {
                        move_proofs_to_spent(&spent_secrets);
                        remove_from_pending_at_mint(&spent_secrets);
                    }
                }
            }
            remove_in_flight_melt_request(&request.transaction_id);
            result.quotes_checked += 1;
            continue;
        }
        let _guard = match try_acquire_mint_lock(&request.mint_url) {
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
        let wallet = match cashu_cdk_bridge::get_wallet(&request.mint_url).await {
            Ok(w) => w,
            Err(e) => {
                log::warn!("Failed to get wallet for {}: {}", request.mint_url, e);
                result
                    .errors
                    .push(format!("Wallet error for {}: {}", request.mint_url, e));
                continue;
            }
        };
        let quote_status = match wallet.check_melt_quote_status(&request.quote_id).await {
            Ok(status) => status,
            Err(e) => {
                log::warn!("Failed to check quote {} status: {}", request.quote_id, e);
                result
                    .errors
                    .push(format!("Quote {} check failed: {}", request.quote_id, e));
                continue;
            }
        };
        log::info!(
            "Quote {} status: {:?}",
            request.quote_id,
            quote_status.state
        );
        #[allow(unreachable_patterns)]
        match quote_status.state {
            MeltQuoteState::Paid => {
                log::info!(
                    "Melt quote {} was paid, recovering change proofs...",
                    request.quote_id
                );
                match recover_melt_change_deduplicated(&wallet, &request).await {
                    Ok(change_amount) => {
                        result.change_recovered += change_amount;
                        result.quotes_paid += 1;
                        result.quotes_checked += 1;
                        log::info!(
                            "Recovered {} sats change from quote {}",
                            change_amount,
                            request.quote_id
                        );
                        remove_in_flight_melt_request(&request.transaction_id);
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
            MeltQuoteState::Pending => {
                log::info!(
                    "Melt quote {} still pending, keeping in tracking",
                    request.quote_id
                );
                result.quotes_checked += 1;
            }
            MeltQuoteState::Failed | MeltQuoteState::Unpaid | MeltQuoteState::Unknown => {
                log::info!(
                    "Melt quote {} is {:?}, verifying proof states with mint...",
                    request.quote_id,
                    quote_status.state
                );
                let valid_pairs: Vec<(&ProofData, cdk::nuts::Proof)> = request
                    .proofs_used
                    .iter()
                    .filter_map(|p| proof_data_to_cdk_proof(p).ok().map(|cdk_p| (p, cdk_p)))
                    .collect();
                if valid_pairs.is_empty() {
                    log::warn!("No valid proofs to check for quote {}", request.quote_id);
                    remove_in_flight_melt_request(&request.transaction_id);
                    continue;
                }
                let cdk_proofs: Vec<_> =
                    valid_pairs.iter().map(|(_, cdk_p)| cdk_p.clone()).collect();
                let proof_states = match wallet.check_proofs_spent(cdk_proofs.clone()).await {
                    Ok(states) => states,
                    Err(e) => {
                        log::warn!("NUT-07 check failed for {}: {}", request.mint_url, e);
                        result.errors.push(format!(
                            "NUT-07 check failed for {}: {}",
                            request.mint_url, e,
                        ));
                        continue;
                    }
                };
                let aligned = super::super::utils::align_cdk_proof_states(&cdk_proofs, &proof_states);
                let mut unspent_secrets = Vec::new();
                let mut spent_secrets = Vec::new();
                let mut pending_count = 0;
                for ((original_proof, _), (_, state_opt)) in valid_pairs.iter().zip(aligned.iter())
                {
                    match state_opt {
                        Some(State::Unspent) => unspent_secrets.push(original_proof.secret.clone()),
                        Some(State::Spent) => spent_secrets.push(original_proof.secret.clone()),
                        Some(State::Pending | State::PendingSpent) => pending_count += 1,
                        Some(State::Reserved) | None => {}
                    }
                }
                if !spent_secrets.is_empty() {
                    log::info!(
                        "Marking {} proofs as spent (confirmed by mint)",
                        spent_secrets.len()
                    );
                    move_proofs_to_spent(&spent_secrets);
                    remove_from_pending_at_mint(&spent_secrets);
                }
                if !unspent_secrets.is_empty() {
                    log::info!(
                        "Reverting {} proofs to spendable (confirmed unspent by mint)",
                        unspent_secrets.len()
                    );
                    revert_proofs_to_spendable(&unspent_secrets);
                    remove_from_pending_at_mint(&unspent_secrets);
                }
                if pending_count > 0 {
                    log::info!("Leaving {} proofs as pending at mint", pending_count);
                }
                remove_in_flight_melt_request(&request.transaction_id);
                result.quotes_checked += 1;
            }
            _ => {
                log::debug!(
                    "Melt quote {} in unknown state {:?}",
                    request.quote_id,
                    quote_status.state
                );
                result.quotes_checked += 1;
            }
        }
    }
    if let Err(e) = persist_in_flight_melt_requests().await {
        log::warn!(
            "Failed to persist in-flight melt requests after recovery: {}",
            e
        );
    }
    if (result.change_recovered > 0 || result.quotes_checked > 0)
        && let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
            log::warn!("Failed to sync wallet state after melt recovery: {}", e);
        }
    log::info!(
        "In-flight melt recovery complete: {} checked, {} paid, {} sats recovered, {} errors",
        result.quotes_checked,
        result.quotes_paid,
        result.change_recovered,
        result.errors.len()
    );
    Ok(result)
}
/// Recover change proofs from a paid melt quote with deduplication
///
/// SAFETY: Deduplicates by Y value before adding to prevent phantom balance
/// from proofs that may already exist in WALLET_TOKENS.
pub(crate) async fn recover_melt_change_deduplicated(
    wallet: &cdk::Wallet,
    request: &InFlightMeltRequest,
) -> Result<u64, String> {
    use super::super::signals::WALLET_TOKENS;
    use cdk::dhke::hash_to_curve;
    use std::collections::HashSet;
    let cdk_proofs = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to get proofs: {}", e))?;
    let existing_ys: HashSet<String> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        tokens
            .iter()
            .filter(|t| super::super::events::is_published_nip60_event_id(&t.event_id))
            .flat_map(|t| {
                t.proofs.iter().filter_map(|p| {
                    hash_to_curve(p.secret.as_bytes())
                        .ok()
                        .map(|y| y.to_string())
                })
            })
            .collect()
    };
    let new_proofs: Vec<_> = cdk_proofs
        .iter()
        .filter(|p| {
            match p.y() {
                Ok(y) => !existing_ys.contains(&y.to_string()),
                Err(e) => {
                    log::warn!(
                        "Y_VALUE_COMPUTATION_FAILED: proof_amount={}, error='{}' - treating as duplicate",
                        u64::from(p.amount), e
                    );
                    false
                }
            }
        })
        .collect();
    if new_proofs.is_empty() {
        log::debug!("No new change proofs to add for quote {}", request.quote_id);
        return Ok(0);
    }
    let recovered_amount: u64 = new_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .fold(0, |acc, a| acc.saturating_add(a));
    log::info!(
        "Found {} new change proofs ({} sats) for quote {}",
        new_proofs.len(),
        recovered_amount,
        request.quote_id
    );
    let proof_data: Vec<ProofData> = new_proofs
        .iter()
        .map(|p| super::super::proofs::cdk_proof_to_proof_data(p))
        .collect();
    let unit = wallet.unit.to_string();
    match super::super::events::publish_orphaned_proofs_event(&request.mint_url, &proof_data, &unit).await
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
/// Check pending melt quotes using CDK's batch API
///
/// Uses `check_pending_melt_quotes()` for efficient batch checking across all mints.
/// Parallel execution across mints for improved performance.
pub async fn check_pending_melt_quotes_batch() -> CashuResult<MeltRecoveryResult> {
    use crate::stores::cashu_cdk_bridge;
    let mints = get_mints();
    let mut result = MeltRecoveryResult::default();
    if mints.is_empty() {
        return Ok(result);
    }
    let futures: Vec<_> = mints
        .iter()
        .map(|mint_url| check_melt_quotes_for_mint(mint_url))
        .collect();
    let mint_results = futures::future::join_all(futures).await;
    for (mint_url, mint_result) in mints.iter().zip(mint_results) {
        match mint_result {
            Ok(mr) => {
                result.quotes_checked += mr.quotes_checked;
                result.quotes_paid += mr.quotes_paid;
                result.change_recovered += mr.change_recovered;
            }
            Err(e) => {
                log::warn!("Failed to check melt quotes for {}: {}", mint_url, e);
                result.errors.push(format!("{}: {}", mint_url, e));
            }
        }
    }
    if result.change_recovered > 0 {
        let _ = cashu_cdk_bridge::sync_wallet_state().await;
    }
    log::info!(
        "Batch melt quote check: {} checked, {} paid, {} sats recovered",
        result.quotes_checked,
        result.quotes_paid,
        result.change_recovered
    );
    Ok(result)
}
/// Internal result for per-mint melt quote checking
#[derive(Clone, Debug, Default)]
pub(super) struct MeltMintResult {
    quotes_checked: usize,
    quotes_paid: usize,
    change_recovered: u64,
}
/// Check melt quotes for a specific mint using CDK's batch API
pub(super) async fn check_melt_quotes_for_mint(mint_url: &str) -> Result<MeltMintResult, String> {
    use crate::stores::cashu_cdk_bridge;
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    wallet
        .get_pending_melt_quotes()
        .await
        .map_err(|e| format!("get_pending_melt_quotes failed: {}", e))?;
    let recovered = match recover_unrecorded_proofs_internal(mint_url).await {
        Ok(v) => v,
        Err(e) => {
            log::error!(
                "Failed to recover unrecorded proofs for {}: {}",
                mint_url,
                e
            );
            return Err(format!("Recovery failed: {}", e));
        }
    };
    Ok(MeltMintResult {
        quotes_checked: 1,
        quotes_paid: if recovered > 0 { 1 } else { 0 },
        change_recovered: recovered,
    })
}

/// Recover operations for a specific mint using CDK's active quote discovery
///
/// Uses `get_active_melt_quotes()` to find pending and non-expired unpaid quotes,
/// then attempts recovery for any that are paid.
pub(super) async fn recover_operations_for_mint(mint_url: &str) -> Result<u64, String> {
    use crate::stores::cashu_cdk_bridge;
    use cdk::nuts::MeltQuoteState;
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    let active_quotes = wallet
        .get_active_melt_quotes()
        .await
        .map_err(|e| format!("get_active_melt_quotes failed: {}", e))?;
    let mut total_recovered: u64 = 0;
    for quote in active_quotes {
        if matches!(quote.state, MeltQuoteState::Paid) {
            match recover_melt_quote_change(mint_url, &quote.id).await {
                Ok(result) => {
                    if result.recovered_amount > 0 {
                        log::info!(
                            "Recovered {} sats from melt quote {}",
                            result.recovered_amount,
                            quote.id
                        );
                        total_recovered += result.recovered_amount;
                    }
                }
                Err(e) => {
                    log::warn!("Failed to recover melt quote {}: {}", quote.id, e);
                }
            }
        }
    }
    Ok(total_recovered)
}
/// Run enhanced recovery across all mints using CDK's active quote discovery
///
/// Combines `get_active_melt_quotes()` with parallel execution for comprehensive
/// melt quote recovery.
pub async fn recover_active_melt_quotes() -> CashuResult<MeltRecoveryResult> {
    use crate::stores::cashu_cdk_bridge;
    let mints = get_mints();
    let mut result = MeltRecoveryResult::default();
    if mints.is_empty() {
        return Ok(result);
    }
    let futures: Vec<_> = mints
        .iter()
        .map(|mint_url| recover_operations_for_mint(mint_url))
        .collect();
    let mint_results = futures::future::join_all(futures).await;
    for (mint_url, mint_result) in mints.iter().zip(mint_results) {
        result.quotes_checked += 1;
        match mint_result {
            Ok(recovered) => {
                if recovered > 0 {
                    result.quotes_paid += 1;
                    result.change_recovered += recovered;
                }
            }
            Err(e) => {
                log::warn!("Failed to recover melt quotes for {}: {}", mint_url, e);
                result.errors.push(format!("{}: {}", mint_url, e));
            }
        }
    }
    if result.change_recovered > 0 {
        let _ = cashu_cdk_bridge::sync_wallet_state().await;
    }
    log::info!(
        "Active melt quote recovery: {} mints checked, {} paid, {} sats recovered",
        result.quotes_checked,
        result.quotes_paid,
        result.change_recovered
    );
    Ok(result)
}
/// Check if a quote has expired
pub fn is_quote_expired(expiry: Option<u64>) -> bool {
    if let Some(exp) = expiry {
        let now = crate::platform::timestamp::now_secs();
        now >= exp
    } else {
        false
    }
}
/// Check if a quote is about to expire (with safety margin)
///
/// CDK best practice: Add a safety margin when checking quote expiry before
/// operations to avoid race conditions where the quote expires mid-operation.
/// Default margin is 30 seconds.
pub fn is_quote_about_to_expire(expiry: Option<u64>) -> bool {
    const QUOTE_SAFETY_MARGIN_SECS: u64 = 30;
    if let Some(exp) = expiry {
        let now = crate::platform::timestamp::now_secs();
        now + QUOTE_SAFETY_MARGIN_SECS >= exp
    } else {
        false
    }
}
/// Check quote expiry and return error if expired
pub fn check_quote_not_expired(quote_id: &str, expiry: Option<u64>) -> CashuResult<()> {
    if is_quote_expired(expiry) {
        Err(super::super::errors::CashuWalletError::QuoteExpired {
            quote_id: quote_id.to_string(),
        })
    } else {
        Ok(())
    }
}

/// Quote state for state machine
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteState {
    /// Quote created, waiting for payment
    Pending,
    /// Payment received/sent, quote paid
    Paid,
    /// Quote has expired
    Expired,
    /// Quote failed
    Failed,
    /// Tokens minted/melted successfully
    Completed,
}
/// Check and process all pending mint quotes
///
/// Polls the mint for quote status updates and processes any paid quotes.
/// Returns tuple of (quotes_checked, quotes_paid, amount_minted).
pub async fn process_pending_mint_quotes() -> Result<(usize, usize, u64), String> {
    use crate::stores::cashu_cdk_bridge;
    let store = PENDING_MINT_QUOTES.resolve();
    let quotes: Vec<MintQuoteInfo> = store.data().read().clone();
    if quotes.is_empty() {
        return Ok((0, 0, 0));
    }
    log::info!("Processing {} pending mint quotes", quotes.len());
    let checked = quotes.len();
    let now = crate::platform::timestamp::now_secs();
    let mut expired_ids = Vec::new();
    for quote in &quotes {
        if let Some(expiry) = quote.expiry
            && now >= expiry {
                log::info!("Quote {} expired, removing", quote.quote_id);
                expired_ids.push(quote.quote_id.clone());
            }
    }
    for id in &expired_ids {
        remove_expired_mint_quote(id);
    }
    let multi_wallet_opt = cashu_cdk_bridge::MULTI_WALLET.peek().clone();
    let (paid, total_minted) = if let Some(multi_wallet) = multi_wallet_opt.as_ref()
    {
        // Snapshot pre-mint secrets per wallet so any proofs minted by
        // `check_all_mint_quotes` are published to NIP-60 immediately.
        let wallets_before = multi_wallet.get_wallets().await;
        let mut pre_secrets_by_mint: std::collections::HashMap<
            String,
            std::collections::HashSet<String>,
        > = std::collections::HashMap::new();
        for w in &wallets_before {
            let norm = super::super::utils::normalize_mint_url(&w.mint_url.to_string());
            let secrets = w
                .get_unspent_proofs()
                .await
                .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
                .unwrap_or_default();
            pre_secrets_by_mint.insert(norm, secrets);
        }
        let (minted, batch_mint_succeeded) = match multi_wallet.check_all_mint_quotes(None).await {
            Ok(amount) => {
                let amt = u64::from(amount);
                if amt > 0 {
                    log::info!("Recovered {} sats from paid mint quotes", amt);
                    for w in &wallets_before {
                        let norm = super::super::utils::normalize_mint_url(&w.mint_url.to_string());
                        let pre = pre_secrets_by_mint.get(&norm);
                        if let Ok(post_proofs) = w.get_unspent_proofs().await {
                            let newly_minted: Vec<super::super::types::ProofData> = post_proofs
                                .iter()
                                .filter(|p| {
                                    pre.is_none_or(|s| !s.contains(&p.secret.to_string()))
                                })
                                .map(super::super::proofs::cdk_proof_to_proof_data)
                                .collect();
                            if !newly_minted.is_empty()
                                && let Err(e) = super::super::events::publish_orphaned_proofs_event(
                                    &norm,
                                    &newly_minted,
                                    &w.unit.to_string(),
                                )
                                .await
                            {
                                log::warn!(
                                    "Failed to publish NIP-60 event for newly minted quote proofs at {}: {}",
                                    norm,
                                    e
                                );
                            }
                        }
                    }
                }
                (amt, true)
            }
            Err(e) => {
                log::warn!("Batch mint quote check failed: {}", e);
                (0, false)
            }
        };
        let mut paid_count = 0;
        let non_expired_quotes: Vec<_> = quotes
            .iter()
            .filter(|q| !expired_ids.contains(&q.quote_id))
            .cloned()
            .collect();
        for quote in non_expired_quotes {
            let mint_url: cdk::mint_url::MintUrl = match quote.mint_url.parse() {
                Ok(url) => url,
                Err(e) => {
                    log::warn!("Invalid mint URL for quote {}: {}", quote.quote_id, e);
                    continue;
                }
            };
            let wallets = multi_wallet.get_wallets_for_mint(&mint_url).await;
            let wallet = match wallets.first() {
                Some(w) => w,
                None => {
                    log::warn!("No wallet found for mint {}", mint_url);
                    continue;
                }
            };
            match wallet
                .check_mint_quote(&quote.quote_id)
                .await
            {
                Ok(cdk_quote) => {
                    use cdk::nuts::MintQuoteState;
                    match cdk_quote.state {
                        MintQuoteState::Issued => {
                            log::debug!(
                                "Quote {} is Issued, removing from pending",
                                quote.quote_id
                            );
                            remove_paid_mint_quote(&quote.quote_id);
                            paid_count += 1;
                        }
                        MintQuoteState::Paid => {
                            if batch_mint_succeeded {
                                log::debug!(
                                    "Quote {} is Paid and batch mint succeeded, removing from pending",
                                    quote.quote_id
                                );
                                remove_paid_mint_quote(&quote.quote_id);
                                paid_count += 1;
                            } else {
                                log::warn!(
                                    "Quote {} paid but batch mint failed, keeping pending",
                                    quote.quote_id
                                );
                            }
                        }
                        MintQuoteState::Unpaid => {
                            log::debug!("Quote {} still unpaid", quote.quote_id);
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to check quote {} state: {}", quote.quote_id, e);
                }
            }
        }
        (paid_count, minted)
    } else {
        (0, 0)
    };
    if paid > 0 {
        log::info!("Minted {} sats from {} paid quotes", total_minted, paid);
        let _ = cashu_cdk_bridge::sync_wallet_state().await;
    }
    Ok((checked, paid, total_minted))
}
/// Check and process all pending melt quotes
///
/// Returns tuple of (quotes_checked, quotes_completed, quotes_expired).
pub async fn process_pending_melt_quotes() -> Result<(usize, usize, usize), String> {
    let store = PENDING_MELT_QUOTES.resolve();
    let quotes: Vec<MeltQuoteInfo> = store.data().read().clone();
    if quotes.is_empty() {
        return Ok((0, 0, 0));
    }
    log::info!("Processing {} pending melt quotes", quotes.len());
    let mut checked = 0;
    let mut expired = 0;
    let now = crate::platform::timestamp::now_secs();
    for quote in quotes {
        checked += 1;
        if let Some(expiry) = quote.expiry
            && now >= expiry {
                log::info!("Melt quote {} expired, removing", quote.quote_id);
                remove_expired_melt_quote(&quote.quote_id);
                expired += 1;
            }
    }
    Ok((checked, 0, expired))
}
/// Remove an expired mint quote from pending
pub(super) fn remove_expired_mint_quote(quote_id: &str) {
    use dioxus::prelude::WritableExt;
    let store = PENDING_MINT_QUOTES.resolve();
    let mut binding = store.data();
    let mut data = binding.write();
    data.retain(|q: &MintQuoteInfo| q.quote_id != quote_id);
}
/// Remove a paid mint quote from pending
pub(super) fn remove_paid_mint_quote(quote_id: &str) {
    use dioxus::prelude::WritableExt;
    let store = PENDING_MINT_QUOTES.resolve();
    let mut binding = store.data();
    let mut data = binding.write();
    data.retain(|q: &MintQuoteInfo| q.quote_id != quote_id);
}
/// Remove an expired melt quote from pending
pub(super) fn remove_expired_melt_quote(quote_id: &str) {
    use dioxus::prelude::WritableExt;
    let store = PENDING_MELT_QUOTES.resolve();
    let mut binding = store.data();
    let mut data = binding.write();
    data.retain(|q: &MeltQuoteInfo| q.quote_id != quote_id);
}

/// Check all pending mint quotes across all mints
///
/// Follows CDK's check_all_mint_quotes pattern.
/// Returns tuple of (quotes_checked, quotes_paid, amount_minted).
pub async fn check_all_mint_quotes() -> Result<(usize, usize, u64), String> {
    process_pending_mint_quotes().await
}
/// Check all pending melt quotes across all mints
///
/// Returns tuple of (quotes_checked, completed, expired).
pub async fn check_all_melt_quotes() -> Result<(usize, usize, usize), String> {
    process_pending_melt_quotes().await
}

pub async fn mint_all_pending_quotes() -> (usize, u64) {
    use crate::stores::cashu_cdk_bridge::MULTI_WALLET;
    let repo = match MULTI_WALLET.read().as_ref() {
        Some(r) => r.clone(),
        None => {
            log::debug!("mint_all_pending_quotes: WalletRepository not initialized");
            return (0, 0);
        }
    };
    let wallets = repo.get_wallets().await;
    if wallets.is_empty() {
        return (0, 0);
    }
    let mut wallets_checked = 0;
    let mut total_minted_sats: u64 = 0;
    for wallet in &wallets {
        let mint_url_norm = super::super::utils::normalize_mint_url(&wallet.mint_url.to_string());
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_url_norm) else {
            log::debug!(
                "Skipping pending mint quotes for {} - operation in progress",
                mint_url_norm
            );
            continue;
        };
        let pre_secrets: std::collections::HashSet<String> = wallet
            .get_unspent_proofs()
            .await
            .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
            .unwrap_or_default();
        match wallet.mint_unissued_quotes().await {
            Ok(amount) => {
                let sats = u64::from(amount);
                if sats > 0 {
                    log::info!(
                        "Minted {} sats from pending quotes at {}",
                        sats,
                        wallet.mint_url
                    );
                    if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
                        let newly_minted: Vec<super::super::types::ProofData> = post_proofs
                            .iter()
                            .filter(|p| !pre_secrets.contains(&p.secret.to_string()))
                            .map(super::super::proofs::cdk_proof_to_proof_data)
                            .collect();
                        if !newly_minted.is_empty()
                            && let Err(e) = super::super::events::publish_orphaned_proofs_event(
                                &mint_url_norm,
                                &newly_minted,
                                &wallet.unit.to_string(),
                            )
                            .await
                        {
                            log::warn!(
                                "Failed to publish NIP-60 event for recovered pending quote proofs at {}: {}",
                                wallet.mint_url,
                                e
                            );
                        }
                    }
                }
                total_minted_sats += sats;
                wallets_checked += 1;
            }
            Err(e) => {
                log::warn!(
                    "Mint pending quotes failed for {}: {}",
                    wallet.mint_url,
                    e
                );
                wallets_checked += 1;
            }
        }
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

/// Start background quote processor
///
/// Spawns a task that periodically checks pending quotes.
pub fn start_quote_processor() {
    use dioxus::prelude::spawn;
    spawn(async move {
        log::info!("Starting quote state machine processor");
        loop {
            crate::platform::timer::sleep_ms(30_000).await;
            match process_pending_mint_quotes().await {
                Ok((_checked, paid, amount)) => {
                    if paid > 0 {
                        log::info!(
                            "Quote processor: minted {} sats from {} quotes",
                            amount,
                            paid
                        );
                    }
                }
                Err(e) => {
                    log::warn!("Quote processor error (mint): {}", e);
                }
            }
            match process_pending_melt_quotes().await {
                Ok((_, _, expired)) => {
                    if expired > 0 {
                        log::debug!(
                            "Quote processor: cleaned up {} expired melt quotes",
                            expired
                        );
                    }
                }
                Err(e) => {
                    log::warn!("Quote processor error (melt): {}", e);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unknown_quote_gates_the_key_search_fallback() {
        // The one recoverable case: no local quote row.
        assert!(is_unknown_quote_error(&cdk::error::Error::UnknownQuote));
        // Everything else must propagate — including PaymentMethodRequired,
        // which is what cdk answers when the fallback is entered with the
        // wrong arguments (unstored quote + no payment method).
        assert!(!is_unknown_quote_error(&cdk::error::Error::PaymentMethodRequired));
        assert!(!is_unknown_quote_error(&cdk::error::Error::InvalidInvoice));
        assert!(!is_unknown_quote_error(&cdk::error::Error::Timeout));
    }

    #[test]
    fn payment_method_defaults_to_bolt11_and_derives_onchain_from_address() {
        // Untracked quote (restored wallet, empty signal) → BOLT11 default.
        assert_eq!(
            payment_method_for_unstored_quote(None),
            cdk::nuts::PaymentMethod::BOLT11
        );
        // Tracked lightning topup: `invoice` holds the BOLT11 request.
        let topup = MintQuoteInfo {
            quote_id: "topup".to_string(),
            invoice: "lnbcrt100u1p test not an address but starts lnbc".to_string(),
            amount: 100,
            expiry: Some(0),
            mint_url: "https://mint.example.com".to_string(),
        };
        assert_eq!(
            payment_method_for_unstored_quote(Some(&topup)),
            cdk::nuts::PaymentMethod::BOLT11
        );
        // Tracked NUT-30 deposit: `invoice` holds the BTC address
        // (see onchain::create_onchain_deposit_quote).
        let deposit = MintQuoteInfo {
            invoice: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
            ..topup
        };
        assert_eq!(
            payment_method_for_unstored_quote(Some(&deposit)),
            cdk::nuts::PaymentMethod::Known(cdk_common::nut00::KnownMethod::Onchain)
        );
    }
}

