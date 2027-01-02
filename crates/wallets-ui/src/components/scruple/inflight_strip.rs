//! Active In-Flight Operations Strip (pending deposits with confirmation bars & blocked-auth
//! guidance, pending withdrawals with explorer links, and unclaimed outgoing bearer tokens).

use dioxus::prelude::*;
use nostrblue_protocol::scruple_uri::explorer_tx_url;
use nostrblue_protocol::scruple_types::{MeltState, MintQuoteState, OutgoingTokenStatus};
use nostrblue_ui::ConfirmModal;

use super::spending_tab::{
    classify_outgoing_token, evaluate_htlc_refund_clock, HtlcRefundClockState,
    OutgoingTokenActionKind,
};
use super::{format_scruple_unit, truncate_mid};
use crate::components::copy_button::CopyButton;
use crate::components::icons::{
    AlertTriangleIcon, ClockIcon, ExternalLinkIcon, RefreshIcon,
};
use crate::stores::scruple::{self, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

#[component]
pub fn ScrupleInFlightStrip() -> Element {
    let store = SCRUPLE_WALLET.resolve();
    let unit = store.prefs().read().display_unit;
    let pending_mints = store.pending_mint_quotes().read().clone();
    let pending_melts = store.pending_melts().read().clone();
    let outgoing = store.outgoing_tokens().read().clone();
    let feds = store.federations().read().clone();

    let visible_mints: Vec<_> = pending_mints
        .into_iter()
        .filter(|q| !q.dismissed_unpaid)
        .collect();
    let unclaimed_outgoing: Vec<_> = outgoing
        .into_iter()
        .filter(|t| t.status == OutgoingTokenStatus::Unclaimed)
        .collect();

    let mut busy_id = use_signal(|| Option::<String>::None);
    let mut clock_syncing = use_signal(|| false);
    let mut feedback = use_signal(|| Option::<Result<String, String>>::None);
    let mut abandon_quote_id = use_signal(|| Option::<String>::None);

    if visible_mints.is_empty() && pending_melts.is_empty() && unclaimed_outgoing.is_empty() {
        return rsx! {};
    }

    rsx! {
        section { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-3",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    ClockIcon { class: "w-4 h-4 text-teal-500".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground",
                        "In Progress"
                    }
                }
                span { class: "text-[11px] text-muted-foreground tabular-nums",
                    "{visible_mints.len() + pending_melts.len() + unclaimed_outgoing.len()} active"
                }
            }

            if let Some(ref fb) = *feedback.read() {
                match fb {
                    Ok(ok) => rsx! {
                        p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{ok}" }
                    },
                    Err(err) => rsx! {
                        p { class: "text-xs text-destructive break-words", "{err}" }
                    },
                }
            }

            // ── Active L1 -> eCash Deposits ──
            for mq in visible_mints.iter() {
                {
                    let qid = mq.quote_id.clone();
                    let fed_id = mq.fed_id.clone();
                    let is_busy = busy_id.read().as_deref() == Some(qid.as_str());
                    let is_blocked = mq.blocked_failure.is_some();
                    let is_unpaid_unfunded =
                        mq.state == MintQuoteState::Unpaid && mq.locally_paid_txid.is_none();
                    const COINBASE_MATURITY_CONFS: u64 = 24;
                    let req_confs = mq.required_confirmations.max(1);
                    let awaiting_coinbase_maturity = mq.state == MintQuoteState::SeenMempool
                        && mq.confirmations >= req_confs
                        && mq.confirmations < COINBASE_MATURITY_CONFS;
                    let target_confs = if awaiting_coinbase_maturity {
                        COINBASE_MATURITY_CONFS
                    } else {
                        req_confs
                    };
                    let pct = ((mq.confirmations.min(target_confs) * 100) / target_confs).min(100);
                    let txid_opt = mq.l1_txid.clone().or_else(|| mq.locally_paid_txid.clone());
                    let status_label = match mq.state {
                        MintQuoteState::Unpaid if mq.locally_paid_txid.is_some() => "Broadcast · waiting for mint",
                        MintQuoteState::Unpaid => "Awaiting L1 deposit",
                        MintQuoteState::SeenMempool if awaiting_coinbase_maturity => "Coinbase maturity (24 blocks)",
                        MintQuoteState::SeenMempool => "Confirming on L1",
                        MintQuoteState::Paid => "Ready to claim",
                        MintQuoteState::Expired => "Expired (late-deposit watch)",
                        MintQuoteState::Issued => "Issued",
                        MintQuoteState::DoubleSpendDetected => "Double-spend detected",
                    };
                    rsx! {
                        div {
                            key: "mq-{qid}",
                            class: "rounded-xl border border-border/80 bg-muted/20 p-3.5 space-y-2 text-xs",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex items-center gap-2 min-w-0",
                                    span { class: "font-semibold text-foreground", "Deposit to Spending" }
                                    span { class: "font-mono font-bold text-teal-600 dark:text-teal-400 tabular-nums",
                                        "+{format_scruple_unit(mq.effective_grains(), unit)}"
                                    }
                                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-medium bg-muted text-muted-foreground",
                                        "{status_label}"
                                    }
                                }
                                div { class: "flex items-center gap-1.5",
                                    if let Some(ref txid) = txid_opt {
                                        a {
                                            href: "{explorer_tx_url(txid)}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "inline-flex items-center gap-0.5 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground",
                                            "Tx"
                                            ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                    if mq.state == MintQuoteState::Paid && !is_blocked {
                                        {
                                            let f = fed_id.clone();
                                            let q = qid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_busy,
                                                    class: "px-2.5 py-1 rounded-lg bg-teal-600 hover:bg-teal-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let f = f.clone();
                                                        let q = q.clone();
                                                        busy_id.set(Some(q.clone()));
                                                        feedback.set(None);
                                                        spawn(async move {
                                                            match scruple::claim_mint_quote_now(&f, &q).await {
                                                                Ok(note) => feedback.set(Some(Ok(format!(
                                                                    "Claimed {} into Spending!",
                                                                    format_scruple_unit(note.amount, unit)
                                                                )))),
                                                                Err(e) => feedback.set(Some(Err(e))),
                                                            }
                                                            busy_id.set(None);
                                                        });
                                                    },
                                                    if is_busy { "Claiming…" } else { "Claim Now" }
                                                }
                                            }
                                        }
                                    } else if !is_blocked {
                                        {
                                            let f = fed_id.clone();
                                            let q = qid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_busy,
                                                    class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let f = f.clone();
                                                        let q = q.clone();
                                                        busy_id.set(Some(q.clone()));
                                                        spawn(async move {
                                                            let _ = scruple::poll_mint_quote_now(&f, &q).await;
                                                            busy_id.set(None);
                                                        });
                                                    },
                                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                                    "Check"
                                                }
                                            }
                                        }
                                    }
                                    if is_unpaid_unfunded {
                                        {
                                            let q = qid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2 py-1 rounded-lg text-[11px] text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                                    onclick: move |_| {
                                                        let q = q.clone();
                                                        spawn(async move {
                                                            let _ = scruple::dismiss_unpaid_mint_quote(&q).await;
                                                        });
                                                    },
                                                    "Dismiss"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Confirmation progress bar (including 24-block coinbase maturity notice)
                            if matches!(mq.state, MintQuoteState::SeenMempool | MintQuoteState::Paid) {
                                div { class: "space-y-1",
                                    div { class: "flex items-center justify-between text-[11px] text-muted-foreground tabular-nums",
                                        span {
                                            if awaiting_coinbase_maturity {
                                                "Coinbase Maturity"
                                            } else {
                                                "Confirmations"
                                            }
                                        }
                                        span {
                                            if awaiting_coinbase_maturity {
                                                "{mq.confirmations} / 24 (coinbase maturity)"
                                            } else {
                                                "{mq.confirmations} / {req_confs}"
                                            }
                                        }
                                    }
                                    div { class: "h-1.5 rounded-full bg-muted overflow-hidden",
                                        div {
                                            class: "h-full rounded-full bg-teal-500 transition-all",
                                            style: "width: {pct}%;",
                                        }
                                    }
                                    if awaiting_coinbase_maturity {
                                        p { class: "text-[11px] text-amber-700 dark:text-amber-300",
                                            "Coinbase mining deposits require 24 L1 confirmations to mature before eCash can be credited."
                                        }
                                    }
                                }
                            }

                            // Terminal owner-auth blocked guidance (HTTP 401 / code 1007 or legacy unbound)
                            if let Some(ref blk) = mq.blocked_failure {
                                div { class: "rounded-lg border border-destructive/40 bg-destructive/10 p-2.5 space-y-2",
                                    div { class: "flex items-start gap-2",
                                        AlertTriangleIcon { class: "w-4 h-4 text-destructive shrink-0 mt-0.5".to_string() }
                                        p { class: "text-[11px] text-destructive leading-relaxed", "{blk.guidance}" }
                                    }
                                    div { class: "flex flex-wrap items-center gap-2",
                                        CopyButton {
                                            value: format!(
                                                "quote_id={} l1_txid={}",
                                                mq.quote_id,
                                                txid_opt.as_deref().unwrap_or("none")
                                            ),
                                            label: Some("Copy Support Details".to_string()),
                                            icon: true,
                                        }
                                        {
                                            let f = fed_id.clone();
                                            let q = qid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                    onclick: move |_| {
                                                        let f = f.clone();
                                                        let q = q.clone();
                                                        spawn(async move {
                                                            let _ = scruple::claim_mint_quote_now(&f, &q).await;
                                                        });
                                                    },
                                                    "Retry Claim"
                                                }
                                            }
                                        }
                                        {
                                            let q = qid.clone();
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg text-[11px] font-medium text-destructive hover:bg-destructive/15 cursor-pointer",
                                                    onclick: move |_| abandon_quote_id.set(Some(q.clone())),
                                                    "Abandon Deposit"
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

            // ── Active eCash -> L1 Withdrawals ──
            for pm in pending_melts.iter() {
                {
                    let state_label = match pm.state {
                        MeltState::Unpaid => "Queued",
                        MeltState::AwaitingRefill => "Awaiting vault refill",
                        MeltState::Pending => "Minting L1 payout",
                        MeltState::Broadcast => "Broadcast to L1",
                        MeltState::Confirmed => "Confirmed",
                        MeltState::Refunded => "Refunded",
                        MeltState::Expired => "Expired",
                    };
                    rsx! {
                        div {
                            key: "pm-{pm.quote_id}",
                            class: "rounded-xl border border-border/80 bg-muted/20 p-3.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                            div { class: "space-y-0.5 min-w-0",
                                div { class: "flex items-center gap-2",
                                    span { class: "font-semibold text-foreground", "Withdrawal to Saving" }
                                    span { class: "font-mono font-bold text-foreground tabular-nums",
                                        "{format_scruple_unit(pm.amount_grains, unit)}"
                                    }
                                    span { class: "px-2 py-0.5 rounded-full text-[10px] font-medium bg-sky-500/12 text-sky-700 dark:text-sky-300",
                                        "{state_label}"
                                    }
                                }
                                p { class: "text-[11px] font-mono text-muted-foreground truncate",
                                    "To {truncate_mid(&pm.target_address, 14, 10)}"
                                }
                            }
                            if let Some(ref txid) = pm.l1_txid {
                                a {
                                    href: "{explorer_tx_url(txid)}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground",
                                    "View Tx"
                                    ExternalLinkIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            // ── Unclaimed Outgoing Bearer, HTLC & P2PK Tokens ──
            for tok in unclaimed_outgoing.iter().take(3) {
                {
                    let tid = tok.id.clone();
                    let is_busy = busy_id.read().as_deref() == Some(tid.as_str());
                    let action_kind = classify_outgoing_token(tok);
                    let fed_epoch_ts = feds
                        .iter()
                        .find(|f| f.federation_id.eq_ignore_ascii_case(&tok.fed_id))
                        .map(|f| f.synced_epoch_timestamp)
                        .filter(|&ts| ts > 0);
                    let refund_clock =
                        evaluate_htlc_refund_clock(fed_epoch_ts, tok.locktime.unwrap_or(0));
                    let refund_status_text = match refund_clock {
                        HtlcRefundClockState::Open => "Expired · Refund path open".to_string(),
                        HtlcRefundClockState::NeedsClockSync => {
                            "Mint clock unknown — sync to check".to_string()
                        }
                        HtlcRefundClockState::Locked { remaining_mins } => {
                            format!("Locked · Refund opens in ~{remaining_mins}m")
                        }
                        HtlcRefundClockState::NoExpiry => "No expiry".to_string(),
                    };
                    let htlc_btn_label = if is_busy {
                        "Refunding…".to_string()
                    } else {
                        match refund_clock {
                            HtlcRefundClockState::Open => "Refund Expired HTLC".to_string(),
                            HtlcRefundClockState::NeedsClockSync => "Clock Unknown".to_string(),
                            HtlcRefundClockState::Locked { remaining_mins } => {
                                format!("Locked ({remaining_mins}m)")
                            }
                            HtlcRefundClockState::NoExpiry => "No Expiry".to_string(),
                        }
                    };
                    let p2pk_btn_label = if is_busy {
                        "Reclaiming…".to_string()
                    } else {
                        match refund_clock {
                            HtlcRefundClockState::Open => "Reclaim Expired P2PK".to_string(),
                            HtlcRefundClockState::NeedsClockSync => "Clock Unknown".to_string(),
                            HtlcRefundClockState::Locked { remaining_mins } => {
                                format!("Locked ({remaining_mins}m)")
                            }
                            HtlcRefundClockState::NoExpiry => "No Expiry".to_string(),
                        }
                    };
                    let title_label = match action_kind {
                        OutgoingTokenActionKind::Bearer => "Waiting to Be Claimed",
                        OutgoingTokenActionKind::Htlc => "HTLC Atomic Lock",
                        OutgoingTokenActionKind::P2pkRefundable
                        | OutgoingTokenActionKind::P2pkIrrevocable => "P2PK Locked Token",
                    };
                    rsx! {
                        div {
                            key: "out-{tid}",
                            class: "rounded-xl border border-border/80 bg-muted/20 p-3.5 flex flex-wrap items-center justify-between gap-2 text-xs",
                            div { class: "space-y-0.5 min-w-0",
                                div { class: "flex items-center gap-2 flex-wrap",
                                    span { class: "font-semibold text-foreground", "{title_label}" }
                                    span { class: "font-mono font-bold text-foreground tabular-nums",
                                        "{format_scruple_unit(tok.amount_grains, unit)}"
                                    }
                                }
                                if matches!(
                                    action_kind,
                                    OutgoingTokenActionKind::Htlc
                                        | OutgoingTokenActionKind::P2pkRefundable
                                ) {
                                    p { class: "text-[11px] font-mono text-muted-foreground",
                                        "{refund_status_text}"
                                    }
                                }
                                if !tok.memo.trim().is_empty() {
                                    p { class: "text-[11px] text-muted-foreground truncate", "{tok.memo}" }
                                }
                            }
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                match action_kind {
                                    OutgoingTokenActionKind::Bearer => rsx! {
                                        button {
                                            r#type: "button",
                                            disabled: is_busy,
                                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-semibold text-foreground cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let id = tid.clone();
                                                busy_id.set(Some(id.clone()));
                                                feedback.set(None);
                                                spawn(async move {
                                                    match scruple::reclaim_outgoing_token(&id).await {
                                                        Ok(note) => feedback.set(Some(Ok(format!(
                                                            "Reclaimed {} back to Spending!",
                                                            format_scruple_unit(note.amount, unit)
                                                        )))),
                                                        Err(e) => feedback.set(Some(Err(e))),
                                                    }
                                                    busy_id.set(None);
                                                });
                                            },
                                            if is_busy { "Reclaiming…" } else { "Cancel & Reclaim" }
                                        }
                                    },
                                    OutgoingTokenActionKind::Htlc => rsx! {
                                        if matches!(
                                            refund_clock,
                                            HtlcRefundClockState::NeedsClockSync
                                                | HtlcRefundClockState::Locked { .. }
                                        ) {
                                            button {
                                                r#type: "button",
                                                disabled: *clock_syncing.read(),
                                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    clock_syncing.set(true);
                                                    feedback.set(None);
                                                    spawn(async move {
                                                        if let Err(e) = scruple::sync_all().await {
                                                            feedback.set(Some(Err(e)));
                                                        }
                                                        clock_syncing.set(false);
                                                    });
                                                },
                                                RefreshIcon { class: "w-3 h-3".to_string() }
                                                if *clock_syncing.read() { "Syncing…" } else { "Sync Mint Clock" }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: is_busy || refund_clock != HtlcRefundClockState::Open,
                                            class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let id = tid.clone();
                                                busy_id.set(Some(id.clone()));
                                                feedback.set(None);
                                                spawn(async move {
                                                    match scruple::get_outgoing_token_secret(&id).await {
                                                        Ok(raw_tok) => match scruple::refund_htlc_token(&raw_tok).await {
                                                            Ok(note) => feedback.set(Some(Ok(format!(
                                                                "Refunded expired HTLC ({}) back to Spending!",
                                                                format_scruple_unit(note.amount, unit)
                                                            )))),
                                                            Err(e) => feedback.set(Some(Err(e))),
                                                        },
                                                        Err(e) => feedback.set(Some(Err(e))),
                                                    }
                                                    busy_id.set(None);
                                                });
                                            },
                                            "{htlc_btn_label}"
                                        }
                                    },
                                    OutgoingTokenActionKind::P2pkRefundable => rsx! {
                                        if matches!(
                                            refund_clock,
                                            HtlcRefundClockState::NeedsClockSync
                                                | HtlcRefundClockState::Locked { .. }
                                        ) {
                                            button {
                                                r#type: "button",
                                                disabled: *clock_syncing.read(),
                                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    clock_syncing.set(true);
                                                    feedback.set(None);
                                                    spawn(async move {
                                                        if let Err(e) = scruple::sync_all().await {
                                                            feedback.set(Some(Err(e)));
                                                        }
                                                        clock_syncing.set(false);
                                                    });
                                                },
                                                RefreshIcon { class: "w-3 h-3".to_string() }
                                                if *clock_syncing.read() { "Syncing…" } else { "Sync Mint Clock" }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: is_busy || refund_clock != HtlcRefundClockState::Open,
                                            class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold cursor-pointer disabled:opacity-50",
                                            onclick: move |_| {
                                                let id = tid.clone();
                                                busy_id.set(Some(id.clone()));
                                                feedback.set(None);
                                                spawn(async move {
                                                    match scruple::get_outgoing_token_secret(&id).await {
                                                        Ok(raw_tok) => match scruple::reclaim_expired_p2pk_token(&raw_tok).await {
                                                            Ok(note) => feedback.set(Some(Ok(format!(
                                                                "Reclaimed expired P2PK token ({}) back to Spending!",
                                                                format_scruple_unit(note.amount, unit)
                                                            )))),
                                                            Err(e) => feedback.set(Some(Err(e))),
                                                        },
                                                        Err(e) => feedback.set(Some(Err(e))),
                                                    }
                                                    busy_id.set(None);
                                                });
                                            },
                                            "{p2pk_btn_label}"
                                        }
                                    },
                                    OutgoingTokenActionKind::P2pkIrrevocable => rsx! {
                                        span { class: "px-2 py-1 rounded-lg bg-muted text-muted-foreground text-[11px] font-medium",
                                            "Awaiting recipient"
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref qid) = abandon_quote_id.read().clone() {
                {
                    let q_confirm = qid.clone();
                    rsx! {
                        ConfirmModal {
                            title: "Abandon Orphaned Deposit?".to_string(),
                            message: "This removes the blocked deposit quote from your wallet list. Copy the quote ID and L1 txid first if you plan to ask the mint operator for manual recovery.".to_string(),
                            confirm_text: Some("Remove Quote".to_string()),
                            cancel_text: Some("Keep".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                let q = q_confirm.clone();
                                abandon_quote_id.set(None);
                                spawn(async move {
                                    let _ = scruple::abandon_orphaned_deposit(&q).await;
                                });
                            },
                            on_cancel: move |_| abandon_quote_id.set(None),
                        }
                    }
                }
            }
        }
    }
}
