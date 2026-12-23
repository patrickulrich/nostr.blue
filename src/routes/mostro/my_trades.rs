//! Mostro My Trades hub (`/mostro/trades`).
//!
//! Smart trade buckets powered by `Trade::next_step`:
//! `Action Needed` · `Active` · `Disputed` · `Completed` · `Closed` · `All`,
//! plus `Active Daemon | All Daemons` toggle, live restore status banner,
//! and RFC-4180 formula-safe CSV export.

use crate::components::icons::{
    ArrowsExchangeIcon, CheckCircleIcon, DownloadArrowIcon, RefreshIcon,
};
use crate::components::mostro::trade_card_compact::TradeCardCompact;
use crate::components::ClientInitializing;
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::routes::Route;
use crate::stores::mostro::{
    self,
    trade_store::{self, Trade, TradeStatus},
    MOSTRO_NODE_CONFIG,
};
use dioxus::prelude::*;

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

#[component]
pub fn MostroMyTrades() -> Element {
    let mut heal_done_for_daemon = use_signal(|| Option::<String>::None);
    let mut show_all_daemons = use_signal(|| false);
    let mut active_bucket = use_signal(|| TradeBucket::All);

    let daemon_trades = use_memo(trade_store::all_trades_for_daemon);
    let all_trades_memo = use_memo(move || {
        let _v = *trade_store::TRADES_LIST_VERSION.read();
        trade_store::TRADES.read().clone()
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
            let _ = trade_store::refresh_from_relays().await;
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
    let requires_payer = node_cfg
        .as_ref()
        .and_then(|c| c.payer_declaration_required)
        .unwrap_or(false);
    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let viewing_all_daemons = *show_all_daemons.read();
    let base_list: Vec<Trade> = if viewing_all_daemons {
        all_trades_memo.read().clone()
    } else {
        daemon_trades.read().clone()
    };
    let mut sorted = base_list;
    sorted.sort_by(|a, b| {
        let a_act = a.next_step(now_secs, requires_payer).is_user_action();
        let b_act = b.next_step(now_secs, requires_payer).is_user_action();
        b_act.cmp(&a_act).then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    let has_trades = !sorted.is_empty();
    let restore_busy = mostro::is_restore_in_progress();

    let count_for = |b: TradeBucket| -> usize {
        sorted
            .iter()
            .filter(|t| trade_matches_bucket(t, b, now_secs, requires_payer))
            .count()
    };
    let action_count = count_for(TradeBucket::ActionNeeded);
    let active_count = count_for(TradeBucket::Active);
    let disputed_count = count_for(TradeBucket::Disputed);
    let completed_count = count_for(TradeBucket::Completed);
    let closed_count = count_for(TradeBucket::Closed);
    let total_count = sorted.len();

    let current_bucket = *active_bucket.read();
    let visible: Vec<Trade> = sorted
        .iter()
        .filter(|t| trade_matches_bucket(t, current_bucket, now_secs, requires_payer))
        .cloned()
        .collect();

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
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

                    // Top controls: scope switch + Export CSV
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

                        if has_trades {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                title: "Export visible daemon trades as CSV",
                                onclick: move |_| export_trades_csv(viewing_all_daemons),
                                DownloadArrowIcon { class: "w-3.5 h-3.5".to_string() }
                                "Export CSV"
                            }
                        }
                    }

                    // Smart Trade Buckets
                    if has_trades {
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-0.5",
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
                                            onclick: move |_| active_bucket.set(bucket),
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
                        div { class: "nb-orb-surface rounded-2xl border border-border p-10 text-center space-y-3",
                            CheckCircleIcon { class: "w-10 h-10 text-primary mx-auto".to_string() }
                            h3 { class: "text-base font-bold text-foreground", "No trades yet" }
                            p { class: "text-xs sm:text-sm text-muted-foreground max-w-sm mx-auto",
                                "Take an open order or publish your own to start a peer-to-peer Bitcoin trade."
                            }
                            div { class: "flex items-center justify-center gap-2 pt-1 flex-wrap",
                                Link {
                                    to: Route::MostroHome {},
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition",
                                    ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Browse Order Book"
                                }
                                Link {
                                    to: Route::MostroCreateOrder {},
                                    class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold transition",
                                    "Create Order"
                                }
                            }
                        }
                    } else if visible.is_empty() {
                        div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-2",
                            p { class: "text-sm font-medium text-foreground", "No trades in this bucket" }
                            button {
                                r#type: "button",
                                class: "text-xs font-semibold text-primary hover:underline cursor-pointer",
                                onclick: move |_| active_bucket.set(TradeBucket::All),
                                "Show all {total_count} trade(s)"
                            }
                        }
                    } else {
                        div { class: "space-y-2.5",
                            for trade in visible {
                                TradeCardCompact {
                                    key: "{trade.order_id}-{trade.role.as_str()}",
                                    trade: trade.clone(),
                                    requires_payer_declaration: requires_payer,
                                    show_daemon_badge: viewing_all_daemons,
                                    on_click: move |order_id: String| {
                                        let _ = navigator().push(Route::MostroTradeDetail { order_id });
                                    },
                                }
                            }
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

fn export_trades_csv(all_daemons: bool) {
    let trades = if all_daemons {
        trade_store::TRADES.read().clone()
    } else {
        trade_store::all_trades_for_daemon()
    };
    let mut csv = String::from(
        "Order ID,Daemon,Kind,Role,Fiat Amount,Fiat Code,Sats,Premium,Status,Payment Methods,Created,Updated\n",
    );
    for t in &trades {
        let methods = t.payment_methods.join("; ");
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{}\n",
            csv_escape_cell(&t.order_id),
            csv_escape_cell(&t.daemon_pubkey),
            csv_escape_cell(&t.kind),
            csv_escape_cell(t.role.as_str()),
            csv_escape_cell(&t.fiat_amount),
            csv_escape_cell(&t.fiat_code),
            t.sats_amount.unwrap_or(0),
            t.premium,
            csv_escape_cell(t.status.label()),
            csv_escape_cell(&methods),
            t.created_at,
            t.updated_at,
        ));
    }
    if let Err(e) = crate::platform::download::save_file("mostro-trades.csv", &csv, "text/csv") {
        let toast = dioxus_primitives::toast::consume_toast();
        toast.error(
            "Export failed".to_string(),
            dioxus_primitives::toast::ToastOptions::new()
                .description(format!("Could not save CSV: {e}"))
                .duration(std::time::Duration::from_secs(5)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
