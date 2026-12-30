//! NUT-30: on-chain Bitcoin deposit and withdrawal.
use super::engine_client;
use super::internal::ensure_mint_in_engine;
use super::lightning::melt_tokens;
use super::proofs::dto_to_proof_data;
use super::signals::{PENDING_MELT_QUOTES, PENDING_MINT_QUOTES};
use super::types::{
    MeltQuoteInfo, MintQuoteInfo, PendingMeltQuotesStoreStoreExt, PendingMintQuotesStoreStoreExt,
};
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    CashuOnchainFeeOptionDto, CashuWorkerRequest, CashuWorkerResponse,
};

#[derive(Debug, Clone)]
pub struct OnchainDepositQuote {
    pub quote_id: String,
    pub mint_url: String,
    pub address: String,
    pub amount: Option<u64>,
    pub expiry: u64,
}

#[derive(Debug, Clone, Default)]
pub struct OnchainDepositStatus {
    pub state: String,
    pub amount_paid: u64,
    pub amount_issued: u64,
    pub mintable_sats: u64,
    pub expiry: u64,
}

/// NUT-30 on-chain deposit quotes are reusable while unexpired (`expiry == 0`
/// means no expiry). Only prune from `PENDING_MINT_QUOTES` once expired with
/// no unminted balance remaining.
fn should_prune_onchain_deposit_quote(status: &OnchainDepositStatus, now_secs: u64) -> bool {
    status.expiry > 0 && status.expiry <= now_secs && status.amount_paid <= status.amount_issued
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnchainFeeOption {
    pub quote_id: String,
    pub fee_index: u64,
    pub fee_reserve_sats: u64,
    pub estimated_blocks: u32,
}

/// Create an on-chain deposit quote.
pub async fn create_onchain_deposit_quote(
    mint_url: &str,
    amount_sats: Option<u64>,
) -> Result<OnchainDepositQuote, String> {
    ensure_mint_in_engine(mint_url).await?;
    let quote = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::CreateOnchainDepositQuote {
            mint_url: super::utils::normalize_mint_url(mint_url),
            unit: "sat".to_string(),
            amount: amount_sats,
        },
    )
    .await
    .map_err(|e| format!("Failed to create on-chain deposit quote: {}", e))?
    {
        CashuWorkerResponse::MintQuote { quote } => quote,
        other => {
            return Err(format!(
                "Unexpected response creating on-chain deposit quote: {other:?}"
            ));
        }
    };
    let deposit = OnchainDepositQuote {
        quote_id: quote.quote_id,
        mint_url: mint_url.to_string(),
        address: quote.invoice,
        amount: quote.amount,
        expiry: quote.expiry,
    };
    PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .push(MintQuoteInfo {
            quote_id: deposit.quote_id.clone(),
            invoice: deposit.address.clone(),
            amount: deposit.amount.unwrap_or(0),
            unit: "sat".to_string(),
            expiry: Some(deposit.expiry),
            mint_url: deposit.mint_url.clone(),
        });
    Ok(deposit)
}

/// Check an on-chain deposit quote's confirmation progress.
pub async fn check_onchain_deposit(
    mint_url: &str,
    quote_id: &str,
) -> Result<OnchainDepositStatus, String> {
    ensure_mint_in_engine(mint_url).await?;
    let quote =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckOnchainDeposit {
            mint_url: super::utils::normalize_mint_url(mint_url),
            quote_id: quote_id.to_string(),
            unit: Some("sat".to_string()),
        })
        .await
        .map_err(|e| format!("Failed to check on-chain deposit: {}", e))?
        {
            CashuWorkerResponse::MintQuote { quote } => quote,
            other => {
                return Err(format!(
                    "Unexpected response checking on-chain deposit: {other:?}"
                ));
            }
        };
    Ok(OnchainDepositStatus {
        state: format!("{:?}", quote.state),
        amount_paid: quote.amount_paid,
        amount_issued: quote.amount_issued,
        mintable_sats: quote.amount_paid.saturating_sub(quote.amount_issued),
        expiry: quote.expiry,
    })
}

/// Validate an optional caller-supplied ceiling against a quote's mintable
/// on-chain balance. CDK 0.18 always mints the full confirmed mintable amount,
/// so fail closed before issuing if the deposit exceeds `max_sats` (or if
/// `max_sats == Some(0)`).
fn validate_onchain_mint_ceiling(
    mintable_sats: u64,
    max_sats: Option<u64>,
) -> Result<(), String> {
    if let Some(limit) = max_sats {
        if limit == 0 {
            return Err("On-chain mint ceiling must be greater than 0 sats".to_string());
        }
        if mintable_sats > limit {
            return Err(format!(
                "Confirmed on-chain deposit ({mintable_sats} sats) exceeds requested ceiling ({limit} sats); partial on-chain minting is not supported"
            ));
        }
    }
    Ok(())
}

/// Mint ecash for a confirmed on-chain deposit. Returns sats minted.
///
/// When `max_sats` is `Some(limit)`, the confirmed mintable balance is checked
/// beforehand and minting fails closed if it exceeds `limit`.
pub async fn mint_onchain_deposit(
    mint_url: &str,
    quote_id: &str,
    max_sats: Option<u64>,
) -> Result<u64, String> {
    if max_sats == Some(0) {
        validate_onchain_mint_ceiling(0, max_sats)?;
    }
    let normalized_mint = super::utils::normalize_mint_url(mint_url);
    let _lock_guard = super::signals::try_acquire_mint_lock(&normalized_mint)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", normalized_mint))?;
    ensure_mint_in_engine(&normalized_mint).await?;
    if max_sats.is_some() {
        let status = check_onchain_deposit(&normalized_mint, quote_id).await?;
        validate_onchain_mint_ceiling(status.mintable_sats, max_sats)?;
    }
    let proofs = match engine_client::call_cashu_engine_str(CashuWorkerRequest::MintOnchainDeposit {
        mint_url: normalized_mint.clone(),
        quote_id: quote_id.to_string(),
        unit: Some("sat".to_string()),
    })
    .await
    .map_err(|e| format!("Failed to mint on-chain deposit: {}", e))?
    {
        CashuWorkerResponse::Proofs { proofs } => proofs,
        other => {
            return Err(format!(
                "Unexpected response minting on-chain deposit: {other:?}"
            ));
        }
    };
    let minted_sats: u64 = proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Minted amount overflow")?;
    if !proofs.is_empty() {
        let proof_data: Vec<super::types::ProofData> =
            proofs.iter().map(dto_to_proof_data).collect();
        let unit = "sat".to_string();
        match super::events::publish_orphaned_proofs_event(&normalized_mint, &proof_data, &unit)
            .await
        {
            Ok(event_id) => {
                log::info!(
                    "Published NIP-60 token event {} for on-chain deposit ({} sats)",
                    event_id,
                    minted_sats
                );
            }
            Err(e) => {
                log::warn!(
                    "Failed to publish NIP-60 event for on-chain deposit ({} sats): {}. Storing local placeholder for orphan sync.",
                    minted_sats,
                    e
                );
                let pending_id = format!("pending_{}", uuid::Uuid::new_v4());
                let token_data = super::types::TokenData {
                    event_id: pending_id.clone(),
                    mint: normalized_mint.clone(),
                    unit,
                    proofs: proof_data.clone(),
                    created_at: crate::platform::timestamp::now_secs(),
                };
                if let Err(err) = super::signals::atomic_token_update(|tokens| {
                    tokens.push(token_data);
                    Ok(())
                }) {
                    log::warn!("Failed to record local on-chain token placeholder: {}", err);
                } else {
                    super::proofs::register_proofs_in_event_map(&pending_id, &proof_data);
                    super::signals::update_wallet_balances();
                }
            }
        }
        if let Ok(status) = check_onchain_deposit(&normalized_mint, quote_id).await
            && should_prune_onchain_deposit_quote(&status, crate::platform::timestamp::now_secs())
        {
            PENDING_MINT_QUOTES
                .resolve()
                .data()
                .write()
                .retain(|q| q.quote_id != quote_id);
        }
        if let Err(e) =
            crate::stores::cashu_cdk_bridge::sync_wallet_state_for_mint(&normalized_mint).await
        {
            log::warn!("Failed to sync wallet state after on-chain deposit mint: {}", e);
        }
    }
    Ok(minted_sats)
}

/// Validate a BTC address (any network — testnet/regtest mints included).
pub fn validate_btc_address(address: &str) -> bool {
    use std::str::FromStr;
    bitcoin::Address::from_str(address).is_ok()
}

/// Fetch the mint's on-chain withdrawal fee menu for `amount_sats` to `address`.
pub async fn onchain_withdraw_fee_options(
    mint_url: &str,
    address: &str,
    amount_sats: u64,
) -> Result<Vec<OnchainFeeOption>, String> {
    if !validate_btc_address(address) {
        return Err("Invalid Bitcoin address".to_string());
    }
    ensure_mint_in_engine(mint_url).await?;
    let options = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::GetOnchainMeltFeeOptions {
            mint_url: super::utils::normalize_mint_url(mint_url),
            unit: "sat".to_string(),
            address: address.to_string(),
            amount_sats,
        },
    )
    .await
    .map_err(|e| format!("Failed to fetch on-chain fee options: {}", e))?
    {
        CashuWorkerResponse::OnchainFeeOptions { options } => options,
        other => {
            return Err(format!(
                "Unexpected response fetching on-chain fee options: {other:?}"
            ));
        }
    };
    Ok(options
        .into_iter()
        .map(|q| OnchainFeeOption {
            quote_id: q.quote_id,
            fee_index: q.fee_index,
            fee_reserve_sats: q.fee_reserve_sats,
            estimated_blocks: q.estimated_blocks,
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnchainWithdrawResult {
    pub paid: bool,
    pub outpoint: Option<String>,
    pub amount_sats: u64,
    pub fee_paid_sats: u64,
}

/// Execute an on-chain withdrawal with the selected fee option.
pub async fn withdraw_onchain(
    mint_url: &str,
    address: &str,
    amount_sats: u64,
    fee_option: &OnchainFeeOption,
) -> Result<OnchainWithdrawResult, String> {
    ensure_mint_in_engine(mint_url).await?;
    let selected = match engine_client::call_cashu_engine_str(
        CashuWorkerRequest::SelectOnchainMeltQuote {
            mint_url: super::utils::normalize_mint_url(mint_url),
            unit: "sat".to_string(),
            address: address.to_string(),
            amount_sats,
            fee_option: CashuOnchainFeeOptionDto {
                quote_id: fee_option.quote_id.clone(),
                fee_index: fee_option.fee_index,
                fee_reserve_sats: fee_option.fee_reserve_sats,
                estimated_blocks: fee_option.estimated_blocks,
            },
        },
    )
    .await?
    {
        CashuWorkerResponse::MeltQuote { quote } => quote,
        other => {
            return Err(format!(
                "Unexpected response selecting on-chain melt quote: {other:?}"
            ));
        }
    };
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .push(MeltQuoteInfo::from_dto(&selected));
    let melt_result = melt_tokens(mint_url.to_string(), selected.quote_id.clone()).await;
    match melt_result {
        Ok(super::lightning::MeltExecutionOutcome::Paid { preimage, fee_paid }) => {
            Ok(OnchainWithdrawResult {
                paid: true,
                outpoint: preimage,
                amount_sats,
                fee_paid_sats: fee_paid,
            })
        }
        Ok(super::lightning::MeltExecutionOutcome::Pending { fee_reserve, .. }) => {
            Ok(OnchainWithdrawResult {
                paid: false,
                outpoint: None,
                amount_sats,
                fee_paid_sats: fee_reserve,
            })
        }
        Ok(super::lightning::MeltExecutionOutcome::Ambiguous { reason, .. }) => Err(format!(
            "Withdrawal status uncertain (do not retry until recovery completes): {reason}"
        )),
        Ok(super::lightning::MeltExecutionOutcome::Failed { reason }) => {
            super::signals::remove_melt_quote(&selected.quote_id);
            Err(reason)
        }
        Err(reason) => {
            super::signals::remove_melt_quote(&selected.quote_id);
            Err(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onchain_deposit_quote_is_retained_while_unexpired_or_unminted() {
        let now = 1_750_000_000u64;
        // Unexpired deposit address after first mint -> MUST KEEP
        assert!(!should_prune_onchain_deposit_quote(
            &OnchainDepositStatus {
                state: "Issued".into(),
                amount_paid: 50_000,
                amount_issued: 50_000,
                mintable_sats: 0,
                expiry: now + 86_400,
            },
            now
        ));
        // Non-expiring deposit address (expiry == 0) -> MUST KEEP
        assert!(!should_prune_onchain_deposit_quote(
            &OnchainDepositStatus {
                state: "Issued".into(),
                amount_paid: 50_000,
                amount_issued: 50_000,
                mintable_sats: 0,
                expiry: 0,
            },
            now
        ));
        // Expired deposit address with unminted sats -> MUST KEEP
        assert!(!should_prune_onchain_deposit_quote(
            &OnchainDepositStatus {
                state: "Paid".into(),
                amount_paid: 80_000,
                amount_issued: 50_000,
                mintable_sats: 30_000,
                expiry: now - 1,
            },
            now
        ));
        // Expired and fully issued -> PRUNE
        assert!(should_prune_onchain_deposit_quote(
            &OnchainDepositStatus {
                state: "Issued".into(),
                amount_paid: 50_000,
                amount_issued: 50_000,
                mintable_sats: 0,
                expiry: now - 1,
            },
            now
        ));
    }

    #[test]
    fn onchain_mint_ceiling_enforces_limit_and_rejects_zero() {
        assert!(validate_onchain_mint_ceiling(100_000, None).is_ok());
        assert!(validate_onchain_mint_ceiling(50_000, Some(50_000)).is_ok());
        assert!(validate_onchain_mint_ceiling(10_000, Some(50_000)).is_ok());
        let zero_err = validate_onchain_mint_ceiling(0, Some(0)).unwrap_err();
        assert!(zero_err.contains("greater than 0"), "unexpected error: {zero_err}");
        let over_err = validate_onchain_mint_ceiling(50_001, Some(50_000)).unwrap_err();
        assert!(
            over_err.contains("50001") && over_err.contains("50000"),
            "unexpected error: {over_err}"
        );
    }
}
