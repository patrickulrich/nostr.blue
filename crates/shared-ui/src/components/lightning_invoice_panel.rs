//! An invoice to pay: as a QR code, as copyable text, and with 1-click instant
//! payment via the user's ranked Bitcoin Lightning providers (Spark, NWC,
//! Cashu → Lightning, WebLN) plus optional `lightning:` wallet handoff.

use crate::components::{CopyButton, QrCodeSvg};
#[cfg(feature = "external_payment_uris")]
use crate::platform::lightning;
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{
    self, AvailableRailOption, CoordinatorPayOutcome, PaymentTarget,
};
use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::rail_ids;

/// A Lightning invoice: its QR code, its text, a copy button, "Open in
/// wallet", and 1-click instant pay using the user's ranked Lightning rails
/// (`Spark`, `NWC`, `Cashu → Lightning`, `WebLN`).
///
/// Re-validates the BOLT11 invoice before any money moves and locks retries
/// on `CoordinatorPayOutcome::Ambiguous` to prevent double-spends.
#[component]
pub fn LightningInvoicePanel(
    invoice: String,
    #[props(default)]
    on_paid: Option<EventHandler<()>>,
    #[props(default)]
    on_failed: Option<EventHandler<String>>,
    /// Invoked whenever a payment finishes with an unconfirmed `Ambiguous` outcome
    /// so parent containers (such as `ClinkOfferPaySheet`) can lock retries across
    /// all payment views for the same invoice.
    #[props(default)]
    on_ambiguous: Option<EventHandler<String>>,
    /// Optional parent-managed ambiguous lock reason. When `Some`, instant pay and
    /// external wallet handoff stay disabled until the parent unlocks.
    #[props(default)]
    locked_reason: Option<String>,
    /// Optional callback invoked when an in-flight instant payment starts (`true`)
    /// or finishes (`false`) so parent sheets can disable close/view-switch controls.
    #[props(default)]
    on_paying_change: Option<EventHandler<bool>>,
    /// The amount in sats the invoice was made out for. Re-checked at the pay
    /// site before invoking any wallet rail.
    #[props(default)]
    expected_sats: Option<u64>,
) -> Element {
    let mut paying = use_signal(|| false);
    let mut selected_rail = use_signal(|| Option::<String>::None);
    let mut ambiguous_warning = use_signal(|| Option::<String>::None);
    let mut last_invoice = use_signal(|| invoice.clone());
    let mut was_parent_locked = use_signal(|| locked_reason.is_some());

    let parent_locked = locked_reason.is_some();
    if *last_invoice.peek() != invoice {
        last_invoice.set(invoice.clone());
        ambiguous_warning.set(None);
    }
    if *was_parent_locked.peek() && !parent_locked {
        // Parent explicitly unlocked its ambiguous lock; clear our local mirror too.
        ambiguous_warning.set(None);
    }
    if *was_parent_locked.peek() != parent_locked {
        was_parent_locked.set(parent_locked);
    }

    // Upfront cryptographic BOLT11 validation before rendering QR, Copy, Open in Wallet, or instant pay.
    let validation_result = {
        let exp_res = match expected_sats {
            Some(sats) => crate::utils::bolt11::InvoiceExpectation::for_sats(sats),
            None => Ok(crate::utils::bolt11::InvoiceExpectation::default()),
        };
        exp_res.and_then(|expected| crate::utils::bolt11::validate_invoice(&invoice, expected))
    };
    let decoded_invoice = match validation_result {
        Ok(parsed) => parsed,
        Err(reason) => {
            return rsx! {
                div { class: "p-4 rounded-xl bg-destructive/10 border border-destructive/30 space-y-1.5 text-xs text-destructive",
                    p { class: "font-semibold", "Refused to display invalid Lightning invoice" }
                    p { "{reason}" }
                }
            };
        }
    };
    let decoded_sats = decoded_invoice
        .amount_milli_satoshis()
        .map(|msat| msat / 1000);
    let target_sats = expected_sats.or(decoded_sats).unwrap_or(0);

    // Evaluate all user-enabled instant BTC Lightning rails in configured priority order.
    let eval_target = PaymentTarget {
        asset: PaymentAsset::BtcSats,
        amount_sats: target_sats,
        bolt11: Some(invoice.clone()),
        ..Default::default()
    };
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let instant_rails: Vec<AvailableRailOption> = if target_sats > 0 {
        coordinator::evaluate_available_rails(&eval_target)
            .into_iter()
            .filter(|opt| {
                opt.readiness.is_ready()
                    && (opt.rail_id != rail_ids::CLINK_DEBIT || has_signer)
                    && matches!(
                        opt.rail_id.as_str(),
                        rail_ids::SPARK
                            | rail_ids::NWC
                            | rail_ids::CLINK_DEBIT
                            | rail_ids::CASHU_LIGHTNING
                            | rail_ids::WEBLN
                    )
            })
            .collect()
    } else {
        Vec::new()
    };

    let active_rail: Option<AvailableRailOption> = selected_rail
        .read()
        .as_ref()
        .and_then(|sel| instant_rails.iter().find(|r| &r.rail_id == sel).cloned())
        .or_else(|| instant_rails.first().cloned());

    let is_locked = ambiguous_warning.read().is_some() || parent_locked;

    let invoice_for_pay = invoice.clone();
    #[cfg(feature = "external_payment_uris")]
    let open_wallet_btn = {
        let invoice_for_wallet = invoice.clone();
        rsx! {
            button {
                class: "w-full py-2 bg-secondary text-secondary-foreground rounded-lg hover:bg-secondary/80 transition disabled:opacity-50 cursor-pointer",
                r#type: "button",
                disabled: *paying.read() || is_locked,
                onclick: move |_| {
                    if *paying.peek() || ambiguous_warning.peek().is_some() || parent_locked {
                        return;
                    }
                    let invoice = invoice_for_wallet.clone();
                    spawn(async move {
                        let exp_res = match expected_sats {
                            Some(sats) => crate::utils::bolt11::InvoiceExpectation::for_sats(sats),
                            None => Ok(crate::utils::bolt11::InvoiceExpectation::default()),
                        };
                        if let Err(reason) = exp_res.and_then(|expected| {
                            crate::utils::bolt11::validate_invoice(&invoice, expected).map(|_| ())
                        }) {
                            log::warn!("Invoice check failed: {reason}");
                            if let Some(on_failed) = on_failed {
                                on_failed.call(format!("Invoice check failed: {reason}"));
                            }
                            return;
                        }
                        if let Err(error) = lightning::open_lightning_invoice(&invoice).await {
                            log::warn!("{error}");
                            if let Some(on_failed) = on_failed {
                                on_failed.call(error);
                            }
                        }
                    });
                },
                "Open in Wallet"
            }
        }
    };
    #[cfg(not(feature = "external_payment_uris"))]
    let open_wallet_btn = rsx! {};

    rsx! {
        div { class: "space-y-4",
            if let Some(sats) = decoded_sats {
                div { class: "flex items-center justify-between px-3 py-2 rounded-lg bg-muted/60 text-xs",
                    span { class: "text-muted-foreground", "Verified invoice amount" }
                    span { class: "font-semibold text-foreground tabular-nums", "{sats} sats" }
                }
            }
            if !parent_locked
                && let Some(ref warn) = *ambiguous_warning.read()
            {
                div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/35 text-xs text-amber-700 dark:text-amber-300 space-y-1.5",
                    p { class: "font-semibold", "Payment Status Unconfirmed — Retry Locked" }
                    p { "{warn}" }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded-lg border border-amber-500/40 hover:bg-amber-500/20 font-medium transition cursor-pointer",
                        onclick: move |_| ambiguous_warning.set(None),
                        "I Checked My Wallet — Unlock Retry"
                    }
                }
            }
            div { class: "flex justify-center bg-white p-4 rounded-lg",
                QrCodeSvg {
                    value: invoice.clone(),
                    label: "A QR code with the Lightning invoice".to_string(),
                    class: "w-64 h-64".to_string(),
                }
            }
            div { class: "bg-accent/20 p-4 rounded-lg",
                p { class: "text-sm text-muted-foreground mb-2", "Lightning Invoice" }
                p { class: "font-mono text-xs break-all", "{invoice}" }
            }
            if instant_rails.len() > 1 {
                div { class: "flex flex-wrap items-center gap-1.5",
                    span { class: "text-[11px] font-medium text-muted-foreground mr-1", "Pay with:" }
                    for opt in instant_rails.iter() {
                        {
                            let rid = opt.rail_id.clone();
                            let is_active = active_rail.as_ref().is_some_and(|a| a.rail_id == opt.rail_id);
                            rsx! {
                                button {
                                    key: "inv-rail-{opt.rail_id}",
                                    r#type: "button",
                                    disabled: *paying.read(),
                                    class: if is_active {
                                        "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                                    },
                                    onclick: move |_| selected_rail.set(Some(rid.clone())),
                                    "{opt.short_label}"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "flex flex-col gap-2",
                if let Some(chosen) = active_rail {
                    {
                        let chosen_id = chosen.rail_id.clone();
                        let chosen_label = chosen.short_label.clone();
                        let chosen_mint = chosen.selected_mint.clone();
                        let inv_click = invoice_for_pay.clone();
                        rsx! {
                            button {
                                class: "w-full py-2.5 bg-primary text-primary-foreground rounded-lg font-medium hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                r#type: "button",
                                disabled: *paying.read() || is_locked,
                                onclick: move |_| {
                                    if *paying.peek() || ambiguous_warning.peek().is_some() || parent_locked {
                                        return;
                                    }
                                    let invoice = inv_click.clone();
                                    let rail_id = chosen_id.clone();
                                    let mint = chosen_mint.clone();
                                    paying.set(true);
                                    if let Some(cb) = on_paying_change {
                                        cb.call(true);
                                    }
                                    spawn(async move {
                                        let exp_res = match expected_sats {
                                            Some(sats) => crate::utils::bolt11::InvoiceExpectation::for_sats(sats),
                                            None => Ok(crate::utils::bolt11::InvoiceExpectation::default()),
                                        };
                                        let recheck = exp_res.and_then(|expected| {
                                            crate::utils::bolt11::validate_invoice(&invoice, expected).map(|_| ())
                                        });
                                        if let Err(reason) = recheck {
                                            log::warn!("Invoice check failed: {reason}");
                                            if let Some(on_failed) = on_failed {
                                                on_failed.call(format!("Invoice check failed: {reason}"));
                                            }
                                            paying.set(false);
                                            if let Some(cb) = on_paying_change {
                                                cb.call(false);
                                            }
                                            return;
                                        }
                                        let pay_target = PaymentTarget {
                                            asset: PaymentAsset::BtcSats,
                                            amount_sats: target_sats,
                                            bolt11: Some(invoice),
                                            ..Default::default()
                                        };
                                        match coordinator::pay_via_rail(&rail_id, &pay_target, mint.as_deref()).await {
                                            CoordinatorPayOutcome::Paid { .. } => {
                                                if let Some(on_paid) = on_paid {
                                                    on_paid.call(());
                                                }
                                            }
                                            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                                let msg = format!(
                                                    "Payment status could not be confirmed ({reason}). Check your wallet before retrying so you are not charged twice."
                                                );
                                                ambiguous_warning.set(Some(msg.clone()));
                                                if let Some(on_ambiguous) = on_ambiguous {
                                                    on_ambiguous.call(msg);
                                                } else if let Some(on_failed) = on_failed {
                                                    on_failed.call(msg);
                                                }
                                            }
                                            CoordinatorPayOutcome::Failed { reason, .. } => {
                                                log::warn!("Lightning payment via '{rail_id}' failed: {reason}");
                                                if let Some(on_failed) = on_failed {
                                                    on_failed.call(reason);
                                                }
                                            }
                                        }
                                        paying.set(false);
                                        if let Some(cb) = on_paying_change {
                                            cb.call(false);
                                        }
                                    });
                                },
                                if *paying.read() {
                                    "Paying via {chosen_label}…"
                                } else {
                                    span { class: "inline-flex items-center justify-center gap-1.5",
                                        crate::components::icons::ZapIcon { class: "w-4 h-4" }
                                        "Pay with {chosen_label}"
                                    }
                                }
                            }
                        }
                    }
                }
                {open_wallet_btn}
                CopyButton {
                    value: invoice.clone(),
                    label: "Copy Invoice".to_string(),
                    copied_label: "Copied!".to_string(),
                    title: "Copy the invoice, to paste it into a wallet".to_string(),
                    class: "w-full py-2 bg-muted text-foreground rounded-lg hover:bg-muted/80 transition".to_string(),
                }
            }
            if instant_rails.is_empty() {
                p { class: "text-xs text-muted-foreground text-center",
                    if cfg!(feature = "spark") {
                        "Set up Spark, Cashu, NWC, or WebLN in Payments Settings for one-click Lightning payments."
                    } else if cfg!(feature = "web") {
                        "Install a WebLN wallet browser extension or connect NWC in Settings for one-click Lightning payments."
                    } else {
                        "Connect an NWC wallet in Settings for one-click Lightning payments, or copy/scan the invoice above."
                    }
                }
            }
        }
    }
}
