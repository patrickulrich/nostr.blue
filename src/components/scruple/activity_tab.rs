//! Unified Chronological Activity Ledger for `/scruplewallet`:
//! Merges Spending (eCash + Nostr Tips) and Saving (L1 Electrum) history, deduplicates
//! internal bridge transfers by `l1_txid`, renders Nostr counterparty avatars, and opens
//! a structured Detail `Modal` with explorer links.

use std::collections::HashSet;

use dioxus::prelude::*;
use nostrblue_protocol::scruple_tips::format_grains_exact;
use nostrblue_protocol::scruple_uri::explorer_tx_url;
use nostrblue_scruple::ecash::EcashTxKind;
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use super::{format_scruple_unit, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{ExternalLinkIcon, SearchIcon};
use crate::components::UserAvatar;
use crate::stores::profiles;
use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use crate::utils::format::format_relative_time_or;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityFilter {
    All,
    Spending,
    Saving,
    Tips,
    Move,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UnifiedActivityItem {
    key: String,
    title: String,
    category: ActivityFilter,
    layer_badge: &'static str,
    amount_grains: u64,
    fee_grains: u64,
    incoming: bool,
    timestamp: u64,
    memo: String,
    reference: Option<String>,
    l1_txid: Option<String>,
    counterparty_pubkey: Option<String>,
}

#[component]
pub fn ScrupleActivityTab() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let ecash_history = store.ecash_history().read().clone();
    let l1_history = store.l1_history().read().clone();

    let mut filter = use_signal(|| ActivityFilter::All);
    let mut query = use_signal(String::new);
    let mut detail_open = use_signal(|| false);
    let mut selected_item = use_signal(|| Option::<UnifiedActivityItem>::None);

    // Collect L1 txids already represented on eCash bridge rows to avoid showing duplicates.
    let mut bridge_txids: HashSet<String> = HashSet::new();
    let mut items: Vec<UnifiedActivityItem> = Vec::new();

    for tx in &ecash_history {
        let is_64_hex = tx
            .reference
            .as_deref()
            .is_some_and(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()));
        if matches!(tx.kind, EcashTxKind::MintDeposit | EcashTxKind::MeltWithdraw)
            && is_64_hex
            && let Some(ref r) = tx.reference
        {
            bridge_txids.insert(r.to_ascii_lowercase());
        }

        let (title, category, incoming) = match tx.kind {
            EcashTxKind::MintDeposit => ("Deposit to Spending", ActivityFilter::Move, true),
            EcashTxKind::Receive if tx.counterparty_pubkey.is_some() => {
                ("Received Nostr Tip", ActivityFilter::Tips, true)
            }
            EcashTxKind::Receive => ("Received eCash", ActivityFilter::Spending, true),
            EcashTxKind::SendBearer => ("Sent Bearer eCash", ActivityFilter::Spending, false),
            EcashTxKind::SendTip => ("Sent Nostr Tip", ActivityFilter::Tips, false),
            EcashTxKind::MeltWithdraw => ("Withdraw to Saving", ActivityFilter::Move, false),
            EcashTxKind::TreeMigration => ("Upgraded Mint Tree", ActivityFilter::Spending, false),
            EcashTxKind::Consolidation => ("Consolidated Notes", ActivityFilter::Spending, false),
            EcashTxKind::Reclaim => ("Reclaimed eCash", ActivityFilter::Spending, true),
            EcashTxKind::Restored => ("Restored from 24-Word Key", ActivityFilter::Spending, true),
        };
        items.push(UnifiedActivityItem {
            key: format!("ec-{}", tx.id),
            title: title.to_string(),
            category,
            layer_badge: "Spending",
            amount_grains: tx.amount_grains,
            fee_grains: tx.fee_grains,
            incoming,
            timestamp: tx.timestamp,
            memo: tx.memo.clone(),
            reference: tx.reference.clone(),
            l1_txid: is_64_hex
                .then(|| tx.reference.clone())
                .flatten()
                .filter(|_| matches!(tx.kind, EcashTxKind::MintDeposit | EcashTxKind::MeltWithdraw)),
            counterparty_pubkey: tx.counterparty_pubkey.clone(),
        });
    }

    for tx in &l1_history {
        if bridge_txids.contains(&tx.txid.to_ascii_lowercase()) {
            continue;
        }
        let incoming = tx.net_delta_grains >= 0;
        let abs_grains = tx.net_delta_grains.unsigned_abs();
        items.push(UnifiedActivityItem {
            key: format!("l1-{}", tx.txid),
            title: if incoming {
                "Received on Saving (L1)".to_string()
            } else {
                "Sent from Saving (L1)".to_string()
            },
            category: ActivityFilter::Saving,
            layer_badge: "Saving",
            amount_grains: abs_grains,
            fee_grains: 0,
            incoming,
            timestamp: tx.timestamp.unwrap_or(0),
            memo: if tx.confirmed {
                format!("Confirmed in block #{}", tx.height.unwrap_or(0))
            } else {
                "Pending mempool confirmation".to_string()
            },
            reference: Some(tx.txid.clone()),
            l1_txid: Some(tx.txid.clone()),
            counterparty_pubkey: None,
        });
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));

    // Prefetch Nostr profiles for counterparty pubkeys visible in Activity.
    let counterparties: Vec<String> = items
        .iter()
        .filter_map(|i| i.counterparty_pubkey.clone())
        .take(20)
        .collect();
    use_effect(use_reactive!(|counterparties| {
        for pk in counterparties.iter() {
            if profiles::get_profile(pk).is_none() {
                profiles::queue_profile_request(pk.clone());
            }
        }
    }));

    let q_lower = query.read().trim().to_ascii_lowercase();
    let active_filter = *filter.read();
    let filtered: Vec<UnifiedActivityItem> = items
        .into_iter()
        .filter(|item| {
            let cat_ok = active_filter == ActivityFilter::All || item.category == active_filter;
            if !cat_ok {
                return false;
            }
            if q_lower.is_empty() {
                return true;
            }
            item.title.to_ascii_lowercase().contains(&q_lower)
                || item.memo.to_ascii_lowercase().contains(&q_lower)
                || item
                    .reference
                    .as_deref()
                    .is_some_and(|r| r.to_ascii_lowercase().contains(&q_lower))
                || item
                    .counterparty_pubkey
                    .as_deref()
                    .is_some_and(|p| p.to_ascii_lowercase().contains(&q_lower))
        })
        .collect();

    rsx! {
        section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div { class: "flex items-center gap-1.5 flex-wrap",
                    for (f, label) in [
                        (ActivityFilter::All, "All"),
                        (ActivityFilter::Spending, "Spending"),
                        (ActivityFilter::Saving, "Saving"),
                        (ActivityFilter::Tips, "Tips"),
                        (ActivityFilter::Move, "Move"),
                    ] {
                        {
                            let selected = active_filter == f;
                            rsx! {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if selected {
                                        "px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-full border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| filter.set(f),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
                div { class: "relative w-full sm:w-56",
                    SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2".to_string() }
                    input {
                        r#type: "text",
                        class: "w-full pl-8 pr-3 py-1.5 rounded-xl border border-border bg-background text-xs text-foreground",
                        placeholder: "Search memo or txid…",
                        value: "{query.read()}",
                        oninput: move |evt| query.set(evt.value()),
                    }
                }
            }

            if filtered.is_empty() {
                p { class: "py-8 text-center text-xs text-muted-foreground",
                    "No matching activity found."
                }
            } else {
                div { class: "divide-y divide-border/60",
                    for item in filtered {
                        {
                            let item_click = item.clone();
                            let cp_meta = item
                                .counterparty_pubkey
                                .as_deref()
                                .and_then(profiles::get_profile_tracked);
                            let cp_name = item.counterparty_pubkey.as_deref().map(|pk| {
                                cp_meta
                                    .as_ref()
                                    .and_then(|m| {
                                        m.display_name
                                            .as_deref()
                                            .or(m.name.as_deref())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                    })
                                    .unwrap_or_else(|| truncate_mid(pk, 8, 6))
                            });
                            let cp_pic = cp_meta.and_then(|m| m.picture);
                            rsx! {
                                button {
                                    key: "{item.key}",
                                    r#type: "button",
                                    class: "w-full py-3 flex items-center justify-between gap-3 text-left hover:bg-accent/40 px-2 -mx-2 rounded-xl transition cursor-pointer",
                                    onclick: move |_| {
                                        selected_item.set(Some(item_click.clone()));
                                        detail_open.set(true);
                                    },
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        if let Some(ref pk) = item.counterparty_pubkey {
                                            UserAvatar {
                                                picture: cp_pic,
                                                name: cp_name.clone().unwrap_or_default(),
                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                alt: cp_name.clone().unwrap_or_default(),
                                                author_pubkey: Some(pk.clone()),
                                            }
                                        }
                                        div { class: "min-w-0 space-y-0.5",
                                            div { class: "flex items-center gap-2",
                                                span { class: "text-xs font-semibold text-foreground truncate",
                                                    "{item.title}"
                                                }
                                                if let Some(ref name) = cp_name {
                                                    span { class: "text-[11px] text-teal-600 dark:text-teal-400 truncate",
                                                        "· {name}"
                                                    }
                                                }
                                                span { class: "px-1.5 py-0.2 rounded bg-muted text-muted-foreground text-[10px] font-medium shrink-0",
                                                    "{item.layer_badge}"
                                                }
                                            }
                                            if !item.memo.trim().is_empty() {
                                                p { class: "text-[11px] text-muted-foreground truncate", "{item.memo}" }
                                            }
                                        }
                                    }
                                    div { class: "text-right shrink-0",
                                        p {
                                            class: if item.incoming {
                                                "text-xs font-mono font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums"
                                            } else {
                                                "text-xs font-mono font-semibold text-foreground tabular-nums"
                                            },
                                            if item.incoming { "+" } else { "-" }
                                            "{format_scruple_unit(item.amount_grains, unit)}"
                                        }
                                        if item.timestamp > 0 {
                                            p { class: "text-[10px] text-muted-foreground tabular-nums",
                                                "{format_relative_time_or(item.timestamp, \"just now\")}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Transaction Detail Modal
            Modal {
                open: detail_open,
                title: Some("Transaction Details".to_string()),
                size: ModalSize::Md,
                on_close: move |_| detail_open.set(false),
                ModalBody {
                    if let Some(ref item) = *selected_item.read() {
                        div { class: "space-y-3 text-xs",
                            div { class: "flex items-center justify-between gap-2 pb-2 border-b border-border/60",
                                span { class: "font-semibold text-sm text-foreground", "{item.title}" }
                                span { class: "font-mono font-bold text-sm text-foreground tabular-nums",
                                    if item.incoming { "+" } else { "-" }
                                    "{format_scruple_unit(item.amount_grains, unit)}"
                                }
                            }
                            div { class: "flex items-center justify-between text-muted-foreground tabular-nums",
                                span { "Exact amount" }
                                span { class: "font-mono text-foreground", "{format_grains_exact(item.amount_grains)}" }
                            }
                            if item.fee_grains > 0 {
                                div { class: "flex items-center justify-between text-muted-foreground tabular-nums",
                                    span { "Fee" }
                                    span { class: "font-mono text-foreground", "{format_grains_exact(item.fee_grains)}" }
                                }
                            }
                            if !item.memo.trim().is_empty() {
                                div { class: "space-y-1",
                                    span { class: "text-muted-foreground block", "Memo" }
                                    p { class: "p-2.5 rounded-xl bg-muted/40 border border-border text-foreground break-words",
                                        "{item.memo}"
                                    }
                                }
                            }
                            if let Some(ref r) = item.reference {
                                div { class: "space-y-1",
                                    span { class: "text-muted-foreground block", "Reference / TXID" }
                                    div { class: "p-2.5 rounded-xl bg-muted/40 border border-border font-mono text-[11px] break-all",
                                        "{r}"
                                    }
                                    div { class: "flex items-center gap-2 pt-1",
                                        CopyButton {
                                            value: r.clone(),
                                            label: Some("Copy Reference".to_string()),
                                            icon: true,
                                        }
                                        if let Some(ref txid) = item.l1_txid {
                                            a {
                                                href: "{explorer_tx_url(txid)}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground",
                                                "View on Explorer"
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
