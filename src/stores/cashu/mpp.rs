//! Multi-path payments (MPP)
//!
//! Functions for splitting payments across multiple mints (NUT-15).
//!
//! This module provides:
//! - Balance queries per mint
//! - Optimal MPP split calculation (greedy algorithm)
//! - MPP quote creation with `MeltOptions::new_mpp(amount_msat)` per mint
//! - MPP melt execution (concurrent per-mint confirmation with per-mint locks and partial-failure NIP-60 reconciliation)
//! - Mint MPP support detection with caching
use nostrblue_protocol::CompactSortExt;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, remove_melt_quote_from_db,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, MintNonSpentProofs,
};
use super::lightning::create_history_event_with_type;
use super::proofs::cdk_proof_to_proof_data;
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, WALLET_TOKENS,
};
use super::types::{
    InFlightMeltRequest, ProofData, TokenData, WalletTokensStoreStoreExt,
};
use crate::stores::cashu_cdk_bridge::{sync_wallet_state_for_mints, MULTI_WALLET};
use dioxus::prelude::*;
use nostr::prelude::EventId;
use std::collections::HashMap;
/// Cache for mint MPP support: mint_url -> (timestamp_ms, supports_mpp)
/// TTL is 5 minutes (300,000 ms)
pub static MINT_MPP_CACHE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, (f64, bool)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
pub const MINT_INFO_CACHE_TTL_MS: f64 = 300_000.0;
/// Clear the cached per-mint MPP support entries (for logout/account switch).
pub fn clear_mpp_cache() {
    MINT_MPP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
/// Balance info for a single mint
#[derive(Clone, Debug)]
pub struct MintBalance {
    pub mint_url: String,
    pub balance: u64,
}
/// MPP quote info for a single mint's contribution
#[derive(Clone, Debug)]
pub struct MppQuoteContribution {
    pub mint_url: String,
    pub quote_id: String,
    pub amount: u64,
    pub fee_reserve: u64,
}
/// MPP combined quote for the full payment
#[derive(Clone, Debug)]
pub struct MppQuoteInfo {
    pub contributions: Vec<MppQuoteContribution>,
    pub total_amount: u64,
    pub total_fee_reserve: u64,
}
/// Result of MPP melt operation
#[derive(Clone, Debug)]
pub struct MppMeltResult {
    pub paid: bool,
    pub preimage: Option<String>,
    pub total_fee_paid: u64,
}
/// Extract per-mint `Sat` balances from `WalletRepository::get_balances()`.
///
/// Uses `key.mint_url.to_string()` (never `WalletKey::to_string()`, which
/// appends `" (sat)"` and breaks URL parsing/matching) and filters strictly to
/// `CurrencyUnit::Sat`.
fn extract_sat_mint_balances(
    balances: &std::collections::BTreeMap<cdk_common::wallet::WalletKey, cdk::Amount>,
) -> Vec<MintBalance> {
    balances
        .iter()
        .filter(|(key, _)| key.unit == cdk::nuts::CurrencyUnit::Sat)
        .map(|(key, amount)| MintBalance {
            mint_url: key.mint_url.to_string(),
            balance: u64::from(*amount),
        })
        .collect()
}

/// Get balance breakdown per mint
pub async fn get_balances_per_mint() -> Result<Vec<MintBalance>, String> {
    let multi_wallet = MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("Wallet not initialized")?
        .clone();
    let balances = multi_wallet
        .get_balances()
        .await
        .map_err(|e| format!("Failed to get balances: {}", e))?;
    Ok(extract_sat_mint_balances(&balances))
}
/// Pure allocator for [`calculate_mpp_split`]: matches mints via `mint_matches`
/// (ignoring trailing slashes), prefers leaving 1% (min 1 sat) fee headroom on
/// each mint when total headroom-adjusted capacity suffices, and falls back to
/// full balance only when necessary for exact/zero-fee splits.
fn allocate_mpp_balances(
    balances: Vec<MintBalance>,
    target_amount: u64,
    include_mints: Option<&[String]>,
) -> Result<Vec<(String, u64)>, String> {
    let available: Vec<MintBalance> = balances
        .into_iter()
        .filter(|b| {
            if let Some(included) = include_mints {
                included
                    .iter()
                    .any(|inc| super::utils::mint_matches(inc, &b.mint_url))
            } else {
                true
            }
        })
        .filter(|b| b.balance > 0)
        .collect();
    if available.is_empty() {
        return Err("No mints with available balance".to_string());
    }
    let total_available: u64 = available
        .iter()
        .map(|b| b.balance)
        .try_fold(0u64, |acc, v| acc.checked_add(v))
        .ok_or("Balance sum overflow in MPP split calculation")?;
    if total_available < target_amount {
        return Err(format!(
            "Insufficient total balance: {} sats available, {} sats needed",
            total_available, target_amount,
        ));
    }
    let mut sorted = available;
    sorted.sort_compact_by_key(|b| std::cmp::Reverse(b.balance));

    let headroom_cap = |bal: u64| bal.saturating_sub((bal / 100).max(1));
    let total_with_headroom: u64 = sorted
        .iter()
        .map(|b| headroom_cap(b.balance))
        .fold(0u64, |acc, v| acc.saturating_add(v));
    let use_headroom = total_with_headroom >= target_amount;

    let mut remaining = target_amount;
    let mut allocations = Vec::new();
    for mint in sorted {
        if remaining == 0 {
            break;
        }
        let max_from_mint = if use_headroom {
            headroom_cap(mint.balance)
        } else {
            mint.balance
        };
        let contribution = max_from_mint.min(remaining);
        if contribution > 0 {
            allocations.push((mint.mint_url, contribution));
            remaining -= contribution;
        }
    }
    if remaining > 0 {
        return Err("Could not allocate enough balance across mints".to_string());
    }
    Ok(allocations)
}

/// Calculate optimal MPP split across mints to pay an invoice
///
/// Uses a greedy algorithm: allocates from mints with largest balances first,
/// reserving 1% (min 1 sat) fee headroom per mint when total headroom capacity
/// covers `target_amount`.
/// Returns a list of (mint_url, amount) pairs that sum to the target amount.
/// If `include_mints` is provided, only those mints will be considered.
pub async fn calculate_mpp_split(
    target_amount: u64,
    include_mints: Option<Vec<String>>,
) -> Result<Vec<(String, u64)>, String> {
    let balances = get_balances_per_mint().await?;
    allocate_mpp_balances(balances, target_amount, include_mints.as_deref())
}
/// Create MPP melt quotes from multiple mints
///
/// Creates individual melt quotes per mint, each with `MeltOptions::new_mpp(amount_msat)`
/// so the mint's Lightning backend knows it is only paying a partial amount of the invoice.
pub async fn create_mpp_melt_quotes(
    bolt11: String,
    mint_amounts: Vec<(String, u64)>,
) -> Result<MppQuoteInfo, String> {
    use cdk::mint_url::MintUrl;
    if mint_amounts.is_empty() {
        return Err("No mint contributions provided for MPP payment".to_string());
    }
    let requested_total: u64 = mint_amounts
        .iter()
        .map(|(_, amt)| *amt)
        .try_fold(0u64, |acc, v| acc.checked_add(v))
        .ok_or("MPP total amount overflow")?;
    let invoice = crate::utils::bolt11::validate_invoice(
        &bolt11,
        crate::utils::bolt11::InvoiceExpectation::default(),
    )
    .map_err(|e| format!("Invalid MPP invoice: {}", e))?;
    if let Some(inv_msats) = invoice.amount_milli_satoshis() {
        let requested_msats = requested_total
            .checked_mul(1000)
            .ok_or("MPP total amount overflow (msat)")?;
        if requested_msats > inv_msats {
            return Err(format!(
                "MPP split total ({} sats) exceeds invoice amount ({} sats)",
                requested_total,
                inv_msats / 1000
            ));
        }
    }
    let multi_wallet = MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("Wallet not initialized")?
        .clone();
    let mut contributions: Vec<MppQuoteContribution> = Vec::new();
    for (mint_url_str, amount) in &mint_amounts {
        let mint_url: MintUrl = mint_url_str
            .parse()
            .map_err(|e| format!("Invalid mint URL {}: {}", mint_url_str, e))?;
        let wallet = multi_wallet.get_wallet(&mint_url, &cdk::nuts::CurrencyUnit::Sat).await
            .map_err(|e| format!("MPP: wallet not found for {}: {}", mint_url_str, e))?;
        let amount_msat = amount
            .checked_mul(1000)
            .ok_or("MPP quote amount overflow (msat)")?;
        let options = cdk::nuts::MeltOptions::new_mpp(amount_msat);
        let quote = wallet.melt_quote(cdk::nuts::PaymentMethod::BOLT11, bolt11.clone(), Some(options), None).await
            .map_err(|e| format!("MPP: melt quote failed for {}: {}", mint_url_str, e))?;
        let fee_reserve = u64::from(quote.fee_reserve);
        let required = amount
            .checked_add(fee_reserve)
            .ok_or("MPP quote amount + fee reserve overflow")?;
        let spendable = super::mint_mgmt::get_mint_spendable_balance(mint_url_str);
        if spendable < required {
            return Err(format!(
                "Insufficient spendable balance at {} for MPP contribution + fee reserve: have {} sats, need {} sats ({} + {} fee)",
                mint_url_str, spendable, required, amount, fee_reserve
            ));
        }
        contributions.push(MppQuoteContribution {
            mint_url: mint_url_str.clone(),
            quote_id: quote.id.clone(),
            amount: *amount,
            fee_reserve,
        });
    }
    let total_amount = contributions
        .iter()
        .map(|c| c.amount)
        .try_fold(0u64, |acc, v| acc.checked_add(v))
        .ok_or("MPP quote total amount overflow")?;
    let total_fee_reserve = contributions
        .iter()
        .map(|c| c.fee_reserve)
        .try_fold(0u64, |acc, v| acc.checked_add(v))
        .ok_or("MPP quote fee reserve overflow")?;
    Ok(MppQuoteInfo {
        contributions,
        total_amount,
        total_fee_reserve,
    })
}
/// Execute MPP melts using previously obtained quotes
///
/// Executes melts sequentially per mint. If one mint's melt fails after another
/// succeeds, there is no rollback — the successful mint's proofs are spent.
/// This matches the behavior of the former CDK `MultiMintWallet::mpp_melt()`.
///
/// This function handles NIP-60 compliant Nostr event publishing for multi-mint payments:
/// - Publishes new token events (Kind 7375) with remaining proofs after melt
/// - Publishes deletion events (Kind 5) for spent token events
/// - Creates history event tracking the MPP operation
/// - Updates local WALLET_TOKENS state
pub async fn execute_mpp_melt(
    quote_contributions: Vec<MppQuoteContribution>,
) -> Result<MppMeltResult, String> {
    use cdk::mint_url::MintUrl;
    let multi_wallet = MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("Wallet not initialized")?
        .clone();
    let affected_mints: Vec<String> = quote_contributions
        .iter()
        .map(|c| super::utils::normalize_mint_url(&c.mint_url))
        .collect();
    // Acquire per-mint locks in canonical sorted order to prevent deadlocks
    // and serialize concurrent operations on each participating mint.
    let mut sorted_mints = affected_mints.clone();
    sorted_mints.sort();
    sorted_mints.dedup();
    let mut _mint_locks = Vec::with_capacity(sorted_mints.len());
    for mint_url in &sorted_mints {
        let guard = super::signals::try_acquire_mint_lock(mint_url)
            .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
        _mint_locks.push(guard);
    }
    let event_secrets_by_mint: HashMap<String, Vec<(String, Vec<String>)>> = affected_mints
        .iter()
        .map(|mint_url| (mint_url.clone(), snapshot_mint_event_secrets(mint_url)))
        .collect();
    let quotes: Vec<(String, MintUrl, String, u64, u64)> = quote_contributions
        .iter()
        .map(|c| {
            let norm = super::utils::normalize_mint_url(&c.mint_url);
            let mint_url: MintUrl = norm
                .parse()
                .map_err(|e| format!("Invalid mint URL {}: {}", c.mint_url, e))?;
            Ok((norm, mint_url, c.quote_id.clone(), c.amount, c.fee_reserve))
        })
        .collect::<Result<Vec<_>, String>>()?;
    // Per Lightning MPP / Cashu NUT-15, the payee holds incoming partial HTLCs
    // until all parts arrive concurrently. Fetch wallets first (so `PreparedMelt`
    // can borrow them cleanly), persist crash-recovery InFlightMeltRequests per
    // leg, prepare all melts, then confirm all parts simultaneously with `join_all`
    // so Mint 1 does not deadlock waiting for Mint 2.
    let mut wallets = Vec::with_capacity(quotes.len());
    for (norm_url, mint_url, quote_id, amount, fee_reserve) in quotes {
        let wallet = multi_wallet
            .get_wallet(&mint_url, &cdk::nuts::CurrencyUnit::Sat)
            .await
            .map_err(|e| format!("MPP: wallet not found for {}: {}", mint_url, e))?;
        wallets.push((norm_url, mint_url, quote_id, amount, fee_reserve, wallet));
    }
    let mut prepared_melts: Vec<(
        String,
        cdk::mint_url::MintUrl,
        String,
        cdk::wallet::PreparedMelt<'_>,
    )> = Vec::with_capacity(wallets.len());
    let mut in_flight_tx_by_mint: HashMap<String, (String, String)> = HashMap::new();
    for (norm_url, mint_url, quote_id, amount, fee_reserve, wallet) in &wallets {
        match wallet
            .prepare_melt(quote_id, std::collections::HashMap::new())
            .await
        {
            Ok(prepared) => {
                let tx_id = format!("mpp_melt_{}", uuid::Uuid::new_v4());
                let proofs_used: Vec<ProofData> = prepared
                    .proofs()
                    .iter()
                    .map(cdk_proof_to_proof_data)
                    .collect();
                let in_flight = InFlightMeltRequest {
                    transaction_id: tx_id.clone(),
                    mint_url: norm_url.clone(),
                    quote_id: quote_id.clone(),
                    proofs_used,
                    amount: *amount,
                    fee_reserve: *fee_reserve,
                    created_at: crate::platform::timestamp::now_secs(),
                };
                if let Err(e) = persist_single_in_flight_request(&in_flight).await {
                    let _ = prepared.cancel().await;
                    for (prev_norm, _, _, prev) in prepared_melts {
                        let _ = prev.cancel().await;
                        if let Some((prev_tx, _)) = in_flight_tx_by_mint.remove(&prev_norm) {
                            remove_in_flight_melt_request(&prev_tx);
                        }
                    }
                    let _ = persist_in_flight_melt_requests().await;
                    return Err(format!(
                        "MPP: failed to persist recovery record for {}: {}",
                        mint_url, e
                    ));
                }
                add_in_flight_melt_request(in_flight);
                in_flight_tx_by_mint.insert(norm_url.clone(), (tx_id, quote_id.clone()));
                prepared_melts.push((norm_url.clone(), mint_url.clone(), quote_id.clone(), prepared));
            }
            Err(e) => {
                // Cancel any previously prepared melts so their proofs do not
                // leak in CDK `State::Reserved` (PreparedMelt has no Drop impl).
                for (prev_norm, prev_mint, _, prev) in prepared_melts {
                    if let Err(cancel_err) = prev.cancel().await {
                        log::warn!(
                            "MPP rollback: failed to cancel prepared melt for {}: {}",
                            prev_mint,
                            cancel_err
                        );
                    }
                    if let Some((prev_tx, _)) = in_flight_tx_by_mint.remove(&prev_norm) {
                        remove_in_flight_melt_request(&prev_tx);
                    }
                }
                let _ = persist_in_flight_melt_requests().await;
                return Err(format!("MPP prepare failed for {}: {}", mint_url, e));
            }
        }
    }
    let confirm_futures = prepared_melts
        .into_iter()
        .map(|(norm_url, mint_url, quote_id, prepared)| async move {
            let res = prepared
                .confirm()
                .await
                .map_err(|e| format!("MPP confirm failed for {}: {}", mint_url, e));
            (norm_url, mint_url, quote_id, res)
        });
    let confirm_outcomes = futures::future::join_all(confirm_futures).await;
    let mut melt_results: Vec<(String, MintUrl, String, cdk::types::FinalizedMelt)> = Vec::new();
    let mut confirm_errors: Vec<String> = Vec::new();
    for (norm_url, mint_url, quote_id, outcome) in confirm_outcomes {
        match outcome {
            Ok(finalized) => melt_results.push((norm_url, mint_url, quote_id, finalized)),
            Err(e) => confirm_errors.push(e),
        }
    }
    let mut total_paid = 0u64;
    let mut total_fee = 0u64;
    let mut preimage: Option<String> = None;
    let mut all_paid = confirm_errors.is_empty();
    let mut paid_mints: Vec<(String, String)> = Vec::new();
    for (norm_url, url, quote_id, finalized) in &melt_results {
        log::info!(
            "MPP contribution from {}: paid={}, fee={}",
            url,
            u64::from(finalized.amount()),
            u64::from(finalized.fee_paid())
        );
        total_paid = total_paid
            .checked_add(u64::from(finalized.amount()))
            .ok_or("MPP total amount overflow")?;
        total_fee = total_fee
            .checked_add(u64::from(finalized.fee_paid()))
            .ok_or("MPP total fee overflow")?;
        if preimage.is_none() && finalized.payment_proof().is_some() {
            preimage = finalized.payment_proof().map(|s| s.to_string());
        }
        if finalized.state() == cdk::nuts::MeltQuoteState::Paid {
            paid_mints.push((norm_url.clone(), quote_id.clone()));
        } else {
            all_paid = false;
        }
    }
    // Reconcile local + NIP-60 state for every mint whose melt succeeded, even
    // if another mint failed or signer/client became unavailable mid-melt.
    if !paid_mints.is_empty() {
        let mut new_event_ids: Vec<String> = Vec::new();
        let mut local_event_ids_to_replace: Vec<String> = Vec::new();
        let mut relay_event_ids_to_delete: Vec<String> = Vec::new();
        let mut new_tokens: Vec<TokenData> = Vec::new();
        let mut publish_failures = 0;
        for (mint_url, quote_id) in &paid_mints {
            let event_secrets = event_secrets_by_mint
                .get(mint_url)
                .cloned()
                .unwrap_or_default();
            let event_ids_for_mint: Vec<String> =
                event_secrets.iter().map(|(id, _)| id.clone()).collect();
            local_event_ids_to_replace.extend(event_ids_for_mint.clone());
            let MintNonSpentProofs {
                unspent,
                non_unspent,
                protected_secrets,
            } = get_non_spent_proofs_for_mint(mint_url, cdk::nuts::CurrencyUnit::Sat).await?;
            let mut replacement_published = unspent.is_empty();
            if !unspent.is_empty() {
                let proof_data: Vec<ProofData> =
                    unspent.iter().map(cdk_proof_to_proof_data).collect();
                let filtered_del: Vec<String> = event_ids_for_mint
                    .iter()
                    .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
                    .cloned()
                    .collect();
                match super::events::publish_token_event(
                    mint_url,
                    "sat",
                    &proof_data,
                    filtered_del,
                    None,
                )
                .await
                {
                    Ok(real_id) => {
                        log::info!("Queued MPP token event for {}: {}", mint_url, real_id);
                        replacement_published = !real_id.starts_with("pending_");
                        if replacement_published {
                            new_event_ids.push(real_id.clone());
                        }
                        new_tokens.push(TokenData {
                            event_id: real_id,
                            mint: mint_url.clone(),
                            unit: "sat".to_string(),
                            proofs: proof_data,
                            created_at: crate::platform::timestamp::now_secs(),
                        });
                    }
                    Err(e) => {
                        log::warn!(
                            "Cannot publish MPP token event for {} (preserving old relay events until orphan sync): {}",
                            mint_url,
                            e
                        );
                        let pending_id = format!("pending_{}", uuid::Uuid::new_v4());
                        new_tokens.push(TokenData {
                            event_id: pending_id,
                            mint: mint_url.clone(),
                            unit: "sat".to_string(),
                            proofs: proof_data,
                            created_at: crate::platform::timestamp::now_secs(),
                        });
                        publish_failures += 1;
                    }
                }
            }
            new_tokens.extend(build_preserved_non_unspent_tokens(
                mint_url,
                "sat",
                &event_secrets,
                &non_unspent,
                &protected_secrets,
            ));
            let retained_secrets: std::collections::HashSet<String> =
                unspent.iter().map(|p| p.secret.to_string()).collect();
            let safe_del = safe_nip09_deletion_event_ids(
                &event_secrets,
                &retained_secrets,
                &protected_secrets,
                replacement_published,
            );
            relay_event_ids_to_delete.extend(safe_del);
            // Paid leg reconciled: clean up its melt quote and in-flight recovery record.
            let _ = remove_melt_quote_from_db(quote_id).await;
            if let Some((tx_id, _)) = in_flight_tx_by_mint.remove(mint_url) {
                remove_in_flight_melt_request(&tx_id);
            }
        }
        let _ = persist_in_flight_melt_requests().await;
        {
            let store = WALLET_TOKENS.resolve();
            let mut data = store.data();
            let mut tokens_write = data.write();
            tokens_write.retain(|t| !local_event_ids_to_replace.contains(&t.event_id));
            for token in new_tokens {
                tokens_write.push(token);
            }
            drop(tokens_write);
            super::proofs::rebuild_proof_event_map();
            super::signals::update_wallet_balances();
            let new_balance = crate::stores::cashu_cdk_bridge::WALLET_BALANCES
                .read()
                .available;
            log::info!(
                "MPP melt: local state updated. New balance: {} sats",
                new_balance
            );
            if publish_failures > 0 {
                log::warn!(
                    "MPP melt: {} token event(s) queued as pending for orphan sync",
                    publish_failures
                );
            }
        }
        if !relay_event_ids_to_delete.is_empty()
            && let Err(e) = super::events::publish_token_deletion(
                &relay_event_ids_to_delete,
                "MPP melted tokens",
            )
            .await
        {
            log::error!("Cannot queue MPP deletion event: {}", e);
        }
        let valid_destroyed: Vec<String> = relay_event_ids_to_delete
            .iter()
            .filter(|id| EventId::from_hex(id).is_ok())
            .cloned()
            .collect();
        if let Err(e) = create_history_event_with_type(
            "out",
            total_paid.saturating_add(total_fee),
            new_event_ids,
            valid_destroyed,
            Some("mpp_lightning_melt"),
            None,
        )
        .await
        {
            log::warn!("Failed to create MPP history event: {}", e);
        }
    }
    if let Err(e) = sync_wallet_state_for_mints(&affected_mints).await {
        log::warn!("Failed to sync wallet state after MPP melt: {}", e);
    }
    if !confirm_errors.is_empty() {
        return Err(confirm_errors.join("; "));
    }
    Ok(MppMeltResult {
        paid: all_paid,
        preimage,
        total_fee_paid: total_fee,
    })
}
/// Check if a mint supports MPP (NUT-15) with caching
///
/// Checks the mint info's `nuts.nut15.methods` array. Results are cached
/// for 5 minutes to reduce network requests.
pub async fn mint_supports_mpp(mint_url: &str) -> bool {
    let now = crate::platform::timestamp::now_millis() as f64;
    {
        let cache = MINT_MPP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((timestamp, supports)) = cache.get(mint_url)
            && now - timestamp < MINT_INFO_CACHE_TTL_MS {
                return *supports;
            }
    }
    // Only cache definitive mint-info responses; never negative-cache transient
    // network/offline errors for 5 minutes.
    match fetch_mint_mpp_support(mint_url).await {
        Some(supports) => {
            MINT_MPP_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(mint_url.to_string(), (now, supports));
            supports
        }
        None => false,
    }
}
/// Internal function to fetch MPP support from network (`None` on transient error).
async fn fetch_mint_mpp_support(mint_url: &str) -> Option<bool> {
    let multi_wallet = MULTI_WALLET.read().as_ref()?.clone();
    let mint_url: cdk::mint_url::MintUrl = mint_url.parse().ok()?;
    let wallet = multi_wallet
        .get_wallet(&mint_url, &cdk::nuts::CurrencyUnit::Sat)
        .await
        .ok()?;
    match wallet.fetch_mint_info().await {
        Ok(Some(info)) => Some(!info.nuts.nut15.methods.is_empty()),
        Ok(None) => Some(false),
        Err(e) => {
            log::debug!("Transient error checking MPP support for {}: {}", mint_url, e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_sat_mint_balances_uses_clean_mint_url_and_filters_unit() {
        use cdk::mint_url::MintUrl;
        use cdk::nuts::CurrencyUnit;
        use cdk::Amount;
        use cdk_common::wallet::WalletKey;
        use std::collections::BTreeMap;

        let mut map = BTreeMap::new();
        let mint_a: MintUrl = "https://mint-a.example".parse().unwrap();
        let mint_b: MintUrl = "https://mint-b.example".parse().unwrap();
        map.insert(WalletKey::new(mint_a.clone(), CurrencyUnit::Sat), Amount::from(500));
        map.insert(WalletKey::new(mint_a.clone(), CurrencyUnit::Usd), Amount::from(999));
        map.insert(WalletKey::new(mint_b.clone(), CurrencyUnit::Msat), Amount::from(1000));

        let extracted = extract_sat_mint_balances(&map);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].mint_url, "https://mint-a.example");
        assert!(
            !extracted[0].mint_url.contains("(sat)"),
            "mint_url must not contain formatted WalletKey suffix"
        );
        assert_eq!(extracted[0].balance, 500);
    }

    #[test]
    fn allocate_mpp_reserves_fee_headroom_and_matches_trailing_slash_mints() {
        let balances = vec![
            MintBalance {
                mint_url: "https://mint-a.example/".to_string(),
                balance: 100,
            },
            MintBalance {
                mint_url: "https://mint-b.example".to_string(),
                balance: 100,
            },
        ];
        // Trailing-slash mismatch in include_mints must still match mint-a.
        let include = vec![
            "https://mint-a.example".to_string(),
            "https://mint-b.example/".to_string(),
        ];
        let alloc = allocate_mpp_balances(balances.clone(), 150, Some(&include)).unwrap();
        // With 1% headroom, mint-a caps at 99 and mint-b covers the remaining 51.
        assert_eq!(alloc.len(), 2);
        assert_eq!(alloc[0].1, 99);
        assert_eq!(alloc[1].1, 51);

        // Exact zero-fee split still works when total headroom < target.
        let exact = allocate_mpp_balances(balances, 200, Some(&include)).unwrap();
        assert_eq!(exact[0].1 + exact[1].1, 200);
    }
}
