//! Cross-asset unified transaction feed for `/wallet` Portfolio Overview.
//!
//! Aggregates chronological activity across Bitcoin L1, Spark, NWC, Cashu,
//! Bitcoin Cash, and Root-compartment Scruple (eCash + L1), sorts using
//! [`nostrblue_protocol::CompactSortExt`] to keep WASM monomorphization compact,
//! respects `hide_wallet_balances`, and opens [`TxReceiptSheet`] on click.

use dioxus::prelude::*;
use nostr::nips::nip47::{LookupInvoiceResponse, TransactionState, TransactionType};
#[cfg(feature = "cashu")]
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, format_cashu_unit_label, normalize_cashu_unit,
};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::use_stale_guard;

use crate::components::icons::ClockIcon;
use crate::components::wallet_shared::{
    format_bch_fiat_reactive, format_btc_fiat_reactive, format_relative_timestamp,
    is_balance_hidden, TxReceiptDetails, TxReceiptSheet,
};
use crate::stores::nwc_store;
use crate::stores::ui::i18n::{tr, tr_plural};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityFilter {
    All,
    Btc,
    Bch,
    Xsl,
    /// Non-BTC denominated Cashu units (e.g. `usd`, `eur`, custom mint units);
    /// shown under `All` without mislabeling them as BTC/sats.
    #[cfg(feature = "cashu")]
    Other,
}

#[cfg(feature = "cashu")]
fn format_cashu_history_unit(
    amount: u64,
    unit: &str,
    is_incoming: bool,
) -> (ActivityFilter, String, String, Option<u64>) {
    let sign = if is_incoming { "+" } else { "-" };
    let norm = normalize_cashu_unit(unit);
    match norm.as_str() {
        "sat" => (
            ActivityFilter::Btc,
            "BTC".to_string(),
            format!("{sign}{}", format_sats_exact(amount)),
            Some(amount),
        ),
        "msat" => (
            ActivityFilter::Btc,
            "BTC".to_string(),
            format!("{sign}{}", format_cashu_amount(amount, "msat")),
            Some(amount / 1000),
        ),
        other => (
            ActivityFilter::Other,
            format_cashu_unit_label(other),
            format!("{sign}{}", format_cashu_amount(amount, other)),
            None,
        ),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UnifiedActivityItem {
    key: String,
    asset: ActivityFilter,
    asset_badge: String,
    rail_label: String,
    title: String,
    amount_display: String,
    is_incoming: bool,
    timestamp: u64,
    receipt: TxReceiptDetails,
}

#[component]
pub fn UnifiedActivityFeed() -> Element {
    let mut filter = use_signal(|| ActivityFilter::All);
    let mut receipt_open = use_signal(|| false);
    let mut active_receipt = use_signal(|| Option::<TxReceiptDetails>::None);
    let mut nwc_txs = use_signal(Vec::<LookupInvoiceResponse>::new);
    let nwc_fetch_guard = use_stale_guard();
    let hide_balances = is_balance_hidden();

    // Hydrate NWC activity asynchronously without blocking Portfolio render.
    use_effect(move || {
        let connected = nwc_store::is_connected();
        let _conn_gen = *nwc_store::NWC_CONNECTION_GEN.read();
        if !connected {
            nwc_fetch_guard.bump();
            nwc_txs.set(Vec::new());
            return;
        }
        let stamp = nwc_fetch_guard.bump();
        spawn(async move {
            match nwc_store::list_transactions(20, 0, false).await {
                Ok(list) => {
                    if !nwc_fetch_guard.is_stale(stamp) {
                        nwc_txs.set(list);
                    }
                }
                Err(e) => {
                    log::debug!("UnifiedActivityFeed NWC list_transactions skipped: {e}");
                }
            }
        });
    });

    let mut rows: Vec<UnifiedActivityItem> = Vec::new();

    // ── Bitcoin On-Chain L1 (Funding Key SegWit + NIP-BC Taproot) ──
    #[cfg(feature = "btc")]
    {
        use crate::stores::btc::{BtcOnChainStoreStateStoreExt, BTC_ONCHAIN_WALLET};
        use nostrblue_core::stores::ui::settings_store::OnchainBtcWalletMode;
        let history = BTC_ONCHAIN_WALLET.resolve().tx_history().read().clone();
        for tx in history.into_iter().take(25) {
            let is_in = tx.direction == "incoming";
            let is_self = tx.direction == "self_transfer";
            let rail_label = match tx.mode {
                OnchainBtcWalletMode::FundingKey => "Bitcoin L1 (SegWit)",
                OnchainBtcWalletMode::NipBc => "Bitcoin L1 (NIP-BC)",
            };
            let title = if is_self {
                "Self-transfer (Bitcoin L1)".to_string()
            } else if is_in {
                "Received Bitcoin L1".to_string()
            } else {
                "Sent Bitcoin L1".to_string()
            };
            let status_label = if tx.ambiguous {
                "Unconfirmed (Ambiguous)"
            } else if tx.confirmed {
                "Confirmed"
            } else if tx.is_rbf {
                "Mempool (RBF)"
            } else {
                "Mempool"
            };
            let amt_str = if is_self {
                format_sats_exact(tx.amount_sats)
            } else {
                format!(
                    "{}{}",
                    if is_in { "+" } else { "-" },
                    format_sats_exact(tx.amount_sats)
                )
            };
            let ts = tx.timestamp.unwrap_or(0);
            let mode_key = match tx.mode {
                OnchainBtcWalletMode::FundingKey => "fk",
                OnchainBtcWalletMode::NipBc => "nb",
            };
            rows.push(UnifiedActivityItem {
                key: format!("btc-{mode_key}-{}", tx.txid),
                asset: ActivityFilter::Btc,
                asset_badge: "BTC".to_string(),
                rail_label: rail_label.to_string(),
                title,
                amount_display: amt_str.clone(),
                is_incoming: is_in,
                timestamp: ts,
                receipt: TxReceiptDetails {
                    id: tx.txid.clone(),
                    direction_label: if is_self {
                        "Self-transfer"
                    } else if is_in {
                        "Incoming"
                    } else {
                        "Outgoing"
                    }
                    .to_string(),
                    status_label: status_label.to_string(),
                    is_incoming: is_in,
                    asset_badge: "BTC".to_string(),
                    rail_label: rail_label.to_string(),
                    amount_display: amt_str,
                    fiat_display: format_btc_fiat_reactive(tx.amount_sats),
                    fee_display: (tx.fee_sats > 0).then(|| format_sats_exact(tx.fee_sats)),
                    timestamp: ts,
                    memo: None,
                    counterparty_pubkey: None,
                    note_event_id: None,
                    preimage: None,
                    txid: Some(tx.txid.clone()),
                    mint_or_server: None,
                    explorer_url: Some(format!("https://mempool.space/tx/{}", tx.txid)),
                },
            });
        }
    }

    // ── NWC (NIP-47) Lightning transactions (async hydrated) ──
    {
        let nwc_alias = nwc_store::NWC_INFO
            .read()
            .as_ref()
            .and_then(|i| i.alias.clone())
            .unwrap_or_else(|| "NWC Wallet".to_string());
        for tx in nwc_txs.read().iter().take(25) {
            let is_in = matches!(tx.transaction_type, Some(TransactionType::Incoming));
            let sats = tx.amount / 1000;
            let fee_sats = tx.fees_paid / 1000;
            let ts = tx.settled_at.unwrap_or(tx.created_at).as_secs();
            let title = tx
                .description
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if is_in {
                        "Received via NWC".to_string()
                    } else {
                        "Sent via NWC".to_string()
                    }
                });
            let status_label = match tx.state {
                Some(TransactionState::Pending) => "Pending",
                Some(TransactionState::Failed) => "Failed",
                Some(TransactionState::Expired) => "Expired",
                _ => "Settled",
            };
            let payee_pk = crate::stores::clink_store::lookup_clink_offer_payee(&tx.payment_hash)
                .map(|r| r.recipient_pubkey);
            let amt_str = format!(
                "{}{}",
                if is_in { "+" } else { "-" },
                format_sats_exact(sats)
            );
            rows.push(UnifiedActivityItem {
                key: format!("nwc-{}-{ts}", tx.payment_hash),
                asset: ActivityFilter::Btc,
                asset_badge: "BTC".to_string(),
                rail_label: "NWC (NIP-47)".to_string(),
                title,
                amount_display: amt_str.clone(),
                is_incoming: is_in,
                timestamp: ts,
                receipt: TxReceiptDetails {
                    id: tx.payment_hash.clone(),
                    direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                    status_label: status_label.to_string(),
                    is_incoming: is_in,
                    asset_badge: "BTC".to_string(),
                    rail_label: "NWC (NIP-47)".to_string(),
                    amount_display: amt_str,
                    fiat_display: format_btc_fiat_reactive(sats),
                    fee_display: (fee_sats > 0).then(|| format_sats_exact(fee_sats)),
                    timestamp: ts,
                    memo: tx.description.clone(),
                    counterparty_pubkey: payee_pk,
                    note_event_id: None,
                    preimage: tx.preimage.clone(),
                    txid: Some(tx.payment_hash.clone()),
                    mint_or_server: Some(nwc_alias.clone()),
                    explorer_url: None,
                },
            });
        }
    }

    // ── Spark Bitcoin Lightning payments ──
    #[cfg(feature = "spark")]
    {
        use crate::stores::spark::{SparkWalletStoreStoreExt, SPARK_WALLET};
        use nostrblue_spark::{SparkPaymentDirection, SparkPaymentStatus};
        let payments = SPARK_WALLET.resolve().payments().read().clone();
        for p in payments.into_iter().take(25) {
            let Some(sats) = p.amount_sats else {
                continue;
            };
            let is_in = matches!(p.direction, SparkPaymentDirection::Receive);
            let title = p
                .description
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if is_in {
                        "Received via Spark".to_string()
                    } else {
                        "Sent via Spark".to_string()
                    }
                });
            let status_label = match p.status {
                SparkPaymentStatus::Completed => "Completed",
                SparkPaymentStatus::Pending => "Pending",
                SparkPaymentStatus::Failed => "Failed",
            };
            let payee_pk = p
                .payment_hash
                .as_deref()
                .and_then(crate::stores::clink_store::lookup_clink_offer_payee)
                .map(|r| r.recipient_pubkey);
            let amt_str = format!(
                "{}{}",
                if is_in { "+" } else { "-" },
                format_sats_exact(sats)
            );
            rows.push(UnifiedActivityItem {
                key: format!("spark-{}", p.id),
                asset: ActivityFilter::Btc,
                asset_badge: "BTC".to_string(),
                rail_label: "Spark Lightning".to_string(),
                title,
                amount_display: amt_str.clone(),
                is_incoming: is_in,
                timestamp: p.timestamp,
                receipt: TxReceiptDetails {
                    id: p.id,
                    direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                    status_label: status_label.to_string(),
                    is_incoming: is_in,
                    asset_badge: "BTC".to_string(),
                    rail_label: "Spark Lightning".to_string(),
                    amount_display: amt_str,
                    fiat_display: format_btc_fiat_reactive(sats),
                    fee_display: (p.fees_sats > 0).then(|| format_sats_exact(p.fees_sats)),
                    timestamp: p.timestamp,
                    memo: p.description,
                    counterparty_pubkey: payee_pk,
                    note_event_id: None,
                    preimage: p.preimage,
                    txid: p.txid.or(p.payment_hash),
                    mint_or_server: Some("Spark Mainnet".to_string()),
                    explorer_url: None,
                },
            });
        }
    }

    // ── Cashu eCash NIP-60 history ──
    #[cfg(feature = "cashu")]
    {
        use crate::stores::cashu::{WalletHistoryStoreStoreExt, WALLET_HISTORY};
        use nostr::nips::nip60::TransactionDirection;
        let history = WALLET_HISTORY.resolve().data().read().clone();
        for h in history.into_iter().take(25) {
            let is_in = matches!(h.direction, TransactionDirection::In);
            let (asset_filter, asset_badge, amt_str, btc_sats_for_fiat) =
                format_cashu_history_unit(h.amount, &h.unit, is_in);
            rows.push(UnifiedActivityItem {
                key: format!("cashu-{}", h.event_id),
                asset: asset_filter,
                asset_badge: asset_badge.clone(),
                rail_label: "Cashu eCash".to_string(),
                title: if is_in {
                    "Received Cashu eCash".to_string()
                } else {
                    "Sent Cashu eCash".to_string()
                },
                amount_display: amt_str.clone(),
                is_incoming: is_in,
                timestamp: h.created_at,
                receipt: TxReceiptDetails {
                    id: h.event_id.clone(),
                    direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                    status_label: "Settled".to_string(),
                    is_incoming: is_in,
                    asset_badge,
                    rail_label: "Cashu eCash".to_string(),
                    amount_display: amt_str,
                    fiat_display: btc_sats_for_fiat.and_then(format_btc_fiat_reactive),
                    fee_display: None,
                    timestamp: h.created_at,
                    memo: None,
                    counterparty_pubkey: None,
                    note_event_id: None,
                    preimage: None,
                    txid: Some(h.event_id),
                    mint_or_server: None,
                    explorer_url: None,
                },
            });
        }
    }

    // ── Bitcoin Cash history ──
    #[cfg(feature = "bch")]
    {
        use crate::stores::bch::{BchWalletStoreStoreExt, BCH_WALLET};
        use nostrblue_protocol::bch_tips::format_bch_number;
        let history = BCH_WALLET.resolve().history().read().clone();
        for h in history.into_iter().take(25) {
            let is_in = h.net_delta_sats >= 0;
            let abs_sats = h.net_delta_sats.unsigned_abs();
            let amt_str = format!(
                "{}{} BCH",
                if is_in { "+" } else { "-" },
                format_bch_number(abs_sats)
            );
            let ts = h.timestamp.unwrap_or(0);
            let title = h
                .memo
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if is_in {
                        "Received Bitcoin Cash".to_string()
                    } else {
                        "Sent Bitcoin Cash".to_string()
                    }
                });
            rows.push(UnifiedActivityItem {
                key: format!("bch-{}", h.txid),
                asset: ActivityFilter::Bch,
                asset_badge: "BCH".to_string(),
                rail_label: "Bitcoin Cash L1".to_string(),
                title,
                amount_display: amt_str.clone(),
                is_incoming: is_in,
                timestamp: ts,
                receipt: TxReceiptDetails {
                    id: h.txid.clone(),
                    direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                    status_label: if h.confirmed { "Confirmed" } else { "0-conf" }.to_string(),
                    is_incoming: is_in,
                    asset_badge: "BCH".to_string(),
                    rail_label: "Bitcoin Cash L1".to_string(),
                    amount_display: amt_str,
                    fiat_display: format_bch_fiat_reactive(abs_sats),
                    fee_display: h.fee_sats.map(format_sats_exact),
                    timestamp: ts,
                    memo: h.memo,
                    counterparty_pubkey: None,
                    note_event_id: None,
                    preimage: None,
                    txid: Some(h.txid.clone()),
                    mint_or_server: None,
                    explorer_url: Some(format!("https://blockchair.com/bitcoin-cash/transaction/{}", h.txid)),
                },
            });
        }
    }

    // ── Scruple eCash & L1 history (strictly Root compartment — never leak SIP-0003 sub-seeds) ──
    #[cfg(feature = "scruple")]
    {
        use crate::stores::scruple::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
        use nostrblue_protocol::scruple_tips::format_xsl_number;
        use nostrblue_protocol::scruple_types::{EcashTxKind, ScrupleCompartmentRef};
        let st = SCRUPLE_WALLET.resolve();
        let is_root = matches!(*st.active_compartment().read(), ScrupleCompartmentRef::Root);
        if is_root {
            let history = st.ecash_history().read().clone();
            for h in history.into_iter().take(25) {
                let is_in = matches!(
                    h.kind,
                    EcashTxKind::MintDeposit
                        | EcashTxKind::Receive
                        | EcashTxKind::Reclaim
                        | EcashTxKind::Restored
                );
                let amt_str = format!(
                    "{}{} XSL",
                    if is_in { "+" } else { "-" },
                    format_xsl_number(h.amount_grains)
                );
                let title = if !h.memo.trim().is_empty() {
                    h.memo.clone()
                } else if is_in {
                    "Received Scruple eCash".to_string()
                } else {
                    "Sent Scruple eCash".to_string()
                };
                rows.push(UnifiedActivityItem {
                    key: format!("xsl-{}", h.id),
                    asset: ActivityFilter::Xsl,
                    asset_badge: "XSL".to_string(),
                    rail_label: "Scruple eCash".to_string(),
                    title,
                    amount_display: amt_str.clone(),
                    is_incoming: is_in,
                    timestamp: h.timestamp,
                    receipt: TxReceiptDetails {
                        id: h.id,
                        direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                        status_label: "Settled".to_string(),
                        is_incoming: is_in,
                        asset_badge: "XSL".to_string(),
                        rail_label: "Scruple eCash".to_string(),
                        amount_display: amt_str,
                        fiat_display: None,
                        fee_display: (h.fee_grains > 0)
                            .then(|| format!("{} XSL", format_xsl_number(h.fee_grains))),
                        timestamp: h.timestamp,
                        memo: (!h.memo.trim().is_empty()).then_some(h.memo),
                        counterparty_pubkey: h.counterparty_pubkey,
                        note_event_id: None,
                        preimage: None,
                        txid: h.reference,
                        mint_or_server: Some(h.fed_id_hex),
                        explorer_url: None,
                    },
                });
            }

            let l1_history = st.l1_history().read().clone();
            for h in l1_history.into_iter().take(25) {
                let is_in = h.net_delta_grains >= 0;
                let abs_grains = h.net_delta_grains.unsigned_abs();
                let amt_str = format!(
                    "{}{} XSL",
                    if is_in { "+" } else { "-" },
                    format_xsl_number(abs_grains)
                );
                let ts = h.timestamp.unwrap_or(0);
                let title = if is_in {
                    "Received Scruple L1".to_string()
                } else {
                    "Sent Scruple L1".to_string()
                };
                rows.push(UnifiedActivityItem {
                    key: format!("xsl-l1-{}", h.txid),
                    asset: ActivityFilter::Xsl,
                    asset_badge: "XSL".to_string(),
                    rail_label: "Scruple L1".to_string(),
                    title,
                    amount_display: amt_str.clone(),
                    is_incoming: is_in,
                    timestamp: ts,
                    receipt: TxReceiptDetails {
                        id: h.txid.clone(),
                        direction_label: if is_in { "Incoming" } else { "Outgoing" }.to_string(),
                        status_label: if h.confirmed { "Confirmed" } else { "0-conf" }.to_string(),
                        is_incoming: is_in,
                        asset_badge: "XSL".to_string(),
                        rail_label: "Scruple L1".to_string(),
                        amount_display: amt_str,
                        fiat_display: None,
                        fee_display: h
                            .fee_grains
                            .filter(|&f| f > 0)
                            .map(|f| format!("{} XSL", format_xsl_number(f))),
                        timestamp: ts,
                        memo: None,
                        counterparty_pubkey: None,
                        note_event_id: None,
                        preimage: None,
                        txid: Some(h.txid),
                        mint_or_server: None,
                        explorer_url: None,
                    },
                });
            }
        }
    }

    rows.sort_compact_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| a.key.cmp(&b.key))
    });

    let cur_filter = *filter.read();
    #[cfg(feature = "cashu")]
    let show_other_filter = cur_filter == ActivityFilter::Other
        || rows.iter().any(|r| r.asset == ActivityFilter::Other);
    #[cfg_attr(not(feature = "cashu"), allow(unused_mut))]
    let mut filter_pills: Vec<(ActivityFilter, &'static str)> = vec![
        (ActivityFilter::All, "All"),
        (ActivityFilter::Btc, "BTC"),
        (ActivityFilter::Bch, "BCH"),
        (ActivityFilter::Xsl, "XSL"),
    ];
    #[cfg(feature = "cashu")]
    if show_other_filter {
        filter_pills.push((ActivityFilter::Other, "Other"));
    }
    let visible: Vec<UnifiedActivityItem> = rows
        .into_iter()
        .filter(|r| cur_filter == ActivityFilter::All || r.asset == cur_filter)
        .take(25)
        .collect();

    rsx! {
        section { class: "space-y-3",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    ClockIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    h2 { class: "text-sm font-bold tracking-tight text-foreground", {tr("wallets.activity")} }
                    if !visible.is_empty() {
                        {
                            let count = visible.len() as u64;
                            let count_label = tr_plural(
                                "wallets.transactions",
                                count,
                                &[("count", &count.to_string())],
                            );
                            rsx! {
                                span { class: "px-2 py-0.5 rounded-full bg-muted text-[11px] font-medium text-muted-foreground tabular-nums",
                                    "{count_label}"
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-1",
                    for (f, lbl) in filter_pills {
                        {
                            let active = cur_filter == f;
                            rsx! {
                                button {
                                    key: "{lbl}",
                                    r#type: "button",
                                    class: if active {
                                        "px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-[11px] font-semibold cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-[11px] font-medium text-muted-foreground cursor-pointer"
                                    },
                                    onclick: move |_| filter.set(f),
                                    "{lbl}"
                                }
                            }
                        }
                    }
                }
            }

            if visible.is_empty() {
                div { class: "rounded-2xl border border-border bg-card p-6 text-center text-xs text-muted-foreground",
                    "No recent wallet activity yet. Transactions across your active wallets appear here automatically."
                }
            } else {
                div { class: "rounded-2xl border border-border bg-card divide-y divide-border/60 overflow-hidden",
                    for row in visible {
                        {
                            let receipt_data = row.receipt.clone();
                            rsx! {
                                button {
                                    key: "{row.key}",
                                    r#type: "button",
                                    class: "w-full px-4 py-3 flex items-center justify-between gap-3 text-start hover:bg-accent/40 transition cursor-pointer",
                                    onclick: move |_| {
                                        active_receipt.set(Some(receipt_data.clone()));
                                        receipt_open.set(true);
                                    },
                                    div { class: "min-w-0 space-y-0.5",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            span { class: "px-1.5 py-0.5 rounded bg-muted text-[10px] font-mono font-semibold text-muted-foreground shrink-0",
                                                "{row.asset_badge}"
                                            }
                                            span { class: "text-sm font-medium text-foreground truncate",
                                                "{row.title}"
                                            }
                                        }
                                        div { class: "text-xs text-muted-foreground",
                                            "{row.rail_label} · {format_relative_timestamp(row.timestamp)}"
                                        }
                                    }
                                    div {
                                        class: if row.is_incoming {
                                            "font-mono text-sm font-semibold tabular-nums text-emerald-600 dark:text-emerald-400 shrink-0"
                                        } else {
                                            "font-mono text-sm font-semibold tabular-nums text-foreground shrink-0"
                                        },
                                        if hide_balances { "••••" } else { "{row.amount_display}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            TxReceiptSheet {
                open: receipt_open,
                receipt: active_receipt.read().clone(),
                on_close: move |_| receipt_open.set(false),
            }
        }
    }
}

#[cfg(all(test, feature = "cashu"))]
mod tests {
    use super::*;

    #[test]
    fn format_cashu_history_unit_preserves_non_sat_units() {
        let (f_sat, badge_sat, disp_sat, sats_sat) = format_cashu_history_unit(1500, "sat", true);
        assert_eq!(f_sat, ActivityFilter::Btc);
        assert_eq!(badge_sat, "BTC");
        assert!(disp_sat.starts_with('+'));
        assert_eq!(sats_sat, Some(1500));

        let (f_usd, badge_usd, disp_usd, sats_usd) = format_cashu_history_unit(525, "USD", false);
        assert_eq!(f_usd, ActivityFilter::Other);
        assert_eq!(badge_usd, "USD");
        assert_eq!(disp_usd, "-$5.25 USD");
        assert_eq!(sats_usd, None);

        let (f_eur, badge_eur, disp_eur, sats_eur) = format_cashu_history_unit(1005, "eur", true);
        assert_eq!(f_eur, ActivityFilter::Other);
        assert_eq!(badge_eur, "EUR");
        assert_eq!(disp_eur, "+€10.05 EUR");
        assert_eq!(sats_eur, None);

        let (f_msat, badge_msat, disp_msat, sats_msat) =
            format_cashu_history_unit(2000, "msat", true);
        assert_eq!(f_msat, ActivityFilter::Btc);
        assert_eq!(badge_msat, "BTC");
        assert_eq!(disp_msat, "+2,000 msat");
        assert_eq!(sats_msat, Some(2));

        let (f_chf, badge_chf, disp_chf, sats_chf) = format_cashu_history_unit(42, "chf", false);
        assert_eq!(f_chf, ActivityFilter::Other);
        assert_eq!(badge_chf, "CHF");
        assert_eq!(disp_chf, "-0.42 CHF");
        assert_eq!(sats_chf, None);

        let (f_custom, badge_custom, disp_custom, sats_custom) =
            format_cashu_history_unit(42, "points", false);
        assert_eq!(f_custom, ActivityFilter::Other);
        assert_eq!(badge_custom, "POINTS");
        assert_eq!(disp_custom, "-42 POINTS");
        assert_eq!(sats_custom, None);
    }
}
