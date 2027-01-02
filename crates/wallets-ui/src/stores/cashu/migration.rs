//! Crash-Safe Legacy Cashu Wallet → Unified BIP-39 Funds Key Conversion
//!
//! Implements the 4-stage migration protocol with zero fund loss:
//! - **Case A (`PromoteMostroOnly`):** Existing Mostro mnemonic, no Cashu wallet yet →
//!   zero-disruption promotion into `funds_mnemonic_{pk}`.
//! - **Case B (`CashuLegacyOnly`):** Existing legacy Cashu wallet, no Mostro mnemonic →
//!   generate/import 12-word BIP-39 phrase and migrate onto a fresh seed-scoped DB.
//! - **Case C (`BothLegacy`):** Existing legacy Cashu wallet AND existing Mostro
//!   mnemonic → adopt the existing Mostro mnemonic as the unified phrase (preserving
//!   active trades & reputation) and migrate Cashu onto `mostro_mnemonic.to_seed("")`.
//!
//! Default proof policy during conversion:
//! - On **0-fee mints** (`estimated_fee == 0`): auto-swap proofs into fresh NUT-13
//!   deterministic outputs under the new 12-word phrase at zero cost.
//! - On **fee-charging mints**: default to **zero-fee roll-on-spend carryover**
//!   (existing bearer proofs move intact into the new seed-scoped DB & NIP-60, all
//!   future mints/receives/change derive from the new phrase, `legacy_cashu_seeds`
//!   remains archived, and `UNSWEPT_LEGACY_SECRETS` tracks remaining legacy-seed
//!   sats with an optional per-mint **"Sweep now (X sats fee)"** action).

use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostr::types::url::Url;

use super::init::publish_wallet_snapshot_event;
use super::internal::{
    cached_wallet_seed, clear_seed_cache, ensure_mint_in_engine, init_multi_mint_wallet,
    inject_nip60_proofs_to_cdk, remember_wallet_seed,
};
use super::keyset::{fetch_mint_keysets, nut02_fee_from_ppk};
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, is_auth_unit, normalize_cashu_unit, CashuKeysetInfoDto,
};
use super::mint_backup::publish_mint_backup;
use super::nutzap::{publish_nutzap_info, NutzapMint};
use super::nutzap_signals::{MY_NUTZAP_INFO, NUTZAP_ENABLED};
use super::recovery::{
    mint_all_pending_quotes, recover_cdk_sagas, sync_orphaned_cdk_proofs_to_nostr,
};
use super::signals::{
    clear_shared_localstore, IN_FLIGHT_MELT_REQUESTS, PENDING_MINT_QUOTES, WALLET_STATE,
    WALLET_TOKENS,
};
use super::swap::{swap_refresh_unit, SwapResult};
use super::types::{
    PendingMintQuotesStoreStoreExt, ProofData, TokenData, WalletState, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::onboarding::{
    self, ConversionStage, CONVERSION_STAGE, FUNDS_SCHEMA_V2, FUNDS_SCHEMA_VERSION,
    UNSWEPT_LEGACY_SECRETS,
};
use crate::stores::{auth_store, cashu_cdk_bridge};

/// Legacy wallet state detected for the signed-in account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyWalletCase {
    /// Existing Mostro mnemonic, no Cashu wallet yet → zero-disruption promotion.
    PromoteMostroOnly,
    /// Existing legacy Cashu wallet, no Mostro mnemonic.
    CashuLegacyOnly,
    /// Existing legacy Cashu wallet AND existing Mostro mnemonic.
    BothLegacy,
}

/// Per-mint NUT-02 sweep fee estimate for legacy-seed proofs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MintSweepEstimate {
    pub mint_url: String,
    pub proof_count: usize,
    pub balance_sats: u64,
    /// Estimated swap fee in sats, or `None` when keyset fee metadata is unavailable.
    pub estimated_fee_sats: Option<u64>,
    /// True only when fee metadata was resolved and the swap fee is verified to be 0.
    pub is_zero_fee: bool,
}

/// Summary returned after completing legacy wallet conversion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversionReport {
    pub old_balance_sats: u64,
    pub new_balance_sats: u64,
    pub total_swap_fees_sats: u64,
    pub auto_swapped_mints: Vec<String>,
    pub swept_mints: Vec<String>,
    pub carried_over_mints: Vec<String>,
    pub carried_over_sats: u64,
}

/// Detect whether the active account has a legacy wallet eligible for unified
/// BIP-39 Funds Key conversion.
pub fn detect_legacy_conversion_case() -> Option<LegacyWalletCase> {
    if !auth_store::is_authenticated() {
        return None;
    }
    let stage = *CONVERSION_STAGE.peek();
    let schema = *FUNDS_SCHEMA_VERSION.peek();
    let unified_mnemonic = onboarding::load_funds_mnemonic();
    let has_unified = unified_mnemonic.is_some();
    #[cfg(feature = "mostro")]
    let has_mostro = crate::lifecycle::mostro_key_sync_port()
        .is_some_and(|p| p.has_dedicated_mostro_mnemonic());
    #[cfg(not(feature = "mostro"))]
    let has_mostro = false;
    let has_cashu = WALLET_STATE
        .peek()
        .as_ref()
        .is_some_and(|w| w.initialized);

    // Compare the active `kind:17375` Cashu seed against the unified BIP-39
    // Funds Recovery Phrase (`D3`) so upgrading `FUNDS_SCHEMA_V2 -> V3` or
    // initializing a 24-word Scruple phrase never hides an unconverted Cashu wallet.
    let cashu_matches_unified = match (
        cached_wallet_seed(),
        unified_mnemonic
            .as_deref()
            .and_then(|m| onboarding::derive_cashu_nut13_seed(m).ok()),
    ) {
        (Some(active_seed), Some(unified_seed)) => *active_seed == unified_seed,
        _ => schema >= FUNDS_SCHEMA_V2 && has_unified,
    };

    // If a prior conversion completed AND either no Cashu wallet exists or its
    // active seed still matches the current unified phrase, conversion is complete.
    // When the unified phrase was later upgraded (e.g., 12-word V2 -> 24-word V3),
    // `cashu_matches_unified` is `false` so the user can convert onto the new phrase.
    if stage == ConversionStage::Completed && (!has_cashu || cashu_matches_unified) {
        return None;
    }

    // Already on schema v2/v3 with a unified phrase matching the active Cashu seed.
    if schema >= FUNDS_SCHEMA_V2
        && has_unified
        && (!has_cashu || cashu_matches_unified)
        && stage == ConversionStage::None
    {
        return None;
    }

    match (has_cashu, has_mostro, has_unified) {
        (false, true, false) => Some(LegacyWalletCase::PromoteMostroOnly),
        (true, false, _) => Some(LegacyWalletCase::CashuLegacyOnly),
        (true, true, _) => Some(LegacyWalletCase::BothLegacy),
        _ => None,
    }
}

/// Case A: zero-disruption promotion of an existing Mostro mnemonic into the
/// unified `funds_mnemonic_{pk}` slot (no Cashu proofs exist yet).
pub async fn promote_mostro_mnemonic_to_funds_key() -> Result<(), String> {
    #[cfg(feature = "mostro")]
    {
        let existing = crate::lifecycle::mostro_key_sync_port().and_then(|p| p.stored_mnemonic())
            .ok_or("No existing Mostro recovery phrase found to promote")?;
        onboarding::store_funds_mnemonic(&existing)?;
        crate::platform::secure_storage::flush_web_vault()
            .await
            .map_err(|e| format!("Failed to commit funds recovery phrase to web vault: {e}"))?;
        onboarding::set_funds_schema_version(onboarding::schema_version_for_phrase(&existing));
        onboarding::set_conversion_stage(ConversionStage::Completed);
        let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
        Ok(())
    }
    #[cfg(not(feature = "mostro"))]
    {
        Err("Mostro P2P feature is disabled in this build".to_string())
    }
}

fn normalize_migration_unit(unit: &str) -> String {
    normalize_cashu_unit(unit)
}

/// Pure grouping of spendable proofs by `(normalized_mint_url, normalized_unit)`
/// so multi-unit wallets (e.g. `sat` + `usd`) never mix units in fee estimates,
/// swaps, or balance-invariant checks. Excludes NUT-22 `"auth"` proofs.
fn group_spendable_proofs_by_mint_unit(
    tokens: &[TokenData],
) -> HashMap<(String, String), Vec<ProofData>> {
    let mut by_mint_unit: HashMap<(String, String), Vec<ProofData>> = HashMap::new();
    for token in tokens {
        let mint = normalize_mint_url(&token.mint);
        let unit = normalize_migration_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        for proof in &token.proofs {
            if proof.state.is_spendable() {
                by_mint_unit
                    .entry((mint.clone(), unit.clone()))
                    .or_default()
                    .push(proof.clone());
            }
        }
    }
    by_mint_unit
}

/// Sum spendable satoshi balance strictly from `"sat"` partitions.
fn sat_balance_from_partitions(by_mint_unit: &HashMap<(String, String), Vec<ProofData>>) -> u64 {
    by_mint_unit
        .iter()
        .filter(|((_, unit), _)| unit.eq_ignore_ascii_case("sat"))
        .flat_map(|(_, ps)| ps.iter())
        .map(|p| p.amount)
        .fold(0u64, |acc, v| acc.saturating_add(v))
}

/// Verify `post_total == pre_total - fee` independently for every `(mint_url, unit)`
/// partition so non-sat proofs never corrupt the satoshi balance invariant.
fn verify_migration_balance_invariants(
    pre_by_mint_unit: &HashMap<(String, String), Vec<ProofData>>,
    post_by_mint_unit: &HashMap<(String, String), Vec<ProofData>>,
    fees_by_mint_unit: &HashMap<(String, String), u64>,
) -> Result<(), String> {
    let mut keys: Vec<&(String, String)> = pre_by_mint_unit
        .keys()
        .chain(post_by_mint_unit.keys())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    keys.sort_compact_by(Ord::cmp);
    for key in keys {
        let pre_total: u64 = pre_by_mint_unit
            .get(key)
            .map(|ps| ps.iter().map(|p| p.amount).fold(0u64, u64::saturating_add))
            .unwrap_or(0);
        let post_total: u64 = post_by_mint_unit
            .get(key)
            .map(|ps| ps.iter().map(|p| p.amount).fold(0u64, u64::saturating_add))
            .unwrap_or(0);
        let fee = fees_by_mint_unit.get(key).copied().unwrap_or(0);
        let expected = pre_total.saturating_sub(fee);
        if post_total != expected {
            return Err(format!(
                "Balance invariant mismatch after local migration for {} ({}) (expected {}, observed {}). Your legacy database remains untouched.",
                key.0, key.1, expected, post_total
            ));
        }
    }
    Ok(())
}

/// Group all currently spendable proofs in `WALLET_TOKENS` by `(normalized_mint_url, normalized_unit)`.
fn spendable_proofs_by_mint_unit() -> HashMap<(String, String), Vec<ProofData>> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    group_spendable_proofs_by_mint_unit(&tokens)
}

/// Pure NUT-02 fee computation from a known set of keyset infos.
///
/// Returns `None` if any proof references a keyset whose fee metadata is missing,
/// so unreachable or unknown-fee mints are never misclassified as zero-fee.
fn compute_fee_from_keysets(
    proofs: &[ProofData],
    keysets: &[CashuKeysetInfoDto],
) -> Option<u64> {
    if proofs.is_empty() {
        return Some(0);
    }
    let fee_by_id: HashMap<String, u64> = keysets
        .iter()
        .map(|ks| (ks.id.clone(), ks.input_fee_ppk))
        .collect();
    let mut ppks = Vec::with_capacity(proofs.len());
    for proof in proofs {
        ppks.push(*fee_by_id.get(&proof.id)?);
    }
    Some(nut02_fee_from_ppk(ppks))
}

/// Compute NUT-02 exact swap fee (`ceil(sum(input_fee_ppk) / 1000)`) for a
/// specific mint's proof slice, consulting live keysets first and falling back
/// to cached keysets (`cache_only = true`).
async fn compute_mint_swap_fee(mint_url: &str, proofs: &[ProofData]) -> Option<u64> {
    if proofs.is_empty() {
        return Some(0);
    }
    ensure_mint_in_engine(mint_url).await.ok()?;
    let keysets = match fetch_mint_keysets(mint_url, false, false).await {
        Ok(ks) => ks,
        Err(_) => fetch_mint_keysets(mint_url, false, true).await.ok()?,
    };
    compute_fee_from_keysets(proofs, &keysets)
}

/// Estimate per-mint swap fees for all spendable proofs prior to conversion.
pub async fn estimate_legacy_sweep_fees() -> Vec<MintSweepEstimate> {
    let by_mint_unit = spendable_proofs_by_mint_unit();
    let mut mint_units: HashMap<String, Vec<(String, Vec<ProofData>)>> = HashMap::new();
    for ((mint_url, unit), proofs) in by_mint_unit {
        mint_units.entry(mint_url).or_default().push((unit, proofs));
    }
    let mut estimates = Vec::with_capacity(mint_units.len());
    for (mint_url, unit_groups) in mint_units {
        let mut proof_count = 0usize;
        let mut balance_sats = 0u64;
        let mut sat_fee: Option<u64> = Some(0);
        let mut all_units_zero_fee = true;
        for (unit, proofs) in unit_groups {
            proof_count += proofs.len();
            let fee_opt = compute_mint_swap_fee(&mint_url, &proofs).await;
            if fee_opt != Some(0) {
                all_units_zero_fee = false;
            }
            if unit.eq_ignore_ascii_case("sat") {
                balance_sats = balance_sats.saturating_add(
                    proofs
                        .iter()
                        .map(|p| p.amount)
                        .fold(0u64, |acc, v| acc.saturating_add(v)),
                );
                sat_fee = match (sat_fee, fee_opt) {
                    (Some(a), Some(b)) => Some(a.saturating_add(b)),
                    _ => None,
                };
            }
        }
        let estimated_fee_sats = if balance_sats > 0 {
            sat_fee
        } else if all_units_zero_fee {
            Some(0)
        } else {
            None
        };
        estimates.push(MintSweepEstimate {
            mint_url,
            proof_count,
            balance_sats,
            estimated_fee_sats,
            is_zero_fee: all_units_zero_fee,
        });
    }
    estimates.sort_compact_by(|a, b| a.mint_url.cmp(&b.mint_url));
    estimates
}

/// Return `(unswept_proof_count, unswept_sats)` for proofs carried over from a
/// legacy seed that are still live in `WALLET_TOKENS`.
///
/// Pure read-only calculation — safe to invoke inside a Dioxus `use_memo`
/// without triggering signal writes or storage I/O during render. Call
/// [`prune_unswept_legacy_secrets_from_wallet`] from post-sync/post-spend hooks.
pub fn unswept_legacy_stats() -> (usize, u64) {
    let tracked = UNSWEPT_LEGACY_SECRETS.read().clone();
    if tracked.is_empty() {
        return (0, 0);
    }
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut count = 0usize;
    let mut total_sats = 0u64;
    for token in tokens.iter() {
        let is_sat = token.unit.eq_ignore_ascii_case("sat");
        for proof in &token.proofs {
            if proof.state.is_spendable() && tracked.contains(&proof.secret) {
                count += 1;
                if is_sat {
                    total_sats = total_sats.saturating_add(proof.amount);
                }
            }
        }
    }
    (count, total_sats)
}

/// Return per-unit totals for remaining unswept legacy-seed proofs, sorted by
/// [`cashu_unit_sort_key`] and excluding NUT-22 `"auth"`.
pub fn unswept_legacy_totals_by_unit() -> Vec<(String, u64)> {
    let tracked = UNSWEPT_LEGACY_SECRETS.read().clone();
    if tracked.is_empty() {
        return Vec::new();
    }
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut by_unit: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for token in tokens.iter() {
        let unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        for proof in &token.proofs {
            if proof.state.is_spendable() && tracked.contains(&proof.secret) {
                let entry = by_unit.entry(unit.clone()).or_insert(0);
                *entry = entry.saturating_add(proof.amount);
            }
        }
    }
    let mut out: Vec<(String, u64)> = by_unit.into_iter().filter(|(_, v)| *v > 0).collect();
    out.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Prune any spent or swept secrets from `UNSWEPT_LEGACY_SECRETS` against the
/// current spendable proofs in `WALLET_TOKENS`. Must be called outside render /
/// `use_memo` (e.g., after `sync_wallet_state`).
pub fn prune_unswept_legacy_secrets_from_wallet() {
    if UNSWEPT_LEGACY_SECRETS.peek().is_empty() {
        return;
    }
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    let live_secrets: HashSet<String> = tokens
        .iter()
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state.is_spendable())
        .map(|p| p.secret.clone())
        .collect();
    drop(tokens);
    onboarding::prune_unswept_legacy_secrets(&live_secrets);
}

/// Estimate per-mint sweep fees strictly for remaining unswept legacy-seed proofs
/// (used by Wallet Health's "Sweep now (X sats fee)" panel).
pub async fn estimate_unswept_mint_fees() -> Vec<MintSweepEstimate> {
    let tracked = UNSWEPT_LEGACY_SECRETS.peek().clone();
    if tracked.is_empty() {
        return Vec::new();
    }
    let by_mint_unit = spendable_proofs_by_mint_unit();
    let mut mint_units: HashMap<String, Vec<(String, Vec<ProofData>)>> = HashMap::new();
    for ((mint_url, unit), proofs) in by_mint_unit {
        let legacy_proofs: Vec<ProofData> = proofs
            .into_iter()
            .filter(|p| tracked.contains(&p.secret))
            .collect();
        if !legacy_proofs.is_empty() {
            mint_units
                .entry(mint_url)
                .or_default()
                .push((unit, legacy_proofs));
        }
    }
    let mut estimates = Vec::with_capacity(mint_units.len());
    for (mint_url, unit_groups) in mint_units {
        let mut proof_count = 0usize;
        let mut balance_sats = 0u64;
        let mut sat_fee: Option<u64> = Some(0);
        let mut all_units_zero_fee = true;
        for (unit, legacy_proofs) in unit_groups {
            proof_count += legacy_proofs.len();
            let fee_opt = compute_mint_swap_fee(&mint_url, &legacy_proofs).await;
            if fee_opt != Some(0) {
                all_units_zero_fee = false;
            }
            if unit.eq_ignore_ascii_case("sat") {
                balance_sats = balance_sats.saturating_add(
                    legacy_proofs
                        .iter()
                        .map(|p| p.amount)
                        .fold(0u64, |acc, v| acc.saturating_add(v)),
                );
                sat_fee = match (sat_fee, fee_opt) {
                    (Some(a), Some(b)) => Some(a.saturating_add(b)),
                    _ => None,
                };
            }
        }
        let estimated_fee_sats = if balance_sats > 0 {
            sat_fee
        } else if all_units_zero_fee {
            Some(0)
        } else {
            None
        };
        estimates.push(MintSweepEstimate {
            mint_url,
            proof_count,
            balance_sats,
            estimated_fee_sats,
            is_zero_fee: all_units_zero_fee,
        });
    }
    estimates.sort_compact_by(|a, b| a.mint_url.cmp(&b.mint_url));
    estimates
}

/// Trigger an on-demand per-mint sweep of legacy-seed proofs onto the active
/// unified BIP-39 seed via `swap_refresh_unit`, clearing swept secrets from the
/// unswept ledger strictly per successfully swapped `(mint_url, unit)`.
pub async fn sweep_legacy_mint_now(mint_url: &str) -> Result<SwapResult, String> {
    let normalized = normalize_mint_url(mint_url);
    let mut unit_groups: Vec<(String, Vec<ProofData>)> = spendable_proofs_by_mint_unit()
        .into_iter()
        .filter_map(|((m, u), ps)| (m == normalized && !ps.is_empty()).then_some((u, ps)))
        .collect();
    if unit_groups.is_empty() {
        return Err("No spendable proofs found for this mint".to_string());
    }
    unit_groups.sort_compact_by(|a, b| a.0.cmp(&b.0));

    let mut sat_result: Option<SwapResult> = None;
    let mut fallback_result: Option<SwapResult> = None;
    for (unit, proofs) in unit_groups {
        let pre_secrets: HashSet<String> = proofs.into_iter().map(|p| p.secret).collect();
        let res = swap_refresh_unit(&normalized, &unit).await?;
        let mut remaining = UNSWEPT_LEGACY_SECRETS.peek().clone();
        for s in &pre_secrets {
            remaining.remove(s);
        }
        onboarding::set_unswept_legacy_secrets(remaining);
        if unit.eq_ignore_ascii_case("sat") {
            sat_result = Some(res);
        } else if fallback_result.is_none() {
            fallback_result = Some(res);
        }
    }
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    Ok(sat_result
        .or(fallback_result)
        .unwrap_or(SwapResult {
            output_amount: 0,
            fee_paid: 0,
        }))
}

/// Resolve the authoritative BIP-39 phrase and effective starting stage for
/// legacy Cashu wallet conversion (`P0-10`).
///
/// - For an interrupted in-progress conversion (`Archived`, `LocalMigrated`, or
///   `NostrUpdated`), **strictly enforces** the Stage-1 vaulted phrase stored in
///   secure storage: fails closed if missing or if a caller supplies a
///   mismatched phrase, preventing random mnemonic generation from desyncing
///   `kind:17375`/`kind:10019` from the vaulted Funding Key.
/// - For `ConversionStage::Completed` (e.g., a later V2→V3 Funding Key upgrade),
///   treats the effective starting stage as `ConversionStage::None` so Stages
///   1–4 all run cleanly.
fn resolve_conversion_phrase(
    current_stage: ConversionStage,
    caller_phrase: &str,
    vaulted_phrase: Option<&str>,
) -> Result<(crate::utils::zeroize_string::ZeroizeString, ConversionStage), String> {
    match current_stage {
        ConversionStage::None | ConversionStage::Completed => {
            let valid = onboarding::validate_funds_mnemonic(caller_phrase)?;
            Ok((valid, ConversionStage::None))
        }
        ConversionStage::Archived
        | ConversionStage::LocalMigrated
        | ConversionStage::NostrUpdated => {
            let raw_vaulted = vaulted_phrase.ok_or_else(|| {
                "Cannot resume interrupted wallet conversion: Stage-1 vaulted recovery phrase is missing from secure storage."
                    .to_string()
            })?;
            let valid_vaulted = onboarding::validate_funds_mnemonic(raw_vaulted)?;
            if !caller_phrase.trim().is_empty() {
                let valid_caller = onboarding::validate_funds_mnemonic(caller_phrase)?;
                if valid_caller != valid_vaulted {
                    return Err(
                        "Cannot resume interrupted wallet conversion with a different recovery phrase. Resuming must use the Stage-1 vaulted recovery phrase."
                            .to_string(),
                    );
                }
            }
            Ok((valid_vaulted, current_stage))
        }
    }
}

/// Resume an interrupted legacy Cashu wallet conversion (`Archived`,
/// `LocalMigrated`, or `NostrUpdated`) strictly using the Stage-1 vaulted
/// recovery phrase from secure storage.
pub async fn resume_legacy_wallet_conversion(
    opt_in_fee_mints: Vec<String>,
) -> Result<ConversionReport, String> {
    let stage = *CONVERSION_STAGE.peek();
    if !matches!(
        stage,
        ConversionStage::Archived | ConversionStage::LocalMigrated | ConversionStage::NostrUpdated
    ) {
        return Err("No interrupted wallet conversion is in progress to resume.".to_string());
    }
    run_legacy_wallet_conversion("", opt_in_fee_mints).await
}

/// Run the 4-stage crash-safe conversion from a legacy Cashu wallet onto the
/// unified 12/24-word BIP-39 `funds_mnemonic`.
///
/// - `opt_in_fee_mints`: mint URLs where the user explicitly opted to pay the
///   NUT-02 swap fee now. Zero-fee mints are always auto-swapped; all other
///   fee-charging mints carry over at zero fee (roll-on-spend).
pub async fn run_legacy_wallet_conversion(
    funds_mnemonic: &str,
    opt_in_fee_mints: Vec<String>,
) -> Result<ConversionReport, String> {
    let initial_stage = *CONVERSION_STAGE.peek();
    let vaulted_phrase = if matches!(
        initial_stage,
        ConversionStage::Archived | ConversionStage::LocalMigrated | ConversionStage::NostrUpdated
    ) {
        onboarding::try_load_funds_mnemonic()?
    } else {
        None
    };
    let (valid_phrase, effective_stage) = resolve_conversion_phrase(
        initial_stage,
        funds_mnemonic,
        vaulted_phrase.as_deref(),
    )?;
    let new_seed = onboarding::derive_cashu_nut13_seed(&valid_phrase)?;
    let new_p2pk_privkey = onboarding::derive_cashu_p2pk_privkey_hex(&valid_phrase)?;
    let new_seed_hex: String = new_seed.iter().map(|b| format!("{b:02x}")).collect();

    let opt_in_norm: HashSet<String> = opt_in_fee_mints
        .iter()
        .map(|u| normalize_mint_url(u))
        .collect();

    // ── Stage 0: Pre-Flight Safety Gate ────────────────────────────────────
    let _ = recover_cdk_sagas().await;
    let _ = mint_all_pending_quotes().await;
    let pending_nz_ids: Vec<String> = super::nutzap_signals::PENDING_NUTZAPS
        .peek()
        .iter()
        .filter(|nz| matches!(nz.status, super::nutzap::NutzapStatus::Pending))
        .map(|nz| nz.event_id.clone())
        .collect();
    for event_id in pending_nz_ids {
        let _ = super::nutzap::redeem_nutzap(&event_id).await;
    }

    if !IN_FLIGHT_MELT_REQUESTS.peek().is_empty() {
        return Err(
            "An in-flight Lightning withdrawal (melt) is still pending. Please wait for it to settle before converting."
                .to_string(),
        );
    }
    let has_pending_quotes = !PENDING_MINT_QUOTES.resolve().data().peek().is_empty();
    if has_pending_quotes {
        return Err(
            "Unsettled Lightning mint quotes are still pending. Please settle or clear them before converting."
                .to_string(),
        );
    }

    // Fail closed: every unspent CDK proof MUST be durably backed up to NIP-60
    // kind 7375 before touching or switching any local database.
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err(
            "Cashu engine is not ready. Wait for wallet initialization before converting."
                .to_string(),
        );
    }
    let orphan_sync = sync_orphaned_cdk_proofs_to_nostr()
        .await
        .map_err(|e| format!("Cannot start wallet conversion until local proofs sync to Nostr: {e}"))?;
    if !orphan_sync.errors.is_empty() {
        return Err(format!(
            "Cannot start wallet conversion: failed to back up orphaned local proofs to Nostr ({}). Please retry when online.",
            orphan_sync.errors.join("; ")
        ));
    }

    let wallet_snapshot = WALLET_STATE
        .peek()
        .clone()
        .ok_or("Cashu wallet is not initialized")?;
    let mints = wallet_snapshot.mints.clone();
    if mints.is_empty() {
        return Err("Wallet has no configured mints".to_string());
    }

    let pre_by_mint_unit = spendable_proofs_by_mint_unit();
    let old_balance_sats = sat_balance_from_partitions(&pre_by_mint_unit);

    // ── Stage 1: Archive Legacy Keys First (Never Overwrite Before Archival) ─
    if effective_stage == ConversionStage::None {
        let old_privkey = wallet_snapshot.privkey.clone();
        let old_seed_hex = cached_wallet_seed()
            .map(|s| s.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let old_privkey_to_archive = old_privkey
            .as_deref()
            .filter(|pk| !pk.eq_ignore_ascii_case(&new_p2pk_privkey));
        let old_seed_to_archive = old_seed_hex
            .as_deref()
            .filter(|seed| !seed.eq_ignore_ascii_case(&new_seed_hex));
        onboarding::archive_legacy_cashu_keys(old_privkey_to_archive, old_seed_to_archive)?;
        onboarding::store_funds_mnemonic(&valid_phrase)?;
        crate::platform::secure_storage::flush_web_vault()
            .await
            .map_err(|e| format!("Failed to commit archived keys & recovery phrase to web vault: {e}"))?;
        onboarding::set_funds_schema_version(onboarding::schema_version_for_phrase(&valid_phrase));
        // Publish encrypted UserPrefsBlob containing archived keys + new phrase BEFORE
        // advancing CONVERSION_STAGE to Archived so a failed relay backup is retried on resume.
        crate::lifecycle::run_prefs_publish_now_hook()
            .await
            .map_err(|e| format!("Failed to back up archived keys & recovery phrase: {e}"))?;
        onboarding::set_conversion_stage(ConversionStage::Archived);
    }

    // ── Stage 2: Side-by-Side Seed-Scoped DB Re-Key & Swap / Roll-on-Spend ─
    let mut report = ConversionReport {
        old_balance_sats,
        ..Default::default()
    };
    let stage = *CONVERSION_STAGE.peek();
    if matches!(stage, ConversionStage::None | ConversionStage::Archived) {
        // Tear down old DB handle (leaving the old DB file/IndexedDB untouched for rollback!)
        // and open the brand-new seed-scoped DB where NUT-13 counters start at 0.
        clear_seed_cache();
        clear_shared_localstore();
        onboarding::set_funds_schema_version(onboarding::schema_version_for_phrase(&valid_phrase));
        remember_wallet_seed(&new_seed);

        let mint_urls: Vec<Url> = mints
            .iter()
            .filter_map(|m| Url::parse(m).ok())
            .collect();
        init_multi_mint_wallet(&mint_urls).await?;
        inject_nip60_proofs_to_cdk().await?;

        let mut unswept_secrets: HashSet<String> = HashSet::new();
        let mut fees_by_mint_unit: HashMap<(String, String), u64> = HashMap::new();
        let mut sorted_partitions: Vec<(&(String, String), &Vec<ProofData>)> =
            pre_by_mint_unit.iter().collect();
        sorted_partitions.sort_compact_by(|a, b| a.0.cmp(b.0));

        for ((mint_url, unit), proofs) in sorted_partitions {
            if proofs.is_empty() {
                continue;
            }
            let is_sat = unit.eq_ignore_ascii_case("sat");
            let fee_opt = compute_mint_swap_fee(mint_url, proofs).await;
            let is_known_zero_fee = fee_opt == Some(0);
            let should_swap = is_known_zero_fee
                || opt_in_norm
                    .iter()
                    .any(|wanted| mint_matches(wanted, mint_url));
            if should_swap {
                match swap_refresh_unit(mint_url, unit).await {
                    Ok(swap_res) => {
                        fees_by_mint_unit
                            .insert((mint_url.clone(), unit.clone()), swap_res.fee_paid);
                        if is_sat {
                            report.total_swap_fees_sats = report
                                .total_swap_fees_sats
                                .saturating_add(swap_res.fee_paid);
                        }
                        if is_known_zero_fee {
                            if !report.auto_swapped_mints.contains(mint_url) {
                                report.auto_swapped_mints.push(mint_url.clone());
                            }
                        } else if !report.swept_mints.contains(mint_url) {
                            report.swept_mints.push(mint_url.clone());
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Swap during conversion failed for {mint_url} ({unit}) ({e}); falling back to zero-fee carryover"
                        );
                        if !report.carried_over_mints.contains(mint_url) {
                            report.carried_over_mints.push(mint_url.clone());
                        }
                        for p in proofs {
                            unswept_secrets.insert(p.secret.clone());
                            if is_sat {
                                report.carried_over_sats =
                                    report.carried_over_sats.saturating_add(p.amount);
                            }
                        }
                    }
                }
            } else {
                // Zero-fee roll-on-spend carryover on fee-charging mints.
                if !report.carried_over_mints.contains(mint_url) {
                    report.carried_over_mints.push(mint_url.clone());
                }
                for p in proofs {
                    unswept_secrets.insert(p.secret.clone());
                    if is_sat {
                        report.carried_over_sats =
                            report.carried_over_sats.saturating_add(p.amount);
                    }
                }
            }
        }
        onboarding::set_unswept_legacy_secrets(unswept_secrets);

        // Balance invariant check strictly per `(mint_url, unit)` partition so
        // non-sat units are verified independently without polluting sat totals.
        let post_by_mint_unit = spendable_proofs_by_mint_unit();
        verify_migration_balance_invariants(
            &pre_by_mint_unit,
            &post_by_mint_unit,
            &fees_by_mint_unit,
        )?;
        report.new_balance_sats = sat_balance_from_partitions(&post_by_mint_unit);
        onboarding::set_conversion_stage(ConversionStage::LocalMigrated);
    } else {
        report.new_balance_sats = sat_balance_from_partitions(&spendable_proofs_by_mint_unit());
    }

    // ── Stage 3: Ordered Atomic Nostr Event Cutover ────────────────────────
    let stage = *CONVERSION_STAGE.peek();
    if matches!(
        stage,
        ConversionStage::None | ConversionStage::Archived | ConversionStage::LocalMigrated
    ) {
        // 3a. Publish updated NIP-60 kind 17375 with new seed + new derived P2PK privkey.
        publish_wallet_snapshot_event(&new_p2pk_privkey, &new_seed_hex, &mints).await?;
        *WALLET_STATE.write() = Some(WalletState {
            privkey: Some(new_p2pk_privkey),
            mints: mints.clone(),
            initialized: true,
        });

        // 3b. If NIP-61 nutzap receiving (kind 10019) is enabled, republish with new P2PK pubkey.
        if *NUTZAP_ENABLED.peek() {
            let existing_info = MY_NUTZAP_INFO.peek().clone();
            if let Some(existing_info) = existing_info {
                let nz_mints: Vec<NutzapMint> = existing_info.mints;
                let nz_relays: Vec<String> = existing_info.relays;
                if let Err(e) = publish_nutzap_info(nz_mints, nz_relays).await {
                    log::warn!("Conversion: failed to republish kind 10019 nutzap info: {e}");
                }
            }
        }

        // 3c. Republish NUT-27 kind 30078 (`d = "mint-list"`) under direct v2 BIP-39 seed.
        if let Err(e) = publish_mint_backup().await {
            log::warn!("Conversion: failed to republish NUT-27 mint backup: {e}");
        }

        onboarding::set_conversion_stage(ConversionStage::NostrUpdated);
    }

    // ── Stage 4: Finalize & Sync ───────────────────────────────────────────
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    super::proof_recovery::recalculate_balance();
    onboarding::set_conversion_stage(ConversionStage::Completed);
    let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_invariant_math_matches_nut02_fees() {
        let old_balance = 10_000u64;
        let fee = nut02_fee_from_ppk([100u64; 10]); // 1 sat
        assert_eq!(fee, 1);
        assert_eq!(old_balance.saturating_sub(fee), 9_999);
    }

    #[test]
    fn compute_fee_from_keysets_returns_none_when_keyset_missing() {
        let proof = ProofData {
            id: "00deadbeef000001".to_string(),
            amount: 100,
            secret: "s1".to_string(),
            c: "c1".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: super::super::types::ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
        };
        assert_eq!(compute_fee_from_keysets(std::slice::from_ref(&proof), &[]), None);

        let ks_zero = CashuKeysetInfoDto {
            id: "00deadbeef000001".to_string(),
            unit: "sat".to_string(),
            active: true,
            input_fee_ppk: 0,
            final_expiry: None,
        };
        assert_eq!(
            compute_fee_from_keysets(std::slice::from_ref(&proof), &[ks_zero]),
            Some(0)
        );

        let ks_fee = CashuKeysetInfoDto {
            id: "00deadbeef000001".to_string(),
            unit: "sat".to_string(),
            active: true,
            input_fee_ppk: 100,
            final_expiry: None,
        };
        assert_eq!(compute_fee_from_keysets(&[proof], &[ks_fee]), Some(1));
    }

    #[test]
    fn migration_partitions_and_balance_invariants_isolate_multi_unit_proofs() {
        let mk_proof = |secret: &str, amount: u64| ProofData {
            id: "00deadbeef000001".to_string(),
            amount,
            secret: secret.to_string(),
            c: "c1".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: super::super::types::ProofState::Unspent,
            transaction_id: None,
            state_set_at: None,
        };
        let pre_tokens = vec![
            TokenData {
                event_id: "ev-sat".into(),
                mint: "https://mint.example/".into(),
                unit: "SAT".into(), // case-insensitive sat normalization
                proofs: vec![mk_proof("sat-1", 1000)],
                created_at: 1,
            },
            TokenData {
                event_id: "ev-usd".into(),
                mint: "https://mint.example".into(),
                unit: "usd".into(),
                proofs: vec![mk_proof("usd-1", 500)],
                created_at: 1,
            },
        ];
        let pre = group_spendable_proofs_by_mint_unit(&pre_tokens);
        assert_eq!(pre.len(), 2);
        assert_eq!(sat_balance_from_partitions(&pre), 1000);

        // After swapping sat (fee=2) and carrying over usd untouched (fee=0):
        let post_tokens = vec![
            TokenData {
                event_id: "ev-sat-new".into(),
                mint: "https://mint.example".into(),
                unit: "sat".into(),
                proofs: vec![mk_proof("sat-2", 998)],
                created_at: 2,
            },
            TokenData {
                event_id: "ev-usd".into(),
                mint: "https://mint.example".into(),
                unit: "usd".into(),
                proofs: vec![mk_proof("usd-1", 500)],
                created_at: 1,
            },
        ];
        let post = group_spendable_proofs_by_mint_unit(&post_tokens);
        let mut fees = HashMap::new();
        fees.insert(("https://mint.example".to_string(), "sat".to_string()), 2);

        verify_migration_balance_invariants(&pre, &post, &fees)
            .expect("multi-unit migration invariant must pass");
        assert_eq!(sat_balance_from_partitions(&post), 998);

        // Dropping the usd proofs MUST fail the per-unit invariant even if sat matches!
        let missing_usd = vec![post_tokens[0].clone()];
        let post_missing_usd = group_spendable_proofs_by_mint_unit(&missing_usd);
        assert!(verify_migration_balance_invariants(&pre, &post_missing_usd, &fees).is_err());
    }

    #[test]
    fn resolve_conversion_phrase_enforces_stage1_vaulted_phrase_and_handles_v2_to_v3_completed() {
        let phrase_a = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let phrase_b = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";

        for resume_stage in [
            ConversionStage::Archived,
            ConversionStage::LocalMigrated,
            ConversionStage::NostrUpdated,
        ] {
            // Mismatched caller phrase MUST fail closed.
            let err = resolve_conversion_phrase(resume_stage, phrase_b, Some(phrase_a))
                .expect_err("mismatched phrase on resume must fail closed");
            assert!(err.contains("Stage-1 vaulted recovery phrase"), "got: {err}");

            // Missing Stage-1 vaulted phrase MUST fail closed.
            let err_missing = resolve_conversion_phrase(resume_stage, phrase_a, None)
                .expect_err("missing vaulted phrase on resume must fail closed");
            assert!(err_missing.contains("missing from secure storage"), "got: {err_missing}");

            // Matching phrase or empty resume sentinel resolves strictly to vaulted Phrase_A.
            let (resolved_match, eff_stage) =
                resolve_conversion_phrase(resume_stage, phrase_a, Some(phrase_a))
                    .expect("matching phrase must resume");
            assert_eq!(&*resolved_match, phrase_a);
            assert_eq!(eff_stage, resume_stage);

            let (resolved_sentinel, eff_stage_2) =
                resolve_conversion_phrase(resume_stage, "", Some(phrase_a))
                    .expect("empty resume sentinel must load vaulted phrase");
            assert_eq!(&*resolved_sentinel, phrase_a);
            assert_eq!(eff_stage_2, resume_stage);
        }

        // ConversionStage::Completed (e.g. V2 -> V3 upgrade) starts fresh at Stage 1 (`None`).
        let (resolved_v3, eff_v3) =
            resolve_conversion_phrase(ConversionStage::Completed, phrase_b, Some(phrase_a))
                .expect("Completed stage must allow fresh V2->V3 conversion");
        assert_eq!(&*resolved_v3, phrase_b);
        assert_eq!(eff_v3, ConversionStage::None);
    }
}
