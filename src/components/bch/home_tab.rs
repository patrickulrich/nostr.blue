//! Home Tab for `/bchwallet`: Profile BCH Tip Readiness Card, UTXO Consolidation Hint, and Recent Activity.

use dioxus::prelude::*;
use nostrblue_protocol::bch_uri::explorer_tx_url;

use super::{format_bch_fiat, format_bch_unit, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, BchIcon, CheckCircleIcon, ExternalLinkIcon, RefreshIcon,
};
use crate::stores::auth_store;
use crate::stores::bch::{self, BchWalletStoreStoreExt, BCH_WALLET};

#[component]
pub fn BchHomeTab(
    on_open_activity: EventHandler<()>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let store = BCH_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let prefs = store.prefs().read().clone();
    let published_tip_addr = store.published_tip_address().read().clone();
    let current_recv = store.current_receive_address().read().clone();
    let history = store.history().read().clone();
    let dsproofs = store.dsproofs().read().clone();
    let needs_consolidation = *store.needs_consolidation_hint().read();
    let utxo_count = *store.utxo_count().read();

    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    // Auto-query our own 3-layer relay readiness on mount so status pills populate immediately.
    {
        let pk_for_probe = my_pk.clone();
        use_effect(use_reactive!(|pk_for_probe| {
            if !pk_for_probe.is_empty() && bch::peek_recipient_info(&pk_for_probe).is_none() {
                bch::queue_bch_address_request(pk_for_probe.clone());
            }
        }));
    }
    let my_discovery = if !my_pk.is_empty() {
        bch::get_recipient_info_tracked(&my_pk)
    } else {
        None
    };

    let mut publishing = use_signal(|| false);
    let mut consolidating = use_signal(|| false);
    let mut action_msg = use_signal(|| Option::<Result<String, String>>::None);

    let has_10133 = my_discovery.as_ref().is_some_and(|d| d.has_nip_a3);
    let has_30078 = my_discovery.as_ref().is_some_and(|d| d.has_legacy_30078);
    let has_kind0 = my_discovery.as_ref().is_some_and(|d| d.has_kind0);
    let published_on_nostr = my_discovery
        .as_ref()
        .and_then(|d| d.primary_address())
        .map(str::to_string)
        .or_else(|| prefs.last_published_address.clone());

    let candidate_addr = published_tip_addr
        .clone()
        .or_else(|| current_recv.clone());

    rsx! {
        div { class: "space-y-4",
            if let Some(ref msg) = *action_msg.read() {
                match msg {
                    Ok(ok) => rsx! {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                            "{ok}"
                        }
                    },
                    Err(err) => rsx! {
                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive break-words",
                            "{err}"
                        }
                    },
                }
            }

            // ── Profile BCH Tip Readiness Card ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3.5",
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-2",
                        BchIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Profile BCH Tip Readiness"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer",
                        onclick: move |_| on_open_settings.call(()),
                        "Tip & Interop Settings"
                    }
                }

                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Publish your Bitcoin Cash receiving address to Nostr so people can send you instant sub-cent BCH tips from nostr.blue and across the Nostr BCH ecosystem."
                }

                // 3-layer status pills
                div { class: "flex flex-wrap items-center gap-2 text-[11px]",
                    span {
                        class: if has_10133 {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 font-medium"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium"
                        },
                        if has_10133 {
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                        }
                        "NIP-A3 (kind:10133)"
                    }
                    span {
                        class: if has_30078 {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 font-medium"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium"
                        },
                        if has_30078 {
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                        }
                        "Legacy App Data (kind:30078)"
                    }
                    span {
                        class: if has_kind0 {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 font-medium"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted text-muted-foreground border border-border font-medium"
                        },
                        if has_kind0 {
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                        }
                        "Profile Metadata (kind:0)"
                    }
                }

                if let Some(ref addr) = published_on_nostr {
                    div { class: "flex items-center justify-between gap-2 rounded-xl border border-border/80 bg-muted/25 px-3 py-2",
                        span { class: "text-xs font-mono text-foreground truncate",
                            "{addr}"
                        }
                        CopyButton {
                            value: addr.clone(),
                            label: Some("Copy".to_string()),
                            icon: true,
                        }
                    }
                }

                div { class: "flex flex-wrap items-center gap-2",
                    {
                        let addr_to_pub = candidate_addr.clone();
                        let sync_legacy = prefs.legacy_interop_writes;
                        rsx! {
                            button {
                                r#type: "button",
                                disabled: *publishing.read() || addr_to_pub.is_none(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let Some(addr) = addr_to_pub.clone() else {
                                        return;
                                    };
                                    publishing.set(true);
                                    action_msg.set(None);
                                    spawn(async move {
                                        match bch::publish_my_bch_address(&addr, Some(sync_legacy)).await {
                                            Ok(published) => action_msg.set(Some(Ok(format!(
                                                "Profile ready for BCH tips: {}",
                                                truncate_mid(&published, 20, 10)
                                            )))),
                                            Err(e) => action_msg.set(Some(Err(e))),
                                        }
                                        publishing.set(false);
                                    });
                                },
                                if *publishing.read() {
                                    "Publishing…"
                                } else if published_on_nostr.is_some() {
                                    "Re-Sync Published Tip Address"
                                } else {
                                    "Make Profile Ready for BCH Tips"
                                }
                            }
                        }
                    }
                    {
                        let pk_check = my_pk.clone();
                        rsx! {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                                onclick: move |_| {
                                    let pk = pk_check.clone();
                                    spawn(async move {
                                        let _ = bch::fetch_recipient_bch_info(&pk, true).await;
                                    });
                                },
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Check Relay Status"
                            }
                        }
                    }
                }
            }

            // ── UTXO Consolidation Hint Banner (>25 micro-tip UTXOs) ──
            if needs_consolidation {
                section { class: "rounded-2xl border border-emerald-500/30 bg-emerald-500/8 p-4 flex flex-wrap items-center justify-between gap-3",
                    div { class: "space-y-0.5 text-xs",
                        p { class: "font-semibold text-foreground",
                            "Many small tip UTXOs detected ({utxo_count})"
                        }
                        p { class: "text-muted-foreground leading-relaxed",
                            "Consolidate up to 100 small spendable UTXOs into one clean output (~1 sat/B, CashTokens & frozen UTXOs stay untouched)."
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: *consolidating.read(),
                        class: "px-3.5 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                        onclick: move |_| {
                            consolidating.set(true);
                            action_msg.set(None);
                            spawn(async move {
                                match bch::consolidate_utxos().await {
                                    Ok(res) => action_msg.set(Some(Ok(format!(
                                        "Consolidated {} (fee: {} sats, tx {})",
                                        format_bch_unit(res.amount_sats, unit),
                                        res.fee_sats,
                                        truncate_mid(&res.txid, 10, 8)
                                    )))),
                                    Err(e) => action_msg.set(Some(Err(e))),
                                }
                                consolidating.set(false);
                            });
                        },
                        if *consolidating.read() { "Consolidating…" } else { "Consolidate Small UTXOs" }
                    }
                }
            }

            // ── Compact Recent Activity ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground", "Recent Activity" }
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer",
                        onclick: move |_| on_open_activity.call(()),
                        "View All & Coin Control"
                    }
                }

                if history.is_empty() {
                    p { class: "text-xs text-muted-foreground py-4 text-center",
                        "No Bitcoin Cash transactions yet. Share your Receive address or publish your Nostr tip address to get started."
                    }
                } else {
                    div { class: "divide-y divide-border/70",
                        for tx in history.iter().take(6) {
                            {
                                let txid = tx.txid.clone();
                                let is_incoming = tx.net_delta_sats >= 0;
                                let abs_sats = tx.net_delta_sats.unsigned_abs();
                                let has_dsp = dsproofs.iter().any(|d| d.txid == txid);
                                let fiat = format_bch_fiat(abs_sats);
                                rsx! {
                                    div {
                                        key: "home-tx-{txid}",
                                        class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "font-semibold text-foreground",
                                                    if is_incoming { "Received" } else { "Sent" }
                                                }
                                                if has_dsp {
                                                    span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-destructive/15 text-destructive text-[10px] font-semibold",
                                                        AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                                        "DSProof"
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
                                            }
                                            if let Some(ref memo) = tx.memo {
                                                p { class: "text-[11px] text-muted-foreground truncate",
                                                    "{memo}"
                                                }
                                            } else {
                                                p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                    "{truncate_mid(&txid, 12, 10)}"
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2 shrink-0",
                                            div { class: "text-right",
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
                                            a {
                                                href: "{explorer_tx_url(&txid)}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "p-1.5 rounded-lg border border-border/70 bg-background hover:bg-accent text-muted-foreground hover:text-foreground",
                                                title: "Open in block explorer",
                                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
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
