//! Keyset Migration and Management
//!
//! Handles keyset rotation detection, proof migration, and keyset state tracking.
//! Implements CDK patterns for keyset lifecycle management.
use super::cache::{CachedKeyset, MINT_CACHE};
use super::signals::WALLET_TOKENS;
use super::types::{ProofData, WalletTokensStoreStoreExt};
use super::utils::mint_matches;
use cdk::nuts::Id;
use dioxus::prelude::ReadableExt;
use std::collections::HashMap;
use std::str::FromStr;

/// Fetch all of a wallet's keysets as `KeySetInfo`s.
///
/// cdk 0.18's `Wallet::keysets()` returns full `KeySet`s (keys included,
/// `active: Option<bool>`, keysets whose keys were never persisted are
/// dropped). Several call sites — notably `Token::proofs(&[KeySetInfo])` —
/// still consume plain infos, so centralize the conversion here.
pub(crate) async fn wallet_keyset_infos(
    wallet: &cdk::wallet::Wallet,
) -> Result<Vec<cdk::nuts::KeySetInfo>, cdk::Error> {
    wallet_keyset_infos_with_policy(wallet, cdk_common::wallet::KeysetLoadPolicy::CacheThenNetwork)
        .await
}

pub(crate) async fn wallet_keyset_infos_with_policy(
    wallet: &cdk::wallet::Wallet,
    policy: cdk_common::wallet::KeysetLoadPolicy,
) -> Result<Vec<cdk::nuts::KeySetInfo>, cdk::Error> {
    Ok(wallet
        .keysets(policy)
        .await?
        .into_iter()
        .map(|k| cdk::nuts::KeySetInfo {
            id: k.id,
            unit: k.unit,
            active: k.active.unwrap_or(false),
            input_fee_ppk: k.input_fee_ppk,
            final_expiry: k.final_expiry,
        })
        .collect())
}

/// Extended keyset info with local tracking
#[derive(Debug, Clone)]
pub struct KeysetState {
    /// Keyset ID
    pub id: String,
    /// Whether this keyset is currently active at the mint
    pub active: bool,
    /// Input fee in ppk
    pub input_fee_ppk: u64,
    /// Number of proofs we have from this keyset
    pub proof_count: usize,
    /// Total value of proofs from this keyset
    pub proof_value: u64,
}
/// Result of keyset refresh operation
#[derive(Debug, Clone)]
pub struct KeysetRefreshResult {
    /// Newly detected keysets
    pub new_keysets: Vec<Id>,
    /// Keysets that became inactive (rotated)
    pub rotated_keysets: Vec<Id>,
    /// Keysets that are still active
    pub active_keysets: Vec<Id>,
    /// Total proofs in inactive keysets (should be migrated)
    pub proofs_to_migrate: usize,
    /// Value of proofs in inactive keysets
    pub value_to_migrate: u64,
}
/// Migration result
#[derive(Debug, Clone)]
pub struct KeysetMigrationResult {
    /// Number of proofs migrated
    pub proofs_migrated: usize,
    /// Value migrated in sats
    pub value_migrated: u64,
    /// Fee paid for migration swap
    pub fee_paid: u64,
    /// New keyset ID proofs were migrated to (`None` when no proofs needed migration)
    pub target_keyset: Option<Id>,
}
/// Get cached keysets for a mint
fn get_cached_keysets(mint_url: &str) -> Vec<CachedKeyset> {
    let cache = MINT_CACHE();
    if let Some(entry) = cache.get_mint(mint_url) {
        entry.keysets.values().cloned().collect()
    } else {
        vec![]
    }
}
/// Get active keyset IDs for a mint from local cache
pub fn get_active_keyset_ids(mint_url: &str) -> Vec<String> {
    get_cached_keysets(mint_url)
        .iter()
        .filter(|ks| ks.active)
        .map(|ks| ks.id.clone())
        .collect()
}
/// Get all keyset IDs (active and inactive) for a mint from local cache
pub fn get_all_keyset_ids(mint_url: &str) -> Vec<String> {
    get_cached_keysets(mint_url)
        .iter()
        .map(|ks| ks.id.clone())
        .collect()
}
/// Check if a keyset is active
pub fn is_keyset_active(mint_url: &str, keyset_id: &str) -> bool {
    get_active_keyset_ids(mint_url).contains(&keyset_id.to_string())
}
/// Get proofs grouped by keyset ID
pub fn get_proofs_by_keyset(mint_url: &str) -> HashMap<String, Vec<ProofData>> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut by_keyset: HashMap<String, Vec<ProofData>> = HashMap::new();
    for token in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
        for proof in &token.proofs {
            by_keyset
                .entry(proof.id.clone())
                .or_default()
                .push(proof.clone());
        }
    }
    by_keyset
}
/// Get proofs from inactive keysets that should be migrated
pub fn get_proofs_to_migrate(mint_url: &str) -> Vec<ProofData> {
    let active_keysets = get_active_keyset_ids(mint_url);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
        .flat_map(|t| &t.proofs)
        .filter(|p| !active_keysets.contains(&p.id))
        .cloned()
        .collect()
}
/// Count proofs by keyset active status
pub fn count_proofs_by_status(mint_url: &str) -> (usize, usize, u64, u64) {
    let active_keysets = get_active_keyset_ids(mint_url);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut active_count = 0usize;
    let mut inactive_count = 0usize;
    let mut active_value = 0u64;
    let mut inactive_value = 0u64;
    for token in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
        for proof in &token.proofs {
            if active_keysets.contains(&proof.id) {
                active_count += 1;
                active_value = active_value.saturating_add(proof.amount);
            } else {
                inactive_count += 1;
                inactive_value = inactive_value.saturating_add(proof.amount);
            }
        }
    }
    (active_count, inactive_count, active_value, inactive_value)
}
/// Refresh keysets from mint and detect rotation
///
/// This fetches the latest keyset info from the mint and compares with
/// our local cache to detect any keysets that have been rotated.
pub async fn refresh_keysets(mint_url: &str) -> Result<KeysetRefreshResult, String> {
    use super::cache::CachedKeyset;
    use super::internal::get_or_create_wallet;
    use crate::platform::timestamp::now_secs;
    log::info!("Refreshing keysets for mint: {}", mint_url);
    let old_keysets = get_cached_keysets(mint_url);
    let old_keyset_ids: Vec<String> = old_keysets.iter().map(|k| k.id.clone()).collect();
    let old_active_ids: Vec<String> = old_keysets
        .iter()
        .filter(|k| k.active)
        .map(|k| k.id.clone())
        .collect();
    let wallet = get_or_create_wallet(mint_url).await?;
    let fresh_keysets = wallet_keyset_infos_with_policy(
        &wallet,
        cdk_common::wallet::KeysetLoadPolicy::Refresh,
    )
    .await
    .map_err(|e| format!("Failed to fetch keysets: {}", e))?;
    {
        let now = now_secs();
        let mut cache = MINT_CACHE.write();
        let entry = cache.get_or_create_mint(mint_url);
        for keyset in fresh_keysets.iter() {
            let cached = CachedKeyset {
                id: keyset.id.to_string(),
                unit: keyset.unit.to_string(),
                active: keyset.active,
                input_fee_ppk: keyset.input_fee_ppk,
                cached_at: now,
            };
            entry.keysets.insert(cached.id.clone(), cached);
        }
        entry.version += 1;
    }
    let new_keyset_ids: Vec<String> = fresh_keysets.iter().map(|k| k.id.to_string()).collect();
    let new_active_ids: Vec<String> = fresh_keysets
        .iter()
        .filter(|k| k.active)
        .map(|k| k.id.to_string())
        .collect();
    let new_keysets: Vec<Id> = new_keyset_ids
        .iter()
        .filter(|id| !old_keyset_ids.contains(id))
        .filter_map(|id| Id::from_str(id).ok())
        .collect();
    let rotated_keysets: Vec<Id> = old_active_ids
        .iter()
        .filter(|id| !new_active_ids.contains(id))
        .filter_map(|id| Id::from_str(id).ok())
        .collect();
    let active_keysets: Vec<Id> = new_active_ids
        .iter()
        .filter_map(|id| Id::from_str(id).ok())
        .collect();
    let (_, inactive_count, _, inactive_value) = count_proofs_by_status(mint_url);
    let result = KeysetRefreshResult {
        new_keysets,
        rotated_keysets,
        active_keysets,
        proofs_to_migrate: inactive_count,
        value_to_migrate: inactive_value,
    };
    if !result.rotated_keysets.is_empty() {
        log::warn!(
            "Detected {} rotated keysets with {} proofs ({} sats) to migrate",
            result.rotated_keysets.len(),
            result.proofs_to_migrate,
            result.value_to_migrate
        );
    }
    if !result.new_keysets.is_empty() {
        log::info!("Detected {} new keysets", result.new_keysets.len());
    }
    Ok(result)
}
/// Migrate proofs from inactive keysets to the active keyset
///
/// This swaps all proofs from rotated/inactive keysets to the current active keyset.
/// Should be called after detecting keyset rotation to prevent loss of funds.
pub async fn migrate_inactive_proofs(mint_url: &str) -> Result<KeysetMigrationResult, String> {
    use super::internal::get_or_create_wallet;
    use super::proofs::{cdk_proof_to_proof_data, proof_data_to_cdk_proof, rebuild_proof_event_map};
    use super::signals::try_acquire_mint_lock;
    use super::types::TokenData;
    use super::utils::normalize_mint_url;
    use cdk::amount::SplitTarget;
    use dioxus::prelude::WritableExt;
    let mint_url = normalize_mint_url(mint_url);
    log::info!(
        "Migrating proofs from inactive keysets for mint: {}",
        mint_url
    );
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    let proofs_to_migrate = get_proofs_to_migrate(&mint_url);
    if proofs_to_migrate.is_empty() {
        log::info!("No proofs to migrate");
        return Ok(KeysetMigrationResult {
            proofs_migrated: 0,
            value_migrated: 0,
            fee_paid: 0,
            target_keyset: None,
        });
    }
    let total_value: u64 = proofs_to_migrate
        .iter()
        .map(|p| p.amount)
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let proof_count = proofs_to_migrate.len();
    log::info!(
        "Found {} proofs ({} sats) in inactive keysets to migrate",
        proof_count,
        total_value
    );
    let cdk_proofs: Vec<cdk::nuts::Proof> = proofs_to_migrate
        .iter()
        .filter_map(|p| proof_data_to_cdk_proof(p).ok())
        .collect();
    if cdk_proofs.len() != proof_count {
        log::warn!(
            "Some proofs failed to convert: {} of {}",
            proof_count - cdk_proofs.len(),
            proof_count
        );
    }
    if cdk_proofs.is_empty() {
        return Err("No valid inactive proofs could be parsed for migration".to_string());
    }
    let event_ids_to_delete: Vec<String> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, &mint_url))
            .map(|t| t.event_id.clone())
            .filter(|id| !id.is_empty())
            .collect()
    };
    let wallet = get_or_create_wallet(&mint_url).await?;
    let active_keyset = wallet
        .active_keyset()
        .await
        .map_err(|e| format!("Failed to get active keyset: {}", e))?;
    let pre_secrets: std::collections::HashSet<String> = wallet
        .get_unspent_proofs()
        .await
        .map(|ps| ps.into_iter().map(|p| p.secret.to_string()).collect())
        .unwrap_or_default();
    let swap_result = wallet
        .swap(None, SplitTarget::default(), cdk_proofs, None, true, false)
        .await
        .map_err(|e| format!("Swap failed: {}", e))?;
    // For amount=None swaps, CDK stores all newly minted proofs in its
    // localstore and returns Ok(None). Collect all current unspent proofs for
    // this mint so NIP-60 stays 100% synced and compute the exact output value
    // from newly created proofs.
    let all_unspent_after = wallet
        .get_unspent_proofs()
        .await
        .map_err(|e| format!("Failed to read proofs after migration swap: {}", e))?;
    let migrated_outputs: Vec<cdk::nuts::Proof> = match swap_result {
        Some(proofs) if !proofs.is_empty() => proofs,
        _ => all_unspent_after
            .iter()
            .filter(|p| !pre_secrets.contains(&p.secret.to_string()))
            .cloned()
            .collect(),
    };
    let output_value: u64 = migrated_outputs
        .iter()
        .map(|p| u64::from(p.amount))
        .fold(0u64, |acc, amt| acc.saturating_add(amt));
    let fee_paid = total_value.saturating_sub(output_value);
    let all_proof_data: Vec<ProofData> = all_unspent_after
        .iter()
        .map(cdk_proof_to_proof_data)
        .collect();
    let filtered_del: Vec<String> = event_ids_to_delete
        .iter()
        .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
        .cloned()
        .collect();
    let new_event_id = if !all_proof_data.is_empty() {
        match super::events::publish_token_event(
            &mint_url,
            "sat",
            &all_proof_data,
            filtered_del,
            None,
        )
        .await
        {
            Ok(id) => Some(id),
            Err(e) => {
                log::warn!("Keyset migration NIP-60 publish failed (keeping local): {}", e);
                Some(format!("pending_{}", uuid::Uuid::new_v4()))
            }
        }
    } else {
        None
    };
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.retain(|t| !mint_matches(&t.mint, &mint_url));
        if let Some(ev_id) = new_event_id {
            tokens.push(TokenData {
                event_id: ev_id,
                mint: mint_url.clone(),
                unit: "sat".to_string(),
                proofs: all_proof_data,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
    }
    rebuild_proof_event_map();
    super::signals::update_wallet_balances();
    if !event_ids_to_delete.is_empty() {
        if let Err(e) = super::events::publish_token_deletion(&event_ids_to_delete, "Keyset migration").await {
            log::warn!("Failed to publish NIP-09 deletion for migrated keyset events: {}", e);
        }
    }
    log::info!(
        "Migration complete: {} proofs ({} sats) migrated to keyset {}, fee: {} sats",
        proof_count,
        output_value,
        active_keyset.id,
        fee_paid
    );
    Ok(KeysetMigrationResult {
        proofs_migrated: proof_count,
        value_migrated: output_value,
        fee_paid,
        target_keyset: Some(active_keyset.id),
    })
}
/// Check if migration is recommended for a mint
///
/// Returns true if there are proofs in inactive keysets that should be migrated.
pub fn should_migrate(mint_url: &str) -> bool {
    let (_, inactive_count, _, _) = count_proofs_by_status(mint_url);
    inactive_count > 0
}
/// Get migration recommendation with details
pub fn get_migration_recommendation(mint_url: &str) -> Option<(usize, u64)> {
    let (_, inactive_count, _, inactive_value) = count_proofs_by_status(mint_url);
    if inactive_count > 0 {
        Some((inactive_count, inactive_value))
    } else {
        None
    }
}
/// Get the fee per proof (ppk) for a keyset
pub fn get_keyset_fee_ppk(mint_url: &str, keyset_id: &str) -> Option<u64> {
    get_cached_keysets(mint_url)
        .iter()
        .find(|ks| ks.id == keyset_id)
        .map(|ks| ks.input_fee_ppk)
}
/// Compute the NUT-02 input fee in base units from per-proof `input_fee_ppk` values:
/// `ceil(sum(input_fee_ppk) / 1000)`.
pub fn nut02_fee_from_ppk(ppks: impl IntoIterator<Item = u64>) -> u64 {
    let total_ppk: u64 = ppks.into_iter().fold(0u64, |acc, v| acc.saturating_add(v));
    total_ppk.div_ceil(1000)
}

/// Calculate total fee for a set of proofs per Cashu NUT-02:
/// `ceil(sum(input_fee_ppk) / 1000)`.
pub fn calculate_proofs_fee(mint_url: &str, proofs: &[ProofData]) -> u64 {
    nut02_fee_from_ppk(
        proofs
            .iter()
            .filter_map(|proof| get_keyset_fee_ppk(mint_url, &proof.id)),
    )
}

#[cfg(test)]
mod tests {
    use super::nut02_fee_from_ppk;

    #[test]
    fn nut02_fee_sums_ppk_before_div_ceil() {
        // 10 proofs at 100 ppk each = 1000 ppk -> ceil(1000 / 1000) = 1 sat (NOT 10 sats).
        assert_eq!(nut02_fee_from_ppk([100u64; 10]), 1);
        // 11 proofs at 100 ppk each = 1100 ppk -> ceil(1100 / 1000) = 2 sats.
        assert_eq!(nut02_fee_from_ppk([100u64; 11]), 2);
        // 0 ppk -> 0 sats.
        assert_eq!(nut02_fee_from_ppk([]), 0);
    }
}
