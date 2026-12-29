//! Multi-path payments (MPP)
//!
//! Functions for splitting payments across multiple mints (NUT-15).
use super::engine_client;
use super::internal::{
    build_preserved_non_unspent_tokens, get_non_spent_proofs_for_mint, remove_melt_quote_from_db,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, MintNonSpentProofs,
};
use super::lightning::create_history_event_with_type;
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, WALLET_TOKENS,
};
use super::types::{InFlightMeltRequest, ProofData, ProofState, TokenData, WalletTokensStoreStoreExt};
use crate::stores::cashu_cdk_bridge::{is_wallet_engine_ready, sync_wallet_state_for_mints};
use dioxus::prelude::*;
use nostr::prelude::EventId;
use nostrblue_protocol::cashu_types::{
    CashuCurrencyUnit, CashuMppLegInput, CashuWorkerRequest, CashuWorkerResponse,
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
}

#[derive(Clone, Debug)]
pub struct MppQuoteInfo {
    pub contributions: Vec<MppQuoteContribution>,
    pub total_amount: u64,
    pub total_fee_reserve: u64,
}

#[derive(Clone, Debug)]
pub struct MppMeltResult {
    pub paid: bool,
    pub preimage: Option<String>,
    pub total_fee_paid: u64,
}

/// Get balance breakdown per mint (sat unit).
pub async fn get_balances_per_mint() -> Result<Vec<MintBalance>, String> {
    if !is_wallet_engine_ready() {
        return Err("Wallet not initialized".to_string());
    }
    let balances = match engine_client::call_cashu_engine_str(CashuWorkerRequest::GetBalances)
        .await
        .map_err(|e| format!("Failed to get balances: {}", e))?
    {
        CashuWorkerResponse::Balances { balances } => balances,
        other => return Err(format!("Unexpected response getting balances: {other:?}")),
    };
    Ok(balances
        .into_iter()
        .map(|(mint_url, balance)| MintBalance { mint_url, balance })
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
    let balances = get_balances_per_mint().await?;
    allocate_mpp_balances(balances, target_amount, include_mints.as_deref())
}

/// Create MPP melt quotes from multiple mints.
pub async fn create_mpp_melt_quotes(
    bolt11: String,
    mint_amounts: Vec<(String, u64)>,
) -> Result<MppQuoteInfo, String> {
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
    for (mint_url_str, amount) in &mint_amounts {
        let amount_msat = amount
            .checked_mul(1000)
            .ok_or("MPP quote amount overflow (msat)")?;
        let quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
            mint_url: super::utils::normalize_mint_url(mint_url_str),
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
        let fee_reserve = quote.fee_reserve;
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
            quote_id: quote.quote_id,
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

fn spendable_proofs_for_mint_sat(mint_url: &str) -> Vec<ProofData> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| super::utils::mint_matches(&t.mint, mint_url) && t.unit == "sat")
        .flat_map(|t| t.proofs.iter())
        .filter(|p| p.state == ProofState::Unspent)
        .cloned()
        .collect()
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
    let event_secrets_by_mint: HashMap<String, Vec<(String, Vec<String>)>> = affected_mints
        .iter()
        .map(|mint_url| (mint_url.clone(), snapshot_mint_event_secrets(mint_url, "sat")))
        .collect();

    // Persist crash-recovery InFlightMeltRequests per leg BEFORE running the concurrent melt.
    let mut in_flight_tx_by_mint: HashMap<String, (String, String)> = HashMap::new();
    let mut legs: Vec<CashuMppLegInput> = Vec::with_capacity(quote_contributions.len());
    for c in &quote_contributions {
        let norm_url = super::utils::normalize_mint_url(&c.mint_url);
        let tx_id = format!("mpp_melt_{}", uuid::Uuid::new_v4());
        let in_flight = InFlightMeltRequest {
            transaction_id: tx_id.clone(),
            mint_url: norm_url.clone(),
            quote_id: c.quote_id.clone(),
            proofs_used: spendable_proofs_for_mint_sat(&norm_url),
            amount: c.amount,
            fee_reserve: c.fee_reserve,
            created_at: crate::platform::timestamp::now_secs(),
        };
        if let Err(e) = persist_single_in_flight_request(&in_flight).await {
            for (_, (prev_tx, _)) in in_flight_tx_by_mint.drain() {
                remove_in_flight_melt_request(&prev_tx);
            }
            let _ = persist_in_flight_melt_requests().await;
            return Err(format!(
                "MPP: failed to persist recovery record for {}: {}",
                norm_url, e
            ));
        }
        add_in_flight_melt_request(in_flight);
        in_flight_tx_by_mint.insert(norm_url.clone(), (tx_id, c.quote_id.clone()));
        legs.push(CashuMppLegInput {
            mint_url: norm_url,
            quote_id: c.quote_id.clone(),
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
                for (_, (tx_id, _)) in in_flight_tx_by_mint.drain() {
                    remove_in_flight_melt_request(&tx_id);
                }
                let _ = persist_in_flight_melt_requests().await;
            }
            return Err(e);
        }
    };

    let mut total_paid = 0u64;
    let mut total_fee = 0u64;
    let mut preimage: Option<String> = None;
    let mut confirm_errors: Vec<String> = Vec::new();
    let mut all_paid = true;
    let mut paid_mints: Vec<(String, String)> = Vec::new();

    for leg in &leg_results {
        if let Some(ref err) = leg.error {
            confirm_errors.push(err.clone());
            all_paid = false;
            continue;
        }
        log::info!(
            "MPP contribution from {}: paid={}, fee={}",
            leg.mint_url,
            leg.amount,
            leg.fee_paid
        );
        total_paid = total_paid
            .checked_add(leg.amount)
            .ok_or("MPP total amount overflow")?;
        total_fee = total_fee
            .checked_add(leg.fee_paid)
            .ok_or("MPP total fee overflow")?;
        if preimage.is_none() && leg.preimage.is_some() {
            preimage = leg.preimage.clone();
        }
        if leg.paid {
            paid_mints.push((
                super::utils::normalize_mint_url(&leg.mint_url),
                leg.quote_id.clone(),
            ));
        } else {
            all_paid = false;
        }
    }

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
            } = get_non_spent_proofs_for_mint(mint_url, CashuCurrencyUnit::Sat).await?;
            let mut replacement_published = unspent.is_empty();
            if !unspent.is_empty() {
                let filtered_del: Vec<String> = event_ids_for_mint
                    .iter()
                    .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
                    .cloned()
                    .collect();
                match super::events::publish_token_event(
                    mint_url,
                    "sat",
                    &unspent,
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
                            proofs: unspent.clone(),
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
                            proofs: unspent.clone(),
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
                unspent.iter().map(|p| p.secret.clone()).collect();
            let safe_del = safe_nip09_deletion_event_ids(
                &event_secrets,
                &retained_secrets,
                &protected_secrets,
                replacement_published,
            );
            relay_event_ids_to_delete.extend(safe_del);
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

    match engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
        mint_url: super::utils::normalize_mint_url(mint_url),
        read_only: true,
        proxy_url,
    })
    .await
    {
        Ok(CashuWorkerResponse::MintInfo { info: Some(info) }) => Some(info.supports_mpp),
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
}
