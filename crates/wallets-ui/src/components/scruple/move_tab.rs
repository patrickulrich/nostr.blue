//! Move Tab (1-Click Saving ↔ Spending Bridge + External L1 Deposit Quote) for `/scruplewallet`.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_xsl_number};
use nostrblue_protocol::scruple_types::{MeltSpeed, MintQuote};

use super::{
    federation_display_name, format_scruple_unit, parse_scruple_input_to_grains, truncate_mid,
    ScrupleInFlightStrip, ScruplePrefillAction,
};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{ArrowsExchangeIcon, CheckCircleIcon};
use crate::components::QrCodeSvg;
use crate::stores::scruple::{self, ScrupleDisplayUnit, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveDirection {
    DepositToSpending,
    WithdrawToSaving,
}

#[component]
pub fn ScrupleMoveTab(prefill: Signal<Option<ScruplePrefillAction>>) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let in_xsl = unit == ScrupleDisplayUnit::Xsl;
    let feds = store.federations().read().clone();
    let max_quotes = store.max_quotes().read().clone();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let ecash_balance = *store.ecash_balance_grains().read();

    let mut direction = use_signal(|| MoveDirection::DepositToSpending);

    // Deposit state
    let mut dep_fed = use_signal(String::new);
    let mut dep_amount = use_signal(String::new);
    let mut dep_busy = use_signal(|| false);
    let mut dep_msg = use_signal(|| Option::<Result<String, String>>::None);
    let mut external_quote = use_signal(|| Option::<MintQuote>::None);

    // Withdraw state
    let mut wd_fed = use_signal(String::new);
    let mut wd_amount = use_signal(String::new);
    let mut wd_speed = use_signal(|| MeltSpeed::Batched);
    let mut wd_busy = use_signal(|| false);
    let mut wd_msg = use_signal(|| Option::<Result<String, String>>::None);

    // Consume prefill intents (e.g., Soft Balance Cap excess nudge -> Withdraw).
    use_effect(move || {
        let action = prefill.read().clone();
        match action {
            Some(ScruplePrefillAction::OpenMoveDeposit) => {
                direction.set(MoveDirection::DepositToSpending);
                prefill.set(None);
            }
            Some(ScruplePrefillAction::OpenMoveWithdraw {
                fed_id,
                amount_grains,
            }) => {
                direction.set(MoveDirection::WithdrawToSaving);
                if let Some(fid) = fed_id {
                    wd_fed.set(fid);
                }
                if let Some(g) = amount_grains {
                    let cur_unit = SCRUPLE_WALLET.resolve().prefs().peek().display_unit;
                    let formatted = match cur_unit {
                        ScrupleDisplayUnit::Xsl => format_xsl_number(g).replace(',', ""),
                        ScrupleDisplayUnit::Grains => g.to_string(),
                    };
                    wd_amount.set(formatted);
                }
                prefill.set(None);
            }
            _ => {}
        }
    });

    let active_dep_fed = {
        let sel = dep_fed.read().clone();
        if !sel.is_empty() {
            feds.iter().find(|f| f.federation_id == sel).cloned()
        } else {
            feds.first().cloned()
        }
    };
    let active_wd_fed = {
        let sel = wd_fed.read().clone();
        if !sel.is_empty() {
            feds.iter().find(|f| f.federation_id == sel).cloned()
        } else {
            feds.iter().max_by_key(|f| f.unspent_grains).cloned()
        }
    };
    let active_wd_max = active_wd_fed
        .as_ref()
        .and_then(|f| max_quotes.get(&f.federation_id))
        .map(|q| match *wd_speed.read() {
            MeltSpeed::Batched => q.withdraw_batched_max,
            MeltSpeed::Immediate => q.withdraw_immediate_max,
        })
        .unwrap_or_default();

    rsx! {
        div { class: "space-y-4",
            // Direction segmented switcher
            div { class: "inline-flex items-center p-1 rounded-xl bg-muted/60 border border-border/70 gap-1",
                button {
                    r#type: "button",
                    class: if *direction.read() == MoveDirection::DepositToSpending {
                        "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                    } else {
                        "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                    },
                    onclick: move |_| direction.set(MoveDirection::DepositToSpending),
                    "Saving → Spending"
                }
                button {
                    r#type: "button",
                    class: if *direction.read() == MoveDirection::WithdrawToSaving {
                        "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                    } else {
                        "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                    },
                    onclick: move |_| direction.set(MoveDirection::WithdrawToSaving),
                    "Spending → Saving"
                }
            }

            if *direction.read() == MoveDirection::DepositToSpending {
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "space-y-1",
                        div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                            ArrowsExchangeIcon { class: "w-4 h-4 text-teal-500".to_string() }
                            span { "Top Up Spending from Saving (L1)" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Available in Saving: {format_scruple_unit(l1_spendable, unit)}. Your eCash notes claim automatically after L1 confirmation."
                        }
                    }

                    if feds.len() > 1 {
                        select {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                            value: "{dep_fed.read()}",
                            onchange: move |evt| dep_fed.set(evt.value()),
                            option { value: "", "Default Mint" }
                            for f in feds.iter() {
                                option {
                                    key: "{f.federation_id}",
                                    value: "{f.federation_id}",
                                    "{federation_display_name(f)}"
                                }
                            }
                        }
                    }

                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground",
                            if in_xsl { "Amount (XSL)" } else { "Amount (grains)" }
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-base font-mono text-foreground",
                            placeholder: if in_xsl { "e.g. 1.0" } else { "e.g. 100000000" },
                            value: "{dep_amount.read()}",
                            oninput: move |evt| {
                                dep_amount.set(evt.value());
                                dep_msg.set(None);
                            },
                        }
                        if let Some(ref fed) = active_dep_fed {
                            p { class: "text-[11px] text-muted-foreground tabular-nums",
                                "Limits: {format_scruple_unit(fed.min_mint_grains, unit)} – {format_scruple_unit(fed.max_mint_grains, unit)} · {fed.standard_confirmations} confirmation(s) · 24 confs for mined coinbase"
                            }
                        }
                    }

                    if let Some(ref res) = *dep_msg.read() {
                        match res {
                            Ok(msg) => rsx! {
                                div { class: "flex items-start gap-2 text-xs text-emerald-600 dark:text-emerald-400",
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                    span { class: "break-words", "{msg}" }
                                }
                            },
                            Err(err) => rsx! {
                                p { class: "text-xs text-destructive break-words", "{err}" }
                            },
                        }
                    }

                    div { class: "flex flex-wrap items-center gap-2",
                        button {
                            r#type: "button",
                            disabled: *dep_busy.read() || feds.is_empty(),
                            class: "flex-1 py-2.5 px-4 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let raw = dep_amount.peek().clone();
                                let fed = dep_fed.peek().clone();
                                let grains = match parse_scruple_input_to_grains(&raw, in_xsl) {
                                    Ok(g) => g,
                                    Err(e) => {
                                        dep_msg.set(Some(Err(e)));
                                        return;
                                    }
                                };
                                dep_busy.set(true);
                                dep_msg.set(None);
                                external_quote.set(None);
                                spawn(async move {
                                    let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                                    match scruple::bridge_deposit_l1_to_ecash(fed_opt, grains, None).await {
                                        Ok(r) => {
                                            dep_msg.set(Some(Ok(format!(
                                                "Broadcast L1 deposit {} for quote {}. Notes claim automatically on confirmation.",
                                                truncate_mid(&r.l1_send.txid, 10, 8),
                                                truncate_mid(&r.quote_id, 8, 6)
                                            ))));
                                            dep_amount.set(String::new());
                                        }
                                        Err(e) => dep_msg.set(Some(Err(e))),
                                    }
                                    dep_busy.set(false);
                                });
                            },
                            if *dep_busy.read() { "Signing L1 Deposit…" } else { "Move from Saving (1-Click)" }
                        }
                        button {
                            r#type: "button",
                            disabled: *dep_busy.read() || feds.is_empty(),
                            class: "px-3.5 py-2.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let raw = dep_amount.peek().clone();
                                let fed = dep_fed.peek().clone();
                                let grains = match parse_scruple_input_to_grains(&raw, in_xsl) {
                                    Ok(g) => g,
                                    Err(e) => {
                                        dep_msg.set(Some(Err(e)));
                                        return;
                                    }
                                };
                                dep_busy.set(true);
                                dep_msg.set(None);
                                spawn(async move {
                                    let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                                    match scruple::request_mint_quote(fed_opt, grains).await {
                                        Ok(q) => external_quote.set(Some(q)),
                                        Err(e) => dep_msg.set(Some(Err(e))),
                                    }
                                    dep_busy.set(false);
                                });
                            },
                            "External L1 Deposit"
                        }
                    }

                    if let Some(ref q) = *external_quote.read() {
                        {
                            let qid = q.quote_id.clone();
                            rsx! {
                                div { class: "rounded-xl border border-teal-500/30 bg-teal-500/[0.06] p-4 space-y-3 text-xs",
                                    p { class: "font-semibold text-foreground",
                                        "Send {format_scruple_unit(q.amount_grains, unit)} to this federation deposit address:"
                                    }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Standard deposits credit after mint confirmation; direct coinbase mining payouts require 24 L1 confirmations to mature."
                                    }
                                    div { class: "flex flex-col sm:flex-row items-center gap-4",
                                        div { class: "p-2.5 rounded-xl bg-white border border-border shrink-0",
                                            QrCodeSvg {
                                                value: q.address.clone(),
                                                label: Some("Mint deposit address QR".to_string()),
                                                class: Some("w-36 h-36".to_string()),
                                            }
                                        }
                                        div { class: "flex-1 min-w-0 space-y-2 w-full",
                                            div { class: "p-2.5 rounded-lg bg-background border border-border font-mono text-[11px] break-all select-all",
                                                "{q.address}"
                                            }
                                            div { class: "flex flex-wrap items-center gap-2",
                                                CopyButton {
                                                    value: q.address.clone(),
                                                    label: Some("Copy Vault Address".to_string()),
                                                    icon: true,
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *dep_busy.read(),
                                                    class: "px-3 py-1.5 rounded-lg bg-teal-600 hover:bg-teal-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let id = qid.clone();
                                                        dep_busy.set(true);
                                                        dep_msg.set(None);
                                                        spawn(async move {
                                                            match scruple::pay_mint_quote_from_l1(&id, None).await {
                                                                Ok(sent) => {
                                                                    dep_msg.set(Some(Ok(format!(
                                                                        "Funded quote via L1 tx {}.",
                                                                        truncate_mid(&sent.txid, 10, 8)
                                                                    ))));
                                                                    external_quote.set(None);
                                                                }
                                                                Err(e) => dep_msg.set(Some(Err(e))),
                                                            }
                                                            dep_busy.set(false);
                                                        });
                                                    },
                                                    "Pay from Saving"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                    div { class: "space-y-1",
                        div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                            ArrowsExchangeIcon { class: "w-4 h-4 text-teal-500".to_string() }
                            span { "Move Spending Back to Saving (L1)" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Melts private eCash ({format_scruple_unit(ecash_balance, unit)} available) directly to a fresh self-custodial HD address in your Saving wallet."
                        }
                    }

                    if feds.len() > 1 {
                        select {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                            value: "{wd_fed.read()}",
                            onchange: move |evt| wd_fed.set(evt.value()),
                            option { value: "", "Automatic (highest balance)" }
                            for f in feds.iter() {
                                option {
                                    key: "{f.federation_id}",
                                    value: "{f.federation_id}",
                                    "{federation_display_name(f)} — {format_scruple_unit(f.unspent_grains, unit)}"
                                }
                            }
                        }
                    }

                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            label { class: "text-xs font-medium text-foreground",
                                if in_xsl { "Amount (XSL)" } else { "Amount (grains)" }
                            }
                            if active_wd_max.max_grains > 0 {
                                button {
                                    r#type: "button",
                                    class: "text-[11px] font-semibold text-teal-600 dark:text-teal-400 hover:underline cursor-pointer tabular-nums",
                                    onclick: move |_| {
                                        let g = active_wd_max.max_grains;
                                        let formatted = if in_xsl {
                                            format_xsl_number(g).replace(',', "")
                                        } else {
                                            g.to_string()
                                        };
                                        wd_amount.set(formatted);
                                        wd_msg.set(None);
                                    },
                                    "Max: {format_scruple_unit(active_wd_max.max_grains, unit)}"
                                }
                            }
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-base font-mono text-foreground",
                            placeholder: if in_xsl { "e.g. 0.5" } else { "e.g. 50000" },
                            value: "{wd_amount.read()}",
                            oninput: move |evt| {
                                wd_amount.set(evt.value());
                                wd_msg.set(None);
                            },
                        }
                        if active_wd_max.estimated_fee_grains > 0 {
                            p { class: "text-[11px] text-muted-foreground tabular-nums",
                                "Estimated fee reserve: ~{format_grains_exact(active_wd_max.estimated_fee_grains)}"
                                if active_wd_max.requires_consolidation {
                                    " (includes auto-consolidation)"
                                }
                            }
                        }
                    }

                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-foreground block", "Settlement Speed" }
                        div { class: "grid grid-cols-2 gap-2",
                            button {
                                r#type: "button",
                                class: if *wd_speed.read() == MeltSpeed::Batched {
                                    "py-2.5 rounded-xl border-2 border-primary bg-primary/10 text-xs font-semibold text-foreground cursor-pointer"
                                } else {
                                    "py-2.5 rounded-xl border border-border bg-background text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| wd_speed.set(MeltSpeed::Batched),
                                "Batched (Lower Fee)"
                            }
                            button {
                                r#type: "button",
                                class: if *wd_speed.read() == MeltSpeed::Immediate {
                                    "py-2.5 rounded-xl border-2 border-primary bg-primary/10 text-xs font-semibold text-foreground cursor-pointer"
                                } else {
                                    "py-2.5 rounded-xl border border-border bg-background text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| wd_speed.set(MeltSpeed::Immediate),
                                "Immediate"
                            }
                        }
                    }

                    if let Some(ref res) = *wd_msg.read() {
                        match res {
                            Ok(msg) => rsx! {
                                div { class: "flex items-start gap-2 text-xs text-emerald-600 dark:text-emerald-400",
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                    span { class: "break-words", "{msg}" }
                                }
                            },
                            Err(err) => rsx! {
                                p { class: "text-xs text-destructive break-words", "{err}" }
                            },
                        }
                    }

                    button {
                        r#type: "button",
                        disabled: *wd_busy.read() || feds.is_empty(),
                        class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                        onclick: move |_| {
                            let raw = wd_amount.peek().clone();
                            let fed = wd_fed.peek().clone();
                            let speed = *wd_speed.peek();
                            let grains = match parse_scruple_input_to_grains(&raw, in_xsl) {
                                Ok(g) => g,
                                Err(e) => {
                                    wd_msg.set(Some(Err(e)));
                                    return;
                                }
                            };
                            wd_busy.set(true);
                            wd_msg.set(None);
                            spawn(async move {
                                let fed_opt = if fed.is_empty() { None } else { Some(fed.as_str()) };
                                match scruple::bridge_withdraw_ecash_to_l1(fed_opt, grains, speed).await {
                                    Ok(r) => {
                                        wd_msg.set(Some(Ok(format!(
                                            "Withdrawal queued to fresh Saving address {} (HD #{}).",
                                            truncate_mid(&r.receive_address, 12, 8),
                                            r.receive_hd_index
                                        ))));
                                        wd_amount.set(String::new());
                                    }
                                    Err(e) => wd_msg.set(Some(Err(e))),
                                }
                                wd_busy.set(false);
                            });
                        },
                        if *wd_busy.read() { "Generating STARK & Submitting…" } else { "Withdraw to Saving" }
                    }
                }
            }

            ScrupleInFlightStrip {}
        }
    }
}
