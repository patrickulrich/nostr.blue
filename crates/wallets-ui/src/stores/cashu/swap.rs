//! Direct Swap Operations
use super::engine_client;
use super::events::update_token_event_id;
use super::internal::{
    build_preserved_non_unspent_tokens, safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
    MintNonSpentProofs,
};
use super::proofs::{proof_data_to_dto, register_proofs_in_event_map};
use super::signals::{try_acquire_mint_lock, InFlightGuard, WALLET_TOKENS};
use super::types::{InFlightSendRequest, ProofData, TokenData, WalletTokensStoreStoreExt};
use super::utils::{mint_matches, normalize_mint_url};
use crate::platform::timestamp::now_secs;
use crate::stores::{cashu_cdk_bridge, nostr_client};
use dioxus::prelude::ReadableExt;
use nostr::prelude::EventId;
use nostrblue_protocol::cashu_types::{
    normalize_cashu_unit, CashuProofDto, CashuSpendingConditionsSpec, CashuWorkerRequest,
    CashuWorkerResponse,
};
use std::collections::HashSet;

const BATCH_PROOF_SIZE: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct SwapOptions {
    pub amount: Option<u64>,
    pub conditions: Option<CashuSpendingConditionsSpec>,
    pub include_fee: bool,
}

impl SwapOptions {
    pub fn all() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone)]
enum SwapPublishOutcome {
    Published {
        event_id: String,
    },
    PublishedWithFollowUpError {
        event_id: String,
        follow_up_err: String,
    },
    RetryQueued,
}

#[derive(Debug, Clone)]
pub struct SwapResult {
    pub output_amount: u64,
    pub fee_paid: u64,
}

fn normalize_swap_unit(unit: &str) -> String {
    normalize_cashu_unit(unit)
}

pub async fn execute_swap_with_nip60(
    mint_url: &str,
    input_proofs: Vec<ProofData>,
    options: SwapOptions,
) -> Result<SwapResult, String> {
    execute_swap_with_nip60_for_unit(mint_url, "sat", input_proofs, options).await
}

pub async fn execute_swap_with_nip60_for_unit(
    mint_url: &str,
    unit: &str,
    input_proofs: Vec<ProofData>,
    options: SwapOptions,
) -> Result<SwapResult, String> {
    if input_proofs.is_empty() {
        return Err("No input proofs provided".to_string());
    }
    if options.amount == Some(0) {
        return Err("Swap amount must be greater than 0".to_string());
    }
    if options.amount.is_none() && options.conditions.is_some() {
        return Err("Spending conditions require an explicit swap amount".to_string());
    }
    let mint_url = normalize_mint_url(mint_url);
    let norm_unit = normalize_swap_unit(unit);
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation in progress for {}", mint_url))?;
    let all_spendable = get_proofs_for_mint_unit(&mint_url, &norm_unit)?;
    if input_proofs.len() != all_spendable.len() {
        return Err(format!(
            "Incomplete proof set: got {} proofs, wallet has {} spendable {} proofs for {}. \
             Use swap_refresh() / swap_refresh_unit().",
            input_proofs.len(),
            all_spendable.len(),
            norm_unit,
            mint_url,
        ));
    }
    let input_secrets_set: HashSet<_> = input_proofs.iter().map(|p| &p.secret).collect();
    let wallet_secrets: HashSet<_> = all_spendable.iter().map(|p| &p.secret).collect();
    if input_secrets_set != wallet_secrets {
        return Err(
            "Proof set mismatch: input proofs don't match wallet's spendable proofs for this unit."
                .to_string(),
        );
    }
    let event_secrets_before = snapshot_mint_event_secrets(&mint_url, &norm_unit);
    let event_ids_to_replace: Vec<String> = event_secrets_before
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    let input_value: u64 = input_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Input value overflow")?;
    let input_count = input_proofs.len();
    log::info!(
        "Executing NIP-60 swap: {} proofs ({} {}) at {}",
        input_count,
        input_value,
        norm_unit,
        mint_url
    );
    let tx_id = format!("swap_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = input_proofs.iter().map(|p| p.secret.clone()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount: input_value,
        unit: norm_unit.clone(),
        operation_type: super::types::OperationType::Swap,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let mut in_flight_guard = InFlightGuard::new(tx_id.clone());
    let proof_dtos: Vec<CashuProofDto> = input_proofs.iter().map(proof_data_to_dto).collect();
    let partition = match engine_client::call_cashu_engine_str(CashuWorkerRequest::SwapProofs {
        mint_url: mint_url.clone(),
        unit: norm_unit.clone(),
        proofs: proof_dtos,
        amount: options.amount,
        conditions: options.conditions,
        include_fee: options.include_fee,
        batch_size: BATCH_PROOF_SIZE,
        split_target_none: false,
    })
    .await?
    {
        CashuWorkerResponse::NonSpentPartition { partition } => partition,
        other => return Err(format!("Unexpected response swapping proofs: {other:?}")),
    };
    let non_spent = MintNonSpentProofs::from_partition(partition);
    let output_proofs = non_spent.unspent;
    let output_value: u64 = output_proofs
        .iter()
        .map(|p| p.amount)
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Output value overflow")?;
    let fee_paid = input_value.saturating_sub(output_value);
    let retained_secrets: HashSet<String> =
        output_proofs.iter().map(|p| p.secret.clone()).collect();
    let preserved_non_unspent = build_preserved_non_unspent_tokens(
        &mint_url,
        &norm_unit,
        &event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    update_local_state_after_swap(
        &mint_url,
        &norm_unit,
        &output_proofs,
        preserved_non_unspent,
        &event_ids_to_replace,
        &pending_event_id,
    )?;
    in_flight_guard.dismiss();
    super::signals::remove_in_flight_send_request(&tx_id);
    let del_candidates = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &retained_secrets,
        &non_spent.protected_secrets,
        true,
    );
    let publish_outcome = match publish_swap_events(
        &mint_url,
        &norm_unit,
        &output_proofs,
        &del_candidates,
        &pending_event_id,
    )
    .await
    {
        Ok(SwapPublishOutcome::Published { event_id }) => {
            update_token_event_id(&pending_event_id, &event_id);
            SwapPublishOutcome::Published { event_id }
        }
        Ok(SwapPublishOutcome::PublishedWithFollowUpError {
            event_id,
            follow_up_err,
        }) => {
            update_token_event_id(&pending_event_id, &event_id);
            SwapPublishOutcome::PublishedWithFollowUpError {
                event_id,
                follow_up_err,
            }
        }
        Ok(SwapPublishOutcome::RetryQueued) => SwapPublishOutcome::RetryQueued,
        Err(e) => {
            log::warn!("Nostr publish failed: {}", e);
            SwapPublishOutcome::RetryQueued
        }
    };
    let replacement_published = matches!(
        publish_outcome,
        SwapPublishOutcome::Published { .. } | SwapPublishOutcome::PublishedWithFollowUpError { .. }
    );
    let safe_deletions = safe_nip09_deletion_event_ids(
        &event_secrets_before,
        &retained_secrets,
        &non_spent.protected_secrets,
        replacement_published,
    );
    let valid_destroyed: Vec<String> = safe_deletions
        .iter()
        .filter(|id| !id.starts_with("pending_") && EventId::from_hex(id).is_ok())
        .cloned()
        .collect();
    let publish_outcome = match publish_outcome {
        SwapPublishOutcome::Published { event_id } if !valid_destroyed.is_empty() => {
            if let Some(client) = nostr_client::get_client() {
                match record_deletion_follow_up(
                    publish_deletion_events(&client, &valid_destroyed).await,
                    &pending_event_id,
                    &mint_url,
                ) {
                    Ok(()) => SwapPublishOutcome::Published { event_id },
                    Err(follow_up_err) => SwapPublishOutcome::PublishedWithFollowUpError {
                        event_id,
                        follow_up_err,
                    },
                }
            } else {
                SwapPublishOutcome::PublishedWithFollowUpError {
                    event_id,
                    follow_up_err: "Client not initialized for swap deletion follow-up".to_string(),
                }
            }
        }
        outcome => outcome,
    };
    if let SwapPublishOutcome::PublishedWithFollowUpError {
        event_id,
        follow_up_err,
    } = &publish_outcome
    {
        log::warn!(
            "Swap token event {} was published, but deletion follow-up failed: {}",
            event_id,
            follow_up_err
        );
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state_for_mint(&mint_url).await {
        log::warn!("Failed to sync wallet state: {}", e);
    }
    log::info!(
        "NIP-60 swap complete: {} -> {} proofs, fee {} sats",
        input_count,
        output_proofs.len(),
        fee_paid
    );
    Ok(SwapResult {
        output_amount: output_value,
        fee_paid,
    })
}

fn update_local_state_after_swap(
    mint_url: &str,
    unit: &str,
    output_proofs: &[ProofData],
    mut preserved_tokens: Vec<TokenData>,
    event_ids_to_delete: &[String],
    new_event_id: &str,
) -> Result<(), String> {
    if !output_proofs.is_empty() {
        preserved_tokens.push(TokenData {
            event_id: new_event_id.to_string(),
            mint: normalize_mint_url(mint_url),
            unit: unit.to_string(),
            proofs: output_proofs.to_vec(),
            created_at: now_secs(),
        });
        let new_balance =
            super::internal::replace_mint_tokens_atomically(preserved_tokens, event_ids_to_delete)?;
        super::proofs::rebuild_proof_event_map();
        register_proofs_in_event_map(new_event_id, output_proofs);
        log::info!(
            "Local state updated after swap. Balance: {} sats",
            new_balance
        );
    } else {
        let new_balance =
            super::internal::replace_mint_tokens_atomically(preserved_tokens, event_ids_to_delete)?;
        super::proofs::rebuild_proof_event_map();
        log::info!(
            "Local state updated after swap (0 unspent remaining). Balance: {} sats",
            new_balance
        );
    }
    Ok(())
}

async fn publish_swap_events(
    mint_url: &str,
    unit: &str,
    output_proofs: &[ProofData],
    event_ids_to_delete: &[String],
    pending_event_id: &str,
) -> Result<SwapPublishOutcome, String> {
    if output_proofs.is_empty() {
        return Err("No proofs to publish".to_string());
    }
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let valid_del_ids: Vec<String> = event_ids_to_delete
        .iter()
        .filter(|id| {
            if id.starts_with("pending_") {
                return false;
            }
            if EventId::from_hex(id).is_err() {
                log::warn!("Skipping invalid hex event ID in del list: {}", id);
                return false;
            }
            true
        })
        .cloned()
        .collect();
    let event_id_hex = super::events::publish_token_event(
        mint_url,
        unit,
        output_proofs,
        valid_del_ids,
        Some(pending_event_id.to_string()),
    )
    .await?;
    log::info!("Queued swap token event: {}", event_id_hex);
    Ok(SwapPublishOutcome::Published {
        event_id: event_id_hex,
    })
}

fn record_deletion_follow_up(
    result: Result<(), String>,
    pending_event_id: &str,
    mint_url: &str,
) -> Result<(), String> {
    if let Err(err) = result {
        let formatted = format!(
            "Swap deletion follow-up failed for pending_event_id={} mint={}: {}",
            pending_event_id, mint_url, err
        );
        log::error!("{}", formatted);
        Err(formatted)
    } else {
        Ok(())
    }
}

async fn publish_deletion_events(
    _client: &nostr_sdk::client::Client,
    event_ids_to_delete: &[String],
) -> Result<(), String> {
    if event_ids_to_delete.is_empty() {
        return Ok(());
    }
    let valid_count = event_ids_to_delete
        .iter()
        .filter(|id| EventId::from_hex(id).is_ok())
        .count();
    super::events::publish_token_deletion(event_ids_to_delete, "Swapped token")
        .await
        .map_err(|queue_err| {
            format!("Failed to queue swap deletion event for retry: {}", queue_err)
        })?;
    let invalid_count = event_ids_to_delete.len() - valid_count;
    if invalid_count > 0 {
        log::warn!("Skipped {} invalid event IDs in deletion", invalid_count);
    }
    Ok(())
}

pub async fn swap_refresh(mint_url: &str) -> Result<SwapResult, String> {
    swap_refresh_unit(mint_url, "sat").await
}

pub async fn swap_refresh_unit(mint_url: &str, unit: &str) -> Result<SwapResult, String> {
    let norm_unit = normalize_swap_unit(unit);
    let all_proofs = get_proofs_for_mint_unit(mint_url, &norm_unit)?;
    if all_proofs.is_empty() {
        return Err(format!("No {norm_unit} proofs found for this mint"));
    }
    let options = SwapOptions::all();
    execute_swap_with_nip60_for_unit(mint_url, &norm_unit, all_proofs, options).await
}

fn get_proofs_for_mint_unit(mint_url: &str, unit: &str) -> Result<Vec<ProofData>, String> {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    let normalized_url = normalize_mint_url(mint_url);
    let proofs: Vec<ProofData> = tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, &normalized_url) && normalize_cashu_unit(&t.unit) == norm_unit)
        .flat_map(|t| t.proofs.clone())
        .filter(|p| p.state.is_spendable())
        .collect();
    Ok(proofs)
}
