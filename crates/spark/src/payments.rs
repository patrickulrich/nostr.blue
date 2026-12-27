//! 3-state Lightning BOLT11 payment execution, multi-method send preview/send,
//! invoice creation, LNURL-withdraw, and token-safe payment row projection.

use breez_sdk_spark::{
    Bolt11InvoiceDescription, BreezSdk, ConversionInfo, FeePolicy, FetchLightningSendStatusRequest,
    InputType, LnurlPayRequest, LnurlWithdrawRequest, Payment, PaymentDetails, PaymentMethod,
    PaymentRequest, PaymentStatus, PaymentType, PrepareLnurlPayRequest, PrepareSendPaymentRequest,
    ReceivePaymentMethod, ReceivePaymentRequest, SdkError, SendPaymentMethod, SendPaymentOptions,
    SendPaymentRequest,
};
use uuid::Uuid;

use crate::error::{SparkError, SparkResult};
use crate::models::{
    SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentDirection, SparkPaymentKind,
    SparkPaymentRow, SparkPaymentStatus, SparkSendPreview,
};
use crate::seed::DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS;
use crate::tokens::format_token_amount;

/// Project a `breez_sdk_spark::Payment` into an SDK-free [`SparkPaymentRow`].
///
/// Guarantees:
/// - 3-state status fidelity (`Completed` / `Pending` / `Failed` preserved verbatim).
/// - Non-BTC `PaymentDetails::Token` rows NEVER cast `u128` base units to sats;
///   `amount_sats` is strictly `None` and `token_display_amount` uses lossless decimal scaling.
pub fn payment_to_row(payment: &Payment) -> SparkPaymentRow {
    let direction = match payment.payment_type {
        PaymentType::Send => SparkPaymentDirection::Send,
        PaymentType::Receive => SparkPaymentDirection::Receive,
    };
    let status = match payment.status {
        PaymentStatus::Completed => SparkPaymentStatus::Completed,
        PaymentStatus::Pending => SparkPaymentStatus::Pending,
        PaymentStatus::Failed => SparkPaymentStatus::Failed,
    };
    let kind = match payment.method {
        PaymentMethod::Lightning => SparkPaymentKind::Lightning,
        PaymentMethod::Spark => SparkPaymentKind::Spark,
        PaymentMethod::Token => SparkPaymentKind::Token,
        PaymentMethod::Deposit => SparkPaymentKind::Deposit,
        PaymentMethod::Withdraw => SparkPaymentKind::Withdraw,
        PaymentMethod::Unknown => SparkPaymentKind::Unknown,
    };

    let mut amount_sats = if matches!(payment.details, Some(PaymentDetails::Token { .. }))
        || payment.method == PaymentMethod::Token
    {
        None
    } else {
        u64::try_from(payment.amount).ok()
    };
    let fees_sats = if amount_sats.is_some() {
        u64::try_from(payment.fees).unwrap_or(0)
    } else {
        0
    };

    let mut token_display_amount = None;
    let mut token_ticker = None;
    let mut token_name = None;
    let mut description = None;
    let mut invoice = None;
    let mut payment_hash = None;
    let mut preimage = None;
    let mut txid = None;
    let mut destination_address = None;
    let mut lightning_address = None;
    let mut is_conversion = payment.conversion_details.is_some();
    let mut conversion_label = None;

    let describe_conversion = |ci: &ConversionInfo| -> String {
        match ci {
            ConversionInfo::Amm { .. } => "Spark AMM Conversion".to_string(),
            ConversionInfo::Orchestra { chain, asset, .. } => {
                format!("Cross-chain ({asset} / {chain})")
            }
            ConversionInfo::Boltz { chain, asset, .. } => {
                format!("Swap ({asset} / {chain})")
            }
        }
    };

    match &payment.details {
        Some(PaymentDetails::Lightning {
            description: desc,
            invoice: inv,
            htlc_details,
            lnurl_pay_info,
            lnurl_receive_metadata,
            conversion_info,
            ..
        }) => {
            description = desc
                .clone()
                .or_else(|| lnurl_pay_info.as_ref().and_then(|i| i.comment.clone()))
                .or_else(|| {
                    lnurl_receive_metadata
                        .as_ref()
                        .and_then(|m| m.sender_comment.clone())
                });
            invoice = Some(inv.clone());
            payment_hash = Some(htlc_details.payment_hash.clone());
            preimage = htlc_details.preimage.clone();
            lightning_address = lnurl_pay_info
                .as_ref()
                .and_then(|i| i.ln_address.clone())
                .or_else(|| {
                    lnurl_receive_metadata
                        .as_ref()
                        .and_then(|m| m.lightning_address.clone())
                });
            if let Some(ci) = conversion_info {
                is_conversion = true;
                conversion_label = Some(describe_conversion(ci));
            }
        }
        Some(PaymentDetails::Spark {
            invoice_details,
            htlc_details,
            conversion_info,
        }) => {
            if let Some(inv) = invoice_details {
                description = inv.description.clone();
                invoice = Some(inv.invoice.clone());
            }
            if let Some(htlc) = htlc_details {
                payment_hash = Some(htlc.payment_hash.clone());
                preimage = htlc.preimage.clone();
            }
            if let Some(ci) = conversion_info {
                is_conversion = true;
                conversion_label = Some(describe_conversion(ci));
            }
        }
        Some(PaymentDetails::Token {
            metadata,
            tx_hash,
            invoice_details,
            conversion_info,
            ..
        }) => {
            // Strictly isolate token base units from satoshi balances/fiat.
            amount_sats = None;
            token_display_amount = Some(format_token_amount(payment.amount, metadata.decimals));
            token_ticker = Some(metadata.ticker.clone());
            token_name = Some(metadata.name.clone());
            txid = Some(tx_hash.clone());
            if let Some(inv) = invoice_details {
                description = inv.description.clone();
                invoice = Some(inv.invoice.clone());
            }
            if let Some(ci) = conversion_info {
                is_conversion = true;
                conversion_label = Some(describe_conversion(ci));
            }
        }
        Some(PaymentDetails::Deposit { tx_id, .. }) => {
            txid = Some(tx_id.clone());
        }
        Some(PaymentDetails::Withdraw {
            tx_id,
            destination_address: dest,
            ..
        }) => {
            txid = Some(tx_id.clone());
            destination_address = Some(dest.clone());
        }
        None => {}
    }

    SparkPaymentRow {
        id: payment.id.clone(),
        direction,
        status,
        kind,
        amount_sats,
        fees_sats,
        token_display_amount,
        token_ticker,
        token_name,
        timestamp: payment.timestamp,
        description,
        invoice,
        payment_hash,
        preimage,
        txid,
        destination_address,
        lightning_address,
        is_conversion,
        conversion_label,
    }
}

fn extract_verified_preimage(payment: &Payment) -> Option<String> {
    let raw = match &payment.details {
        Some(PaymentDetails::Lightning { htlc_details, .. }) => htlc_details.preimage.as_deref(),
        Some(PaymentDetails::Spark {
            htlc_details: Some(htlc),
            ..
        }) => htlc.preimage.as_deref(),
        _ => None,
    }?;
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_definite_pre_send_error(err: &SdkError) -> bool {
    match err {
        SdkError::InvalidInput(_) => true,
        _ => {
            let msg = err.to_string().to_ascii_lowercase();
            msg.contains("insufficient")
                || msg.contains("expired")
                || msg.contains("invalid invoice")
                || msg.contains("wrong network")
                || msg.contains("amountless")
        }
    }
}

/// Pay a BOLT11 invoice over Lightning with `prefer_spark: false` and strict
/// 3-state outcome verification (`Paid` / `Ambiguous` / `Failed`).
///
/// - `prefer_spark = false` guarantees Lightning settlement so NIP-57 zaps emit
///   `kind:9735` zap receipts reliably and Blossom/Marketplace obtain a 64-hex preimage.
/// - `send_payment` returns `PaymentStatus::Pending` or `Failed` WITHOUT returning `Err`;
///   we inspect `payment.status` explicitly and cross-check uncertain sends via
///   `fetch_lightning_send_status`.
pub async fn pay_bolt11_verified(
    sdk: &BreezSdk,
    bolt11: &str,
    amount_sats_override: Option<u64>,
    idempotency_key: Option<String>,
    timeout_secs: Option<u32>,
) -> SparkPayOutcome {
    let trimmed = bolt11.trim();
    if trimmed.is_empty() {
        return SparkPayOutcome::Failed {
            before_send: true,
            reason: "Empty BOLT11 invoice".to_string(),
        };
    }

    let prepared = match sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: trimmed.to_string(),
            },
            amount: amount_sats_override.map(u128::from),
            token_identifier: None,
            conversion_options: None,
            fee_policy: Some(FeePolicy::FeesExcluded),
        })
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return SparkPayOutcome::Failed {
                before_send: true,
                reason: err.to_string(),
            };
        }
    };

    if !matches!(prepared.payment_method, SendPaymentMethod::Bolt11Invoice { .. }) {
        return SparkPayOutcome::Failed {
            before_send: true,
            reason: "Input is not a BOLT11 Lightning invoice".to_string(),
        };
    }

    let key = idempotency_key.unwrap_or_else(|| Uuid::new_v4().to_string());
    let timeout = timeout_secs.unwrap_or(DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS);

    let send_res = sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepared,
            options: Some(SendPaymentOptions::Bolt11Invoice {
                prefer_spark: false,
                completion_timeout_secs: Some(timeout),
            }),
            idempotency_key: Some(key.clone()),
        })
        .await;

    match send_res {
        Ok(resp) => {
            let p = resp.payment;
            let fee_sats = u64::try_from(p.fees).unwrap_or(0);
            match p.status {
                PaymentStatus::Completed => SparkPayOutcome::Paid {
                    payment_id: p.id.clone(),
                    preimage: extract_verified_preimage(&p),
                    fee_sats,
                },
                PaymentStatus::Failed => SparkPayOutcome::Failed {
                    before_send: false,
                    reason: "Lightning payment failed and was returned to your Spark balance"
                        .to_string(),
                },
                PaymentStatus::Pending => {
                    // Cross-check live status with Spark operators once before reporting Ambiguous.
                    verify_lightning_send_status(sdk, trimmed, Some(p.id), fee_sats, None).await
                }
            }
        }
        Err(err) => {
            if is_definite_pre_send_error(&err) {
                return SparkPayOutcome::Failed {
                    before_send: true,
                    reason: err.to_string(),
                };
            }
            // Transport or post-submit error: query Spark operators so we NEVER silently
            // double-pay or falsely report a settled payment as failed.
            verify_lightning_send_status(sdk, trimmed, None, 0, Some(err.to_string())).await
        }
    }
}

async fn verify_lightning_send_status(
    sdk: &BreezSdk,
    invoice: &str,
    payment_id: Option<String>,
    fee_sats: u64,
    original_err: Option<String>,
) -> SparkPayOutcome {
    match sdk
        .fetch_lightning_send_status(FetchLightningSendStatusRequest {
            invoice: invoice.to_string(),
        })
        .await
    {
        Ok(status_resp) => match status_resp.status {
            Some(PaymentStatus::Completed) => SparkPayOutcome::Paid {
                payment_id: payment_id.unwrap_or_default(),
                preimage: status_resp
                    .preimage
                    .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(|p| p.to_ascii_lowercase()),
                fee_sats,
            },
            Some(PaymentStatus::Failed) => SparkPayOutcome::Failed {
                before_send: false,
                reason: original_err
                    .unwrap_or_else(|| "Lightning payment failed and funds were returned".into()),
            },
            Some(PaymentStatus::Pending) => SparkPayOutcome::Ambiguous {
                payment_id,
                reason: "Payment is still in flight on Spark. Wait for confirmation before retrying."
                    .to_string(),
            },
            None => {
                // No Lightning HTLC found on Spark operators. If we had a payment_id already
                // recorded as Pending, stay conservative (Ambiguous); otherwise fail safely.
                if payment_id.is_some() {
                    SparkPayOutcome::Ambiguous {
                        payment_id,
                        reason: original_err.unwrap_or_else(|| {
                            "Payment status is pending verification on Spark.".into()
                        }),
                    }
                } else {
                    SparkPayOutcome::Ambiguous {
                        payment_id: None,
                        reason: original_err.unwrap_or_else(|| {
                            "Unable to verify whether Spark payment was submitted.".into()
                        }),
                    }
                }
            }
        },
        Err(verify_err) => SparkPayOutcome::Ambiguous {
            payment_id,
            reason: match original_err {
                Some(orig) => format!("{orig} (status check failed: {verify_err})"),
                None => format!("Payment is still pending (status check failed: {verify_err})"),
            },
        },
    }
}

/// Parse any user payment input (BOLT11, Lightning Address, LNURL, Spark, Bitcoin L1).
pub async fn parse_input(sdk: &BreezSdk, raw: &str) -> SparkResult<SparkParsedInput> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput("Empty payment input".into()));
    }
    let parsed = sdk.parse(trimmed).await?;
    Ok(match parsed {
        InputType::Bolt11Invoice(d) => SparkParsedInput::Bolt11 {
            invoice: d.invoice.bolt11,
            amount_sats: d.amount_msat.map(|m| m / 1000),
            description: d.description,
        },
        InputType::LightningAddress(d) => SparkParsedInput::LightningAddress {
            address: d.address,
            min_sats: d.pay_request.min_sendable.div_ceil(1000),
            max_sats: d.pay_request.max_sendable / 1000,
            comment_allowed: d.pay_request.comment_allowed,
        },
        InputType::LnurlPay(d) => SparkParsedInput::LnurlPay {
            domain: d.domain,
            min_sats: d.min_sendable.div_ceil(1000),
            max_sats: d.max_sendable / 1000,
            comment_allowed: d.comment_allowed,
        },
        InputType::LnurlWithdraw(d) => SparkParsedInput::LnurlWithdraw {
            default_description: d.default_description,
            min_sats: d.min_withdrawable.div_ceil(1000),
            max_sats: d.max_withdrawable / 1000,
        },
        InputType::SparkAddress(d) => SparkParsedInput::SparkAddress { address: d.address },
        InputType::SparkInvoice(d) => SparkParsedInput::SparkInvoice {
            invoice: d.invoice,
            amount_sats: if d.token_identifier.is_none() {
                d.amount.and_then(|a| u64::try_from(a).ok())
            } else {
                None
            },
            description: d.description,
        },
        InputType::BitcoinAddress(d) => SparkParsedInput::BitcoinAddress {
            address: d.address,
            amount_sats: None,
        },
        InputType::Bip21(d) => {
            let addr = d
                .payment_methods
                .iter()
                .find_map(|m| match m {
                    InputType::BitcoinAddress(b) => Some(b.address.clone()),
                    _ => None,
                })
                .unwrap_or(d.uri);
            SparkParsedInput::BitcoinAddress {
                address: addr,
                amount_sats: d.amount_sat,
            }
        }
        other => SparkParsedInput::Unsupported(format!("{other:?}")),
    })
}

/// Preview fees & details for sending to BOLT11, Lightning Address, LNURL-pay,
/// Spark Address, Spark Invoice, or Bitcoin on-chain address.
pub async fn preview_send(
    sdk: &BreezSdk,
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    fee_policy: FeePolicy,
) -> SparkResult<SparkSendPreview> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput("Enter a payment destination".into()));
    }

    // Lightning Address / LNURL-pay uses prepare_lnurl_pay.
    let parsed = sdk.parse(trimmed).await?;
    match parsed {
        InputType::LightningAddress(details) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: details.pay_request.clone(),
                    comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            return Ok(SparkSendPreview {
                kind_label: "Lightning Address".to_string(),
                destination: details.address,
                amount_sats: prep.amount_sats,
                fee_sats: prep.fee_sats,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: false,
                is_onchain: false,
                description: prep.comment,
                min_sendable_sats: Some(details.pay_request.min_sendable.div_ceil(1000)),
                max_sendable_sats: Some(details.pay_request.max_sendable / 1000),
            });
        }
        InputType::LnurlPay(pay_req) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: pay_req.clone(),
                    comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            return Ok(SparkSendPreview {
                kind_label: "LNURL-Pay".to_string(),
                destination: pay_req.domain.clone(),
                amount_sats: prep.amount_sats,
                fee_sats: prep.fee_sats,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: false,
                is_onchain: false,
                description: prep.comment,
                min_sendable_sats: Some(pay_req.min_sendable.div_ceil(1000)),
                max_sendable_sats: Some(pay_req.max_sendable / 1000),
            });
        }
        _ => {}
    }

    let prep = sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: trimmed.to_string(),
            },
            amount: amount_sats.map(u128::from),
            token_identifier: None,
            conversion_options: None,
            fee_policy: Some(fee_policy),
        })
        .await?;

    let amt = u64::try_from(prep.amount).unwrap_or(0);
    match prep.payment_method {
        SendPaymentMethod::Bolt11Invoice {
            invoice_details,
            lightning_fee_sats,
            ..
        } => Ok(SparkSendPreview {
            kind_label: "Lightning Invoice".to_string(),
            destination: invoice_details.invoice.bolt11,
            amount_sats: amt,
            fee_sats: lightning_fee_sats,
            fee_slow_sats: None,
            fee_medium_sats: None,
            fee_fast_sats: None,
            is_spark_zero_fee: false,
            is_onchain: false,
            description: invoice_details.description,
            min_sendable_sats: None,
            max_sendable_sats: None,
        }),
        SendPaymentMethod::SparkAddress { address, fee, .. } => {
            let fee_u64 = u64::try_from(fee).unwrap_or(0);
            Ok(SparkSendPreview {
                kind_label: "Spark Transfer".to_string(),
                destination: address,
                amount_sats: amt,
                fee_sats: fee_u64,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: fee_u64 == 0,
                is_onchain: false,
                description: None,
                min_sendable_sats: None,
                max_sendable_sats: None,
            })
        }
        SendPaymentMethod::SparkInvoice {
            spark_invoice_details,
            fee,
            ..
        } => {
            let fee_u64 = u64::try_from(fee).unwrap_or(0);
            Ok(SparkSendPreview {
                kind_label: "Spark Invoice".to_string(),
                destination: spark_invoice_details.invoice,
                amount_sats: amt,
                fee_sats: fee_u64,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: fee_u64 == 0,
                is_onchain: false,
                description: spark_invoice_details.description,
                min_sendable_sats: None,
                max_sendable_sats: None,
            })
        }
        SendPaymentMethod::BitcoinAddress { address, fee_quote } => {
            let slow = fee_quote.speed_slow.total_fee_sat();
            let med = fee_quote.speed_medium.total_fee_sat();
            let fast = fee_quote.speed_fast.total_fee_sat();
            Ok(SparkSendPreview {
                kind_label: "Bitcoin On-Chain (L1)".to_string(),
                destination: address.address,
                amount_sats: amt,
                fee_sats: med,
                fee_slow_sats: Some(slow),
                fee_medium_sats: Some(med),
                fee_fast_sats: Some(fast),
                is_spark_zero_fee: false,
                is_onchain: true,
                description: None,
                min_sendable_sats: None,
                max_sendable_sats: None,
            })
        }
        SendPaymentMethod::CrossChainAddress { .. } => Err(SparkError::UnsupportedMethod(
            "Cross-chain bridge sends are not enabled".into(),
        )),
    }
}

/// Execute a user-initiated send from `/sparkwallet` (BOLT11, Lightning Address,
/// LNURL-pay, Spark Address, Spark Invoice, or Bitcoin on-chain address).
pub async fn execute_send(
    sdk: &BreezSdk,
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    speed: SparkOnchainSpeed,
    fee_policy: FeePolicy,
) -> SparkResult<SparkPaymentRow> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput("Enter a payment destination".into()));
    }
    let parsed = sdk.parse(trimmed).await?;
    let idempotency_key = Some(Uuid::new_v4().to_string());

    match parsed {
        InputType::LightningAddress(details) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: details.pay_request,
                    comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            let resp = sdk
                .lnurl_pay(LnurlPayRequest {
                    prepare_response: prep,
                    idempotency_key,
                })
                .await?;
            return Ok(payment_to_row(&resp.payment));
        }
        InputType::LnurlPay(pay_req) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: pay_req,
                    comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            let resp = sdk
                .lnurl_pay(LnurlPayRequest {
                    prepare_response: prep,
                    idempotency_key,
                })
                .await?;
            return Ok(payment_to_row(&resp.payment));
        }
        _ => {}
    }

    let prep = sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: trimmed.to_string(),
            },
            amount: amount_sats.map(u128::from),
            token_identifier: None,
            conversion_options: None,
            fee_policy: Some(fee_policy),
        })
        .await?;

    let options = match &prep.payment_method {
        SendPaymentMethod::Bolt11Invoice { .. } => Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark: false,
            completion_timeout_secs: Some(DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS),
        }),
        SendPaymentMethod::BitcoinAddress { .. } => Some(SendPaymentOptions::BitcoinAddress {
            confirmation_speed: speed.into(),
        }),
        SendPaymentMethod::SparkAddress { .. } => {
            Some(SendPaymentOptions::SparkAddress { htlc_options: None })
        }
        SendPaymentMethod::SparkInvoice { .. } => None,
        SendPaymentMethod::CrossChainAddress { .. } => {
            return Err(SparkError::UnsupportedMethod(
                "Cross-chain bridge sends are not enabled".into(),
            ));
        }
    };

    let resp = sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prep,
            options,
            idempotency_key,
        })
        .await?;
    Ok(payment_to_row(&resp.payment))
}

/// Claim funds from an LNURL-withdraw link.
pub async fn claim_lnurl_withdraw(
    sdk: &BreezSdk,
    lnurl_input: &str,
    amount_sats: u64,
) -> SparkResult<Option<SparkPaymentRow>> {
    let InputType::LnurlWithdraw(details) = sdk.parse(lnurl_input.trim()).await? else {
        return Err(SparkError::InvalidInput("Input is not an LNURL-withdraw link".into()));
    };
    let resp = sdk
        .lnurl_withdraw(LnurlWithdrawRequest {
            amount_sats,
            withdraw_request: details,
            completion_timeout_secs: Some(30),
        })
        .await?;
    Ok(resp.payment.as_ref().map(payment_to_row))
}

/// Generate a BOLT11 Lightning receive invoice.
pub async fn create_bolt11_invoice(
    sdk: &BreezSdk,
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_secs: Option<u32>,
) -> SparkResult<String> {
    let resp = sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: description.unwrap_or_default(),
                },
                amount_sats,
                expiry_secs,
                payment_hash: None,
                receiver_identity_public_key: None,
                preimage: None,
            },
        })
        .await?;
    Ok(resp.payment_request)
}

/// Generate a zero-fee Spark invoice (`sp1…`).
pub async fn create_spark_invoice(
    sdk: &BreezSdk,
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_time: Option<u64>,
) -> SparkResult<String> {
    let resp = sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkInvoice {
                amount: amount_sats.map(u128::from),
                token_identifier: None,
                expiry_time,
                description,
                sender_public_key: None,
            },
        })
        .await?;
    Ok(resp.payment_request)
}

/// Fetch this wallet's static zero-fee Spark address (`sp1…`).
pub async fn get_spark_address(sdk: &BreezSdk) -> SparkResult<String> {
    let resp = sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?;
    Ok(resp.payment_request)
}

#[cfg(test)]
mod tests {
    use breez_sdk_spark::{PaymentTokenMetadata, TokenTransactionType};

    use super::*;

    #[test]
    fn token_payment_row_never_casts_u128_into_sats() {
        let p = Payment {
            id: "tok_1".into(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 123_456_789_000_000_000_000u128,
            fees: 0,
            timestamp: 1_750_000_000,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: PaymentTokenMetadata {
                    identifier: "btkn1test".into(),
                    issuer_public_key: "02aa".into(),
                    name: "USD Spark".into(),
                    ticker: "USDB".into(),
                    decimals: 6,
                    max_supply: u128::MAX,
                    is_freezable: false,
                },
                tx_hash: "txhash".into(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };
        let row = payment_to_row(&p);
        assert_eq!(row.amount_sats, None);
        assert_eq!(row.fees_sats, 0);
        assert_eq!(row.token_ticker.as_deref(), Some("USDB"));
        assert_eq!(
            row.token_display_amount.as_deref(),
            Some("123,456,789,000,000")
        );
    }

    #[test]
    fn preserves_all_three_payment_statuses() {
        for (sdk_status, expected) in [
            (PaymentStatus::Completed, SparkPaymentStatus::Completed),
            (PaymentStatus::Pending, SparkPaymentStatus::Pending),
            (PaymentStatus::Failed, SparkPaymentStatus::Failed),
        ] {
            let p = Payment {
                id: "p1".into(),
                payment_type: PaymentType::Send,
                status: sdk_status,
                amount: 1_000,
                fees: 5,
                timestamp: 1_750_000_000,
                method: PaymentMethod::Lightning,
                details: None,
                conversion_details: None,
            };
            let row = payment_to_row(&p);
            assert_eq!(row.status, expected);
            assert_eq!(row.amount_sats, Some(1_000));
            assert_eq!(row.fees_sats, 5);
        }
    }
}
