//! On-chain Bitcoin L1 deposit management (address generation, claiming, refunds)
//! and quote-locked full-drain cooperative exits with `optimize_leaves` retry.

use breez_sdk_spark::{
    BreezSdk, ClaimDeferredReason, ClaimDepositOutcome, ClaimDepositRequest, DepositInfo, Fee,
    FeePolicy, GetInfoRequest, InstantClaimStatus, ListUnclaimedDepositsRequest, MaxFee,
    MaxOnchainFee, OptimizationMode, OptimizeLeavesRequest, PaymentRequest,
    PrepareSendPaymentRequest, ReceivePaymentMethod, ReceivePaymentRequest, RefundDepositRequest,
    SendOnchainFeeQuote, SendPaymentMethod, SendPaymentOptions, SendPaymentRequest,
};

use crate::error::{SparkError, SparkResult};
use crate::models::{
    SparkOnchainSpeed, SparkUnclaimedDeposit, SparkWithdrawOutcome, SparkWithdrawQuote,
};
use crate::payments::payment_to_row;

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

/// Claim an unclaimed L1 deposit into the Spark balance using recommended network fee + leeway.
pub async fn claim_deposit(
    sdk: &BreezSdk,
    txid: &str,
    vout: u32,
    leeway_sat_per_vbyte: u64,
) -> SparkResult<String> {
    let resp = sdk
        .claim_deposit(ClaimDepositRequest {
            txid: txid.trim().to_string(),
            vout,
            max_fee: Some(MaxFee {
                onchain: MaxOnchainFee::NetworkRecommended {
                    leeway_sat_per_vbyte,
                },
                proportional_ppm: Some(1_000),
                fixed_sats: None,
            }),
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
    if net_sats == 0 {
        return Err(SparkError::DustWithdraw);
    }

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
/// and rejects uneconomical dust drains where `net_sats == 0`.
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

    // Deterministic quote-bound idempotency key reused across the optional leaf-consolidation
    // retry so transient post-submission errors can never double-withdraw on-chain.
    let idem_key = {
        let mut h = blake3::Hasher::new();
        h.update(b"nostrblue-spark-coop-exit-v1:");
        h.update(confirmed.destination_address.as_bytes());
        h.update(&confirmed.gross_sats.to_le_bytes());
        h.update(&confirmed.fee_sats.to_le_bytes());
        h.update(&confirmed.net_sats.to_le_bytes());
        format!("exit-{}", &h.finalize().to_hex()[..32])
    };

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
