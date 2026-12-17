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

/// Recover proofs from seed using NUT-09 restore protocol
///
/// This function uses CDK's deterministic proof generation to recover proofs
/// that may have been lost (e.g., due to app reinstall, database corruption).
///
/// The seed deterministically generates blinding factors, so we can regenerate
/// the same blinded messages and ask the mint which ones it has signatures for.
///
/// Returns the total amount recovered across all mints.
pub async fn recover_from_seed() -> Result<RecoverySummary, String> {
    use crate::stores::cashu_cdk_bridge;
    if !is_wallet_initialized() {
        return Err("Wallet not initialized".to_string());
    }
    log::info!("Starting seed recovery (NUT-09)...");
    let mints = get_mints();
    if mints.is_empty() {
        return Ok(RecoverySummary {
            total_recovered: 0,
            mints_checked: 0,
            message: "No mints configured".to_string(),
        });
    }
    let mut total_recovered: u64 = 0;
    let mut mints_checked: usize = 0;
    let mut errors = Vec::new();
    for mint_url in &mints {
        let _lock_guard = match try_acquire_mint_lock(mint_url) {
            Some(guard) => guard,
            None => {
                log::warn!("Skipping {} - operation in progress", mint_url);
                continue;
            }
        };
        mints_checked += 1;
        match recover_from_seed_for_mint(mint_url).await {
            Ok(amount) => {
                if amount > 0 {
                    log::info!("Recovered {} sats from {}", amount, mint_url);
                    total_recovered += amount;
                } else {
                    log::debug!("No proofs to recover from {}", mint_url);
                }
            }
            Err(e) => {
                log::error!("Seed recovery failed for {}: {}", mint_url, e);
                errors.push(format!("{}: {}", mint_url, e));
            }
        }
    }
    if total_recovered > 0 {
        if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
            log::warn!("Failed to sync wallet state after recovery: {}", e);
        }
        super::super::signals::update_wallet_balances();
    }
    let message = if errors.is_empty() {
        if total_recovered > 0 {
            format!(
                "Recovered {} sats from {} mints",
                total_recovered, mints_checked
            )
        } else {
            format!("Checked {} mints - no proofs to recover", mints_checked)
        }
    } else {
        format!(
            "Recovered {} sats from {} mints, {} errors: {}",
            total_recovered,
            mints_checked,
            errors.len(),
            errors.join("; "),
        )
    };
    log::info!("Seed recovery complete: {}", message);
    Ok(RecoverySummary {
        total_recovered,
        mints_checked,
        message,
    })
}
/// Recover proofs from seed for a specific mint using CDK's restore() and
/// immediately publish any newly recovered unspent proofs to NIP-60 so they
/// survive cross-device reloads and `fetch_tokens()`.
async fn recover_from_seed_for_mint(mint_url: &str) -> Result<u64, String> {
    use crate::stores::cashu_cdk_bridge;
    log::info!("Attempting seed recovery for mint: {}", mint_url);
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    let pre_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();
    let recovered_amount = wallet
        .restore_with_opts(cdk::wallet::NUT13Options::default())
        .await
        .map_err(|e| format!("Restore failed: {}", e))?;
    let sats = u64::from(recovered_amount.unspent);
    if sats > 0
        && let Ok(post_proofs) = wallet.get_unspent_proofs().await
    {
        let newly_restored: Vec<ProofData> = post_proofs
            .iter()
            .filter(|p| !pre_secrets.contains(&p.secret.to_string()))
            .map(super::super::proofs::cdk_proof_to_proof_data)
            .collect();
        if !newly_restored.is_empty()
            && let Err(e) = super::super::events::publish_orphaned_proofs_event(
                mint_url,
                &newly_restored,
                &wallet.unit.to_string(),
            )
            .await
        {
            log::warn!(
                "Failed to publish NIP-60 token event for seed-restored proofs at {}: {}",
                mint_url,
                e
            );
        }
    }
    Ok(sats)
}
/// Summary of seed recovery operation
#[derive(Debug, Clone)]
pub struct RecoverySummary {
    /// Total amount recovered in sats
    pub total_recovered: u64,
    /// Number of mints checked
    pub mints_checked: usize,
    /// Human-readable summary message
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct CdkSagaRecoveryResult {
    pub wallets_checked: usize,
    pub recovered: usize,
    pub compensated: usize,
    pub skipped: usize,
    pub failed: usize,
}

pub async fn recover_cdk_sagas() -> CdkSagaRecoveryResult {
    use crate::stores::cashu_cdk_bridge::MULTI_WALLET;
    let repo = match MULTI_WALLET.read().as_ref() {
        Some(r) => r.clone(),
        None => {
            log::debug!("recover_cdk_sagas: WalletRepository not initialized");
            return CdkSagaRecoveryResult::default();
        }
    };
    let wallets = repo.get_wallets().await;
    if wallets.is_empty() {
        log::debug!("recover_cdk_sagas: no wallets to recover");
        return CdkSagaRecoveryResult::default();
    }
    log::info!("Recovering CDK sagas for {} wallet(s)...", wallets.len());
    let mut result = CdkSagaRecoveryResult {
        wallets_checked: wallets.len(),
        ..Default::default()
    };
    for wallet in &wallets {
        match wallet.recover_incomplete_sagas().await {
            Ok(report) => {
                if report.recovered > 0
                    || report.compensated > 0
                    || report.skipped > 0
                    || report.failed > 0
                {
                    log::info!(
                        "CDK saga recovery for {}: {} recovered, {} compensated, {} skipped, {} failed",
                        wallet.mint_url,
                        report.recovered,
                        report.compensated,
                        report.skipped,
                        report.failed
                    );
                }
                result.recovered += report.recovered;
                result.compensated += report.compensated;
                result.skipped += report.skipped;
                result.failed += report.failed;
            }
            Err(e) => {
                log::warn!(
                    "CDK saga recovery failed for {}: {}",
                    wallet.mint_url,
                    e
                );
                result.failed += 1;
            }
        }
    }
    if result.recovered > 0 || result.compensated > 0 || result.failed > 0 {
        log::info!(
            "CDK saga recovery complete: {} recovered, {} compensated, {} skipped, {} failed across {} wallet(s)",
            result.recovered,
            result.compensated,
            result.skipped,
            result.failed,
            result.wallets_checked
        );
    }
    result
}

