//! Calm Home Tab for `/scruplewallet`:
//! - Active In-Flight Operations Strip (`ScrupleInFlightStrip`)
//! - Compact 3-State Nostr Tips Status Card (with 1-click Scan / Setup)
//! - Recent Activity Preview (top 5 rows -> "View all Activity →")

use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostrblue_scruple::ecash::EcashTxKind;
use nostrblue_scruple::FederationStatus;

use super::{format_scruple_unit, ScrupleInFlightStrip};
use crate::components::icons::{
    ArrowRightLineIcon, CheckCircleIcon, RefreshIcon, SparklesIcon,
};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::utils::format::format_relative_time_or;

#[component]
pub fn ScrupleHomeTab(
    on_open_activity: EventHandler<()>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let my_cfg = store.my_tip_config().read().clone();
    let prefs = store.prefs().read().clone();
    let pending_tips = store.pending_tips().read().clone();
    let feds = store.federations().read().clone();
    let ecash_history = store.ecash_history().read().clone();
    let l1_history = store.l1_history().read().clone();
    let attention_feds: Vec<_> = feds
        .iter()
        .filter(|f| {
            f.status == FederationStatus::Migrating || f.retired_tree_note_count > 0
        })
        .cloned()
        .collect();

    let mut scanning_tips = use_signal(|| false);
    let mut scan_notice = use_signal(|| Option::<String>::None);

    // True 3-state Nostr Tips badge (never lies when `my_tip_config` isn't published yet!).
    let (tip_badge_text, tip_badge_cls) = if my_cfg.is_some() {
        (
            "Published",
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
        )
    } else if prefs.tips_enabled {
        (
            "Not Published Yet",
            "bg-amber-500/12 text-amber-700 dark:text-amber-300",
        )
    } else {
        ("Disabled", "bg-muted text-muted-foreground")
    };

    // Build top 5 recent items across eCash + L1 for instant Home glanceability.
    #[derive(Clone)]
    struct RecentRow {
        key: String,
        title: String,
        subtitle: String,
        amount_grains: u64,
        incoming: bool,
        timestamp: u64,
    }
    let mut recent: Vec<RecentRow> = Vec::new();
    for tx in ecash_history.iter().take(8) {
        let (title, incoming) = match tx.kind {
            EcashTxKind::MintDeposit => ("Deposited to Spending", true),
            EcashTxKind::Receive => ("Received eCash", true),
            EcashTxKind::SendBearer => ("Sent Bearer eCash", false),
            EcashTxKind::SendTip => ("Sent Nostr Tip", false),
            EcashTxKind::MeltWithdraw => ("Withdrew to Saving", false),
            EcashTxKind::TreeMigration => ("Upgraded Mint Tree", false),
            EcashTxKind::Consolidation => ("Consolidated Notes", false),
            EcashTxKind::Reclaim => ("Reclaimed eCash", true),
            EcashTxKind::Restored => ("Restored from Key", true),
        };
        recent.push(RecentRow {
            key: format!("ec-{}", tx.id),
            title: title.to_string(),
            subtitle: if tx.memo.trim().is_empty() {
                "Spending".to_string()
            } else {
                tx.memo.clone()
            },
            amount_grains: tx.amount_grains,
            incoming,
            timestamp: tx.timestamp,
        });
    }
    for tx in l1_history.iter().take(6) {
        let incoming = tx.net_delta_grains >= 0;
        let abs_grains = tx.net_delta_grains.unsigned_abs();
        recent.push(RecentRow {
            key: format!("l1-{}", tx.txid),
            title: if incoming {
                "Received on Saving (L1)".to_string()
            } else {
                "Sent from Saving (L1)".to_string()
            },
            subtitle: if tx.confirmed {
                format!("Block #{}", tx.height.unwrap_or(0))
            } else {
                "Confirming in mempool".to_string()
            },
            amount_grains: abs_grains,
            incoming,
            timestamp: tx.timestamp.unwrap_or(0),
        });
    }
    recent.sort_compact_by_key(|a| std::cmp::Reverse(a.timestamp));
    recent.truncate(5);

    rsx! {
        div { class: "space-y-4",
            ScrupleInFlightStrip {}

            if !attention_feds.is_empty() {
                section { class: "rounded-2xl border border-amber-500/40 bg-amber-500/[0.06] p-4 flex flex-wrap items-center justify-between gap-3 text-xs",
                    div { class: "space-y-0.5 min-w-0",
                        p { class: "font-semibold text-amber-800 dark:text-amber-200",
                            "Mint Attention Needed ({attention_feds.len()})"
                        }
                        p { class: "text-muted-foreground",
                            "One or more joined federations are migrating or have retired commitment tree notes that should be upgraded or withdrawn."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-xl bg-amber-600 hover:bg-amber-700 text-white font-semibold cursor-pointer shrink-0",
                        onclick: move |_| on_open_settings.call(()),
                        "Review Mints"
                    }
                }
            }

            // ── Compact Nostr Tips Status Card ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 flex flex-wrap items-center justify-between gap-3",
                div { class: "space-y-1 min-w-0",
                    div { class: "flex items-center gap-2 flex-wrap",
                        SparklesIcon { class: "w-4 h-4 text-teal-500 shrink-0".to_string() }
                        h2 { class: "text-sm font-semibold text-foreground",
                            "Nostr Scruple Tips"
                        }
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium {tip_badge_cls}",
                            if my_cfg.is_some() {
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                            }
                            "{tip_badge_text}"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        if my_cfg.is_some() {
                            if prefs.tips_auto_claim {
                                "Auto-claiming incoming tips · {pending_tips.len()} recent tip(s) tracked."
                            } else {
                                "Manual claim mode · {pending_tips.len()} recent tip(s) tracked."
                            }
                        } else {
                            "Publish your post-quantum tip config (kind:10022) so others can tip your notes."
                        }
                    }
                    if let Some(ref msg) = *scan_notice.read() {
                        p { class: "text-[11px] text-teal-600 dark:text-teal-400", "{msg}" }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    if my_cfg.is_some() {
                        button {
                            r#type: "button",
                            disabled: *scanning_tips.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                scanning_tips.set(true);
                                scan_notice.set(None);
                                spawn(async move {
                                    match scruple::fetch_and_claim_incoming_tips().await {
                                        Ok(n) => scan_notice.set(Some(format!(
                                            "Checked relays ({n} newly claimed)."
                                        ))),
                                        Err(e) => scan_notice.set(Some(e)),
                                    }
                                    scanning_tips.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *scanning_tips.read() {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            "Scan Tips"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| on_open_settings.call(()),
                        if my_cfg.is_some() { "Manage" } else { "Enable Tips" }
                    }
                }
            }

            // ── Recent Activity Preview ──
            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
                div { class: "flex items-center justify-between gap-2",
                    h2 { class: "text-sm font-semibold text-foreground", "Recent Activity" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline cursor-pointer",
                        onclick: move |_| on_open_activity.call(()),
                        span { "View all" }
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }

                if recent.is_empty() {
                    div { class: "py-6 text-center space-y-1",
                        p { class: "text-sm font-medium text-foreground", "No transactions yet" }
                        p { class: "text-xs text-muted-foreground",
                            "Receive Scruple on Saving (L1) or claim an eCash token on Spending to get started."
                        }
                    }
                } else {
                    div { class: "divide-y divide-border/60",
                        for row in recent {
                            div {
                                key: "{row.key}",
                                class: "py-2.5 flex items-center justify-between gap-3 text-xs",
                                div { class: "min-w-0",
                                    p { class: "font-medium text-foreground truncate", "{row.title}" }
                                    p { class: "text-[11px] text-muted-foreground truncate",
                                        "{row.subtitle}"
                                    }
                                }
                                div { class: "text-right shrink-0",
                                    p {
                                        class: if row.incoming {
                                            "font-mono font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums"
                                        } else {
                                            "font-mono font-semibold text-foreground tabular-nums"
                                        },
                                        if row.incoming { "+" } else { "-" }
                                        "{format_scruple_unit(row.amount_grains, unit)}"
                                    }
                                    if row.timestamp > 0 {
                                        p { class: "text-[10px] text-muted-foreground tabular-nums",
                                            "{format_relative_time_or(row.timestamp, \"just now\")}"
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
