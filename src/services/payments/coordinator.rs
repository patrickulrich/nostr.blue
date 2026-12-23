#![cfg_attr(not(any(feature = "marketplace", feature = "mostro")), allow(dead_code))]
//! Unified Multi-Rail Wallet Payment Coordinator.
//!
//! Powers Marketplace Checkout, Pay-Later Order Settlement, and Zaps across
//! every wallet rail a user has enabled in `/settings/payments` (never locking
//! users into a single payment method). Supports:
//! - Direct Cashu ecash & P2PK (NUT-11/60/61) when Cashu is enabled & merchant accepts ecash
//! - Cashu → Lightning melt (with explicit mint fee reserve preview)
//! - Nostr Wallet Connect (NIP-47 `pay_invoice_verified` with `Ambiguous` safety)
//! - WebLN browser extension (`pay_webln_preimage`)
//! - Bring Your Own Lightning (QR / Copy BOLT11 / optional `lightning:` URI handoff)
//! - Multi-asset NIP-A3 `payto` targets
//! - Pay Later / Request Invoice (Kind-16 Type-1 order)

use crate::platform::lightning;
use crate::stores::{nwc_store, settings_store};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};
use crate::utils::nips::nipa3::PayToTarget;
use dioxus::prelude::ReadableExt;
use nostrblue_protocol::wallet_keys::{find_rail_spec, rail_ids};

/// Description of the target being paid.
#[derive(Clone, Debug, Default)]
pub struct PaymentTarget {
    /// Expected amount in satoshis.
    pub amount_sats: u64,
    /// Optional pre-generated BOLT11 Lightning invoice.
    pub bolt11: Option<String>,
    /// Optional recipient hex pubkey (for P2PK Cashu lock / NIP-A3 lookup).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_pubkey: Option<String>,
    /// Optional recipient Lightning address (`lud16`).
    pub recipient_lud16: Option<String>,
    /// Recipient-accepted Cashu mint URLs (e.g. from kind 10019).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_cashu_mints: Vec<String>,
    /// Recipient Cashu P2PK receiving pubkey (from kind 10019, falls back to `recipient_pubkey`).
    #[cfg_attr(not(feature = "cashu"), allow(dead_code))]
    pub recipient_cashu_p2pk: Option<String>,
    /// Recipient NIP-A3 `payto` targets.
    pub recipient_payto: Vec<PayToTarget>,
    /// Whether "Pay Later / Request Invoice" is permitted for this flow.
    pub allow_pay_later: bool,
    /// Optional permitted BOLT-11 networks (e.g. Signet/Testnet/Regtest for non-mainnet Mostro daemons).
    /// When `None`, defaults to Bitcoin mainnet.
    pub allowed_currencies: Option<Vec<lightning_invoice::Currency>>,
}

/// Real-time readiness status for one enabled payment rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailReadiness {
    /// Ready to execute right now.
    Ready {
        balance_sats: Option<u64>,
        subtitle: String,
    },
    /// User's balance on this rail is below the required amount.
    InsufficientBalance {
        balance_sats: u64,
        required_sats: u64,
        subtitle: String,
    },
    /// Rail is enabled by user, but requires connection or funding first.
    NeedsSetup {
        action_label: String,
        subtitle: String,
    },
    /// Rail cannot settle this specific recipient/target.
    Incompatible { reason: String },
}

impl RailReadiness {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

/// One selectable wallet option rendered in `WalletRailPicker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableRailOption {
    pub rail_id: String,
    pub label: String,
    pub short_label: String,
    pub readiness: RailReadiness,
    /// Optional chosen Cashu mint URL (when Cashu rail is selected).
    pub selected_mint: Option<String>,
}

/// Outcome of executing a payment through `WalletPaymentCoordinator`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorPayOutcome {
    Paid {
        rail_id: String,
        /// Proof medium string for Kind-16/17 (`"lightning"`, `"cashu"`, `"bitcoin"`, `"payto"`).
        proof_medium: String,
        /// Proof string (64-hex preimage, `cashu...` token, or `"manual_payment"`).
        proof: String,
        fee_sats: Option<u64>,
    },
    /// Payment may be in-flight (e.g. NWC timeout after publish).
    /// Callers MUST NOT auto-retry or fall back to another wallet!
    Ambiguous { rail_id: String, reason: String },
    /// Definitive non-payment — safe for user to pick another rail or retry.
    Failed {
        rail_id: String,
        before_publish: bool,
        reason: String,
    },
}

/// Preview result for melting Cashu proofs to pay a BOLT11 invoice.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashuMeltPreview {
    pub mint_url: String,
    pub quote_id: String,
    pub amount_sats: u64,
    pub fee_reserve_sats: u64,
}

/// Pick the best Cashu mint for paying `amount_sats` (preferring shared mints
/// when `preferred_mints` is non-empty, otherwise highest-balance funded mint).
#[cfg(feature = "cashu")]
pub fn pick_cashu_mint(amount_sats: u64, preferred_mints: &[String]) -> Option<(String, u64)> {
    let user_mints = crate::stores::cashu::get_mints();
    if user_mints.is_empty() {
        return None;
    }
    let normalize = |u: &str| u.trim().trim_end_matches('/').to_ascii_lowercase();
    let preferred_norm: Vec<String> = preferred_mints.iter().map(|m| normalize(m)).collect();

    // 1. Prefer a shared mint with sufficient balance.
    if !preferred_norm.is_empty() {
        let mut best_shared: Option<(String, u64)> = None;
        for m in &user_mints {
            if preferred_norm.contains(&normalize(m)) {
                let bal = crate::stores::cashu::get_mint_balance(m);
                if bal >= amount_sats
                    && best_shared.as_ref().is_none_or(|(_, b)| bal > *b)
                {
                    best_shared = Some((m.clone(), bal));
                }
            }
        }
        if best_shared.is_some() {
            return best_shared;
        }
    }

    // 2. Highest-balance mint (even if < amount_sats so caller sees exact balance).
    user_mints
        .into_iter()
        .map(|m| {
            let bal = crate::stores::cashu::get_mint_balance(&m);
            (m, bal)
        })
        .max_by_key(|(_, bal)| *bal)
}

/// Total Cashu balance across all configured mints.
#[cfg(feature = "cashu")]
pub fn total_cashu_balance_sats() -> u64 {
    crate::stores::cashu::get_mints()
        .iter()
        .map(|m| crate::stores::cashu::get_mint_balance(m))
        .sum()
}

/// Evaluate ALL user-enabled payment rails against `target`, returning every
/// selectable option in the user's configured priority order.
pub fn evaluate_available_rails(target: &PaymentTarget) -> Vec<AvailableRailOption> {
    let settings = settings_store::SETTINGS.read().clone();
    let ordered_ids = settings.payments.effective_ordered_rails(&settings);
    let mut options = Vec::new();
    let has_lightning_route = target.bolt11.is_some()
        || target
            .recipient_lud16
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

    for id in ordered_ids {
        let Some(spec) = find_rail_spec(&id) else {
            continue;
        };
        match id.as_str() {
            #[cfg(feature = "cashu")]
            rail_ids::CASHU_DIRECT => {
                let accepts_direct = !target.recipient_cashu_mints.is_empty()
                    || target.recipient_cashu_p2pk.is_some();
                if !accepts_direct {
                    continue;
                }
                let picked = pick_cashu_mint(target.amount_sats, &target.recipient_cashu_mints);
                let (readiness, selected_mint) = match picked {
                    Some((mint, bal)) if bal >= target.amount_sats => (
                        RailReadiness::Ready {
                            balance_sats: Some(bal),
                            subtitle: "Direct P2PK ecash · 0 routing fee".to_string(),
                        },
                        Some(mint),
                    ),
                    Some((mint, bal)) => (
                        RailReadiness::InsufficientBalance {
                            balance_sats: bal,
                            required_sats: target.amount_sats,
                            subtitle: format!(
                                "Cashu balance: {} sats (need {})",
                                nostrblue_protocol::nip99_commerce::format_int_commas(bal),
                                nostrblue_protocol::nip99_commerce::format_int_commas(
                                    target.amount_sats
                                )
                            ),
                        },
                        Some(mint),
                    ),
                    None => (
                        RailReadiness::NeedsSetup {
                            action_label: "Open Cashu Wallet".to_string(),
                            subtitle: "Add a Cashu mint in Wallet to pay with ecash".to_string(),
                        },
                        None,
                    ),
                };
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness,
                    selected_mint,
                });
            }
            #[cfg(feature = "cashu")]
            rail_ids::CASHU_LIGHTNING => {
                if !has_lightning_route {
                    continue;
                }
                let picked = pick_cashu_mint(target.amount_sats, &[]);
                let (readiness, selected_mint) = match picked {
                    Some((mint, bal)) if bal >= target.amount_sats => (
                        RailReadiness::Ready {
                            balance_sats: Some(bal),
                            subtitle: "Melts ecash to pay merchant Lightning invoice".to_string(),
                        },
                        Some(mint),
                    ),
                    Some((mint, bal)) => (
                        RailReadiness::InsufficientBalance {
                            balance_sats: bal,
                            required_sats: target.amount_sats,
                            subtitle: format!(
                                "Mint balance: {} sats (need {} + fee)",
                                nostrblue_protocol::nip99_commerce::format_int_commas(bal),
                                nostrblue_protocol::nip99_commerce::format_int_commas(
                                    target.amount_sats
                                )
                            ),
                        },
                        Some(mint),
                    ),
                    None => (
                        RailReadiness::NeedsSetup {
                            action_label: "Set up Cashu".to_string(),
                            subtitle: "Fund a Cashu mint in Wallet to melt to Lightning"
                                .to_string(),
                        },
                        None,
                    ),
                };
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness,
                    selected_mint,
                });
            }
            rail_ids::NWC => {
                if !has_lightning_route {
                    continue;
                }
                let connected = nwc_store::is_connected();
                let bal_sats = (*nwc_store::NWC_BALANCE.read()).map(|msats| msats / 1000);
                let readiness = if !connected {
                    RailReadiness::NeedsSetup {
                        action_label: "Connect NWC".to_string(),
                        subtitle: "Connect a NIP-47 wallet in Payments settings".to_string(),
                    }
                } else if let Some(bal) = bal_sats
                    && bal < target.amount_sats
                {
                    RailReadiness::InsufficientBalance {
                        balance_sats: bal,
                        required_sats: target.amount_sats,
                        subtitle: format!(
                            "NWC balance: {} sats",
                            nostrblue_protocol::nip99_commerce::format_int_commas(bal)
                        ),
                    }
                } else {
                    RailReadiness::Ready {
                        balance_sats: bal_sats,
                        subtitle: "Instant NIP-47 Lightning payment".to_string(),
                    }
                };
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness,
                    selected_mint: None,
                });
            }
            rail_ids::WEBLN => {
                if !has_lightning_route {
                    continue;
                }
                let readiness = if lightning::webln_available() {
                    RailReadiness::Ready {
                        balance_sats: None,
                        subtitle: "Pay with browser WebLN extension".to_string(),
                    }
                } else {
                    RailReadiness::Incompatible {
                        reason: "No WebLN browser extension detected".to_string(),
                    }
                };
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness,
                    selected_mint: None,
                });
            }
            rail_ids::EXTERNAL_QR => {
                if !has_lightning_route {
                    continue;
                }
                let subtitle = if cfg!(feature = "external_payment_uris") {
                    "QR code, copy invoice, or open in Lightning wallet app"
                } else {
                    "Scan QR code or copy BOLT11 invoice into your wallet"
                };
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness: RailReadiness::Ready {
                        balance_sats: None,
                        subtitle: subtitle.to_string(),
                    },
                    selected_mint: None,
                });
            }
            rail_ids::NIP_A3_PAYTO => {
                if target.recipient_payto.is_empty() {
                    continue;
                }
                let methods: Vec<String> = target
                    .recipient_payto
                    .iter()
                    .take(3)
                    .map(crate::utils::nips::nipa3::label_for)
                    .collect();
                options.push(AvailableRailOption {
                    rail_id: id,
                    label: spec.label.to_string(),
                    short_label: spec.short_label.to_string(),
                    readiness: RailReadiness::Ready {
                        balance_sats: None,
                        subtitle: format!("Merchant targets: {}", methods.join(", ")),
                    },
                    selected_mint: None,
                });
            }
            _ => {}
        }
    }

    if target.allow_pay_later {
        options.push(AvailableRailOption {
            rail_id: rail_ids::PAY_LATER.to_string(),
            label: "Pay Later / Request Invoice".to_string(),
            short_label: "Pay Later".to_string(),
            readiness: RailReadiness::Ready {
                balance_sats: None,
                subtitle: "Place order now; seller sends an invoice in your order thread"
                    .to_string(),
            },
            selected_mint: None,
        });
    }

    options
}

/// Choose the default initially-highlighted rail ID from evaluated options.
pub fn default_selected_rail(options: &[AvailableRailOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.readiness.is_ready() && o.rail_id != rail_ids::PAY_LATER)
        .or_else(|| options.iter().find(|o| o.readiness.is_ready()))
        .or_else(|| options.first())
        .map(|o| o.rail_id.clone())
}

/// Preview exact Cashu melt fee reserve before paying a BOLT11 invoice.
#[allow(dead_code)]
#[cfg(feature = "cashu")]
pub async fn preview_cashu_melt(
    mint_url: &str,
    bolt11: &str,
) -> Result<CashuMeltPreview, String> {
    let quote = crate::stores::cashu::create_melt_quote(
        mint_url.to_string(),
        bolt11.to_string(),
    )
    .await?;
    Ok(CashuMeltPreview {
        mint_url: mint_url.to_string(),
        quote_id: quote.quote_id,
        amount_sats: quote.amount,
        fee_reserve_sats: quote.fee_reserve,
    })
}

/// Execute an instant electronic payment over `rail_id`.
///
/// Validates BOLT11 invoices strictly against `expected_sats` before sending.
/// Never auto-retries on `CoordinatorPayOutcome::Ambiguous`.
pub async fn pay_via_rail(
    rail_id: &str,
    target: &PaymentTarget,
    #[cfg_attr(not(feature = "cashu"), allow(unused_variables))] selected_mint: Option<&str>,
) -> CoordinatorPayOutcome {
    match rail_id {
        rail_ids::NWC => {
            let Some(invoice) = target.bolt11.as_deref() else {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "No Lightning invoice available for NWC payment.".to_string(),
                };
            };
            if let Err(err) = validate_bolt11_for_target(invoice, target) {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: err,
                };
            }
            match nwc_store::pay_invoice_verified(invoice.to_string()).await {
                nwc_store::NwcPayOutcome::Paid {
                    preimage,
                    fees_paid,
                } => CoordinatorPayOutcome::Paid {
                    rail_id: rail_id.to_string(),
                    proof_medium: "lightning".to_string(),
                    proof: preimage
                        .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                        .unwrap_or_else(|| "manual_payment".to_string()),
                    fee_sats: fees_paid.map(|msats| msats / 1000),
                },
                nwc_store::NwcPayOutcome::Ambiguous(reason) => CoordinatorPayOutcome::Ambiguous {
                    rail_id: rail_id.to_string(),
                    reason,
                },
                nwc_store::NwcPayOutcome::Failed(reason) => CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: false,
                    reason,
                },
            }
        }
        rail_ids::WEBLN => {
            let Some(invoice) = target.bolt11.as_deref() else {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "No Lightning invoice available for WebLN payment.".to_string(),
                };
            };
            if let Err(err) = validate_bolt11_for_target(invoice, target) {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: err,
                };
            }
            match lightning::pay_webln_preimage(invoice).await {
                Ok(preimage) => CoordinatorPayOutcome::Paid {
                    rail_id: rail_id.to_string(),
                    proof_medium: "lightning".to_string(),
                    proof: if preimage.len() == 64 && preimage.chars().all(|c| c.is_ascii_hexdigit())
                    {
                        preimage
                    } else {
                        "manual_payment".to_string()
                    },
                    fee_sats: None,
                },
                Err(reason) => CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason,
                },
            }
        }
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_DIRECT => {
            let mint = selected_mint
                .map(str::to_string)
                .or_else(|| {
                    pick_cashu_mint(target.amount_sats, &target.recipient_cashu_mints)
                        .map(|(m, _)| m)
                });
            let Some(mint_url) = mint else {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "No funded Cashu mint available.".to_string(),
                };
            };
            let lock_pk = target
                .recipient_cashu_p2pk
                .as_deref()
                .or(target.recipient_pubkey.as_deref());
            let token_res = match lock_pk {
                Some(pk) if !pk.trim().is_empty() => {
                    crate::stores::cashu::send_tokens_p2pk(
                        mint_url,
                        target.amount_sats,
                        pk.to_string(),
                        None,
                        false,
                    )
                    .await
                }
                _ => crate::stores::cashu::send_tokens(mint_url, target.amount_sats).await,
            };
            match token_res {
                Ok(token) => CoordinatorPayOutcome::Paid {
                    rail_id: rail_id.to_string(),
                    proof_medium: "cashu".to_string(),
                    proof: token,
                    fee_sats: Some(0),
                },
                Err(reason) => CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason,
                },
            }
        }
        #[cfg(feature = "cashu")]
        rail_ids::CASHU_LIGHTNING => {
            let Some(invoice) = target.bolt11.as_deref() else {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "No Lightning invoice available to melt Cashu proofs.".to_string(),
                };
            };
            if let Err(err) = validate_bolt11_for_target(invoice, target) {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: err,
                };
            }
            let mint = selected_mint
                .map(str::to_string)
                .or_else(|| pick_cashu_mint(target.amount_sats, &[]).map(|(m, _)| m));
            let Some(mint_url) = mint else {
                return CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason: "No funded Cashu mint available.".to_string(),
                };
            };
            let quote = match crate::stores::cashu::create_melt_quote(
                mint_url.clone(),
                invoice.to_string(),
            )
            .await
            {
                Ok(q) => q,
                Err(reason) => {
                    return CoordinatorPayOutcome::Failed {
                        rail_id: rail_id.to_string(),
                        before_publish: true,
                        reason,
                    };
                }
            };
            match crate::stores::cashu::melt_tokens(mint_url, quote.quote_id).await {
                Ok((true, preimage, fee_paid)) => CoordinatorPayOutcome::Paid {
                    rail_id: rail_id.to_string(),
                    proof_medium: "lightning".to_string(),
                    proof: preimage
                        .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                        .unwrap_or_else(|| "manual_payment".to_string()),
                    fee_sats: Some(fee_paid),
                },
                Ok((false, _, _)) => CoordinatorPayOutcome::Ambiguous {
                    rail_id: rail_id.to_string(),
                    reason: "Cashu melt is still pending confirmation at the mint.".to_string(),
                },
                Err(reason) => CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: false,
                    reason,
                },
            }
        }
        other => CoordinatorPayOutcome::Failed {
            rail_id: other.to_string(),
            before_publish: true,
            reason: format!("Rail '{other}' requires interactive confirmation."),
        },
    }
}

fn validate_bolt11_for_target(invoice: &str, target: &PaymentTarget) -> Result<(), String> {
    let mut expected = if target.amount_sats > 0 {
        InvoiceExpectation::for_sats(target.amount_sats)
            .map_err(|e| format!("Invalid expected payment amount: {e}"))?
    } else {
        InvoiceExpectation::default()
    };
    if let Some(ref currencies) = target.allowed_currencies
        && !currencies.is_empty()
    {
        expected.allowed_currencies = Some(currencies.as_slice());
    }
    validate_invoice(invoice, expected)
        .map(|_| ())
        .map_err(|e| format!("Invoice validation failed: {e}"))
}
