//! Filterable 3-State Payment Activity History Tab for `/sparkwallet` with
//! local paginated queries, live updates, and stale-request protection.

use std::collections::HashSet;

use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::spark_uri::btc_explorer_tx_url;
use nostrblue_spark::{
    SparkPaymentDirection, SparkPaymentKind, SparkPaymentRow, SparkPaymentStatus,
    SparkPaymentsPageQuery, SPARK_INITIAL_PAYMENTS_PAGE_SIZE, SPARK_MAX_PAYMENTS_PAGE_SIZE,
};

use super::{format_btc_fiat, format_relative_ts, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::ExternalLinkIcon;
use crate::hooks::use_stale_guard;
use crate::stores::spark::{self, SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::ui::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityFilter {
    All,
    Incoming,
    Outgoing,
    Pending,
}

impl ActivityFilter {
    fn to_worker_filters(
        self,
    ) -> (
        Option<Vec<SparkPaymentDirection>>,
        Option<Vec<SparkPaymentStatus>>,
    ) {
        match self {
            Self::All => (None, None),
            Self::Incoming => (Some(vec![SparkPaymentDirection::Receive]), None),
            Self::Outgoing => (Some(vec![SparkPaymentDirection::Send]), None),
            Self::Pending => (None, Some(vec![SparkPaymentStatus::Pending])),
        }
    }
}

#[component]
pub fn SparkActivityTab() -> Element {
    let store = SPARK_WALLET.resolve();

    let mut filter = use_signal(|| ActivityFilter::All);
    let mut expanded_id = use_signal(|| Option::<String>::None);
    let mut last_filter_key = use_signal(|| Option::<(ActivityFilter, Option<String>)>::None);
    let mut filtered_rows = use_signal(Vec::<SparkPaymentRow>::new);
    let mut filtered_has_more = use_signal(|| false);
    let mut filtered_offset = use_signal(|| 0u32);
    let mut loading_page = use_signal(|| false);
    let mut load_more_error = use_signal(|| Option::<String>::None);
    let page_guard = use_stale_guard();

    // Single unified effect tracking `(filter, identity_pubkey, payments_revision)` to
    // prevent dual-effect races and infinite loops (all non-trigger state read via `.peek()`).
    use_effect(move || {
        let active_filter = *filter.read();
        let identity = store.identity_pubkey().read().clone();
        let _rev = *store.payments_revision().read();
        let next_key = (active_filter, identity.clone());
        let key_changed = last_filter_key.peek().as_ref() != Some(&next_key);

        if active_filter == ActivityFilter::All {
            if key_changed {
                page_guard.bump();
                last_filter_key.set(Some(next_key));
                loading_page.set(false);
                load_more_error.set(None);
            }
            return;
        }

        if identity.is_none() {
            page_guard.bump();
            last_filter_key.set(Some(next_key));
            filtered_rows.set(Vec::new());
            filtered_offset.set(0);
            filtered_has_more.set(false);
            loading_page.set(false);
            load_more_error.set(None);
            return;
        }

        let stamp = page_guard.bump();
        let limit = if key_changed {
            last_filter_key.set(Some(next_key));
            filtered_rows.set(Vec::new());
            filtered_offset.set(0);
            filtered_has_more.set(false);
            load_more_error.set(None);
            loading_page.set(true);
            SPARK_INITIAL_PAYMENTS_PAGE_SIZE
        } else if active_filter == ActivityFilter::Pending {
            (filtered_rows.peek().len() as u32)
                .clamp(SPARK_INITIAL_PAYMENTS_PAGE_SIZE, SPARK_MAX_PAYMENTS_PAGE_SIZE)
        } else {
            SPARK_INITIAL_PAYMENTS_PAGE_SIZE
        };

        let (direction_filter, status_filter) = active_filter.to_worker_filters();
        spawn(async move {
            let res = spark::list_payments_page(SparkPaymentsPageQuery {
                offset: 0,
                limit,
                direction_filter,
                status_filter,
            })
            .await;
            if page_guard.is_stale(stamp) {
                return;
            }
            match res {
                Ok(page) => {
                    if key_changed || active_filter == ActivityFilter::Pending {
                        filtered_offset.set(page.next_offset);
                        filtered_has_more.set(page.has_more);
                        filtered_rows.set(page.payments);
                    } else {
                        // Incoming / Outgoing are append-only: merge head page into loaded
                        // rows without truncating deeper paginated pages.
                        let (merged, had_overlap, prev_empty) = {
                            let existing = filtered_rows.peek();
                            let existing_ids: HashSet<&str> =
                                existing.iter().map(|r| r.id.as_str()).collect();
                            let overlap = page
                                .payments
                                .iter()
                                .any(|r| existing_ids.contains(r.id.as_str()));
                            let merged =
                                spark::signals::merge_payment_rows(&existing, &page.payments);
                            (merged, overlap, existing.is_empty())
                        };
                        let next_offset = merged.len() as u32;
                        let was_has_more = *filtered_has_more.peek();
                        let next_has_more = if prev_empty {
                            page.has_more
                        } else if !was_has_more {
                            !had_overlap && page.has_more
                        } else {
                            page.has_more
                        };
                        filtered_offset.set(next_offset);
                        filtered_has_more.set(next_has_more);
                        filtered_rows.set(merged);
                    }
                    load_more_error.set(None);
                }
                Err(e) => {
                    if key_changed {
                        load_more_error.set(Some(e));
                    }
                }
            }
            loading_page.set(false);
        });
    });

    let trigger_load_more = use_callback(move |_: ()| {
        if *loading_page.peek() {
            return;
        }
        let active_f = *filter.peek();
        let stamp = page_guard.bump();
        loading_page.set(true);
        load_more_error.set(None);

        if active_f == ActivityFilter::All {
            spawn(async move {
                let res = spark::load_more_payments().await;
                if page_guard.is_stale(stamp) {
                    return;
                }
                if let Err(e) = res {
                    load_more_error.set(Some(e));
                }
                loading_page.set(false);
            });
            return;
        }

        let initial_offset = if filtered_rows.peek().is_empty() {
            0
        } else {
            *filtered_offset.peek()
        };
        let (direction_filter, status_filter) = active_f.to_worker_filters();
        spawn(async move {
            const MAX_OVERLAP_HOPS: usize = 3;
            let mut offset = initial_offset;
            let max_hops = if active_f == ActivityFilter::Pending {
                1
            } else {
                MAX_OVERLAP_HOPS
            };

            for _ in 0..max_hops {
                let res = spark::list_payments_page(SparkPaymentsPageQuery {
                    offset,
                    limit: SPARK_INITIAL_PAYMENTS_PAGE_SIZE,
                    direction_filter: direction_filter.clone(),
                    status_filter: status_filter.clone(),
                })
                .await;
                if page_guard.is_stale(stamp) {
                    return;
                }
                match res {
                    Ok(page) => {
                        let (prev_len, merged) = {
                            let existing = filtered_rows.peek();
                            let merged =
                                spark::signals::merge_payment_rows(&existing, &page.payments);
                            (existing.len(), merged)
                        };
                        let added_new = merged.len().saturating_sub(prev_len);
                        let next_offset = if active_f == ActivityFilter::Pending {
                            page.next_offset
                        } else {
                            merged.len() as u32
                        };
                        filtered_rows.set(merged);
                        filtered_offset.set(next_offset);
                        filtered_has_more.set(page.has_more);

                        if !page.has_more
                            || added_new > 0
                            || active_f == ActivityFilter::Pending
                            || page.next_offset <= offset
                        {
                            break;
                        }
                        offset = page.next_offset;
                    }
                    Err(e) => {
                        load_more_error.set(Some(e));
                        break;
                    }
                }
            }
            if !page_guard.is_stale(stamp) {
                loading_page.set(false);
            }
        });
    });

    let active_filter = *filter.read();
    let is_loading = *loading_page.read();
    let error_msg = load_more_error.read().clone();
    let (filtered, has_more) = if active_filter == ActivityFilter::All {
        (
            store.payments().read().clone(),
            *store.payments_has_more().read(),
        )
    } else {
        (filtered_rows.read().clone(), *filtered_has_more.read())
    };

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
                        if is_loading {
                            "Loading Spark payments…"
                        } else {
                            "No matching Spark payments."
                        }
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

                if let Some(ref err) = error_msg {
                    div { class: "mt-3 rounded-xl border border-destructive/40 bg-destructive/10 px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs text-destructive",
                        span { class: "break-words", "{err}" }
                        button {
                            r#type: "button",
                            disabled: is_loading,
                            class: "px-2.5 py-1 rounded-lg border border-destructive/40 bg-background hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer disabled:opacity-50 shrink-0",
                            onclick: move |_| trigger_load_more.call(()),
                            {tr("common.retry")}
                        }
                    }
                }

                if has_more {
                    div { class: "pt-4 flex justify-center",
                        button {
                            r#type: "button",
                            disabled: is_loading,
                            class: "px-4 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| trigger_load_more.call(()),
                            if is_loading { {tr("common.loading")} } else { "Load more" }
                        }
                    }
                } else if !filtered.is_empty() && !is_loading && error_msg.is_none() {
                    p { class: "pt-3 text-[11px] text-muted-foreground text-center",
                        "All activity loaded"
                    }
                }
            }
        }
    }
}
