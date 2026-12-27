use super::super::init::is_wallet_initialized;
use super::super::mint_mgmt::get_mints;
use super::super::signals::try_acquire_mint_lock;
use super::super::types::*;
use dioxus::prelude::*;

/// Shared NUT-09 deterministic proof restore for a single CDK wallet instance.
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)` so concurrent
/// mint operations cannot race with counter derivation or NIP-60 publishing.
///
/// Includes a CDK `0.18.8` safeguard for upstream commit `fdae41d22`:
/// snapshots existing non-unspent (`Pending`, `PendingSpent`, `Reserved`) proof
/// states and `used_by_operation` tags before `restore_with_opts()` and restores
/// them afterward so NUT-09 restore never reverts unclaimed outbound sends back
/// to `State::Unspent` or publishes them as spendable NIP-60 proofs.
pub(crate) async fn restore_wallet_proofs_locked(
    wallet: &cdk::Wallet,
    mint_url: &str,
) -> Result<u64, cdk::Error> {
    use cdk::nuts::State;
    use cdk_common::database::WalletDatabase;

    let localstore = super::super::signals::SHARED_LOCALSTORE.peek().clone();
    let preserved_non_unspent: std::collections::HashMap<
        cdk::nuts::PublicKey,
        (State, Option<uuid::Uuid>, String),
    > = if let Some(ref ls) = localstore {
        ls.get_proofs(
            Some(wallet.mint_url.clone()),
            Some(wallet.unit.clone()),
            Some(vec![State::Pending, State::PendingSpent, State::Reserved]),
            None,
        )
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|info| {
            (
                info.y,
                (info.state, info.used_by_operation, info.proof.secret.to_string()),
            )
        })
        .collect()
    } else {
        std::collections::HashMap::new()
    };

    let pre_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();
    let recovered = wallet
        .restore_with_opts(cdk::wallet::NUT13Options::default())
        .await?;

    // CDK 0.18.8 commit `fdae41d22` safeguard: re-apply preserved non-unspent
    // proof states if `restore_with_opts()` overwrote them to `State::Unspent`.
    if let Some(ref ls) = localstore
        && !preserved_non_unspent.is_empty()
    {
        let ys: Vec<cdk::nuts::PublicKey> = preserved_non_unspent.keys().copied().collect();
        if let Ok(current_infos) = ls.get_proofs_by_ys(ys).await {
            let mut restored_infos = Vec::new();
            for mut info in current_infos {
                if info.state == State::Unspent
                    && let Some(&(orig_state, orig_op, _)) = preserved_non_unspent.get(&info.y)
                {
                    info.state = orig_state;
                    info.used_by_operation = orig_op;
                    restored_infos.push(info);
                }
            }
            if !restored_infos.is_empty()
                && let Err(e) = ls.update_proofs(restored_infos, vec![]).await
            {
                log::warn!(
                    "Failed to restore preserved non-unspent proof states after NUT-09 restore on {}: {}",
                    mint_url,
                    e
                );
            }
        }
    }

    let preserved_secrets: std::collections::HashSet<&str> = preserved_non_unspent
        .values()
        .map(|(_, _, sec)| sec.as_str())
        .collect();
    let mut restored_unspent_sats = 0u64;
    if let Ok(post_proofs) = wallet.get_unspent_proofs().await {
        let newly_restored: Vec<ProofData> = post_proofs
            .iter()
            .filter(|p| {
                let sec = p.secret.to_string();
                !pre_secrets.contains(&sec) && !preserved_secrets.contains(sec.as_str())
            })
            .map(super::super::proofs::cdk_proof_to_proof_data)
            .collect();
        restored_unspent_sats = newly_restored
            .iter()
            .map(|p| p.amount)
            .fold(0u64, u64::saturating_add);
        if !newly_restored.is_empty()
            && let Err(e) = super::super::events::publish_orphaned_proofs_event(
                mint_url,
                &newly_restored,
                &wallet.unit.to_string(),
            )
            .await
        {
            log::warn!(
                "Failed to publish NIP-60 token event for seed-restored proofs at {} ({}): {}",
                mint_url,
                wallet.unit,
                e
            );
        }
    }
    let amount = if restored_unspent_sats > 0 {
        restored_unspent_sats
    } else if preserved_non_unspent.is_empty() {
        u64::from(recovered.unspent)
    } else {
        0
    };
    Ok(amount)
}

/// Launch a detached NUT-09 seed recovery scan across all configured mints & units.
///
/// Uses `spawn_forever_catch_unwind` (NOT scope-bound `use_action`/`spawn`) so
/// navigating away from `/cashuwallet` never cancels an in-flight mint restore
/// mid-NIP-60-publish.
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

/// Recover proofs from seed using NUT-09 restore protocol
///
/// Iterates every active wallet in `MULTI_WALLET` (covering all mint units, not
/// only `sat`) plus any configured mint not yet instantiated, and publishes any
/// newly restored proofs to NIP-60 immediately so they survive cross-device reloads.
pub async fn recover_from_seed() -> Result<RecoverySummary, String> {
    use super::super::utils::normalize_mint_url;
    use crate::stores::cashu_cdk_bridge::{self, MULTI_WALLET};
    use std::collections::BTreeMap;

    if !is_wallet_initialized() {
        return Err("Wallet not initialized".to_string());
    }
    log::info!("Starting seed recovery (NUT-09)...");

    let mut wallets_by_mint: BTreeMap<String, Vec<cdk::Wallet>> = BTreeMap::new();
    let repo_opt = MULTI_WALLET.read().clone();
    if let Some(repo) = repo_opt {
        for wallet in repo.get_wallets().await {
            let norm = normalize_mint_url(&wallet.mint_url.to_string());
            wallets_by_mint.entry(norm).or_default().push(wallet);
        }
    }
    for mint_url in get_mints() {
        let norm = normalize_mint_url(&mint_url);
        wallets_by_mint.entry(norm).or_default();
    }

    if wallets_by_mint.is_empty() {
        return Ok(RecoverySummary {
            message: "No mints configured".to_string(),
        });
    }

    let mut total_recovered: u64 = 0;
    let mut mints_checked: usize = 0;
    let mut errors = Vec::new();

    for (mint_url, mut wallets) in wallets_by_mint {
        let _lock_guard = match try_acquire_mint_lock(&mint_url) {
            Some(guard) => guard,
            None => {
                log::warn!("Skipping {} - operation in progress", mint_url);
                continue;
            }
        };
        if wallets.is_empty() {
            match cashu_cdk_bridge::get_wallet(&mint_url).await {
                Ok(w) => wallets.push(w),
                Err(e) => {
                    log::error!("Seed recovery failed to open wallet for {}: {}", mint_url, e);
                    errors.push(format!("{mint_url}: {e}"));
                    continue;
                }
            }
        }
        mints_checked += 1;
        for wallet in wallets {
            match restore_wallet_proofs_locked(&wallet, &mint_url).await {
                Ok(amount) => {
                    if amount > 0 {
                        log::info!(
                            "Recovered {} {} from {}",
                            amount,
                            wallet.unit,
                            mint_url
                        );
                        total_recovered = total_recovered.saturating_add(amount);
                    } else {
                        log::debug!("No proofs to recover from {} ({})", mint_url, wallet.unit);
                    }
                }
                Err(e) => {
                    log::error!(
                        "Seed recovery failed for {} ({}): {}",
                        mint_url,
                        wallet.unit,
                        e
                    );
                    errors.push(format!("{mint_url} ({}): {e}", wallet.unit));
                }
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
/// Summary of seed recovery operation
#[derive(Debug, Clone)]
pub struct RecoverySummary {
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

/// CDK `0.18.8` PR `#2968` workaround: release any `MintQuote` whose
/// `used_by_operation` references a saga ID that is no longer present in
/// `localstore.get_incomplete_sagas()`.
pub(crate) async fn release_orphaned_mint_quote_reservations() {
    use cdk_common::database::WalletDatabase;
    let Some(localstore) = super::super::signals::SHARED_LOCALSTORE.peek().clone() else {
        return;
    };
    let active_sagas: std::collections::HashSet<uuid::Uuid> = match localstore
        .get_incomplete_sagas()
        .await
    {
        Ok(sagas) => sagas.into_iter().map(|s| s.id).collect(),
        Err(e) => {
            log::warn!(
                "release_orphaned_mint_quote_reservations: failed to read incomplete sagas: {}",
                e
            );
            return;
        }
    };
    let quotes = match localstore.get_mint_quotes().await {
        Ok(q) => q,
        Err(e) => {
            log::warn!(
                "release_orphaned_mint_quote_reservations: failed to read mint quotes: {}",
                e
            );
            return;
        }
    };
    let mut released_ops: std::collections::HashSet<uuid::Uuid> = std::collections::HashSet::new();
    for quote in quotes {
        if let Some(ref op_str) = quote.used_by_operation
            && let Ok(op_id) = uuid::Uuid::parse_str(op_str)
            && !active_sagas.contains(&op_id)
            && released_ops.insert(op_id)
        {
            if let Err(e) = localstore.release_mint_quote(&op_id).await {
                log::warn!(
                    "Failed to release orphaned mint quote reservation for op {}: {}",
                    op_id,
                    e
                );
            } else {
                log::info!(
                    "Released orphaned mint quote reservation for completed saga {}",
                    op_id
                );
            }
        }
    }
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
        let mint_norm = super::super::utils::normalize_mint_url(&wallet.mint_url.to_string());
        let Some(_lock_guard) = try_acquire_mint_lock(&mint_norm) else {
            log::debug!(
                "Skipping CDK saga recovery for {} - operation in progress",
                mint_norm
            );
            result.skipped += 1;
            continue;
        };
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

