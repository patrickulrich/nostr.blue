//! Coins (UTXO Coin Control + Consolidation) & Transaction Activity Tab for `/bchwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::bch_uri::explorer_tx_url;

use super::{format_bch_fiat, format_bch_unit, truncate_mid};
use crate::components::icons::{AlertTriangleIcon, ExternalLinkIcon, LockIcon, ShieldIcon};
use crate::stores::bch::{self, BchWalletStoreStoreExt, BCH_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivitySubTab {
    History,
    Coins,
}

#[component]
pub fn BchActivityTab() -> Element {
    let store = BCH_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let history = store.history().read().clone();
    let utxos = store.utxos().read().clone();
    let frozen_outpoints = store.frozen_outpoints().read().clone();
    let pending_spent_outpoints = store.pending_spent_outpoints().read().clone();
    let chain_tip = *store.chain_tip().read();
    let utxo_labels = store.utxo_labels().read().clone();
    let dsproofs = store.dsproofs().read().clone();

    let mut sub_tab = use_signal(|| ActivitySubTab::History);
    let mut editing_tx_memo = use_signal(|| Option::<(String, String)>::None);
    let mut editing_utxo_label = use_signal(|| Option::<(String, String)>::None);
    let mut consolidating = use_signal(|| false);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);

    let active_sub = *sub_tab.read();
    let spendable_utxo_count = utxos
        .iter()
        .filter(|u| {
            let key = u.outpoint_key();
            !u.has_cashtokens
                && u.is_mature(chain_tip)
                && !frozen_outpoints.contains(&key)
                && !pending_spent_outpoints.contains(&key)
        })
        .count();

    rsx! {
        div { class: "space-y-4",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "inline-flex items-center p-1 rounded-xl border border-border bg-card gap-1",
                    button {
                        r#type: "button",
                        class: if active_sub == ActivitySubTab::History {
                            "px-3.5 py-1.5 rounded-lg bg-emerald-600 text-white text-xs font-semibold cursor-pointer"
                        } else {
                            "px-3.5 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                        },
                        onclick: move |_| sub_tab.set(ActivitySubTab::History),
                        "History ({history.len()})"
                    }
                    button {
                        r#type: "button",
                        class: if active_sub == ActivitySubTab::Coins {
                            "px-3.5 py-1.5 rounded-lg bg-emerald-600 text-white text-xs font-semibold cursor-pointer"
                        } else {
                            "px-3.5 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                        },
                        onclick: move |_| sub_tab.set(ActivitySubTab::Coins),
                        "Coin Control ({utxos.len()})"
                    }
                }

                if active_sub == ActivitySubTab::Coins && spendable_utxo_count >= 2 {
                    button {
                        r#type: "button",
                        disabled: *consolidating.read(),
                        class: "px-3 py-1.5 rounded-xl border border-emerald-500/40 bg-emerald-500/10 hover:bg-emerald-500/20 text-emerald-700 dark:text-emerald-300 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            consolidating.set(true);
                            feedback.set(None);
                            spawn(async move {
                                match bch::consolidate_utxos().await {
                                    Ok(res) => feedback.set(Some(Ok(format!(
                                        "Consolidated {} (fee {} sats, tx {})",
                                        format_bch_unit(res.amount_sats, unit),
                                        res.fee_sats,
                                        truncate_mid(&res.txid, 10, 8)
                                    )))),
                                    Err(e) => feedback.set(Some(Err(e))),
                                }
                                consolidating.set(false);
                            });
                        },
                        if *consolidating.read() { "Consolidating…" } else { "Consolidate UTXOs" }
                    }
                }
            }

            if let Some(ref fb) = *feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2 text-xs text-emerald-700 dark:text-emerald-300",
                            "{ok}"
                        }
                    },
                    Err(err) => rsx! {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2 text-xs text-destructive break-words",
                            "{err}"
                        }
                    },
                }
            }

            // ── Transaction History ──
            if active_sub == ActivitySubTab::History {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5",
                    if history.is_empty() {
                        p { class: "text-xs text-muted-foreground py-8 text-center",
                            "No transactions recorded yet."
                        }
                    } else {
                        div { class: "divide-y divide-border/70",
                            for tx in history.iter() {
                                {
                                    let txid = tx.txid.clone();
                                    let txid_for_edit = tx.txid.clone();
                                    let existing_memo = tx.memo.clone().unwrap_or_default();
                                    let amount_incomplete = tx.amount_incomplete;
                                    let is_incoming = !amount_incomplete && tx.net_delta_sats >= 0;
                                    let abs_sats = tx.net_delta_sats.unsigned_abs();
                                    let has_dsp = dsproofs.iter().any(|d| d.txid == txid);
                                    let fiat = if amount_incomplete {
                                        None
                                    } else {
                                        format_bch_fiat(abs_sats)
                                    };
                                    let is_editing = editing_tx_memo
                                        .read()
                                        .as_ref()
                                        .is_some_and(|(id, _)| id == &txid);
                                    rsx! {
                                        div {
                                            key: "act-tx-{txid}",
                                            class: "py-3 space-y-2 text-xs",
                                            div { class: "flex items-start justify-between gap-3",
                                                div { class: "min-w-0 space-y-0.5",
                                                    div { class: "flex items-center gap-2 flex-wrap",
                                                        span { class: "font-semibold text-foreground",
                                                            if amount_incomplete {
                                                                "Transaction"
                                                            } else if is_incoming {
                                                                "Received"
                                                            } else {
                                                                "Sent"
                                                            }
                                                        }
                                                        if amount_incomplete {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                                                                "History pending"
                                                            }
                                                        }
                                                        if has_dsp {
                                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-destructive/15 text-destructive text-[10px] font-semibold",
                                                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                                "Double-Spend Alert"
                                                            }
                                                        } else if tx.confirmed {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-mono",
                                                                if let Some(h) = tx.height { "Block #{h}" } else { "Confirmed" }
                                                            }
                                                        } else {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 font-medium",
                                                                "0-conf ✓"
                                                            }
                                                        }
                                                        if let Some(fee) = tx.fee_sats {
                                                            span { class: "text-[10px] text-muted-foreground font-mono",
                                                                "fee: {fee} sats"
                                                            }
                                                        }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                        "{txid}"
                                                    }
                                                    if !existing_memo.is_empty() && !is_editing {
                                                        p { class: "text-[11px] text-foreground/90",
                                                            "Note: {existing_memo}"
                                                        }
                                                    }
                                                }

                                                div { class: "flex items-center gap-2 shrink-0",
                                                    div { class: "text-right",
                                                        if amount_incomplete {
                                                            div {
                                                                class: "font-mono font-semibold text-muted-foreground tabular-nums",
                                                                title: "Parent input history could not be resolved yet; sync to refresh exact net amount",
                                                                "—"
                                                            }
                                                        } else {
                                                            div {
                                                                class: if is_incoming {
                                                                    "font-mono font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums"
                                                                } else {
                                                                    "font-mono font-semibold text-foreground tabular-nums"
                                                                },
                                                                if is_incoming { "+" } else { "-" }
                                                                "{format_bch_unit(abs_sats, unit)}"
                                                            }
                                                            if let Some(ref f) = fiat {
                                                                div { class: "text-[10px] text-muted-foreground tabular-nums",
                                                                    "≈ {f}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                        onclick: move |_| {
                                                            editing_tx_memo.set(Some((
                                                                txid_for_edit.clone(),
                                                                existing_memo.clone(),
                                                            )));
                                                        },
                                                        "Note"
                                                    }
                                                    a {
                                                        href: "{explorer_tx_url(&txid)}",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "p-1.5 rounded-lg border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground",
                                                        title: "View on block explorer",
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }

                                            if is_editing {
                                                {
                                                    let cur_val = editing_tx_memo
                                                        .read()
                                                        .as_ref()
                                                        .map(|(_, v)| v.clone())
                                                        .unwrap_or_default();
                                                    let txid_save = txid.clone();
                                                    let txid_edit = txid.clone();
                                                    rsx! {
                                                        div { class: "flex items-center gap-2 pt-1",
                                                            input {
                                                                r#type: "text",
                                                                class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                                placeholder: "Encrypted local note…",
                                                                value: "{cur_val}",
                                                                oninput: move |evt| {
                                                                    editing_tx_memo.set(Some((txid_edit.clone(), evt.value())));
                                                                },
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2.5 py-1.5 rounded-lg bg-emerald-600 text-white text-[11px] font-semibold cursor-pointer",
                                                                onclick: move |_| {
                                                                    let val = editing_tx_memo
                                                                        .peek()
                                                                        .as_ref()
                                                                        .map(|(_, v)| v.trim().to_string())
                                                                        .unwrap_or_default();
                                                                    let id = txid_save.clone();
                                                                    editing_tx_memo.set(None);
                                                                    spawn(async move {
                                                                        let opt = (!val.is_empty()).then_some(val);
                                                                        let _ = bch::set_tx_memo(&id, opt).await;
                                                                    });
                                                                },
                                                                "Save"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2 py-1.5 rounded-lg text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                                onclick: move |_| editing_tx_memo.set(None),
                                                                "Cancel"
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

            // ── Coin Control (UTXOs) ──
            if active_sub == ActivitySubTab::Coins {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Inspect individual unspent outputs, label or freeze coins from spending, and verify CashTokens protection."
                    }
                    if utxos.is_empty() {
                        p { class: "text-xs text-muted-foreground py-6 text-center",
                            "No unspent outputs (UTXOs) in this wallet."
                        }
                    } else {
                        div { class: "divide-y divide-border/70",
                            for u in utxos.iter() {
                                {
                                    let outpoint = u.outpoint_key();
                                    let outpoint_freeze = outpoint.clone();
                                    let outpoint_label = outpoint.clone();
                                    let is_frozen = frozen_outpoints.contains(&outpoint);
                                    let is_pending_spent = pending_spent_outpoints.contains(&outpoint);
                                    let is_immature = !u.is_mature(chain_tip);
                                    let label_text = utxo_labels.get(&outpoint).cloned().unwrap_or_default();
                                    let chain_idx = u.chain.as_u32();
                                    let path = format!("m/44'/145'/0'/{}/{}", chain_idx, u.hd_index);
                                    let is_editing = editing_utxo_label
                                        .read()
                                        .as_ref()
                                        .is_some_and(|(k, _)| k == &outpoint);
                                    rsx! {
                                        div {
                                            key: "utxo-{outpoint}",
                                            class: "py-3 space-y-2 text-xs",
                                            div { class: "flex flex-wrap items-start justify-between gap-2",
                                                div { class: "space-y-0.5 min-w-0",
                                                    div { class: "flex items-center gap-2 flex-wrap",
                                                        span { class: "font-mono font-bold text-foreground tabular-nums",
                                                            "{format_bch_unit(u.value_sats, unit)}"
                                                        }
                                                        span { class: "text-[10px] font-mono px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                                            "{path}"
                                                        }
                                                        if u.has_cashtokens {
                                                            span { class: "inline-flex items-center gap-1 text-[10px] px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 font-semibold",
                                                                ShieldIcon { class: "w-3 h-3".to_string() }
                                                                "CashTokens Protected"
                                                            }
                                                        }
                                                        if is_pending_spent {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 font-semibold",
                                                                "Pending spend"
                                                            }
                                                        }
                                                        if is_immature {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-semibold",
                                                                "Immature coinbase"
                                                            }
                                                        }
                                                        if is_frozen {
                                                            span { class: "inline-flex items-center gap-1 text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-semibold",
                                                                LockIcon { class: "w-3 h-3".to_string() }
                                                                "Frozen"
                                                            }
                                                        }
                                                        if !u.is_confirmed() {
                                                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 font-medium",
                                                                "0-conf"
                                                            }
                                                        }
                                                    }
                                                    p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                        "{truncate_mid(&u.txid, 14, 10)}:{u.vout} · {truncate_mid(&u.cashaddr, 18, 10)}"
                                                    }
                                                    if !label_text.is_empty() && !is_editing {
                                                        p { class: "text-[11px] text-foreground/90",
                                                            "Label: {label_text}"
                                                        }
                                                    }
                                                }
                                                div { class: "flex items-center gap-1.5 shrink-0",
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                        onclick: move |_| {
                                                            editing_utxo_label.set(Some((
                                                                outpoint_label.clone(),
                                                                label_text.clone(),
                                                            )));
                                                        },
                                                        "Label"
                                                    }
                                                    if !u.has_cashtokens && !is_pending_spent {
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                let key = outpoint_freeze.clone();
                                                                let next = !is_frozen;
                                                                spawn(async move {
                                                                    let _ = bch::set_utxo_frozen(&key, next).await;
                                                                });
                                                            },
                                                            if is_frozen { "Unfreeze" } else { "Freeze" }
                                                        }
                                                    }
                                                }
                                            }

                                            if is_editing {
                                                {
                                                    let cur_lbl = editing_utxo_label
                                                        .read()
                                                        .as_ref()
                                                        .map(|(_, v)| v.clone())
                                                        .unwrap_or_default();
                                                    let key_save = outpoint.clone();
                                                    let key_edit = outpoint.clone();
                                                    rsx! {
                                                        div { class: "flex items-center gap-2 pt-1",
                                                            input {
                                                                r#type: "text",
                                                                class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs text-foreground",
                                                                placeholder: "UTXO label (encrypted locally)…",
                                                                value: "{cur_lbl}",
                                                                oninput: move |evt| {
                                                                    editing_utxo_label.set(Some((key_edit.clone(), evt.value())));
                                                                },
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2.5 py-1.5 rounded-lg bg-emerald-600 text-white text-[11px] font-semibold cursor-pointer",
                                                                onclick: move |_| {
                                                                    let val = editing_utxo_label
                                                                        .peek()
                                                                        .as_ref()
                                                                        .map(|(_, v)| v.trim().to_string())
                                                                        .unwrap_or_default();
                                                                    let k = key_save.clone();
                                                                    editing_utxo_label.set(None);
                                                                    spawn(async move {
                                                                        let opt = (!val.is_empty()).then_some(val);
                                                                        let _ = bch::set_utxo_label(&k, opt).await;
                                                                    });
                                                                },
                                                                "Save"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-2 py-1.5 rounded-lg text-[11px] text-muted-foreground hover:text-foreground cursor-pointer",
                                                                onclick: move |_| editing_utxo_label.set(None),
                                                                "Cancel"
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
