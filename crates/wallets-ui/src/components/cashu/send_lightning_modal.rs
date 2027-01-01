use crate::components::cashu::unit_input::CashuUnitPills;
use crate::components::wallet_shared::{
    is_lnurl_or_lightning_address, resolve_lnurl_or_lud16_invoice,
};
use crate::hooks::use_selected_mint;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu::{
    self, calculate_mpp_split, create_bolt12_melt_quote_unit, create_melt_quote_unit,
    create_mpp_melt_quotes, execute_mpp_melt, get_balances_per_mint, get_mints, melt_tokens,
    mint_supports_mpp, preview_melt_fees, ws as cashu_ws, MeltFeePreview, MeltProgress,
    MeltQuoteInfo, MppQuoteInfo, MELT_PROGRESS,
};
use crate::stores::cashu_cdk_bridge::WALLET_BALANCES;
use crate::utils::shorten_url;
use crate::utils::validation::{classify_bolt12_amount, parse_payment_request, Bolt12Amount};
use dioxus::prelude::*;
use dioxus::core::use_drop;
use futures::future::join_all;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, format_cashu_amount_short, normalize_cashu_unit,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
/// Payment mode for Lightning send
#[derive(Clone, Debug, PartialEq)]
enum PaymentMode {
    /// Single mint payment (default)
    Single,
    /// Multi-path payment across multiple mints (NUT-15)
    Mpp,
}
#[component]
pub fn CashuSendLightningModal(on_close: EventHandler<()>, #[props(default)] initial_invoice: Option<String>) -> Element {
    let open = use_signal(|| true);
    let mut invoice = use_signal(|| initial_invoice.unwrap_or_default());
    let mints = get_mints();
    let mut selected_mint = use_selected_mint();
    let mut selected_unit = use_signal(|| "sat".to_string());
    let mut is_creating_quote = use_signal(|| false);
    let mut is_paying = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut quote_info = use_signal(|| Option::<MeltQuoteInfo>::None);
    let mut quote_is_bolt12 = use_signal(|| false);
    let mut payment_result = use_signal(|| Option::<(bool, Option<String>, u64, String)>::None);
    let mut melt_status = use_signal(|| Option::<String>::None);
    let mut ambiguous_locked = use_signal(|| false);
    let mut ambiguous_reason = use_signal(|| Option::<String>::None);
    let is_mounted = use_hook(|| Rc::new(Cell::new(true)));
    let is_mounted_cleanup = is_mounted.clone();
    use_drop(move || {
        is_mounted_cleanup.set(false);
    });
    let mut payment_mode = use_signal(|| PaymentMode::Single);
    let mut mpp_quote = use_signal(|| Option::<MppQuoteInfo>::None);
    let mut mpp_allocations = use_signal(Vec::<(String, u64)>::new);
    let mut mint_balances = use_signal(Vec::<(String, u64)>::new);
    let mut mpp_mint_balances = use_signal(Vec::<(String, u64)>::new);
    let mut fee_preview = use_signal(|| Option::<MeltFeePreview>::None);
    // Amount (sats) for amountless BOLT12 offers (NUT-25) or Lightning Address / LNURL targets.
    let mut bolt12_amount_sats = use_signal(String::new);
    let is_lnurl_target = use_memo(move || is_lnurl_or_lightning_address(&invoice.read()));
    // Amount classification of the pasted `lno1…` offer (NUT-25). cdk
    // prefers an explicit amountless override over the offer's own amount,
    // so fixed-amount offers must never send one — the input below only
    // appears for genuinely amountless (or fiat-denominated) offers.
    let bolt12_amount = use_memo(move || {
        let input = invoice.read().trim().to_string();
        let offer = match parse_payment_request(&input) {
            Some(crate::utils::validation::PaymentRequestInput::Bolt12Offer(offer)) => offer,
            _ => return None,
        };
        match classify_bolt12_amount(&offer) {
            Bolt12Amount::Fixed(msat) => Some((msat, true)),
            Bolt12Amount::Amountless => Some((0, false)),
            // Non-offer (or not-yet-decodable) input: no offer UI at all;
            // parse_payment_request rejects invalid offers at continue time.
            Bolt12Amount::Undecodable => None,
        }
    });
    // Extract BOLT11 invoice amount (in sats) when available so MPP auto-split
    // and per-mint allocation controls know the target amount.
    let bolt11_amount_sats = use_memo(move || {
        let input = invoice.read().trim().to_string();
        match parse_payment_request(&input) {
            Some(crate::utils::validation::PaymentRequestInput::Bolt11(inv)) => {
                crate::utils::bolt11::validate_invoice(
                    &inv,
                    crate::utils::bolt11::InvoiceExpectation::default(),
                )
                .ok()
                .and_then(|parsed| parsed.amount_milli_satoshis())
                .map(|msat| msat / 1000)
                .filter(|&sats| sats > 0)
            }
            _ => None,
        }
    });
    let toast = consume_toast();
    let melt_progress = MELT_PROGRESS.read().clone();
    use_effect(move || {
        spawn(async move {
            if let Ok(balances) = get_balances_per_mint().await {
                let all_balances: Vec<_> = balances
                    .iter()
                    .map(|b| (b.mint_url.clone(), b.balance))
                    .collect();
                mint_balances.set(all_balances.clone());
                let mpp_futures: Vec<_> = all_balances
                    .iter()
                    .map(|(mint_url, balance)| {
                        let url = mint_url.clone();
                        let bal = *balance;
                        async move {
                            if mint_supports_mpp(&url).await {
                                Some((url, bal))
                            } else {
                                None
                            }
                        }
                    })
                    .collect();
                let results = join_all(mpp_futures).await;
                let mpp_balances: Vec<_> = results.into_iter().flatten().collect();
                mpp_mint_balances.set(mpp_balances);
            }
        });
    });
    // Warm NUT-05 melt capabilities for the active mint in the background.
    use_effect(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() || cashu::peek_mint_capabilities(&mint).is_some() {
            return;
        }
        spawn(async move {
            let _ = cashu::get_mint_info(&mint).await;
        });
    });
    let selected_mint_unit_balances = use_memo(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() {
            Vec::new()
        } else {
            cashu::get_mint_balances_by_unit(&mint)
        }
    });
    let meltable_units = use_memo(move || {
        let mint = selected_mint.read().clone();
        if mint.is_empty() {
            vec!["sat".to_string()]
        } else {
            cashu::get_mint_meltable_units(&mint)
        }
    });
    use_effect(move || {
        let units = meltable_units.read().clone();
        let current = normalize_cashu_unit(&selected_unit.peek());
        if !units.iter().any(|u| normalize_cashu_unit(u) == current) {
            let funded = selected_mint_unit_balances.read();
            let next = if units.iter().any(|u| u == "sat")
                && funded.iter().any(|(u, b)| u == "sat" && *b > 0)
            {
                "sat".to_string()
            } else {
                funded
                    .iter()
                    .find(|(u, b)| *b > 0 && units.iter().any(|mu| mu == u))
                    .map(|(u, _)| u.clone())
                    .or_else(|| units.first().cloned())
                    .unwrap_or_else(|| "sat".to_string())
            };
            selected_unit.set(next);
        }
    });
    let selected_mint_balance = use_memo(move || {
        let mint = selected_mint.read().clone();
        let unit = selected_unit.read().clone();
        if mint.is_empty() {
            return 0;
        }
        let live = cashu::get_mint_unit_spendable_balance(&mint, &unit);
        if live > 0 || normalize_cashu_unit(&unit) != "sat" {
            live
        } else {
            mint_balances
                .read()
                .iter()
                .find(|(url, _)| *url == mint)
                .map(|(_, b)| *b)
                .unwrap_or(0)
        }
    });
    let on_create_quote = move |_| {
        if *ambiguous_locked.peek() {
            return;
        }
        let invoice_str = invoice.peek().trim().to_string();
        let mint = selected_mint.peek().clone();
        let unit = selected_unit.peek().clone();
        let mode = payment_mode.peek().clone();
        if invoice_str.is_empty() {
            error_message.set(Some(
                "Please enter a lightning invoice, offer, Lightning Address, or LNURL".to_string(),
            ));
            return;
        }
        // Accepts BOLT11 invoices, BOLT12 offers (lno1…, NUT-25), BIP-321
        // bitcoin: URIs carrying a lightning= parameter, and Lightning Address / LNURL.
        let lnurl_amount_opt: Option<u64> = if parse_payment_request(&invoice_str).is_none()
            && is_lnurl_or_lightning_address(&invoice_str)
        {
            match bolt12_amount_sats.peek().trim().parse::<u64>() {
                Ok(sats) if sats > 0 => Some(sats),
                _ => {
                    error_message.set(Some(
                        "Enter a positive amount in sats for this Lightning Address or LNURL."
                            .to_string(),
                    ));
                    return;
                }
            }
        } else {
            None
        };
        let payment_request_opt = parse_payment_request(&invoice_str);
        if payment_request_opt.is_none() && lnurl_amount_opt.is_none() {
            error_message.set(Some(
                "Invalid payment request — expected lnbc…, lno1…, user@domain, lnurl1…, or bitcoin:…?lightning=…"
                    .to_string(),
            ));
            return;
        }
        // Snapshot the offer's amount shape before spawning: fixed-amount
        // BOLT12 offers must never receive an amountless_msat override —
        // cdk prefers the override over the offer's own amount.
        let offer_is_fixed_amount = matches!(*bolt12_amount.peek(), Some((_, true)));
        let amountless_input_str = bolt12_amount_sats.peek().trim().to_string();
        is_creating_quote.set(true);
        error_message.set(None);
        payment_result.set(None);
        match mode {
            PaymentMode::Single => {
                if mint.is_empty() {
                    error_message.set(Some("Please select a mint".to_string()));
                    is_creating_quote.set(false);
                    return;
                }
                spawn(async move {
                    let payment_request = match payment_request_opt {
                        Some(r) => r,
                        None => {
                            let sats = lnurl_amount_opt.unwrap_or(0);
                            match resolve_lnurl_or_lud16_invoice(&invoice_str, sats).await {
                                Ok(bolt11) => {
                                    crate::utils::validation::PaymentRequestInput::Bolt11(bolt11)
                                }
                                Err(e) => {
                                    error_message.set(Some(e));
                                    is_creating_quote.set(false);
                                    return;
                                }
                            }
                        }
                    };
                    let is_bolt12_quote = matches!(
                        payment_request,
                        crate::utils::validation::PaymentRequestInput::Bolt12Offer(_)
                    );
                    let quote_result = match payment_request {
                        crate::utils::validation::PaymentRequestInput::Bolt11(inv) => {
                            create_melt_quote_unit(mint, &unit, inv).await
                        }
                        crate::utils::validation::PaymentRequestInput::Bolt12Offer(offer) => {
                            // Fixed-amount offers: pass None — cdk would pay
                            // the override INSTEAD of the offer's own amount.
                            // Amountless offers: an explicit msat is required.
                            let amountless = if offer_is_fixed_amount {
                                None
                            } else {
                                match amountless_input_str.parse::<u64>() {
                                    Ok(sats) if sats > 0 => {
                                        Some(sats.saturating_mul(1000))
                                    }
                                    _ => {
                                        // Amountless (or fiat-denominated)
                                        // offers carry no payable amount —
                                        // refuse rather than send nothing.
                                        error_message.set(Some(
                                            "amount required for amountless offers".to_string(),
                                        ));
                                        is_creating_quote.set(false);
                                        return;
                                    }
                                }
                            };
                            create_bolt12_melt_quote_unit(mint, &unit, offer, amountless).await
                        }
                    };
                    match quote_result {
                        Ok(q) => {
                            let preview_mint = q.mint_url.clone();
                            let preview_quote_id = q.quote_id.clone();
                            quote_is_bolt12.set(is_bolt12_quote || q.is_bolt12());
                            quote_info.set(Some(q));
                            mpp_quote.set(None);
                            is_creating_quote.set(false);
                            fee_preview.set(None);
                            spawn(async move {
                                match preview_melt_fees(preview_mint, preview_quote_id).await {
                                    Ok(fp) => fee_preview.set(Some(fp)),
                                    Err(e) => log::debug!("Fee preview failed (non-critical): {}", e),
                                }
                            });
                        }
                        Err(e) => {
                            error_message.set(Some(format!("Failed to create quote: {}", e)));
                            is_creating_quote.set(false);
                        }
                    }
                });
            }
            PaymentMode::Mpp => {
                // NUT-15 MPP splits a BOLT11 invoice across mints; BOLT12
                // offers route through the single-mint flow.
                if matches!(
                    payment_request_opt,
                    Some(crate::utils::validation::PaymentRequestInput::Bolt12Offer(_))
                ) {
                    error_message.set(Some(
                        "Multi-path payments need a BOLT11 invoice (lno1 offers are single-mint)"
                            .to_string(),
                    ));
                    is_creating_quote.set(false);
                    return;
                }
                let existing_allocations: Vec<(String, u64)> = mpp_allocations
                    .peek()
                    .iter()
                    .filter(|(_, amt)| *amt > 0)
                    .cloned()
                    .collect();
                let mpp_mints: Vec<String> = mpp_mint_balances
                    .peek()
                    .iter()
                    .map(|(url, _)| url.clone())
                    .collect();
                let invoice_sats = (*bolt11_amount_sats.peek()).or(lnurl_amount_opt);
                spawn(async move {
                    let mpp_invoice = match payment_request_opt {
                        Some(crate::utils::validation::PaymentRequestInput::Bolt11(inv)) => inv,
                        None => {
                            let sats = lnurl_amount_opt.unwrap_or(0);
                            match resolve_lnurl_or_lud16_invoice(&invoice_str, sats).await {
                                Ok(inv) => inv,
                                Err(e) => {
                                    error_message.set(Some(e));
                                    is_creating_quote.set(false);
                                    return;
                                }
                            }
                        }
                        _ => {
                            error_message.set(Some(
                                "Multi-path payments need a BOLT11 invoice (lno1 offers are single-mint)"
                                    .to_string(),
                            ));
                            is_creating_quote.set(false);
                            return;
                        }
                    };
                    let allocations = if !existing_allocations.is_empty() {
                        existing_allocations
                    } else if let Some(target_sats) = invoice_sats {
                        let include = if mpp_mints.is_empty() {
                            None
                        } else {
                            Some(mpp_mints)
                        };
                        match calculate_mpp_split(target_sats, include).await {
                            Ok(auto_alloc) => {
                                mpp_allocations.set(auto_alloc.clone());
                                auto_alloc
                            }
                            Err(e) => {
                                error_message.set(Some(format!("Cannot split payment: {}", e)));
                                is_creating_quote.set(false);
                                return;
                            }
                        }
                    } else {
                        error_message.set(Some(
                            "Enter per-mint amounts or use a BOLT11 invoice with an amount for MPP"
                                .to_string(),
                        ));
                        is_creating_quote.set(false);
                        return;
                    };
                    match create_mpp_melt_quotes(mpp_invoice, allocations).await {
                        Ok(q) => {
                            mpp_quote.set(Some(q));
                            quote_info.set(None);
                            is_creating_quote.set(false);
                        }
                        Err(e) => {
                            error_message.set(Some(format!("Failed to create MPP quotes: {}", e)));
                            is_creating_quote.set(false);
                        }
                    }
                });
            }
        }
    };
    let on_pay = {
        let is_mounted = is_mounted.clone();
        move |_| {
        if pay_action_disabled(*is_paying.peek(), *ambiguous_locked.peek()) {
            return;
        }
        let mode = payment_mode.read().clone();
        match mode {
            PaymentMode::Single => {
                if let Some(q) = quote_info.read().as_ref() {
                    let quote_id = q.quote_id.clone();
                    let mint = q.mint_url.clone();
                    let quote_unit = normalize_cashu_unit(&q.unit);
                    let sub_kind = subscription_kind_for_melt_quote(q, *quote_is_bolt12.peek());
                    is_paying.set(true);
                    error_message.set(None);
                    let mint_for_ws = mint.clone();
                    let quote_id_for_ws = quote_id.clone();
                    let is_mounted_ws = is_mounted.clone();
                    let is_mounted_pay = is_mounted.clone();
                    melt_status.set(Some("Connecting...".to_string()));
                    spawn(async move {
                        if let Ok(mut rx) = cashu_ws::subscribe_to_quote(
                            mint_for_ws,
                            quote_id_for_ws,
                            sub_kind,
                        )
                        .await
                        {
                            if !is_mounted_ws.get() {
                                return;
                            }
                            melt_status.set(Some("Processing payment...".to_string()));
                            while let Some(status) = rx.recv().await {
                                if !is_mounted_ws.get() {
                                    break;
                                }
                                match status {
                                    cashu_ws::QuoteStatus::Pending => {
                                        melt_status.set(Some("Payment pending...".to_string()));
                                    }
                                    cashu_ws::QuoteStatus::Paid => {
                                        melt_status.set(Some("Payment confirmed!".to_string()));
                                        break;
                                    }
                                    cashu_ws::QuoteStatus::Expired => {
                                        melt_status.set(Some("Quote expired".to_string()));
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        } else if is_mounted_ws.get() {
                            melt_status.set(Some("Processing...".to_string()));
                        }
                    });
                    let session_gen = crate::stores::auth_store::session_generation();
                    let toast_api = toast;
                    spawn_forever_catch_unwind("cashu_melt_tokens", async move {
                        let outcome = melt_tokens(mint, quote_id).await;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                        *MELT_PROGRESS.write() = None;
                        match outcome {
                            Ok(crate::stores::cashu::MeltExecutionOutcome::Paid {
                                preimage,
                                fee_paid,
                            }) => {
                                let was_mounted = payment_result
                                    .try_write()
                                    .map(|mut w| {
                                        *w = Some((true, preimage, fee_paid, quote_unit.clone()))
                                    })
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if was_mounted {
                                    crate::platform::timer::sleep_ms(3000).await;
                                    if is_mounted_pay.get() {
                                        on_close.call(());
                                    }
                                } else {
                                    toast_api.success(
                                        format!(
                                            "Lightning payment paid (fee: {})",
                                            format_cashu_amount(fee_paid, &quote_unit)
                                        ),
                                        ToastOptions::new().duration(Duration::from_secs(4)),
                                    );
                                }
                            }
                            Ok(crate::stores::cashu::MeltExecutionOutcome::Pending {
                                fee_reserve,
                                ..
                            }) => {
                                let was_mounted = payment_result
                                    .try_write()
                                    .map(|mut w| {
                                        *w = Some((false, None, fee_reserve, quote_unit.clone()))
                                    })
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                let msg = "Payment pending at mint — do not retry; wallet recovery will track confirmation.".to_string();
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = Some(msg.clone());
                                }
                                if !was_mounted {
                                    toast_api.info(
                                        msg,
                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                    );
                                }
                            }
                            Ok(crate::stores::cashu::MeltExecutionOutcome::Ambiguous {
                                reason,
                                ..
                            }) => {
                                let msg = format!(
                                    "Payment status uncertain (do not retry until recovery finishes): {}",
                                    reason
                                );
                                let was_mounted = ambiguous_locked
                                    .try_write()
                                    .map(|mut w| *w = true)
                                    .is_ok();
                                if let Ok(mut w) = ambiguous_reason.try_write() {
                                    *w = Some(msg.clone());
                                }
                                if let Ok(mut w) = error_message.try_write() {
                                    *w = None;
                                }
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if !was_mounted {
                                    toast_api.warning(
                                        msg,
                                        ToastOptions::new().duration(Duration::from_secs(6)),
                                    );
                                }
                            }
                            Ok(crate::stores::cashu::MeltExecutionOutcome::Failed { reason }) => {
                                let msg = format!("Payment failed: {}", reason);
                                let was_mounted = error_message
                                    .try_write()
                                    .map(|mut w| *w = Some(msg.clone()))
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if !was_mounted {
                                    toast_api.error(
                                        msg,
                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                    );
                                }
                            }
                            Err(e) => {
                                let msg = format!("Payment failed: {}", e);
                                let was_mounted = error_message
                                    .try_write()
                                    .map(|mut w| *w = Some(msg.clone()))
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if !was_mounted {
                                    toast_api.error(
                                        msg,
                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                    );
                                }
                            }
                        }
                    });
                }
            }
            PaymentMode::Mpp => {
                if let Some(q) = mpp_quote.read().as_ref() {
                    let contributions = q.contributions.clone();
                    let mpp_unit = normalize_cashu_unit(&q.unit);
                    is_paying.set(true);
                    error_message.set(None);
                    melt_status.set(Some("Processing MPP payment...".to_string()));
                    let session_gen = crate::stores::auth_store::session_generation();
                    let toast_api = toast;
                    let is_mounted_mpp = is_mounted.clone();
                    spawn_forever_catch_unwind("cashu_execute_mpp_melt", async move {
                        let outcome = execute_mpp_melt(contributions).await;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                        *MELT_PROGRESS.write() = None;
                        match outcome {
                            Ok(result) => {
                                let paid = result.paid;
                                let fee = result.total_fee_paid;
                                let was_mounted = payment_result
                                    .try_write()
                                    .map(|mut w| {
                                        *w = Some((
                                            result.paid,
                                            result.preimage,
                                            result.total_fee_paid,
                                            mpp_unit.clone(),
                                        ))
                                    })
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if paid {
                                    if was_mounted {
                                        crate::platform::timer::sleep_ms(3000).await;
                                        if is_mounted_mpp.get() {
                                            on_close.call(());
                                        }
                                    } else {
                                        toast_api.success(
                                            format!(
                                                "MPP Lightning payment paid (fee: {})",
                                                format_cashu_amount(fee, &mpp_unit)
                                            ),
                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = format!("MPP payment failed: {}", e);
                                let was_mounted = error_message
                                    .try_write()
                                    .map(|mut w| *w = Some(msg.clone()))
                                    .is_ok();
                                if let Ok(mut w) = is_paying.try_write() {
                                    *w = false;
                                }
                                if let Ok(mut w) = melt_status.try_write() {
                                    *w = None;
                                }
                                if !was_mounted {
                                    toast_api.error(
                                        msg,
                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                    );
                                }
                            }
                        }
                    });
                }
            }
        }
    }
    };
    let mut on_auto_split = move |amount: u64| {
        let mpp_mints: Vec<String> = mpp_mint_balances
            .read()
            .iter()
            .map(|(url, _)| url.clone())
            .collect();
        error_message.set(None);
        spawn(async move {
            let include_mints = if mpp_mints.is_empty() {
                None
            } else {
                Some(mpp_mints)
            };
            match calculate_mpp_split(amount, include_mints).await {
                Ok(allocations) => {
                    mpp_allocations.set(allocations);
                }
                Err(e) => {
                    error_message.set(Some(format!("Cannot split payment: {}", e)));
                }
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: move |_| {
                on_close.call(());
            },
            div { class: "px-6 py-4 border-b border-border flex items-center justify-between",
                DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                    crate::components::icons::ZapIcon { class: "w-5 h-5 text-amber-500".to_string() }
                    "Send Lightning"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-4",
                if let Some((paid, preimage, fee, fee_unit)) = payment_result.read().as_ref() {
                    if *paid {
                        div { class: "bg-emerald-500/10 border border-emerald-500/30 rounded-xl p-4 space-y-2",
                            div { class: "flex items-start gap-3",
                                crate::components::icons::CheckCircleIcon { class: "w-5 h-5 text-emerald-500 shrink-0 mt-0.5".to_string() }
                                div {
                                    p { class: "text-sm font-semibold text-emerald-700 dark:text-emerald-300",
                                        if *payment_mode.read() == PaymentMode::Mpp {
                                            "MPP Payment successful!"
                                        } else {
                                            "Payment successful!"
                                        }
                                    }
                                    if let Some(pre) = preimage {
                                        p { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-1 font-mono break-all",
                                            "Preimage: {pre}"
                                        }
                                    }
                                    p { class: "text-xs text-emerald-700/80 dark:text-emerald-300/80 mt-1 font-mono tabular-nums",
                                        "Fee paid: {format_cashu_amount(*fee, fee_unit)}"
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-4 space-y-2",
                            div { class: "flex items-start gap-3",
                                crate::components::icons::ClockIcon { class: "w-5 h-5 text-amber-500 shrink-0 mt-0.5".to_string() }
                                div {
                                    p { class: "text-sm font-semibold text-amber-700 dark:text-amber-300",
                                        "Payment pending or unpaid"
                                    }
                                }
                            }
                        }
                    }
                }
                if *ambiguous_locked.read() {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-4 text-xs text-amber-700 dark:text-amber-300 space-y-2",
                        div { class: "flex items-center gap-2 font-semibold text-sm",
                            crate::components::icons::AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            "Payment Status Unconfirmed — Retry Locked"
                        }
                        if let Some(ref msg) = *ambiguous_reason.read() {
                            p { "{msg}" }
                        }
                        p { class: "text-amber-700/90 dark:text-amber-300/90",
                            "Close this modal and inspect your Cashu wallet pending quotes / recovery status before attempting another payment."
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-4",
                        div { class: "flex items-start gap-3",
                            crate::components::icons::AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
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
                        let q_unit = normalize_cashu_unit(&q.unit);
                        let inv_sats = (*bolt11_amount_sats.read()).or_else(|| {
                            match *bolt12_amount.read() {
                                Some((msat, true)) if msat >= 1000 => Some(msat / 1000),
                                Some((_, false)) => bolt12_amount_sats.read().trim().parse::<u64>().ok().filter(|&s| s > 0),
                                _ => None,
                            }
                        });
                        rsx! {
                            div { class: "bg-accent/50 rounded-lg p-4 space-y-2",
                                h4 { class: "text-sm font-semibold mb-2", "Payment Details" }
                                if q_unit != "sat" {
                                    div { class: "rounded-lg border border-amber-500/30 bg-amber-500/10 p-2.5 text-xs space-y-0.5 mb-2",
                                        p { class: "font-semibold text-amber-700 dark:text-amber-300",
                                            "Cross-Currency Lightning FX Quote"
                                        }
                                        if let Some(sats) = inv_sats {
                                            p { class: "text-muted-foreground font-mono tabular-nums",
                                                "Lightning Invoice: {format_sats_exact(sats)}"
                                            }
                                        }
                                    }
                                }
                                div { class: "space-y-2 text-sm",
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground",
                                            if q_unit != "sat" { "Mint Quote:" } else { "Amount:" }
                                        }
                                        span { class: "font-mono font-semibold tabular-nums",
                                            "{format_cashu_amount(q.amount, &q_unit)}"
                                        }
                                    }
                                    if let Some(fp) = fee_preview.read().as_ref() {
                                        if fp.fee_reserve > 0 {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Lightning fee reserve:" }
                                                span { class: "font-mono tabular-nums",
                                                    "{format_cashu_amount(fp.fee_reserve, &q_unit)}"
                                                }
                                            }
                                        }
                                        if fp.swap_fee > 0 {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Swap fee:" }
                                                span { class: "font-mono tabular-nums",
                                                    "{format_cashu_amount(fp.swap_fee, &q_unit)}"
                                                }
                                            }
                                        }
                                        if fp.input_fee > 0 {
                                            div { class: "flex justify-between",
                                                span { class: "text-muted-foreground", "Mint input fee:" }
                                                span { class: "font-mono tabular-nums",
                                                    "{format_cashu_amount(fp.input_fee, &q_unit)}"
                                                }
                                            }
                                        }
                                        div { class: "flex justify-between",
                                            span { class: "text-muted-foreground", "Max total fee:" }
                                            span { class: "font-mono tabular-nums",
                                                if fp.total_max_fee > 0 {
                                                    "{format_cashu_amount(fp.total_max_fee, &q_unit)}"
                                                } else {
                                                    "{format_cashu_amount(0, &q_unit)} (free)"
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "flex justify-between",
                                            span { class: "text-muted-foreground", "Fee reserve:" }
                                            span { class: "font-mono tabular-nums",
                                                "{format_cashu_amount(q.fee_reserve, &q_unit)}"
                                            }
                                        }
                                    }
                                    div { class: "flex justify-between border-t border-border pt-2",
                                        span { class: "font-semibold", "Max total:" }
                                        span { class: "font-mono font-semibold tabular-nums",
                                            if let Some(fp) = fee_preview.read().as_ref() {
                                                "{format_cashu_amount(fp.total_deducted, &q_unit)}"
                                            } else {
                                                "{format_cashu_amount(q.amount.saturating_add(q.fee_reserve), &q_unit)}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(q) = mpp_quote.read().as_ref() {
                    {
                        let mpp_u = normalize_cashu_unit(&q.unit);
                        rsx! {
                            div { class: "bg-accent/50 rounded-lg p-4 space-y-2",
                                h4 { class: "text-sm font-semibold mb-2", "MPP Payment Details (NUT-15)" }
                                div { class: "space-y-2 text-sm",
                                    for contrib in &q.contributions {
                                        div { class: "flex justify-between text-xs",
                                            span { class: "text-muted-foreground truncate max-w-[150px]",
                                                "{shorten_url(&contrib.mint_url, 30)}"
                                            }
                                            span { class: "font-mono tabular-nums",
                                                "{format_cashu_amount(contrib.amount, &contrib.unit)} + {format_cashu_amount(contrib.fee_reserve, &contrib.unit)}"
                                            }
                                        }
                                    }
                                    div { class: "flex justify-between border-t border-border pt-2",
                                        span { class: "text-muted-foreground", "Total amount:" }
                                        span { class: "font-mono font-semibold tabular-nums", "{format_cashu_amount(q.total_amount, &mpp_u)}" }
                                    }
                                    div { class: "flex justify-between",
                                        span { class: "text-muted-foreground", "Total fees:" }
                                        span { class: "font-mono tabular-nums", "{format_cashu_amount(q.total_fee_reserve, &mpp_u)}" }
                                    }
                                    div { class: "flex justify-between border-t border-border pt-2",
                                        span { class: "font-semibold", "Grand Total:" }
                                        span { class: "font-mono font-semibold tabular-nums",
                                            "{format_cashu_amount(q.total_amount.saturating_add(q.total_fee_reserve), &mpp_u)}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if *is_creating_quote.read() {
                    div { class: "bg-blue-500/10 border border-blue-500/25 rounded-xl p-4",
                        div { class: "flex items-center justify-center text-sm text-blue-600 dark:text-blue-400",
                            if *payment_mode.read() == PaymentMode::Mpp {
                                "Creating MPP quotes…"
                            } else {
                                "Creating quote…"
                            }
                        }
                    }
                }
                if *is_paying.read() {
                    div { class: "bg-blue-500/10 border border-blue-500/25 rounded-xl p-4",
                        h4 { class: "text-sm font-semibold mb-3 text-blue-600 dark:text-blue-400",
                            "Payment Progress"
                        }
                        div { class: "space-y-2",
                            ProgressStep {
                                label: "Preparing payment",
                                is_active: matches!(melt_progress, Some(MeltProgress::PreparingPayment)),
                                is_complete: matches!(
                                    melt_progress,
                                    Some(MeltProgress::PayingInvoice)
                                    | Some(MeltProgress::WaitingForConfirmation)
                                    | Some(MeltProgress::Completed { .. })
                                ),
                            }
                            ProgressStep {
                                label: "Sending to Lightning Network",
                                is_active: matches!(melt_progress, Some(MeltProgress::PayingInvoice)),
                                is_complete: matches!(
                                    melt_progress,
                                    Some(MeltProgress::WaitingForConfirmation) | Some(MeltProgress::Completed { .. })
                                ),
                            }
                            ProgressStep {
                                label: "Waiting for confirmation",
                                is_active: matches!(melt_progress, Some(MeltProgress::WaitingForConfirmation)),
                                is_complete: matches!(melt_progress, Some(MeltProgress::Completed { .. })),
                            }
                        }
                        div { class: "flex items-center justify-center text-sm text-blue-700 dark:text-blue-300 mt-4",
                            if let Some(status) = melt_status.read().as_ref() {
                                span { class: "animate-pulse", "{status}" }
                            } else {
                                span { "Processing..." }
                            }
                        }
                    }
                }
                if quote_info.read().is_none() && mpp_quote.read().is_none()
                    && payment_result.read().is_none()
                {
                    div {
                        label { class: "block text-sm font-semibold mb-2", "Lightning Invoice, Offer, or Address" }
                        textarea {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg font-mono text-sm min-h-[100px]",
                            placeholder: "lnbc… / lno1… / user@domain / lnurl1… / bitcoin:…?lightning=…",
                            value: invoice.read().clone(),
                            oninput: move |evt| invoice.set(evt.value()),
                        }
                        if *is_lnurl_target.read() {
                            div { class: "mt-2",
                                label { class: "block text-xs font-semibold mb-1 text-muted-foreground",
                                    "Amount (sats) — required for Lightning Address / LNURL"
                                }
                                input {
                                    class: "w-full px-4 py-2 bg-background border border-border rounded-lg text-sm",
                                    r#type: "number",
                                    min: "1",
                                    placeholder: "e.g. 1000",
                                    value: bolt12_amount_sats.read().clone(),
                                    oninput: move |evt| bolt12_amount_sats.set(evt.value()),
                                }
                            }
                        }
                        // BOLT12 offers (NUT-25): fixed-amount offers show
                        // their amount (no input — cdk pays the offer's
                        // own amount); amountless offers require one.
                        if let Some((msat, fixed)) = *bolt12_amount.read() {
                            if fixed {
                                div { class: "mt-2 text-xs text-muted-foreground",
                                    if msat % 1000 == 0 {
                                        "Fixed offer amount: {msat / 1000} sats"
                                    } else {
                                        "Fixed offer amount: {msat} msat"
                                    }
                                }
                            } else {
                                div { class: "mt-2",
                                    label { class: "block text-xs font-semibold mb-1 text-muted-foreground",
                                        "Amount (sats) — required for amountless offers"
                                    }
                                    input {
                                        class: "w-full px-4 py-2 bg-background border border-border rounded-lg text-sm",
                                        r#type: "number",
                                        min: "1",
                                        placeholder: "e.g. 1000",
                                        value: bolt12_amount_sats.read().clone(),
                                        oninput: move |evt| bolt12_amount_sats.set(evt.value()),
                                    }
                                }
                            }
                        }
                    }
                    if mints.len() > 1 {
                        div { class: "flex items-center gap-3 p-3 bg-accent/30 rounded-lg",
                            input {
                                r#type: "checkbox",
                                id: "mpp-mode",
                                class: "w-4 h-4 rounded border-border",
                                checked: *payment_mode.read() == PaymentMode::Mpp,
                                onchange: move |evt| {
                                    let is_mpp = evt.checked();
                                    payment_mode.set(if is_mpp { PaymentMode::Mpp } else { PaymentMode::Single });
                                    if is_mpp {
                                        mpp_allocations.set(Vec::new());
                                    }
                                },
                            }
                            div { class: "flex-1",
                                label {
                                    r#for: "mpp-mode",
                                    class: "text-sm font-medium cursor-pointer",
                                    "Multi-path payment (NUT-15)"
                                }
                                p { class: "text-xs text-muted-foreground mt-1",
                                    "Split payment across multiple mints"
                                }
                            }
                        }
                    }
                    if *payment_mode.read() == PaymentMode::Single && !mints.is_empty() {
                        div { class: "space-y-3",
                            div {
                                label { class: "block text-sm font-semibold mb-2", "Pay from Mint" }
                                select {
                                    class: "w-full px-4 py-3 bg-background border border-border rounded-lg",
                                    value: selected_mint.read().clone(),
                                    onchange: move |evt| selected_mint.set(evt.value()),
                                    {
                                        let mint_balances_snapshot = mint_balances.read();
                                        rsx! {
                                            for mint_url in mints.iter() {
                                                {
                                                    let summary = format_mint_dropdown_summary(
                                                        mint_url,
                                                        &mint_balances_snapshot,
                                                    );
                                                    rsx! {
                                                        option { value: mint_url.clone(),
                                                            "{shorten_url(mint_url, 28)} ({summary})"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground mt-1 font-mono tabular-nums",
                                    "Selected mint balance: {format_cashu_amount(selected_mint_balance(), &selected_unit.read())}"
                                }
                            }
                            CashuUnitPills {
                                units: meltable_units.read().clone(),
                                selected: selected_unit,
                                balances: selected_mint_unit_balances.read().clone(),
                                label: Some("Pay Using Currency Unit".to_string()),
                                disabled: *is_creating_quote.read(),
                            }
                        }
                    }
                    if *payment_mode.read() == PaymentMode::Mpp {
                        div { class: "space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "block text-sm font-semibold", "MPP-Supported Mints" }
                                if let Some(inv_sats) = *bolt11_amount_sats.read() {
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 text-xs font-medium rounded-lg border border-blue-500/40 bg-blue-500/10 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 transition cursor-pointer",
                                        onclick: move |_| on_auto_split(inv_sats),
                                        "Auto-Split ({inv_sats} sats)"
                                    }
                                }
                            }
                            if mpp_mint_balances.read().is_empty() {
                                div { class: "bg-amber-500/10 border border-amber-500/30 rounded-xl p-3",
                                    p { class: "text-sm text-amber-700 dark:text-amber-300",
                                        "No mints support MPP (NUT-15). Add a mint that supports multi-path payments to use this feature."
                                    }
                                }
                            } else {
                                {
                                    let mpp_balances = mpp_mint_balances.read().clone();
                                    let current_allocs = mpp_allocations.read().clone();
                                    let total_mpp: u64 = mpp_balances
                                        .iter()
                                        .map(|(_, b)| *b)
                                        .fold(0u64, |acc, v| acc.saturating_add(v));
                                    let allocated_total: u64 = current_allocs
                                        .iter()
                                        .map(|(_, amt)| *amt)
                                        .fold(0u64, |acc, v| acc.saturating_add(v));
                                    let target_sats = *bolt11_amount_sats.read();

                                    rsx! {
                                        div { class: "bg-background border border-border rounded-lg p-3 space-y-2",
                                            for (mint_url , balance) in mpp_balances.iter() {
                                                {
                                                    let mint_key = mint_url.clone();
                                                    let mint_for_input = mint_url.clone();
                                                    let current_val = current_allocs
                                                        .iter()
                                                        .find(|(u, _)| crate::stores::cashu::mint_matches(u, mint_url))
                                                        .map(|(_, a)| *a)
                                                        .unwrap_or(0);
                                                    let val_str = if current_val > 0 {
                                                        current_val.to_string()
                                                    } else {
                                                        String::new()
                                                    };
                                                    rsx! {
                                                        div {
                                                            key: "{mint_key}",
                                                            class: "flex items-center justify-between gap-2 text-sm",
                                                            div { class: "min-w-0 flex-1",
                                                                span { class: "block text-muted-foreground truncate",
                                                                    "{shorten_url(mint_url, 28)}"
                                                                }
                                                                span { class: "text-xs font-mono text-muted-foreground",
                                                                    "Avail: {balance} sats"
                                                                }
                                                            }
                                                            input {
                                                                r#type: "number",
                                                                min: "0",
                                                                max: "{balance}",
                                                                placeholder: "0",
                                                                aria_label: "Sats from {mint_url}",
                                                                class: "w-24 px-2 py-1 text-right font-mono text-sm bg-card border border-border rounded",
                                                                value: "{val_str}",
                                                                oninput: move |evt| {
                                                                    let parsed = evt.value().trim().parse::<u64>().unwrap_or(0);
                                                                    let mut next = mpp_allocations.read().clone();
                                                                    if let Some(slot) = next
                                                                        .iter_mut()
                                                                        .find(|(u, _)| crate::stores::cashu::mint_matches(u, &mint_for_input))
                                                                    {
                                                                        slot.1 = parsed;
                                                                    } else if parsed > 0 {
                                                                        next.push((mint_for_input.clone(), parsed));
                                                                    }
                                                                    next.retain(|(_, a)| *a > 0);
                                                                    mpp_allocations.set(next);
                                                                },
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            div { class: "border-t border-border pt-2 flex justify-between text-xs text-muted-foreground",
                                                span { "Allocated:" }
                                                span { class: "font-mono",
                                                    if let Some(target) = target_sats {
                                                        "{allocated_total} / {target} sats"
                                                    } else {
                                                        "{allocated_total} sats"
                                                    }
                                                }
                                            }
                                            div { class: "flex justify-between text-sm font-semibold",
                                                span { "MPP Balance:" }
                                                span { class: "font-mono", "{total_mpp} sats" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "text-sm text-muted-foreground",
                        "Total available: "
                        span { class: "font-mono font-semibold tabular-nums",
                            if *payment_mode.read() == PaymentMode::Single {
                                "{format_cashu_amount(WALLET_BALANCES.read().available_for_unit(&selected_unit.read()), &selected_unit.read())}"
                            } else {
                                "{format_sats_exact(WALLET_BALANCES.read().available)}"
                            }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border flex gap-3",
                button {
                    class: "flex-1 px-4 py-3 bg-accent hover:bg-accent/80 rounded-lg transition",
                    onclick: move |_| {
                        quote_info.set(None);
                        mpp_quote.set(None);
                        payment_result.set(None);
                        error_message.set(None);
                        ambiguous_locked.set(false);
                        ambiguous_reason.set(None);
                        on_close.call(());
                    },
                    if payment_result.read().is_some() || *ambiguous_locked.read() {
                        "Close"
                    } else {
                        "Cancel"
                    }
                }
                if payment_result.read().is_none() {
                    if quote_info.read().is_some() || mpp_quote.read().is_some() {
                        {
                            let is_locked = *ambiguous_locked.read();
                            let paying_now = *is_paying.read();
                            let disabled = pay_action_disabled(paying_now, is_locked);
                            rsx! {
                                button {
                                    class: if disabled { "flex-1 px-4 py-3 bg-orange-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-orange-500 hover:bg-orange-600 text-white font-semibold rounded-lg transition" },
                                    disabled: disabled,
                                    onclick: on_pay,
                                    if is_locked {
                                        "Retry Locked — Inspect Status"
                                    } else if paying_now {
                                        "Paying..."
                                    } else if *payment_mode.read() == PaymentMode::Mpp {
                                        "Pay with MPP"
                                    } else {
                                        "Pay Invoice"
                                    }
                                }
                            }
                        }
                    } else {
                        button {
                            class: if *is_creating_quote.read() || invoice.read().is_empty() { "flex-1 px-4 py-3 bg-blue-500 text-white font-semibold rounded-lg transition opacity-50 cursor-not-allowed" } else { "flex-1 px-4 py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold rounded-lg transition" },
                            disabled: *is_creating_quote.read() || invoice.read().is_empty(),
                            onclick: on_create_quote,
                            if *is_creating_quote.read() {
                                "Creating Quote..."
                            } else {
                                "Continue"
                            }
                        }
                    }
                }
            }
        }
    }
}
/// Determine whether the primary Pay/Retry button must be disabled (`W1-P1-02`).
fn pay_action_disabled(is_paying: bool, ambiguous_locked: bool) -> bool {
    is_paying || ambiguous_locked
}

/// Returns `true` when a melt execution outcome MUST latch `ambiguous_locked` so
/// the user cannot accidentally trigger a duplicate payment before reconciling.
#[cfg_attr(not(test), allow(dead_code))]
fn melt_outcome_latches_ambiguous_lock(
    outcome: &crate::stores::cashu::MeltExecutionOutcome,
) -> bool {
    matches!(
        outcome,
        crate::stores::cashu::MeltExecutionOutcome::Ambiguous { .. }
    )
}

/// Select the NUT-17 WebSocket subscription kind for a melt quote (`P3-11`).
fn subscription_kind_for_melt_quote(
    quote: &MeltQuoteInfo,
    is_bolt12_hint: bool,
) -> cashu_ws::SubscriptionKind {
    if is_bolt12_hint || quote.is_bolt12() {
        cashu_ws::SubscriptionKind::Bolt12MeltQuote
    } else {
        cashu_ws::SubscriptionKind::Bolt11MeltQuote
    }
}

/// Format a compact multi-unit balance summary for a mint dropdown option.
fn format_mint_dropdown_summary(mint_url: &str, sat_fallback: &[(String, u64)]) -> String {
    let by_unit = cashu::get_mint_balances_by_unit(mint_url);
    if !by_unit.is_empty() {
        return by_unit
            .iter()
            .map(|(u, amt)| format_cashu_amount_short(*amt, u))
            .collect::<Vec<_>>()
            .join(" · ");
    }
    let sats = sat_fallback
        .iter()
        .find(|(url, _)| url == mint_url)
        .map(|(_, b)| *b)
        .unwrap_or(0);
    format_cashu_amount_short(sats, "sat")
}
/// Progress step indicator component
#[component]
fn ProgressStep(label: &'static str, is_active: bool, is_complete: bool) -> Element {
    let (icon, icon_class) = if is_complete {
        ("*", "text-green-500")
    } else if is_active {
        ("o", "text-blue-500 animate-pulse")
    } else {
        ("-", "text-muted-foreground")
    };
    let label_class = if is_active {
        "font-medium text-foreground"
    } else if is_complete {
        "text-green-700 dark:text-green-300"
    } else {
        "text-muted-foreground"
    };
    rsx! {
        div { class: "flex items-center gap-3",
            span { class: "{icon_class} text-sm", "{icon}" }
            span { class: "text-sm {label_class}", "{label}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_kind_for_melt_quote_selects_bolt12_vs_bolt11() {
        let bolt11_q = MeltQuoteInfo {
            quote_id: "q11".into(),
            invoice: "lnbc100n1p0test".into(),
            amount: 100,
            fee_reserve: 2,
            mint_url: "https://mint.example.com".into(),
            expiry: Some(1_800_000_000),
            unit: "sat".into(),
        };
        assert!(!bolt11_q.is_bolt12());
        assert_eq!(
            subscription_kind_for_melt_quote(&bolt11_q, false),
            cashu_ws::SubscriptionKind::Bolt11MeltQuote
        );

        let bolt12_q = MeltQuoteInfo {
            quote_id: "q12".into(),
            invoice: "lno1qgsqvgnwgcg35z6ee2h3yczraddm72xrfua9uve2rlrm9deu7xyfzrcgq".into(),
            amount: 100,
            fee_reserve: 2,
            mint_url: "https://mint.example.com".into(),
            expiry: Some(1_800_000_000),
            unit: "sat".into(),
        };
        assert!(bolt12_q.is_bolt12());
        assert_eq!(
            subscription_kind_for_melt_quote(&bolt12_q, false),
            cashu_ws::SubscriptionKind::Bolt12MeltQuote
        );
        // Explicit hint also routes to Bolt12MeltQuote even for non-lno1 request strings.
        assert_eq!(
            subscription_kind_for_melt_quote(&bolt11_q, true),
            cashu_ws::SubscriptionKind::Bolt12MeltQuote
        );
    }

    #[test]
    fn ambiguous_melt_outcome_latches_retry_lock_and_disables_pay_action() {
        use crate::stores::cashu::MeltExecutionOutcome;

        assert!(!pay_action_disabled(false, false));
        assert!(pay_action_disabled(true, false));
        assert!(pay_action_disabled(false, true));
        assert!(pay_action_disabled(true, true));

        let ambiguous = MeltExecutionOutcome::Ambiguous {
            quote_id: "q-amb".to_string(),
            reason: "network timeout during melt".to_string(),
        };
        assert!(melt_outcome_latches_ambiguous_lock(&ambiguous));

        let failed = MeltExecutionOutcome::Failed {
            reason: "insufficient balance".to_string(),
        };
        assert!(!melt_outcome_latches_ambiguous_lock(&failed));

        let pending = MeltExecutionOutcome::Pending {
            quote_id: "q-pend".to_string(),
            fee_reserve: 5,
        };
        assert!(!melt_outcome_latches_ambiguous_lock(&pending));

        let paid = MeltExecutionOutcome::Paid {
            preimage: Some("00".repeat(32)),
            fee_paid: 2,
        };
        assert!(!melt_outcome_latches_ambiguous_lock(&paid));
    }
}
