use crate::components::cashu::unit_input::{CashuUnitAmountInput, CashuUnitPills};
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu::{self, TransferProgress, TRANSFER_PROGRESS};
use crate::utils::shorten_url;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, format_cashu_amount_short, format_cashu_unit_label, normalize_cashu_unit,
    parse_cashu_amount_input,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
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
    let mut source_unit = use_signal(|| "sat".to_string());
    let mut target_unit = use_signal(|| "sat".to_string());
    let mut is_transferring = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut quote_preview = use_signal(|| Option::<cashu::TransferQuotePreview>::None);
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
                && new_target != target
            {
                target_mint.set(new_target);
            } else if current_mints.len() == 1 && target != new_source {
                target_mint.set(new_source);
            }
        }
    });
    // Warm mint capabilities in background when source or target changes.
    use_effect(move || {
        let src = source_mint.read().clone();
        let dst = target_mint.read().clone();
        for mint in [src, dst] {
            if !mint.is_empty() && cashu::peek_mint_capabilities(&mint).is_none() {
                spawn(async move {
                    let _ = cashu::get_mint_info(&mint).await;
                });
            }
        }
    });
    let source_unit_balances = use_memo(move || {
        let src = source_mint.read().clone();
        if src.is_empty() {
            Vec::new()
        } else {
            cashu::get_mint_balances_by_unit(&src)
        }
    });
    let source_units = use_memo(move || {
        let src = source_mint.read().clone();
        if src.is_empty() {
            vec!["sat".to_string()]
        } else {
            cashu::get_mint_meltable_units(&src)
        }
    });
    let target_units = use_memo(move || {
        let dst = target_mint.read().clone();
        if dst.is_empty() {
            vec!["sat".to_string()]
        } else {
            cashu::get_mint_mintable_bolt11_units(&dst)
        }
    });
    use_effect(move || {
        let units = source_units.read().clone();
        let current = normalize_cashu_unit(&source_unit.peek());
        if !units.iter().any(|u| normalize_cashu_unit(u) == current) {
            let funded = source_unit_balances.read();
            let next = funded
                .iter()
                .find(|(u, b)| *b > 0 && units.iter().any(|mu| mu == u))
                .map(|(u, _)| u.clone())
                .or_else(|| units.first().cloned())
                .unwrap_or_else(|| "sat".to_string());
            source_unit.set(next);
            quote_preview.set(None);
        }
    });
    use_effect(move || {
        let units = target_units.read().clone();
        let current = normalize_cashu_unit(&target_unit.peek());
        if !units.iter().any(|u| normalize_cashu_unit(u) == current) {
            let next = if units.iter().any(|u| u == "sat") {
                "sat".to_string()
            } else {
                units
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "sat".to_string())
            };
            target_unit.set(next);
            amount.set(String::new());
            quote_preview.set(None);
        }
    });
    let source_balance = cashu::get_mint_unit_spendable_balance(
        &source_mint.read().clone(),
        &source_unit.read().clone(),
    );
    let can_transfer = mints().len() >= 2
        || source_units.read().len() >= 2
        || target_units.read().len() >= 2;
    let on_estimate_fees = move |_| {
        if *is_estimating.read() || *is_transferring.read() {
            return;
        }
        let amount_str = amount.read().clone();
        let source = source_mint.read().clone();
        let target = target_mint.read().clone();
        let src_unit = normalize_cashu_unit(&source_unit.read());
        let dst_unit = normalize_cashu_unit(&target_unit.read());
        let target_amount = match parse_cashu_amount_input(&amount_str, &dst_unit) {
            Ok(a) if a > 0 => a,
            _ => {
                quote_preview.set(None);
                return;
            }
        };
        if source.is_empty() || target.is_empty() || (source == target && src_unit == dst_unit) {
            quote_preview.set(None);
            return;
        }
        is_estimating.set(true);
        error_message.set(None);
        spawn(async move {
            match cashu::estimate_transfer_fees_unit(
                source,
                &src_unit,
                target,
                &dst_unit,
                target_amount,
            )
            .await
            {
                Ok(preview) => {
                    quote_preview.set(Some(preview));
                    is_estimating.set(false);
                }
                Err(e) => {
                    error_message.set(Some(format!("Fee estimation failed: {}", e)));
                    quote_preview.set(None);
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
        let src_unit = normalize_cashu_unit(&source_unit.read());
        let dst_unit = normalize_cashu_unit(&target_unit.read());
        let target_amount = match parse_cashu_amount_input(&amount_str, &dst_unit) {
            Ok(a) if a > 0 => a,
            Ok(_) => {
                error_message.set(Some("Please enter a valid amount".to_string()));
                return;
            }
            Err(err) => {
                error_message.set(Some(err));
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
        if source == target && src_unit == dst_unit {
            error_message.set(Some(
                "Source and target mint or currency unit must be different".to_string(),
            ));
            return;
        }
        let balance = cashu::get_mint_unit_spendable_balance(&source, &src_unit);
        let preview_snap = quote_preview.read().clone();
        if src_unit == dst_unit {
            let fee = preview_snap
                .as_ref()
                .filter(|p| p.source_unit == src_unit && p.target_unit == dst_unit)
                .map(|p| p.fee_reserve)
                .unwrap_or(0);
            let required = target_amount.saturating_add(fee);
            if balance < required {
                error_message.set(Some(format!(
                    "Insufficient balance. Have: {}, need: {} (incl. ~{} fee)",
                    format_cashu_amount(balance, &src_unit),
                    format_cashu_amount(required, &src_unit),
                    format_cashu_amount(fee, &src_unit),
                )));
                return;
            }
        } else if let Some(ref qp) = preview_snap {
            let required = qp.source_amount.saturating_add(qp.fee_reserve);
            if balance < required {
                error_message.set(Some(format!(
                    "Insufficient balance. Have: {}, need: {} (incl. {} fee reserve)",
                    format_cashu_amount(balance, &src_unit),
                    format_cashu_amount(required, &src_unit),
                    format_cashu_amount(qp.fee_reserve, &src_unit),
                )));
                return;
            }
        }
        is_transferring.set(true);
        error_message.set(None);
        transfer_result.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_transfer_between_mints", async move {
            let outcome = cashu::transfer_between_mints_unit(
                source,
                &src_unit,
                target,
                &dst_unit,
                target_amount,
            )
            .await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(result) => {
                    let received_fmt =
                        format_cashu_amount(result.amount_received, &result.target_unit);
                    let mounted = transfer_result
                        .try_write()
                        .map(|mut w| *w = Some(result))
                        .is_ok();
                    if let Ok(mut w) = is_transferring.try_write() {
                        *w = false;
                    }
                    if let Ok(mut w) = amount.try_write() {
                        *w = String::new();
                    }
                    if let Ok(mut w) = quote_preview.try_write() {
                        *w = None;
                    }
                    if !mounted {
                        toast_api.success(
                            format!("Transfer complete ({received_fmt} received)"),
                            ToastOptions::new().duration(Duration::from_secs(4)),
                        );
                    }
                }
                Err(e) => {
                    let mounted = error_message
                        .try_write()
                        .map(|mut w| *w = Some(e.clone()))
                        .is_ok();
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
        let s_unit = source_unit.read().clone();
        let t_unit = target_unit.read().clone();
        source_mint.set(target);
        target_mint.set(source);
        source_unit.set(t_unit);
        target_unit.set(s_unit);
        quote_preview.set(None);
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: move |_| {
                if !*is_transferring.read() {
                on_close.call(());
                }
            },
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
            div { class: "p-6 space-y-4 overflow-y-auto scrollbar-styled",
                if can_transfer {
                    div { class: "space-y-2",
                        label { class: "block text-sm font-semibold", "From Mint" }
                        select {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                            value: source_mint.read().clone(),
                            onchange: move |evt| {
                                source_mint.set(evt.value());
                                quote_preview.set(None);
                            },
                            for mint_url in mints().iter() {
                                {
                                    let summary = format_transfer_mint_summary(mint_url);
                                    rsx! {
                                        option { value: mint_url.clone(),
                                            "{shorten_url(mint_url, 28)} ({summary})"
                                        }
                                    }
                                }
                            }
                        }
                        CashuUnitPills {
                            units: source_units.read().clone(),
                            selected: source_unit,
                            balances: source_unit_balances.read().clone(),
                            label: Some("Source Unit".to_string()),
                            disabled: *is_transferring.read(),
                            on_change: move |_| quote_preview.set(None),
                        }
                        p { class: "text-xs text-muted-foreground font-mono tabular-nums",
                            "Available: {format_cashu_amount(source_balance, &source_unit.read())}"
                        }
                    }
                    div { class: "flex justify-center",
                        button {
                            r#type: "button",
                            class: "p-2 text-muted-foreground hover:text-foreground transition rounded-full hover:bg-muted cursor-pointer",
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
                    div { class: "space-y-2",
                        label { class: "block text-sm font-semibold", "To Mint" }
                        select {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                            value: target_mint.read().clone(),
                            onchange: move |evt| {
                                target_mint.set(evt.value());
                                quote_preview.set(None);
                            },
                            for mint_url in mints().iter() {
                                if *mint_url != *source_mint.read()
                                    || normalize_cashu_unit(&source_unit.read())
                                        != normalize_cashu_unit(&target_unit.read())
                                    || source_units.read().len() >= 2
                                {
                                    {
                                        let summary = format_transfer_mint_summary(mint_url);
                                        rsx! {
                                            option { value: mint_url.clone(),
                                                "{shorten_url(mint_url, 28)} ({summary})"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        CashuUnitPills {
                            units: target_units.read().clone(),
                            selected: target_unit,
                            label: Some("Target Unit".to_string()),
                            disabled: *is_transferring.read(),
                            on_change: move |_| {
                                amount.set(String::new());
                                quote_preview.set(None);
                            },
                        }
                    }
                } else {
                    div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-4",
                        p { class: "text-sm text-amber-700 dark:text-amber-300",
                            "You need at least 2 mints (or a multi-currency mint) to transfer or convert."
                        }
                    }
                }
                if can_transfer {
                    div { class: "space-y-2",
                        div { class: "flex items-end gap-2",
                            div { class: "flex-1",
                                CashuUnitAmountInput {
                                    unit: target_unit,
                                    amount: amount,
                                    label: Some(format!(
                                        "Receive Amount ({})",
                                        format_cashu_unit_label(&target_unit.read())
                                    )),
                                    available_balance: if normalize_cashu_unit(&source_unit.read())
                                        == normalize_cashu_unit(&target_unit.read())
                                    {
                                        Some(source_balance)
                                    } else {
                                        None
                                    },
                                    disabled: *is_transferring.read(),
                                    on_input: move |_| quote_preview.set(None),
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-3 bg-muted hover:bg-muted/80 rounded-lg text-sm font-medium transition shrink-0 cursor-pointer disabled:opacity-50",
                                disabled: *is_estimating.read()
                                    || *is_transferring.read()
                                    || parse_cashu_amount_input(
                                        &amount.read(),
                                        &target_unit.read(),
                                    )
                                    .is_err(),
                                onclick: on_estimate_fees,
                                if *is_estimating.read() {
                                    "..."
                                } else {
                                    "Quote"
                                }
                            }
                        }
                    }
                    if let Some(ref qp) = *quote_preview.read() {
                        div { class: "bg-blue-500/10 border border-blue-500/25 rounded-xl p-3 space-y-1",
                            if qp.source_unit != qp.target_unit {
                                p { class: "text-sm text-blue-600 dark:text-blue-400 font-semibold font-mono tabular-nums",
                                    "You send: ~{format_cashu_amount(qp.source_amount, &qp.source_unit)} + {format_cashu_amount(qp.fee_reserve, &qp.source_unit)} reserve"
                                }
                                p { class: "text-xs text-foreground font-mono tabular-nums",
                                    "You receive: {format_cashu_amount(qp.target_amount, &qp.target_unit)}"
                                }
                                if let Some(sats) = qp.invoice_sats {
                                    p { class: "text-xs text-muted-foreground font-mono tabular-nums",
                                        "Lightning bridge: {format_sats_exact(sats)}"
                                    }
                                }
                            } else {
                                p { class: "text-sm text-blue-600 dark:text-blue-400 font-medium font-mono tabular-nums",
                                    "Estimated fee reserve: {format_cashu_amount(qp.fee_reserve, &qp.source_unit)}"
                                }
                                p { class: "text-xs text-muted-foreground font-mono tabular-nums",
                                    "Max total cost: {format_cashu_amount(qp.source_amount.saturating_add(qp.fee_reserve), &qp.source_unit)}"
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
                                div { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-2 space-y-1 font-mono tabular-nums",
                                    p { "Sent: {format_cashu_amount(result.amount_sent, &result.source_unit)}" }
                                    p { "Received: {format_cashu_amount(result.amount_received, &result.target_unit)}" }
                                    p { "Fees: {format_cashu_amount(result.fees_paid, &result.source_unit)}" }
                                }
                            }
                        }
                    }
                }
            }
            if can_transfer {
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
                    {
                        let submit_disabled = *is_transferring.read()
                            || parse_cashu_amount_input(&amount.read(), &target_unit.read())
                                .is_err()
                            || (source_mint.read().as_str() == target_mint.read().as_str()
                                && normalize_cashu_unit(&source_unit.read())
                                    == normalize_cashu_unit(&target_unit.read()));
                        rsx! {
                            button {
                                class: "flex-1 px-4 py-3 bg-primary text-primary-foreground rounded-lg font-medium transition hover:opacity-90 disabled:opacity-50",
                                disabled: submit_disabled,
                                onclick: on_transfer,
                                if *is_transferring.read() {
                                    "Transferring..."
                                } else {
                                    "Transfer"
                                }
                            }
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

fn format_transfer_mint_summary(mint_url: &str) -> String {
    let by_unit = cashu::get_mint_balances_by_unit(mint_url);
    if by_unit.is_empty() {
        return "0 sats".to_string();
    }
    by_unit
        .iter()
        .map(|(u, amt)| format_cashu_amount_short(*amt, u))
        .collect::<Vec<_>>()
        .join(" · ")
}
