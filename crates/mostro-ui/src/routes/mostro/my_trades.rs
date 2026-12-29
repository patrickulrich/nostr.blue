//! Mostro My Trades hub (`/mostro/trades`).
//!
//! Smart trade buckets powered by `Trade::next_step`:
//! `Action Needed` · `Active` · `Disputed` · `Completed` · `Closed` · `All`,
//! plus `Active Daemon | All Daemons` toggle, live Restore / Sync, inline
//! search, Quick Relist, RFC-4180 formula-safe CSV export, and safe local
//! terminal-history cleanup.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    ArrowsExchangeIcon, CheckCircleIcon, DownloadArrowIcon, RefreshIcon, SearchIcon, TrashIcon,
};
use crate::components::mostro::trade_card_compact::TradeCardCompact;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{ClientInitializing, ConfirmModal};
use crate::hooks::{use_windowed_list_scoped, WindowConfig};
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::stores::mostro::{
    self,
    trade_store::{self, Trade, TradeRole, TradeStatus},
    MOSTRO_NODE_CONFIG,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TradeBucket {
    ActionNeeded,
    Active,
    Disputed,
    Completed,
    Closed,
    All,
}

fn trade_matches_bucket(
    t: &Trade,
    bucket: TradeBucket,
    now_secs: i64,
    requires_payer: bool,
) -> bool {
    match bucket {
        TradeBucket::All => true,
        TradeBucket::ActionNeeded => t.next_step(now_secs, requires_payer).is_user_action(),
        TradeBucket::Active => !t.status.is_terminal() && t.status != TradeStatus::Dispute,
        TradeBucket::Disputed => t.status == TradeStatus::Dispute,
        TradeBucket::Completed => t.status == TradeStatus::Success,
        TradeBucket::Closed => matches!(
            t.status,
            TradeStatus::Canceled
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
                | TradeStatus::Expired
        ),
    }
}

fn trade_matches_search(t: &Trade, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    t.order_id.to_ascii_lowercase().contains(query_lower)
        || t.fiat_code.to_ascii_lowercase().contains(query_lower)
        || t.fiat_amount.to_ascii_lowercase().contains(query_lower)
        || t.status.label().to_ascii_lowercase().contains(query_lower)
        || t.payment_methods
            .iter()
            .any(|pm| pm.to_ascii_lowercase().contains(query_lower))
}

/// Returns `true` iff `trade` can safely be deleted from local trade history
/// without breaking live active trades, active range-order child chains, or an
/// unexpired slashed-bond payout claim.
pub fn is_safe_to_delete_locally(trade: &Trade, all_trades: &[Trade], now_secs: i64) -> bool {
    trade.status.is_terminal()
        && !trade.has_unpaid_bond_claim(now_secs)
        && !trade_store::is_in_active_range_chain(trade, all_trades)
}

#[component]
pub fn MostroMyTrades() -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let mut heal_done_for_daemon = use_signal(|| Option::<String>::None);
    let mut show_all_daemons = use_signal(|| false);
    let mut active_bucket = use_signal(|| TradeBucket::All);
    let mut bucket_user_selected = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut syncing = use_signal(|| false);
    let mut clean_confirm_open = use_signal(|| false);

    use_mostro_back_dismiss(
        *clean_confirm_open.read(),
        EventHandler::new(move |_| clean_confirm_open.set(false)),
    );

    let daemon_trades = use_memo(move || Rc::new(trade_store::all_trades_for_daemon()));
    let all_trades_memo = use_memo(move || {
        let _v = *trade_store::TRADES_LIST_VERSION.read();
        Rc::new(trade_store::TRADES.read().clone())
    });

    // Self-heal once per active daemon if My Trades is empty.
    use_effect(move || {
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        if mostro::try_get().is_none() {
            return;
        }
        let Some(node_cfg) = mostro::try_get_node_config() else {
            return;
        };
        if !daemon_trades.read().is_empty() {
            return;
        }
        let active_daemon_pk = node_cfg.pubkey.clone();
        if heal_done_for_daemon.peek().as_deref() == Some(active_daemon_pk.as_str()) {
            return;
        }
        heal_done_for_daemon.set(Some(active_daemon_pk.clone()));
        let batch_size = node_cfg
            .max_orders_per_response
            .unwrap_or(10)
            .clamp(1, 25) as usize;
        spawn(async move {
            log::info!("My Trades is empty — attempting self-heal for daemon {active_daemon_pk}");
            let ledger = mostro::creation_ledger::CREATION_LEDGER.read().clone();
            let missing_uuids: Vec<uuid::Uuid> = ledger
                .iter()
                .filter(|entry| !entry.privacy_mode && entry.trade_index.is_some())
                .filter(|entry| {
                    entry.daemon_pubkey.is_empty()
                        || entry.daemon_pubkey.eq_ignore_ascii_case(&active_daemon_pk)
                })
                .filter(|entry| trade_store::find_by_order_id(&entry.order_id).is_none())
                .filter_map(|entry| uuid::Uuid::parse_str(&entry.order_id).ok())
                .collect();
            for chunk in missing_uuids.chunks(batch_size).take(3) {
                match mostro::restore::recover_orders_batch(chunk.to_vec()).await {
                    Ok(n) if n > 0 => {
                        log::info!("My Trades self-heal: recovered {n} order(s) in batch");
                    }
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("My Trades self-heal: batch recovery failed: {e}");
                        break;
                    }
                }
            }
            if !mostro::is_restore_in_progress()
                && let Err(e) = mostro::request_restore().await
            {
                log::warn!("My Trades self-heal: restore failed: {e}");
            }
        });
    });

    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let default_requires_payer = node_cfg
        .as_ref()
        .and_then(|c| c.payer_declaration_required)
        .unwrap_or(false);
    let requires_payer_for = |t: &Trade| -> bool {
        mostro::resolve_daemon_for_trade(t)
            .ok()
            .and_then(|r| r.config.payer_declaration_required)
            .unwrap_or(default_requires_payer)
    };
    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let viewing_all_daemons = *show_all_daemons.read();
    let all_snapshot: Rc<Vec<Trade>> = all_trades_memo.read().clone();
    let base_list: Vec<Trade> = if viewing_all_daemons {
        (*all_snapshot).clone()
    } else {
        (**daemon_trades.read()).clone()
    };
    let mut sorted = base_list;
    sorted.sort_compact_by(|a, b| {
        let a_act = a.next_step(now_secs, requires_payer_for(a)).is_user_action();
        let b_act = b.next_step(now_secs, requires_payer_for(b)).is_user_action();
        b_act.cmp(&a_act).then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    let has_trades = !sorted.is_empty();
    let restore_busy = mostro::is_restore_in_progress();

    let count_for = |b: TradeBucket| -> usize {
        sorted
            .iter()
            .filter(|t| trade_matches_bucket(t, b, now_secs, requires_payer_for(t)))
            .count()
    };
    let action_count = count_for(TradeBucket::ActionNeeded);
    let active_count = count_for(TradeBucket::Active);
    let disputed_count = count_for(TradeBucket::Disputed);
    let completed_count = count_for(TradeBucket::Completed);
    let closed_count = count_for(TradeBucket::Closed);
    let total_count = sorted.len();

    // Smart default bucket (`ActionNeeded` > `Active` > `All`) until the user
    // explicitly picks a bucket chip.
    let current_bucket = if *bucket_user_selected.read() {
        *active_bucket.read()
    } else if action_count > 0 {
        TradeBucket::ActionNeeded
    } else if active_count > 0 {
        TradeBucket::Active
    } else {
        TradeBucket::All
    };

    let q_lower = search_query.read().trim().to_ascii_lowercase();
    let visible: Vec<Trade> = sorted
        .iter()
        .filter(|t| trade_matches_bucket(t, current_bucket, now_secs, requires_payer_for(t)))
        .filter(|t| trade_matches_search(t, &q_lower))
        .cloned()
        .collect();
    let visible_for_export = visible.clone();

    let deletable_ids: Vec<String> = sorted
        .iter()
        .filter(|t| is_safe_to_delete_locally(t, &all_snapshot, now_secs))
        .map(|t| t.order_id.clone())
        .collect();
    let deletable_count = deletable_ids.len();

    let head_key = visible.first().map(|t| t.order_id.clone());
    let window = use_windowed_list_scoped(
        visible.len(),
        head_key,
        Some("mostro-my-trades-list".to_string()),
        WindowConfig::COMPACT,
    );

    let on_delete_single = use_callback(move |oid: String| {
        let dispute_id = mostro::find_by_order_id(&oid).and_then(|t| t.dispute_id);
        mostro::remove_trade(&oid);
        mostro::chat_log::delete_chat_for_trade(&oid, dispute_id.as_deref());
        mostro::chat_read_state::clear_for_trade(&oid, dispute_id.as_deref());
        spawn(async move {
            let _ = trade_store::publish().await;
            toast.info(
                "Removed from local history".to_string(),
                ToastOptions::new().duration(Duration::from_secs(2)),
            );
        });
    });

    let on_open_trade = use_callback(move |order_id: String| {
        let _ = nav.push(crate::route_paths::mostro_trade_detail(&(order_id)));
    });

    rsx! {
        div { class: "bg-background",
            MostroHeader { active_tab: MostroHubTab::MyTrades }

            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                div { class: "max-w-3xl mx-auto px-4 py-8",
                    ClientInitializing {}
                }
            } else {
                div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4",
                    if restore_busy {
                        div { class: "p-3.5 rounded-2xl border border-primary/35 bg-primary/8 text-xs text-foreground flex items-center gap-2.5",
                            RefreshIcon { class: "w-4 h-4 text-primary animate-spin shrink-0".to_string() }
                            span { "Restoring active trades and disputes from the Mostro daemon…" }
                        }
                    }

                    // Top controls: scope switch + Restore/Sync + Clean closed history + Export CSV
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "inline-flex p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                            button {
                                r#type: "button",
                                class: if !viewing_all_daemons {
                                    "px-3 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "px-3 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| show_all_daemons.set(false),
                                "Active Daemon"
                            }
                            button {
                                r#type: "button",
                                class: if viewing_all_daemons {
                                    "px-3 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs cursor-pointer"
                                } else {
                                    "px-3 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| show_all_daemons.set(true),
                                "All Daemons"
                            }
                        }

                        div { class: "flex items-center gap-1.5 flex-wrap",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                title: "Sync trade messages and restore open orders from the daemon",
                                disabled: *syncing.read() || restore_busy,
                                onclick: move |_| {
                                    if *syncing.peek() {
                                        return;
                                    }
                                    syncing.set(true);
                                    spawn(async move {
                                        mostro::backfill_active_trades().await;
                                        if !mostro::is_restore_in_progress() {
                                            let _ = mostro::request_restore().await;
                                        }
                                        toast.info(
                                            "Trades synced".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                        syncing.set(false);
                                    });
                                },
                                RefreshIcon {
                                    class: if *syncing.read() || restore_busy {
                                        "w-3.5 h-3.5 animate-spin".to_string()
                                    } else {
                                        "w-3.5 h-3.5".to_string()
                                    },
                                }
                                "Restore / Sync"
                            }
                            if deletable_count > 0 {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-destructive/10 hover:text-destructive hover:border-destructive/30 text-xs font-medium text-muted-foreground transition cursor-pointer",
                                    title: "Remove completed and canceled trades from local history",
                                    onclick: move |_| clean_confirm_open.set(true),
                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Clean closed ({deletable_count})"
                                }
                            }
                            if !visible_for_export.is_empty() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    title: "Export visible trades as CSV",
                                    onclick: move |_| export_trades_csv(&visible_for_export, toast),
                                    DownloadArrowIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Export CSV"
                                }
                            }
                        }
                    }

                    // Inline search + Smart Trade Buckets
                    if has_trades {
                        div { class: "relative",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "search",
                                class: "w-full pl-9 pr-3 py-2 rounded-xl border border-border bg-card text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/30",
                                placeholder: "Search by currency, payment method, status, or order ID…",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                        }

                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                            for (bucket, label, cnt) in [
                                (TradeBucket::All, "All", total_count),
                                (TradeBucket::ActionNeeded, "Action Needed", action_count),
                                (TradeBucket::Active, "Active", active_count),
                                (TradeBucket::Disputed, "Disputed", disputed_count),
                                (TradeBucket::Completed, "Completed", completed_count),
                                (TradeBucket::Closed, "Closed", closed_count),
                            ] {
                                {
                                    let is_sel = current_bucket == bucket;
                                    let cls = if is_sel {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                    } else if bucket == TradeBucket::ActionNeeded && cnt > 0 {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/35 hover:bg-amber-500/20 shrink-0 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-card border border-border text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            key: "{label}",
                                            r#type: "button",
                                            class: "{cls}",
                                            onclick: move |_| {
                                                bucket_user_selected.set(true);
                                                active_bucket.set(bucket);
                                            },
                                            span { "{label}" }
                                            if cnt > 0 {
                                                span { class: "text-[10px] font-bold opacity-80 tabular-nums", "{cnt}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !has_trades {
                        div { class: "rounded-2xl border border-border/60 bg-card p-10 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface mx-auto flex items-center justify-center",
                                CheckCircleIcon { class: "w-7 h-7 text-primary".to_string() }
                            }
                            h3 { class: "text-base font-bold text-foreground", "No trades yet" }
                            p { class: "text-xs sm:text-sm text-muted-foreground max-w-sm mx-auto",
                                "Take an open order or publish your own to start a peer-to-peer Bitcoin trade."
                            }
                            div { class: "flex items-center justify-center gap-2 pt-1 flex-wrap",
                                Link {
                                    to: crate::route_paths::mostro_home(),
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                    ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Browse Order Book"
                                }
                                Link {
                                    to: crate::route_paths::mostro_create_order(None),
                                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold transition",
                                    "Create Order"
                                }
                            }
                        }
                    } else if visible.is_empty() {
                        div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-2",
                            p { class: "text-sm font-medium text-foreground", "No matching trades" }
                            div { class: "flex items-center justify-center gap-3",
                                if !q_lower.is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "text-xs font-semibold text-primary hover:underline cursor-pointer",
                                        onclick: move |_| search_query.set(String::new()),
                                        "Clear search"
                                    }
                                }
                                if current_bucket != TradeBucket::All {
                                    button {
                                        r#type: "button",
                                        class: "text-xs font-semibold text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            bucket_user_selected.set(true);
                                            active_bucket.set(TradeBucket::All);
                                        },
                                        "Show all {total_count} trade(s)"
                                    }
                                }
                            }
                        }
                    } else {
                        div { id: "mostro-my-trades-list", class: "space-y-2.5",
                            if window.top_spacer_px > 0.0 {
                                div { style: "height: {window.top_spacer_px}px" }
                            }
                            for (offset, trade) in visible[window.start..window.end].iter().enumerate() {
                                {
                                    let idx = window.start + offset;
                                    let can_delete = is_safe_to_delete_locally(trade, &all_snapshot, now_secs);
                                    let can_relist = trade.status.is_terminal()
                                        && trade.role == TradeRole::Maker
                                        && !trade.is_placeholder();
                                    rsx! {
                                        div {
                                            key: "{trade.order_id}-{trade.role.as_str()}",
                                            class: "nb-virtual-item",
                                            "data-virtual-index": "{idx}",
                                            TradeCardCompact {
                                                trade: trade.clone(),
                                                requires_payer_declaration: requires_payer_for(trade),
                                                show_daemon_badge: viewing_all_daemons,
                                                can_relist,
                                                on_delete: can_delete.then_some(on_delete_single),
                                                on_click: on_open_trade,
                                            }
                                        }
                                    }
                                }
                            }
                            if window.bottom_spacer_px > 0.0 {
                                div { style: "height: {window.bottom_spacer_px}px" }
                            }
                        }
                    }
                }
            }

            if *clean_confirm_open.read() {
                {
                    let ids_to_remove: HashSet<String> = deletable_ids.into_iter().collect();
                    let count = ids_to_remove.len();
                    rsx! {
                        ConfirmModal {
                            title: "Clean Closed Trade History?".to_string(),
                            message: format!(
                                "This removes {count} completed or canceled trade(s) from your local encrypted history and synced trade list. Active trades, active range chains, and unpaid bond claims are always preserved. Export a CSV first if you want a permanent archive."
                            ),
                            confirm_text: Some(format!("Remove {count} Closed Trade(s)")),
                            cancel_text: Some("Keep History".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                clean_confirm_open.set(false);
                                let current_trades = trade_store::TRADES.peek().clone();
                                let mut kept = Vec::with_capacity(current_trades.len());
                                for t in current_trades {
                                    if ids_to_remove.contains(&t.order_id) {
                                        mostro::chat_log::delete_chat_for_trade(
                                            &t.order_id,
                                            t.dispute_id.as_deref(),
                                        );
                                        mostro::chat_read_state::clear_for_trade(
                                            &t.order_id,
                                            t.dispute_id.as_deref(),
                                        );
                                    } else {
                                        kept.push(t);
                                    }
                                }
                                trade_store::replace_all_trades(kept);
                                spawn(async move {
                                    let _ = trade_store::publish().await;
                                    toast.info(
                                        "Closed history cleaned".to_string(),
                                        ToastOptions::new()
                                            .description(format!("Removed {count} closed trade(s)."))
                                            .duration(Duration::from_secs(3)),
                                    );
                                });
                            },
                            on_cancel: move |_| clean_confirm_open.set(false),
                        }
                    }
                }
            }
        }
    }
}

/// Escape a CSV string cell per RFC 4180 and neutralize spreadsheet formula
/// injection (`=`, `+`, `-`, `@`, `\t`, `\r`).
fn csv_escape_cell(value: &str) -> String {
    let trimmed_start = value.trim_start_matches(' ');
    let needs_formula_guard = trimmed_start
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let guarded = if needs_formula_guard {
        format!("'{value}")
    } else {
        value.to_string()
    };
    let needs_quotes = guarded.contains([',', '"', '\n', '\r']) || needs_formula_guard;
    if needs_quotes {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

fn export_trades_csv(trades: &[Trade], toast: nostrblue_ui::toast::Toasts) {
    let mut csv = String::from(
        "Order ID,Daemon,Kind,Role,Fiat Amount,Fiat Code,Sats,Premium,Status,Payment Methods,Created,Updated\n",
    );
    for t in trades {
        let methods = t.payment_methods.join("; ");
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{}\n",
            csv_escape_cell(&t.order_id),
            csv_escape_cell(&t.daemon_pubkey),
            csv_escape_cell(&t.kind),
            csv_escape_cell(t.role.as_str()),
            csv_escape_cell(&t.fiat_amount),
            csv_escape_cell(&t.fiat_code),
            t.display_sats().unwrap_or(0),
            t.premium,
            csv_escape_cell(t.status.label()),
            csv_escape_cell(&methods),
            t.created_at,
            t.updated_at,
        ));
    }
    if let Err(e) = crate::platform::download::save_file("mostro-trades.csv", &csv, "text/csv") {
        toast.error(
            "Export failed".to_string(),
            nostrblue_ui::toast::ToastOptions::new()
                .description(format!("Could not save CSV: {e}"))
                .duration(std::time::Duration::from_secs(5)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_trade(order_id: &str, status: TradeStatus) -> Trade {
        let mut t = Trade::new_pending(
            order_id.to_string(),
            order_id.to_string(),
            "22".repeat(32),
            TradeRole::Maker,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            None,
            0.0,
            vec!["SEPA".to_string()],
            None,
        );
        t.daemon_pubkey = "11".repeat(32);
        t.status = status;
        t
    }

    #[test]
    fn csv_escape_handles_commas_quotes_newlines_and_formulas() {
        assert_eq!(csv_escape_cell("USD"), "USD");
        assert_eq!(csv_escape_cell("SEPA, Wise"), "\"SEPA, Wise\"");
        assert_eq!(csv_escape_cell("Bob's \"Bank\""), "\"Bob's \"\"Bank\"\"\"");
        assert_eq!(csv_escape_cell("line1\nline2"), "\"line1\nline2\"");
        assert_eq!(
            csv_escape_cell("=HYPERLINK(\"http://evil\")"),
            "\"'=HYPERLINK(\"\"http://evil\"\")\""
        );
        assert_eq!(csv_escape_cell("+cmd|' /C calc'!A0"), "\"'+cmd|' /C calc'!A0\"");
        assert_eq!(csv_escape_cell("@SUM(A1:A2)"), "\"'@SUM(A1:A2)\"");
        assert_eq!(csv_escape_cell("-2+3"), "\"'-2+3\"");
    }

    #[test]
    fn local_cleanup_protects_active_range_chains_and_unpaid_bonds() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, || {
            let now = 2_000_000_000i64;
            let active = sample_trade("active-1", TradeStatus::Active);
            assert!(!is_safe_to_delete_locally(&active, std::slice::from_ref(&active), now));

            let completed = sample_trade("done-1", TradeStatus::Success);
            assert!(is_safe_to_delete_locally(&completed, std::slice::from_ref(&completed), now));

            let mut bond_claim = sample_trade("bond-1", TradeStatus::Canceled);
            bond_claim.needs_bond_payout = true;
            bond_claim.bond_payout_deadline = Some(now + 86_400);
            assert!(!is_safe_to_delete_locally(&bond_claim, std::slice::from_ref(&bond_claim), now));

            // Terminal parent with an active range child must NOT be deleted.
            let mut parent = sample_trade("range-parent", TradeStatus::Success);
            parent.child_order_id = Some("range-child".to_string());
            let mut child = sample_trade("range-child", TradeStatus::Active);
            child.parent_order_id = Some("range-parent".to_string());
            let list = vec![parent.clone(), child];
            assert!(!is_safe_to_delete_locally(&parent, &list, now));
        });
    }
}
