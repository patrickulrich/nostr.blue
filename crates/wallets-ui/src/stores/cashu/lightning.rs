//! Lightning integration
//!
//! Functions for mint/melt operations (lightning topup and withdrawal).
use super::events::{
    publish_quote_event, sign_event_builder_with_signer,
};
use super::internal::{
    build_preserved_non_unspent_tokens, cleanup_spent_proofs_internal, create_ephemeral_wallet,
    get_non_spent_proofs_for_mint, is_token_spent_error_string, remove_melt_quote_from_db,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets, MintNonSpentProofs,
};
use super::proofs::{
    cdk_proof_to_proof_data, proof_data_to_cdk_proof, register_proofs_in_event_map,
};
use super::recovery::is_quote_about_to_expire;
use super::signals::{
    add_in_flight_melt_request, persist_in_flight_melt_requests, persist_single_in_flight_request,
    remove_in_flight_melt_request, try_acquire_mint_lock, MELT_PROGRESS, PENDING_MELT_QUOTES,
    PENDING_MINT_QUOTES, WALLET_TOKENS,
};
use super::types::{
    InFlightMeltRequest, MeltProgress, MeltQuoteInfo,
    MeltQuoteState, MintQuoteInfo, MintQuoteState, PendingMeltQuotesStoreStoreExt,
    PendingMintQuotesStoreStoreExt, ProofData, TokenData, WalletTokensStoreStoreExt,
};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{auth_store, cashu_cdk_bridge, nostr_client};
use cdk_common::common::FinalizedMelt;
use cdk_common::PaymentMethod;
use dioxus::prelude::*;
use nostr_sdk::client::Client;
use nostr::prelude::{EventId, Kind, PublicKey};
use std::collections::HashMap;

/// Queue a signed Cashu event for publishing and return the `EventId` that
/// will be published.
///
/// The publish queue owns delivery and retries. An earlier version returned
/// a fabricated SDK `Output` whose success map was always empty, so every
/// caller fell into its "no relay accepted" branch, re-signed the builder
/// (a new `created_at`, hence a new event id) and enqueued it a second time —
/// two token events for one mint, and a placeholder id stored in place of the
/// real one.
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
/// Create a mint quote (request lightning invoice to receive sats)
pub async fn create_mint_quote(
    mint_url: String,
    amount_sats: u64,
    description: Option<String>,
) -> Result<MintQuoteInfo, String> {
    use cdk::Amount;
    log::info!(
        "Creating mint quote for {} sats at {}",
        amount_sats,
        mint_url
    );
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let quote = wallet
        .mint_quote(PaymentMethod::BOLT11, Some(Amount::from(amount_sats)), description, None)
        .await
        .map_err(|e| format!("Failed to create mint quote: {}", e))?;
    log::info!("Mint quote created: {}", quote.id);
    let quote_info = MintQuoteInfo::from_cdk(&quote, mint_url.clone());
    PENDING_MINT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    match publish_quote_event(&quote.id, &mint_url, 14).await {
        Ok(event_id) => {
            log::info!("Quote event published: {}", event_id);
        }
        Err(e) => {
            log::warn!("Failed to publish quote event: {}", e);
        }
    }
    Ok(quote_info)
}
/// Check mint quote payment status
/// Returns CDK's MintQuoteState directly for better type safety
pub async fn check_mint_quote_status(
    mint_url: String,
    quote_id: String,
) -> Result<MintQuoteState, String> {
    log::info!("Checking mint quote status: {}", quote_id);
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let response = wallet
        .check_mint_quote_status(&quote_id)
        .await
        .map_err(|e| format!("Failed to check mint quote status: {}", e))?;
    log::info!("Quote {} status: {:?}", quote_id, response.state);
    Ok(response.state)
}
/// Mint tokens from a paid quote
pub async fn mint_tokens_from_quote(mint_url: String, quote_id: String) -> Result<u64, String> {
    use cdk::nuts::MintQuoteState;
    let mint_url = normalize_mint_url(&mint_url);
    let _lock_guard = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation is in progress for mint: {}", mint_url))?;
    log::info!("Minting tokens from quote: {}", quote_id);
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let quote_response = wallet
        .check_mint_quote_status(&quote_id)
        .await
        .map_err(|e| format!("Failed to fetch quote state: {}", e))?;
    log::info!(
        "Quote state: {:?}, amount: {:?}, expiry: {:?}",
        quote_response.state,
        quote_response.amount,
        quote_response.expiry
    );
    // The mint's own word on the quote comes before any client-side expiry
    // heuristic: a quote the mint reports paid is mintable even when the
    // invoice's expiry (plus our safety margin) has passed — the payment went
    // through, and refusing to mint here would strand it.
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
    log::info!("Quote is paid, proceeding to mint tokens");
    let proofs = match wallet
        .mint(&quote_id, cdk::amount::SplitTarget::default(), None)
        .await
    {
        Ok(proofs) => {
            log::info!("Mint succeeded, received {} proofs", proofs.len());
            proofs
        }
        Err(e) => {
            let error_msg = e.to_string();
            log::error!("Mint failed: {}", error_msg);
            // Ask the mint what became of the quote before discarding it. A
            // quote that is paid (the money moved; minting can be retried) or
            // that cannot be checked right now (transport error) must survive
            // for the boot recovery path — deleting it on any error used to
            // strand paid-but-unminted quotes. Only a quote the mint reports
            // unpaid, or already issued, is dropped.
            let drop_record = match wallet.check_mint_quote_status(&quote_id).await {
                Ok(status) => match status.state {
                    MintQuoteState::Unpaid | MintQuoteState::Issued => true,
                    MintQuoteState::Paid => false,
                },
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
                if let Err(cleanup_err) = wallet.localstore.remove_mint_quote(&quote_id).await {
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
    let amount_minted: u64 = proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Minted amount overflow")?;
    log::info!("Minted {} sats", amount_minted);
    let proof_data: Vec<ProofData> = proofs.iter().map(cdk_proof_to_proof_data).collect();
    let signed_event =
        super::events::sign_token_event(&mint_url, "sat", &proof_data, vec![]).await?;
    // Delivery and retries belong to the publish queue; the event id it
    // returns is the one that reaches relays, so history and token records
    // link to the real event instead of a placeholder.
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
        log::warn!("Token event for mint at {} was not queued; storing a placeholder id", mint_url);
        format!("pending_{}", uuid::Uuid::new_v4())
    });
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens = data.write();
        tokens.push(TokenData {
            event_id: stored_event_id.clone(),
            mint: mint_url.clone(),
            unit: "sat".to_string(),
            proofs: proof_data.clone(),
            created_at: crate::platform::timestamp::now_secs(),
        });
        register_proofs_in_event_map(&stored_event_id, &proof_data);
    }
    super::signals::update_wallet_balances();
    if let Some(event_id) = published_event_id
        && let Err(error) = create_history_event_with_type(
            "in",
            amount_minted,
            vec![event_id],
            vec![],
            Some("lightning_mint"),
            None,
        )
        .await
        {
            log::warn!(
                "Failed to publish mint history event for {} sats (event {}): {}",
                amount_minted,
                stored_event_id,
                error
            );
        }
    if let Err(e) = wallet.localstore.remove_mint_quote(&quote_id).await {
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
    log::info!("Mint complete: {} sats", amount_minted);
    Ok(amount_minted)
}
/// Create a melt quote (request to pay a lightning invoice)
pub async fn create_melt_quote(mint_url: String, invoice: String) -> Result<MeltQuoteInfo, String> {
    log::info!("Creating melt quote for invoice at {}", mint_url);
    *MELT_PROGRESS.write() = Some(MeltProgress::CreatingQuote);
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let quote = wallet
        .melt_quote(PaymentMethod::BOLT11, invoice, None, None)
        .await
        .map_err(|e| {
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed {
                error: e.to_string(),
            });
            format!("Failed to create melt quote: {}", e)
        })?;
    log::info!("Melt quote created: {}", quote.id);
    *MELT_PROGRESS.write() = Some(MeltProgress::QuoteCreated {
        quote_id: quote.id.clone(),
        amount: u64::from(quote.amount),
        fee_reserve: u64::from(quote.fee_reserve),
    });
    let quote_info = MeltQuoteInfo::from_cdk(&quote, mint_url.clone());
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    // NIP-60 defines kind:7374 strictly for MINT quotes; melt quotes are tracked
    // locally in CDK's localstore and `IN_FLIGHT_MELT_REQUESTS` instead.
    Ok(quote_info)
}
/// Create a BOLT12 melt quote (pay a `lno1…` offer, NUT-25).
///
/// `amountless_msat` must be `Some` when the offer carries no amount —
/// amountless offers are paid with `MeltOptions::Amountless`. For offers
/// with an embedded amount pass `None`.
#[cfg(feature = "cashu")]
pub async fn create_bolt12_melt_quote(
    mint_url: String,
    offer: String,
    amountless_msat: Option<u64>,
) -> Result<MeltQuoteInfo, String> {
    log::info!("Creating BOLT12 melt quote at {}", mint_url);
    *MELT_PROGRESS.write() = Some(MeltProgress::CreatingQuote);
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let options = amountless_msat.map(cdk::nuts::MeltOptions::new_amountless);
    let quote = wallet
        .melt_quote(cdk::nuts::PaymentMethod::BOLT12, offer, options, None)
        .await
        .map_err(|e| {
            *MELT_PROGRESS.write() = Some(MeltProgress::Failed {
                error: e.to_string(),
            });
            format!("Failed to create BOLT12 melt quote: {}", e)
        })?;
    log::info!("BOLT12 melt quote created: {}", quote.id);
    *MELT_PROGRESS.write() = Some(MeltProgress::QuoteCreated {
        quote_id: quote.id.clone(),
        amount: u64::from(quote.amount),
        fee_reserve: u64::from(quote.fee_reserve),
    });
    let quote_info = MeltQuoteInfo::from_cdk(&quote, mint_url.clone());
    PENDING_MELT_QUOTES
        .resolve()
        .data()
        .write()
        .push(quote_info.clone());
    // NIP-60 defines kind:7374 strictly for MINT quotes (never melt quotes).
    Ok(quote_info)
}
/// Check melt quote status
/// Returns CDK's MeltQuoteState directly for better type safety
pub async fn check_melt_quote_status(
    mint_url: String,
    quote_id: String,
) -> Result<MeltQuoteState, String> {
    log::info!("Checking melt quote status: {}", quote_id);
    let wallet = create_ephemeral_wallet(&mint_url, vec![]).await?;
    let response = wallet
        .check_melt_quote_status(&quote_id)
        .await
        .map_err(|e| format!("Failed to check melt quote status: {}", e))?;
    log::info!("Melt quote {} status: {:?}", quote_id, response.state);
    Ok(response.state)
}
/// Typed result of [`melt_tokens`] so callers never confuse an in-flight/ambiguous
/// melt (where proofs remain locked and the Lightning payment may settle) with a
/// confirmed failure that is safe to retry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeltExecutionOutcome {
    /// Mint confirmed `MeltQuoteState::Paid`.
    Paid {
        preimage: Option<String>,
        fee_paid: u64,
    },
    /// Mint reported `MeltQuoteState::Pending` (or returned non-`Paid` after submission);
    /// quote, recovery metadata, and NIP-60 input events are preserved intact.
    Pending {
        quote_id: String,
        fee_reserve: u64,
    },
    /// Confirm returned an error and the mint could not confirm whether the melt settled;
    /// quote and recovery metadata are preserved intact — callers MUST NOT blindly retry.
    Ambiguous {
        quote_id: String,
        reason: String,
    },
    /// Mint confirmed `Unpaid` or `Failed` (melt did not settle); quote cleaned up.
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
        .read()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .cloned()
        .ok_or("Melt quote not found")?;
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
    let (all_proofs, _initial_event_ids) = get_proofs_and_events_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let total_available: u64 = all_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Available balance overflow")?;
    if total_available < amount_needed {
        return Err(format!(
            "Insufficient funds. Need {} sats (amount: {}, fee: {}), have: {} sats",
            amount_needed, quote_info.amount, quote_info.fee_reserve, total_available,
        ));
    }
    *MELT_PROGRESS.write() = Some(MeltProgress::PayingInvoice);
    let tx_id = format!("melt_{}", uuid::Uuid::new_v4());
    let in_flight = InFlightMeltRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        quote_id: quote_id.clone(),
        proofs_used: all_proofs.iter().map(cdk_proof_to_proof_data).collect(),
        amount: quote_info.amount,
        fee_reserve: quote_info.fee_reserve,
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
    let (finalized, non_spent) = match super::internal::try_operation_or_recover(
        &mint_url,
        all_proofs.clone(),
        execute_melt_with_retry(&mint_url, &quote_id, all_proofs, amount_needed),
    )
    .await
    {
        Ok(result) => result,
        Err(e) => {
            // The in-flight record is what lets recovery finish a melt whose
            // outcome is unknown or whose paid change/spent proofs still need
            // NIP-60 reconciliation. Only remove it on `Settled` (mint confirmed
            // melt did NOT happen), or on `Paid` AFTER lock-free inline change
            // + spent-proof reconciliation both succeed cleanly.
            match melt_outcome(&mint_url, &quote_id).await {
                MeltOutcome::Settled => {
                    *MELT_PROGRESS.write() = Some(MeltProgress::Failed { error: e.clone() });
                    // Quote confirmed Unpaid/Failed by mint: clean up the melt quote
                    // and in-flight record exactly once here (never inside
                    // `execute_melt_with_retry`, which previously deleted the quote
                    // before this check and caused a false `Unknown` -> `Ambiguous`).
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
                            tx_id, persist_err
                        );
                    }
                    let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await;
                    return Ok(MeltExecutionOutcome::Failed { reason: e });
                }
                MeltOutcome::Paid => {
                    // `_lock_guard` is already held for `mint_url`, so run only
                    // lock-free inline recovery helpers here (never
                    // `recover_all_pending_melt_quotes`, which tries to re-acquire
                    // the per-mint lock).
                    let mut recovered_preimage: Option<String> = None;
                    let inline_ok = match cashu_cdk_bridge::get_wallet(&mint_url).await {
                        Ok(wallet) => {
                            if let Ok(q) = wallet.check_melt_quote_status(&quote_id).await {
                                recovered_preimage = q.payment_proof;
                            }
                            let _ = wallet.finalize_pending_melts().await;
                            let _ = wallet.recover_incomplete_sagas().await;
                            let change_ok = super::recovery::recover_melt_change_deduplicated(
                                &wallet,
                                &in_flight,
                            )
                            .await
                            .is_ok();
                            let spent_ok = cleanup_spent_proofs_internal(&mint_url).await.is_ok();
                            change_ok && spent_ok
                        }
                        Err(_) => false,
                    };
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
                                tx_id, persist_err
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
    let paid = finalized.state() == cdk::nuts::MeltQuoteState::Paid;
    let preimage = finalized.payment_proof().map(|s| s.to_string());
    let fee_paid = u64::from(finalized.fee_paid());
    log::info!("Melt result: paid={}, fee_paid={}", paid, fee_paid);
    if !paid {
        // CRITICAL: Never overwrite WALLET_TOKENS, NIP-09 delete input token events,
        // drop the melt quote, or clear in-flight recovery metadata while the melt is
        // not confirmed Paid — recovery needs all of them to finalize change or revert.
        *MELT_PROGRESS.write() = Some(MeltProgress::WaitingForConfirmation);
        log::info!(
            "Melt {} returned non-Paid state {:?}; returning Pending early and preserving recovery records",
            quote_id,
            finalized.state()
        );
        return Ok(MeltExecutionOutcome::Pending {
            quote_id,
            fee_reserve: quote_info.fee_reserve,
        });
    }
    if fee_paid > quote_info.fee_reserve {
        log::warn!(
            "Fee overcharge detected: paid {} sats but reserve was {} sats ({}% over)",
            fee_paid,
            quote_info.fee_reserve,
            ((fee_paid as f64 / quote_info.fee_reserve as f64) - 1.0) * 100.0
        );
    }
    *MELT_PROGRESS.write() = Some(MeltProgress::Completed {
        total_paid: quote_info.amount.saturating_add(fee_paid),
        fee_paid,
        preimage: preimage.clone(),
    });
    // Re-read active event IDs + secrets AFTER retry so any TokenAlreadySpent cleanup
    // event created inside execute_melt_with_retry is accounted for, and never NIP-09
    // delete an event that still holds Reserved/Pending/PendingSpent proofs.
    let MintNonSpentProofs {
        unspent: keep_proofs,
        non_unspent: non_unspent_proofs,
        protected_secrets,
    } = non_spent;
    let event_secrets = snapshot_mint_event_secrets(&mint_url);
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    update_local_state_after_melt(
        &mint_url,
        &keep_proofs,
        &non_unspent_proofs,
        &event_secrets,
        &protected_secrets,
        &Some(pending_event_id.clone()),
    )?;
    let (new_event_id, deleted_event_ids) = match publish_melt_events(
        &mint_url,
        &keep_proofs,
        &event_secrets,
        &protected_secrets,
    )
    .await
    {
        Ok((Some(real_event_id), deleted)) => {
            if !real_event_id.starts_with("pending_") {
                super::events::update_token_event_id(&pending_event_id, &real_event_id);
            }
            (Some(real_event_id), deleted)
        }
        Ok((None, deleted)) => (None, deleted),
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
        && let Err(e) = create_history_event_with_type(
            "out",
            total_amount,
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
        quote_info.amount,
        fee_paid
    );
    Ok(MeltExecutionOutcome::Paid { preimage, fee_paid })
}
/// Get proofs and event IDs for a specific mint
fn get_proofs_and_events_for_mint(
    mint_url: &str,
) -> Result<(Vec<cdk::nuts::Proof>, Vec<String>), String> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let mint_tokens: Vec<_> = tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
        .collect();
    let mut all_proofs = Vec::new();
    let mut event_ids_to_delete = Vec::new();
    for token in &mint_tokens {
        event_ids_to_delete.push(token.event_id.clone());
        for proof in &token.proofs {
            all_proofs.push(proof_data_to_cdk_proof(proof)?);
        }
    }
    Ok((all_proofs, event_ids_to_delete))
}
/// Fee breakdown from melt preview for UI display
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeltFeePreview {
    /// Lightning routing fee reserve requested by the mint (maximum; unused portion is returned as change).
    pub fee_reserve: u64,
    pub swap_fee: u64,
    pub input_fee: u64,
    /// Mint-side proof fees (`swap_fee + input_fee`).
    pub total_fee: u64,
    /// Maximum total fee including Lightning routing reserve (`fee_reserve + swap_fee + input_fee`).
    pub total_max_fee: u64,
    /// Maximum total deducted from wallet (`quote_amount + fee_reserve + swap_fee + input_fee`).
    pub total_deducted: u64,
}
/// Preview melt fees strictly read-only without mutating CDK `localstore`, reserving
/// proofs/quotes, or creating a `WalletSaga`.
///
/// Mirrors CDK 0.18.8 `MeltSaga::prepare` fee math (`swap_fee` + `input_fee`) using
/// read-only `Wallet::select_proofs`, `get_keyset_fees_and_amounts`, `get_proofs_fee`,
/// and `get_keyset_count_fee`.
pub async fn preview_melt_fees(
    mint_url: String,
    quote_id: String,
) -> Result<MeltFeePreview, String> {
    use cdk::Amount;
    use cdk_common::wallet::KeysetLoadPolicy;
    const MELT_INPUT_FEE_FIXED_POINT_LIMIT: usize = 16;

    let mint_url = normalize_mint_url(&mint_url);
    log::info!("Previewing read-only melt fees for quote {}", quote_id);
    let (all_proofs, _) = get_proofs_and_events_for_mint(&mint_url)?;
    if all_proofs.is_empty() {
        return Err("No tokens found for this mint".to_string());
    }
    let wallet = cashu_cdk_bridge::get_wallet(&mint_url).await?;
    let (quote_amount_u64, fee_reserve_u64) = if let Some(info) = PENDING_MELT_QUOTES
        .resolve()
        .data()
        .read()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .cloned()
    {
        (info.amount, info.fee_reserve)
    } else if let Some(db) = super::signals::SHARED_LOCALSTORE.read().clone()
        && let Ok(Some(q)) =
            cdk_common::database::WalletDatabase::get_melt_quote(&*db, &quote_id).await
    {
        (u64::from(q.amount), u64::from(q.fee_reserve))
    } else {
        return Err("Melt quote not found".to_string());
    };
    let quote_amount = Amount::from(quote_amount_u64);
    let fee_reserve = Amount::from(fee_reserve_u64);
    let inputs_needed_amount = quote_amount
        .checked_add(fee_reserve)
        .ok_or("Melt amount + fee reserve overflow")?;

    let keysets = wallet
        .keysets(KeysetLoadPolicy::CacheThenNetwork)
        .await
        .map_err(|e| format!("Failed to load mint keysets: {e}"))?;
    let active_keyset_ids: Vec<cdk::nuts::Id> = keysets
        .iter()
        .filter(|k| k.active == Some(true))
        .map(|k| k.id)
        .collect();
    let fees_and_amounts = wallet
        .get_keyset_fees_and_amounts()
        .await
        .map_err(|e| format!("Failed to load keyset fees: {e}"))?;
    let active_id = active_keyset_ids
        .first()
        .copied()
        .or_else(|| keysets.first().map(|k| k.id))
        .ok_or_else(|| "Mint has no active keysets".to_string())?;
    let active_fee_and_amounts = fees_and_amounts
        .get(&active_id)
        .ok_or_else(|| "Missing fee schedule for active keyset".to_string())?;

    let exact_input_proofs = cdk::Wallet::select_proofs(
        inputs_needed_amount,
        all_proofs.clone(),
        &active_keyset_ids,
        &fees_and_amounts,
        true,
    )
    .map_err(|e| format!("Failed to select proofs for melt preview: {e}"))?;
    let exact_total_u64: u64 = exact_input_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Selected proofs balance overflow")?;
    let exact_total = Amount::from(exact_total_u64);
    let exact_input_fee = wallet
        .get_proofs_fee(&exact_input_proofs)
        .await
        .map_err(|e| format!("Failed to calculate melt input fee: {e}"))?
        .total;

    let exact_without_change = exact_total.checked_sub(exact_input_fee) == Some(quote_amount);
    let (swap_fee, input_fee) = if exact_total == inputs_needed_amount || exact_without_change {
        (0u64, u64::from(exact_input_fee))
    } else {
        let mut estimated_melt_fee = Amount::ZERO;
        let mut converged = false;
        for _ in 0..MELT_INPUT_FEE_FIXED_POINT_LIMIT {
            let target = inputs_needed_amount
                .checked_add(estimated_melt_fee)
                .ok_or("Melt swap target overflow")?;
            let count = target
                .split(active_fee_and_amounts)
                .map_err(|e| format!("Failed to split melt swap target: {e}"))?
                .len() as u64;
            let fee = wallet
                .get_keyset_count_fee(&active_id, count)
                .await
                .map_err(|e| format!("Failed to estimate melt output fee: {e}"))?;
            if fee <= estimated_melt_fee {
                converged = true;
                break;
            }
            estimated_melt_fee = fee;
        }
        if !converged {
            return Err("Insufficient funds to cover mint input fees".to_string());
        }
        let selection_amount = inputs_needed_amount
            .checked_add(estimated_melt_fee)
            .ok_or("Melt selection amount overflow")?;
        let swap_inputs = cdk::Wallet::select_proofs(
            selection_amount,
            all_proofs,
            &active_keyset_ids,
            &fees_and_amounts,
            true,
        )
        .map_err(|e| format!("Insufficient funds for melt swap: {e}"))?;
        let swap_fee_amt = wallet
            .get_proofs_fee(&swap_inputs)
            .await
            .map_err(|e| format!("Failed to calculate melt swap fee: {e}"))?
            .total;
        (u64::from(swap_fee_amt), u64::from(estimated_melt_fee))
    };

    let total_fee = swap_fee.saturating_add(input_fee);
    let total_max_fee = fee_reserve_u64.saturating_add(total_fee);
    let total_deducted = quote_amount_u64.saturating_add(total_max_fee);
    log::info!(
        "Melt fee preview (read-only): amount={}, fee_reserve={}, swap_fee={}, input_fee={}, total_max_fee={}",
        quote_amount_u64, fee_reserve_u64, swap_fee, input_fee, total_max_fee
    );
    Ok(MeltFeePreview {
        fee_reserve: fee_reserve_u64,
        swap_fee,
        input_fee,
        total_fee,
        total_max_fee,
        total_deducted,
    })
}
/// Execute melt with auto-retry on spent proofs
/// What the mint says became of a melt after a failed attempt. Only
/// [`MeltOutcome::Settled`] allows the local quote and recovery records to be
/// discarded: a quote that is still pending may yet complete (and spend the
/// inputs), and an unreachable mint tells us nothing — both are kept for the
/// recovery path, which re-checks until the quote settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeltOutcome {
    /// `Unpaid` or `Failed`: the melt did not happen.
    Settled,
    /// `Paid`: the melt completed; the inputs are spent.
    Paid,
    /// Still in flight at the mint.
    Pending,
    /// The mint could not be asked.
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

async fn execute_melt_with_retry(
    mint_url: &str,
    quote_id: &str,
    all_proofs: Vec<cdk::nuts::Proof>,
    amount_needed: u64,
) -> Result<(FinalizedMelt, MintNonSpentProofs), String> {
    use cdk::nuts::CurrencyUnit;
    let result = async {
        let wallet = create_ephemeral_wallet(mint_url, all_proofs).await?;
        let prepared = wallet
            .prepare_melt(quote_id, HashMap::new())
            .await
            .map_err(|e| e.to_string())?;
        let finalized = prepared.confirm().await.map_err(|e| e.to_string())?;
        let non_spent = get_non_spent_proofs_for_mint(mint_url, CurrencyUnit::Sat).await?;
        Ok::<(FinalizedMelt, MintNonSpentProofs), String>((finalized, non_spent))
    }
    .await;
    match result {
        Ok((finalized, non_spent)) => Ok((finalized, non_spent)),
        Err(e) => {
            if is_token_spent_error_string(&e) {
                log::warn!("Some proofs already spent, cleaning up and retrying...");
                let (cleaned_count, cleaned_amount) =
                    cleanup_spent_proofs_internal(mint_url).await?;
                log::info!(
                    "Cleaned up {} spent proofs worth {} sats, retrying melt",
                    cleaned_count,
                    cleaned_amount
                );
                let (fresh_proofs, _) = get_proofs_and_events_for_mint(mint_url)?;
                let fresh_total: u64 = fresh_proofs
                    .iter()
                    .map(|p| u64::from(p.amount))
                    .try_fold(0u64, |acc, amt| acc.checked_add(amt))
                    .ok_or("Fresh proofs balance overflow")?;
                if fresh_total < amount_needed {
                    return Err(format!(
                        "Insufficient funds after cleanup. Need: {} sats, have: {} sats",
                        amount_needed, fresh_total,
                    ));
                }
                let retry_wallet = create_ephemeral_wallet(mint_url, fresh_proofs).await?;
                let retry_prepared = retry_wallet
                    .prepare_melt(quote_id, HashMap::new())
                    .await
                    .map_err(|e| format!("Retry failed: {}", e))?;
                let finalized = retry_prepared.confirm().await.map_err(|e| format!("Retry failed: {}", e))?;
                let non_spent = get_non_spent_proofs_for_mint(mint_url, CurrencyUnit::Sat)
                    .await
                    .map_err(|e| format!("Failed to get remaining proofs: {}", e))?;
                log::info!("Melt succeeded after cleanup and retry");
                Ok((finalized, non_spent))
            } else {
                // Do NOT call `melt_outcome()` or delete the quote here — the
                // single authoritative `melt_outcome()` check + quote cleanup
                // runs in `melt_tokens()` immediately after `try_operation_or_recover`.
                Err(format!("Failed to melt: {}", e))
            }
        }
    }
}
/// Publish token and safe NIP-09 deletion events after a confirmed Paid melt.
/// Returns `(new_token_event_id, nip09_deleted_event_ids)`.
async fn publish_melt_events(
    mint_url: &str,
    keep_proofs: &[cdk::nuts::Proof],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &std::collections::HashSet<String>,
) -> Result<(Option<String>, Vec<String>), String> {
    super::events::wallet_signer().await?;
    let client = nostr_client::NOSTR_CLIENT.read().as_ref().cloned();
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let mut new_event_id: Option<String> = None;
    let mut replacement_published = keep_proofs.is_empty();
    if !keep_proofs.is_empty() {
        let proof_data: Vec<ProofData> = keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
        let signed_event = super::events::sign_token_event(
            mint_url,
            "sat",
            &proof_data,
            all_event_ids,
        )
        .await?;
        // The publish queue owns delivery and retries; its id is the one
        // that reaches relays (see `send_signed_builder`).
        match client.as_ref() {
            Some(client) => match send_signed_builder(client, &signed_event).await {
                Ok(event_id) => {
                    log::info!("Queued melt-change token event: {}", event_id);
                    replacement_published = true;
                    new_event_id = Some(event_id.to_hex());
                }
                Err(e) => {
                    log::warn!("Failed to queue melt-change token event: {}", e);
                    new_event_id = Some(format!("pending_{}", uuid::Uuid::new_v4()));
                }
            },
            None => {
                log::warn!("Client not initialized; melt-change token event not queued");
                new_event_id = Some(format!("pending_{}", uuid::Uuid::new_v4()));
            }
        }
    }
    let retained_secrets: std::collections::HashSet<String> =
        keep_proofs.iter().map(|p| p.secret.to_string()).collect();
    let nip09_ids = safe_nip09_deletion_event_ids(
        event_secrets,
        &retained_secrets,
        protected_secrets,
        replacement_published,
    );
    if !nip09_ids.is_empty() {
        if client.is_none() {
            log::warn!("Client not initialized, queuing deletion event for retry");
        }
        super::events::publish_token_deletion(&nip09_ids, "Melted token").await?;
    }
    Ok((new_event_id, nip09_ids))
}
/// Update local state after melt using atomic token replacement
///
/// Uses crash-safe atomic replacement: add new tokens BEFORE deleting old ones.
/// This ensures worst case on crash is duplicate tokens (recoverable), never lost tokens.
fn update_local_state_after_melt(
    mint_url: &str,
    keep_proofs: &[cdk::nuts::Proof],
    non_unspent_proofs: &[cdk::types::ProofInfo],
    event_secrets: &[(String, Vec<String>)],
    protected_secrets: &std::collections::HashSet<String>,
    new_event_id: &Option<String>,
) -> Result<(), String> {
    let mut tokens_to_add = Vec::new();
    if let Some(event_id) = new_event_id
        && !keep_proofs.is_empty()
    {
        let proof_data: Vec<ProofData> =
            keep_proofs.iter().map(cdk_proof_to_proof_data).collect();
        tokens_to_add.push(TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: "sat".to_string(),
            proofs: proof_data,
            created_at: crate::platform::timestamp::now_secs(),
        });
    }
    tokens_to_add.extend(build_preserved_non_unspent_tokens(
        mint_url,
        "sat",
        event_secrets,
        non_unspent_proofs,
        protected_secrets,
    ));
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let new_balance = super::signals::atomic_token_replace(tokens_to_add, &all_event_ids)?;
    super::proofs::rebuild_proof_event_map();
    log::info!("Local state updated. New balance: {} sats", new_balance);
    Ok(())
}
/// Create a history event with operation type metadata
///
/// Extension fields (type, invoice) are non-standard but safe per JSON parsing.
pub async fn create_history_event_with_type(
    direction: &str,
    amount: u64,
    created_tokens: Vec<String>,
    destroyed_tokens: Vec<String>,
    operation_type: Option<&str>,
    invoice: Option<&str>,
) -> Result<(), String> {
    let signer_type = crate::stores::signer::get_signer().ok_or("No signer available")?;
    let signer = signer_type.as_nostr_signer();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let mut content_array = vec![
        vec!["direction".to_string(), direction.to_string()],
        vec!["amount".to_string(), amount.to_string()],
    ];
    content_array.push(vec!["unit".to_string(), "sat".to_string()]);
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
    // The publish queue owns delivery and retries: a history event is
    // queued exactly once (see `send_signed_builder`).
    match nostr_client::get_client() {
        Some(client) => match send_signed_builder(&client, &signed_event).await {
            Ok(event_id) => log::info!("Queued history event: {}", event_id),
            Err(error) => log::warn!("Failed to queue history event: {}", error),
        },
        None => log::warn!("Client not initialized; history event not queued"),
    }
    Ok(())
}
