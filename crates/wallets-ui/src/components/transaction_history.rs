use crate::components::icons::{
    ArrowUpIcon, ClockIcon, DownloadArrowIcon, SparklesIcon, TrashIcon, ZapIcon,
};
use crate::stores::cashu::{WalletHistoryStoreStoreExt, WALLET_HISTORY};
use crate::utils::format_relative_time_or;
use dioxus::prelude::*;
use nostr::nips::nip60::TransactionDirection;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, format_cashu_unit_label, normalize_cashu_unit,
};

#[component]
pub fn TransactionHistory() -> Element {
    let history = WALLET_HISTORY.resolve();
    if history.data().read().is_empty() {
        return rsx! {
            div { class: "bg-card border border-border/70 rounded-2xl p-8 text-center shadow-xs",
                div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto mb-3",
                    ClockIcon { class: "w-5 h-5".to_string() }
                }
                p { class: "text-sm font-semibold text-foreground", "No transactions yet" }
                p { class: "text-xs text-muted-foreground mt-1",
                    "Your NIP-60 wallet history will appear here."
                }
            }
        };
    }

    rsx! {
        div { class: "bg-card border border-border/70 rounded-2xl overflow-hidden shadow-xs",
            div { class: "divide-y divide-border/60",
                for item in history.data().read().iter() {
                    {
                        let is_incoming = matches!(item.direction, TransactionDirection::In);
                        let direction_text = if is_incoming { "Received" } else { "Sent" };
                        let direction_color = if is_incoming {
                            "text-emerald-600 dark:text-emerald-400"
                        } else {
                            "text-amber-600 dark:text-amber-400"
                        };
                        let icon_box = if is_incoming {
                            "bg-emerald-500/12 border-emerald-500/25 text-emerald-600 dark:text-emerald-400"
                        } else {
                            "bg-amber-500/12 border-amber-500/25 text-amber-600 dark:text-amber-400"
                        };
                        let amount_prefix = if is_incoming { "+" } else { "-" };
                        let timestamp_str = format_relative_time_or(item.created_at, "Unknown");
                        rsx! {
                            div { key: "{item.event_id}", class: "px-4 py-3.5 hover:bg-accent/40 transition",
                                div { class: "flex items-start justify-between gap-3",
                                    div { class: "flex items-start gap-3 flex-1 min-w-0",
                                        div { class: "w-9 h-9 rounded-xl border flex items-center justify-center shrink-0 mt-0.5 {icon_box}",
                                            if is_incoming {
                                                DownloadArrowIcon { class: "w-4 h-4".to_string() }
                                            } else {
                                                ArrowUpIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                        div { class: "flex-1 min-w-0",
                                            div { class: "text-sm font-semibold {direction_color}", "{direction_text}" }
                                            div { class: "text-xs text-muted-foreground mt-0.5", "{timestamp_str}" }
                                            if !item.created_tokens.is_empty()
                                                || !item.destroyed_tokens.is_empty()
                                                || !item.redeemed_events.is_empty()
                                            {
                                                div { class: "text-xs text-muted-foreground mt-2 space-y-1",
                                                    if !item.created_tokens.is_empty() {
                                                        div { class: "flex items-center gap-1.5",
                                                            SparklesIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                                                            span { "Created {item.created_tokens.len()} token event(s)" }
                                                        }
                                                    }
                                                    if !item.destroyed_tokens.is_empty() {
                                                        div { class: "flex items-center gap-1.5",
                                                            TrashIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                                            span { "Destroyed {item.destroyed_tokens.len()} token event(s)" }
                                                        }
                                                    }
                                                    if !item.redeemed_events.is_empty() {
                                                        div { class: "flex items-center gap-1.5",
                                                            ZapIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                                            span { "Redeemed {item.redeemed_events.len()} event(s)" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "text-right shrink-0",
                                        div { class: "font-bold text-base font-mono tabular-nums {direction_color}",
                                            "{amount_prefix}{format_cashu_amount(item.amount, &item.unit)}"
                                        }
                                        div { class: "text-xs text-muted-foreground",
                                            "{format_cashu_unit_label(&normalize_cashu_unit(&item.unit))}"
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
