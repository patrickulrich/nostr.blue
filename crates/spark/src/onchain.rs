//! On-chain Bitcoin L1 deposit management (address generation, claiming, refunds)
//! and quote-locked full-drain cooperative exits with `optimize_leaves` retry.

use std::collections::{HashMap, HashSet};

use breez_sdk_spark::{
    BreezSdk, CheckRecoverFundsRequest, ClaimDeferredReason, ClaimDepositOutcome,
    ClaimDepositQuote, ClaimDepositRequest, CpfpFundingKind, DepositInfo, ExitTransactionStatus,
    Fee, FeePolicy, FetchClaimDepositQuoteRequest, GetInfoRequest,
    ImportUnilateralExitStateRequest, InstantClaimStatus, ListUnclaimedDepositsRequest,
    OptimizationMode, OptimizeLeavesRequest, PaymentRequest, PrepareRecoverFundsRequest,
    PrepareRecoverFundsResponse, PrepareSendPaymentRequest, ReceivePaymentMethod,
    ReceivePaymentRequest, RecoverFundsRequest, RecoverFundsResponse, RecoveryMethod,
    RecoveryTxKind, RecoveryVerdict, RefundDepositRequest, SendOnchainFeeQuote, SendPaymentMethod,
    SendPaymentOptions, SendPaymentRequest, SkippedLeafReason,
};
use serde::Deserialize;

use crate::crypto_envelope::open_bytes;
use crate::error::{SparkError, SparkResult};
use crate::models::{
    SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkClaimDepositQuoteOption,
    SparkCooperativeRecoveryFailure, SparkDepositMaxFee, SparkExitStateExport,
    SparkExitStateImportResult, SparkExitTxStatus, SparkOnchainSpeed,
    SparkPrepareRecoverFundsResult, SparkRecoverFundsResult, SparkRecoveryLeaf,
    SparkRecoveryMethod, SparkRecoverySelection, SparkRecoveryTransaction, SparkRecoveryTxKind,
    SparkRecoveryVerdict, SparkSkippedLeaf, SparkUnclaimedDeposit, SparkWithdrawOutcome,
    SparkWithdrawQuote,
};
use crate::payments::payment_to_row;
use crate::storage::SparkBlobStore;

pub(crate) const EXIT_STATE_DOMAIN_TAG: &str = "spark_exit_state_v1";

/// Legacy Wave 1 encrypted blob key for persisted unilateral exit pedigrees
/// (migrated one-time into [`crate::tree_store::EncryptedSparkTreeStore`] and deleted).
pub fn exit_state_blob_key(storage_key: &str) -> String {
    format!("{storage_key}_exit_state")
}

/// Load and decrypt a legacy Wave 1 `{storage_key}_exit_state` blob if present,
/// for one-time migration into [`crate::tree_store::EncryptedSparkTreeStore`].
pub(crate) async fn load_legacy_exit_state_blob<P: SparkBlobStore>(
    master_seed: &[u8; 64],
    blob_key: &str,
    backend: &P,
) -> SparkResult<Option<String>> {
    let Some(blob) = backend.load_blob(blob_key).await? else {
        return Ok(None);
    };
    if blob.is_empty() {
        return Ok(None);
    }
    let plaintext = open_bytes(master_seed, EXIT_STATE_DOMAIN_TAG, &blob)?;
    let json = String::from_utf8(plaintext.to_vec()).map_err(|e| {
        SparkError::Storage(format!("invalid UTF-8 in persisted Spark exit state: {e}"))
    })?;
    Ok(Some(json))
}

#[derive(Deserialize)]
struct ExitStateEnvelopeInspect {
    #[serde(default)]
    pedigrees: Vec<PedigreeInspect>,
}

#[derive(Deserialize)]
struct PedigreeInspect {
    leaf: NodeInspect,
    #[serde(default)]
    ancestors: Vec<NodeInspect>,
}

#[derive(Deserialize)]
struct NodeInspect {
    id: String,
    #[serde(default)]
    value: u64,
    #[serde(default)]
    parent_node_id: Option<String>,
}

fn pedigree_reaches_root(pedigree: &PedigreeInspect) -> bool {
    let mut parent_by_id: HashMap<&str, Option<&str>> =
        HashMap::with_capacity(pedigree.ancestors.len());
    for anc in &pedigree.ancestors {
        parent_by_id.insert(anc.id.as_str(), anc.parent_node_id.as_deref());
    }
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(pedigree.leaf.id.as_str());
    let mut cursor = pedigree.leaf.parent_node_id.as_deref();
    while let Some(parent_id) = cursor {
        if !visited.insert(parent_id) {
            return false;
        }
        match parent_by_id.get(parent_id) {
            Some(next_parent) => cursor = *next_parent,
            None => return false,
        }
    }
    true
}

/// Parse an exported unilateral exit state envelope to summarize leaf count,
/// total value, and how many leaves have complete ancestor chains back to a root.
pub fn analyze_exit_state_json(exit_state: &str) -> SparkExitStateExport {
    let mut total_leaves = 0usize;
    let mut complete_chains = 0usize;
    let mut incomplete_chains = 0usize;
    let mut total_value_sats = 0u64;

    if let Ok(env) = serde_json::from_str::<ExitStateEnvelopeInspect>(exit_state) {
        total_leaves = env.pedigrees.len();
        for p in &env.pedigrees {
            total_value_sats = total_value_sats.saturating_add(p.leaf.value);
            if pedigree_reaches_root(p) {
                complete_chains += 1;
            } else {
                incomplete_chains += 1;
            }
        }
    }

    SparkExitStateExport {
        exit_state: exit_state.to_string(),
        total_leaves,
        complete_chains,
        incomplete_chains,
        total_value_sats,
    }
}

pub async fn export_unilateral_exit_state(sdk: &BreezSdk) -> SparkResult<SparkExitStateExport> {
    let resp = sdk.export_unilateral_exit_state().await?;
    Ok(analyze_exit_state_json(&resp.exit_state))
}

pub async fn import_unilateral_exit_state(
    sdk: &BreezSdk,
    exit_state: &str,
) -> SparkResult<SparkExitStateImportResult> {
    let trimmed = exit_state.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput(
            "Paste a unilateral exit state JSON snapshot to import".into(),
        ));
    }
    let resp = sdk
        .import_unilateral_exit_state(ImportUnilateralExitStateRequest {
            exit_state: trimmed.to_string(),
        })
        .await?;
    Ok(SparkExitStateImportResult {
        imported_leaves: resp.imported_leaves,
        skipped_foreign_leaves: resp.skipped_foreign_leaves,
        skipped_conflicting_leaves: resp.skipped_conflicting_leaves,
        skipped_chains: resp.skipped_chains,
    })
}

fn map_recovery_method(m: RecoveryMethod) -> SparkRecoveryMethod {
    match m {
        RecoveryMethod::Cooperative => SparkRecoveryMethod::Cooperative,
        RecoveryMethod::Unilateral => SparkRecoveryMethod::Unilateral,
    }
}

fn format_skipped_reason(r: &SkippedLeafReason) -> String {
    match r {
        SkippedLeafReason::FeeExceedsValue => {
            "Recovery fee exceeds remaining leaf value at this fee rate".into()
        }
        SkippedLeafReason::FundsNotFound => {
            "No on-chain output holding this leaf's funds was found".into()
        }
        SkippedLeafReason::Unverified => {
            "Chain lookup could not verify this leaf's on-chain state".into()
        }
        SkippedLeafReason::OperatorsUnavailable => {
            "Spark operators were unavailable to locate this leaf".into()
        }
        SkippedLeafReason::NotRecoverable { message } => message.clone(),
    }
}

fn map_recovery_tx_kind(k: RecoveryTxKind) -> SparkRecoveryTxKind {
    match k {
        RecoveryTxKind::Cooperative => SparkRecoveryTxKind::Cooperative,
        RecoveryTxKind::FanOut => SparkRecoveryTxKind::FanOut,
        RecoveryTxKind::Node => SparkRecoveryTxKind::Node,
        RecoveryTxKind::Refund => SparkRecoveryTxKind::Refund,
        RecoveryTxKind::Sweep => SparkRecoveryTxKind::Sweep,
    }
}

fn map_exit_tx_status(s: ExitTransactionStatus) -> SparkExitTxStatus {
    match s {
        ExitTransactionStatus::Confirmed { block_height } => {
            SparkExitTxStatus::Confirmed { block_height }
        }
        ExitTransactionStatus::Ready => SparkExitTxStatus::Ready,
        ExitTransactionStatus::WaitingForDependencies => SparkExitTxStatus::WaitingForDependencies,
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height,
        } => SparkExitTxStatus::WaitingForTimelock {
            spendable_at_height,
        },
        ExitTransactionStatus::Unverified => SparkExitTxStatus::Unverified,
    }
}

fn map_recover_funds_response(resp: &RecoverFundsResponse) -> SparkResult<SparkRecoverFundsResult> {
    let recovery_json = serde_json::to_string(resp)
        .map_err(|e| SparkError::Sdk(format!("Failed serializing recovery state: {e}")))?;
    Ok(SparkRecoverFundsResult {
        recoverable_value_sats: resp.recoverable_value_sats,
        total_fee_sats: resp.total_fee_sats,
        cooperative_fee_sats: resp.cooperative_fee_sats,
        cpfp_fee_sats: resp.cpfp_fee_sats,
        fanout_fee_sats: resp.fanout_fee_sats,
        refund_fee_sats: resp.refund_fee_sats,
        sweep_fee_sats: resp.sweep_fee_sats,
        leaves: resp
            .leaves
            .iter()
            .map(|l| SparkRecoveryLeaf {
                leaf_id: l.leaf_id.clone(),
                value_sats: l.value_sats,
                method: map_recovery_method(l.method),
            })
            .collect(),
        failed: resp
            .failed
            .iter()
            .map(|f| SparkCooperativeRecoveryFailure {
                leaf_id: f.leaf_id.clone(),
                output_txid: f.output_txid.clone(),
                output_vout: f.output_vout,
                error: f.error.to_string(),
            })
            .collect(),
        transactions: resp
            .transactions
            .iter()
            .map(|tx| SparkRecoveryTransaction {
                kind: map_recovery_tx_kind(tx.kind),
                node_id: tx.node_id.clone(),
                txid: tx.txid.clone(),
                tx_hex: tx.tx_hex.clone(),
                cpfp_tx_hex: tx.cpfp_tx_hex.clone(),
                csv_timelock_blocks: tx.csv_timelock_blocks,
                depends_on: tx.depends_on.clone(),
                status: map_exit_tx_status(tx.status),
            })
            .collect(),
        fee_rate_sat_per_vbyte: resp.fee_rate_sat_per_vbyte,
        destination: resp.destination.clone(),
        recovery_json,
    })
}

/// Prepare a fund recovery quote (cooperative watchtower recoveries and/or unilateral exit leaves).
pub async fn prepare_recover_funds(
    sdk: &BreezSdk,
    destination: &str,
    fee_rate_sat_per_vbyte: u64,
    selection: SparkRecoverySelection,
) -> SparkResult<SparkPrepareRecoverFundsResult> {
    let dest = destination.trim();
    if dest.is_empty() {
        return Err(SparkError::InvalidInput(
            "Enter a destination Bitcoin L1 address for recovery".into(),
        ));
    }
    let resp = sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: fee_rate_sat_per_vbyte.max(1),
            // Pass P2WPKH funding kind so unilateral leaves needing CPFP can be quoted
            // cleanly rather than failing prepare_recover_funds outright.
            funding_kind: Some(CpfpFundingKind::P2wpkh),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: selection.into(),
        })
        .await?;

    let prepared_json = serde_json::to_string(&resp)
        .map_err(|e| SparkError::Sdk(format!("Failed serializing recovery quote: {e}")))?;

    Ok(SparkPrepareRecoverFundsResult {
        leaves: resp
            .leaves
            .iter()
            .map(|l| SparkRecoveryLeaf {
                leaf_id: l.leaf_id.clone(),
                value_sats: l.value_sats,
                method: map_recovery_method(l.method),
            })
            .collect(),
        skipped: resp
            .skipped
            .iter()
            .map(|s| SparkSkippedLeaf {
                leaf_id: s.leaf_id.clone(),
                value_sats: s.value_sats,
                reason: format_skipped_reason(&s.reason),
            })
            .collect(),
        recoverable_value_sats: resp.recoverable_value_sats,
        total_fee_sats: resp.total_fee_sats,
        cooperative_fee_sats: resp.cooperative_fee_sats,
        cpfp_fee_sats: resp.cpfp_fee_sats,
        fanout_fee_sats: resp.fanout_fee_sats,
        refund_fee_sats: resp.refund_fee_sats,
        sweep_fee_sats: resp.sweep_fee_sats,
        requires_external_funding: resp.funding.is_some(),
        funding_single_utxo_sats: resp.funding.as_ref().map(|f| f.single_utxo_sats),
        funding_branches_count: resp.funding.as_ref().map_or(0, |f| f.per_branch.len()),
        fee_rate_sat_per_vbyte: resp.fee_rate_sat_per_vbyte,
        destination: resp.destination,
        prepared_json,
    })
}

/// Build and sign recovery transactions without broadcasting (since `BreezSdk` does not
/// broadcast recovery transactions). Works with `signer: None` for cooperative watchtower
/// recoveries and unilateral leaves that do not require external CPFP funding.
pub async fn recover_funds(
    sdk: &BreezSdk,
    prepared_json: &str,
    cooperative_only: bool,
) -> SparkResult<SparkRecoverFundsResult> {
    let mut prepared: PrepareRecoverFundsResponse = serde_json::from_str(prepared_json.trim())
        .map_err(|e| SparkError::InvalidInput(format!("Invalid prepared recovery quote: {e}")))?;

    if cooperative_only {
        prepared
            .leaves
            .retain(|l| l.method == RecoveryMethod::Cooperative);
        prepared.funding = None;
    }

    if prepared.leaves.is_empty() {
        return Err(SparkError::InvalidInput(
            "No eligible leaves to recover in this quote".into(),
        ));
    }

    let has_unilateral = prepared
        .leaves
        .iter()
        .any(|l| l.method == RecoveryMethod::Unilateral);
    if has_unilateral && let Some(ref funding) = prepared.funding {
        return Err(SparkError::InvalidInput(format!(
            "Unilateral exit for these leaves requires external Bitcoin L1 CPFP funding ({} sats across {} branch(es)) and a CPFP signer. Export your unilateral exit state to recover with an external CPFP wallet, or recover cooperative leaves separately.",
            funding.single_utxo_sats,
            funding.per_branch.len()
        )));
    }

    let resp = sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared,
                funding_inputs: Vec::new(),
            },
            None,
        )
        .await?;

    map_recover_funds_response(&resp)
}

/// Check an existing recovery bundle against the Bitcoin chain to update confirmation
/// status, timelock readiness, and overall verdict (`Valid` / `Done` / `Redo`).
pub async fn check_recover_funds(
    sdk: &BreezSdk,
    recovery_json: &str,
) -> SparkResult<SparkCheckRecoverFundsResult> {
    let recovery: RecoverFundsResponse = serde_json::from_str(recovery_json.trim())
        .map_err(|e| SparkError::InvalidInput(format!("Invalid recovery bundle JSON: {e}")))?;
    let resp = sdk
        .check_recover_funds(CheckRecoverFundsRequest { recovery })
        .await?;
    let mapped = map_recover_funds_response(&resp.recovery)?;
    let verdict = match resp.verdict {
        RecoveryVerdict::Valid => SparkRecoveryVerdict::Valid,
        RecoveryVerdict::Done => SparkRecoveryVerdict::Done,
        RecoveryVerdict::Redo { reason } => SparkRecoveryVerdict::Redo {
            reason: format!("{reason:?}"),
        },
    };
    Ok(SparkCheckRecoverFundsResult {
        recovery: mapped,
        verdict,
    })
}

/// Project `DepositInfo` into an SDK-free [`SparkUnclaimedDeposit`].
pub fn deposit_to_ui(d: &DepositInfo) -> SparkUnclaimedDeposit {
    let is_claim_submitted = matches!(
        d.instant_claim_status,
        Some(InstantClaimStatus::Submitted { .. })
    );
    let is_already_claimed = matches!(d.instant_claim_status, Some(InstantClaimStatus::Claimed));
    SparkUnclaimedDeposit {
        txid: d.txid.clone(),
        vout: d.vout,
        amount_sats: d.amount_sats,
        is_mature: d.is_mature,
        claim_error: d.claim_error.as_ref().map(ToString::to_string),
        refund_txid: d.refund_tx_id.clone(),
        is_claim_submitted,
        is_already_claimed,
    }
}

/// Generate or retrieve the static on-chain Bitcoin L1 deposit address.
pub async fn get_bitcoin_deposit_address(
    sdk: &BreezSdk,
    new_address: bool,
) -> SparkResult<String> {
    let resp = sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress {
                new_address: Some(new_address),
            },
        })
        .await?;
    Ok(resp.payment_request)
}

/// List all pending / unclaimed L1 Bitcoin deposits.
pub async fn list_unclaimed_deposits(sdk: &BreezSdk) -> SparkResult<Vec<SparkUnclaimedDeposit>> {
    let resp = sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?;
    Ok(resp.deposits.iter().map(deposit_to_ui).collect())
}

fn map_claim_deposit_quote_option(q: ClaimDepositQuote) -> SparkClaimDepositQuoteOption {
    SparkClaimDepositQuoteOption {
        confirmations_required: q.confirmations_required,
        credit_amount_sats: q.credit_amount_sats,
        fee_sats: q.fee_sats,
        max_fee_sats: q.max_fee_sats,
        is_estimate: q.is_estimate,
    }
}

/// Fetch a live fee quote preview (instant/early if offered + mature) for claiming
/// an unclaimed Bitcoin L1 deposit before submitting a manual claim.
pub async fn fetch_claim_deposit_quote(
    sdk: &BreezSdk,
    txid: &str,
    vout: u32,
) -> SparkResult<SparkClaimDepositQuote> {
    let clean_txid = txid.trim().to_string();
    if clean_txid.is_empty() {
        return Err(SparkError::InvalidInput("Missing deposit txid".into()));
    }
    let resp = sdk
        .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
            txid: clean_txid.clone(),
            vout,
        })
        .await?;
    Ok(SparkClaimDepositQuote {
        txid: clean_txid,
        vout,
        amount_sats: resp.amount_sats,
        confirmations: resp.confirmations,
        instant: resp.instant.map(map_claim_deposit_quote_option),
        mature: map_claim_deposit_quote_option(resp.mature),
    })
}

/// Claim an unclaimed L1 deposit into the Spark balance using an explicit caller-approved
/// [`SparkDepositMaxFee`] ceiling (without injecting a hardcoded `1_000 ppm` cap on manual claims).
pub async fn claim_deposit(
    sdk: &BreezSdk,
    txid: &str,
    vout: u32,
    max_fee: SparkDepositMaxFee,
) -> SparkResult<String> {
    let sdk_max_fee = max_fee.into_sdk_max_fee().ok_or_else(|| {
        SparkError::InvalidInput(
            "Specify an explicit maximum claim fee to manually claim this deposit".into(),
        )
    })?;
    let resp = sdk
        .claim_deposit(ClaimDepositRequest {
            txid: txid.trim().to_string(),
            vout,
            max_fee: Some(sdk_max_fee),
        })
        .await?;

    match resp.outcome {
        ClaimDepositOutcome::Settled { payment } => {
            Ok(format!("Deposit settled ({} sats)", payment.amount))
        }
        ClaimDepositOutcome::Submitted => {
            Ok("Deposit claim submitted — crediting shortly.".to_string())
        }
        ClaimDepositOutcome::Deferred { reason } => match reason {
            ClaimDeferredReason::MaxFeeExceeded {
                required_fee_sats,
                max_fee_sats,
            } => Err(SparkError::Sdk(format!(
                "Claim deferred: required fee ({required_fee_sats} sats) exceeds ceiling ({max_fee_sats} sats)"
            ))),
            ClaimDeferredReason::NoEarlyClaimAvailable => Ok(
                "Waiting for additional confirmations before automatic maturity claim.".to_string(),
            ),
            ClaimDeferredReason::ProviderDeclined { message } => {
                Err(SparkError::Sdk(format!("Early claim declined: {message}")))
            }
        },
    }
}

/// Refund an unclaimed on-chain deposit back to an external Bitcoin L1 address.
pub async fn refund_deposit(
    sdk: &BreezSdk,
    txid: &str,
    vout: u32,
    destination_address: &str,
    fee_sat_per_vbyte: u64,
) -> SparkResult<String> {
    let dest = destination_address.trim();
    if dest.is_empty() {
        return Err(SparkError::InvalidInput(
            "Enter a destination Bitcoin address for refund".into(),
        ));
    }
    let resp = sdk
        .refund_deposit(RefundDepositRequest {
            txid: txid.trim().to_string(),
            vout,
            destination_address: dest.to_string(),
            fee: Fee::Rate {
                sat_per_vbyte: fee_sat_per_vbyte.max(1),
            },
        })
        .await?;
    Ok(resp.tx_id)
}

/// Script-accurate Bitcoin Core dust threshold (in satoshis) for `address`:
/// - P2WPKH (`bc1q...` 20B): 294 sats
/// - P2TR (`bc1p...` 32B) / P2WSH (`bc1q...` 32B): 330 sats
/// - P2SH (`3...`): 540 sats
/// - P2PKH (`1...`): 546 sats
///
/// Falls back to `546` sats if the address cannot be parsed as a standard Bitcoin script.
pub(crate) fn bitcoin_dust_limit_sats(address: &str) -> u64 {
    address
        .trim()
        .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
        .map(|addr| {
            addr.assume_checked()
                .script_pubkey()
                .minimal_non_dust()
                .to_sat()
        })
        .unwrap_or(546)
}

pub(crate) fn ensure_withdraw_above_dust(address: &str, net_sats: u64) -> SparkResult<()> {
    let dust_limit = bitcoin_dust_limit_sats(address);
    if net_sats < dust_limit {
        return Err(SparkError::DustWithdraw);
    }
    Ok(())
}

fn fee_for_speed(quote: &SendOnchainFeeQuote, speed: SparkOnchainSpeed) -> u64 {
    match speed {
        SparkOnchainSpeed::Slow => quote.speed_slow.total_fee_sat(),
        SparkOnchainSpeed::Medium => quote.speed_medium.total_fee_sat(),
        SparkOnchainSpeed::Fast => quote.speed_fast.total_fee_sat(),
    }
}

async fn prepare_full_drain_internal(
    sdk: &BreezSdk,
    destination_address: &str,
    speed: SparkOnchainSpeed,
    gross_sats: u64,
) -> SparkResult<(breez_sdk_spark::PrepareSendPaymentResponse, SparkWithdrawQuote)> {
    let dest = destination_address.trim();
    if dest.is_empty() {
        return Err(SparkError::InvalidInput(
            "Enter a Bitcoin on-chain destination address".into(),
        ));
    }
    if gross_sats == 0 {
        return Err(SparkError::InsufficientFunds(
            "Spark balance is 0 sats".into(),
        ));
    }
    let prep = sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: dest.to_string(),
            },
            amount: Some(u128::from(gross_sats)),
            token_identifier: None,
            conversion_options: None,
            fee_policy: Some(FeePolicy::FeesIncluded),
        })
        .await?;

    let SendPaymentMethod::BitcoinAddress {
        ref address,
        ref fee_quote,
    } = prep.payment_method
    else {
        return Err(SparkError::UnsupportedMethod(
            "Destination must be a valid Bitcoin on-chain address".into(),
        ));
    };

    let fee_sats = fee_for_speed(fee_quote, speed);
    let net_sats = gross_sats.saturating_sub(fee_sats);
    ensure_withdraw_above_dust(&address.address, net_sats)?;

    let quote = SparkWithdrawQuote {
        destination_address: address.address.clone(),
        speed,
        gross_sats,
        fee_sats,
        net_sats,
        expires_at: fee_quote.expires_at,
        quote_id: fee_quote.id.clone(),
    };
    Ok((prep, quote))
}

/// Quote a full-drain cooperative L1 Bitcoin exit using `FeePolicy::FeesIncluded`.
///
/// Always syncs balance (`ensure_synced: true`), rejects non-Bitcoin destinations,
/// and rejects uneconomical dust drains where `net_sats` falls below the script-accurate
/// Bitcoin Core dust floor for the destination output type.
pub async fn quote_full_drain_withdraw(
    sdk: &BreezSdk,
    destination_address: &str,
    speed: SparkOnchainSpeed,
) -> SparkResult<SparkWithdrawQuote> {
    let info = sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(true),
        })
        .await?;
    let (_, quote) =
        prepare_full_drain_internal(sdk, destination_address, speed, info.balance_sats).await?;
    Ok(quote)
}

fn coop_exit_idempotency_key(confirmed: &SparkWithdrawQuote) -> String {
    if confirmed.quote_id.trim().is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    let mut h = blake3::Hasher::new();
    h.update(b"nostrblue-spark-coop-exit-v2:");
    let qid = confirmed.quote_id.as_bytes();
    h.update(&(qid.len() as u64).to_le_bytes());
    h.update(qid);
    let dest = confirmed.destination_address.as_bytes();
    h.update(&(dest.len() as u64).to_le_bytes());
    h.update(dest);
    h.update(&confirmed.gross_sats.to_le_bytes());
    h.update(&confirmed.fee_sats.to_le_bytes());
    h.update(&confirmed.net_sats.to_le_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&h.finalize().as_bytes()[..16]);
    // RFC 9562 UUIDv8 (custom hash-derived) with RFC 4122 variant bits so
    // breez-sdk-spark's `TransferId::from_str` (`Uuid::from_str`) accepts it.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Execute a previously confirmed full-drain L1 cooperative exit.
///
/// - Verifies the live re-prepared quote still matches the user-confirmed
///   `gross_sats` / `fee_sats` / `net_sats` before sending.
/// - On leaf fragmentation (`insufficient funds`), runs ONE full
///   `optimize_leaves(OptimizationMode::Full)` pass, re-quotes, and returns
///   [`SparkWithdrawOutcome::ReconfirmRequired`] if fee or net amount changed.
pub async fn execute_quoted_withdraw(
    sdk: &BreezSdk,
    confirmed: &SparkWithdrawQuote,
) -> SparkResult<SparkWithdrawOutcome> {
    let (prep, live_quote) = prepare_full_drain_internal(
        sdk,
        &confirmed.destination_address,
        confirmed.speed,
        confirmed.gross_sats,
    )
    .await?;

    if live_quote.fee_sats != confirmed.fee_sats || live_quote.net_sats != confirmed.net_sats {
        return Ok(SparkWithdrawOutcome::ReconfirmRequired {
            updated_quote: live_quote,
            reason: "Network fee changed since your quote was generated. Please confirm the updated fee."
                .to_string(),
        });
    }

    // Canonical quote-bound UUID idempotency key reused across the optional leaf-consolidation
    // retry so transient post-submission errors can never double-withdraw on-chain while
    // distinct quotes for identical destination/amounts never replay historical exits.
    let idem_key = coop_exit_idempotency_key(confirmed);

    let send_res = sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prep,
            options: Some(SendPaymentOptions::BitcoinAddress {
                confirmation_speed: confirmed.speed.into(),
            }),
            idempotency_key: Some(idem_key.clone()),
        })
        .await;

    match send_res {
        Ok(resp) => {
            let row = payment_to_row(&resp.payment);
            if matches!(row.status, crate::SparkPaymentStatus::Failed) {
                return Err(SparkError::Sdk(format!(
                    "On-chain cooperative exit failed (id: {})",
                    row.id
                )));
            }
            Ok(SparkWithdrawOutcome::Completed(Box::new(row)))
        }
        Err(err) => {
            let lower = err.to_string().to_ascii_lowercase();
            let looks_like_fragmentation = (lower.contains("leaf") || lower.contains("leaves"))
                && (lower.contains("fragment")
                    || lower.contains("too many")
                    || lower.contains("consolidat")
                    || lower.contains("insufficient")
                    || lower.contains("swap"));
            if !looks_like_fragmentation {
                return Err(err.into());
            }

            // Single leaf-consolidation pass, then re-quote.
            sdk.optimize_leaves(OptimizeLeavesRequest {
                mode: OptimizationMode::Full,
            })
            .await?;

            let info = sdk
                .get_info(GetInfoRequest {
                    ensure_synced: Some(true),
                })
                .await?;
            let (retry_prep, updated_quote) = prepare_full_drain_internal(
                sdk,
                &confirmed.destination_address,
                confirmed.speed,
                info.balance_sats,
            )
            .await?;

            if updated_quote.gross_sats != confirmed.gross_sats
                || updated_quote.fee_sats != confirmed.fee_sats
                || updated_quote.net_sats != confirmed.net_sats
            {
                return Ok(SparkWithdrawOutcome::ReconfirmRequired {
                    updated_quote,
                    reason: "Leaves were consolidated and the fee/net amount changed. Confirm to broadcast."
                        .to_string(),
                });
            }

            let resp = sdk
                .send_payment(SendPaymentRequest {
                    prepare_response: retry_prep,
                    options: Some(SendPaymentOptions::BitcoinAddress {
                        confirmation_speed: confirmed.speed.into(),
                    }),
                    idempotency_key: Some(idem_key),
                })
                .await?;
            let row = payment_to_row(&resp.payment);
            if matches!(row.status, crate::SparkPaymentStatus::Failed) {
                return Err(SparkError::Sdk(format!(
                    "On-chain cooperative exit failed after consolidation (id: {})",
                    row.id
                )));
            }
            Ok(SparkWithdrawOutcome::Completed(Box::new(row)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quote(quote_id: &str) -> SparkWithdrawQuote {
        SparkWithdrawQuote {
            destination_address: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".to_string(),
            speed: SparkOnchainSpeed::Medium,
            gross_sats: 100_000,
            fee_sats: 1_500,
            net_sats: 98_500,
            expires_at: 1_800_000_000,
            quote_id: quote_id.to_string(),
        }
    }

    #[test]
    fn coop_exit_idempotency_key_is_valid_canonical_uuid() {
        let quote = sample_quote("quote-abc-123");
        let key = coop_exit_idempotency_key(&quote);
        let parsed = uuid::Uuid::parse_str(&key).expect("must parse as canonical UUID");
        assert_eq!(parsed.get_version_num(), 8);
        assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
        // Deterministic across retries of the exact same confirmed quote.
        assert_eq!(key, coop_exit_idempotency_key(&quote));
    }

    #[test]
    fn coop_exit_idempotency_key_distinguishes_distinct_quotes_for_same_destination_and_amount() {
        let q1 = sample_quote("quote-1");
        let q2 = sample_quote("quote-2");
        assert_ne!(
            coop_exit_idempotency_key(&q1),
            coop_exit_idempotency_key(&q2)
        );
    }

    #[test]
    fn coop_exit_idempotency_key_falls_back_to_fresh_uuid_when_quote_id_empty() {
        let q = sample_quote("   ");
        let k1 = coop_exit_idempotency_key(&q);
        let k2 = coop_exit_idempotency_key(&q);
        assert!(uuid::Uuid::parse_str(&k1).is_ok());
        assert!(uuid::Uuid::parse_str(&k2).is_ok());
        assert_ne!(k1, k2);
    }

    #[tokio::test]
    async fn legacy_exit_state_blob_decrypts_and_rejects_wrong_seed() {
        let backend = crate::storage::InMemorySparkBlobStore::new();
        let seed = [0x42u8; 64];
        let key = exit_state_blob_key("spark_wallet_abcd_12345678");
        assert_eq!(key, "spark_wallet_abcd_12345678_exit_state");

        assert_eq!(
            load_legacy_exit_state_blob(&seed, &key, &backend)
                .await
                .unwrap(),
            None
        );

        let state_v1 = r#"{"version":2,"network":"Mainnet","identity_public_key":"02aa","pedigrees":[{"leaf":{"id":"leaf1","value":1000,"parent_node_id":null},"ancestors":[]}]}"#;
        let sealed = crate::crypto_envelope::seal_bytes(
            &seed,
            EXIT_STATE_DOMAIN_TAG,
            state_v1.as_bytes(),
        )
        .unwrap();
        backend.save_blob(&key, &sealed).await.unwrap();

        assert_eq!(
            load_legacy_exit_state_blob(&seed, &key, &backend)
                .await
                .unwrap()
                .as_deref(),
            Some(state_v1)
        );

        // Wrong seed fails decryption cleanly.
        assert!(
            load_legacy_exit_state_blob(&[0x99u8; 64], &key, &backend)
                .await
                .is_err()
        );
    }

    #[test]
    fn analyze_exit_state_json_detects_complete_incomplete_and_cyclic_pedigrees() {
        let json = r#"{
            "version": 2,
            "network": "Mainnet",
            "identity_public_key": "02aa",
            "pedigrees": [
                {
                    "leaf": { "id": "root_leaf", "value": 1000, "parent_node_id": null },
                    "ancestors": []
                },
                {
                    "leaf": { "id": "child_leaf", "value": 2500, "parent_node_id": "mid" },
                    "ancestors": [
                        { "id": "mid", "value": 5000, "parent_node_id": "root" },
                        { "id": "root", "value": 10000, "parent_node_id": null }
                    ]
                },
                {
                    "leaf": { "id": "orphan_leaf", "value": 750, "parent_node_id": "missing_parent" },
                    "ancestors": []
                },
                {
                    "leaf": { "id": "cyclic_leaf", "value": 500, "parent_node_id": "a" },
                    "ancestors": [
                        { "id": "a", "value": 500, "parent_node_id": "b" },
                        { "id": "b", "value": 500, "parent_node_id": "a" }
                    ]
                }
            ]
        }"#;
        let summary = analyze_exit_state_json(json);
        assert_eq!(summary.total_leaves, 4);
        assert_eq!(summary.complete_chains, 2);
        assert_eq!(summary.incomplete_chains, 2);
        assert_eq!(summary.total_value_sats, 4_750);
    }

    #[test]
    fn bitcoin_dust_limit_matches_bitcoin_core_script_thresholds() {
        // P2WPKH (20-byte witness v0): 294 sats
        let p2wpkh = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
        assert_eq!(bitcoin_dust_limit_sats(p2wpkh), 294);
        assert!(matches!(
            ensure_withdraw_above_dust(p2wpkh, 293),
            Err(SparkError::DustWithdraw)
        ));
        assert!(ensure_withdraw_above_dust(p2wpkh, 294).is_ok());

        // P2TR (32-byte witness v1): 330 sats
        let p2tr = "bc1p5cyxnuxmeuwuvkwfem96lqzszd02n6xdcjrs20cac6yqjjwudpxqkedrcr";
        assert_eq!(bitcoin_dust_limit_sats(p2tr), 330);
        assert!(matches!(
            ensure_withdraw_above_dust(p2tr, 329),
            Err(SparkError::DustWithdraw)
        ));
        assert!(ensure_withdraw_above_dust(p2tr, 330).is_ok());

        // P2WSH (32-byte witness v0): 330 sats
        let p2wsh = "bc1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3qccfmv3";
        assert_eq!(bitcoin_dust_limit_sats(p2wsh), 330);
        assert!(matches!(
            ensure_withdraw_above_dust(p2wsh, 329),
            Err(SparkError::DustWithdraw)
        ));
        assert!(ensure_withdraw_above_dust(p2wsh, 330).is_ok());

        // P2SH (3...): 540 sats
        let p2sh = "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy";
        assert_eq!(bitcoin_dust_limit_sats(p2sh), 540);
        assert!(matches!(
            ensure_withdraw_above_dust(p2sh, 539),
            Err(SparkError::DustWithdraw)
        ));
        assert!(ensure_withdraw_above_dust(p2sh, 540).is_ok());

        // P2PKH (1...): 546 sats
        let p2pkh = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";
        assert_eq!(bitcoin_dust_limit_sats(p2pkh), 546);
        assert!(matches!(
            ensure_withdraw_above_dust(p2pkh, 545),
            Err(SparkError::DustWithdraw)
        ));
        assert!(ensure_withdraw_above_dust(p2pkh, 546).is_ok());

        // Unparseable address falls back conservatively to 546 sats.
        assert_eq!(bitcoin_dust_limit_sats("not-a-bitcoin-address"), 546);
    }
}
