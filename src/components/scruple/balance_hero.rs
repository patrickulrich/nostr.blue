//! Combined eCash + On-Chain L1 Balance Hero & Alert Banners for `/scruplewallet`.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::{format_grains_exact, format_scruple_auto};

use crate::components::icons::{AlertTriangleIcon, ScrupleIcon, ShieldIcon, XIcon};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn ScrupleBalanceHero(on_open_ecash_tab: EventHandler<()>) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let ecash_unspent = *store.ecash_balance_grains().read();
    let ecash_pending = *store.ecash_pending_grains().read();
    let l1_spendable = *store.onchain_spendable_grains().read();
    let l1_immature = *store.onchain_immature_grains().read();
    let l1_frozen = *store.onchain_frozen_grains().read();
    let chain_height = *store.l1_chain_height().read();
    let proving = *store.proving_in_progress().read();
    let active_op = store.active_operation().read().clone();
    let cors_warning = store.cors_warning().read().clone();
    let last_error = store.last_error().read().clone();
    let dsproofs = store.l1_dsproofs().read().clone();
    let fed_count = store.federations().read().len();

    let total_grains = ecash_unspent.saturating_add(l1_spendable);

    rsx! {
        div { class: "space-y-3",
            // Main combined balance card
            div { class: "rounded-2xl border border-border bg-card p-5 sm:p-6 space-y-5",
                div { class: "flex flex-wrap items-start justify-between gap-3",
                    div { class: "space-y-1",
                        div { class: "flex items-center gap-2 text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            ScrupleIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400".to_string() }
                            span { "Total Scruple Balance" }
                        }
                        div { class: "text-3xl sm:text-4xl font-bold tracking-tight text-foreground font-mono",
                            "{format_scruple_auto(total_grains)}"
                        }
                        p { class: "text-xs font-mono text-muted-foreground",
                            "{format_grains_exact(total_grains)}"
                        }
                    }

                    div { class: "flex flex-wrap items-center gap-2",
                        if chain_height > 0 {
                            span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium border border-border bg-muted/40 text-muted-foreground",
                                ShieldIcon { class: "w-3 h-3 text-teal-500".to_string() }
                                "L1 #{chain_height}"
                            }
                        }
                        span { class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-medium border border-border bg-muted/40 text-muted-foreground",
                            "{fed_count} federation(s)"
                        }
                    }
                }

                // Dual-layer split tiles
                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                    div { class: "rounded-xl border border-teal-500/25 bg-teal-500/5 p-3.5 space-y-1",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-teal-700 dark:text-teal-300",
                                "SIP-0002 Private eCash"
                            }
                            if ecash_pending > 0 {
                                span { class: "text-[11px] font-mono text-amber-600 dark:text-amber-400",
                                    "{format_scruple_auto(ecash_pending)} pending"
                                }
                            }
                        }
                        div { class: "text-lg font-bold font-mono text-foreground",
                            "{format_scruple_auto(ecash_unspent)}"
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Instant tips, Marketplace & bearer tokens · Winterfell STARKs"
                        }
                    }

                    div { class: "rounded-xl border border-border bg-muted/25 p-3.5 space-y-1",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "L1 On-Chain (SQIsign)"
                            }
                            if l1_immature > 0 || l1_frozen > 0 {
                                span { class: "text-[11px] font-mono text-muted-foreground",
                                    if l1_frozen > 0 {
                                        "{format_scruple_auto(l1_frozen)} frozen"
                                    } else {
                                        "{format_scruple_auto(l1_immature)} immature"
                                    }
                                }
                            }
                        }
                        div { class: "text-lg font-bold font-mono text-foreground",
                            "{format_scruple_auto(l1_spendable)}"
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "Self-custodial HD UTXOs · Ownership-Proven FSS-RBF"
                        }
                    }
                }

                // Active STARK proving / background operation pill
                if proving || active_op.is_some() {
                    div { class: "flex items-center gap-2.5 px-3.5 py-2.5 rounded-xl border border-teal-500/30 bg-teal-500/10 text-xs text-teal-800 dark:text-teal-200",
                        div { class: "w-3.5 h-3.5 rounded-full border-2 border-teal-500 border-t-transparent animate-spin shrink-0" }
                        span { class: "font-medium",
                            if proving {
                                "Generating Winterfell FRI STARK proof (post-quantum zero-knowledge spend)…"
                            } else {
                                "{active_op.as_deref().unwrap_or(\"Working…\")}"
                            }
                        }
                    }
                }
            }

            // 0-conf Double-Spend Fraud Proof Alert Banner
            if !dsproofs.is_empty() {
                div { class: "rounded-xl border border-destructive/50 bg-destructive/10 p-4 flex items-start gap-3",
                    AlertTriangleIcon { class: "w-5 h-5 text-destructive shrink-0 mt-0.5".to_string() }
                    div { class: "space-y-1 text-xs",
                        p { class: "font-semibold text-destructive",
                            "Double-Spend Proof Alert ({dsproofs.len()} active)"
                        }
                        for dsp in dsproofs.iter().take(3) {
                            p { class: "text-foreground/90 font-mono break-all",
                                "Tx {dsp.original_txid} conflicts on outpoint {dsp.outpoint.height}:{dsp.outpoint.tx_index}:{dsp.outpoint.out_index}"
                            }
                        }
                    }
                }
            }

            // Browser Web WASM CORS Guidance Banner
            if let Some(ref cors_msg) = cors_warning {
                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        AlertTriangleIcon { class: "w-4.5 h-4.5 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5".to_string() }
                        div { class: "space-y-1.5 text-xs min-w-0",
                            p { class: "font-semibold text-amber-800 dark:text-amber-200",
                                "Browser CORS Blocked Federation / Electrum Request"
                            }
                            p { class: "text-muted-foreground break-words", "{cors_msg}" }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center px-2.5 py-1 rounded-lg bg-amber-500/20 hover:bg-amber-500/30 text-amber-900 dark:text-amber-100 font-medium transition cursor-pointer",
                                onclick: move |_| on_open_ecash_tab.call(()),
                                "Configure CORS Proxy in eCash Tab →"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss CORS warning",
                        class: "p-1 rounded-lg hover:bg-accent text-muted-foreground shrink-0 cursor-pointer",
                        onclick: move |_| scruple::clear_error_banners(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            } else if let Some(ref err_msg) = last_error {
                div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-3.5 flex items-start justify-between gap-3",
                    div { class: "flex items-start gap-2.5 min-w-0 text-xs",
                        AlertTriangleIcon { class: "w-4 h-4 text-destructive shrink-0 mt-0.5".to_string() }
                        p { class: "text-destructive break-words", "{err_msg}" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Dismiss error",
                        class: "p-1 rounded-lg hover:bg-accent text-muted-foreground shrink-0 cursor-pointer",
                        onclick: move |_| scruple::clear_error_banners(),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
        }
    }
}
