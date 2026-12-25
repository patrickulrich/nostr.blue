//! In-Flight Operations, DSProof Danger Alerts, Stranded Tip Receipts, and Legacy Sweep Banners for `/bchwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::bch_uri::explorer_tx_url;

use super::{format_bch_unit, truncate_mid};
use crate::components::icons::{
    AlertTriangleIcon, ClockIcon, ExternalLinkIcon, KeyIcon, RefreshIcon, ShieldIcon,
};
use crate::stores::bch::{self, BchWalletStoreStoreExt, BCH_WALLET};

#[component]
pub fn BchInFlightStrip() -> Element {
    let store = BCH_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let pending = store.pending_outgoing().read().clone();
    let dsproofs = store.dsproofs().read().clone();
    let stranded = store.stranded_receipts().read().clone();
    let legacy_mnemonics_count = *store.legacy_bch_mnemonics_count().read();
    let has_legacy_tip_wallet = *store.has_legacy_tip_wallet_backup().read();

    let mut busy_key = use_signal(|| Option::<String>::None);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut tombstone_legacy = use_signal(|| false);

    if pending.is_empty()
        && dsproofs.is_empty()
        && stranded.is_empty()
        && legacy_mnemonics_count == 0
        && !has_legacy_tip_wallet
    {
        return rsx! {};
    }

    rsx! {
        div { class: "space-y-3",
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

                    if let Some(ref fb) = *feedback.read() {
                        match fb {
                            Ok(ok) => rsx! {
                                p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                            },
                            Err(err) => rsx! {
                                p { class: "text-xs text-destructive break-words", "{err}" }
                            },
                        }
                    }

                    for tx in pending.iter() {
                        {
                            let txid = tx.txid.clone();
                            let is_busy = busy_key.read().as_deref() == Some(txid.as_str());
                            rsx! {
                                div {
                                    key: "pend-{txid}",
                                    class: "rounded-xl border border-border/80 bg-muted/20 p-3 flex flex-wrap items-center justify-between gap-2 text-xs",
                                    div { class: "space-y-0.5 min-w-0",
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            span { class: "font-semibold text-foreground", "Outgoing BCH (0-conf)" }
                                            span { class: "font-mono font-bold text-emerald-600 dark:text-emerald-400 tabular-nums",
                                                "-{format_bch_unit(tx.amount_sats, unit)}"
                                            }
                                            span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                "fee: {tx.fee_sats} sats"
                                            }
                                        }
                                        p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                            "To: {truncate_mid(&tx.recipient_address, 18, 10)}"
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
            if legacy_mnemonics_count > 0 {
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
                    button {
                        r#type: "button",
                        disabled: busy_key.read().as_deref() == Some("sweep-archived"),
                        class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                        onclick: move |_| {
                            busy_key.set(Some("sweep-archived".to_string()));
                            feedback.set(None);
                            spawn(async move {
                                match bch::sweep_archived_legacy_bch_mnemonics().await {
                                    Ok(results) if results.is_empty() => {
                                        feedback.set(Some(Ok("No spendable BCH balance found on archived phrase(s).".to_string())));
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
                            "Tombstone old relay backup after successful sweep"
                        }
                        button {
                            r#type: "button",
                            disabled: busy_key.read().as_deref() == Some("sweep-legacy-tip"),
                            class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let should_tombstone = *tombstone_legacy.peek();
                                busy_key.set(Some("sweep-legacy-tip".to_string()));
                                feedback.set(None);
                                spawn(async move {
                                    match bch::sweep_legacy_nostr_tip_wallet(should_tombstone).await {
                                        Ok(res) => feedback.set(Some(Ok(format!(
                                            "Swept {} from legacy Nostr tip wallet (tx {})!",
                                            format_bch_unit(res.amount_sats, unit),
                                            truncate_mid(&res.txid, 10, 8)
                                        )))),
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
                    }
                }
            }
        }
    }
}
