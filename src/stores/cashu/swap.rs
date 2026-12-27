//! Direct Swap Operations
//!
//! Exposes CDK's wallet.swap() for advanced use cases like:
//! - Keyset migration
//! - Proof consolidation
//! - Denomination optimization
//! - Atomic swaps between keysets
//!
//! # State Management
//!
//! `execute_swap_with_nip60()` provides full NIP-60 state management:
//!
//! The NIP-60 wrapper follows the pattern from send.rs:
//! - Acquire mint lock to prevent concurrent operations
//! - Execute CDK swap (has built-in try_proof_operation_or_reclaim)
//! - IMMEDIATELY update WALLET_TOKENS with pending event ID
//! - Attempt Nostr publish (safe to fail - local state already updated)
//! - Create history event (kind 7376)
//! - Sync CDK bridge state
//!
//! # Crash Recovery
//!
//! If the app crashes between CDK success and Nostr publish,
//! `sync_orphaned_cdk_proofs_to_nostr()` runs on startup and recovers
//! any proofs that exist in CDK but not in WALLET_TOKENS.
//!
//! Currently marked as dead_code - functions not yet wired to UI.
use super::events::update_token_event_id;
use super::internal::{
    build_preserved_non_unspent_tokens, create_ephemeral_wallet, get_non_spent_proofs_for_mint,
    safe_nip09_deletion_event_ids, snapshot_mint_event_secrets,
};
use super::proofs::{
    cdk_proof_to_proof_data, proof_data_to_cdk_proof, register_proofs_in_event_map,
};
use super::signals::InFlightGuard;
use super::signals::{try_acquire_mint_lock, WALLET_TOKENS};
use super::types::{
    InFlightSendRequest, ProofData, TokenData, WalletTokensStoreStoreExt,
};
use crate::platform::timestamp::now_secs;
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{cashu_cdk_bridge, nostr_client};
use cdk::nuts::SpendingConditions;
use dioxus::prelude::ReadableExt;
use nostr::prelude::EventId;

/// Maximum number of proofs per mint swap batch (prevents mint payload limits).
const BATCH_PROOF_SIZE: usize = 100;
/// Options for swap operations
#[derive(Debug, Clone, Default)]
pub struct SwapOptions {
    /// Target amount (None = swap all)
    pub amount: Option<u64>,
    /// Spending conditions for output proofs
    pub conditions: Option<SpendingConditions>,
    /// Include fee in output (true = fee taken from input)
    pub include_fee: bool,
}
impl SwapOptions {
    /// Create options for swapping all proofs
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
/// Result of a swap operation
#[derive(Debug, Clone)]
pub struct SwapResult {
    /// Total value of output proofs
    pub output_amount: u64,
    /// Fee paid for the swap
    pub fee_paid: u64,
}
/// Execute a swap with full NIP-60 state management
///
/// This is the safe version that updates both CDK and Nostr state.
/// Use this for UI-facing operations.
///
/// # Pattern (atomic local-first NIP-60 swap)
///
/// 1. Acquire mint lock
/// 2. Get event IDs for input proofs (for del tags)
/// 3. Call CDK swap() directly (has built-in try_proof_operation_or_reclaim)
/// 4. IMMEDIATELY update WALLET_TOKENS with pending_event_id
/// 5. Attempt Nostr publish (safe to fail - local state already updated)
/// 6. If publish fails, queue for retry
/// 7. Create history event
///
/// # NOTE
///
/// For amount=None swaps (refresh/consolidate), CDK stores all proofs
/// internally and returns None. We must fetch the new proofs from CDK's
/// localstore to publish to NIP-60.
pub async fn execute_swap_with_nip60(
    mint_url: &str,
    input_proofs: Vec<ProofData>,
    options: SwapOptions,
) -> Result<SwapResult, String> {
    if input_proofs.is_empty() {
        return Err("No input proofs provided".to_string());
    }
    let mint_url = normalize_mint_url(mint_url);
    let _lock = try_acquire_mint_lock(&mint_url)
        .ok_or_else(|| format!("Another operation in progress for {}", mint_url))?;
    let all_spendable = get_proofs_for_mint(&mint_url)?;
    if input_proofs.len() != all_spendable.len() {
        return Err(format!(
            "Incomplete proof set: got {} proofs, wallet has {} spendable proofs for {}. \
             Use get_proofs_for_mint() or a high-level function like swap_refresh().",
            input_proofs.len(),
            all_spendable.len(),
            mint_url,
        ));
    }
    let input_secrets_set: std::collections::HashSet<_> =
        input_proofs.iter().map(|p| &p.secret).collect();
    let wallet_secrets: std::collections::HashSet<_> =
        all_spendable.iter().map(|p| &p.secret).collect();
    if input_secrets_set != wallet_secrets {
        return Err(
            "Proof set mismatch: input proofs don't match wallet's spendable proofs. \
             Ensure you're passing the complete set from get_proofs_for_mint()."
                .to_string(),
        );
    }
    let event_secrets_before = snapshot_mint_event_secrets(&mint_url);
    let event_ids_to_replace: Vec<String> = event_secrets_before
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    let cdk_proofs: Vec<cdk::nuts::Proof> = input_proofs
        .iter()
        .map(proof_data_to_cdk_proof)
        .collect::<Result<Vec<_>, _>>()?;
    let input_value: u64 = cdk_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Input value overflow")?;
    let input_count = cdk_proofs.len();
    log::info!(
        "Executing NIP-60 swap: {} proofs ({} sats) at {}",
        input_count,
        input_value,
        mint_url
    );
    let tx_id = format!("swap_{}", uuid::Uuid::new_v4());
    let proof_secrets: Vec<String> = cdk_proofs.iter().map(|p| p.secret.to_string()).collect();
    let in_flight = InFlightSendRequest {
        transaction_id: tx_id.clone(),
        mint_url: mint_url.clone(),
        proof_secrets,
        amount: input_value,
        operation_type: super::types::OperationType::Swap,
        created_at: now_secs(),
    };
    super::signals::add_in_flight_send_request(in_flight);
    let mut in_flight_guard = InFlightGuard::new(tx_id.clone());
    // Inject NIP-60 proofs into CDK localstore first so `wallet.swap` can reserve them.
    let wallet = create_ephemeral_wallet(&mint_url, cdk_proofs.clone()).await?;
    let amount = options.amount.map(cdk::Amount::from);
    let split_target = cdk::amount::SplitTarget::default();
    if amount.is_none() && options.conditions.is_none() && cdk_proofs.len() > BATCH_PROOF_SIZE {
        for (idx, chunk) in cdk_proofs.chunks(BATCH_PROOF_SIZE).enumerate() {
            wallet
                .swap(
                    None,
                    split_target.clone(),
                    chunk.to_vec(),
                    None,
                    options.include_fee,
                    false,
                )
                .await
                .map_err(|e| format!("Swap batch {} failed: {}", idx + 1, e))?;
        }
    } else {
        wallet
            .swap(
                amount,
                split_target,
                cdk_proofs,
                options.conditions.clone(),
                options.include_fee,
                false,
            )
            .await
            .map_err(|e| format!("Swap failed: {}", e))?;
    }
    let non_spent = get_non_spent_proofs_for_mint(&mint_url, cdk::nuts::CurrencyUnit::Sat).await?;
    let output_proofs = non_spent.unspent;
    let output_value: u64 = output_proofs
        .iter()
        .map(|p| u64::from(p.amount))
        .try_fold(0u64, |acc, amt| acc.checked_add(amt))
        .ok_or("Output value overflow")?;
    let fee_paid = input_value.saturating_sub(output_value);
    let retained_secrets: std::collections::HashSet<String> = output_proofs
        .iter()
        .map(|p| p.secret.to_string())
        .collect();
    let preserved_non_unspent = build_preserved_non_unspent_tokens(
        &mint_url,
        "sat",
        &event_secrets_before,
        &non_spent.non_unspent,
        &non_spent.protected_secrets,
    );
    let pending_event_id = format!("pending_{}", uuid::Uuid::new_v4());
    update_local_state_after_swap(
        &mint_url,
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
    // Self-swaps/refreshes do not change net funds (aside from mint fees), so do
    // not emit a misleading `"in"` spending-history event for the full balance.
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
/// Update local state after swap using crash-safe atomic replacement
///
/// Uses add-before-delete pattern via atomic_token_replace: worst case on crash
/// is duplicate tokens (recoverable), never lost tokens.
fn update_local_state_after_swap(
    mint_url: &str,
    output_proofs: &[cdk::nuts::Proof],
    mut preserved_tokens: Vec<TokenData>,
    event_ids_to_delete: &[String],
    new_event_id: &str,
) -> Result<(), String> {
    if !output_proofs.is_empty() {
        let proof_data: Vec<ProofData> = output_proofs.iter().map(cdk_proof_to_proof_data).collect();
        preserved_tokens.push(TokenData {
            event_id: new_event_id.to_string(),
            mint: normalize_mint_url(mint_url),
            unit: "sat".to_string(),
            proofs: proof_data.clone(),
            created_at: now_secs(),
        });
        let new_balance =
            super::signals::atomic_token_replace(preserved_tokens, event_ids_to_delete)?;
        super::proofs::rebuild_proof_event_map();
        register_proofs_in_event_map(new_event_id, &proof_data);
        log::info!(
            "Local state updated after swap. Balance: {} sats",
            new_balance
        );
    } else {
        let new_balance =
            super::signals::atomic_token_replace(preserved_tokens, event_ids_to_delete)?;
        super::proofs::rebuild_proof_event_map();
        log::info!(
            "Local state updated after swap (0 unspent remaining). Balance: {} sats",
            new_balance
        );
    }
    Ok(())
}
/// Publish swap events to Nostr using nostr-sdk NIP-60 types
async fn publish_swap_events(
    mint_url: &str,
    output_proofs: &[cdk::nuts::Proof],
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
    let proof_data: Vec<ProofData> = output_proofs.iter().map(cdk_proof_to_proof_data).collect();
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
        "sat",
        &proof_data,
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
/// Publish deletion events for consumed token events
///
/// Note: Deletion events are only published AFTER the new token event is confirmed
/// published to at least one relay. This prevents the race condition where deletions
/// could be replayed before the token is accepted. If publishing fails, this function
/// handles its own retry logic via queue_event_for_retry.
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
/// Swap all proofs to fresh ones (privacy enhancement)
///
/// Uses full NIP-60 state management - updates WALLET_TOKENS and publishes to Nostr.
pub async fn swap_refresh(mint_url: &str) -> Result<SwapResult, String> {
    let all_proofs = get_proofs_for_mint(mint_url)?;
    if all_proofs.is_empty() {
        return Err("No proofs found for this mint".to_string());
    }
    let options = SwapOptions::all();
    execute_swap_with_nip60(mint_url, all_proofs, options).await
}
/// Get all proofs for a mint from local storage
fn get_proofs_for_mint(mint_url: &str) -> Result<Vec<ProofData>, String> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    let normalized_url = normalize_mint_url(mint_url);
    let proofs: Vec<ProofData> = tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, &normalized_url))
        .flat_map(|t| t.proofs.clone())
        .filter(|p| p.state.is_spendable())
        .collect();
    Ok(proofs)
}
