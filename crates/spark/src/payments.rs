//! 3-state Lightning BOLT11 payment execution, multi-method send preview/send,
//! invoice creation, LNURL-withdraw, and token-safe payment row projection.

use std::collections::HashMap;
use std::time::Duration;

use breez_sdk_spark::{
    Bolt11InvoiceDescription, BreezSdk, ConversionInfo, FeePolicy, FetchLightningSendStatusRequest,
    GetPaymentRequest, InputType, ListPaymentsRequest, LnurlPayRequest, LnurlWithdrawRequest,
    Payment, PaymentDetails, PaymentMethod, PaymentRequest, PaymentStatus, PaymentType,
    PrepareLnurlPayRequest, PrepareLnurlPayResponse, PrepareSendPaymentRequest,
    PrepareSendPaymentResponse, ReceivePaymentMethod, ReceivePaymentRequest, SdkError,
    SendPaymentMethod, SendPaymentOptions, SendPaymentRequest,
};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::error::{SparkError, SparkResult};
use crate::models::{
    SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentDirection, SparkPaymentKind,
    SparkPaymentRow, SparkPaymentStatus, SparkPaymentsPage, SparkPaymentsPageQuery,
    SparkSendPreview, SPARK_MAX_PAYMENTS_PAGE_SIZE,
};
use crate::seed::DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS;
use crate::tokens::format_token_amount;

/// Maximum lifetime of a cached previewed send quote before re-preview is required.
pub const SEND_QUOTE_TTL_SECS: u64 = 300;
const MAX_CACHED_SEND_QUOTES: usize = 32;

fn now_unix_secs() -> u64 {
    universal_time::SystemTime::now()
        .duration_since(universal_time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_comment(comment: Option<String>) -> Option<String> {
    comment.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub(crate) fn validate_or_mint_idempotency_key(raw: Option<String>) -> SparkResult<String> {
    match raw {
        Some(key) => {
            let trimmed = key.trim();
            Uuid::parse_str(trimmed)
                .map(|u| u.to_string())
                .map_err(|_| {
                    SparkError::InvalidInput(
                        "Invalid payment idempotency key (expected canonical UUID)".into(),
                    )
                })
        }
        None => Ok(Uuid::new_v4().to_string()),
    }
}

#[derive(Clone)]
pub(crate) enum PreparedSendPayload {
    LnurlPay(PrepareLnurlPayResponse),
    Standard(PrepareSendPaymentResponse),
}

#[derive(Clone)]
struct CachedSendQuote {
    payload: PreparedSendPayload,
    normalized_input: String,
    amount_sats: Option<u64>,
    normalized_comment: Option<String>,
    fee_policy: FeePolicy,
    created_at: universal_time::Instant,
}

/// Bounded short-lived cache of prepared Spark/Lightning/LNURL/Bitcoin send quotes
/// so `execute_send` honors the exact user-previewed quote instead of re-quoting
/// at potentially higher fees. Cleared on disconnect/logout.
#[derive(Default)]
pub(crate) struct SendQuoteCache {
    entries: HashMap<String, CachedSendQuote>,
}

impl SendQuoteCache {
    fn evict_expired(&mut self, now: universal_time::Instant) {
        let ttl = Duration::from_secs(SEND_QUOTE_TTL_SECS);
        self.entries
            .retain(|_, entry| now.duration_since(entry.created_at) <= ttl);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert(
        &mut self,
        quote_id: String,
        payload: PreparedSendPayload,
        normalized_input: String,
        amount_sats: Option<u64>,
        normalized_comment: Option<String>,
        fee_policy: FeePolicy,
        now: universal_time::Instant,
    ) {
        self.evict_expired(now);
        while self.entries.len() >= MAX_CACHED_SEND_QUOTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(k, _)| k.clone());
            if let Some(key) = oldest {
                self.entries.remove(&key);
            } else {
                break;
            }
        }
        self.entries.insert(
            quote_id,
            CachedSendQuote {
                payload,
                normalized_input,
                amount_sats,
                normalized_comment,
                fee_policy,
                created_at: now,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_matching(
        &mut self,
        quote_id: &str,
        normalized_input: &str,
        amount_sats: Option<u64>,
        normalized_comment: Option<&str>,
        fee_policy: FeePolicy,
        now: universal_time::Instant,
        now_secs: u64,
    ) -> SparkResult<PreparedSendPayload> {
        self.evict_expired(now);
        let Some(entry) = self.entries.get(quote_id) else {
            return Err(SparkError::QuoteExpired(
                "Fee preview expired or not found; preview fees again before sending.".into(),
            ));
        };
        if entry.normalized_input != normalized_input
            || entry.amount_sats != amount_sats
            || entry.normalized_comment.as_deref() != normalized_comment
            || entry.fee_policy != fee_policy
        {
            return Err(SparkError::QuoteExpired(
                "Payment details changed after preview; preview fees again before sending.".into(),
            ));
        }

        let upstream_expired = match &entry.payload {
            PreparedSendPayload::Standard(prep) => match &prep.payment_method {
                SendPaymentMethod::BitcoinAddress { fee_quote, .. } => {
                    fee_quote.expires_at > 0 && now_secs >= fee_quote.expires_at
                }
                SendPaymentMethod::Bolt11Invoice {
                    invoice_details, ..
                } => {
                    invoice_details.expiry > 0
                        && now_secs >= invoice_details.timestamp.saturating_add(invoice_details.expiry)
                }
                _ => false,
            },
            PreparedSendPayload::LnurlPay(prep) => {
                prep.invoice_details.expiry > 0
                    && now_secs
                        >= prep
                            .invoice_details
                            .timestamp
                            .saturating_add(prep.invoice_details.expiry)
            }
        };
        if upstream_expired {
            self.entries.remove(quote_id);
            return Err(SparkError::QuoteExpired(
                "Quoted invoice or on-chain fee quote expired; preview fees again.".into(),
            ));
        }

        Ok(entry.payload.clone())
    }

    pub(crate) fn remove(&mut self, quote_id: &str) {
        self.entries.remove(quote_id);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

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

/// Strictly typed pre-send classification: only `InvalidInput` and `InsufficientFunds`
/// guarantee that no HTLC or transfer was submitted to Spark operators.
pub(crate) fn is_definite_pre_send_error(err: &SdkError) -> bool {
    matches!(
        err,
        SdkError::InvalidInput(_) | SdkError::InsufficientFunds { .. }
    )
}

async fn hydrate_payment_by_id_or_invoice(
    sdk: &BreezSdk,
    payment_id: &str,
    invoice: Option<&str>,
) -> Option<Payment> {
    if !payment_id.is_empty()
        && let Ok(resp) = sdk
            .get_payment(GetPaymentRequest {
                payment_id: payment_id.to_string(),
            })
            .await
    {
        return Some(resp.payment);
    }
    let target_inv = invoice.map(str::trim).filter(|s| !s.is_empty())?;
    let list = sdk
        .list_payments(ListPaymentsRequest {
            offset: Some(0),
            limit: Some(25),
            sort_ascending: Some(false),
            ..Default::default()
        })
        .await
        .ok()?;
    list.payments.into_iter().find(|p| {
        p.payment_type == PaymentType::Send
            && matches!(
                &p.details,
                Some(PaymentDetails::Lightning { invoice: inv, .. })
                    if inv.trim().eq_ignore_ascii_case(target_inv)
            )
    })
}

/// Fetch a single persisted payment by ID (returns `Ok(None)` when absent).
pub async fn get_payment(sdk: &BreezSdk, payment_id: &str) -> SparkResult<Option<SparkPaymentRow>> {
    let trimmed = payment_id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match sdk
        .get_payment(GetPaymentRequest {
            payment_id: trimmed.to_string(),
        })
        .await
    {
        Ok(resp) => Ok(Some(payment_to_row(&resp.payment))),
        Err(SdkError::InvalidInput(msg)) if msg.eq_ignore_ascii_case("not found") => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Pay a BOLT11 invoice over Lightning with `prefer_spark: false` and strict
/// 3-state outcome verification (`Paid` / `Ambiguous` / `Failed`).
///
/// - `prefer_spark = false` guarantees Lightning settlement so NIP-57 zaps emit
///   `kind:9735` zap receipts reliably and Blossom/Marketplace obtain a 64-hex preimage.
/// - `send_payment` returns `PaymentStatus::Pending` or `Failed` WITHOUT returning `Err`;
///   we inspect `payment.status` explicitly and cross-check uncertain sends via
///   `fetch_lightning_send_status` + `get_payment`.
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

    let key = match validate_or_mint_idempotency_key(idempotency_key) {
        Ok(k) => k,
        Err(err) => {
            return SparkPayOutcome::Failed {
                before_send: true,
                reason: err.to_string(),
            };
        }
    };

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
                    verify_lightning_send_status(sdk, trimmed, &key, Some(p.id), fee_sats, None)
                        .await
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
            // Transport or post-submit error: query Spark operators & local store so we NEVER
            // silently double-pay or falsely report a settled payment as failed.
            verify_lightning_send_status(sdk, trimmed, &key, None, 0, Some(err.to_string())).await
        }
    }
}

async fn verify_lightning_send_status(
    sdk: &BreezSdk,
    invoice: &str,
    idempotency_key: &str,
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
            Some(PaymentStatus::Completed) => {
                let hydrated =
                    hydrate_payment_by_id_or_invoice(sdk, idempotency_key, Some(invoice)).await;
                let resolved_id = hydrated
                    .as_ref()
                    .map(|p| p.id.clone())
                    .or(payment_id)
                    .unwrap_or_else(|| idempotency_key.to_string());
                let resolved_fee = hydrated
                    .as_ref()
                    .and_then(|p| u64::try_from(p.fees).ok())
                    .unwrap_or(fee_sats);
                let resolved_preimage = status_resp
                    .preimage
                    .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(|p| p.to_ascii_lowercase())
                    .or_else(|| hydrated.as_ref().and_then(extract_verified_preimage));
                SparkPayOutcome::Paid {
                    payment_id: resolved_id,
                    preimage: resolved_preimage,
                    fee_sats: resolved_fee,
                }
            }
            Some(PaymentStatus::Failed) => SparkPayOutcome::Failed {
                before_send: false,
                reason: original_err
                    .unwrap_or_else(|| "Lightning payment failed and funds were returned".into()),
            },
            Some(PaymentStatus::Pending) => {
                let hydrated_id = if payment_id.is_some() {
                    payment_id
                } else {
                    hydrate_payment_by_id_or_invoice(sdk, idempotency_key, Some(invoice))
                        .await
                        .map(|p| p.id)
                        .or_else(|| Some(idempotency_key.to_string()))
                };
                SparkPayOutcome::Ambiguous {
                    payment_id: hydrated_id,
                    reason: "Payment is still in flight on Spark. Wait for confirmation before retrying."
                        .to_string(),
                }
            }
            None => {
                if let Some(p) =
                    hydrate_payment_by_id_or_invoice(sdk, idempotency_key, Some(invoice)).await
                {
                    let hydrated_fee = u64::try_from(p.fees).unwrap_or(fee_sats);
                    return match p.status {
                        PaymentStatus::Completed => SparkPayOutcome::Paid {
                            payment_id: p.id.clone(),
                            preimage: extract_verified_preimage(&p),
                            fee_sats: hydrated_fee,
                        },
                        PaymentStatus::Failed => SparkPayOutcome::Failed {
                            before_send: false,
                            reason: original_err.unwrap_or_else(|| {
                                "Lightning payment failed and funds were returned".into()
                            }),
                        },
                        PaymentStatus::Pending => SparkPayOutcome::Ambiguous {
                            payment_id: Some(p.id),
                            reason: original_err.unwrap_or_else(|| {
                                "Payment status is pending verification on Spark.".into()
                            }),
                        },
                    };
                }
                // No Lightning HTLC or stored record found: stay conservative (Ambiguous).
                SparkPayOutcome::Ambiguous {
                    payment_id,
                    reason: original_err.unwrap_or_else(|| {
                        "Unable to verify whether Spark payment was submitted.".into()
                    }),
                }
            }
        },
        Err(verify_err) => {
            if let Some(p) =
                hydrate_payment_by_id_or_invoice(sdk, idempotency_key, Some(invoice)).await
            {
                let hydrated_fee = u64::try_from(p.fees).unwrap_or(fee_sats);
                match p.status {
                    PaymentStatus::Completed => {
                        return SparkPayOutcome::Paid {
                            payment_id: p.id.clone(),
                            preimage: extract_verified_preimage(&p),
                            fee_sats: hydrated_fee,
                        };
                    }
                    PaymentStatus::Failed => {
                        return SparkPayOutcome::Failed {
                            before_send: false,
                            reason: original_err.unwrap_or_else(|| {
                                "Lightning payment failed and funds were returned".into()
                            }),
                        };
                    }
                    PaymentStatus::Pending => {}
                }
            }
            SparkPayOutcome::Ambiguous {
                payment_id: payment_id.or_else(|| Some(idempotency_key.to_string())),
                reason: match original_err {
                    Some(orig) => format!("{orig} (status check failed: {verify_err})"),
                    None => format!("Payment is still pending (status check failed: {verify_err})"),
                },
            }
        }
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
/// Spark Address, Spark Invoice, or Bitcoin on-chain address, caching the exact
/// prepared response under a short-lived `quote_id` so `execute_send` pays the
/// exact previewed quote without TOCTOU fee drift.
pub(crate) async fn preview_send(
    sdk: &BreezSdk,
    quote_cache: &Mutex<SendQuoteCache>,
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    fee_policy: FeePolicy,
) -> SparkResult<SparkSendPreview> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput("Enter a payment destination".into()));
    }
    let normalized_comment = normalize_comment(comment);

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
                    comment: normalized_comment.clone(),
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            let quote_id = Uuid::new_v4().to_string();
            let preview = SparkSendPreview {
                quote_id: Some(quote_id.clone()),
                kind_label: "Lightning Address".to_string(),
                destination: details.address,
                amount_sats: prep.amount_sats,
                fee_sats: prep.fee_sats,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: false,
                is_onchain: false,
                description: prep.comment.clone(),
                min_sendable_sats: Some(details.pay_request.min_sendable.div_ceil(1000)),
                max_sendable_sats: Some(details.pay_request.max_sendable / 1000),
            };
            quote_cache.lock().await.insert(
                quote_id,
                PreparedSendPayload::LnurlPay(prep),
                trimmed.to_string(),
                amount_sats,
                normalized_comment,
                fee_policy,
                universal_time::Instant::now(),
            );
            return Ok(preview);
        }
        InputType::LnurlPay(pay_req) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: pay_req.clone(),
                    comment: normalized_comment.clone(),
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            let quote_id = Uuid::new_v4().to_string();
            let preview = SparkSendPreview {
                quote_id: Some(quote_id.clone()),
                kind_label: "LNURL-Pay".to_string(),
                destination: pay_req.domain.clone(),
                amount_sats: prep.amount_sats,
                fee_sats: prep.fee_sats,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: false,
                is_onchain: false,
                description: prep.comment.clone(),
                min_sendable_sats: Some(pay_req.min_sendable.div_ceil(1000)),
                max_sendable_sats: Some(pay_req.max_sendable / 1000),
            };
            quote_cache.lock().await.insert(
                quote_id,
                PreparedSendPayload::LnurlPay(prep),
                trimmed.to_string(),
                amount_sats,
                normalized_comment,
                fee_policy,
                universal_time::Instant::now(),
            );
            return Ok(preview);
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
    let quote_id = Uuid::new_v4().to_string();
    let preview = match &prep.payment_method {
        SendPaymentMethod::Bolt11Invoice {
            invoice_details,
            lightning_fee_sats,
            ..
        } => SparkSendPreview {
            quote_id: Some(quote_id.clone()),
            kind_label: "Lightning Invoice".to_string(),
            destination: invoice_details.invoice.bolt11.clone(),
            amount_sats: amt,
            fee_sats: *lightning_fee_sats,
            fee_slow_sats: None,
            fee_medium_sats: None,
            fee_fast_sats: None,
            is_spark_zero_fee: false,
            is_onchain: false,
            description: invoice_details.description.clone(),
            min_sendable_sats: None,
            max_sendable_sats: None,
        },
        SendPaymentMethod::SparkAddress { address, fee, .. } => {
            let fee_u64 = u64::try_from(*fee).unwrap_or(0);
            SparkSendPreview {
                quote_id: Some(quote_id.clone()),
                kind_label: "Spark Transfer".to_string(),
                destination: address.clone(),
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
            }
        }
        SendPaymentMethod::SparkInvoice {
            spark_invoice_details,
            fee,
            ..
        } => {
            let fee_u64 = u64::try_from(*fee).unwrap_or(0);
            SparkSendPreview {
                quote_id: Some(quote_id.clone()),
                kind_label: "Spark Invoice".to_string(),
                destination: spark_invoice_details.invoice.clone(),
                amount_sats: amt,
                fee_sats: fee_u64,
                fee_slow_sats: None,
                fee_medium_sats: None,
                fee_fast_sats: None,
                is_spark_zero_fee: fee_u64 == 0,
                is_onchain: false,
                description: spark_invoice_details.description.clone(),
                min_sendable_sats: None,
                max_sendable_sats: None,
            }
        }
        SendPaymentMethod::BitcoinAddress { address, fee_quote } => {
            let slow = fee_quote.speed_slow.total_fee_sat();
            let med = fee_quote.speed_medium.total_fee_sat();
            let fast = fee_quote.speed_fast.total_fee_sat();
            SparkSendPreview {
                quote_id: Some(quote_id.clone()),
                kind_label: "Bitcoin On-Chain (L1)".to_string(),
                destination: address.address.clone(),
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
            }
        }
        SendPaymentMethod::CrossChainAddress { .. } => {
            return Err(SparkError::UnsupportedMethod(
                "Cross-chain bridge sends are not enabled".into(),
            ));
        }
    };

    quote_cache.lock().await.insert(
        quote_id,
        PreparedSendPayload::Standard(prep),
        trimmed.to_string(),
        amount_sats,
        normalized_comment,
        fee_policy,
        universal_time::Instant::now(),
    );
    Ok(preview)
}

async fn recover_send_error_from_storage(
    sdk: &BreezSdk,
    idem_key: &str,
    bolt11: Option<&str>,
) -> Option<SparkPaymentRow> {
    if let Some(p) = hydrate_payment_by_id_or_invoice(sdk, idem_key, bolt11).await {
        return Some(payment_to_row(&p));
    }
    if let Some(inv) = bolt11
        && let Ok(status_resp) = sdk
            .fetch_lightning_send_status(FetchLightningSendStatusRequest {
                invoice: inv.to_string(),
            })
            .await
        && matches!(
            status_resp.status,
            Some(PaymentStatus::Completed | PaymentStatus::Pending)
        )
        && let Some(p) = hydrate_payment_by_id_or_invoice(sdk, idem_key, Some(inv)).await
    {
        return Some(payment_to_row(&p));
    }
    None
}

async fn dispatch_prepared_send(
    sdk: &BreezSdk,
    payload: PreparedSendPayload,
    speed: SparkOnchainSpeed,
    idem_key: String,
) -> SparkResult<SparkPaymentRow> {
    match payload {
        PreparedSendPayload::LnurlPay(prep) => {
            let bolt11 = prep.invoice_details.invoice.bolt11.clone();
            // Note: `LnurlPayRequest` in `breez-sdk-spark 0.32.0` has no `completion_timeout_secs`;
            // Lightning-routed LNURL-Pay is fire-and-forget and reconciles via SDK events.
            match sdk
                .lnurl_pay(LnurlPayRequest {
                    prepare_response: prep,
                    idempotency_key: Some(idem_key.clone()),
                })
                .await
            {
                Ok(resp) => Ok(payment_to_row(&resp.payment)),
                Err(err) => {
                    if !is_definite_pre_send_error(&err)
                        && let Some(row) =
                            recover_send_error_from_storage(sdk, &idem_key, Some(&bolt11)).await
                    {
                        return Ok(row);
                    }
                    Err(err.into())
                }
            }
        }
        PreparedSendPayload::Standard(prep) => {
            let bolt11 = match &prep.payment_method {
                SendPaymentMethod::Bolt11Invoice {
                    invoice_details, ..
                } => Some(invoice_details.invoice.bolt11.clone()),
                _ => None,
            };
            let options = match &prep.payment_method {
                SendPaymentMethod::Bolt11Invoice { .. } => {
                    Some(SendPaymentOptions::Bolt11Invoice {
                        prefer_spark: false,
                        completion_timeout_secs: Some(DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS),
                    })
                }
                SendPaymentMethod::BitcoinAddress { .. } => {
                    Some(SendPaymentOptions::BitcoinAddress {
                        confirmation_speed: speed.into(),
                    })
                }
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

            match sdk
                .send_payment(SendPaymentRequest {
                    prepare_response: prep,
                    options,
                    idempotency_key: Some(idem_key.clone()),
                })
                .await
            {
                Ok(resp) => Ok(payment_to_row(&resp.payment)),
                Err(err) => {
                    if !is_definite_pre_send_error(&err)
                        && let Some(row) =
                            recover_send_error_from_storage(sdk, &idem_key, bolt11.as_deref()).await
                    {
                        return Ok(row);
                    }
                    Err(err.into())
                }
            }
        }
    }
}

/// Execute a user-initiated send from `/sparkwallet` (BOLT11, Lightning Address,
/// LNURL-pay, Spark Address, Spark Invoice, or Bitcoin on-chain address).
///
/// - When `quote_id` is `Some`, uses the exact user-previewed quote from `quote_cache`
///   and fails closed with [`SparkError::QuoteExpired`] if expired or if parameters drifted.
/// - Accepts a caller-retained canonical UUID `idempotency_key` (minting UUIDv4 if omitted)
///   so retries of the same previewed send remain idempotent.
/// - Returns real [`SparkPaymentStatus`] (`Completed` / `Pending` / `Failed`) without
///   faking settlement.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_send(
    sdk: &BreezSdk,
    quote_cache: &Mutex<SendQuoteCache>,
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    speed: SparkOnchainSpeed,
    fee_policy: FeePolicy,
    quote_id: Option<String>,
    idempotency_key: Option<String>,
) -> SparkResult<SparkPaymentRow> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(SparkError::InvalidInput("Enter a payment destination".into()));
    }
    let normalized_comment = normalize_comment(comment);
    let idem_key = validate_or_mint_idempotency_key(idempotency_key)?;

    if let Some(qid) = quote_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let cached = quote_cache.lock().await.get_matching(
            qid,
            trimmed,
            amount_sats,
            normalized_comment.as_deref(),
            fee_policy,
            universal_time::Instant::now(),
            now_unix_secs(),
        )?;
        let res = dispatch_prepared_send(sdk, cached, speed, idem_key).await;
        if res.is_ok() {
            quote_cache.lock().await.remove(qid);
        }
        return res;
    }

    // Direct prepare + send path for internal callers (e.g. zero-fee Spark-to-Spark sweeps).
    let parsed = sdk.parse(trimmed).await?;
    let payload = match parsed {
        InputType::LightningAddress(details) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: details.pay_request,
                    comment: normalized_comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            PreparedSendPayload::LnurlPay(prep)
        }
        InputType::LnurlPay(pay_req) => {
            let sats = amount_sats
                .filter(|&s| s > 0)
                .ok_or_else(|| SparkError::InvalidInput("Enter an amount in sats".into()))?;
            let prep = sdk
                .prepare_lnurl_pay(PrepareLnurlPayRequest {
                    amount: u128::from(sats),
                    pay_request: pay_req,
                    comment: normalized_comment,
                    validate_success_action_url: Some(true),
                    token_identifier: None,
                    conversion_options: None,
                    fee_policy: Some(fee_policy),
                })
                .await?;
            PreparedSendPayload::LnurlPay(prep)
        }
        _ => {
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
            PreparedSendPayload::Standard(prep)
        }
    };

    dispatch_prepared_send(sdk, payload, speed, idem_key).await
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

/// Generate a zero-fee Spark invoice (`spark1…`).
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

/// Build a `ListPaymentsRequest` probing `limit + 1` rows so `has_more` is exact
/// (avoiding phantom "Load more" prompts when row count is an exact page multiple).
pub(crate) fn build_list_payments_page_request(
    query: &SparkPaymentsPageQuery,
) -> (ListPaymentsRequest, u32) {
    let limit = query.limit.clamp(1, SPARK_MAX_PAYMENTS_PAGE_SIZE);
    let probe_limit = limit.saturating_add(1);
    let type_filter = query
        .direction_filter
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().copied().map(Into::into).collect());
    let status_filter = query
        .status_filter
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().copied().map(Into::into).collect());

    let req = ListPaymentsRequest {
        type_filter,
        status_filter,
        offset: Some(query.offset),
        limit: Some(probe_limit),
        sort_ascending: Some(false),
        ..Default::default()
    };
    (req, limit)
}

/// Convert raw probed SDK payments into a bounded [`SparkPaymentsPage`] with exact `has_more`.
pub(crate) fn finish_payments_page(
    offset: u32,
    effective_limit: u32,
    raw_payments: &[Payment],
) -> SparkPaymentsPage {
    let limit_usize = effective_limit as usize;
    let has_more = raw_payments.len() > limit_usize;
    let payments: Vec<SparkPaymentRow> = raw_payments
        .iter()
        .take(limit_usize)
        .map(payment_to_row)
        .collect();
    let next_offset = offset.saturating_add(payments.len() as u32);
    SparkPaymentsPage {
        payments,
        has_more,
        next_offset,
    }
}

/// Fetch one local page of Spark payments using an exact `limit + 1` probe.
pub async fn list_payments_page(
    sdk: &BreezSdk,
    query: SparkPaymentsPageQuery,
) -> SparkResult<SparkPaymentsPage> {
    let (req, effective_limit) = build_list_payments_page_request(&query);
    let resp = sdk.list_payments(req).await?;
    Ok(finish_payments_page(
        query.offset,
        effective_limit,
        &resp.payments,
    ))
}

/// Fetch this wallet's static zero-fee Spark address (`spark1…`).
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
    use breez_sdk_spark::{
        BitcoinAddressDetails, BitcoinNetwork, PaymentRequestSource, PaymentTokenMetadata,
        SendOnchainFeeQuote, SendOnchainSpeedFeeQuote, TokenTransactionType,
    };

    use super::*;

    fn sample_spark_prepared(amount_sats: u64) -> PrepareSendPaymentResponse {
        PrepareSendPaymentResponse {
            payment_method: SendPaymentMethod::SparkAddress {
                address: "spark1pgss8TEST".into(),
                fee: 0,
                token_identifier: None,
            },
            amount: u128::from(amount_sats),
            token_identifier: None,
            conversion_estimate: None,
            fee_policy: FeePolicy::FeesExcluded,
        }
    }

    fn sample_btc_prepared(expires_at: u64) -> PrepareSendPaymentResponse {
        PrepareSendPaymentResponse {
            payment_method: SendPaymentMethod::BitcoinAddress {
                address: BitcoinAddressDetails {
                    address: "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".into(),
                    network: BitcoinNetwork::Bitcoin,
                    source: PaymentRequestSource {
                        bip_21_uri: None,
                        bip_353_address: None,
                    },
                },
                fee_quote: SendOnchainFeeQuote {
                    id: "q1".into(),
                    expires_at,
                    speed_fast: SendOnchainSpeedFeeQuote {
                        user_fee_sat: 500,
                        l1_broadcast_fee_sat: 200,
                    },
                    speed_medium: SendOnchainSpeedFeeQuote {
                        user_fee_sat: 300,
                        l1_broadcast_fee_sat: 150,
                    },
                    speed_slow: SendOnchainSpeedFeeQuote {
                        user_fee_sat: 150,
                        l1_broadcast_fee_sat: 100,
                    },
                    is_estimate: false,
                },
            },
            amount: 50_000,
            token_identifier: None,
            conversion_estimate: None,
            fee_policy: FeePolicy::FeesExcluded,
        }
    }

    #[test]
    fn definite_pre_send_error_is_strictly_typed() {
        assert!(is_definite_pre_send_error(&SdkError::InvalidInput(
            "bad invoice".into()
        )));
        assert!(is_definite_pre_send_error(&SdkError::InsufficientFunds {
            token_identifier: None,
        }));

        // Arbitrary strings in non-pre-send variants MUST NOT be treated as pre-send.
        assert!(!is_definite_pre_send_error(&SdkError::Generic(
            "insufficient balance or expired invoice".into()
        )));
        assert!(!is_definite_pre_send_error(&SdkError::NetworkError(
            "insufficient timeout".into()
        )));
        assert!(!is_definite_pre_send_error(&SdkError::SparkError(
            "expired route".into()
        )));
        assert!(!is_definite_pre_send_error(&SdkError::StorageError(
            "insufficient disk".into()
        )));
        assert!(!is_definite_pre_send_error(&SdkError::LnurlError(
            "expired".into()
        )));

        // SparkError conversion preserves typed classification without substring heuristics.
        assert!(SparkError::from(SdkError::InvalidInput("x".into())).is_definite_pre_send());
        assert!(
            SparkError::from(SdkError::InsufficientFunds {
                token_identifier: None
            })
            .is_definite_pre_send()
        );
        assert!(
            !SparkError::from(SdkError::Generic("insufficient".into())).is_definite_pre_send()
        );
    }

    #[test]
    fn idempotency_key_validates_or_mints_canonical_uuid() {
        let minted = validate_or_mint_idempotency_key(None).unwrap();
        assert!(Uuid::parse_str(&minted).is_ok());

        let valid = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            validate_or_mint_idempotency_key(Some(format!("  {valid}  "))).unwrap(),
            valid
        );

        assert!(matches!(
            validate_or_mint_idempotency_key(Some("not-a-uuid".into())),
            Err(SparkError::InvalidInput(_))
        ));
    }

    #[test]
    fn send_quote_cache_honors_exact_quote_and_rejects_drift_or_expiry() {
        let mut cache = SendQuoteCache::default();
        let t0 = universal_time::Instant::now();
        cache.insert(
            "q-1".into(),
            PreparedSendPayload::Standard(sample_spark_prepared(1_000)),
            "spark1pgss8TEST".into(),
            Some(1_000),
            Some("coffee".into()),
            FeePolicy::FeesExcluded,
            t0,
        );

        // Exact match succeeds.
        assert!(
            cache
                .get_matching(
                    "q-1",
                    "spark1pgss8TEST",
                    Some(1_000),
                    Some("coffee"),
                    FeePolicy::FeesExcluded,
                    t0 + Duration::from_secs(30),
                    1_750_000_000,
                )
                .is_ok()
        );

        // Any parameter drift (amount, comment, destination, fee policy) fails closed.
        for (inp, amt, cmt, pol) in [
            ("spark1other", Some(1_000), Some("coffee"), FeePolicy::FeesExcluded),
            ("spark1pgss8TEST", Some(2_000), Some("coffee"), FeePolicy::FeesExcluded),
            ("spark1pgss8TEST", Some(1_000), Some("tea"), FeePolicy::FeesExcluded),
            ("spark1pgss8TEST", Some(1_000), Some("coffee"), FeePolicy::FeesIncluded),
        ] {
            assert!(matches!(
                cache.get_matching("q-1", inp, amt, cmt, pol, t0, 1_750_000_000),
                Err(SparkError::QuoteExpired(_))
            ));
        }

        // TTL expiration evicts the quote.
        assert!(matches!(
            cache.get_matching(
                "q-1",
                "spark1pgss8TEST",
                Some(1_000),
                Some("coffee"),
                FeePolicy::FeesExcluded,
                t0 + Duration::from_secs(SEND_QUOTE_TTL_SECS + 1),
                1_750_000_000,
            ),
            Err(SparkError::QuoteExpired(_))
        ));

        // Upstream on-chain quote expiry fails closed even before cache TTL elapses.
        cache.insert(
            "q-btc".into(),
            PreparedSendPayload::Standard(sample_btc_prepared(1_750_000_100)),
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".into(),
            Some(50_000),
            None,
            FeePolicy::FeesExcluded,
            t0,
        );
        assert!(matches!(
            cache.get_matching(
                "q-btc",
                "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
                Some(50_000),
                None,
                FeePolicy::FeesExcluded,
                t0,
                1_750_000_100,
            ),
            Err(SparkError::QuoteExpired(_))
        ));

        // Bounded capacity evicts oldest entries.
        for i in 0..(MAX_CACHED_SEND_QUOTES + 5) {
            cache.insert(
                format!("k-{i}"),
                PreparedSendPayload::Standard(sample_spark_prepared(100)),
                "spark1pgss8TEST".into(),
                Some(100),
                None,
                FeePolicy::FeesExcluded,
                t0 + Duration::from_secs(i as u64),
            );
        }
        assert!(cache.entries.len() <= MAX_CACHED_SEND_QUOTES);
        cache.clear();
        assert!(cache.entries.is_empty());
    }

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

    async fn query_storage_page(
        storage: &crate::storage::SparkStoreEngine<crate::storage::InMemorySparkBlobStore>,
        query: SparkPaymentsPageQuery,
    ) -> SparkPaymentsPage {
        use breez_sdk_spark::Storage;
        let (req, effective_limit) = build_list_payments_page_request(&query);
        let raw = storage.list_payments(req.into()).await.unwrap();
        finish_payments_page(query.offset, effective_limit, &raw)
    }

    fn make_stored_payment(
        id: &str,
        ts: u64,
        payment_type: PaymentType,
        status: PaymentStatus,
    ) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type,
            status,
            amount: 1_000,
            fees: 0,
            timestamp: ts,
            method: PaymentMethod::Spark,
            details: None,
            conversion_details: None,
        }
    }

    #[tokio::test]
    async fn list_payments_page_exact_limit_plus_one_boundaries_and_clamping() {
        use std::sync::Arc;
        use breez_sdk_spark::Storage;
        use zeroize::Zeroizing;

        let backend = Arc::new(crate::storage::InMemorySparkBlobStore::new());
        let storage = crate::storage::SparkStoreEngine::open(
            Zeroizing::new([0x31u8; 64]),
            "page_test".into(),
            backend,
        )
        .await
        .unwrap();

        // 0 rows -> empty, has_more = false.
        let empty = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 50,
                ..Default::default()
            },
        )
        .await;
        assert!(empty.payments.is_empty());
        assert!(!empty.has_more);
        assert_eq!(empty.next_offset, 0);

        // Exactly 50 rows -> has_more = false (zero phantom "Load more").
        for i in 0..50u64 {
            storage
                .apply_payment_update(make_stored_payment(
                    &format!("p_{i:03}"),
                    1_700_000_000 + i,
                    PaymentType::Receive,
                    PaymentStatus::Completed,
                ))
                .await
                .unwrap();
        }
        let exact_50 = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 50,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(exact_50.payments.len(), 50);
        assert!(!exact_50.has_more);
        assert_eq!(exact_50.next_offset, 50);
        assert_eq!(exact_50.payments[0].id, "p_049");

        // 51 rows -> page 1 returns 50 with has_more = true; page 2 returns 1 with has_more = false.
        storage
            .apply_payment_update(make_stored_payment(
                "p_050",
                1_700_000_050,
                PaymentType::Send,
                PaymentStatus::Pending,
            ))
            .await
            .unwrap();
        let page1 = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 50,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(page1.payments.len(), 50);
        assert!(page1.has_more);
        assert_eq!(page1.next_offset, 50);
        assert_eq!(page1.payments[0].id, "p_050");

        let page2 = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: page1.next_offset,
                limit: 50,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(page2.payments.len(), 1);
        assert!(!page2.has_more);
        assert_eq!(page2.next_offset, 51);
        assert_eq!(page2.payments[0].id, "p_000");

        // Out-of-range offset -> empty, has_more = false.
        let oob = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 999,
                limit: 50,
                ..Default::default()
            },
        )
        .await;
        assert!(oob.payments.is_empty());
        assert!(!oob.has_more);
        assert_eq!(oob.next_offset, 999);

        // Limit clamping: 0 clamps to 1; 999 clamps to SPARK_MAX_PAYMENTS_PAGE_SIZE (200).
        let (req_zero, lim_zero) = build_list_payments_page_request(&SparkPaymentsPageQuery {
            offset: 0,
            limit: 0,
            ..Default::default()
        });
        assert_eq!(lim_zero, 1);
        assert_eq!(req_zero.limit, Some(2));
        let clamp_zero = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 0,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(clamp_zero.payments.len(), 1);
        assert!(clamp_zero.has_more);

        let (req_huge, lim_huge) = build_list_payments_page_request(&SparkPaymentsPageQuery {
            offset: 0,
            limit: 999,
            ..Default::default()
        });
        assert_eq!(lim_huge, SPARK_MAX_PAYMENTS_PAGE_SIZE);
        assert_eq!(req_huge.limit, Some(SPARK_MAX_PAYMENTS_PAGE_SIZE + 1));

        // Direction, status, and combined filters.
        let pending_only = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 50,
                direction_filter: None,
                status_filter: Some(vec![SparkPaymentStatus::Pending]),
            },
        )
        .await;
        assert_eq!(pending_only.payments.len(), 1);
        assert_eq!(pending_only.payments[0].id, "p_050");
        assert!(!pending_only.has_more);

        let receive_only = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 25,
                direction_filter: Some(vec![SparkPaymentDirection::Receive]),
                status_filter: None,
            },
        )
        .await;
        assert_eq!(receive_only.payments.len(), 25);
        assert!(receive_only.has_more);
        assert!(receive_only
            .payments
            .iter()
            .all(|r| r.direction == SparkPaymentDirection::Receive));

        let combined_empty = query_storage_page(
            &storage,
            SparkPaymentsPageQuery {
                offset: 0,
                limit: 50,
                direction_filter: Some(vec![SparkPaymentDirection::Receive]),
                status_filter: Some(vec![SparkPaymentStatus::Pending]),
            },
        )
        .await;
        assert!(combined_empty.payments.is_empty());
        assert!(!combined_empty.has_more);
    }
}
