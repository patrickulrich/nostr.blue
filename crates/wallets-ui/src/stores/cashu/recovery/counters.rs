use super::super::engine_client;
use super::super::init::is_wallet_initialized;
use super::super::mint_mgmt::get_mints;
use super::super::proofs::dto_to_proof_data;
use super::super::signals::{try_acquire_mint_lock, COUNTER_BACKUPS};
use super::super::types::*;
use super::super::utils::{mint_matches, normalize_mint_url};
use crate::stores::cashu_cdk_bridge;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, format_cashu_amount, is_auth_unit, normalize_cashu_unit,
    CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, BTreeSet};

/// Localstore extra slot holding per-account mint keyset counter backups.
pub const COUNTER_BACKUPS_EXTRA_SLOT: &str = "counter_backups";

/// Insert or replace a mint's counter backup using normalized URL matching.
pub fn upsert_counter_backup(backups: &mut Vec<CounterBackup>, mut backup: CounterBackup) {
    backup.mint_url = normalize_mint_url(&backup.mint_url);
    if let Some(existing) = backups
        .iter_mut()
        .find(|b| mint_matches(&b.mint_url, &backup.mint_url))
    {
        *existing = backup;
    } else {
        backups.push(backup);
    }
}

/// Find a persisted counter backup for `mint_url` (normalized comparison).
pub fn find_counter_backup<'a>(
    backups: &'a [CounterBackup],
    mint_url: &str,
) -> Option<&'a CounterBackup> {
    backups.iter().find(|b| mint_matches(&b.mint_url, mint_url))
}

/// Persist `COUNTER_BACKUPS` into the active account's Cashu localstore.
pub async fn persist_counter_backups() -> Result<(), String> {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Cashu engine not initialized".to_string());
    }
    let snapshot = COUNTER_BACKUPS.peek().clone();
    engine_client::save_extra_json(COUNTER_BACKUPS_EXTRA_SLOT, &snapshot).await
}

/// Hydrate `COUNTER_BACKUPS` from the active account's Cashu localstore on startup.
pub async fn load_counter_backups() {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        log::debug!("Skipping counter backups load: Cashu engine not initialized");
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    match engine_client::load_extra_json::<Vec<CounterBackup>>(COUNTER_BACKUPS_EXTRA_SLOT).await {
        Ok(Some(backups)) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            if !backups.is_empty() {
                log::info!(
                    "Loaded {} mint counter backup(s) from localstore",
                    backups.len()
                );
                let mut normalized = Vec::with_capacity(backups.len());
                for backup in backups {
                    upsert_counter_backup(&mut normalized, backup);
                }
                *COUNTER_BACKUPS.write() = normalized;
            }
        }
        Ok(None) => {
            log::debug!("No counter backups found in localstore");
        }
        Err(e) => {
            log::warn!("Failed to load counter backups: {}", e);
        }
    }
}

/// Shared NUT-09 deterministic proof restore for a single mint (all units),
/// returning `(restored_sats, restored_by_unit)`.
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn restore_wallet_proofs_locked_detailed(
    mint_url: &str,
) -> Result<(u64, Vec<(String, u64)>), String> {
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
    for (raw_unit, dtos) in restore.restored_by_unit {
        let unit = normalize_cashu_unit(&raw_unit);
        if is_auth_unit(&unit) {
            continue;
        }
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
    let has_any_restored =
        restore.total_unspent_sats > 0 || !restore.unspent_by_unit.is_empty();
    if !restore.errors.is_empty() && !has_any_restored {
        return Err(restore.errors.join("; "));
    }
    Ok((restore.total_unspent_sats, restore.unspent_by_unit))
}

/// Shared NUT-09 deterministic proof restore for a single mint (all units),
/// returning strictly the `"sat"` restored total.
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn restore_wallet_proofs_locked(mint_url: &str) -> Result<u64, String> {
    restore_wallet_proofs_locked_detailed(mint_url)
        .await
        .map(|(sats, _)| sats)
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

    let mut recovered_by_unit_map: BTreeMap<String, u64> = BTreeMap::new();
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
        match restore_wallet_proofs_locked_detailed(&mint_url).await {
            Ok((sats, by_unit)) => {
                if !by_unit.is_empty() {
                    let formatted: Vec<String> = by_unit
                        .iter()
                        .map(|(u, amt)| format_cashu_amount(*amt, u))
                        .collect();
                    log::info!("Recovered {} from {}", formatted.join(", "), mint_url);
                    for (unit, amt) in by_unit {
                        let norm = normalize_cashu_unit(&unit);
                        if !is_auth_unit(&norm) && amt > 0 {
                            let entry = recovered_by_unit_map.entry(norm).or_insert(0);
                            *entry = entry.saturating_add(amt);
                        }
                    }
                } else if sats > 0 {
                    log::info!("Recovered {} sats from {}", sats, mint_url);
                    let entry = recovered_by_unit_map.entry("sat".to_string()).or_insert(0);
                    *entry = entry.saturating_add(sats);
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
    let mut recovered_list: Vec<(String, u64)> = recovered_by_unit_map
        .into_iter()
        .filter(|(_, v)| *v > 0)
        .collect();
    recovered_list.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    if !recovered_list.is_empty() {
        if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
            log::warn!("Failed to sync wallet state after recovery: {}", e);
        }
        super::super::signals::update_wallet_balances();
    }
    let recovered_summary: String = recovered_list
        .iter()
        .map(|(u, amt)| format_cashu_amount(*amt, u))
        .collect::<Vec<_>>()
        .join(", ");
    let message = if errors.is_empty() {
        if !recovered_list.is_empty() {
            format!(
                "Recovered {} from {} mint(s)",
                recovered_summary, mints_checked
            )
        } else {
            format!("Checked {} mint(s) — no proofs to recover", mints_checked)
        }
    } else if !recovered_list.is_empty() {
        format!(
            "Recovered {} from {} mint(s), {} error(s): {}",
            recovered_summary,
            mints_checked,
            errors.len(),
            errors.join("; "),
        )
    } else {
        format!(
            "Checked {} mint(s), {} error(s): {}",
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

pub(crate) async fn release_orphaned_mint_quote_reservations(mint_url: &str) {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return;
    }
    let mint_norm = super::super::utils::normalize_mint_url(mint_url);
    if let Err(e) = engine_client::call_cashu_engine_str(
        CashuWorkerRequest::ReleaseOrphanedMintQuoteReservations {
            mint_url: Some(mint_norm),
        },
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
        release_orphaned_mint_quote_reservations(&mint_norm).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_backup_upsert_normalizes_urls_deduplicates_and_roundtrips_json() {
        let mut backups = Vec::new();
        upsert_counter_backup(
            &mut backups,
            CounterBackup {
                mint_url: "https://MINT.EXAMPLE.COM/".to_string(),
                counters: vec![("009a1f293253e41e".to_string(), 12)],
                created_at: 100,
            },
        );
        upsert_counter_backup(
            &mut backups,
            CounterBackup {
                mint_url: "mint.example.com".to_string(),
                counters: vec![("009a1f293253e41e".to_string(), 42)],
                created_at: 200,
            },
        );
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].mint_url, "https://mint.example.com");
        assert_eq!(backups[0].counters, vec![("009a1f293253e41e".to_string(), 42)]);
        assert_eq!(backups[0].created_at, 200);

        let json = serde_json::to_string(&backups).expect("serialize counter backups");
        let hydrated: Vec<CounterBackup> =
            serde_json::from_str(&json).expect("deserialize counter backups");
        let found = find_counter_backup(&hydrated, "https://MINT.example.com/")
            .expect("find backup across URL spelling");
        assert_eq!(found.counters, vec![("009a1f293253e41e".to_string(), 42)]);
    }
}
