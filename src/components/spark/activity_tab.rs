//! Filterable 3-State Payment Activity History Tab for `/sparkwallet`.

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::btc_explorer_tx_url;
use nostrblue_spark::{SparkPaymentDirection, SparkPaymentKind, SparkPaymentStatus};

use super::{format_btc_fiat, format_relative_ts, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::ExternalLinkIcon;
use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityFilter {
    All,
    Incoming,
    Outgoing,
    Pending,
}

#[component]
pub fn SparkActivityTab() -> Element {
    let store = SPARK_WALLET.resolve();
    let payments = store.payments().read().clone();

    let mut filter = use_signal(|| ActivityFilter::All);
    let mut expanded_id = use_signal(|| Option::<String>::None);

    let active_filter = *filter.read();
    let filtered: Vec<_> = payments
        .iter()
        .filter(|row| match active_filter {
            ActivityFilter::All => true,
            ActivityFilter::Incoming => row.direction == SparkPaymentDirection::Receive,
            ActivityFilter::Outgoing => row.direction == SparkPaymentDirection::Send,
            ActivityFilter::Pending => row.status == SparkPaymentStatus::Pending,
        })
        .cloned()
        .collect();

    rsx! {
        div { class: "space-y-4",
            // Filter pills
            div { class: "inline-flex flex-wrap items-center p-1 rounded-xl border border-border bg-card gap-1",
                for (f, label) in [
                    (ActivityFilter::All, "All"),
                    (ActivityFilter::Incoming, "Incoming"),
                    (ActivityFilter::Outgoing, "Outgoing"),
                    (ActivityFilter::Pending, "Pending"),
                ] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        class: if active_filter == f {
                            "px-3 py-1.5 rounded-lg bg-orange-600 text-white text-xs font-semibold cursor-pointer"
                        } else {
                            "px-3 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                        },
                        onclick: move |_| filter.set(f),
                        "{label}"
                    }
                }
            }

            section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5",
                if filtered.is_empty() {
                    p { class: "text-xs text-muted-foreground py-8 text-center",
                        "No matching Spark payments."
                    }
                } else {
                    div { class: "divide-y divide-border/70",
                        for row in filtered.iter() {
                            {
                                let row_id = row.id.clone();
                                let row_id_toggle = row.id.clone();
                                let is_expanded = expanded_id.read().as_deref() == Some(row.id.as_str());
                                let is_in = row.direction == SparkPaymentDirection::Receive;
                                let sign = if is_in { "+" } else { "-" };

                                let (amt_display, fiat_opt) = if let Some(ref tok_amt) = row.token_display_amount {
                                    let ticker = row.token_ticker.as_deref().unwrap_or("TOKEN");
                                    (format!("{sign}{tok_amt} {ticker}"), None)
                                } else {
                                    let sats = row.amount_sats.unwrap_or(0);
                                    (format!("{sign}{}", format_sats_exact(sats)), format_btc_fiat(sats))
                                };

                                let (status_cls, status_lbl) = match row.status {
                                    SparkPaymentStatus::Completed => (
                                        "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                        "Completed",
                                    ),
                                    SparkPaymentStatus::Pending => (
                                        "bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                        "Pending",
                                    ),
                                    SparkPaymentStatus::Failed => (
                                        "bg-destructive/12 text-destructive",
                                        "Failed",
                                    ),
                                };

                                let kind_lbl = match row.kind {
                                    SparkPaymentKind::Lightning => "Lightning",
                                    SparkPaymentKind::Spark => "Spark",
                                    SparkPaymentKind::Token => "Spark Token",
                                    SparkPaymentKind::Deposit => "BTC L1 Deposit",
                                    SparkPaymentKind::Withdraw => "BTC L1 Exit",
                                    SparkPaymentKind::Unknown => "Payment",
                                };

                                let headline = row
                                    .description
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .map(ToString::to_string)
                                    .or_else(|| row.lightning_address.clone())
                                    .or_else(|| row.conversion_label.clone())
                                    .or_else(|| row.destination_address.as_deref().map(|a| truncate_mid(a, 12, 8)))
                                    .unwrap_or_else(|| kind_lbl.to_string());

                                rsx! {
                                    div { key: "{row_id}", class: "py-3 space-y-2.5",
                                        button {
                                            r#type: "button",
                                            class: "w-full text-left flex items-start justify-between gap-3 cursor-pointer",
                                            onclick: move |_| {
                                                if expanded_id.peek().as_deref() == Some(row_id_toggle.as_str()) {
                                                    expanded_id.set(None);
                                                } else {
                                                    expanded_id.set(Some(row_id_toggle.clone()));
                                                }
                                            },
                                            div { class: "min-w-0 space-y-1",
                                                div { class: "flex flex-wrap items-center gap-1.5 text-xs",
                                                    span { class: "font-semibold text-foreground truncate max-w-[260px]",
                                                        "{headline}"
                                                    }
                                                    span { class: "px-1.5 py-0.5 rounded text-[10px] font-medium {status_cls}",
                                                        "{status_lbl}"
                                                    }
                                                    span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] font-medium",
                                                        "{kind_lbl}"
                                                    }
                                                }
                                                div { class: "flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground",
                                                    span { "{format_relative_ts(row.timestamp)}" }
                                                    if row.fees_sats > 0 {
                                                        span { "· Fee: {row.fees_sats} sats" }
                                                    }
                                                }
                                            }
                                            div { class: "text-right shrink-0 space-y-0.5",
                                                div {
                                                    class: if row.status == SparkPaymentStatus::Failed {
                                                        "text-xs font-mono font-semibold tabular-nums text-muted-foreground line-through"
                                                    } else if is_in {
                                                        "text-xs font-mono font-semibold tabular-nums text-emerald-600 dark:text-emerald-400"
                                                    } else {
                                                        "text-xs font-mono font-semibold tabular-nums text-foreground"
                                                    },
                                                    "{amt_display}"
                                                }
                                                if let Some(ref fiat) = fiat_opt {
                                                    div { class: "text-[11px] text-muted-foreground tabular-nums",
                                                        "≈ {fiat}"
                                                    }
                                                }
                                            }
                                        }

                                        if is_expanded {
                                            div { class: "rounded-xl border border-border/70 bg-muted/20 p-3 space-y-2 text-[11px]",
                                                if let Some(ref addr) = row.lightning_address {
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-muted-foreground shrink-0", "Lightning Address" }
                                                        span { class: "font-mono text-foreground truncate", "{addr}" }
                                                    }
                                                }
                                                if let Some(ref ph) = row.payment_hash {
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-muted-foreground shrink-0", "Payment Hash" }
                                                        div { class: "flex items-center gap-1.5 min-w-0",
                                                            span { class: "font-mono text-foreground truncate",
                                                                "{truncate_mid(ph, 12, 10)}"
                                                            }
                                                            CopyButton { value: ph.clone(), icon: true }
                                                        }
                                                    }
                                                }
                                                if let Some(ref pre) = row.preimage {
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-muted-foreground shrink-0", "Preimage (Proof)" }
                                                        div { class: "flex items-center gap-1.5 min-w-0",
                                                            span { class: "font-mono text-emerald-600 dark:text-emerald-400 truncate",
                                                                "{truncate_mid(pre, 12, 10)}"
                                                            }
                                                            CopyButton { value: pre.clone(), icon: true }
                                                        }
                                                    }
                                                }
                                                if let Some(ref inv) = row.invoice {
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-muted-foreground shrink-0", "Invoice" }
                                                        div { class: "flex items-center gap-1.5 min-w-0",
                                                            span { class: "font-mono text-foreground truncate",
                                                                "{truncate_mid(inv, 14, 10)}"
                                                            }
                                                            CopyButton { value: inv.clone(), icon: true }
                                                        }
                                                    }
                                                }
                                                if let Some(ref txid) = row.txid {
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-muted-foreground shrink-0", "Transaction" }
                                                        if matches!(row.kind, SparkPaymentKind::Deposit | SparkPaymentKind::Withdraw) {
                                                            a {
                                                                href: "{btc_explorer_tx_url(txid)}",
                                                                target: "_blank",
                                                                rel: "noopener noreferrer",
                                                                class: "inline-flex items-center gap-1 font-mono text-orange-600 dark:text-orange-400 hover:underline",
                                                                "{truncate_mid(txid, 10, 8)}"
                                                                ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                                            }
                                                        } else {
                                                            span { class: "font-mono text-foreground truncate",
                                                                "{truncate_mid(txid, 12, 10)}"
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
