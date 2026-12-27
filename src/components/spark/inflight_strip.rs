//! In-Flight Operation Strip, Optimization Status, Error Banner, and Unclaimed
//! Bitcoin L1 Deposit Claim / Refund Bar for `/sparkwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;

use super::truncate_mid;
use crate::components::icons::AlertTriangleIcon;
use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};

#[component]
pub fn SparkInFlightStrip() -> Element {
    let store = SPARK_WALLET.resolve();
    let active_op = store.active_operation().read().clone();
    let opt_status = store.optimization_status().read().clone();
    let opt_running = *store.optimization_running().read();
    let last_error = store.last_error().read().clone();
    let last_sync_err = store.last_sync_error().read().clone();
    let unclaimed = store.unclaimed_deposits().read().clone();

    let mut deposit_busy = use_signal(|| Option::<String>::None);
    let mut deposit_feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut refund_target = use_signal(|| Option::<(String, u32)>::None);
    let mut refund_dest = use_signal(String::new);
    let mut refund_fee_rate = use_signal(|| "5".to_string());

    let visible_deposits: Vec<_> = unclaimed
        .into_iter()
        .filter(|d| !d.is_already_claimed)
        .collect();

    if active_op.is_none()
        && opt_status.is_none()
        && last_error.is_none()
        && last_sync_err.is_none()
        && visible_deposits.is_empty()
        && deposit_feedback.read().is_none()
    {
        return rsx! {};
    }

    rsx! {
        div { class: "space-y-2.5",
            if let Some(ref op) = active_op {
                div { class: "flex items-center gap-2 text-xs text-orange-700 dark:text-orange-300 bg-orange-500/8 border border-orange-500/25 rounded-xl px-3.5 py-2.5",
                    div { class: "w-3 h-3 rounded-full border-2 border-orange-500 border-t-transparent animate-spin shrink-0" }
                    span { "{op}" }
                }
            }

            if let Some(ref opt) = opt_status {
                div { class: "flex items-center gap-2 text-xs text-muted-foreground bg-muted/40 border border-border rounded-xl px-3.5 py-2",
                    if opt_running {
                        div { class: "w-3 h-3 rounded-full border-2 border-orange-500 border-t-transparent animate-spin shrink-0" }
                    }
                    span { "{opt}" }
                }
            }

            if let Some(ref err) = last_error.as_ref().or(last_sync_err.as_ref()) {
                div { class: "flex items-center justify-between gap-2 text-xs text-destructive bg-destructive/10 border border-destructive/30 rounded-xl px-3.5 py-2.5",
                    div { class: "flex items-center gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { class: "break-words", "{err}" }
                    }
                    button {
                        r#type: "button",
                        class: "text-[11px] font-semibold underline shrink-0 cursor-pointer",
                        onclick: move |_| spark::clear_error_banner(),
                        "Dismiss"
                    }
                }
            }

            if let Some(ref fb) = *deposit_feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2 text-xs text-emerald-700 dark:text-emerald-300 flex items-center justify-between gap-2",
                            span { "{ok}" }
                            button {
                                r#type: "button",
                                class: "text-[11px] underline shrink-0 cursor-pointer",
                                onclick: move |_| deposit_feedback.set(None),
                                "Dismiss"
                            }
                        }
                    },
                    Err(err) => rsx! {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2 text-xs text-destructive break-words flex items-center justify-between gap-2",
                            span { "{err}" }
                            button {
                                r#type: "button",
                                class: "text-[11px] underline shrink-0 cursor-pointer",
                                onclick: move |_| deposit_feedback.set(None),
                                "Dismiss"
                            }
                        }
                    },
                }
            }

            if !visible_deposits.is_empty() {
                section { class: "rounded-2xl border border-amber-500/35 bg-amber-500/8 p-4 space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-xs font-semibold text-amber-800 dark:text-amber-300",
                            "Pending On-Chain Bitcoin Deposits ({visible_deposits.len()})"
                        }
                        span { class: "text-[11px] text-muted-foreground",
                            "Claim into Spark or refund to L1"
                        }
                    }

                    div { class: "space-y-2",
                        for dep in visible_deposits.iter() {
                            {
                                let key = format!("{}:{}", dep.txid, dep.vout);
                                let txid_claim = dep.txid.clone();
                                let vout_claim = dep.vout;
                                let txid_refund = dep.txid.clone();
                                let vout_refund = dep.vout;
                                let key_busy = key.clone();
                                let is_this_busy = deposit_busy.read().as_deref() == Some(key.as_str());
                                let is_refund_open = refund_target.read().as_ref()
                                    == Some(&(dep.txid.clone(), dep.vout));
                                rsx! {
                                    div {
                                        key: "{key}",
                                        class: "rounded-xl border border-border/80 bg-card p-3 space-y-2",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            div { class: "min-w-0 space-y-0.5",
                                                div { class: "flex items-center gap-2 text-xs",
                                                    span { class: "font-mono font-semibold text-foreground tabular-nums",
                                                        "{format_sats_exact(dep.amount_sats)}"
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground font-mono",
                                                        "{truncate_mid(&dep.txid, 10, 8)}:{dep.vout}"
                                                    }
                                                    if dep.is_claim_submitted {
                                                        span { class: "px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300 text-[10px] font-medium",
                                                            "Claim Submitted"
                                                        }
                                                    } else if !dep.is_mature {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium",
                                                            "Confirming"
                                                        }
                                                    }
                                                }
                                                if let Some(ref ce) = dep.claim_error {
                                                    p { class: "text-[11px] text-destructive break-words", "{ce}" }
                                                }
                                                if let Some(ref rtx) = dep.refund_txid {
                                                    p { class: "text-[11px] text-muted-foreground font-mono",
                                                        "Refund tx: {truncate_mid(rtx, 10, 8)}"
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    disabled: is_this_busy || dep.is_claim_submitted,
                                                    class: "px-2.5 py-1.5 rounded-lg bg-orange-600 hover:bg-orange-700 text-white text-[11px] font-semibold disabled:opacity-50 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let tx = txid_claim.clone();
                                                        let k = key_busy.clone();
                                                        deposit_busy.set(Some(k));
                                                        deposit_feedback.set(None);
                                                        spawn(async move {
                                                            let res = spark::claim_deposit(&tx, vout_claim, 5).await;
                                                            deposit_feedback.set(Some(res));
                                                            deposit_busy.set(None);
                                                        });
                                                    },
                                                    if is_this_busy { "Claiming…" } else { "Claim" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: is_this_busy,
                                                    class: "px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-[11px] font-medium transition cursor-pointer",
                                                    onclick: move |_| {
                                                        if is_refund_open {
                                                            refund_target.set(None);
                                                        } else {
                                                            refund_target.set(Some((txid_refund.clone(), vout_refund)));
                                                        }
                                                    },
                                                    "Refund"
                                                }
                                            }
                                        }

                                        if is_refund_open {
                                            {
                                                let tx_r = dep.txid.clone();
                                                let vout_r = dep.vout;
                                                let k_r = key.clone();
                                                rsx! {
                                                    div { class: "pt-2 border-t border-border/60 grid grid-cols-1 sm:grid-cols-3 gap-2",
                                                        input {
                                                            r#type: "text",
                                                            class: "sm:col-span-2 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                                            placeholder: "Destination bc1… Bitcoin address",
                                                            value: "{refund_dest.read()}",
                                                            oninput: move |evt| refund_dest.set(evt.value()),
                                                        }
                                                        div { class: "flex gap-1.5",
                                                            input {
                                                                r#type: "number",
                                                                min: "1",
                                                                class: "w-20 px-2 py-1.5 rounded-lg border border-border bg-background text-xs font-mono text-foreground",
                                                                placeholder: "sat/vB",
                                                                value: "{refund_fee_rate.read()}",
                                                                oninput: move |evt| refund_fee_rate.set(evt.value()),
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                disabled: is_this_busy || refund_dest.read().trim().is_empty(),
                                                                class: "flex-1 px-2.5 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-[11px] font-semibold disabled:opacity-50 cursor-pointer",
                                                                onclick: move |_| {
                                                                    let tx = tx_r.clone();
                                                                    let dest = refund_dest.peek().clone();
                                                                    let rate = refund_fee_rate.peek().trim().parse::<u64>().unwrap_or(5).max(1);
                                                                    let k = k_r.clone();
                                                                    deposit_busy.set(Some(k));
                                                                    deposit_feedback.set(None);
                                                                    spawn(async move {
                                                                        match spark::refund_deposit(&tx, vout_r, &dest, rate).await {
                                                                            Ok(rtx) => {
                                                                                deposit_feedback.set(Some(Ok(format!(
                                                                                    "Refund broadcast: {}",
                                                                                    truncate_mid(&rtx, 10, 8)
                                                                                ))));
                                                                                refund_target.set(None);
                                                                                refund_dest.set(String::new());
                                                                            }
                                                                            Err(e) => deposit_feedback.set(Some(Err(e))),
                                                                        }
                                                                        deposit_busy.set(None);
                                                                    });
                                                                },
                                                                "Send Refund"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
