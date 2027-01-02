use crate::hooks::use_selected_mint;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::stores::cashu::ws as cashu_ws;
use crate::utils::shorten_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;
use crate::components::cashu::unit_input::{CashuUnitAmountInput, CashuUnitPills};
use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, XIcon, ZapIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{Modal, QrCodeSvg};
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, normalize_cashu_unit, parse_cashu_amount_input,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;

/// Pre-mint delay for WebSocket path in milliseconds. WebSocket uses shorter delay
/// because payment confirmation is real-time. HTTP fallback loop uses 2000ms
/// (hardcoded in loop) to allow more time for mint state propagation between polls.
const WS_PRE_MINT_DELAY_MS: u32 = 1000;

/// Result of attempting to mint tokens after payment detection
enum MintResult {
    Success(u64, String),
    Cancelled,
    Error(String),
}

/// Attempt to mint tokens from a quote in a detached root-scope task so closing
/// the modal mid-mint never drops a paid mint call before NIP-60 publication.
async fn try_mint_tokens(
    mint_url: String,
    quote_id: String,
    unit_hint: Option<String>,
    delay_ms: u32,
    is_cancelled: impl Fn() -> bool,
) -> MintResult {
    crate::platform::timer::sleep_ms(delay_ms).await;

    if is_cancelled() {
        return MintResult::Cancelled;
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    let session_gen = crate::stores::auth_store::session_generation();
    spawn_forever_catch_unwind("cashu_mint_tokens_from_quote", async move {
        let outcome =
            cashu::mint_tokens_from_quote_with_unit(mint_url, quote_id, unit_hint).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        let _ = tx.send(outcome);
    });
    match rx.await {
        Ok(Ok((amount, unit))) => MintResult::Success(amount, unit),
        Ok(Err(e)) => MintResult::Error(e),
        Err(_) => MintResult::Error("Mint task interrupted".to_string()),
    }
}

/// HTTP polling fallback for mint quote status
#[allow(clippy::too_many_arguments)]
async fn poll_mint_quote_http(
    mint_url: String,
    quote_id: String,
    unit_hint: Option<String>,
    mut is_polling: Signal<bool>,
    mut quote_info: Signal<Option<cashu::MintQuoteInfo>>,
    mut error_message: Signal<Option<String>>,
    mut success_message: Signal<Option<String>>,
    mut mint_status: Signal<Option<String>>,
    on_close: EventHandler<()>,
) {
    mint_status.set(Some("Waiting for payment...".to_string()));
    let mut attempts = 0;
    let max_attempts = 300;

    loop {
        if !*is_polling.read() || quote_info.read().is_none() {
            log::info!("Polling cancelled");
            break;
        }
        if attempts >= max_attempts {
            error_message.set(Some("Invoice expired. Please try again.".to_string()));
            is_polling.set(false);
            mint_status.set(None);
            quote_info.set(None);
            break;
        }

        match cashu::check_mint_quote_status_unit(
            mint_url.clone(),
            quote_id.clone(),
            unit_hint.clone(),
        )
        .await
        {
            Ok(cashu::MintQuoteState::Paid) => {
                mint_status.set(Some("Payment detected! Minting...".to_string()));
                crate::platform::timer::sleep_ms(2000).await;

                if !*is_polling.read() || quote_info.read().is_none() {
                    break;
                }

                let (tx, rx) = tokio::sync::oneshot::channel();
                let session_gen = crate::stores::auth_store::session_generation();
                let m_mint = mint_url.clone();
                let m_qid = quote_id.clone();
                let m_unit = unit_hint.clone();
                spawn_forever_catch_unwind("cashu_mint_tokens_http_poll", async move {
                    let outcome =
                        cashu::mint_tokens_from_quote_with_unit(m_mint, m_qid, m_unit).await;
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return;
                    }
                    let _ = tx.send(outcome);
                });
                match rx.await {
                    Ok(Ok((amount, unit))) => {
                        if !*is_polling.read() || quote_info.read().is_none() {
                            break;
                        }
                        success_message.set(Some(format!(
                            "Successfully received {}!",
                            format_cashu_amount(amount, &unit)
                        )));
                        quote_info.set(None);
                        is_polling.set(false);
                        mint_status.set(None);
                        spawn(async move {
                            crate::platform::timer::sleep_ms(2000).await;
                            on_close.call(());
                        });
                    }
                    Ok(Err(e)) => {
                        error_message.set(Some(format!("Failed to mint tokens: {}", e)));
                        is_polling.set(false);
                        mint_status.set(None);
                        quote_info.set(None);
                    }
                    Err(_) => {
                        error_message.set(Some("Mint task interrupted".to_string()));
                        is_polling.set(false);
                        mint_status.set(None);
                        quote_info.set(None);
                    }
                }
                break;
            }
            Ok(cashu::MintQuoteState::Issued) => {
                // Tokens already minted - show success without minting again
                let (amount, unit) = quote_info
                    .read()
                    .as_ref()
                    .map(|q| (q.amount, q.unit.clone()))
                    .unwrap_or_else(|| (0, "sat".to_string()));
                success_message.set(Some(format!(
                    "Received {} (already issued)",
                    format_cashu_amount(amount, &unit)
                )));
                quote_info.set(None);
                is_polling.set(false);
                mint_status.set(None);
                spawn(async move {
                    crate::platform::timer::sleep_ms(2000).await;
                    on_close.call(());
                });
                break;
            }
            Ok(cashu::MintQuoteState::Unpaid) => {
                mint_status.set(Some("Waiting for payment...".to_string()));
            }
            Err(e) => {
                let e_lower = e.to_lowercase();
                if e_lower.contains("expired") || e_lower.contains("not found") {
                    error_message.set(Some("Invoice expired".to_string()));
                    is_polling.set(false);
                    mint_status.set(None);
                    quote_info.set(None);
                    break;
                }
                // Log and show transient error, then continue retrying
                log::warn!("Failed to check quote status: {}", e);
                mint_status.set(Some("Network error, retrying...".to_string()));
            }
        }

        attempts += 1;
        crate::platform::timer::sleep_ms(2000).await;
    }
}

#[component]
pub fn CashuReceiveLightningModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut amount = use_signal(String::new);
    let mints = cashu::get_mints();
    let mut selected_mint = use_selected_mint();
    let mut selected_unit = use_signal(|| "sat".to_string());
    let mut is_generating = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut quote_info = use_signal(|| Option::<cashu::MintQuoteInfo>::None);
    let mut is_polling = use_signal(|| false);
    let mut success_message = use_signal(|| Option::<String>::None);
    let mut mint_status = use_signal(|| Option::<String>::None);
    let mut copy_error = use_signal(|| Option::<String>::None);
    let toast = consume_toast();
    // Warm NUT-04 mint capabilities in background when a mint is selected.
    use_effect(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() || cashu::peek_mint_capabilities(&mint).is_some() {
            return;
        }
        spawn(async move {
            let _ = cashu::get_mint_info(&mint).await;
        });
    });
    let mintable_units = use_memo(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() {
            vec!["sat".to_string()]
        } else {
            cashu::get_mint_mintable_bolt11_units(&mint)
        }
    });
    use_effect(move || {
        let units = mintable_units.read().clone();
        let current = normalize_cashu_unit(&selected_unit.peek());
        if !units.iter().any(|u| normalize_cashu_unit(u) == current) {
            let next = if units.iter().any(|u| u == "sat") {
                "sat".to_string()
            } else {
                units
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "sat".to_string())
            };
            selected_unit.set(next);
            amount.set(String::new());
        }
    });
    use_effect(move || {
        let quote_target = quote_info
            .read()
            .as_ref()
            .map(|q| (q.quote_id.clone(), q.mint_url.clone(), q.unit.clone()));
        let polling_now = *is_polling.read();
        let has_success = success_message.read().is_some();
        if let Some((quote_id, mint_url, quote_unit)) = quote_target
            && !polling_now
            && !has_success
        {
                let unit_hint = Some(quote_unit);
                is_polling.set(true);
                mint_status.set(Some("Connecting...".to_string()));
                let is_polling_clone = is_polling;
                let quote_info_clone = quote_info;
                spawn(async move {
                    let ws_result = cashu_ws::subscribe_to_quote(
                        mint_url.clone(),
                        quote_id.clone(),
                        cashu_ws::SubscriptionKind::Bolt11MintQuote,
                    )
                    .await;
                    match ws_result {
                        Ok(mut rx) => {
                            log::info!("Using WebSocket for quote status updates");
                            mint_status.set(Some("Waiting for payment...".to_string()));
                            let timeout_secs = 600;
                            let start = universal_time::Instant::now();
                            loop {
                                if !*is_polling_clone.read() || quote_info_clone.read().is_none() {
                                    log::info!("WebSocket polling cancelled");
                                    break;
                                }
                                if start.elapsed().as_secs() > timeout_secs {
                                    error_message.set(Some(
                                        "Invoice expired. Please try again.".to_string(),
                                    ));
                                    is_polling.set(false);
                                    quote_info.set(None);
                                    break;
                                }
                                tokio::select! {
                                    status = rx.recv() => {
                                        match status {
                                            Some(cashu_ws::QuoteStatus::Paid) => {
                                                log::info!("Payment detected via WebSocket, minting tokens...");
                                                mint_status.set(Some("Payment detected! Minting...".to_string()));

                                                let is_cancelled = || {
                                                    !*is_polling_clone.read() || quote_info_clone.read().is_none()
                                                };

                                                match try_mint_tokens(
                                                    mint_url.clone(),
                                                    quote_id.clone(),
                                                    unit_hint.clone(),
                                                    WS_PRE_MINT_DELAY_MS,
                                                    is_cancelled,
                                                ).await {
                                                    MintResult::Success(amount, unit) => {
                                                        success_message.set(Some(format!(
                                                            "Successfully received {}!",
                                                            format_cashu_amount(amount, &unit)
                                                        )));
                                                        quote_info.set(None);
                                                        is_polling.set(false);
                                                        mint_status.set(None);
                                                        spawn(async move {
                                                            crate::platform::timer::sleep_ms(2000).await;
                                                            on_close.call(());
                                                        });
                                                    }
                                                    MintResult::Cancelled => {}
                                                    MintResult::Error(e) => {
                                                        error_message.set(Some(format!("Failed to mint tokens: {}", e)));
                                                        is_polling.set(false);
                                                        mint_status.set(None);
                                                        quote_info.set(None);
                                                    }
                                                }
                                                break;
                                            }

                                            Some(cashu_ws::QuoteStatus::Issued) => {
                                                // Tokens already minted - show success without minting again
                                                log::info!("Quote already issued, tokens previously minted");
                                                let (amount, unit) = quote_info_clone
                                                    .read()
                                                    .as_ref()
                                                    .map(|q| (q.amount, q.unit.clone()))
                                                    .unwrap_or_else(|| (0, "sat".to_string()));
                                                success_message.set(Some(format!(
                                                    "Received {} (already issued)",
                                                    format_cashu_amount(amount, &unit)
                                                )));
                                                quote_info.set(None);
                                                is_polling.set(false);
                                                mint_status.set(None);
                                                spawn(async move {
                                                    crate::platform::timer::sleep_ms(2000).await;
                                                    on_close.call(());
                                                });
                                                break;
                                            }

                                            Some(cashu_ws::QuoteStatus::Expired) => {
                                                error_message.set(Some("Invoice expired".to_string()));
                                                is_polling.set(false);
                                                mint_status.set(None);
                                                quote_info.set(None);
                                                break;
                                            }

                                            Some(cashu_ws::QuoteStatus::Unpaid | cashu_ws::QuoteStatus::Pending) => {}

                                            Some(cashu_ws::QuoteStatus::Unknown(_)) => {}

                                            None => {
                                                log::warn!("WebSocket channel closed, falling back to HTTP polling");
                                                poll_mint_quote_http(
                                                    mint_url.clone(),
                                                    quote_id.clone(),
                                                    unit_hint.clone(),
                                                    is_polling_clone,
                                                    quote_info_clone,
                                                    error_message,
                                                    success_message,
                                                    mint_status,
                                                    on_close,
                                                )
                                                .await;
                                                break;
                                            }
                                        }
                                    }

                                    _ = crate::platform::timer::sleep_ms(5000) => {
                                        match cashu::check_mint_quote_status_unit(
                                            mint_url.clone(),
                                            quote_id.clone(),
                                            unit_hint.clone(),
                                        )
                                        .await
                                        {
                                            Ok(cashu::MintQuoteState::Paid) => {
                                                log::info!("Payment detected via HTTP backup check, minting tokens...");
                                                mint_status.set(Some("Payment detected! Minting...".to_string()));

                                                let is_cancelled = || {
                                                    !*is_polling_clone.read() || quote_info_clone.read().is_none()
                                                };

                                                match try_mint_tokens(
                                                    mint_url.clone(),
                                                    quote_id.clone(),
                                                    unit_hint.clone(),
                                                    WS_PRE_MINT_DELAY_MS,
                                                    is_cancelled,
                                                ).await {
                                                    MintResult::Success(amount, unit) => {
                                                        success_message.set(Some(format!(
                                                            "Successfully received {}!",
                                                            format_cashu_amount(amount, &unit)
                                                        )));
                                                        quote_info.set(None);
                                                        is_polling.set(false);
                                                        mint_status.set(None);
                                                        spawn(async move {
                                                            crate::platform::timer::sleep_ms(2000).await;
                                                            on_close.call(());
                                                        });
                                                    }
                                                    MintResult::Cancelled => {}
                                                    MintResult::Error(e) => {
                                                        error_message.set(Some(format!("Failed to mint tokens: {}", e)));
                                                        is_polling.set(false);
                                                        mint_status.set(None);
                                                        quote_info.set(None);
                                                    }
                                                }
                                                break;
                                            }

                                            Ok(cashu::MintQuoteState::Issued) => {
                                                // Tokens already minted - show success without minting again
                                                log::info!("Quote already issued via HTTP backup check");
                                                let (amount, unit) = quote_info_clone
                                                    .read()
                                                    .as_ref()
                                                    .map(|q| (q.amount, q.unit.clone()))
                                                    .unwrap_or_else(|| (0, "sat".to_string()));
                                                success_message.set(Some(format!(
                                                    "Received {} (already issued)",
                                                    format_cashu_amount(amount, &unit)
                                                )));
                                                quote_info.set(None);
                                                is_polling.set(false);
                                                mint_status.set(None);
                                                spawn(async move {
                                                    crate::platform::timer::sleep_ms(2000).await;
                                                    on_close.call(());
                                                });
                                                break;
                                            }

                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("WebSocket not available ({}), using HTTP polling", e);
                            poll_mint_quote_http(
                                mint_url,
                                quote_id,
                                unit_hint,
                                is_polling_clone,
                                quote_info_clone,
                                error_message,
                                success_message,
                                mint_status,
                                on_close,
                            )
                            .await;
                        }
                    }
                });
            }
    });
    let on_generate = move |_| {
        if *is_generating.read() {
            return;
        }
        let amount_str = amount.read().clone();
        let mint = selected_mint.read().clone();
        let unit = selected_unit.read().clone();
        let amount_minor = match parse_cashu_amount_input(&amount_str, &unit) {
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
        if mint.is_empty() {
            error_message.set(Some("Please select a mint".to_string()));
            return;
        }
        is_generating.set(true);
        error_message.set(None);
        success_message.set(None);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_create_mint_quote", async move {
            let outcome = cashu::create_mint_quote_unit(mint, &unit, amount_minor, None).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(quote) => {
                    let _ = quote_info.try_write().map(|mut w| *w = Some(quote));
                    let _ = is_generating.try_write().map(|mut w| *w = false);
                }
                Err(e) => {
                    let msg = format!("Failed to create invoice: {}", e);
                    let mounted = error_message.try_write().map(|mut w| *w = Some(msg.clone())).is_ok();
                    let _ = is_generating.try_write().map(|mut w| *w = false);
                    if !mounted {
                        toast_api.error(msg, ToastOptions::new().duration(Duration::from_secs(4)));
                    }
                }
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                    ZapIcon { class: "w-5 h-5 text-amber-500".to_string() }
                    "Receive Lightning"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-4 overflow-y-auto scrollbar-styled",
                if let Some(msg) = success_message.read().as_ref() {
                    div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                            div {
                                p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                    "{msg}"
                                }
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
                if let Some(q) = quote_info.read().as_ref() {
                    {
                        let norm_q_unit = normalize_cashu_unit(&q.unit);
                        let invoice_sats = crate::utils::bolt11::validate_invoice(
                            &q.invoice,
                            crate::utils::bolt11::InvoiceExpectation::default(),
                        )
                        .ok()
                        .and_then(|parsed| parsed.amount_milli_satoshis())
                        .map(|msat| msat / 1000)
                        .filter(|&sats| sats > 0);
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "rounded-xl border border-border bg-muted/40 p-3 space-y-1 text-center",
                                    p { class: "text-xs text-muted-foreground", "Minting into wallet" }
                                    p { class: "text-lg font-bold font-mono tabular-nums text-foreground",
                                        "{format_cashu_amount(q.amount, &norm_q_unit)}"
                                    }
                                    if norm_q_unit != "sat" {
                                        if let Some(sats) = invoice_sats {
                                            p { class: "text-xs font-semibold text-amber-600 dark:text-amber-400 font-mono tabular-nums",
                                                "Lightning Invoice FX Quote: Pay {format_sats_exact(sats)}"
                                            }
                                        }
                                    }
                                }
                                div {
                                    class: "flex justify-center p-4 bg-white rounded-xl border border-border",
                                    QrCodeSvg {
                                        value: q.invoice.clone(),
                                        label: "A QR code with the invoice".to_string(),
                                        class: "w-[200px] h-[200px]".to_string(),
                                    }
                                }
                                div {
                                    label { class: "block text-xs font-semibold mb-1", "Lightning Invoice:" }
                                    div { class: "flex gap-2",
                                        textarea {
                                            id: "lightning-invoice",
                                            class: "flex-1 px-3 py-2 bg-background border border-border rounded font-mono text-xs min-h-[80px]",
                                            readonly: true,
                                            value: q.invoice.clone(),
                                            onclick: move |_| {
                                                #[cfg(feature = "web")]
                                                crate::platform::dom::select_text("lightning-invoice");
                                            },
                                        }
                                        button {
                                            class: "px-3 py-2 bg-blue-500 hover:bg-blue-600 text-white text-xs rounded transition",
                                            onclick: move |_| {
                                                if let Some(invoice_to_copy) = quote_info.read().as_ref() {
                                                    let invoice = invoice_to_copy.invoice.clone();
                                                    spawn(async move {
                                                        match crate::platform::clipboard::copy_to_clipboard(&invoice).await {
                                                            Ok(()) => copy_error.set(None),
                                                            Err(e) => copy_error.set(Some(e)),
                                                        }
                                                    });
                                                }
                                            },
                                            "Copy"
                                        }
                                    }
                                    if let Some(copy_err) = copy_error.read().as_ref() {
                                        p { class: "text-xs text-red-500", "{copy_err}" }
                                    }
                                }
                                if *is_polling.read() {
                                    div { class: "flex items-center justify-center text-sm text-muted-foreground",
                                        if let Some(status) = mint_status.read().as_ref() {
                                            span { class: "animate-pulse", "{status}" }
                                        } else {
                                            span { "Waiting for payment..." }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    if !mints.is_empty() {
                        div {
                            label { class: "block text-sm font-semibold mb-2", "Select Mint" }
                            select {
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                                value: selected_mint.read().clone(),
                                onchange: move |evt| selected_mint.set(evt.value()),
                                for mint_url in mints.iter() {
                                    option { value: mint_url.clone(), "{shorten_url(mint_url, 35)}" }
                                }
                            }
                        }
                    }
                    CashuUnitPills {
                        units: mintable_units.read().clone(),
                        selected: selected_unit,
                        label: Some("Mint Currency Unit".to_string()),
                        disabled: *is_generating.read(),
                        on_change: move |_| amount.set(String::new()),
                    }
                    CashuUnitAmountInput {
                        unit: selected_unit,
                        amount: amount,
                        placeholder: Some(if selected_unit.read().as_str() == "sat" {
                            "1000".to_string()
                        } else {
                            "5.00".to_string()
                        }),
                        disabled: *is_generating.read(),
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| {
                        quote_info.set(None);
                        is_polling.set(false);
                        error_message.set(None);
                        success_message.set(None);
                        on_close.call(());
                    },
                    if quote_info.read().is_some() {
                        "Close"
                    } else {
                        "Cancel"
                    }
                }
                if quote_info.read().is_none() {
                    {
                        let gen_disabled = *is_generating.read()
                            || parse_cashu_amount_input(&amount.read(), &selected_unit.read())
                                .is_err()
                            || selected_mint.read().is_empty();
                        rsx! {
                            button {
                                class: if gen_disabled { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                                disabled: gen_disabled,
                                onclick: on_generate,
                                if *is_generating.read() {
                                    "Generating..."
                                } else {
                                    "Generate Invoice"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
