use crate::components::icons::{AlertTriangleIcon, ShieldIcon, WalletIcon};
use crate::components::modal::DialogTitle;
use crate::components::mostro::receive_invoice_picker::ReceiveInvoicePicker;
use crate::components::Modal;
use crate::routes::Route;
use crate::services::btc_price;
use crate::stores::mostro::{self, MostroNodeConfig, TakeRequest};
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{FiatAmount, OrderType, P2POrder};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[component]
pub fn TakeMostroButton(order: P2POrder) -> Element {
    let taking = use_signal(|| false);
    let mut show_review_modal = use_signal(|| false);
    let mut pending_daemon_switch: Signal<Option<MostroNodeConfig>> = use_signal(|| None);

    let is_sell = order.order_type == OrderType::Sell;
    let maintenance_mode = crate::stores::mostro::MOSTRO_NODE_INFO
        .read()
        .as_ref()
        .is_some_and(|i| i.maintenance_mode);
    let owns_order = crate::stores::mostro::find_by_order_id(&order.order_id)
        .is_some_and(|t| t.role == crate::stores::mostro::TradeRole::Maker)
        || crate::stores::mostro::creation_ledger::entries_for_order(&order.order_id)
            .iter()
            .any(|e| e.role == crate::stores::mostro::TradeRole::Maker);
    let restore_busy = crate::stores::mostro::is_restore_in_progress();
    let disabled = owns_order || *taking.read() || restore_busy || maintenance_mode;

    // Taker-perspective CTA: taking a Sell order means WE are buying BTC;
    // taking a Buy order means WE are selling BTC.
    let cta_label = if *taking.read() {
        "Taking…"
    } else if is_sell {
        "Buy BTC"
    } else {
        "Sell BTC"
    };
    let cta_class = if *taking.read() {
        "px-3.5 py-1.5 text-xs font-semibold rounded-xl bg-muted text-muted-foreground cursor-wait"
    } else if disabled {
        "px-3.5 py-1.5 text-xs font-semibold rounded-xl bg-muted text-muted-foreground opacity-60 cursor-not-allowed"
    } else if is_sell {
        "px-3.5 py-1.5 text-xs font-semibold rounded-xl bg-emerald-600 text-white hover:bg-emerald-700 transition cursor-pointer"
    } else {
        "px-3.5 py-1.5 text-xs font-semibold rounded-xl bg-amber-600 text-white hover:bg-amber-700 transition cursor-pointer"
    };
    let tooltip = if owns_order {
        "You can't take your own order"
    } else if maintenance_mode {
        "Daemon is currently in maintenance mode"
    } else if restore_busy {
        "Session restore in progress — please wait"
    } else if is_sell {
        "Buy BTC from this seller via Mostro escrow"
    } else {
        "Sell BTC to this buyer via Mostro escrow"
    };

    rsx! {
        button {
            r#type: "button",
            class: "{cta_class}",
            title: "{tooltip}",
            disabled: disabled,
            onclick: move |e| {
                e.prevent_default();
                e.stop_propagation();
                if disabled {
                    return;
                }
                match mostro::check_source_tag_daemon_switch(&order) {
                    Ok(Some(new_cfg)) => {
                        pending_daemon_switch.set(Some(new_cfg));
                    }
                    Ok(None) | Err(_) => {
                        show_review_modal.set(true);
                    }
                }
            },
            "{cta_label}"
        }
        if *show_review_modal.read() {
            PreTakeReviewModal {
                order: order.clone(),
                taking,
                on_close: move |_| show_review_modal.set(false),
            }
        }
        if let Some(new_cfg) = (*pending_daemon_switch.read()).clone() {
            DaemonSwitchModal {
                new_cfg,
                on_cancel: move |_| pending_daemon_switch.set(None),
                on_switched: move |_| {
                    pending_daemon_switch.set(None);
                    show_review_modal.set(true);
                },
            }
        }
    }
}

/// Confirmation modal when an order's `source` tag names a different daemon.
#[component]
fn DaemonSwitchModal(
    new_cfg: MostroNodeConfig,
    on_cancel: EventHandler<()>,
    on_switched: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut switching = use_signal(|| false);
    let active_count = crate::stores::mostro::active_trades_for_daemon().len();
    let new_pubkey = new_cfg.pubkey.clone();
    let short_pk: String = if new_pubkey.len() > 16 {
        format!(
            "{}…{}",
            &new_pubkey[..8],
            &new_pubkey[new_pubkey.len() - 8..]
        )
    } else {
        new_pubkey.clone()
    };

    rsx! {
        Modal {
            open,
            dismissible: true,
            on_close: Some(EventHandler::new(move |_| {
                if !*switching.read() {
                    on_cancel.call(());
                }
            })),
            class: "p-6 w-full max-w-md space-y-4".to_string(),
            DialogTitle { class: "text-base font-bold", "Switch Mostro Daemon?" }
            p { class: "text-xs text-muted-foreground leading-relaxed",
                "This order belongs to a different Mostro escrow daemon. Switching changes which daemon handles your future trades."
            }
            if active_count > 0 {
                div { class: "p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "You have {active_count} active trade(s) on your current daemon. Complete or cancel them before switching so you don't miss updates."
                    }
                }
            }
            div { class: "p-3 bg-muted/50 border border-border rounded-xl text-xs space-y-1",
                p {
                    span { class: "text-muted-foreground", "Daemon: " }
                    code { class: "font-mono", "{short_pk}" }
                }
                p {
                    span { class: "text-muted-foreground", "Relays: " }
                    span { class: "font-mono break-all", {new_cfg.relays.join(", ")} }
                }
            }
            div { class: "flex gap-2 pt-1",
                button {
                    r#type: "button",
                    class: "flex-1 px-3 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:bg-accent transition cursor-pointer",
                    disabled: *switching.read(),
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                    disabled: *switching.read() || active_count > 0,
                    onclick: {
                        let new_cfg = new_cfg.clone();
                        move |_| {
                            let new_cfg = new_cfg.clone();
                            switching.set(true);
                            spawn(async move {
                                match mostro::discovery::switch_active_daemon(
                                    new_cfg, None, false,
                                )
                                .await
                                {
                                    Ok(()) => {
                                        switching.set(false);
                                        on_switched.call(());
                                    }
                                    Err(e) => {
                                        switching.set(false);
                                        let toast = consume_toast();
                                        toast.error(
                                            "Failed to switch daemon".to_string(),
                                            ToastOptions::new()
                                                .description(e)
                                                .duration(Duration::from_secs(5)),
                                        );
                                    }
                                }
                            });
                        }
                    },
                    if *switching.read() { "Switching…" } else { "Switch & Continue" }
                }
            }
        }
    }
}

/// Unified Pre-Take Review Modal with directional summary, range quick-picks,
/// shared `ReceiveInvoicePicker`, upfront payer-declaration notice, and bond disclosures.
#[component]
fn PreTakeReviewModal(
    order: P2POrder,
    taking: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let is_sell = order.order_type == OrderType::Sell;
    let range_bounds = match &order.fiat_amount {
        FiatAmount::Range { min, max } => Some((*min, *max)),
        FiatAmount::Fixed(_) => None,
    };
    let mut range_input = use_signal(|| {
        range_bounds
            .map(|(min, _)| format!("{min:.0}"))
            .unwrap_or_default()
    });
    let invoice_input = use_signal(|| {
        if is_sell {
            crate::stores::ui::p2p_settings::default_ln_address().unwrap_or_default()
        } else {
            String::new()
        }
    });
    let mut invoice_err = use_signal(|| None::<String>);

    let selected_fiat: Option<f64> = match &order.fiat_amount {
        FiatAmount::Fixed(amt) => Some(*amt),
        FiatAmount::Range { min, max } => range_input
            .read()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|&v| v >= *min && v <= *max),
    };

    let estimated_sats: Option<u64> = if order.amount_sats > 0 && range_bounds.is_none() {
        Some(order.amount_sats)
    } else if let (Some(fiat), Some(rate)) =
        (selected_fiat, btc_price::get_btc_price(&order.currency))
    {
        let premium = order.premium.unwrap_or(0.0);
        let raw = (fiat / rate) * 100_000_000.0 * (1.0 - premium / 100.0);
        if raw.is_finite() && raw > 0.0 {
            Some(raw.round() as u64)
        } else {
            None
        }
    } else {
        None
    };

    let node_cfg = mostro::MOSTRO_NODE_CONFIG.read().clone();
    let fee_rate = node_cfg.as_ref().and_then(|c| c.fee);
    let split_fee_sats = match (estimated_sats, fee_rate) {
        (Some(sats), Some(rate)) if sats > 0 && rate > 0.0 => {
            Some(((sats as f64) * rate / 2.0).round() as u64)
        }
        _ => None,
    };
    let net_buyer_sats = match (estimated_sats, split_fee_sats) {
        (Some(sats), Some(fee)) => Some(sats.saturating_sub(fee)),
        (Some(sats), None) => Some(sats),
        _ => None,
    };
    let requires_payer_declaration = is_sell
        && !nostrblue_mostro::scruple::is_scruple_currency(&order.currency)
        && node_cfg
            .as_ref()
            .and_then(|c| c.payer_declaration_required)
            == Some(true);

    let warnings = mostro::validate_against_node_limits(
        &order.currency,
        estimated_sats.map(|s| s.min(i64::MAX as u64) as i64),
        None,
        "taker",
    );

    let title = if is_sell {
        "Review Order — Buy BTC"
    } else {
        "Review Order — Sell BTC"
    };

    let can_submit = selected_fiat.is_some() && !*taking.read();
    let is_fixed_sats_order = order.amount_sats > 0 && range_bounds.is_none();
    let is_cashu_order = order.layer == crate::utils::nip69::Layer::Cashu
        || node_cfg.as_ref().is_some_and(|c| c.is_cashu_escrow());

    let mut submit_take = {
        let order = order.clone();
        let node_cfg_for_val = node_cfg.clone();
        move |include_invoice: bool| {
            let fiat_override = if range_bounds.is_some() {
                selected_fiat
            } else {
                None
            };
            let inv = if is_sell && !is_cashu_order && include_invoice {
                let raw = invoice_input.read().trim().to_string();
                if raw.is_empty() {
                    None
                } else {
                    let now_secs = crate::platform::timestamp::now_secs();
                    let (nets, fee, exp_win, min_sats) = node_cfg_for_val
                        .as_ref()
                        .map(|n| {
                            (
                                n.lnd_networks.clone(),
                                n.fee,
                                n.invoice_expiration_window,
                                n.min_order_amount,
                            )
                        })
                        .unwrap_or_default();
                    let expected_for_val = if is_fixed_sats_order {
                        Some(order.amount_sats)
                    } else {
                        None
                    };
                    if let Err(e) = mostro::flow::validate_invoice_for_node_full(
                        &raw,
                        expected_for_val,
                        fee,
                        &nets,
                        exp_win,
                        min_sats,
                        now_secs,
                    ) {
                        invoice_err.set(Some(e));
                        return;
                    }
                    Some(raw)
                }
            } else {
                None
            };
            on_close.call(());
            do_take(&order, fiat_override, inv, taking);
        }
    };

    let fiat_summary = match selected_fiat {
        Some(f) => format!("{f:.2} {}", order.currency),
        None => order.fiat_amount.display(&order.currency),
    };
    let sats_summary = match estimated_sats {
        Some(s) if order.amount_sats > 0 && range_bounds.is_none() => format_sats_with_unit(s),
        Some(s) => format!("~{}", format_sats_with_unit(s)),
        None => "Market rate".to_string(),
    };
    let premium_label = order
        .premium
        .map(|p| if p >= 0.0 { format!("+{p:.1}%") } else { format!("{p:.1}%") })
        .unwrap_or_else(|| "0.0%".to_string());

    rsx! {
        Modal {
            open,
            dismissible: true,
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            class: "p-5 w-full max-w-md space-y-4".to_string(),
            DialogTitle { class: "text-base font-bold", "{title}" }

            // Directional Summary Card
            div { class: "rounded-2xl border border-border bg-muted/40 p-3.5 space-y-2 text-xs",
                div { class: "flex justify-between",
                    span { class: "text-muted-foreground",
                        if is_sell { "You Pay" } else { "You Receive" }
                    }
                    span { class: "font-semibold font-mono tabular-nums text-foreground", "{fiat_summary}" }
                }
                div { class: "flex justify-between",
                    span { class: "text-muted-foreground",
                        if is_sell { "You Receive (BTC)" } else { "You Lock in Escrow" }
                    }
                    span { class: "font-semibold font-mono tabular-nums text-foreground", "{sats_summary}" }
                }
                div { class: "flex justify-between",
                    span { class: "text-muted-foreground", "Premium" }
                    span { class: "font-mono tabular-nums", "{premium_label}" }
                }
                if let Some(rate) = fee_rate {
                    div { class: "flex justify-between",
                        span { class: "text-muted-foreground", "Mostro split fee" }
                        span { class: "font-mono tabular-nums",
                            if let Some(f) = split_fee_sats {
                                "{f} sats ({rate * 50.0:.2}%)"
                            } else {
                                "{rate * 50.0:.2}%"
                            }
                        }
                    }
                }
                if !order.payment_methods.is_empty() {
                    div { class: "flex justify-between gap-2 pt-1.5 border-t border-border/60",
                        span { class: "text-muted-foreground shrink-0", "Payment" }
                        span { class: "text-right text-foreground font-medium", {order.payment_methods.join(", ")} }
                    }
                }
            }

            // Range amount selector with quick-pick chips
            if let Some((min, max)) = range_bounds {
                {
                    let mid = ((min + max) / 2.0).round();
                    rsx! {
                        div { class: "space-y-2",
                            div { class: "flex items-center justify-between text-xs",
                                label { class: "font-medium", "Choose Amount ({order.currency})" }
                                div { class: "flex items-center gap-1",
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer",
                                        onclick: move |_| range_input.set(format!("{min:.0}")),
                                        "Min"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer",
                                        onclick: move |_| range_input.set(format!("{mid:.0}")),
                                        "50%"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer",
                                        onclick: move |_| range_input.set(format!("{max:.0}")),
                                        "Max"
                                    }
                                }
                            }
                            input {
                                class: "w-full px-3 py-2 border border-border rounded-xl bg-background text-sm font-mono tabular-nums",
                                r#type: "number",
                                min: "{min}",
                                max: "{max}",
                                step: "1",
                                value: "{range_input}",
                                oninput: move |e| range_input.set(e.value()),
                            }
                            input {
                                class: "w-full accent-primary",
                                r#type: "range",
                                min: "{min}",
                                max: "{max}",
                                step: "1",
                                value: "{range_input}",
                                oninput: move |e| range_input.set(e.value()),
                            }
                            if selected_fiat.is_none() {
                                p { class: "text-xs text-destructive",
                                    "Enter an amount between {min:.0} and {max:.0} {order.currency}."
                                }
                            }
                        }
                    }
                }
            }

            // Shared ReceiveInvoicePicker for Lightning Sell takes (buying BTC)
            if is_sell && !is_cashu_order {
                ReceiveInvoicePicker {
                    value: invoice_input,
                    expected_sats: net_buyer_sats,
                    is_fixed_sats: is_fixed_sats_order,
                    label: "Payout Invoice or Lightning Address (optional)".to_string(),
                    helper_text: Some(if is_fixed_sats_order {
                        "Leave blank to provide your invoice after the seller locks escrow.".to_string()
                    } else {
                        "Market-priced order: use a Lightning Address (recommended) or leave blank to submit your exact invoice after the live quote locks.".to_string()
                    }),
                    error: invoice_err.read().clone(),
                    on_change: move |_| invoice_err.set(None),
                }
            } else if is_sell && is_cashu_order {
                div { class: "p-3 rounded-xl border border-purple-500/30 bg-purple-500/10 text-xs text-purple-700 dark:text-purple-300 flex items-start gap-2",
                    WalletIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "Cashu 2-of-3 Escrow order: no Lightning invoice is needed — BTC settles via NUT-11 Cashu ecash."
                    }
                }
            }

            if requires_payer_declaration {
                div { class: "p-3 rounded-xl border border-blue-500/30 bg-blue-500/10 text-xs text-blue-700 dark:text-blue-300 flex items-start gap-2",
                    ShieldIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "This daemon requires a hashed Payer Account declaration before you mark fiat as sent (anti-triangulation protection — plaintext stays private)."
                    }
                }
            }

            if !warnings.is_empty() {
                div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 space-y-1.5",
                    for (idx, w) in warnings.iter().enumerate() {
                        p { key: "{idx}", class: "text-xs text-amber-700 dark:text-amber-300", "{w}" }
                    }
                }
            }

            div { class: "flex gap-2 pt-2 border-t border-border",
                button {
                    r#type: "button",
                    class: "px-3.5 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
                if is_sell && !is_cashu_order && !invoice_input.read().trim().is_empty() {
                    button {
                        r#type: "button",
                        class: "px-3 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer disabled:opacity-50",
                        disabled: !can_submit,
                        onclick: {
                            let mut submit = submit_take.clone();
                            move |_| submit(false)
                        },
                        "Provide Later"
                    }
                }
                button {
                    r#type: "button",
                    class: if is_sell {
                        "flex-1 px-4 py-2 bg-emerald-600 text-white rounded-xl text-sm font-semibold hover:bg-emerald-700 transition cursor-pointer disabled:opacity-50"
                    } else {
                        "flex-1 px-4 py-2 bg-amber-600 text-white rounded-xl text-sm font-semibold hover:bg-amber-700 transition cursor-pointer disabled:opacity-50"
                    },
                    disabled: !can_submit,
                    onclick: move |_| submit_take(true),
                    if is_sell { "Confirm Buy BTC" } else { "Confirm Sell BTC" }
                }
            }
        }
    }
}

fn do_take(
    order: &P2POrder,
    fiat_amount_override: Option<f64>,
    buyer_invoice: Option<String>,
    mut taking: Signal<bool>,
) {
    taking.set(true);
    let toast = consume_toast();
    let order_clone = order.clone();
    spawn(async move {
        let req = TakeRequest {
            order: order_clone,
            buyer_invoice: buyer_invoice.filter(|s| !s.trim().is_empty()),
            fiat_amount_override,
            pow: 0,
        };
        match mostro::take_order(req).await {
            Ok(result) => {
                toast.info(
                    "Trade initiated".to_string(),
                    ToastOptions::new()
                        .description(format!("Sent {} to Mostro daemon", result.sent_action))
                        .duration(Duration::from_secs(3)),
                );
                let _ = navigator().push(Route::MostroTradeDetail {
                    order_id: result.order_id,
                });
            }
            Err(err) => {
                toast.error(
                    "Failed to take order".to_string(),
                    ToastOptions::new()
                        .description(err.clone())
                        .duration(Duration::from_secs(6)),
                );
                log::error!("Mostro take_order failed: {err}");
            }
        }
        taking.set(false);
    });
}
