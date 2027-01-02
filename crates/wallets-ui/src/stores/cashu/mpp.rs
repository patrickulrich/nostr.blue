//! Multi-path payments (MPP)
//!
//! Functions for splitting payments across multiple mints (NUT-15).
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, remove_melt_quote_from_db,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, MintNonSpentProofs,
};
use super::lightning::create_history_event_with_type_and_unit;
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, WALLET_TOKENS,
};
use super::types::{InFlightMeltRequest, ProofData, ProofState, TokenData, WalletTokensStoreStoreExt};
use crate::stores::cashu_cdk_bridge::{is_wallet_engine_ready, sync_wallet_state_for_mints};
use dioxus::prelude::*;
use nostr::prelude::EventId;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, is_auth_unit, normalize_cashu_unit, CashuCurrencyUnit, CashuMppLegInput,
    CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;

/// Cache for mint MPP support: mint_url -> (timestamp_ms, supports_mpp)
pub static MINT_MPP_CACHE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, (f64, bool)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
pub const MINT_INFO_CACHE_TTL_MS: f64 = 300_000.0;

pub fn clear_mpp_cache() {
    MINT_MPP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[derive(Clone, Debug)]
pub struct MintBalance {
    pub mint_url: String,
    pub balance: u64,
}

#[derive(Clone, Debug)]
pub struct MppQuoteContribution {
    pub mint_url: String,
    pub quote_id: String,
    pub amount: u64,
    pub fee_reserve: u64,
    pub unit: String,
}

#[derive(Clone, Debug)]
pub struct MppQuoteInfo {
    pub contributions: Vec<MppQuoteContribution>,
    pub total_amount: u64,
    pub total_fee_reserve: u64,
    pub unit: String,
}

#[derive(Clone, Debug)]
pub struct MppMeltResult {
    pub paid: bool,
    pub preimage: Option<String>,
    pub total_fee_paid: u64,
}

/// Get balance breakdown per mint (`"sat"` unit).
pub async fn get_balances_per_mint() -> Result<Vec<MintBalance>, String> {
    get_balances_per_mint_unit("sat").await
}

/// Get balance breakdown per mint for a specific currency unit.
pub async fn get_balances_per_mint_unit(unit: &str) -> Result<Vec<MintBalance>, String> {
    if !is_wallet_engine_ready() {
        return Err("Wallet not initialized".to_string());
    }
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Ok(Vec::new());
    }
    if norm_unit == "sat" {
        let balances = match engine_client::call_cashu_engine_str(CashuWorkerRequest::GetBalances)
            .await
            .map_err(|e| format!("Failed to get balances: {}", e))?
        {
            CashuWorkerResponse::Balances { balances } => balances,
            other => return Err(format!("Unexpected response getting balances: {other:?}")),
        };
        return Ok(balances
            .into_iter()
            .map(|(mint_url, balance)| MintBalance { mint_url, balance })
            .collect());
    }
    let balances =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::GetBalancesByUnit)
            .await
            .map_err(|e| format!("Failed to get unit balances: {}", e))?
        {
            CashuWorkerResponse::UnitBalances { balances } => balances,
            other => return Err(format!("Unexpected response getting unit balances: {other:?}")),
        };
    Ok(balances
        .into_iter()
        .filter(|(_, u, _)| normalize_cashu_unit(u) == norm_unit)
        .map(|(mint_url, _, balance)| MintBalance { mint_url, balance })
        .collect())
}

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

pub async fn calculate_mpp_split(
    target_amount: u64,
    include_mints: Option<Vec<String>>,
) -> Result<Vec<(String, u64)>, String> {
    calculate_mpp_split_unit(target_amount, "sat", include_mints).await
}

pub async fn calculate_mpp_split_unit(
    target_amount: u64,
    unit: &str,
    include_mints: Option<Vec<String>>,
) -> Result<Vec<(String, u64)>, String> {
    let balances = get_balances_per_mint_unit(unit).await?;
    allocate_mpp_balances(balances, target_amount, include_mints.as_deref())
}

/// Create MPP melt quotes from multiple mints (`"sat"` unit).
pub async fn create_mpp_melt_quotes(
    bolt11: String,
    mint_amounts: Vec<(String, u64)>,
) -> Result<MppQuoteInfo, String> {
    create_mpp_melt_quotes_unit(bolt11, "sat", mint_amounts).await
}

/// Create MPP melt quotes from multiple mints for an explicit unit (`mint_amounts`
/// are Lightning sat split targets per mint; each mint quotes `quote.amount` + `fee_reserve`
/// in `unit`).
pub async fn create_mpp_melt_quotes_unit(
    bolt11: String,
    unit: &str,
    mint_amounts: Vec<(String, u64)>,
) -> Result<MppQuoteInfo, String> {
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be melted via MPP".to_string());
    }
    if mint_amounts.is_empty() {
        return Err("No mint contributions provided for MPP payment".to_string());
    }
    if !is_wallet_engine_ready() {
        return Err("Wallet not initialized".to_string());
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
    let mut contributions: Vec<MppQuoteContribution> = Vec::new();
    for (mint_url_str, amount_sats) in &mint_amounts {
        let amount_msat = amount_sats
            .checked_mul(1000)
            .ok_or("MPP quote amount overflow (msat)")?;
        let quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
            mint_url: super::utils::normalize_mint_url(mint_url_str),
            unit: norm_unit.clone(),
            invoice: bolt11.clone(),
            is_bolt12: false,
            amountless_msat: None,
            mpp_amount_msat: Some(amount_msat),
        })
        .await
        .map_err(|e| format!("MPP: melt quote failed for {}: {}", mint_url_str, e))?
        {
            CashuWorkerResponse::MeltQuote { quote } => quote,
            other => {
                return Err(format!(
                    "Unexpected response creating MPP melt quote for {}: {other:?}",
                    mint_url_str
                ));
            }
        };
        let quote_unit = normalize_cashu_unit(&quote.unit);
        let quote_amount = quote.amount;
        let fee_reserve = quote.fee_reserve;
        let required = quote_amount
            .checked_add(fee_reserve)
            .ok_or("MPP quote amount + fee reserve overflow")?;
        let spendable = super::mint_mgmt::get_mint_unit_spendable_balance(mint_url_str, &quote_unit);
        if spendable < required {
            return Err(format!(
                "Insufficient spendable balance at {} for MPP contribution + fee reserve: have {}, need {} ({} + {} fee)",
                mint_url_str,
                format_cashu_amount(spendable, &quote_unit),
                format_cashu_amount(required, &quote_unit),
                format_cashu_amount(quote_amount, &quote_unit),
                format_cashu_amount(fee_reserve, &quote_unit),
            ));
        }
        contributions.push(MppQuoteContribution {
            mint_url: mint_url_str.clone(),
            quote_id: quote.quote_id,
            amount: quote_amount,
            fee_reserve,
            unit: quote_unit,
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
        unit: norm_unit,
    })
}

fn spendable_proofs_for_mint_unit(mint_url: &str, unit: &str) -> Vec<ProofData> {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    tokens
        .iter()
        .filter(|t| {
            super::utils::mint_matches(&t.mint, mint_url)
                && normalize_cashu_unit(&t.unit) == norm_unit
        })
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .cloned()
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct MppLegSummary {
    total_paid: u64,
    total_fee: u64,
    paid_by_unit: std::collections::BTreeMap<String, (u64, u64)>,
    preimage: Option<String>,
    confirm_errors: Vec<String>,
    all_paid: bool,
    paid_legs: Vec<(String, String, String)>,
}

/// Summarize MPP leg results, counting ONLY `leg.paid == true` legs toward
/// `total_paid` and `total_fee` (unpaid `Pending` legs are excluded from NIP-60
/// spending history until they actually settle).
fn summarize_mpp_leg_results(
    leg_results: &[nostrblue_protocol::cashu_types::CashuMppLegResult],
) -> Result<MppLegSummary, String> {
    let mut total_paid = 0u64;
    let mut total_fee = 0u64;
    let mut paid_by_unit: std::collections::BTreeMap<String, (u64, u64)> =
        std::collections::BTreeMap::new();
    let mut preimage: Option<String> = None;
    let mut confirm_errors: Vec<String> = Vec::new();
    let mut all_paid = true;
    let mut paid_legs: Vec<(String, String, String)> = Vec::new();

    for leg in leg_results {
        if let Some(ref err) = leg.error {
            confirm_errors.push(err.clone());
            all_paid = false;
            continue;
        }
        if leg.paid {
            let norm_unit = normalize_cashu_unit(&leg.unit);
            log::info!(
                "MPP contribution from {} ({}): paid={}, fee={}",
                leg.mint_url,
                norm_unit,
                leg.amount,
                leg.fee_paid
            );
            total_paid = total_paid
                .checked_add(leg.amount)
                .ok_or("MPP total amount overflow")?;
            total_fee = total_fee
                .checked_add(leg.fee_paid)
                .ok_or("MPP total fee overflow")?;
            let entry = paid_by_unit.entry(norm_unit.clone()).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(leg.amount);
            entry.1 = entry.1.saturating_add(leg.fee_paid);
            if preimage.is_none() && leg.preimage.is_some() {
                preimage = leg.preimage.clone();
            }
            paid_legs.push((
                super::utils::normalize_mint_url(&leg.mint_url),
                leg.quote_id.clone(),
                norm_unit,
            ));
        } else {
            log::info!(
                "MPP contribution from {} (quote {}) not yet paid; excluding from paid history",
                leg.mint_url,
                leg.quote_id
            );
            all_paid = false;
        }
    }

    Ok(MppLegSummary {
        total_paid,
        total_fee,
        paid_by_unit,
        preimage,
        confirm_errors,
        all_paid,
        paid_legs,
    })
}

/// Execute MPP melts concurrently across mints via the Cashu engine.
pub async fn execute_mpp_melt(
    quote_contributions: Vec<MppQuoteContribution>,
) -> Result<MppMeltResult, String> {
    if !is_wallet_engine_ready() {
        return Err("Wallet not initialized".to_string());
    }
    let affected_mints: Vec<String> = quote_contributions
        .iter()
        .map(|c| super::utils::normalize_mint_url(&c.mint_url))
        .collect();
    let mut sorted_mints = affected_mints.clone();
    sorted_mints.sort();
    sorted_mints.dedup();
    let mut _mint_locks = Vec::with_capacity(sorted_mints.len());
    for mint_url in &sorted_mints {
        let guard = super::signals::try_acquire_mint_lock(mint_url)
            .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
        _mint_locks.push(guard);
    }
    type MintUnitEventSecretsMap = HashMap<(String, String), Vec<(String, Vec<String>)>>;
    let mut event_secrets_by_mint_unit: MintUnitEventSecretsMap = HashMap::new();
    for c in &quote_contributions {
        let norm_url = super::utils::normalize_mint_url(&c.mint_url);
        let norm_unit = normalize_cashu_unit(&c.unit);
        event_secrets_by_mint_unit
            .entry((norm_url.clone(), norm_unit.clone()))
            .or_insert_with(|| snapshot_mint_event_secrets(&norm_url, &norm_unit));
    }

    // Persist crash-recovery InFlightMeltRequests per `(norm_url, quote_id)` leg
    // BEFORE running the concurrent melt so multiple quotes on the same mint
    // never overwrite each other's tracking entries.
    let mut in_flight_tx_by_leg: HashMap<(String, String), String> = HashMap::new();
    let mut legs: Vec<CashuMppLegInput> = Vec::with_capacity(quote_contributions.len());
    for c in &quote_contributions {
        let norm_url = super::utils::normalize_mint_url(&c.mint_url);
        let norm_unit = normalize_cashu_unit(&c.unit);
        if is_auth_unit(&norm_unit) {
            return Err("NUT-22 auth unit cannot be melted via MPP".to_string());
        }
        let tx_id = format!("mpp_melt_{}", uuid::Uuid::new_v4());
        let in_flight = InFlightMeltRequest {
            transaction_id: tx_id.clone(),
            mint_url: norm_url.clone(),
            quote_id: c.quote_id.clone(),
            proofs_used: spendable_proofs_for_mint_unit(&norm_url, &norm_unit),
            amount: c.amount,
            fee_reserve: c.fee_reserve,
            unit: norm_unit.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        };
        if let Err(e) = persist_single_in_flight_request(&in_flight).await {
            for (_, prev_tx) in in_flight_tx_by_leg.drain() {
                remove_in_flight_melt_request(&prev_tx);
            }
            let _ = persist_in_flight_melt_requests().await;
            return Err(format!(
                "MPP: failed to persist recovery record for {}: {}",
                norm_url, e
            ));
        }
        add_in_flight_melt_request(in_flight);
        in_flight_tx_by_leg.insert((norm_url.clone(), c.quote_id.clone()), tx_id);
        legs.push(CashuMppLegInput {
            mint_url: norm_url,
            quote_id: c.quote_id.clone(),
            unit: norm_unit,
            amount: c.amount,
            fee_reserve: c.fee_reserve,
        });
    }

    let leg_results = match engine_client::call_cashu_engine_str(CashuWorkerRequest::ExecuteMppMelt {
        legs,
    })
    .await
    {
        Ok(CashuWorkerResponse::MppMeltResults { legs }) => legs,
        Ok(other) => {
            return Err(format!("Unexpected response executing MPP melt: {other:?}"));
        }
        Err(e) => {
            // Prepare failure rolls back all legs inside CashuEngineHost before any confirm runs.
            if e.starts_with("MPP prepare failed") || e.starts_with("MPP: wallet not found") {
                for (_, tx_id) in in_flight_tx_by_leg.drain() {
                    remove_in_flight_melt_request(&tx_id);
                }
                let _ = persist_in_flight_melt_requests().await;
            }
            return Err(e);
        }
    };

    let MppLegSummary {
        total_paid: _,
        total_fee,
        paid_by_unit,
        preimage,
        confirm_errors,
        all_paid,
        paid_legs,
    } = summarize_mpp_leg_results(&leg_results)?;

    if !paid_legs.is_empty() {
        let mut paid_unique_mint_units: Vec<(String, String)> = Vec::new();
        for (mint_url, quote_id, unit) in &paid_legs {
            let _ = remove_melt_quote_from_db(quote_id).await;
            if let Some(tx_id) = in_flight_tx_by_leg.remove(&(mint_url.clone(), quote_id.clone())) {
                remove_in_flight_melt_request(&tx_id);
            }
            let key = (mint_url.clone(), unit.clone());
            if !paid_unique_mint_units.contains(&key) {
                paid_unique_mint_units.push(key);
            }
        }
        let mut new_event_ids_by_unit: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut deleted_event_ids_by_unit: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut local_event_ids_to_replace: Vec<String> = Vec::new();
        let mut relay_event_ids_to_delete: Vec<String> = Vec::new();
        let mut new_tokens: Vec<TokenData> = Vec::new();
        let mut publish_failures = 0;
        for (mint_url, unit) in &paid_unique_mint_units {
            let event_secrets = event_secrets_by_mint_unit
                .get(&(mint_url.clone(), unit.clone()))
                .cloned()
                .unwrap_or_default();
            let event_ids_for_mint: Vec<String> =
                event_secrets.iter().map(|(id, _)| id.clone()).collect();
            local_event_ids_to_replace.extend(event_ids_for_mint);
            let MintNonSpentProofs {
                unspent,
                non_unspent,
                protected_secrets,
            } = get_non_spent_proofs_for_mint(mint_url, CashuCurrencyUnit::from_unit_str(unit))
                .await?;
            let retained_secrets: std::collections::HashSet<String> =
                unspent.iter().map(|p| p.secret.clone()).collect();
            let mut replacement_published = unspent.is_empty();
            if !unspent.is_empty() {
                let filtered_del: Vec<String> = safe_nip09_deletion_event_ids(
                    &event_secrets,
                    &retained_secrets,
                    &protected_secrets,
                    true,
                )
                .into_iter()
                .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
                .collect();
                match super::events::publish_token_event(
                    mint_url,
                    unit,
                    &unspent,
                    filtered_del,
                    None,
                )
                .await
                {
                    Ok(real_id) => {
                        log::info!(
                            "Queued MPP token event for {} ({}): {}",
                            mint_url,
                            unit,
                            real_id
                        );
                        replacement_published = !real_id.starts_with("pending_");
                        if replacement_published {
                            new_event_ids_by_unit
                                .entry(unit.clone())
                                .or_default()
                                .push(real_id.clone());
                        }
                        new_tokens.push(TokenData {
                            event_id: real_id,
                            mint: mint_url.clone(),
                            unit: unit.clone(),
                            proofs: unspent.clone(),
                            created_at: crate::platform::timestamp::now_secs(),
                        });
                    }
                    Err(e) => {
                        log::warn!(
                            "Cannot publish MPP token event for {} ({}) (preserving old relay events until orphan sync): {}",
                            mint_url,
                            unit,
                            e
                        );
                        let pending_id = format!("pending_{}", uuid::Uuid::new_v4());
                        new_tokens.push(TokenData {
                            event_id: pending_id,
                            mint: mint_url.clone(),
                            unit: unit.clone(),
                            proofs: unspent.clone(),
                            created_at: crate::platform::timestamp::now_secs(),
                        });
                        publish_failures += 1;
                    }
                }
            }
            new_tokens.extend(build_preserved_non_unspent_tokens(
                mint_url,
                unit,
                &event_secrets,
                &non_unspent,
                &protected_secrets,
            ));
            let safe_del = safe_nip09_deletion_event_ids(
                &event_secrets,
                &retained_secrets,
                &protected_secrets,
                replacement_published,
            );
            deleted_event_ids_by_unit
                .entry(unit.clone())
                .or_default()
                .extend(safe_del.iter().cloned());
            relay_event_ids_to_delete.extend(safe_del);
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
                .peek()
                .available;
            log::info!(
                "MPP melt: local state updated. New sat balance: {} sats",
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
        for (unit, (unit_paid, unit_fee)) in paid_by_unit {
            let created = new_event_ids_by_unit.remove(&unit).unwrap_or_default();
            let destroyed: Vec<String> = deleted_event_ids_by_unit
                .remove(&unit)
                .unwrap_or_default()
                .into_iter()
                .filter(|id| EventId::from_hex(id).is_ok())
                .collect();
            if let Err(e) = create_history_event_with_type_and_unit(
                "out",
                unit_paid.saturating_add(unit_fee),
                &unit,
                created,
                destroyed,
                Some("mpp_lightning_melt"),
                None,
            )
            .await
            {
                log::warn!("Failed to create MPP history event ({}): {}", unit, e);
            }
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

/// Check if a mint supports MPP (NUT-15) for a specific currency unit.
pub async fn mint_supports_mpp_unit(mint_url: &str, unit: &str) -> bool {
    let norm_mint = super::utils::normalize_mint_url(mint_url);
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return false;
    }
    if super::signals::peek_mint_capabilities(&norm_mint).is_none() {
        let _ = mint_supports_mpp(&norm_mint).await;
    }
    if let Some(caps) = super::signals::peek_mint_capabilities(&norm_mint)
        && !caps.mpp_methods.is_empty()
    {
        return caps
            .mpp_methods
            .iter()
            .any(|(method, u)| method == "bolt11" && normalize_cashu_unit(u) == norm_unit);
    }
    norm_unit == "sat" && mint_supports_mpp(&norm_mint).await
}

/// Check if a mint supports MPP (NUT-15) with caching.
pub async fn mint_supports_mpp(mint_url: &str) -> bool {
    let now = crate::platform::timestamp::now_millis() as f64;
    {
        let cache = MINT_MPP_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((timestamp, supports)) = cache.get(mint_url)
            && now - timestamp < MINT_INFO_CACHE_TTL_MS
        {
            return *supports;
        }
    }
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

async fn fetch_mint_mpp_support(mint_url: &str) -> Option<bool> {
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    let norm_mint = super::utils::normalize_mint_url(mint_url);
    match engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
        mint_url: norm_mint.clone(),
        read_only: true,
        proxy_url,
    })
    .await
    {
        Ok(CashuWorkerResponse::MintInfo { info: Some(info) }) => {
            super::signals::set_mint_capabilities(&norm_mint, &info);
            Some(info.supports_mpp)
        }
        Ok(CashuWorkerResponse::MintInfo { info: None }) => Some(false),
        Ok(_) => None,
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
        let include = vec![
            "https://mint-a.example".to_string(),
            "https://mint-b.example/".to_string(),
        ];
        let alloc = allocate_mpp_balances(balances.clone(), 150, Some(&include)).unwrap();
        assert_eq!(alloc.len(), 2);
        assert_eq!(alloc[0].1, 99);
        assert_eq!(alloc[1].1, 51);

        let exact = allocate_mpp_balances(balances, 200, Some(&include)).unwrap();
        assert_eq!(exact[0].1 + exact[1].1, 200);
    }

    #[test]
    fn summarize_mpp_leg_results_excludes_unpaid_pending_legs_from_history_totals() {
        use nostrblue_protocol::cashu_types::CashuMppLegResult;

        let legs = vec![
            CashuMppLegResult {
                mint_url: "https://mint-a.example/".into(),
                quote_id: "q-paid".into(),
                unit: "sat".into(),
                paid: true,
                amount: 100,
                fee_paid: 2,
                preimage: Some("preimage-hex".into()),
                error: None,
                proofs_used: Vec::new(),
            },
            CashuMppLegResult {
                mint_url: "https://mint-b.example".into(),
                quote_id: "q-pending".into(),
                unit: "sat".into(),
                paid: false,
                amount: 50,
                fee_paid: 3,
                preimage: None,
                error: None,
                proofs_used: Vec::new(),
            },
            CashuMppLegResult {
                mint_url: "https://mint-a.example".into(),
                quote_id: "q-paid-2".into(),
                unit: "sat".into(),
                paid: true,
                amount: 25,
                fee_paid: 1,
                preimage: None,
                error: None,
                proofs_used: Vec::new(),
            },
        ];

        let summary = summarize_mpp_leg_results(&legs).expect("summarize mpp legs");
        assert!(!summary.all_paid);
        assert!(summary.confirm_errors.is_empty());
        assert_eq!(summary.total_paid, 125);
        assert_eq!(summary.total_fee, 3);
        assert_eq!(summary.preimage.as_deref(), Some("preimage-hex"));
        assert_eq!(
            summary.paid_legs,
            vec![
                (
                    "https://mint-a.example".to_string(),
                    "q-paid".to_string(),
                    "sat".to_string(),
                ),
                (
                    "https://mint-a.example".to_string(),
                    "q-paid-2".to_string(),
                    "sat".to_string(),
                ),
            ]
        );
    }

    #[test]
    fn in_flight_leg_map_distinguishes_multiple_quotes_on_same_mint() {
        let mut by_leg: HashMap<(String, String), String> = HashMap::new();
        let mint = super::super::utils::normalize_mint_url("https://mint-a.example/");
        by_leg.insert((mint.clone(), "q1".into()), "tx-1".into());
        by_leg.insert((mint.clone(), "q2".into()), "tx-2".into());
        assert_eq!(by_leg.len(), 2);
        assert_eq!(by_leg.remove(&(mint.clone(), "q1".into())), Some("tx-1".into()));
        assert_eq!(by_leg.get(&(mint, "q2".into())), Some(&"tx-2".to_string()));
    }
}
