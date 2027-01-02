use crate::components::icons::{AlertTriangleIcon, ShieldIcon, SpinnerIcon, WalletIcon};
use crate::components::modal::DialogTitle;
use crate::components::mostro::receive_invoice_picker::ReceiveInvoicePicker;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::Modal;
use crate::services::btc_price;
use crate::stores::mostro::i18n;
use crate::stores::mostro::take::{take_order_with_progress, TakeStage};
use crate::stores::mostro::{self, MostroNodeConfig, TakeRequest};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::{format_sats_with_separator, format_sats_with_unit};
use crate::utils::nip69::{FiatAmount, OrderType, P2POrder};
use dioxus::prelude::*;
use nostrblue_mostro::payment_methods::format_fiat_amount;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[component]
pub fn TakeMostroButton(order: P2POrder) -> Element {
    let taking = use_signal(|| false);
    let mut show_review_modal = use_signal(|| false);
    let mut pending_daemon_switch: Signal<Option<MostroNodeConfig>> = use_signal(|| None);

    let is_sell = order.order_type == OrderType::Sell;
    let has_signer = auth_store::is_authenticated() && *nostr_client::HAS_SIGNER.read();
    // Resolve maintenance mode against the order's OWN hosting daemon (`M4`),
    // falling back to the active daemon only if the order's daemon isn't cached.
    let hosting_daemon_pk = order
        .source
        .as_deref()
        .and_then(mostro::parse_source_tag)
        .map(|s| s.mostro_pubkey.to_hex())
        .or_else(|| {
            (!order.pubkey.trim().is_empty()).then(|| order.pubkey.trim().to_ascii_lowercase())
        });
    let maintenance_mode = hosting_daemon_pk
        .as_deref()
        .and_then(|pk_hex| {
            use crate::stores::entity_store::EntityStoreExt;
            let active = mostro::MOSTRO_NODE_CONFIG.read();
            if let Some(ref cfg) = *active
                && cfg.pubkey.eq_ignore_ascii_case(pk_hex)
            {
                return Some(cfg.maintenance_mode);
            }
            mostro::KNOWN_DAEMONS
                .resolve()
                .peek_entry(pk_hex)
                .map(|c| c.maintenance_mode)
        })
        .unwrap_or_else(|| {
            crate::stores::mostro::MOSTRO_NODE_INFO
                .read()
                .as_ref()
                .is_some_and(|i| i.maintenance_mode)
        });
    let owns_order = crate::stores::mostro::find_by_order_id(&order.order_id)
        .is_some_and(|t| t.role == crate::stores::mostro::TradeRole::Maker)
        || crate::stores::mostro::creation_ledger::entries_for_order(&order.order_id)
            .iter()
            .any(|e| e.role == crate::stores::mostro::TradeRole::Maker);
    let restore_busy = crate::stores::mostro::is_restore_in_progress();
    let disabled = !has_signer || owns_order || *taking.read() || restore_busy || maintenance_mode;

    // Taker-perspective CTA: taking a Sell order means WE are buying BTC (emerald);
    // taking a Buy order means WE are selling BTC (amber).
    let cta_label = if *taking.read() {
        i18n::tr("mostro.taking")
    } else if is_sell {
        "Buy BTC".to_string()
    } else {
        "Sell BTC".to_string()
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
    let tooltip = if !has_signer {
        "Sign in with a signer to trade"
    } else if owns_order {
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

/// Confirmation modal when an order belongs to a different Mostro daemon.
/// Allows switching even with active trades on the previous daemon via an explicit
/// `"Switch Anyway"` confirmation toggle (safe under multi-daemon monitoring).
#[component]
fn DaemonSwitchModal(
    new_cfg: MostroNodeConfig,
    on_cancel: EventHandler<()>,
    on_switched: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let toast = consume_toast();
    let mut switching = use_signal(|| false);
    let mut switch_anyway = use_signal(|| false);
    let now = crate::platform::timestamp::now_secs() as i64;
    let active_count = crate::stores::mostro::active_trades_for_daemon().len();
    let unclaimed_bonds = crate::stores::mostro::all_trades_for_daemon()
        .into_iter()
        .filter(|t| t.has_unpaid_bond_claim(now))
        .count();
    let has_blockers = active_count > 0 || unclaimed_bonds > 0;

    use_mostro_back_dismiss(
        true,
        use_callback(move |()| {
            if !*switching.peek() {
                on_cancel.call(());
            }
        }),
    );

    let short_npub = crate::utils::format::format_npub_short(&new_cfg.pubkey);
    let can_switch = !*switching.read() && (!has_blockers || *switch_anyway.read());

    rsx! {
        Modal {
            open,
            dismissible: !*switching.read(),
            on_close: move |_| {
                if !*switching.read() {
                    on_cancel.call(());
                }
            },
            class: "p-6 w-full max-w-md space-y-4".to_string(),
            DialogTitle { class: "text-base font-bold", {i18n::tr("mostro.switch_daemon")} }
            p { class: "text-xs text-muted-foreground leading-relaxed",
                "This order belongs to a different Mostro escrow daemon. Switching makes it your active daemon for browsing and taking this order."
            }
            if has_blockers {
                div { class: "p-3 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 space-y-2",
                    div { class: "flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "You have {active_count} active trade(s) and {unclaimed_bonds} unclaimed bond payout(s) on your current daemon. Multi-daemon background monitoring keeps them alive and routed to their original daemon while you trade here."
                        }
                    }
                    label { class: "flex items-center gap-2 pt-1 text-foreground font-medium cursor-pointer",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border accent-primary h-4 w-4 cursor-pointer",
                            checked: *switch_anyway.read(),
                            onchange: move |e| switch_anyway.set(e.checked()),
                        }
                        span { "Switch anyway (keep monitoring existing trades in background)" }
                    }
                }
            }
            div { class: "p-3 bg-muted/50 border border-border rounded-xl text-xs space-y-1",
                p {
                    span { class: "text-muted-foreground", "Daemon: " }
                    code { class: "font-mono text-foreground", "{short_npub}" }
                }
                p {
                    span { class: "text-muted-foreground", "Relays: " }
                    span { class: "font-mono break-all text-foreground", {new_cfg.relays.join(", ")} }
                }
            }
            div { class: "flex gap-2 pt-1",
                button {
                    r#type: "button",
                    class: "flex-1 px-3 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:bg-accent transition cursor-pointer",
                    disabled: *switching.read(),
                    onclick: move |_| on_cancel.call(()),
                    {i18n::tr("common.cancel")}
                }
                button {
                    r#type: "button",
                    class: "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                    disabled: !can_switch,
                    onclick: {
                        let new_cfg = new_cfg.clone();
                        move |_| {
                            let new_cfg = new_cfg.clone();
                            let force = has_blockers;
                            switching.set(true);
                            spawn(async move {
                                match mostro::discovery::switch_active_daemon(
                                    new_cfg, None, force,
                                )
                                .await
                                {
                                    Ok(()) => {
                                        switching.set(false);
                                        on_switched.call(());
                                    }
                                    Err(e) => {
                                        switching.set(false);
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
                    if *switching.read() {
                        "Switching…"
                    } else if has_blockers {
                        "Switch Anyway"
                    } else {
                        {i18n::tr("mostro.switch_and_take")}
                    }
                }
            }
        }
    }
}

/// Await-before-close Pre-Take Review Modal with sticky header/footer, live PoW/send
/// progress stages, inline error recovery, smart range quick-picks (`Min`/`25%`/`50%`/`Max`),
/// shared `ReceiveInvoicePicker`, upfront payer-declaration notice, and bond disclosures.
#[component]
fn PreTakeReviewModal(
    order: P2POrder,
    mut taking: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let open = use_signal(|| true);
    // Auto-hydrate Mostro keys immediately if the user sets up a Funding Key from this modal.
    use_effect(move || {
        let funds_ready = *nostrblue_core::stores::onboarding_keys::FUNDS_KEY_READY.read();
        if funds_ready && mostro::try_get().is_none() {
            mostro::keys::init();
        }
    });
    let mostro_keys_ready = mostro::try_get().is_some();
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
    let mut submit_err = use_signal(|| None::<String>);
    let mut active_stage = use_signal(|| Option::<TakeStage>::None);

    use_mostro_back_dismiss(
        true,
        use_callback(move |()| {
            if !*taking.peek() {
                on_close.call(());
            }
        }),
    );

    let range_raw_trimmed = range_input.read().trim().to_string();
    let range_is_decimal = range_bounds.is_some()
        && !range_raw_trimmed.is_empty()
        && range_raw_trimmed.parse::<i64>().is_err()
        && range_raw_trimmed.parse::<f64>().is_ok();
    let selected_fiat: Option<f64> = match &order.fiat_amount {
        FiatAmount::Fixed(amt) => Some(*amt),
        FiatAmount::Range { min, max } => range_raw_trimmed
            .parse::<i64>()
            .ok()
            .map(|v| v as f64)
            .filter(|&v| v.is_finite() && v >= *min && v <= *max),
    };

    let estimated_sats: Option<u64> = if order.amount_sats > 0 && range_bounds.is_none() {
        Some(order.amount_sats)
    } else if let (Some(fiat), Some(rate)) =
        (selected_fiat, btc_price::get_btc_price(&order.currency))
    {
        nostrblue_mostro::sats_from_fiat_with_premium(fiat, rate, order.premium.unwrap_or(0.0))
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

    let is_busy = *taking.read();
    let can_submit = selected_fiat.is_some() && !is_busy && mostro_keys_ready;
    let is_fixed_sats_order = order.amount_sats > 0 && range_bounds.is_none();
    let is_cashu_order = order.layer == crate::utils::nip69::Layer::Cashu
        || order.cashu_mint_url.is_some()
        || node_cfg.as_ref().is_some_and(|c| c.is_cashu_escrow());
    let cashu_experimental =
        is_cashu_order && node_cfg.as_ref().is_some_and(|c| c.is_cashu_experimental());
    let cashu_mint_for_review = order.cashu_mint_url.clone().or_else(|| {
        node_cfg
            .as_ref()
            .and_then(|c| c.all_cashu_mint_urls().into_iter().next())
    });
    #[cfg(feature = "cashu")]
    let cashu_seller_mint_balance: Option<u64> = if !is_sell && is_cashu_order {
        cashu_mint_for_review.as_deref().map(|mint| {
            nostrblue_core::lifecycle::mostro_host_port()
                .map(|p| p.cashu_mint_spendable_balance(mint))
                .unwrap_or(0)
        })
    } else {
        None
    };
    #[cfg(not(feature = "cashu"))]
    let cashu_seller_mint_balance: Option<u64> = None;

    let mut submit_take = {
        let order = order.clone();
        let node_cfg_for_val = node_cfg.clone();
        move |include_invoice: bool| {
            if *taking.peek() {
                return;
            }
            submit_err.set(None);
            invoice_err.set(None);
            let fiat_override = if range_bounds.is_some() {
                selected_fiat
            } else {
                None
            };
            let inv = if is_sell && !is_cashu_order && include_invoice {
                let raw = mostro::flow::normalize_payment_request(&invoice_input.read());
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

            let order_clone = order.clone();
            taking.set(true);
            active_stage.set(Some(TakeStage::Validating));
            spawn(async move {
                let req = TakeRequest {
                    order: order_clone,
                    buyer_invoice: inv.filter(|s| !s.trim().is_empty()),
                    fiat_amount_override: fiat_override,
                };
                match take_order_with_progress(req, |stage| {
                    active_stage.set(Some(stage));
                })
                .await
                {
                    Ok(result) => {
                        toast.info(
                            "Trade initiated".to_string(),
                            ToastOptions::new()
                                .description(format!("Sent {} to Mostro daemon", result.sent_action))
                                .duration(Duration::from_secs(3)),
                        );
                        taking.set(false);
                        active_stage.set(None);
                        on_close.call(());
                        let _ = nav.push(crate::route_paths::mostro_trade_detail(&(result.order_id)));
                    }
                    Err(err) => {
                        submit_err.set(Some(err.clone()));
                        taking.set(false);
                        active_stage.set(None);
                        log::error!("Mostro take_order failed: {err}");
                    }
                }
            });
        }
    };

    let fiat_summary = match selected_fiat {
        Some(f) => format_fiat_amount(f, &order.currency),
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
            dismissible: !is_busy,
            on_close: move |_| {
                if !*taking.read() {
                    on_close.call(());
                }
            },
            class: "p-0 w-full max-w-md max-h-[85vh] flex flex-col overflow-hidden".to_string(),
            // Sticky Modal Header
            div { class: "px-5 py-4 border-b border-border shrink-0 space-y-0.5",
                p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                    {i18n::tr("mostro.take_order")}
                }
                DialogTitle { class: "text-base font-bold", "{title}" }
                p { class: "text-xs text-muted-foreground",
                    if is_sell {
                        "Maker sells BTC · Review exact terms before taking"
                    } else {
                        "Maker buys BTC · Review exact terms before taking"
                    }
                }
            }

            // Scrollable Body
            div { class: "flex-1 overflow-y-auto scrollbar-minimal px-5 py-4 space-y-4",
                // Inline Funding Key setup gate when Mostro keys aren't initialized yet (`C6b`)
                if !mostro_keys_ready {
                    div { class: "p-3.5 rounded-xl border border-amber-500/35 bg-amber-500/10 text-xs space-y-2",
                        p { class: "font-semibold text-amber-800 dark:text-amber-300",
                            "Set Up Your Funding Key to Trade"
                        }
                        p { class: "text-muted-foreground leading-relaxed",
                            "Mostro derives your per-trade escrow keys from your 24-word Funding Key. Create or import it once to take this order."
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
                                    port.open_funds_key_modal();
                                }
                                mostro::keys::init();
                            },
                            "Set Up Funding Key"
                        }
                    }
                }

                // Inline error recovery banner (modal stays open with inputs preserved)
                if let Some(ref err) = *submit_err.read() {
                    div {
                        role: "alert",
                        class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-xs text-destructive flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span { "{err}" }
                    }
                }

                // Live progress stage banner while taking
                if let Some(ref stage) = *active_stage.read() {
                    div { class: "p-3 rounded-xl border border-primary/35 bg-primary/10 text-xs text-foreground flex items-center gap-2.5",
                        SpinnerIcon { class: "w-4 h-4 text-primary animate-spin shrink-0".to_string() }
                        span { class: "font-medium", "{stage.label()}" }
                    }
                }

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
                                    "{format_sats_with_separator(f)} sats ({rate * 50.0:.2}%)"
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

                // Range amount selector with smart Min / 25% / 50% / Max quick-pick chips
                if let Some((min, max)) = range_bounds {
                    {
                        let q25 = (min + (max - min) * 0.25).round();
                        let q50 = (min + (max - min) * 0.50).round();
                        let min_fmt = format_fiat_amount(min, &order.currency);
                        let max_fmt = format_fiat_amount(max, &order.currency);
                        rsx! {
                            div { class: "space-y-2",
                                div { class: "flex items-center justify-between gap-2 flex-wrap text-xs",
                                    label { class: "font-medium", {format!("{} ({})", i18n::tr("mostro.specify_amount"), order.currency)} }
                                    div { class: "flex items-center gap-1",
                                        button {
                                            r#type: "button",
                                            disabled: is_busy,
                                            class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                            onclick: move |_| range_input.set(format!("{min:.0}")),
                                            "Min"
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: is_busy,
                                            class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                            onclick: move |_| range_input.set(format!("{q25:.0}")),
                                            "25%"
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: is_busy,
                                            class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
                                            onclick: move |_| range_input.set(format!("{q50:.0}")),
                                            "50%"
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: is_busy,
                                            class: "px-2 py-0.5 rounded-full bg-muted hover:bg-accent text-[11px] font-medium cursor-pointer disabled:opacity-50",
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
                                    disabled: is_busy,
                                    value: "{range_input}",
                                    oninput: move |e| range_input.set(e.value()),
                                }
                                input {
                                    class: "w-full accent-primary",
                                    r#type: "range",
                                    min: "{min}",
                                    max: "{max}",
                                    step: "1",
                                    disabled: is_busy,
                                    value: "{range_input}",
                                    oninput: move |e| range_input.set(e.value()),
                                }
                                if selected_fiat.is_none() {
                                    p { class: "text-xs text-destructive",
                                        if range_is_decimal {
                                            "Mostro range orders require a whole integer amount (no decimals) between {min_fmt} and {max_fmt}."
                                        } else {
                                            "Enter a whole integer amount between {min_fmt} and {max_fmt}."
                                        }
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
                        auto_prefill_lud16: true,
                        label: i18n::tr("mostro.payout_invoice_optional"),
                        helper_text: Some(if is_fixed_sats_order {
                            "Leave blank to provide your invoice after the seller locks escrow.".to_string()
                        } else {
                            "Market-priced order: use a Lightning Address (recommended) or leave blank to submit your exact invoice after the live quote locks.".to_string()
                        }),
                        disabled: is_busy,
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
                } else if !is_sell && is_cashu_order {
                    div { class: "p-3 rounded-xl border border-purple-500/30 bg-purple-500/10 text-xs text-purple-700 dark:text-purple-300 space-y-1.5",
                        div { class: "flex items-start gap-2",
                            WalletIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span {
                                "Cashu 2-of-3 Escrow order: as seller, you will lock a 2-of-3 P2PK Cashu token on this mint instead of paying a Lightning hold invoice."
                            }
                        }
                        if let Some(ref mint) = cashu_mint_for_review {
                            p { class: "font-mono text-[11px] text-muted-foreground truncate",
                                "Mint: {mint}"
                            }
                        }
                        if let Some(bal) = cashu_seller_mint_balance {
                            p { class: "text-[11px] tabular-nums",
                                "Your spendable balance on this mint: "
                                span { class: "font-semibold", "{format_sats_with_separator(bal)} sats" }
                                if estimated_sats.is_some_and(|req| req > 0 && bal < req) {
                                    span { class: "text-destructive font-semibold", " (insufficient — top up before locking)" }
                                }
                            }
                        }
                    }
                }

                if cashu_experimental {
                    div {
                        role: "alert",
                        class: "p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "Experimental Cashu Escrow (mostrod < 0.21.0): post-lock daemon actions (FiatSent / Release / Cancel / Dispute) are not active on this daemon version. Complete trades via 2-of-3 P2PK E2E chat signatures or locktime recovery."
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
            }

            // Sticky Footer
            div { class: "px-5 py-3.5 border-t border-border bg-card flex gap-2 shrink-0",
                button {
                    r#type: "button",
                    class: "px-3.5 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                    disabled: is_busy,
                    onclick: move |_| on_close.call(()),
                    {i18n::tr("common.cancel")}
                }
                if is_sell && !is_cashu_order && !invoice_input.read().trim().is_empty() {
                    button {
                        r#type: "button",
                        class: "px-3 py-2 border border-border rounded-xl text-sm hover:bg-accent transition cursor-pointer disabled:opacity-50",
                        title: "Provide payout invoice later",
                        disabled: !can_submit,
                        onclick: {
                            let mut submit = submit_take.clone();
                            move |_| submit(false)
                        },
                        {i18n::tr("mostro.skip")}
                    }
                }
                button {
                    r#type: "button",
                    class: if is_sell {
                        "flex-1 px-4 py-2 bg-emerald-600 text-white rounded-xl text-sm font-semibold hover:bg-emerald-700 transition cursor-pointer disabled:opacity-50 inline-flex items-center justify-center gap-1.5"
                    } else {
                        "flex-1 px-4 py-2 bg-amber-600 text-white rounded-xl text-sm font-semibold hover:bg-amber-700 transition cursor-pointer disabled:opacity-50 inline-flex items-center justify-center gap-1.5"
                    },
                    disabled: !can_submit,
                    onclick: move |_| submit_take(true),
                    if is_busy {
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        span { {i18n::tr("mostro.taking")} }
                    } else if is_sell {
                        span { "Confirm Buy BTC" }
                    } else {
                        span { "Confirm Sell BTC" }
                    }
                }
            }
        }
    }
}
