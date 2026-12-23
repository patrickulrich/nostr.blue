//! App-shell modal for BUD-07 Blossom payment challenges (402).
//!
//! Routes payments through the unified [`WalletPaymentCoordinator`] and
//! [`WalletRailPicker`] so users can pay any BUD-07 `X-Cashu` or `X-Lightning`
//! challenge with whichever rails they enabled in `/settings/payments` (Cashu
//! Direct, Cashu → Lightning melt, NWC NIP-47, WebLN, or QR / Copy BOLT11)
//! while remaining fully `playstore`-compliant.

use dioxus::prelude::*;
use nostr_blossom::client::BlossomPaymentProof;
use nostrblue_protocol::wallet_keys::rail_ids;

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, CopyIcon, WalletIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, QrCodeSvg, WalletRailPicker};
use crate::services::payments::coordinator::{
    self, CoordinatorPayOutcome, PaymentTarget,
};
#[cfg(feature = "cashu")]
use crate::stores::media::blossom_payment;
use crate::stores::media::blossom_payment::{
    dismiss_prompt, parse_lightning_request, submit_proof, LightningDetails, PaymentPrompt,
    BLOSSOM_PAYMENT_PROMPT,
};

#[component]
pub fn BlossomPaymentModal() -> Element {
    let prompt = BLOSSOM_PAYMENT_PROMPT.read().clone();
    match prompt {
        None => rsx! {},
        Some(prompt) => rsx! { PaymentModalInner { prompt } },
    }
}

#[component]
fn PaymentModalInner(prompt: PaymentPrompt) -> Element {
    let modal_shown = use_signal(|| true);
    let mut status = use_signal(|| None::<String>);
    let mut error = use_signal(|| None::<String>);
    let mut ambiguous_warning = use_signal(|| None::<String>);
    let mut paying = use_signal(|| false);

    let server = prompt.server.clone();
    let sha = prompt.sha256.clone();
    let op_verb = prompt.operation.verb();

    let lightning: Option<LightningDetails> = prompt.lightning_request().and_then(|r| {
        parse_lightning_request(&r.request)
            .map_err(|e| {
                log::warn!("Unusable lightning challenge: {e}");
                e
            })
            .ok()
    });

    #[cfg(feature = "cashu")]
    let cashu: Option<blossom_payment::CashuDetails> = prompt.cashu_request().and_then(|r| {
        blossom_payment::decode_cashu_request(&r.request)
            .map_err(|e| {
                log::warn!("Unusable cashu challenge: {e}");
                e
            })
            .ok()
    });

    let amount_sats = lightning
        .as_ref()
        .map(|l| l.amount_sats)
        .or({
            #[cfg(feature = "cashu")]
            {
                cashu.as_ref().map(|c| c.amount)
            }
            #[cfg(not(feature = "cashu"))]
            {
                None
            }
        })
        .unwrap_or(0);

    let target = PaymentTarget {
        amount_sats,
        bolt11: lightning.as_ref().map(|l| l.invoice.clone()),
        recipient_pubkey: None,
        recipient_lud16: None,
        recipient_cashu_mints: {
            #[cfg(feature = "cashu")]
            {
                cashu
                    .as_ref()
                    .map(|c| c.mints.clone())
                    .unwrap_or_default()
            }
            #[cfg(not(feature = "cashu"))]
            {
                Vec::new()
            }
        },
        recipient_cashu_p2pk: None,
        recipient_payto: Vec::new(),
        allow_pay_later: false,
        allowed_currencies: None,
        ..Default::default()
    };

    let options = coordinator::evaluate_available_rails(&target);
    let default_rail = coordinator::default_selected_rail(&options);
    let mut selected_rail = use_signal(move || default_rail);

    let active_rail = selected_rail
        .read()
        .clone()
        .or_else(|| options.first().map(|o| o.rail_id.clone()));

    let active_option = options
        .iter()
        .find(|o| Some(o.rail_id.as_str()) == active_rail.as_deref())
        .cloned();

    let mut close = move || {
        dismiss_prompt();
        status.set(None);
        error.set(None);
        ambiguous_warning.set(None);
    };

    let server_for_pay = server.clone();
    let sha_for_pay = sha.clone();
    let target_for_pay = target.clone();
    #[cfg(feature = "cashu")]
    let cashu_for_pay = cashu.clone();
    let lightning_for_qr = lightning.clone();

    let handle_execute = {
        let active_rail = active_rail.clone();
        let active_mint = active_option.as_ref().and_then(|o| o.selected_mint.clone());
        move |_| {
            let Some(rail_id) = active_rail.clone() else {
                return;
            };
            if *paying.peek() || ambiguous_warning.peek().is_some() {
                return;
            }
            paying.set(true);
            error.set(None);
            status.set(None);

            let server = server_for_pay.clone();
            let sha = sha_for_pay.clone();
            let target = target_for_pay.clone();
            #[cfg(feature = "cashu")]
            let cashu_details = cashu_for_pay.clone();
            let selected_mint = active_mint.clone();

            spawn(async move {
                // Direct Cashu BUD-07 X-Cashu proof path (preserves NUT-18 mint list + unit).
                #[cfg(feature = "cashu")]
                if rail_id == rail_ids::CASHU_DIRECT
                    && let Some(details) = cashu_details
                {
                    match blossom_payment::pay_with_cashu(&details).await {
                        Ok(proof) => {
                            submit_proof(&server, &sha, proof);
                        }
                        Err(e) => error.set(Some(e)),
                    }
                    paying.set(false);
                    return;
                }

                // All Lightning-settled rails (NWC, Cashu->LN melt, WebLN) route via coordinator.
                match coordinator::pay_via_rail(&rail_id, &target, selected_mint.as_deref()).await {
                    CoordinatorPayOutcome::Paid {
                        proof_medium,
                        proof,
                        ..
                    } => {
                        if proof_medium == "lightning"
                            && proof.len() == 64
                            && proof.chars().all(|c| c.is_ascii_hexdigit())
                        {
                            submit_proof(
                                &server,
                                &sha,
                                BlossomPaymentProof {
                                    method: "lightning".to_string(),
                                    proof,
                                },
                            );
                        } else if proof_medium == "cashu" {
                            submit_proof(
                                &server,
                                &sha,
                                BlossomPaymentProof {
                                    method: "cashu".to_string(),
                                    proof,
                                },
                            );
                        } else {
                            // Some wallets settle BOLT11 without returning a preimage.
                            // Show a clear note so the user can retry the request or paste preimage.
                            status.set(Some(
                                "Payment settled, but the wallet did not return a preimage for automatic BUD-07 retry."
                                    .to_string(),
                            ));
                        }
                    }
                    CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                        // NEVER auto-retry an ambiguous payment (prevents double-spend).
                        ambiguous_warning.set(Some(reason));
                    }
                    CoordinatorPayOutcome::Failed { reason, .. } => {
                        error.set(Some(reason));
                    }
                }
                paying.set(false);
            });
        }
    };

    #[cfg(feature = "cashu")]
    let has_any_supported_method = lightning.is_some() || cashu.is_some();
    #[cfg(not(feature = "cashu"))]
    let has_any_supported_method = lightning.is_some();
    let short_sha = if sha.len() > 16 {
        format!("{}…{}", &sha[..8], &sha[sha.len() - 6..])
    } else {
        sha.clone()
    };

    rsx! {
        Modal {
            open: modal_shown,
            size: ModalSize::Md,
            class: "rounded-2xl p-5 space-y-4".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                close();
            })),
            div { class: "flex items-start justify-between gap-2",
                div { class: "flex items-center gap-2.5",
                    div { class: "w-9 h-9 rounded-xl bg-amber-500/12 border border-amber-500/25 flex items-center justify-center text-amber-600 dark:text-amber-400 shrink-0",
                        WalletIcon { class: "w-4 h-4".to_string() }
                    }
                    div {
                        DialogTitle { class: "text-base font-semibold text-foreground",
                            "Payment required to {op_verb}"
                        }
                        p { class: "text-xs text-muted-foreground font-mono truncate",
                            "{server} · {short_sha}"
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close payment prompt",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| close(),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            if amount_sats > 0 {
                div { class: "flex items-baseline justify-between px-3.5 py-2.5 rounded-xl bg-muted/40 border border-border",
                    span { class: "text-xs font-medium text-muted-foreground", "Server fee" }
                    span { class: "text-xl font-bold text-foreground", "{amount_sats} sats" }
                }
            }

            if let Some(reason) = prompt.reason.as_deref() {
                p { class: "text-xs text-muted-foreground leading-relaxed", "{reason}" }
            }

            if !has_any_supported_method {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "This server requested a payment method that could not be parsed or is unavailable in this build." }
                }
            } else {
                WalletRailPicker {
                    options: options.clone(),
                    selected_rail: active_rail.clone(),
                    on_select: move |id: String| {
                        selected_rail.set(Some(id));
                        error.set(None);
                    },
                    compact: true,
                }

                // External QR / Copy BOLT11 panel when External QR rail is selected
                if active_rail.as_deref() == Some(rail_ids::EXTERNAL_QR) {
                    if let Some(ref details) = lightning_for_qr {
                        {
                            let inv_qr = details.invoice.clone();
                            let inv_copy = details.invoice.clone();
                            #[cfg(feature = "external_payment_uris")]
                            let open_wallet_btn = {
                                let inv_open = details.invoice.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs font-semibold rounded-xl border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let inv = inv_open.clone();
                                            spawn(async move {
                                                let _ = crate::platform::lightning::open_lightning_invoice(&inv).await;
                                            });
                                        },
                                        "Open Wallet App"
                                    }
                                }
                            };
                            #[cfg(not(feature = "external_payment_uris"))]
                            let open_wallet_btn = rsx! {};

                            rsx! {
                                div { class: "space-y-3 pt-1",
                                    div { class: "flex justify-center bg-white rounded-xl p-2.5 border border-border",
                                        QrCodeSvg {
                                            value: inv_qr.trim().to_uppercase(),
                                            label: "BOLT11 Lightning invoice QR code".to_string(),
                                            class: "w-[180px] h-[180px]".to_string(),
                                        }
                                    }
                                    div { class: "flex flex-wrap justify-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |_| {
                                                let inv = inv_copy.clone();
                                                spawn(async move {
                                                    match crate::platform::clipboard::copy_to_clipboard(&inv).await {
                                                        Ok(()) => status.set(Some("Invoice copied to clipboard".to_string())),
                                                        Err(e) => error.set(Some(format!("Copy failed: {e}"))),
                                                    }
                                                });
                                            },
                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Copy BOLT11 Invoice"
                                        }
                                        {open_wallet_btn}
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(warn) = ambiguous_warning.read().as_ref() {
                    div { class: "p-3 rounded-xl bg-amber-500/12 border border-amber-500/30 text-amber-800 dark:text-amber-200 text-xs space-y-1",
                        p { class: "font-semibold flex items-center gap-1.5",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Payment status ambiguous — not auto-retrying"
                        }
                        p { "{warn}" }
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
                if let Some(s) = status.read().as_ref() {
                    div { class: "p-2.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{s}" }
                    }
                }
            }

            div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/70",
                button {
                    r#type: "button",
                    class: "px-3.5 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent text-foreground transition cursor-pointer",
                    onclick: move |_| close(),
                    "Cancel"
                }
                if has_any_supported_method
                    && active_rail.as_deref() != Some(rail_ids::EXTERNAL_QR)
                    && active_option.as_ref().is_some_and(|o| o.readiness.is_ready())
                    && ambiguous_warning.read().is_none()
                {
                    button {
                        r#type: "button",
                        disabled: *paying.read(),
                        class: "px-4 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                        onclick: handle_execute,
                        if *paying.read() {
                            "Paying…"
                        } else if amount_sats > 0 {
                            "Pay {amount_sats} sats & {op_verb}"
                        } else {
                            "Pay & {op_verb}"
                        }
                    }
                }
            }
        }
    }
}
