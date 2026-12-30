//! Lightning integration
//!
//! Functions for mint/melt operations (lightning topup and withdrawal).
use super::engine_client;
use super::events::{publish_quote_event_with_unit, sign_event_builder_with_signer};
use super::internal::{
    build_preserved_non_unspent_tokens, cleanup_spent_proofs_internal, ensure_mint_in_engine,
    is_token_spent_error_string, remove_melt_quote_from_db, remove_mint_quote_from_db,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, MintNonSpentProofs,
};
use super::proofs::{dto_to_proof_data, proof_data_to_dto, register_proofs_in_event_map};
use super::recovery::is_quote_about_to_expire;
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, try_acquire_mint_lock, MELT_PROGRESS, PENDING_MELT_QUOTES,
    PENDING_MINT_QUOTES, WALLET_TOKENS,
};
use super::types::{
    InFlightMeltRequest, MeltProgress, MeltQuoteInfo, MeltQuoteState, MintQuoteInfo,
    MintQuoteState, PendingMeltQuotesStoreStoreExt, PendingMintQuotesStoreStoreExt, ProofData,
    TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{auth_store, cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::{EventId, Kind, PublicKey};
use nostr_sdk::client::Client;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, is_auth_unit, normalize_cashu_unit, CashuMeltOutcomeDto, CashuProofDto,
    CashuProofInfoDto, CashuWorkerRequest, CashuWorkerResponse,
};
use std::collections::HashSet;

async fn send_signed_builder(
    _client: &Client,
    event: &nostr::event::Event,
) -> Result<EventId, String> {
    Ok(crate::stores::publish_queue::enqueue_and_return_id(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        std::collections::HashMap::new(),
    )
    .await)
}

/// Create a mint quote (request lightning invoice to receive sats).
pub async fn create_mint_quote(
    mint_url: String,
    amount_sats: u64,
    description: Option<String>,
) -> Result<MintQuoteInfo, String> {
    create_mint_quote_unit(mint_url, "sat", amount_sats, description).await
}

/// Create a mint quote for any spendable currency unit supported by the mint
/// (e.g. `"sat"`, `"usd"`, `"eur"`, `"msat"`).
pub async fn create_mint_quote_unit(
    mint_url: String,
    unit: &str,
    amount: u64,
    description: Option<String>,
) -> Result<MintQuoteInfo, String> {
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be minted via Lightning".to_string());
    }
    log::info!(
        "Creating mint quote for {} at {}",
        format_cashu_amount(amount, &norm_unit),
        mint_url
    );
    ensure_mint_in_engine(&mint_url).await?;
    let quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMintQuote {
        mint_url: normalize_mint_url(&mint_url),
        unit: norm_unit.clone(),
        amount,
        description,
    })
    .await
    .map_err(|e| format!("Failed to create mint quote: {}", e))?
    {
        CashuWorkerResponse::MintQuote { quote } => quote,
        other => return Err(format!("Unexpected response creating mint quote: {other:?}")),
    };
    log::info!("Mint quote created: {} ({})", quote.quote_id, quote.unit);
    let quote_info = MintQuoteInfo::from_dto(&quote);
    PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    match publish_quote_event_with_unit(&quote.quote_id, &mint_url, &quote_info.unit, 14).await {
        Ok(event_id) => {
            log::info!("Quote event published: {}", event_id);
        }
        Err(e) => {
            log::warn!("Failed to publish quote event: {}", e);
        }
    }
    Ok(quote_info)
}

/// Check mint quote payment status (resolving unit from localstore / pending quote table).
pub async fn check_mint_quote_status(
    mint_url: String,
    quote_id: String,
) -> Result<MintQuoteState, String> {
    check_mint_quote_status_unit(mint_url, quote_id, None).await
}

/// Check mint quote payment status with an optional unit hint.
pub async fn check_mint_quote_status_unit(
    mint_url: String,
    quote_id: String,
    unit_hint: Option<String>,
) -> Result<MintQuoteState, String> {
    log::info!("Checking mint quote status: {}", quote_id);
    ensure_mint_in_engine(&mint_url).await?;
    let resolved_unit = unit_hint
        .or_else(|| super::signals::find_mint_quote(&quote_id).map(|q| q.unit))
        .map(|u| normalize_cashu_unit(&u));
    let quote =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckMintQuoteStatus {
            mint_url: normalize_mint_url(&mint_url),
            quote_id: quote_id.clone(),
            unit: resolved_unit,
            key_search_method: None,
        })
        .await
        .map_err(|e| format!("Failed to check mint quote status: {}", e))?
        {
            CashuWorkerResponse::MintQuote { quote } => quote,
            other => {
                return Err(format!(
                    "Unexpected response checking mint quote status: {other:?}"
                ));
            }
        };
    log::info!("Quote {} status: {:?}", quote_id, quote.state);
    Ok(quote.state)
}

/// Mint tokens from a paid quote (returns minor-unit amount in the quote's unit).
pub async fn mint_tokens_from_quote(mint_url: String, quote_id: String) -> Result<u64, String> {
    mint_tokens_from_quote_with_unit(mint_url, quote_id, None)
        .await
        .map(|(amount, _)| amount)
}

/// Mint tokens from a paid quote and return `(amount_minted, normalized_unit)`.
pub async fn mint_tokens_from_quote_with_unit(
    mint_url: String,
    quote_id: String,
    unit_hint: Option<String>,
) -> Result<(u64, String), String> {
    let mint_url = normalize_mint_url(&mint_url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    log::info!("Minting tokens from quote: {}", quote_id);
    ensure_mint_in_engine(&mint_url).await?;
    let resolved_hint = unit_hint
        .or_else(|| super::signals::find_mint_quote(&quote_id).map(|q| q.unit))
        .map(|u| normalize_cashu_unit(&u));
    let quote_response =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckMintQuoteStatus {
            mint_url: mint_url.clone(),
            quote_id: quote_id.clone(),
            unit: resolved_hint.clone(),
            key_search_method: None,
        })
        .await
        .map_err(|e| format!("Failed to fetch quote state: {}", e))?
        {
            CashuWorkerResponse::MintQuote { quote } => quote,
            other => {
                return Err(format!(
                    "Unexpected response checking mint quote state: {other:?}"
                ));
            }
        };
    let quote_unit = normalize_cashu_unit(&quote_response.unit);
    if is_auth_unit(&quote_unit) {
        return Err("NUT-22 auth unit cannot be minted into spendable wallet".to_string());
    }
    log::info!(
        "Quote state: {:?}, amount: {:?}, unit: {}, expiry: {:?}",
        quote_response.state,
        quote_response.amount,
        quote_unit,
        quote_response.expiry
    );
    match quote_response.state {
        MintQuoteState::Paid => {}
        MintQuoteState::Issued => {
            return Err(
                "Quote has already been minted. Tokens were already issued for this payment."
                    .to_string(),
            );
        }
        MintQuoteState::Unpaid => {
            if is_quote_about_to_expire(Some(quote_response.expiry)) {
                return Err(format!(
                    "Mint quote {} has expired or is expiring soon. Please create a new quote.",
                    quote_id,
                ));
            }
            return Err(
                "Quote has not been paid yet. Please pay the lightning invoice first.".to_string(),
            );
        }
    }
    log::info!("Quote is paid, proceeding to mint {} tokens", quote_unit);
    let minted_dtos = match engine_client::call_cashu_engine_str(CashuWorkerRequest::MintFromQuote {
        mint_url: mint_url.clone(),
        quote_id: quote_id.clone(),
        unit: Some(quote_unit.clone()),
    })
    .await
    {
        Ok(CashuWorkerResponse::Proofs { proofs }) => {
            log::info!("Mint succeeded, received {} proofs", proofs.len());
            proofs
        }
        Ok(other) => {
            return Err(format!("Unexpected response minting quote: {other:?}"));
        }
        Err(error_msg) => {
            log::error!("Mint failed: {}", error_msg);
            let drop_record = match check_mint_quote_status_unit(
                mint_url.clone(),
                quote_id.clone(),
                Some(quote_unit.clone()),
            )
            .await
            {
                Ok(MintQuoteState::Unpaid | MintQuoteState::Issued) => true,
                Ok(MintQuoteState::Paid) => false,
                Err(check_err) => {
                    log::warn!(
                        "Could not re-check mint quote {} after the failure ({}); keeping it for recovery",
                        quote_id,
                        check_err
                    );
                    false
                }
            };
            if drop_record {
                if let Err(cleanup_err) = remove_mint_quote_from_db(&quote_id).await {
                    log::warn!("Failed to remove mint quote after error: {}", cleanup_err);
                }
                PENDING_MINT_QUOTES
                    .resolve()
                    .data()
                    .write()
                    .retain(|q| q.quote_id != quote_id);
            }
            if error_msg.contains("missing field `signatures`") {
                return Err(format!(
                    "Mint returned an error. The quote has been cleaned up. \
                    Please generate a NEW invoice and try again. Error: {}",
                    error_msg,
                ));
            }
            return Err(format!("Failed to mint tokens: {}", error_msg));
        }
    };
    let amount_minted: u64 = minted_dtos
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Minted amount overflow")?;
    log::info!(
        "Minted {}",
        format_cashu_amount(amount_minted, &quote_unit)
    );
    let proof_data: Vec<ProofData> = minted_dtos.iter().map(dto_to_proof_data).collect();
    let signed_event =
        super::events::sign_token_event(&mint_url, &quote_unit, &proof_data, vec![]).await?;
    let published_event_id = match nostr_client::get_client() {
        Some(client) => match send_signed_builder(&client, &signed_event).await {
            Ok(event_id) => {
                log::info!("Queued minted token event: {}", event_id);
                Some(event_id.to_hex())
            }
            Err(error) => {
                log::warn!("Failed to queue minted token event: {}", error);
                None
            }
        },
        None => {
            log::warn!("Client not initialized during mint finalization; token event not queued");
            None
        }
    };
    let stored_event_id = published_event_id.clone().unwrap_or_else(|| {
        log::warn!(
            "Token event for mint at {} was not queued; storing a placeholder id",
            mint_url
        );
        format!("pending_{}", uuid::Uuid::new_v4())
    });
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.push(TokenData {
            event_id: stored_event_id.clone(),
            mint: mint_url.clone(),
            unit: quote_unit.clone(),
            proofs: proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
    }
    register_proofs_in_event_map(&stored_event_id, &proof_data);
    super::signals::update_wallet_balances();
    if let Some(event_id) = published_event_id
        && let Err(error) = create_history_event_with_type_and_unit(
            "in",
            amount_minted,
            &quote_unit,
            vec![event_id],
            vec![],
            Some("lightning_mint"),
            None,
        )
        .await
    {
        log::warn!(
            "Failed to publish mint history event for {} (event {}): {}",
            format_cashu_amount(amount_minted, &quote_unit),
            stored_event_id,
            error
        );
    }
    if let Err(e) = remove_mint_quote_from_db(&quote_id).await {
        log::warn!("Failed to remove mint quote from database: {}", e);
    }
    PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != quote_id);
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after mint: {}", e);
    }
    log::info!(
        "Mint complete: {}",
        format_cashu_amount(amount_minted, &quote_unit)
    );
    Ok((amount_minted, quote_unit))
}

/// Create a melt quote (request to pay a lightning invoice using `"sat"` proofs).
pub async fn create_melt_quote(mint_url: String, invoice: String) -> Result<MeltQuoteInfo, String> {
    create_melt_quote_unit(mint_url, "sat", invoice).await
}

/// Create a melt quote to pay a BOLT11 lightning invoice using proofs of `unit`
/// (e.g. `"sat"`, `"usd"`, `"eur"` via mint FX conversion).
pub async fn create_melt_quote_unit(
    mint_url: String,
    unit: &str,
    invoice: String,
) -> Result<MeltQuoteInfo, String> {
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be melted".to_string());
    }
    log::info!(
        "Creating {} melt quote for invoice at {}",
        norm_unit,
        mint_url
    );
    *MELT_PROGRESS.write() = Some(MeltProgress::CreatingQuote);
    ensure_mint_in_engine(&mint_url).await?;
    let quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
        mint_url: normalize_mint_url(&mint_url),
        unit: norm_unit.clone(),
        invoice,
        is_bolt12: false,
        amountless_msat: None,
        mpp_amount_msat: None,
    })
    .await
    {
        Ok(CashuWorkerResponse::MeltQuote { quote }) => quote,
        Ok(other) => {
            let err = format!("Unexpected response creating melt quote: {other:?}");
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: err.clone() });
            return Err(err);
        }
        Err(e) => {
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: e.clone() });
            return Err(format!("Failed to create melt quote: {}", e));
        }
    };
    let quote_info = MeltQuoteInfo::from_dto(&quote);
    log::info!(
        "Melt quote created: {} ({})",
        quote_info.quote_id,
        quote_info.unit
    );
    *MELT_PROGRESS.write() = Some(MeltProgress::QuoteCreated {
        quote_id: quote_info.quote_id.clone(),
        amount: quote_info.amount,
        fee_reserve: quote_info.fee_reserve,
        unit: quote_info.unit.clone(),
    });
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    Ok(quote_info)
}

/// Create a BOLT12 melt quote (pay a `lno1…` offer, NUT-25, `"sat"` unit).
#[cfg(feature = "cashu")]
pub async fn create_bolt12_melt_quote(
    mint_url: String,
    offer: String,
    amountless_msat: Option<u64>,
) -> Result<MeltQuoteInfo, String> {
    create_bolt12_melt_quote_unit(mint_url, "sat", offer, amountless_msat).await
}

/// Create a BOLT12 melt quote (pay a `lno1…` offer, NUT-25) using proofs of `unit`.
#[cfg(feature = "cashu")]
pub async fn create_bolt12_melt_quote_unit(
    mint_url: String,
    unit: &str,
    offer: String,
    amountless_msat: Option<u64>,
) -> Result<MeltQuoteInfo, String> {
    let norm_unit = normalize_cashu_unit(unit);
    if is_auth_unit(&norm_unit) {
        return Err("NUT-22 auth unit cannot be melted".to_string());
    }
    log::info!("Creating {} BOLT12 melt quote at {}", norm_unit, mint_url);
    *MELT_PROGRESS.write() = Some(MeltProgress::CreatingQuote);
    ensure_mint_in_engine(&mint_url).await?;
    let quote = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CreateMeltQuote {
        mint_url: normalize_mint_url(&mint_url),
        unit: norm_unit.clone(),
        invoice: offer,
        is_bolt12: true,
        amountless_msat,
        mpp_amount_msat: None,
    })
    .await
    {
        Ok(CashuWorkerResponse::MeltQuote { quote }) => quote,
        Ok(other) => {
            let err = format!("Unexpected response creating BOLT12 melt quote: {other:?}");
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: err.clone() });
            return Err(err);
        }
        Err(e) => {
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: e.clone() });
            return Err(format!("Failed to create BOLT12 melt quote: {}", e));
        }
    };
    let quote_info = MeltQuoteInfo::from_dto(&quote);
    log::info!(
        "BOLT12 melt quote created: {} ({})",
        quote_info.quote_id,
        quote_info.unit
    );
    *MELT_PROGRESS.write() = Some(MeltProgress::QuoteCreated {
        quote_id: quote_info.quote_id.clone(),
        amount: quote_info.amount,
        fee_reserve: quote_info.fee_reserve,
        unit: quote_info.unit.clone(),
    });
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    Ok(quote_info)
}

/// Check melt quote status.
pub async fn check_melt_quote_status(
    mint_url: String,
    quote_id: String,
) -> Result<MeltQuoteState, String> {
    log::info!("Checking melt quote status: {}", quote_id);
    ensure_mint_in_engine(&mint_url).await?;
    let unit_hint = PENDING_MELT_QUOTES
        .resolve()
        .data()
        .peek()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .map(|q| normalize_cashu_unit(&q.unit));
    let quote =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckMeltQuoteStatus {
            mint_url: normalize_mint_url(&mint_url),
            quote_id: quote_id.clone(),
            unit: unit_hint,
        })
        .await
        .map_err(|e| format!("Failed to check melt quote status: {}", e))?
        {
            CashuWorkerResponse::MeltQuote { quote } => quote,
            other => {
                return Err(format!(
                    "Unexpected response checking melt quote status: {other:?}"
                ));
            }
        };
    log::info!("Melt quote {} status: {:?}", quote_id, quote.state);
    Ok(quote.state)
}

/// Typed result of [`melt_tokens`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeltExecutionOutcome {
    Paid {
        preimage: Option<String>,
        fee_paid: u64,
    },
    Pending {
        quote_id: String,
        fee_reserve: u64,
    },
    Ambiguous {
        quote_id: String,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

/// Melt tokens to pay a lightning invoice (or NUT-30 on-chain quote).
pub async fn melt_tokens(
    mint_url: String,
    quote_id: String,
) -> Result<MeltExecutionOutcome, String> {
    let mint_url = normalize_mint_url(&mint_url);
    log::info!("Melting tokens to pay invoice via quote: {}", quote_id);
    *MELT_PROGRESS.write() = Some(MeltProgress::PreparingPayment);
    let _lock_guard = try_acquire_mint_lock(&mint_url).ok_or_else(|| {
        *MELT_PROGRESS.write() = Some(MeltProgress::Failed {
            error: format!("Another operation is in progress for mint: {}", mint_url),
        });
        format!("Another operation is in progress for mint: {}", mint_url)
    })?;
    let quote_info = PENDING_MELT_QUOTES
        .resolve()
        .data()
        .peek()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .cloned()
        .ok_or("Melt quote not found")?;
    let quote_unit = normalize_cashu_unit(&quote_info.unit);
    if is_auth_unit(&quote_unit) {
        return Err("NUT-22 auth unit cannot be melted".to_string());
    }
    if is_quote_about_to_expire(quote_info.expiry) {
        let error = format!(
            "Melt quote {} has expired or is expiring soon. Please create a new quote.",
            quote_id,
        );
        *MELT_PROGRESS.write() = Some(MeltProgress::Failed {
            error: error.clone(),
        });
        return Err(error);
    }
    let amount_needed = quote_info
        .amount
        .checked_add(quote_info.fee_reserve)
        .ok_or("Amount + fee overflow")?;
    let (all_proofs, _initial_event_ids) =
        get_proofs_and_events_for_mint_unit(&mint_url, &quote_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for this mint", quote_unit));
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Available balance overflow")?;
    if total_available < amount_needed {
        return Err(format!(
            "Insufficient funds. Need {} (amount: {}, fee: {}), have: {}",
            format_cashu_amount(amount_needed, &quote_unit),
            format_cashu_amount(quote_info.amount, &quote_unit),
            format_cashu_amount(quote_info.fee_reserve, &quote_unit),
            format_cashu_amount(total_available, &quote_unit),
        ));
    }
    *MELT_PROGRESS.write() = Some(MeltProgress::PayingInvoice);
    let tx_id = format!("melt_{}", uuid::Uuid::new_v4());
    let in_flight = InFlightMeltRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        quote_id: quote_id.clone(),
        proofs_used: all_proofs.clone(),
        amount: quote_info.amount,
        fee_reserve: quote_info.fee_reserve,
        unit: quote_unit.clone(),
        created_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = persist_single_in_flight_request(&in_flight).await {
        *MELT_PROGRESS.write() = Some(MeltProgress::Failed {
            error: format!("Failed to persist recovery data: {}", e),
        });
        return Err(format!(
            "Cannot proceed with melt: failed to persist recovery data. {}",
            e
        ));
    }
    add_in_flight_melt_request(in_flight.clone());
    let outcome = match super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_melt_with_retry(&mint_url, &quote_unit, &quote_id, all_proofs, amount_needed),
    )
    .await
    {
        Ok(result) => result,
        Err(e) => {
            match melt_outcome(&mint_url, &quote_id).await {
                MeltOutcome::Settled => {
                    *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: e.clone() });
                    if let Err(cleanup_err) = remove_melt_quote_from_db(&quote_id).await {
                        log::error!("Failed to remove settled melt quote: {}", cleanup_err);
                    }
                    PENDING_MELT_QUOTES
                        .resolve()
                        .data()
                        .write()
                        .retain(|q| q.quote_id != quote_id);
                    remove_in_flight_melt_request(&tx_id);
                    if let Err(persist_err) = persist_in_flight_melt_requests().await {
                        log::warn!(
                            "Failed to persist in-flight melt cleanup for tx_id={}: {} (state may diverge, recovery will handle on restart)",
                            tx_id,
                            persist_err
                        );
                    }
                    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;
                    return Ok(MeltExecutionOutcome::Failed { reason: e });
                }
                MeltOutcome::Paid => {
                    let mut recovered_preimage: Option<String> = None;
                    if let Ok(CashuWorkerResponse::MeltQuote { quote }) =
                        engine_client::call_cashu_engine_str(
                            CashuWorkerRequest::CheckMeltQuoteStatus {
                                mint_url: mint_url.clone(),
                                quote_id: quote_id.clone(),
                                unit: Some(quote_unit.clone()),
                            },
                        )
                        .await
                    {
                        recovered_preimage = quote.payment_proof;
                    }
                    let _ = engine_client::call_cashu_engine_str(
                        CashuWorkerRequest::FinalizePendingMelts {
                            mint_url: mint_url.clone(),
                        },
                    )
                    .await;
                    let _ = engine_client::call_cashu_engine_str(
                        CashuWorkerRequest::RecoverIncompleteSagas {
                            mint_urls: vec![mint_url.clone()],
                        },
                    )
                    .await;
                    let change_ok =
                        super::recovery::recover_melt_change_deduplicated(&mint_url, &in_flight)
                            .await
                            .is_ok();
                    let spent_ok = cleanup_spent_proofs_internal(&mint_url).await.is_ok();
                    let inline_ok = change_ok && spent_ok;
                    if inline_ok {
                        remove_in_flight_melt_request(&tx_id);
                        let _ = remove_melt_quote_from_db(&quote_id).await;
                        PENDING_MELT_QUOTES
                            .resolve()
                            .data()
                            .write()
                            .retain(|q| q.quote_id != quote_id);
                        if let Err(persist_err) = persist_in_flight_melt_requests().await {
                            log::warn!(
                                "Failed to persist in-flight melt cleanup for tx_id={}: {}",
                                tx_id,
                                persist_err
                            );
                        }
                        let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;
                    } else {
                        log::warn!(
                            "Melt {} reported Paid (tx_id={}) but inline reconciliation was incomplete; keeping recovery record for next sync",
                            quote_id,
                            tx_id
                        );
                    }
                    *MELT_PROGRESS.write() = Some(MeltProgress::Completed {
                        total_paid: quote_info.amount.saturating_add(quote_info.fee_reserve),
                        fee_paid: quote_info.fee_reserve,
                        unit: quote_unit.clone(),
                        preimage: recovered_preimage.clone(),
                    });
                    return Ok(MeltExecutionOutcome::Paid {
                        preimage: recovered_preimage,
                        fee_paid: quote_info.fee_reserve,
                    });
                }
                MeltOutcome::Pending => {
                    *MELT_PROGRESS.write() = Some(MeltProgress::WaitingForConfirmation);
                    log::warn!(
                        "Melt {} still Pending after confirm error (tx_id={}); preserving quote and recovery record",
                        quote_id,
                        tx_id
                    );
                    return Ok(MeltExecutionOutcome::Pending {
                        quote_id,
                        fee_reserve: quote_info.fee_reserve,
                    });
                }
                MeltOutcome::Unknown => {
                    *MELT_PROGRESS.write() = Some(MeltProgress::WaitingForConfirmation);
                    log::warn!(
                        "Melt {} outcome Unknown after confirm error (tx_id={}); preserving quote and recovery record",
                        quote_id,
                        tx_id
                    );
                    return Ok(MeltExecutionOutcome::Ambiguous {
                        quote_id,
                        reason: e,
                    });
                }
            }
        }
    };
    let paid = outcome.state == MeltQuoteState::Paid;
    let preimage = outcome.preimage;
    let fee_paid = outcome.fee_paid;
    log::info!(
        "Melt result ({}): paid={}, fee_paid={}",
        quote_unit,
        paid,
        format_cashu_amount(fee_paid, &quote_unit)
    );
    if !paid {
        *MELT_PROGRESS.write() = Some(MeltProgress::WaitingForConfirmation);
        log::info!(
            "Melt {} returned non-Paid state {:?}; returning Pending early and preserving recovery records",
            quote_id,
            outcome.state
        );
        return Ok(MeltExecutionOutcome::Pending {
            quote_id,
            fee_reserve: quote_info.fee_reserve,
        });
    }
    if fee_paid > quote_info.fee_reserve {
        log::warn!(
            "Fee overcharge detected ({}): paid {} but reserve was {}",
            quote_unit,
            format_cashu_amount(fee_paid, &quote_unit),
            format_cashu_amount(quote_info.fee_reserve, &quote_unit),
        );
    }
    *MELT_PROGRESS.write() = Some(MeltProgress::Completed {
        total_paid: quote_info.amount.saturating_add(fee_paid),
        fee_paid,
        unit: quote_unit.clone(),
        preimage: preimage.clone(),
    });
    let MintNonSpentProofs {
        unspent: keep_proofs,
        non_unspent: non_unspent_proofs,
        protected_secrets,
    } = MintNonSpentProofs::from_partition(outcome.non_spent);
    let event_secrets = snapshot_mint_event_secrets(&mint_url, &quote_unit);
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    update_local_state_after_melt(
        &mint_url,
        &quote_unit,
        &keep_proofs,
        &non_unspent_proofs,
        &event_secrets,
        &protected_secrets,
        &Some(pending_event_id.clone()),
    )?;
    let (new_event_id, deleted_event_ids) = match publish_melt_events(
        &mint_url,
        &quote_unit,
        &keep_proofs,
        &event_secrets,
        &protected_secrets,
        &pending_event_id,
    )
    .await
    {
        Ok((real_or_none, deleted)) => (real_or_none, deleted),
        Err(e) => {
            log::warn!("Nostr melt publish failed, queued for retry: {}", e);
            (Some(pending_event_id.clone()), Vec::new())
        }
    };
    let valid_created: Vec<String> = new_event_id
        .iter()
        .filter(|id| !id.starts_with("pending_"))
        .cloned()
        .collect();
    let valid_destroyed: Vec<String> = deleted_event_ids
        .iter()
        .filter(|id| !id.starts_with("pending_") && EventId::from_hex(id).is_ok())
        .cloned()
        .collect();
    let total_amount = quote_info
        .amount
        .checked_add(fee_paid)
        .ok_or_else(|| "Overflow adding quote amount and fee".to_string())?;
    if (!valid_created.is_empty() || !valid_destroyed.is_empty())
        && let Err(e) = create_history_event_with_type_and_unit(
            "out",
            total_amount,
            &quote_unit,
            valid_created,
            valid_destroyed,
            Some("lightning_melt"),
            Some(&quote_info.invoice),
        )
        .await
    {
        log::error!("Failed to create melt history event: {}", e);
    }
    if let Err(e) = remove_melt_quote_from_db(&quote_id).await {
        log::warn!("Failed to remove melt quote from database: {}", e);
    }
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .retain(|q| q.quote_id != quote_id);
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync WalletRepository state after melt: {}", e);
    }
    remove_in_flight_melt_request(&tx_id);
    if let Err(e) = persist_in_flight_melt_requests().await {
        log::error!(
            "Failed to persist in-flight melt cleanup for tx_id={}: {}. \
             May cause spurious recovery on next startup.",
            tx_id,
            e
        );
    }
    log::info!(
        "Melt complete: paid=true, amount={}, fee={}",
        format_cashu_amount(quote_info.amount, &quote_unit),
        format_cashu_amount(fee_paid, &quote_unit)
    );
    Ok(MeltExecutionOutcome::Paid { preimage, fee_paid })
}

fn collect_spendable_proofs_and_events_for_unit(
    tokens: &[TokenData],
    mint_url: &str,
    unit: &str,
) -> (Vec<ProofData>, Vec<String>) {
    let norm_unit = normalize_cashu_unit(unit);
    let mut all_proofs = Vec::new();
    let mut event_ids_to_delete = Vec::new();
    for token in tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
    {
        event_ids_to_delete.push(token.event_id.clone());
        for proof in &token.proofs {
            if proof.state.is_spendable() {
                all_proofs.push(proof.clone());
            }
        }
    }
    (all_proofs, event_ids_to_delete)
}

#[cfg(test)]
fn collect_spendable_sat_proofs_and_events(
    tokens: &[TokenData],
    mint_url: &str,
) -> (Vec<ProofData>, Vec<String>) {
    collect_spendable_proofs_and_events_for_unit(tokens, mint_url, "sat")
}

fn get_proofs_and_events_for_mint_unit(
    mint_url: &str,
    unit: &str,
) -> Result<(Vec<ProofData>, Vec<String>), String> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    Ok(collect_spendable_proofs_and_events_for_unit(
        &tokens, mint_url, unit,
    ))
}

/// Fee breakdown from melt preview for UI display
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeltFeePreview {
    pub unit: String,
    pub fee_reserve: u64,
    pub swap_fee: u64,
    pub input_fee: u64,
    pub total_fee: u64,
    pub total_max_fee: u64,
    pub total_deducted: u64,
}

/// Preview melt fees strictly read-only without mutating localstore, reserving
/// proofs/quotes, or creating a saga.
pub async fn preview_melt_fees(
    mint_url: String,
    quote_id: String,
) -> Result<MeltFeePreview, String> {
    let mint_url = normalize_mint_url(&mint_url);
    let quote_unit = PENDING_MELT_QUOTES
        .resolve()
        .data()
        .peek()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .map(|q| normalize_cashu_unit(&q.unit))
        .unwrap_or_else(|| "sat".to_string());
    log::info!(
        "Previewing read-only melt fees for quote {} ({})",
        quote_id,
        quote_unit
    );
    let (all_proofs, _) = get_proofs_and_events_for_mint_unit(&mint_url, &quote_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {} tokens found for this mint", quote_unit));
    }
    let proof_dtos: Vec<CashuProofDto> = all_proofs.iter().map(proof_data_to_dto).collect();
    let preview = match engine_client::call_cashu_engine_str(CashuWorkerRequest::PreviewMeltFees {
        mint_url,
        quote_id,
        proofs: proof_dtos,
    })
    .await?
    {
        CashuWorkerResponse::MeltFeePreview { preview } => preview,
        other => return Err(format!("Unexpected response previewing melt fees: {other:?}")),
    };
    let preview_unit = normalize_cashu_unit(&preview.unit);
    log::info!(
        "Melt fee preview (read-only, {}): amount={}, fee_reserve={}, swap_fee={}, input_fee={}, total_max_fee={}",
        preview_unit,
        preview.quote_amount,
        preview.fee_reserve,
        preview.swap_fee,
        preview.input_fee,
        preview.total_max_fee
    );
    Ok(MeltFeePreview {
        unit: preview_unit,
        fee_reserve: preview.fee_reserve,
        swap_fee: preview.swap_fee,
        input_fee: preview.input_fee,
        total_fee: preview.total_fee,
        total_max_fee: preview.total_max_fee,
        total_deducted: preview.total_deducted,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeltOutcome {
    Settled,
    Paid,
    Pending,
    Unknown,
}

pub(super) async fn melt_outcome(mint_url: &str, quote_id: &str) -> MeltOutcome {
    match check_melt_quote_status(mint_url.to_string(), quote_id.to_string()).await {
        Ok(MeltQuoteState::Unpaid | MeltQuoteState::Failed) => MeltOutcome::Settled,
        Ok(MeltQuoteState::Paid) => MeltOutcome::Paid,
        Ok(MeltQuoteState::Pending | MeltQuoteState::Unknown) => MeltOutcome::Pending,
        Err(e) => {
            log::warn!(
                "Could not re-check melt quote {} at {} ({}); treating it as still in flight",
                quote_id,
                mint_url,
                e
            );
            MeltOutcome::Unknown
        }
    }
}

async fn execute_melt_once(
    mint_url: &str,
    unit: &str,
    quote_id: &str,
    proofs: &[ProofData],
) -> Result<CashuMeltOutcomeDto, String> {
    let proof_dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    match engine_client::call_cashu_engine_str(CashuWorkerRequest::ExecuteMelt {
        mint_url: normalize_mint_url(mint_url),
        quote_id: quote_id.to_string(),
        unit: Some(normalize_cashu_unit(unit)),
        proofs: proof_dtos,
    })
    .await?
    {
        CashuWorkerResponse::MeltOutcome { outcome } => Ok(outcome),
        other => Err(format!("Unexpected response executing melt: {other:?}")),
    }
}

async fn execute_melt_with_retry(
    mint_url: &str,
    unit: &str,
    quote_id: &str,
    all_proofs: Vec<ProofData>,
    amount_needed: u64,
) -> Result<CashuMeltOutcomeDto, String> {
    let norm_unit = normalize_cashu_unit(unit);
    match execute_melt_once(mint_url, &norm_unit, quote_id, &all_proofs).await {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            if is_token_spent_error_string(&e) {
                log::warn!("Some proofs already spent, cleaning up and retrying...");
                let (cleaned_count, cleaned_sats) =
                    cleanup_spent_proofs_internal(mint_url).await?;
                log::info!(
                    "Cleaned up {} spent proofs ({} sats), retrying {} melt",
                    cleaned_count,
                    cleaned_sats,
                    norm_unit
                );
                let (fresh_proofs, _) = get_proofs_and_events_for_mint_unit(mint_url, &norm_unit)?;
                let fresh_total: u64 = fresh_proofs
                    .iter()
                    .map(|p| p.amount)
                    .try_fold(0u64, |acc, amt| acc.checked_add(amt))
                    .ok_or("Fresh proofs balance overflow")?;
                if fresh_total < amount_needed {
                    return Err(format!(
                        "Insufficient funds after cleanup. Need: {}, have: {}",
                        format_cashu_amount(amount_needed, &norm_unit),
                        format_cashu_amount(fresh_total, &norm_unit),
                    ));
                }
                let outcome = execute_melt_once(mint_url, &norm_unit, quote_id, &fresh_proofs)
                    .await
                    .map_err(|err| format!("Retry failed: {}", err))?;
                log::info!("Melt succeeded after cleanup and retry");
                Ok(outcome)
            } else {
                Err(format!("Failed to melt: {}", e))
            }
        }
    }
}

/// Reconcile the publish outcome of a melt's replacement `kind:7375` event and
/// subsequent NIP-09 `kind:5` deletion so a deletion queue error never discards
/// the already-queued replacement event's real ID.
fn finalize_melt_publish_outcome(
    new_event_id: Option<String>,
    nip09_ids: Vec<String>,
    deletion_result: Result<(), String>,
) -> (Option<String>, Vec<String>) {
    match deletion_result {
        Ok(()) => (new_event_id, nip09_ids),
        Err(e) => {
            log::warn!(
                "Failed to queue NIP-09 deletion for {} melted token event(s) after replacement publish: {}",
                nip09_ids.len(),
                e
            );
            (new_event_id, Vec::new())
        }
    }
}

async fn publish_melt_events(
    mint_url: &str,
    unit: &str,
    keep_proofs: &[ProofData],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    pending_event_id: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let norm_unit = normalize_cashu_unit(unit);
    super::events::wallet_signer().await?;
    let client = nostr_client::NOSTR_CLIENT.peek().as_ref().cloned();
    let retained_secrets: HashSet<String> = keep_proofs.iter().map(|p| p.secret.clone()).collect();
    let del_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        true,
    );
    let mut new_event_id: Option<String> = None;
    let mut replacement_published = keep_proofs.is_empty();
    if !keep_proofs.is_empty() {
        let signed_event =
            super::events::sign_token_event(mint_url, &norm_unit, keep_proofs, del_ids).await?;
        match client.as_ref() {
            Some(client) => match send_signed_builder(client, &signed_event).await {
                Ok(event_id) => {
                    let real_id = event_id.to_hex();
                    super::events::update_token_event_id(pending_event_id, &real_id);
                    log::info!("Queued melt-change token event: {}", real_id);
                    replacement_published = true;
                    new_event_id = Some(real_id);
                }
                Err(e) => {
                    log::warn!("Failed to queue melt-change token event: {}", e);
                    new_event_id = Some(pending_event_id.to_string());
                }
            },
            None => {
                log::warn!("Client not initialized; melt-change token event not queued");
                new_event_id = Some(pending_event_id.to_string());
            }
        }
    }
    let nip09_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        replacement_published,
    );
    if nip09_ids.is_empty() {
        return Ok((new_event_id, Vec::new()));
    }
    if client.is_none() {
        log::warn!("Client not initialized, queuing deletion event for retry");
    }
    let deletion_result = super::events::publish_token_deletion(&nip09_ids, "Melted token").await;
    Ok(finalize_melt_publish_outcome(
        new_event_id,
        nip09_ids,
        deletion_result,
    ))
}

fn update_local_state_after_melt(
    mint_url: &str,
    unit: &str,
    keep_proofs: &[ProofData],
    non_unspent_proofs: &[CashuProofInfoDto],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &HashSet<String>,
    new_event_id: &Option<String>,
) -> Result<(), String> {
    let norm_unit = normalize_cashu_unit(unit);
    let mut tokens_to_add = Vec::new();
    if let Some(event_id) = new_event_id
        && !keep_proofs.is_empty()
    {
        tokens_to_add.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: norm_unit.clone(),
            proofs: keep_proofs.to_vec(),
            created_at: crate::platform::timestamp::now_secs(),
        });
    }
    tokens_to_add.extend(build_preserved_non_unspent_tokens(
        mint_url,
        &norm_unit,
        event_secrets,
        non_unspent_proofs,
        protected_secrets,
    ));
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let new_sat_balance =
        super::internal::replace_mint_tokens_atomically(tokens_to_add, &all_event_ids)?;
    super::proofs::rebuild_proof_event_map();
    log::info!(
        "Local state updated after {} melt. Sat balance: {} sats",
        norm_unit,
        new_sat_balance
    );
    Ok(())
}

/// Create a history event with operation type metadata (default `"sat"` unit).
pub async fn create_history_event_with_type(
    direction: &str,
    amount: u64,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    operation_type: Option<&str>,
    invoice: Option<&str>,
) -> Result<(), String> {
    create_history_event_with_type_and_unit(
        direction,
        amount,
        "sat",
        created_tokens,
        destroyed_tokens,
        operation_type,
        invoice,
    )
    .await
}

/// Create a history event with operation type metadata and explicit currency unit.
pub async fn create_history_event_with_type_and_unit(
    direction: &str,
    amount: u64,
    unit: &str,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    operation_type: Option<&str>,
    invoice: Option<&str>,
) -> Result<(), String> {
    let signer_type = crate::stores::signer::get_signer().ok_or("No signer available")?;
    let signer = signer_type.as_nostr_signer();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let norm_unit = normalize_cashu_unit(unit);
    let mut content_array = vec![
        vec!["direction".to_string(), direction.to_string()],
        vec!["amount".to_string(), amount.to_string()],
        vec!["unit".to_string(), norm_unit],
    ];
    if let Some(op_type) = operation_type {
        content_array.push(vec!["type".to_string(), op_type.to_string()]);
    }
    if let Some(inv) = invoice {
        content_array.push(vec!["invoice".to_string(), inv.to_string()]);
    }
    for event_id in created_tokens {
        content_array.push(vec![
            "e".to_string(),
            event_id,
            "".to_string(),
            "created".to_string(),
        ]);
    }
    for event_id in destroyed_tokens {
        content_array.push(vec![
            "e".to_string(),
            event_id,
            "".to_string(),
            "destroyed".to_string(),
        ]);
    }
    let json_content =
        serde_json::to_string(&content_array).map_err(|e| format!("Failed to serialize: {}", e))?;
    let encrypted = signer
        .nip44_encrypt(&pubkey, &json_content)
        .await
        .map_err(|e| format!("Failed to encrypt: {}", e))?;
    let builder = nostr::event::EventBuilder::new(Kind::CashuWalletSpendingHistory, encrypted);
    let signed_event = sign_event_builder_with_signer(builder, signer_type).await?;
    match nostr_client::get_client() {
        Some(client) => match send_signed_builder(&client, &signed_event).await {
            Ok(event_id) => log::info!("Queued history event: {}", event_id),
            Err(error) => log::warn!("Failed to queue history event: {}", error),
        },
        None => log::warn!("Client not initialized; history event not queued"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::cashu::types::ProofState;

    fn mk_proof(secret: &str, amount: u64, state: ProofState) -> ProofData {
        ProofData {
            id: "009a1f293253e41e".to_string(),
            amount,
            secret: secret.to_string(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state,
            transaction_id: None,
            state_set_at: None,
        }
    }

    #[test]
    fn collect_spendable_sat_proofs_excludes_non_unspent_and_other_units() {
        let tokens = vec![
            TokenData {
                event_id: "ev-mixed".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![
                    mk_proof("sec-unspent", 64, ProofState::Unspent),
                    mk_proof("sec-pending-spent", 32, ProofState::PendingSpent),
                    mk_proof("sec-reserved", 16, ProofState::Reserved),
                    mk_proof("sec-pending", 8, ProofState::Pending),
                    mk_proof("sec-spent", 4, ProofState::Spent),
                ],
                created_at: 1,
            },
            TokenData {
                event_id: "ev-usd".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "usd".to_string(),
                proofs: vec![mk_proof("sec-usd", 100, ProofState::Unspent)],
                created_at: 2,
            },
        ];

        let (proofs, events) =
            collect_spendable_sat_proofs_and_events(&tokens, "https://mint.example/");
        assert_eq!(events, vec!["ev-mixed".to_string()]);
        assert_eq!(proofs.len(), 1);
        assert_eq!(proofs[0].secret, "sec-unspent");
        assert_eq!(proofs[0].amount, 64);

        let (usd_proofs, usd_events) = collect_spendable_proofs_and_events_for_unit(
            &tokens,
            "https://mint.example/",
            "USD",
        );
        assert_eq!(usd_events, vec!["ev-usd".to_string()]);
        assert_eq!(usd_proofs.len(), 1);
        assert_eq!(usd_proofs[0].secret, "sec-usd");
        assert_eq!(usd_proofs[0].amount, 100);
    }

    #[test]
    fn finalize_melt_publish_outcome_preserves_replacement_event_id_on_deletion_error() {
        let real_id = "ab".repeat(32);
        let del_ids = vec!["cd".repeat(32)];

        let (kept_id, deleted) = finalize_melt_publish_outcome(
            Some(real_id.clone()),
            del_ids.clone(),
            Err("relay offline".to_string()),
        );
        assert_eq!(
            kept_id.as_deref(),
            Some(real_id.as_str()),
            "NIP-09 deletion error must not discard the replacement kind:7375 event ID"
        );
        assert!(
            deleted.is_empty(),
            "failed deletion should not be reported as destroyed"
        );

        let (ok_id, ok_deleted) =
            finalize_melt_publish_outcome(Some(real_id.clone()), del_ids.clone(), Ok(()));
        assert_eq!(ok_id.as_deref(), Some(real_id.as_str()));
        assert_eq!(ok_deleted, del_ids);
    }
}
