use super::super::engine_client;
use super::super::init::is_wallet_initialized;
use super::super::mint_mgmt::get_mints;
use super::super::proofs::dto_to_proof_data;
use super::super::signals::try_acquire_mint_lock;
use super::super::types::*;
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{CashuWorkerRequest, CashuWorkerResponse};
use std::collections::BTreeSet;

/// Shared NUT-09 deterministic proof restore for a single mint (all units).
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn restore_wallet_proofs_locked(mint_url: &str) -> Result<u64, String> {
    let norm = super::super::utils::normalize_mint_url(mint_url);
    let restore = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::RestoreWalletProofs {
            mint_url: norm.clone(),
        },
    )
    .await?
    {
        CashuWorkerResponse::MintRestore { result } => result,
        other => return Err(format!("Unexpected response restoring wallet proofs: {other:?}")),
    };
    for (unit, dtos) in restore.restored_by_unit {
        let newly_restored: Vec<ProofData> = dtos.iter().map(dto_to_proof_data).collect();
        if !newly_restored.is_empty()
            && let Err(e) =
                super::super::events::publish_orphaned_proofs_event(&norm, &newly_restored, &unit)
                    .await
        {
            log::warn!(
                "Failed to publish NIP-60 token event for seed-restored proofs at {} ({}): {}",
                norm,
                unit,
                e
            );
        }
    }
    if !restore.errors.is_empty() && restore.total_unspent_sats == 0 {
        return Err(restore.errors.join("; "));
    }
    Ok(restore.total_unspent_sats)
}

pub fn start_seed_recovery_background() {
    use super::super::signals::{SEED_RECOVERY_IN_PROGRESS, SEED_RECOVERY_STATUS};
    use crate::stores::auth_store;
    if *SEED_RECOVERY_IN_PROGRESS.peek() {
        return;
    }
    let session_gen = auth_store::session_generation();
    *SEED_RECOVERY_IN_PROGRESS.write() = true;
    *SEED_RECOVERY_STATUS.write() =
        Some("Scanning mints for recoverable proofs (NUT-09)...".to_string());
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_nut09_seed_recovery", async move {
        let outcome = recover_from_seed().await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        match outcome {
            Ok(summary) => {
                *SEED_RECOVERY_STATUS.write() = Some(summary.message);
            }
            Err(e) => {
                *SEED_RECOVERY_STATUS.write() = Some(format!("Seed recovery failed: {e}"));
            }
        }
        *SEED_RECOVERY_IN_PROGRESS.write() = false;
    });
}

pub async fn recover_from_seed() -> Result<RecoverySummary, String> {
    use super::super::utils::normalize_mint_url;

    if !is_wallet_initialized() {
        return Err("Wallet not initialized".to_string());
    }
    log::info!("Starting seed recovery (NUT-09)...");

    let mut mints: BTreeSet<String> = BTreeSet::new();
    for m in cashu_cdk_bridge::list_mints().await {
        mints.insert(normalize_mint_url(&m));
    }
    for m in get_mints() {
        mints.insert(normalize_mint_url(&m));
    }

    if mints.is_empty() {
        return Ok(RecoverySummary {
            message: "No mints configured".to_string(),
        });
    }

    let mut total_recovered: u64 = 0;
    let mut mints_checked: usize = 0;
    let mut errors = Vec::new();

    for mint_url in mints {
        let _lock_guard = match try_acquire_mint_lock(&mint_url) {
            Some(guard) => guard,
            None => {
                log::warn!("Skipping {} - operation in progress", mint_url);
                continue;
            }
        };
        mints_checked += 1;
        match restore_wallet_proofs_locked(&mint_url).await {
            Ok(amount) => {
                if amount > 0 {
                    log::info!("Recovered {} sats from {}", amount, mint_url);
                    total_recovered = total_recovered.saturating_add(amount);
                } else {
                    log::debug!("No proofs to recover from {}", mint_url);
                }
            }
            Err(e) => {
                log::error!("Seed recovery failed for {}: {}", mint_url, e);
                errors.push(format!("{mint_url}: {e}"));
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
                "Recovered {} sats from {} mint(s)",
                total_recovered, mints_checked
            )
        } else {
            format!("Checked {} mint(s) — no proofs to recover", mints_checked)
        }
    } else {
        format!(
            "Recovered {} sats from {} mint(s), {} error(s): {}",
            total_recovered,
            mints_checked,
            errors.len(),
            errors.join("; "),
        )
    };
    log::info!("Seed recovery complete: {}", message);
    Ok(RecoverySummary { message })
}

#[derive(Debug, Clone)]
pub struct RecoverySummary {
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

pub(crate) async fn release_orphaned_mint_quote_reservations() {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return;
    }
    if let Err(e) = engine_client::call_cashu_engine_str(
        CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations,
    )
    .await
    {
        log::warn!("release_orphaned_mint_quote_reservations failed: {}", e);
    }
}

pub async fn recover_cdk_sagas() -> CdkSagaRecoveryResult {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        log::debug!("recover_cdk_sagas: Cashu engine not initialized");
        return CdkSagaRecoveryResult::default();
    }
    let mints = cashu_cdk_bridge::list_mints().await;
    if mints.is_empty() {
        log::debug!("recover_cdk_sagas: no wallets to recover");
        return CdkSagaRecoveryResult::default();
    }
    log::info!("Recovering CDK sagas for {} mint(s)...", mints.len());
    let mut result = CdkSagaRecoveryResult::default();
    for mint_url in &mints {
        let mint_norm = super::super::utils::normalize_mint_url(mint_url);
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_norm) else {
            log::debug!(
                "Skipping CDK saga recovery for {} - operation in progress",
                mint_norm
            );
            result.skipped += 1;
            continue;
        };
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::RecoverIncompleteSagas {
            mint_urls: vec![mint_norm.clone()],
        })
        .await
        {
            Ok(CashuWorkerResponse::SagaRecovery { result: report }) => {
                result.wallets_checked += report.wallets_checked;
                result.recovered += report.recovered;
                result.compensated += report.compensated;
                result.skipped += report.skipped;
                result.failed += report.failed;
            }
            Ok(_) => {}
            Err(e) => {
                log::warn!("CDK saga recovery failed for {}: {}", mint_norm, e);
                result.failed += 1;
            }
        }
    }
    release_orphaned_mint_quote_reservations().await;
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
