//! Deposit Claim Fee Preview & Manual Approval Modal for `/sparkwallet`.
//!
//! Fetches a live fee quote (`fetch_claim_deposit_quote`) guarded by `use_stale_guard()`,
//! lets the user choose between Early/Instant (when offered) and Standard Maturity claim
//! paths, edit their approved satoshi fee ceiling (with no hardcoded `1_000 ppm` cap on
//! manually approved claims), and executes `claim_deposit` via explicit `spawn`.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_spark::{
    SparkClaimDepositQuote, SparkClaimDepositQuoteOption, SparkDepositMaxFee,
    SparkUnclaimedDeposit,
};
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize, StaleGuard};

use super::truncate_mid;
use crate::components::icons::{AlertTriangleIcon, RefreshIcon};
use crate::hooks::use_stale_guard;
use crate::stores::spark;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaimPath {
    Instant,
    Mature,
}

#[allow(clippy::too_many_arguments)]
fn spawn_claim_quote_fetch(
    txid: String,
    vout: u32,
    quote_guard: StaleGuard,
    mut loading_quote: Signal<bool>,
    mut quote: Signal<Option<SparkClaimDepositQuote>>,
    mut quote_err: Signal<Option<String>>,
    mut claim_err: Signal<Option<String>>,
    mut selected_path: Signal<ClaimPath>,
    mut max_fee_input: Signal<String>,
) {
    let stamp = quote_guard.bump();
    loading_quote.set(true);
    quote_err.set(None);
    claim_err.set(None);
    spawn(async move {
        match spark::fetch_claim_deposit_quote(&txid, vout).await {
            Ok(q) => {
                if quote_guard.is_stale(stamp) {
                    return;
                }
                let default_path = if q.instant.is_some() {
                    ClaimPath::Instant
                } else {
                    ClaimPath::Mature
                };
                let initial_fee = match default_path {
                    ClaimPath::Instant => q
                        .instant
                        .as_ref()
                        .map(|o| o.fee_sats)
                        .unwrap_or(q.mature.fee_sats),
                    ClaimPath::Mature => q.mature.fee_sats,
                };
                selected_path.set(default_path);
                max_fee_input.set(initial_fee.to_string());
                quote.set(Some(q));
                loading_quote.set(false);
            }
            Err(e) => {
                if !quote_guard.is_stale(stamp) {
                    quote.set(None);
                    quote_err.set(Some(e));
                    loading_quote.set(false);
                }
            }
        }
    });
}

#[component]
pub fn SparkDepositClaimModal(
    deposit: ReadSignal<SparkUnclaimedDeposit>,
    on_claimed: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let loading_quote = use_signal(|| true);
    let quote = use_signal(|| Option::<SparkClaimDepositQuote>::None);
    let quote_err = use_signal(|| Option::<String>::None);
    let mut selected_path = use_signal(|| ClaimPath::Mature);
    let mut max_fee_input = use_signal(String::new);
    let mut claiming = use_signal(|| false);
    let mut claim_err = use_signal(|| Option::<String>::None);

    let quote_guard = use_stale_guard();

    use_effect(move || {
        let dep = deposit.read().clone();
        spawn_claim_quote_fetch(
            dep.txid,
            dep.vout,
            quote_guard,
            loading_quote,
            quote,
            quote_err,
            claim_err,
            selected_path,
            max_fee_input,
        );
    });

    let dep = deposit.read().clone();
    let current_quote = quote.read().clone();
    let is_loading = *loading_quote.read();
    let is_claiming = *claiming.read();
    let active_path = *selected_path.read();

    let active_option: Option<SparkClaimDepositQuoteOption> = current_quote.as_ref().map(|q| {
        match active_path {
            ClaimPath::Instant => q.instant.clone().unwrap_or_else(|| q.mature.clone()),
            ClaimPath::Mature => q.mature.clone(),
        }
    });

    let parsed_max_fee = max_fee_input
        .read()
        .trim()
        .replace(',', "")
        .parse::<u64>()
        .ok();

    let fee_validation_error: Option<String> = match (&active_option, parsed_max_fee) {
        (Some(opt), Some(cap)) if cap < opt.fee_sats => Some(format!(
            "Approved maximum fee ({cap} sats) is below the quoted claim fee ({} sats).",
            opt.fee_sats
        )),
        (Some(_), Some(cap)) if cap >= dep.amount_sats => Some(format!(
            "Approved maximum fee must be less than the deposit amount ({}).",
            format_sats_exact(dep.amount_sats)
        )),
        (Some(_), None) => Some("Enter a valid non-negative satoshi fee cap.".to_string()),
        _ => None,
    };

    let can_submit = !is_loading
        && !is_claiming
        && active_option.is_some()
        && parsed_max_fee.is_some()
        && fee_validation_error.is_none();

    let txid_refresh = dep.txid.clone();
    let vout_refresh = dep.vout;
    let txid_claim = dep.txid.clone();
    let vout_claim = dep.vout;

    rsx! {
        Modal {
            open: true,
            title: Some("Claim Bitcoin L1 Deposit".to_string()),
            size: ModalSize::Md,
            anchor: ModalAnchor::Top,
            dismissible: !is_claiming,
            on_close: move |_| {
                if !*claiming.peek() {
                    on_close.call(());
                }
            },
            ModalBody {
                div { class: "space-y-4",
                    // Deposit summary
                    div { class: "rounded-xl border border-border bg-muted/25 p-3 space-y-1.5 text-xs",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-muted-foreground", "Deposit Amount" }
                            span { class: "font-mono font-semibold text-foreground tabular-nums",
                                "{format_sats_exact(dep.amount_sats)}"
                            }
                        }
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-muted-foreground", "Outpoint" }
                            span { class: "font-mono text-[11px] text-foreground",
                                "{truncate_mid(&dep.txid, 10, 8)}:{dep.vout}"
                            }
                        }
                        if let Some(ref q) = current_quote {
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-muted-foreground", "Confirmations" }
                                span { class: "font-mono text-foreground tabular-nums",
                                    "{q.confirmations}"
                                }
                            }
                        }
                        if let Some(ref prev_err) = dep.claim_error {
                            div { class: "pt-1.5 border-t border-border/60 flex items-start gap-1.5 text-[11px] text-amber-800 dark:text-amber-300",
                                AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5".to_string() }
                                span { class: "break-words", "Auto-claim note: {prev_err}" }
                            }
                        }
                    }

                    if is_loading {
                        div { class: "flex items-center justify-center gap-2 py-6 text-xs text-muted-foreground",
                            div { class: "w-3.5 h-3.5 rounded-full border-2 border-orange-500 border-t-transparent animate-spin" }
                            span { "Fetching live deposit claim fee quote…" }
                        }
                    } else if let Some(ref err) = *quote_err.read() {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive space-y-2",
                            p { class: "break-words", "{err}" }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-[11px] font-medium cursor-pointer",
                                onclick: move |_| {
                                    spawn_claim_quote_fetch(
                                        txid_refresh.clone(),
                                        vout_refresh,
                                        quote_guard,
                                        loading_quote,
                                        quote,
                                        quote_err,
                                        claim_err,
                                        selected_path,
                                        max_fee_input,
                                    );
                                },
                                RefreshIcon { class: "w-3 h-3".to_string() }
                                "Retry Fee Quote"
                            }
                        }
                    } else if let Some(ref q) = current_quote {
                        // Claim path selector (when early/instant is available alongside standard maturity)
                        div { class: "space-y-2",
                            if let Some(ref inst) = q.instant {
                                {
                                    let inst_fee = inst.fee_sats;
                                    let mature_fee = q.mature.fee_sats;
                                    rsx! {
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                            button {
                                                r#type: "button",
                                                disabled: is_claiming,
                                                class: if active_path == ClaimPath::Instant {
                                                    "p-3 rounded-xl border-2 border-orange-500 bg-orange-500/8 text-left space-y-1 cursor-pointer"
                                                } else {
                                                    "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left space-y-1 cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    selected_path.set(ClaimPath::Instant);
                                                    max_fee_input.set(inst_fee.to_string());
                                                    claim_err.set(None);
                                                },
                                                div { class: "flex items-center justify-between gap-1",
                                                    span { class: "text-xs font-semibold text-foreground", "Early Claim" }
                                                    span { class: "text-[10px] font-mono text-muted-foreground",
                                                        "{inst.confirmations_required} conf"
                                                    }
                                                }
                                                p { class: "text-[11px] font-mono text-foreground tabular-nums",
                                                    "Fee: {format_sats_exact(inst.fee_sats)}"
                                                }
                                                p { class: "text-[11px] text-emerald-700 dark:text-emerald-300 font-mono tabular-nums",
                                                    "Net: {format_sats_exact(inst.credit_amount_sats)}"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: is_claiming,
                                                class: if active_path == ClaimPath::Mature {
                                                    "p-3 rounded-xl border-2 border-orange-500 bg-orange-500/8 text-left space-y-1 cursor-pointer"
                                                } else {
                                                    "p-3 rounded-xl border border-border bg-background hover:bg-accent text-left space-y-1 cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    selected_path.set(ClaimPath::Mature);
                                                    max_fee_input.set(mature_fee.to_string());
                                                    claim_err.set(None);
                                                },
                                                div { class: "flex items-center justify-between gap-1",
                                                    span { class: "text-xs font-semibold text-foreground", "Standard Claim" }
                                                    span { class: "text-[10px] font-mono text-muted-foreground",
                                                        "{q.mature.confirmations_required} conf"
                                                    }
                                                }
                                                p { class: "text-[11px] font-mono text-foreground tabular-nums",
                                                    "Fee: {format_sats_exact(q.mature.fee_sats)}"
                                                }
                                                p { class: "text-[11px] text-emerald-700 dark:text-emerald-300 font-mono tabular-nums",
                                                    "Net: {format_sats_exact(q.mature.credit_amount_sats)}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(ref opt) = active_option {
                                div { class: "rounded-xl border border-border bg-background p-3 space-y-1.5 text-xs",
                                    div { class: "flex items-center justify-between gap-2 text-muted-foreground",
                                        span {
                                            if opt.is_estimate {
                                                "Estimated Claim Fee"
                                            } else {
                                                "Quoted Claim Fee"
                                            }
                                        }
                                        span { class: "font-mono font-semibold text-foreground tabular-nums",
                                            "{format_sats_exact(opt.fee_sats)}"
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 text-muted-foreground",
                                        span { "Required Confirmations" }
                                        span { class: "font-mono text-foreground tabular-nums",
                                            "{opt.confirmations_required}"
                                        }
                                    }
                                    div { class: "flex items-center justify-between gap-2 pt-1.5 border-t border-border/60 font-semibold text-foreground",
                                        span { "Estimated Net Credit" }
                                        span { class: "font-mono text-emerald-700 dark:text-emerald-300 tabular-nums",
                                            "{format_sats_exact(opt.credit_amount_sats)}"
                                        }
                                    }
                                    if opt.is_estimate {
                                        p { class: "text-[11px] text-muted-foreground pt-1",
                                            "This figure is derived from current Bitcoin L1 fee estimates and may shift slightly before settlement."
                                        }
                                    }
                                }
                            }
                        }

                        // Editable approved maximum fee (satoshis)
                        div { class: "space-y-1.5",
                            label { class: "text-xs font-medium text-foreground block",
                                "Approved Maximum Claim Fee (sats)"
                            }
                            input {
                                r#type: "number",
                                min: "0",
                                disabled: is_claiming,
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                                value: "{max_fee_input.read()}",
                                oninput: move |evt| {
                                    max_fee_input.set(evt.value());
                                    claim_err.set(None);
                                },
                            }
                            p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                "Manual claim approval uses your exact satoshi ceiling without the automatic 0.1% proportional fee cap."
                            }
                            if let Some(ref verr) = fee_validation_error {
                                p { class: "text-[11px] text-destructive", "{verr}" }
                            }
                        }
                    }

                    if let Some(ref err) = *claim_err.read() {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive break-words",
                            "{err}"
                        }
                    }
                }
            }
            ModalFooter {
                div { class: "w-full flex flex-wrap items-center justify-between gap-2",
                    button {
                        r#type: "button",
                        disabled: is_loading || is_claiming,
                        class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let d = deposit.peek().clone();
                            spawn_claim_quote_fetch(
                                d.txid,
                                d.vout,
                                quote_guard,
                                loading_quote,
                                quote,
                                quote_err,
                                claim_err,
                                selected_path,
                                max_fee_input,
                            );
                        },
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Refresh Quote"
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            r#type: "button",
                            disabled: is_claiming,
                            class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                if !*claiming.peek() {
                                    on_close.call(());
                                }
                            },
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: !can_submit,
                            class: "px-4 py-2 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let Some(approved_cap) = parsed_max_fee else {
                                    return;
                                };
                                let tx = txid_claim.clone();
                                claiming.set(true);
                                claim_err.set(None);
                                spawn(async move {
                                    match spark::claim_deposit(
                                        &tx,
                                        vout_claim,
                                        SparkDepositMaxFee::FixedSats {
                                            amount: approved_cap,
                                        },
                                    )
                                    .await
                                    {
                                        Ok(msg) => {
                                            claiming.set(false);
                                            on_claimed.call(msg);
                                        }
                                        Err(e) => {
                                            claim_err.set(Some(e));
                                            claiming.set(false);
                                        }
                                    }
                                });
                            },
                            if is_claiming { "Claiming…" } else { "Approve & Claim" }
                        }
                    }
                }
            }
        }
    }
}
