use crate::components::CopyButton;
use dioxus::prelude::*;
use std::time::Duration;
use crate::components::QrCodeSvg;

#[derive(Props, Clone, PartialEq)]
pub struct HoldInvoicePanelProps {
    pub invoice: String,
    pub updated_at: Option<i64>,
    #[props(default = false)]
    pub is_bond: bool,
    #[props(default = None)]
    pub bond_payout_deadline: Option<i64>,
    /// Order satoshi amount (if known and not a bond invoice). Seller hold
    /// invoices carry `order.amount + order.fee`; used to sanity-bound the
    /// daemon's invoice before payment.
    #[props(default = None)]
    pub expected_order_sats: Option<u64>,
}

#[component]
pub fn HoldInvoicePanel(props: HoldInvoicePanelProps) -> Element {
    let mut nwc_paying = use_signal(|| false);
    let mut nwc_error = use_signal(|| Option::<String>::None);

    let header = if props.is_bond {
        "Bond Invoice"
    } else {
        "Lightning Invoice"
    };

    let help_text = if props.is_bond {
        Some("Anti-abuse collateral held during trade. Released on success, slashed if you lose a dispute.")
    } else {
        None
    };

    // Waiting-state deadline: the daemon's scheduler cancels
    // `waiting-payment` / `waiting-buyer-invoice` orders after
    // `expiration_seconds` (mostro/src/scheduler.rs:352-396; default 900s
    // per settings.tpl.toml) — NOT `hold_invoice_expiration_window`
    // (default 300s), which is the HTLC-level hold window. Fallback 900
    // matches the daemon default (mirrors mobile's countdown source).
    let expiry_window_secs = crate::stores::mostro::MOSTRO_NODE_INFO
        .read()
        .as_ref()
        .and_then(|info| {
            info.expiration_seconds
                .or(info.hold_invoice_expiration_window)
        })
        .or(Some(900));

    let remaining = if props.is_bond {
        props.bond_payout_deadline.map(|deadline| {
            let now = crate::platform::timestamp::now_secs() as i64;
            (deadline - now).max(0)
        })
    } else {
        props.updated_at.map(|updated| {
            let now = crate::platform::timestamp::now_secs() as i64;
            let deadline = updated + expiry_window_secs.unwrap_or(900) as i64;
            (deadline - now).max(0)
        })
    };

    let expiry_label = if props.is_bond {
        "Claim deadline"
    } else {
        "Time remaining to pay"
    };
    let expired_label = if props.is_bond {
        "Claim window has expired."
    } else {
        "Invoice may have expired. Contact the daemon admin if payment fails."
    };

    // Validate the daemon's invoice before presenting the Pay button (and
    // re-validate at click time): mainnet, non-expired, non-zero amount, and
    // for non-bond seller hold invoices bounded against `order.amount + fee`.
    let daemon_fee_rate = crate::stores::mostro::MOSTRO_NODE_INFO
        .read()
        .as_ref()
        .and_then(|info| info.fee);
    let validate_hold = |inv: &str| -> Result<u64, String> {
        let parsed = crate::utils::bolt11::validate_invoice(
            inv,
            crate::utils::bolt11::InvoiceExpectation::default(),
        )?;
        let amount_msats = parsed
            .amount_milli_satoshis()
            .filter(|&m| m > 0)
            .ok_or_else(|| "Invoice has no non-zero satoshi amount".to_string())?;
        let sats = amount_msats.div_ceil(1000);
        if !props.is_bond
            && let Some(order_sats) = props.expected_order_sats
            && order_sats > 0
        {
            // Seller hold invoice equals `order.amount + order.fee`
            // (mostro/src/util.rs:1811-1825). Allow the daemon's advertised
            // fee rate plus a small rounding margin (or 10% when unknown).
            let max_fee_rate = daemon_fee_rate
                .filter(|r| r.is_finite() && *r >= 0.0 && *r <= 0.25)
                .map(|r| r + 0.02)
                .unwrap_or(0.10);
            let max_expected = order_sats.saturating_add(
                ((order_sats as f64) * max_fee_rate).ceil().max(10.0) as u64,
            );
            if sats < order_sats || sats > max_expected {
                return Err(format!(
                    "Invoice amount ({sats} sats) outside expected range ({order_sats}..={max_expected} sats)"
                ));
            }
        }
        Ok(sats)
    };
    let validated_sats = validate_hold(&props.invoice);
    let invoice_sats = validated_sats.as_ref().ok().copied();
    let invoice_problem = validated_sats.err();

    rsx! {
        div { class: "p-4 bg-card border border-border rounded-lg",
            h3 { class: "text-sm font-semibold mb-1", "{header}" }
            if let Some(help) = help_text {
                p { class: "text-xs text-muted-foreground mb-3", "{help}" }
            }
            if let Some(secs) = remaining {
                if secs > 0 {
                    div { class: "mb-3 p-2 bg-amber-500/10 border border-amber-500/20 rounded-lg",
                        p { class: "text-xs text-amber-600 dark:text-amber-400",
                            "{expiry_label}: {format_countdown(secs)}"
                        }
                    }
                } else {
                    div { class: "mb-3 p-2 bg-red-500/10 border border-red-500/20 rounded-lg",
                        p { class: "text-xs text-red-500",
                            "{expired_label}"
                        }
                    }
                }
            } else {
                p { class: "text-xs text-muted-foreground mb-3",
                    "Expires in ~15 minutes if unpaid (daemon-dependent)."
                }
            }
            div { class: "flex flex-col items-center gap-3",
                div {
                    class: "bg-white rounded-lg p-2",
                    QrCodeSvg {
                        value: props.invoice.clone(),
                        label: "A QR code with the invoice".to_string(),
                        class: "w-[200px] h-[200px]".to_string(),
                    }
                }
                div { class: "flex gap-2 w-full",
                    {
                        let nwc_connected = crate::stores::nwc_store::is_connected();
                        if nwc_connected {
                            let invoice_clone = props.invoice.clone();
                            rsx! {
                                button {
                                    class: "flex-1 px-3 py-2 bg-green-600 text-white rounded-lg text-sm font-medium disabled:opacity-50",
                                    disabled: *nwc_paying.read() || invoice_problem.is_some(),
                                    onclick: move |_| {
                                        let inv = invoice_clone.clone();
                                        let expected_order_sats = props.expected_order_sats;
                                        let is_bond = props.is_bond;
                                        let fee_rate = daemon_fee_rate;
                                        nwc_paying.set(true);
                                        nwc_error.set(None);
                                        spawn(async move {
                                            let parsed = match crate::utils::bolt11::validate_invoice(
                                                &inv,
                                                crate::utils::bolt11::InvoiceExpectation::default(),
                                            ) {
                                                Ok(p) => p,
                                                Err(e) => {
                                                    nwc_error.set(Some(format!("Refusing to pay: {}", e)));
                                                    nwc_paying.set(false);
                                                    return;
                                                }
                                            };
                                            let Some(amount_msats) = parsed
                                                .amount_milli_satoshis()
                                                .filter(|&m| m > 0)
                                            else {
                                                nwc_error.set(Some(
                                                    "Refusing to pay: invoice has no non-zero amount"
                                                        .to_string(),
                                                ));
                                                nwc_paying.set(false);
                                                return;
                                            };
                                            let sats = amount_msats.div_ceil(1000);
                                            if !is_bond
                                                && let Some(order_sats) = expected_order_sats
                                                && order_sats > 0
                                            {
                                                let max_fee_rate = fee_rate
                                                    .filter(|r| r.is_finite() && *r >= 0.0 && *r <= 0.25)
                                                    .map(|r| r + 0.02)
                                                    .unwrap_or(0.10);
                                                let max_expected = order_sats.saturating_add(
                                                    ((order_sats as f64) * max_fee_rate)
                                                        .ceil()
                                                        .max(10.0) as u64,
                                                );
                                                if sats < order_sats || sats > max_expected {
                                                    nwc_error.set(Some(format!(
                                                        "Refusing to pay: invoice amount ({sats} sats) outside expected range ({order_sats}..={max_expected} sats)"
                                                    )));
                                                    nwc_paying.set(false);
                                                    return;
                                                }
                                            }
                                            match crate::stores::nwc_store::pay_invoice_verified(inv).await {
                                                crate::stores::nwc_store::NwcPayOutcome::Paid { .. } => {
                                                    let toast = dioxus_primitives::toast::consume_toast();
                                                    toast.info(
                                                        "Payment sent".to_string(),
                                                        dioxus_primitives::toast::ToastOptions::new()
                                                            .description("Hold invoice accepted/paid via connected wallet.".to_string())
                                                            .duration(Duration::from_secs(3)),
                                                    );
                                                }
                                                crate::stores::nwc_store::NwcPayOutcome::Ambiguous(msg)
                                                | crate::stores::nwc_store::NwcPayOutcome::Failed(msg) => {
                                                    nwc_error.set(Some(msg));
                                                }
                                            }
                                            nwc_paying.set(false);
                                        });
                                    },
                                    if *nwc_paying.read() {
                                        "Paying..."
                                    } else if let Some(sats) = invoice_sats {
                                        "Pay {sats} sats with Wallet"
                                    } else {
                                        "Pay with Wallet"
                                    }
                                }
                            }
                        } else {
                            let invoice_clone = props.invoice.clone();
                            rsx! {
                                button {
                                    class: "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium",
                                    onclick: move |_| {
                                        let inv = invoice_clone.clone();
                                        spawn(async move {
                                            let _ = crate::platform::lightning::open_lightning_invoice(&inv).await;
                                        });
                                    },
                                    "Open in Wallet"
                                }
                            }
                        }
                    }
                    CopyButton {
                        value: props.invoice.clone(),
                        class: "px-3 py-2 border border-border rounded-lg text-sm".to_string(),
                    }
                }
                p { class: "text-xs text-muted-foreground text-center break-all mt-1",
                    {props.invoice.chars().take(40).collect::<String>()}
                    "..."
                }
                // A click-time refusal (or a wallet error) is the fresher
                // message; the render-time check only speaks when it does not.
                if let Some(err) = nwc_error.read().as_ref() {
                    p { class: "text-xs text-red-500 text-center mt-1", "{err}" }
                } else if let Some(problem) = invoice_problem.as_ref() {
                    p { class: "text-xs text-red-500 text-center mt-1", "Refusing to pay: {problem}" }
                }
            }
        }
    }
}

fn format_countdown(secs: i64) -> String {
    if secs <= 0 {
        return "expired".to_string();
    }
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}
