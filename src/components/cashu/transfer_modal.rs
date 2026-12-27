use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu::{self, TransferProgress, TRANSFER_PROGRESS};
use crate::utils::shorten_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
/// Select a valid mint from the list, optionally excluding one mint
fn select_valid_mint(current: &str, mints: &[String], exclude: Option<&str>) -> Option<String> {
    if !current.is_empty() && mints.iter().any(|m| m == current) && (exclude != Some(current)) {
        return Some(current.to_string());
    }
    mints
        .iter()
        .find(|m| exclude.is_none_or(|ex| *m != ex))
        .cloned()
}
#[component]
pub fn CashuTransferModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut amount = use_signal(String::new);
    let mints = use_memo(cashu::get_mints);
    let mut source_mint = use_signal(String::new);
    let mut target_mint = use_signal(String::new);
    let mut is_transferring = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut fee_estimate = use_signal(|| Option::<u64>::None);
    let mut transfer_result = use_signal(|| Option::<cashu::TransferResult>::None);
    let mut is_estimating = use_signal(|| false);
    let toast = consume_toast();
    // Reset stale global transfer progress on modal mount.
    use_hook(|| {
        *TRANSFER_PROGRESS.write() = None;
    });
    let progress = TRANSFER_PROGRESS.read().clone();
    use_effect(move || {
        let current_mints = mints();
        let source = source_mint.read().clone();
        let target = target_mint.read().clone();

        // Single validation path using the helper
        if let Some(new_source) = select_valid_mint(&source, &current_mints, None) {
            if new_source != source {
                source_mint.set(new_source.clone());
            }
            if let Some(new_target) = select_valid_mint(&target, &current_mints, Some(&new_source))
                && new_target != target {
                    target_mint.set(new_target);
                }
        }
    });
    let source_balance = cashu::get_mint_spendable_balance(&source_mint.read().clone());
    let on_estimate_fees = move |_| {
        if *is_estimating.read() || *is_transferring.read() {
            return;
        }
        let amount_str = amount.read().clone();
        let source = source_mint.read().clone();
        let target = target_mint.read().clone();
        let amount_sats = match amount_str.parse::<u64>() {
            Ok(a) if a > 0 => a,
            _ => {
                fee_estimate.set(None);
                return;
            }
        };
        if source.is_empty() || target.is_empty() || source == target {
            fee_estimate.set(None);
            return;
        }
        is_estimating.set(true);
        error_message.set(None);
        spawn(async move {
            match cashu::estimate_transfer_fees(source, target, amount_sats).await {
                Ok((fee, _)) => {
                    fee_estimate.set(Some(fee));
                    is_estimating.set(false);
                }
                Err(e) => {
                    error_message.set(Some(format!("Fee estimation failed: {}", e)));
                    fee_estimate.set(None);
                    is_estimating.set(false);
                }
            }
        });
    };
    let on_transfer = move |_| {
        if *is_transferring.read() {
            return;
        }
        let amount_str = amount.read().clone();
        let source = source_mint.read().clone();
        let target = target_mint.read().clone();
        let amount_sats = match amount_str.parse::<u64>() {
            Ok(a) if a > 0 => a,
            _ => {
                error_message.set(Some("Please enter a valid amount".to_string()));
                return;
            }
        };
        if source.is_empty() {
            error_message.set(Some("Please select a source mint".to_string()));
            return;
        }
        if target.is_empty() {
            error_message.set(Some("Please select a target mint".to_string()));
            return;
        }
        if source == target {
            error_message.set(Some(
                "Source and target mints must be different".to_string(),
            ));
            return;
        }
        let balance = cashu::get_mint_spendable_balance(&source);
        let fee = fee_estimate.read().unwrap_or(0);
        let required = amount_sats.saturating_add(fee);
        if balance < required {
            error_message.set(Some(format!(
                "Insufficient balance. Have: {} sats, need: {} sats (incl. ~{} fee)",
                balance, required, fee,
            )));
            return;
        }
        is_transferring.set(true);
        error_message.set(None);
        transfer_result.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_transfer_between_mints", async move {
            let outcome = cashu::transfer_between_mints(source, target, amount_sats).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(result) => {
                    let received = result.amount_received;
                    let mounted = transfer_result.try_write().map(|mut w| *w = Some(result)).is_ok();
                    if let Ok(mut w) = is_transferring.try_write() {
                        *w = false;
                    }
                    if let Ok(mut w) = amount.try_write() {
                        *w = String::new();
                    }
                    if let Ok(mut w) = fee_estimate.try_write() {
                        *w = None;
                    }
                    if !mounted {
                        toast_api.success(
                            format!("Transfer complete ({received} sats received)"),
                            ToastOptions::new().duration(Duration::from_secs(4)),
                        );
                    }
                }
                Err(e) => {
                    let mounted = error_message.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                    if let Ok(mut w) = is_transferring.try_write() {
                        *w = false;
                    }
                    if !mounted {
                        toast_api.error(
                            format!("Transfer failed: {e}"),
                            ToastOptions::new().duration(Duration::from_secs(5)),
                        );
                    }
                }
            }
        });
    };
    let on_swap_mints = move |_| {
        let source = source_mint.read().clone();
        let target = target_mint.read().clone();
        source_mint.set(target);
        target_mint.set(source);
        fee_estimate.set(None);
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: Some(EventHandler::new(move |_| {
                if !*is_transferring.read() {
                on_close.call(());
                }
            })),
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-xl font-bold", "Transfer Between Mints" }
                if !*is_transferring.read() {
                    button {
                        class: "text-2xl text-muted-foreground hover:text-foreground transition",
                        onclick: move |_| on_close.call(()),
                        "×"
                    }
                }
            }
            div { class: "p-6 space-y-4",
                if mints().len() >= 2 {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "From Mint" }
                        select {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                            value: source_mint.read().clone(),
                            onchange: move |evt| {
                                source_mint.set(evt.value());
                                fee_estimate.set(None);
                            },
                            for mint_url in mints().iter() {
                                option { value: mint_url.clone(),
                                    "{shorten_url(mint_url, 30)} ({cashu::get_mint_spendable_balance(mint_url)} sats)"
                                }
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Balance: {source_balance} sats"
                        }
                    }
                    div { class: "flex justify-center",
                        button {
                            class: "p-2 text-muted-foreground hover:text-foreground transition rounded-full hover:bg-muted",
                            onclick: on_swap_mints,
                            title: "Swap source and target",
                            svg {
                                "aria-hidden": "true",
                                xmlns: "http://www.w3.org/2000/svg",
                                class: "w-6 h-6",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    d: "M7 16V4m0 0L3 8m4-4l4 4m6 0v12m0 0l4-4m-4 4l-4-4",
                                }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-semibold mb-2", "To Mint" }
                        select {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                            value: target_mint.read().clone(),
                            onchange: move |evt| {
                                target_mint.set(evt.value());
                                fee_estimate.set(None);
                            },
                            for mint_url in mints().iter() {
                                if *mint_url != *source_mint.read() {
                                    option { value: mint_url.clone(),
                                        "{shorten_url(mint_url, 30)} ({cashu::get_mint_spendable_balance(mint_url)} sats)"
                                    }
                                }
                            }
                        }
                    }
                } else {
                    div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-4",
                        p { class: "text-sm text-amber-700 dark:text-amber-300",
                            "You need at least 2 mints to transfer between them. Add another mint first."
                        }
                    }
                }
                if mints().len() >= 2 {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Amount (sats)" }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-4 py-3 bg-background border border-border rounded-lg text-lg",
                                r#type: "number",
                                placeholder: "0",
                                min: "1",
                                value: amount.read().clone(),
                                oninput: move |evt| {
                                    amount.set(evt.value());
                                    fee_estimate.set(None);
                                },
                            }
                            button {
                                class: "px-4 py-3 bg-muted hover:bg-muted/80 rounded-lg text-sm font-medium transition",
                                disabled: *is_estimating.read() || *is_transferring.read(),
                                onclick: on_estimate_fees,
                                if *is_estimating.read() {
                                    "..."
                                } else {
                                    "Est. Fee"
                                }
                            }
                        }
                    }
                    if let Some(fee) = *fee_estimate.read() {
                        div { class: "bg-blue-500/10 border border-blue-500/25 rounded-xl p-3",
                            p { class: "text-sm text-blue-600 dark:text-blue-400 font-medium",
                                "Estimated fee: {fee} sats"
                            }
                            if let Ok(amt) = amount.read().parse::<u64>() {
                                p { class: "text-xs text-muted-foreground mt-1",
                                    "Total cost: {amt.saturating_add(fee)} sats"
                                }
                            }
                        }
                    }
                }
                if *is_transferring.read() {
                    div { class: "bg-muted rounded-lg p-4",
                        p { class: "text-sm font-medium text-center",
                            match &progress {
                                Some(TransferProgress::CreatingMintQuote) => "Creating invoice at target mint...",
                                Some(TransferProgress::CreatingMeltQuote) => {
                                    "Creating payment quote at source..."
                                }
                                Some(TransferProgress::QuotesReady { .. }) => {
                                    "Quotes ready, preparing transfer..."
                                }
                                Some(TransferProgress::Melting) => "Paying Lightning invoice...",
                                Some(TransferProgress::WaitingForPayment) => {
                                    "Waiting for payment confirmation..."
                                }
                                Some(TransferProgress::Minting) => "Minting tokens at target...",
                                Some(TransferProgress::Completed { .. }) => "Transfer complete!",
                                Some(TransferProgress::Failed { .. }) => "Transfer failed",
                                None => "Processing...",
                            }
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm text-destructive",
                                    "{msg}"
                                }
                            }
                        }
                    }
                }
                if let Some(result) = transfer_result.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                            div { class: "flex-1",
                                p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                    "Transfer complete!"
                                }
                                div { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-2 space-y-1",
                                    p { "Sent: {result.amount_sent} sats" }
                                    p { "Received: {result.amount_received} sats" }
                                    p { "Fees: {result.fees_paid} sats" }
                                }
                            }
                        }
                    }
                }
            }
            if mints().len() >= 2 {
                div { class: "px-6 py-4 border-t border-border flex gap-3",
                    button {
                        class: "flex-1 px-4 py-3 bg-muted hover:bg-muted/80 rounded-lg font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                        disabled: *is_transferring.read(),
                        onclick: move |_| {
                            if !*is_transferring.read() {
                                on_close.call(());
                            }
                        },
                        "Cancel"
                    }
                    button {
                        class: "flex-1 px-4 py-3 bg-primary text-primary-foreground rounded-lg font-medium transition hover:opacity-90 disabled:opacity-50",
                        disabled: *is_transferring.read() || amount.read().is_empty(),
                        onclick: on_transfer,
                        if *is_transferring.read() {
                            "Transferring..."
                        } else {
                            "Transfer"
                        }
                    }
                }
            } else {
                div { class: "px-6 py-4 border-t border-border",
                    button {
                        class: "w-full px-4 py-3 bg-muted hover:bg-muted/80 rounded-lg font-medium transition",
                        onclick: move |_| on_close.call(()),
                        "Close"
                    }
                }
            }
        }
    }
}
