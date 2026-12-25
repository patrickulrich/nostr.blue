//! An invoice to pay by hand: as a QR code, as text to copy, and with the
//! ways to pay it without leaving the page.

use crate::platform::lightning;
use crate::components::{CopyButton, QrCodeSvg};
use dioxus::prelude::*;

/// A Lightning invoice: its QR code, its text, a copy button, "Open in
/// wallet", and — where the page has a WebLN provider — "Pay with WebLN".
/// `on_paid` is called when the WebLN payment goes through, `on_failed` with
/// the wallet's reason when it does not.
#[component]
pub fn LightningInvoicePanel(
    invoice: String,
    #[props(default)]
    on_paid: Option<EventHandler<()>>,
    #[props(default)]
    on_failed: Option<EventHandler<String>>,
    /// The amount in sats the invoice was made out for. At the WebLN pay
    /// site the invoice is checked against it once more: it may have been on
    /// screen for a while, and it is handed to a browser extension.
    #[props(default)]
    expected_sats: Option<u64>,
) -> Element {
    let mut paying = use_signal(|| false);
    let has_webln = lightning::webln_available();

    // Upfront cryptographic BOLT11 validation before rendering QR, Copy, Open in Wallet, or WebLN.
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

    // One owned copy per handler.
    let invoice_for_webln = invoice.clone();
    #[cfg(feature = "external_payment_uris")]
    let open_wallet_btn = {
        let invoice_for_wallet = invoice.clone();
        rsx! {
            button {
                class: "w-full py-2 bg-secondary text-secondary-foreground rounded-lg hover:bg-secondary/80 transition",
                r#type: "button",
                onclick: move |_| {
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
            div { class: "flex flex-col gap-2",
                if has_webln {
                    button {
                        class: "w-full py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50",
                        r#type: "button",
                        disabled: *paying.read(),
                        onclick: move |_| {
                            let invoice = invoice_for_webln.clone();
                            paying.set(true);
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
                                    return;
                                }
                                match lightning::pay_webln(&invoice).await {
                                    Ok(()) => {
                                        if let Some(on_paid) = on_paid {
                                            on_paid.call(());
                                        }
                                    }
                                    Err(reason) => {
                                        log::warn!("WebLN payment failed: {reason}");
                                        if let Some(on_failed) = on_failed {
                                            on_failed.call(reason);
                                        }
                                    }
                                }
                                paying.set(false);
                            });
                        },
                        if *paying.read() {
                            "Paying..."
                        } else {
                            span { class: "inline-flex items-center justify-center gap-1.5",
                                crate::components::icons::ZapIcon { class: "w-4 h-4" }
                                "Pay with WebLN"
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
            if !has_webln {
                p { class: "text-xs text-muted-foreground text-center",
                    if cfg!(feature = "web") {
                        "Install a WebLN wallet browser extension or connect NWC in Settings for one-click zaps."
                    } else {
                        "Connect an NWC wallet in Settings for one-click zaps, or copy/scan the invoice above."
                    }
                }
            }
        }
    }
}
