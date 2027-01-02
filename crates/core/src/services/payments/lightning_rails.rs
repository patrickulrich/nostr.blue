//! Lightning payment rails: NWC (NIP-47), WebLN browser extension, and External QR / App.

use crate::platform::lightning;
use crate::services::payments::asset::AssetAmount;
use crate::services::payments::coordinator::{
    AvailableRailOption, CoordinatorPayOutcome, PaymentTarget, RailReadiness,
};
use crate::stores::nwc_store;
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};
use dioxus::prelude::ReadableExt;
use nostrblue_protocol::nip99_commerce::format_int_commas;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentRailSpec};

pub fn has_lightning_route(target: &PaymentTarget) -> bool {
    target.bolt11.is_some()
        || target
            .recipient_lud16
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

pub fn evaluate_nwc(spec: &PaymentRailSpec, target: &PaymentTarget) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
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
            balance: AssetAmount::sats(bal),
            required: AssetAmount::sats(target.amount_sats),
            subtitle: format!("NWC balance: {} sats", format_int_commas(bal)),
        }
    } else {
        RailReadiness::Ready {
            balance: bal_sats.map(AssetAmount::sats),
            subtitle: "Instant NIP-47 Lightning payment".to_string(),
        }
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint: None,
    })
}

#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
pub fn evaluate_clink_debit(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }
    let active = crate::stores::clink_store::active_debit_entry_tracked();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let readiness = match active {
        Some(entry) if has_signer => RailReadiness::Ready {
            balance: None,
            subtitle: format!("CLINK Debit ({}) · Remote balance", entry.alias),
        },
        Some(_) => RailReadiness::Incompatible {
            reason: "Sign in with a Nostr signer to use CLINK Debit".to_string(),
        },
        None => RailReadiness::NeedsSetup {
            action_label: "Connect CLINK Debit".to_string(),
            subtitle: "Connect an ndebit1… spend-only Lightning wallet in /wallet".to_string(),
        },
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint: None,
    })
}

pub fn evaluate_webln(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }
    let readiness = if lightning::webln_available() {
        RailReadiness::Ready {
            balance: None,
            subtitle: "Pay with browser WebLN extension".to_string(),
        }
    } else {
        RailReadiness::Incompatible {
            reason: "No WebLN browser extension detected".to_string(),
        }
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness,
        selected_mint: None,
    })
}

pub fn evaluate_external_qr(
    spec: &PaymentRailSpec,
    target: &PaymentTarget,
) -> Option<AvailableRailOption> {
    if !has_lightning_route(target) {
        return None;
    }
    let subtitle = if cfg!(feature = "external_payment_uris") {
        "QR code, copy invoice, or open in Lightning wallet app"
    } else {
        "Scan QR code or copy BOLT11 invoice into your wallet"
    };
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness: RailReadiness::Ready {
            balance: None,
            subtitle: subtitle.to_string(),
        },
        selected_mint: None,
    })
}

pub async fn pay_nwc(target: &PaymentTarget) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::NWC;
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
            reference: None,
            fee: fees_paid.map(|msats| AssetAmount::sats(msats / 1000)),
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

#[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
pub async fn pay_clink_debit(target: &PaymentTarget) -> CoordinatorPayOutcome {
    use crate::stores::clink_store::{self, ClinkDebitPayOutcome};

    let rail_id = rail_ids::CLINK_DEBIT;
    let Some(invoice) = target.bolt11.as_deref() else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No Lightning invoice available for CLINK Debit payment.".to_string(),
        };
    };
    if let Err(err) = validate_bolt11_for_target(invoice, target) {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: err,
        };
    }
    let Some(entry) = clink_store::active_debit_entry() else {
        return CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish: true,
            reason: "No CLINK Debit wallet connected.".to_string(),
        };
    };
    let debit = match entry.parse_pointer() {
        Ok(d) => d,
        Err(e) => {
            return CoordinatorPayOutcome::Failed {
                rail_id: rail_id.to_string(),
                before_publish: true,
                reason: format!("Invalid saved CLINK Debit pointer: {e}"),
            };
        }
    };
    match clink_store::pay_invoice_via_clink_debit(&debit, invoice, Some(target.amount_sats), None)
        .await
    {
        ClinkDebitPayOutcome::Paid { preimage } => CoordinatorPayOutcome::Paid {
            rail_id: rail_id.to_string(),
            proof_medium: "lightning".to_string(),
            proof: preimage
                .filter(|p| p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or_else(|| "manual_payment".to_string()),
            reference: Some(entry.alias),
            fee: None,
        },
        ClinkDebitPayOutcome::Ambiguous(reason) => CoordinatorPayOutcome::Ambiguous {
            rail_id: rail_id.to_string(),
            reason,
        },
        ClinkDebitPayOutcome::Failed {
            before_publish,
            reason,
        } => CoordinatorPayOutcome::Failed {
            rail_id: rail_id.to_string(),
            before_publish,
            reason,
        },
    }
}

pub async fn pay_webln(target: &PaymentTarget) -> CoordinatorPayOutcome {
    let rail_id = rail_ids::WEBLN;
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
            proof: if preimage.len() == 64 && preimage.chars().all(|c| c.is_ascii_hexdigit()) {
                preimage
            } else {
                "manual_payment".to_string()
            },
            reference: None,
            fee: None,
        },
        Err(reason) => {
            let lower = reason.to_ascii_lowercase();
            let definitely_before_publish = lower.contains("cancelled by user")
                || lower.contains("canceled by user")
                || lower.contains("user rejected")
                || lower.contains("no webln provider")
                || lower.contains("webln not available")
                || lower.contains("enable failed")
                || lower.contains("invalid invoice");
            if definitely_before_publish {
                CoordinatorPayOutcome::Failed {
                    rail_id: rail_id.to_string(),
                    before_publish: true,
                    reason,
                }
            } else {
                CoordinatorPayOutcome::Ambiguous {
                    rail_id: rail_id.to_string(),
                    reason: format!(
                        "WebLN payment outcome is uncertain ({reason}). Check your WebLN wallet before retrying."
                    ),
                }
            }
        }
    }
}

pub fn validate_bolt11_for_target(invoice: &str, target: &PaymentTarget) -> Result<(), String> {
    if target.amount_sats == 0 {
        return Err("Refusing to pay BOLT11 invoice without an expected satoshi amount".to_string());
    }
    let mut expected = InvoiceExpectation::for_sats(target.amount_sats)
        .map_err(|e| format!("Invalid expected payment amount: {e}"))?;
    if let Some(ref currencies) = target.allowed_currencies
        && !currencies.is_empty()
    {
        expected.allowed_currencies = Some(currencies.as_slice());
    }
    validate_invoice(invoice, expected)
        .map(|_| ())
        .map_err(|e| format!("Invoice validation failed: {e}"))
}
