//! In-Flight Operations, DSProof Danger Alerts, Stranded Tip Receipts, and Legacy Sweep Banners for `/bchwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::bch_types::PendingTxStatus;
use nostrblue_protocol::bch_uri::explorer_tx_url;

use super::{format_bch_unit, format_legacy_sweep_outcome, truncate_mid};
use crate::components::icons::{
    AlertTriangleIcon, ClockIcon, ExternalLinkIcon, KeyIcon, RefreshIcon, ShieldIcon,
};
use crate::stores::bch::{self, BchWalletStoreStoreExt, BCH_WALLET};

#[component]
pub fn BchInFlightStrip() -> Element {
    let store = BCH_WALLET.resolve();
    let prefs = store.prefs().read().clone();
    let unit = prefs.display_unit;
    let pending = store.pending_outgoing().read().clone();
    let dsproofs = store.dsproofs().read().clone();
    let stranded = store.stranded_receipts().read().clone();
    let legacy_mnemonics_count = *store.legacy_bch_mnemonics_count().read();
    let show_legacy_mnemonics =
        legacy_mnemonics_count > 0 && legacy_mnemonics_count > prefs.dismissed_legacy_mnemonics_count;
    let has_legacy_tip_wallet = *store.has_legacy_tip_wallet_backup().read();

    let mut busy_key = use_signal(|| Option::<String>::None);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut tombstone_legacy = use_signal(|| false);

    if pending.is_empty()
        && dsproofs.is_empty()
        && stranded.is_empty()
        && !show_legacy_mnemonics
        && !has_legacy_tip_wallet
        && feedback.read().is_none()
    {
        return rsx! {};
    }

    rsx! {
        div { class: "space-y-3",
            if let Some(ref fb) = *feedback.read() {
                div { class: "rounded-xl border border-border bg-card px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs",
                    match fb {
                        Ok(ok) => rsx! {
                            p { class: "text-emerald-600 dark:text-emerald-400 break-words", "{ok}" }
                        },
                        Err(err) => rsx! {
                            p { class: "text-destructive break-words", "{err}" }
                        },
                    }
                    button {
                        r#type: "button",
                        class: "text-[11px] text-muted-foreground hover:text-foreground shrink-0 cursor-pointer",
                        onclick: move |_| feedback.set(None),
                        "Dismiss"
                    }
                }
            }
            // ── Red DSProof Double-Spend Alerts ──
            if !dsproofs.is_empty() {
                section { class: "rounded-2xl border border-destructive/60 bg-destructive/10 p-4 space-y-2.5",
                    div { class: "flex items-center gap-2 text-destructive",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        h2 { class: "text-sm font-bold",
                            "Double-Spend Proof (DSProof) Alert"
                        }
                    }
                    p { class: "text-xs text-destructive/90 leading-relaxed",
                        "Fulcrum reported an active double-spend attempt on a 0-conf transaction. Do not treat affected 0-conf payments as settled until confirmed on-chain."
                    }
                    for dsp in dsproofs.iter() {
                        div {
                            key: "dsp-{dsp.txid}",
                            class: "flex flex-wrap items-center justify-between gap-2 rounded-xl border border-destructive/30 bg-background/80 px-3 py-2 text-xs",
                            div { class: "font-mono text-destructive break-all",
                                "tx: {truncate_mid(&dsp.txid, 12, 10)} · dsp: {truncate_mid(&dsp.dspid, 10, 8)}"
                            }
                            a {
                                href: "{explorer_tx_url(&dsp.txid)}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center gap-1 text-[11px] font-semibold text-destructive hover:underline",
                                "Explorer"
                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }
                }
            }

            // ── Pending Outgoing Broadcasts & Stranded Tip Receipts ──
            if !pending.is_empty() || !stranded.is_empty() {
                section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ClockIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                            h2 { class: "text-sm font-semibold text-foreground",
                                "In Progress"
                            }
                        }
                        span { class: "text-[11px] text-muted-foreground tabular-nums",
                            "{pending.len() + stranded.len()} active"
                        }
                    }

                    for tx in pending.iter() {
                        {
                            let txid = tx.txid.clone();
                            let is_ambiguous = tx.status != PendingTxStatus::BroadcastAccepted;
                            let is_sweep = tx.is_sweep;
                            let is_consolidation =
                                tx.is_self_consolidation || (!is_sweep && tx.amount_sats == 0);
                            let has_raw_hex = tx.raw_tx_hex.is_some();
                            let is_busy = busy_key.read().as_deref() == Some(txid.as_str());
                            let row_cls = if is_ambiguous {
                                "rounded-xl border border-amber-500/50 bg-amber-500/10 p-3 flex flex-wrap items-center justify-between gap-2 text-xs"
                            } else {
                                "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs"
                            };
                            let status_label = if is_sweep {
                                if is_ambiguous {
                                    "Incoming Sweep Uncertain"
                                } else {
                                    "Incoming Sweep (0-conf)"
                                }
                            } else if is_consolidation {
                                if is_ambiguous {
                                    "Consolidation Uncertain (Inputs Locked)"
                                } else {
                                    "Consolidating UTXOs (0-conf)"
                                }
                            } else if is_ambiguous {
                                "Broadcast Uncertain (Inputs Locked)"
                            } else {
                                "In Mempool (0-conf)"
                            };
                            let addr_prefix = if is_sweep || is_consolidation {
                                "Into"
                            } else {
                                "To"
                            };
                            rsx! {
                                div {
                                    key: "pend-{txid}",
                                    class: "{row_cls}",
                                    div { class: "space-y-0.5 min-w-0",
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            if is_ambiguous {
                                                span { class: "font-semibold text-amber-700 dark:text-amber-300",
                                                    "{status_label}"
                                                }
                                            } else {
                                                span { class: "font-semibold text-foreground",
                                                    "{status_label}"
                                                }
                                            }
                                            if is_sweep {
                                                span { class: "font-mono font-bold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                                    "+{format_bch_unit(tx.amount_sats, unit)}"
                                                }
                                            } else if !is_consolidation {
                                                span { class: "font-mono font-bold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                                    "-{format_bch_unit(tx.amount_sats, unit)}"
                                                }
                                            }
                                            span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                "fee: {tx.fee_sats} sats"
                                            }
                                        }
                                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                            "{addr_prefix}: {truncate_mid(&tx.recipient_address, 18, 10)}"
                                        }
                                        if is_ambiguous {
                                            p { class: "text-[11px] text-amber-700/90 dark:text-amber-300/90",
                                                if is_sweep {
                                                    "Network timed out during sweep broadcast. Check Fulcrum status or rebroadcast to settle incoming funds."
                                                } else {
                                                    "Network timed out during broadcast. Inputs stay locked to prevent double-spend until confirmed, rebroadcast, or verified absent."
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-1.5 shrink-0",
                                        a {
                                            href: "{explorer_tx_url(&txid)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-0.5 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground",
                                            "Tx"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                        {
                                            let key_for_btn = txid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_busy,
                                                    class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        busy_key.set(Some(key_for_btn.clone()));
                                                        feedback.set(None);
                                                        spawn(async move {
                                                            match bch::sync_wallet().await {
                                                                Ok(()) => feedback.set(Some(Ok("Synced with Fulcrum".to_string()))),
                                                                Err(e) => feedback.set(Some(Err(e))),
                                                            }
                                                            busy_key.set(None);
                                                        });
                                                    },
                                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                                    "Check"
                                                }
                                            }
                                        }
                                        if is_ambiguous && has_raw_hex {
                                            {
                                                let txid_rebroadcast = txid.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_busy,
                                                        class: "px-2.5 py-1 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let id = txid_rebroadcast.clone();
                                                            busy_key.set(Some(id.clone()));
                                                            feedback.set(None);
                                                            spawn(async move {
                                                                match bch::rebroadcast_pending_bch_tx(&id).await {
                                                                    Ok(accepted) => feedback.set(Some(Ok(format!(
                                                                        "Transaction {} accepted by Fulcrum!",
                                                                        truncate_mid(&accepted, 10, 8)
                                                                    )))),
                                                                    Err(e) => feedback.set(Some(Err(e))),
                                                                }
                                                                busy_key.set(None);
                                                            });
                                                        },
                                                        "Rebroadcast"
                                                    }
                                                }
                                            }
                                        }
                                        if is_ambiguous {
                                            {
                                                let txid_release = txid.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_busy,
                                                        class: "px-2 py-1 rounded-lg border border-amber-500/50 bg-background hover:bg-accent text-[11px] font-medium text-amber-700 dark:text-amber-300 cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let id = txid_release.clone();
                                                            busy_key.set(Some(id.clone()));
                                                            feedback.set(None);
                                                            spawn(async move {
                                                                match bch::release_ambiguous_bch_tx(&id).await {
                                                                    Ok(true) => feedback.set(Some(Ok(
                                                                        "Confirmed absent on Fulcrum — spend locks safely released.".to_string()
                                                                    ))),
                                                                    Ok(false) => feedback.set(Some(Ok(
                                                                        "Transaction was found on Fulcrum and marked In Mempool (locks retained).".to_string()
                                                                    ))),
                                                                    Err(e) => feedback.set(Some(Err(e))),
                                                                }
                                                                busy_key.set(None);
                                                            });
                                                        },
                                                        "Release Locks"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    for sr in stranded.iter() {
                        {
                            let sr_clone = sr.clone();
                            let txid = sr.txid.clone();
                            let txid_dismiss = sr.txid.clone();
                            let is_busy = busy_key.read().as_deref() == Some(txid.as_str());
                            rsx! {
                                div {
                                    key: "stranded-{txid}",
                                    class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 space-y-2 text-xs",
                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                        div { class: "space-y-0.5",
                                            p { class: "font-semibold text-foreground",
                                                "Unpublished Nostr Tip Receipt ({format_bch_unit(sr.amount_sats, unit)})"
                                            }
                                            p { class: "text-[11px] text-muted-foreground",
                                                "Your BCH transaction already broadcast on-chain, but publishing the Nostr receipt failed. Retry without re-spending BCH."
                                            }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            a {
                                                href: "{explorer_tx_url(&txid)}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "inline-flex items-center gap-0.5 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground",
                                                "Tx"
                                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: is_busy,
                                                class: "px-2.5 py-1 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    let rec = sr_clone.clone();
                                                    busy_key.set(Some(rec.txid.clone()));
                                                    feedback.set(None);
                                                    spawn(async move {
                                                        match bch::retry_stranded_tip_receipt(&rec).await {
                                                            Ok(_) => feedback.set(Some(Ok("Tip receipt published to Nostr relays!".to_string()))),
                                                            Err(e) => feedback.set(Some(Err(e))),
                                                        }
                                                        busy_key.set(None);
                                                    });
                                                },
                                                if is_busy { "Publishing…" } else { "Retry Publishing Receipt" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-1 rounded-lg text-[11px] text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                                onclick: move |_| {
                                                    let id = txid_dismiss.clone();
                                                    spawn(async move {
                                                        let _ = bch::clear_stranded_receipt(&id).await;
                                                    });
                                                },
                                                "Dismiss"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Archived 12-word -> 24-word Funding Key Sweep Banner ──
            if show_legacy_mnemonics {
                section { class: "rounded-2xl border border-emerald-500/35 bg-emerald-500/8 p-4 flex flex-wrap items-center justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        KeyIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-0.5 text-xs",
                            p { class: "font-semibold text-foreground",
                                "Prior Funding Recovery Phrase Archived ({legacy_mnemonics_count})"
                            }
                            p { class: "text-muted-foreground leading-relaxed",
                                "When you upgraded your Funding Key, your previous phrase was archived locally so any remaining Bitcoin Cash can be swept cleanly into your active wallet."
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            disabled: busy_key.read().as_deref() == Some("sweep-archived"),
                            class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                busy_key.set(Some("sweep-archived".to_string()));
                                feedback.set(None);
                                spawn(async move {
                                    match bch::sweep_archived_legacy_bch_mnemonics().await {
                                        Ok(results) if results.is_empty() => {
                                            feedback.set(Some(Ok("No spendable BCH balance found on archived phrase(s). You can safely dismiss this banner.".to_string())));
                                        }
                                        Ok(results) => {
                                            let total: u64 = results.iter().map(|r| r.amount_sats).sum();
                                            feedback.set(Some(Ok(format!(
                                                "Swept {} across {} transaction(s) into your active BCH wallet!",
                                                format_bch_unit(total, unit),
                                                results.len()
                                            ))));
                                        }
                                        Err(e) => feedback.set(Some(Err(e))),
                                    }
                                    busy_key.set(None);
                                });
                            },
                            if busy_key.read().as_deref() == Some("sweep-archived") {
                                "Checking & Sweeping…"
                            } else {
                                "Check & Sweep Archived BCH"
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                bch::dismiss_archived_legacy_bch_mnemonics();
                            },
                            "Dismiss"
                        }
                    }
                }
            }

            // ── Opt-In Legacy Encrypted Nostr Tip Wallet Sweep Banner ──
            if has_legacy_tip_wallet {
                section { class: "rounded-2xl border border-amber-500/35 bg-amber-500/8 p-4 space-y-3",
                    div { class: "flex items-start gap-2.5",
                        ShieldIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-1 text-xs",
                            p { class: "font-semibold text-foreground",
                                "Legacy Encrypted Nostr BCH Tip Wallet Detected"
                            }
                            p { class: "text-muted-foreground leading-relaxed",
                                "An encrypted legacy tip-wallet backup (kind:30078) exists on relays for your pubkey. Click below to decrypt it on demand via your Nostr signer and sweep any spendable BCH straight into your HD wallet (the legacy WIF is never stored on disk)."
                            }
                        }
                    }
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        label { class: "inline-flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                            input {
                                r#type: "checkbox",
                                checked: *tombstone_legacy.read(),
                                onchange: move |evt| tombstone_legacy.set(evt.checked()),
                                class: "rounded border-border text-emerald-600 focus:ring-emerald-500",
                            }
                            "Tombstone old relay backup after sweep (or if 0 balance)"
                        }
                        div { class: "flex items-center gap-2 shrink-0",
                            button {
                                r#type: "button",
                                disabled: busy_key.read().as_deref() == Some("sweep-legacy-tip"),
                                class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let should_tombstone = *tombstone_legacy.peek();
                                    busy_key.set(Some("sweep-legacy-tip".to_string()));
                                    feedback.set(None);
                                    spawn(async move {
                                        match bch::sweep_legacy_nostr_tip_wallet(should_tombstone)
                                            .await
                                        {
                                            Ok(outcome) => feedback.set(Some(Ok(
                                                format_legacy_sweep_outcome(&outcome, unit),
                                            ))),
                                            Err(e) => feedback.set(Some(Err(e))),
                                        }
                                        busy_key.set(None);
                                    });
                                },
                                if busy_key.read().as_deref() == Some("sweep-legacy-tip") {
                                    "Decrypting & Sweeping…"
                                } else {
                                    "Decrypt & Sweep Legacy Tip Wallet"
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: busy_key.read().as_deref() == Some("sweep-legacy-tip"),
                                class: "px-2.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    bch::dismiss_legacy_nostr_tip_wallet();
                                },
                                "Dismiss"
                            }
                        }
                    }
                }
            }
        }
    }
}
