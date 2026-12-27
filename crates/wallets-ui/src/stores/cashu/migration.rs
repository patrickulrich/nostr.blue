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
    clear_seed_cache, derive_wallet_seed, get_or_create_wallet, init_multi_mint_wallet,
    inject_nip60_proofs_to_cdk, remember_wallet_seed,
};
use super::keyset::{nut02_fee_from_ppk, wallet_keyset_infos, wallet_keyset_infos_with_policy};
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
use super::swap::{swap_refresh, SwapResult};
use super::types::{
    PendingMintQuotesStoreStoreExt, ProofData, WalletState, WalletTokensStoreStoreExt,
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
    if stage == ConversionStage::Completed {
        return None;
    }
    let schema = *FUNDS_SCHEMA_VERSION.peek();
    let has_unified = onboarding::load_funds_mnemonic().is_some();
    #[cfg(feature = "mostro")]
    let has_mostro = crate::lifecycle::mostro_key_sync_port().is_some_and(|p| p.has_dedicated_mostro_mnemonic());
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
        super::internal::cached_wallet_seed(),
        onboarding::load_funds_mnemonic()
            .and_then(|m| onboarding::derive_cashu_nut13_seed(&m).ok()),
    ) {
        (Some(active_seed), Some(unified_seed)) => *active_seed == unified_seed,
        _ => schema >= FUNDS_SCHEMA_V2 && has_unified,
    };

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

/// Group all currently spendable proofs in `WALLET_TOKENS` by normalized mint URL.
fn spendable_proofs_by_mint() -> HashMap<String, Vec<ProofData>> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mut by_mint: HashMap<String, Vec<ProofData>> = HashMap::new();
    for token in tokens.iter() {
        let mint = normalize_mint_url(&token.mint);
        for proof in &token.proofs {
            if proof.state.is_spendable() {
                by_mint.entry(mint.clone()).or_default().push(proof.clone());
            }
        }
    }
    by_mint
}

/// Pure NUT-02 fee computation from a known set of keyset infos.
///
/// Returns `None` if any proof references a keyset whose fee metadata is missing,
/// so unreachable or unknown-fee mints are never misclassified as zero-fee.
fn compute_fee_from_keysets(
    proofs: &[ProofData],
    keysets: &[cdk::nuts::KeySetInfo],
) -> Option<u64> {
    if proofs.is_empty() {
        return Some(0);
    }
    let fee_by_id: HashMap<String, u64> = keysets
        .iter()
        .map(|ks| (ks.id.to_string(), ks.input_fee_ppk))
        .collect();
    let mut ppks = Vec::with_capacity(proofs.len());
    for proof in proofs {
        ppks.push(*fee_by_id.get(&proof.id)?);
    }
    Some(nut02_fee_from_ppk(ppks))
}

/// Compute NUT-02 exact swap fee (`ceil(sum(input_fee_ppk) / 1000)`) for a
/// specific mint's proof slice, consulting the live CDK wallet keysets first
/// and falling back to CDK's local cached keysets (`CacheOnly`).
///
/// Returns `None` when keyset fee metadata cannot be resolved, preventing
/// unreachable fee-charging mints from being misclassified as zero-fee.
async fn compute_mint_swap_fee(mint_url: &str, proofs: &[ProofData]) -> Option<u64> {
    if proofs.is_empty() {
        return Some(0);
    }
    let wallet = get_or_create_wallet(mint_url).await.ok()?;
    let keysets = match wallet_keyset_infos(&wallet).await {
        Ok(ks) => ks,
        Err(_) => wallet_keyset_infos_with_policy(
            &wallet,
            cdk_common::wallet::KeysetLoadPolicy::CacheOnly,
        )
        .await
        .ok()?,
    };
    compute_fee_from_keysets(proofs, &keysets)
}

/// Estimate per-mint swap fees for all spendable proofs prior to conversion.
pub async fn estimate_legacy_sweep_fees() -> Vec<MintSweepEstimate> {
    let by_mint = spendable_proofs_by_mint();
    let mut estimates = Vec::with_capacity(by_mint.len());
    for (mint_url, proofs) in by_mint {
        let balance_sats: u64 = proofs
            .iter()
            .map(|p| p.amount)
            .fold(0u64, |acc, v| acc.saturating_add(v));
        let estimated_fee_sats = compute_mint_swap_fee(&mint_url, &proofs).await;
        estimates.push(MintSweepEstimate {
            mint_url,
            proof_count: proofs.len(),
            balance_sats,
            estimated_fee_sats,
            is_zero_fee: estimated_fee_sats == Some(0),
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
        for proof in &token.proofs {
            if proof.state.is_spendable() && tracked.contains(&proof.secret) {
                count += 1;
                total_sats = total_sats.saturating_add(proof.amount);
            }
        }
    }
    (count, total_sats)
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
    let by_mint = spendable_proofs_by_mint();
    let mut estimates = Vec::new();
    for (mint_url, proofs) in by_mint {
        let legacy_proofs: Vec<ProofData> = proofs
            .into_iter()
            .filter(|p| tracked.contains(&p.secret))
            .collect();
        if legacy_proofs.is_empty() {
            continue;
        }
        let balance_sats: u64 = legacy_proofs
            .iter()
            .map(|p| p.amount)
            .fold(0u64, |acc, v| acc.saturating_add(v));
        let estimated_fee_sats = compute_mint_swap_fee(&mint_url, &legacy_proofs).await;
        estimates.push(MintSweepEstimate {
            mint_url,
            proof_count: legacy_proofs.len(),
            balance_sats,
            estimated_fee_sats,
            is_zero_fee: estimated_fee_sats == Some(0),
        });
    }
    estimates.sort_compact_by(|a, b| a.mint_url.cmp(&b.mint_url));
    estimates
}

/// Trigger an on-demand per-mint sweep of legacy-seed proofs onto the active
/// unified BIP-39 seed via `swap_refresh`, clearing swept secrets from the
/// unswept ledger upon success.
pub async fn sweep_legacy_mint_now(mint_url: &str) -> Result<SwapResult, String> {
    let normalized = normalize_mint_url(mint_url);
    let pre_secrets: HashSet<String> = spendable_proofs_by_mint()
        .remove(&normalized)
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.secret)
        .collect();
    let res = swap_refresh(&normalized).await?;
    let mut remaining = UNSWEPT_LEGACY_SECRETS.peek().clone();
    for s in &pre_secrets {
        remaining.remove(s);
    }
    onboarding::set_unswept_legacy_secrets(remaining);
    let _ = cashu_cdk_bridge::sync_wallet_state().await;
    Ok(res)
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
    let valid_phrase = onboarding::validate_funds_mnemonic(funds_mnemonic)?;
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

    // Ensure every unspent CDK proof is durably backed up to NIP-60 kind 7375
    // before touching any local database.
    let _ = sync_orphaned_cdk_proofs_to_nostr().await;

    let wallet_snapshot = WALLET_STATE
        .peek()
        .clone()
        .ok_or("Cashu wallet is not initialized")?;
    let mints = wallet_snapshot.mints.clone();
    if mints.is_empty() {
        return Err("Wallet has no configured mints".to_string());
    }

    let pre_by_mint = spendable_proofs_by_mint();
    let old_balance_sats: u64 = pre_by_mint
        .values()
        .flat_map(|ps| ps.iter())
        .map(|p| p.amount)
        .fold(0u64, |acc, v| acc.saturating_add(v));

    // ── Stage 1: Archive Legacy Keys First (Never Overwrite Before Archival) ─
    let current_stage = *CONVERSION_STAGE.peek();
    if current_stage == ConversionStage::None {
        let old_privkey = wallet_snapshot.privkey.clone();
        let old_seed_hex = derive_wallet_seed()
            .await
            .ok()
            .map(|s| s.iter().map(|b| format!("{b:02x}")).collect::<String>());
        onboarding::archive_legacy_cashu_keys(old_privkey.as_deref(), old_seed_hex.as_deref())?;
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
        for (mint_url, proofs) in &pre_by_mint {
            if proofs.is_empty() {
                continue;
            }
            let fee_opt = compute_mint_swap_fee(mint_url, proofs).await;
            let is_known_zero_fee = fee_opt == Some(0);
            let should_swap = is_known_zero_fee
                || opt_in_norm
                    .iter()
                    .any(|wanted| mint_matches(wanted, mint_url));
            if should_swap {
                match swap_refresh(mint_url).await {
                    Ok(swap_res) => {
                        report.total_swap_fees_sats = report
                            .total_swap_fees_sats
                            .saturating_add(swap_res.fee_paid);
                        if is_known_zero_fee {
                            report.auto_swapped_mints.push(mint_url.clone());
                        } else {
                            report.swept_mints.push(mint_url.clone());
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Swap during conversion failed for {mint_url} ({e}); falling back to zero-fee carryover"
                        );
                        report.carried_over_mints.push(mint_url.clone());
                        for p in proofs {
                            unswept_secrets.insert(p.secret.clone());
                            report.carried_over_sats =
                                report.carried_over_sats.saturating_add(p.amount);
                        }
                    }
                }
            } else {
                // Zero-fee roll-on-spend carryover on fee-charging mints.
                report.carried_over_mints.push(mint_url.clone());
                for p in proofs {
                    unswept_secrets.insert(p.secret.clone());
                    report.carried_over_sats = report.carried_over_sats.saturating_add(p.amount);
                }
            }
        }
        onboarding::set_unswept_legacy_secrets(unswept_secrets);

        // Balance invariant check: new_balance == old_balance - exact_swap_fees
        let post_balance: u64 = spendable_proofs_by_mint()
            .values()
            .flat_map(|ps| ps.iter())
            .map(|p| p.amount)
            .fold(0u64, |acc, v| acc.saturating_add(v));
        report.new_balance_sats = post_balance;
        let expected_balance = old_balance_sats.saturating_sub(report.total_swap_fees_sats);
        if post_balance != expected_balance {
            return Err(format!(
                "Balance invariant mismatch after local migration (expected {expected_balance} sats, observed {post_balance} sats). Your legacy database remains untouched."
            ));
        }
        onboarding::set_conversion_stage(ConversionStage::LocalMigrated);
    } else {
        report.new_balance_sats = spendable_proofs_by_mint()
            .values()
            .flat_map(|ps| ps.iter())
            .map(|p| p.amount)
            .fold(0u64, |acc, v| acc.saturating_add(v));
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

        let ks_zero = cdk::nuts::KeySetInfo {
            id: "00deadbeef000001".parse().unwrap(),
            unit: cdk::nuts::CurrencyUnit::Sat,
            active: true,
            input_fee_ppk: 0,
            final_expiry: None,
        };
        assert_eq!(
            compute_fee_from_keysets(std::slice::from_ref(&proof), &[ks_zero]),
            Some(0)
        );

        let ks_fee = cdk::nuts::KeySetInfo {
            id: "00deadbeef000001".parse().unwrap(),
            unit: cdk::nuts::CurrencyUnit::Sat,
            active: true,
            input_fee_ppk: 100,
            final_expiry: None,
        };
        assert_eq!(compute_fee_from_keysets(&[proof], &[ks_fee]), Some(1));
    }
}
