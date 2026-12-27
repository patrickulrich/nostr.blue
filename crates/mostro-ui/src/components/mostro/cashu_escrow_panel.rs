//! Native Cashu 2-of-3 Escrow workspace panel for `MostroTradeDetail` (`mostro v0.20.5`).
//!
//! Covers all four Cashu escrow tracks:
//! - **Track A (Lock):** Seller locks `trade.sats_amount` in a NUT-11 2-of-3
//!   P2PK token (`{P_B, P_S, P_M}`, `refund = [P_S]`) directly from `nostr.blue`'s
//!   Cashu wallet (or submits an externally constructed 2-of-3 token on `playstore`).
//! - **Track B (Release):** Seller signs `SIG_INPUTS` release witnesses with their
//!   trade key and delivers the bundle P2P via encrypted trade chat; Buyer sweeps
//!   straight into their Cashu wallet.
//! - **Track C (Coop-Cancel Refund):** Buyer signs refund witnesses for Seller;
//!   Seller sweeps back into their Cashu wallet.
//! - **Track D (Dispute / Post-Locktime):** Winner sweeps with Mostro's `P_M`
//!   signatures (`Action::CashuPmSignature`), or Seller recovers alone after locktime.

use crate::components::icons::{AlertTriangleIcon, ClockIcon, WalletIcon};
use crate::components::CopyButton;
#[cfg(feature = "cashu")]
use crate::stores::mostro::cashu_escrow::{
    self, extract_peer_escrow_bundle, format_peer_escrow_bundle, parse_stored_pm_signatures,
    CashuPeerEscrowBundle,
};
use crate::stores::mostro::chat_log::ChatMsg;
use crate::stores::mostro::trade_store::{Trade, TradeStatus};
use crate::stores::mostro::{self, MOSTRO_NODE_CONFIG};
use crate::utils::format::format_sats_with_separator;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Props, Clone, PartialEq)]
pub struct CashuEscrowPanelProps {
    pub trade: Trade,
    pub peer_messages: Vec<ChatMsg>,
    pub on_share_in_chat: EventHandler<String>,
    pub busy: bool,
}

fn format_locktime_remaining(secs: i64) -> String {
    if secs <= 0 {
        return "unlocked".to_string();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

#[component]
pub fn CashuEscrowPanel(props: CashuEscrowPanelProps) -> Element {
    let mut locking = use_signal(|| false);
    let mut sweeping = use_signal(|| false);
    let mut sharing_sig = use_signal(|| false);
    let mut manual_open = use_signal(|| false);
    let mut manual_token = use_signal(String::new);
    let mut status_error = use_signal(|| Option::<String>::None);
    let mut status_ok = use_signal(|| Option::<String>::None);
    let mut sweep_token_input = use_signal(String::new);
    // Hoist toast handle into component render scope — never call `consume_toast()`
    // inside `async move` / detached tasks.
    let toast = consume_toast();
    {
        let oid = props.trade.order_id.clone();
        let mut last_order_id = use_signal(|| props.trade.order_id.clone());
        use_effect(use_reactive!(|oid| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                locking.set(false);
                sweeping.set(false);
                sharing_sig.set(false);
                manual_open.set(false);
                manual_token.set(String::new());
                sweep_token_input.set(String::new());
                status_error.set(None);
                status_ok.set(None);
            }
        }));
    }

    // Pin Cashu escrow metadata (mints, P_M, locktime_days) to this trade's
    // hosting daemon rather than the global active daemon.
    let node_cfg = mostro::resolve_daemon_for_trade(&props.trade)
        .ok()
        .map(|r| r.config)
        .or_else(|| MOSTRO_NODE_CONFIG.read().clone());
    if !cashu_escrow::is_cashu_trade(&props.trade, node_cfg.as_ref()) {
        return rsx! {};
    }

    let mint_url = props
        .trade
        .cashu_mint_url
        .clone()
        .or_else(|| node_cfg.as_ref().and_then(|c| c.all_cashu_mint_urls().into_iter().next()))
        .unwrap_or_default();
    let order_sats = props
        .trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .unwrap_or(0);
    let order_sats_fmt = format_sats_with_separator(order_sats);
    let is_seller = props.trade.is_seller();
    let is_buyer = props.trade.is_buyer();
    let has_cashu_wallet = cfg!(feature = "cashu");

    // Track D seller solo-recovery locktime deadline (default 15 days per daemon policy).
    let locktime_days = node_cfg
        .as_ref()
        .and_then(|c| c.cashu_escrow_locktime_days)
        .unwrap_or(15);
    let locktime_deadline = props
        .trade
        .created_at
        .saturating_add((locktime_days as i64).saturating_mul(86_400));
    let locktime_remaining = locktime_deadline - crate::platform::timestamp::now_secs() as i64;

    // Detect any peer-shared 2-of-3 Cashu release/refund bundle from NIP-44 trade chat.
    let detected_bundle: Option<CashuPeerEscrowBundle> = props
        .peer_messages
        .iter()
        .rev()
        .find_map(|m| extract_peer_escrow_bundle(&m.content));
    let pm_sigs = parse_stored_pm_signatures(&props.trade);
    let local_token = props
        .trade
        .cashu_escrow_token
        .clone()
        .or_else(|| {
            props
                .trade
                .pending_hold_invoice
                .clone()
                .filter(|s| s.starts_with("cashuA") || s.starts_with("cashuB"))
        });

    // Determine effective token + external signatures available for sweeping.
    let sweep_token_candidate = detected_bundle
        .as_ref()
        .map(|b| b.token.clone())
        .or_else(|| local_token.clone())
        .or_else(|| {
            let manual = sweep_token_input.read().trim().to_string();
            if manual.is_empty() { None } else { Some(manual) }
        });
    let mut external_sigs = pm_sigs.clone();
    if let Some(ref bundle) = detected_bundle {
        for sig in &bundle.signatures {
            if !external_sigs.iter().any(|e| e.secret == sig.secret && e.signature == sig.signature) {
                external_sigs.push(sig.clone());
            }
        }
    }

    let seller_needs_lock = is_seller && props.trade.status == TradeStatus::WaitingSellerToPay;
    let seller_can_sign_release = is_seller
        && local_token.is_some()
        && matches!(
            props.trade.status,
            TradeStatus::Active | TradeStatus::FiatSent | TradeStatus::Settled
        );
    let buyer_can_sign_refund = is_buyer
        && detected_bundle.is_some()
        && matches!(
            props.trade.status,
            TradeStatus::CancelPending | TradeStatus::CooperativelyCanceled
        );
    let can_sweep = !external_sigs.is_empty()
        || (is_seller
            && local_token.is_some()
            && matches!(
                props.trade.status,
                TradeStatus::Canceled
                    | TradeStatus::CooperativelyCanceled
                    | TradeStatus::CanceledByAdmin
                    | TradeStatus::Expired
                    | TradeStatus::Dispute
            ));

    #[cfg(feature = "cashu")]
    let mint_balance_sats: Option<u64> = if !mint_url.is_empty() {
        Some(
            nostrblue_core::lifecycle::mostro_host_port()
                .map(|p| p.cashu_mint_spendable_balance(&mint_url))
                .unwrap_or(0),
        )
    } else {
        None
    };
    #[cfg(not(feature = "cashu"))]
    let mint_balance_sats: Option<u64> = None;

    let insufficient_balance = mint_balance_sats.is_some_and(|b| order_sats > 0 && b < order_sats);

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-purple-500/30 rounded-2xl space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    WalletIcon { class: "w-4 h-4 text-purple-600 dark:text-purple-400 shrink-0".to_string() }
                    span { class: "text-sm font-semibold text-purple-700 dark:text-purple-300",
                        "Cashu 2-of-3 Escrow"
                    }
                    if order_sats > 0 {
                        span { class: "px-2 py-0.5 text-[11px] font-medium rounded bg-purple-500/15 text-purple-700 dark:text-purple-300 tabular-nums",
                            "{order_sats_fmt} sats"
                        }
                    }
                }
                if !mint_url.is_empty() {
                    span { class: "text-[11px] font-mono text-muted-foreground truncate max-w-[240px]",
                        title: "{mint_url}",
                        "{mint_url}"
                    }
                }
            }

            // Track A: Seller locks 2-of-3 Cashu escrow token
            if seller_needs_lock {
                div { class: "space-y-2.5 text-xs",
                    p { class: "text-muted-foreground",
                        "Lock {order_sats_fmt} sats into a non-custodial 2-of-3 P2PK Cashu escrow token on this mint. Mostro verifies the DLEQ proof and unspent state before advancing the trade to Active."
                    }
                    if let Some(bal) = mint_balance_sats {
                        p { class: "text-[11px] text-muted-foreground tabular-nums",
                            "Spendable balance on this mint: "
                            span {
                                class: if insufficient_balance {
                                    "font-semibold text-destructive"
                                } else {
                                    "font-semibold text-foreground"
                                },
                                "{format_sats_with_separator(bal)} sats"
                            }
                        }
                    }
                    if insufficient_balance {
                        {
                            let shortfall = order_sats.saturating_sub(mint_balance_sats.unwrap_or(0));
                            rsx! {
                                div { class: "p-2.5 rounded-xl border border-amber-500/35 bg-amber-500/10 text-amber-800 dark:text-amber-300 flex items-center justify-between gap-2 flex-wrap",
                                    div { class: "flex items-center gap-1.5",
                                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { class: "tabular-nums",
                                            "Need {format_sats_with_separator(shortfall)} more sats on this mint to lock escrow."
                                        }
                                    }
                                    {
                                        #[cfg(feature = "cashu")]
                                        {
                                            rsx! {
                                                Link {
                                                    to: crate::route_paths::cashu_wallet(),
                                                    class: "px-2.5 py-1 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-[11px] font-semibold shrink-0",
                                                    "Top up Cashu Wallet"
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "cashu"))]
                                        {
                                            rsx! {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if has_cashu_wallet {
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-xl bg-purple-600 hover:bg-purple-700 text-white font-semibold disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer transition",
                            disabled: *locking.read() || props.busy || mint_url.is_empty() || order_sats == 0 || insufficient_balance,
                            onclick: {
                                let oid = props.trade.order_id.clone();
                                let m = mint_url.clone();
                                let toast_api = toast;
                                move |_| {
                                    let oid = oid.clone();
                                    let m = m.clone();
                                    locking.set(true);
                                    status_error.set(None);
                                    status_ok.set(None);
                                    let session_gen = crate::stores::auth_store::session_generation();
                                    crate::platform::spawn::spawn_forever_catch_unwind("mostro_cashu_lock_escrow", async move {
                                        let outcome = cashu_escrow::lock_escrow_from_wallet(&oid, &m).await;
                                        if !crate::stores::auth_store::session_current(session_gen) {
                                            return;
                                        }
                                        match outcome {
                                            Ok(_) => {
                                                let _ = status_ok.try_write().map(|mut w| {
                                                    *w = Some("2-of-3 Cashu escrow submitted to daemon. Waiting for verification…".to_string());
                                                });
                                                toast_api.info(
                                                    "Cashu escrow submitted".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(e) => {
                                                let mounted = status_error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                                                if !mounted {
                                                    toast_api.error(
                                                        format!("Cashu escrow lock failed: {e}"),
                                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                                    );
                                                }
                                            }
                                        }
                                        let _ = locking.try_write().map(|mut w| *w = false);
                                    });
                                }
                            },
                            if *locking.read() {
                                "Locking 2-of-3 Escrow…"
                            } else {
                                "Lock {order_sats_fmt} sats from Cashu Wallet (2-of-3)"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "text-[11px] text-primary hover:underline cursor-pointer",
                        onclick: move |_| {
                            let next = !*manual_open.read();
                            manual_open.set(next);
                        },
                        if *manual_open.read() {
                            "Hide manual 2-of-3 token input"
                        } else {
                            "Or paste an externally created 2-of-3 Cashu token"
                        }
                    }
                    if *manual_open.read() || !has_cashu_wallet {
                        div { class: "space-y-2 p-2.5 rounded-xl border border-border bg-muted/30",
                            textarea {
                                class: "w-full p-2 border border-border rounded-lg bg-background text-xs font-mono min-h-[64px]",
                                placeholder: "Paste 2-of-3 P2PK Cashu token (cashuB...)",
                                value: "{manual_token}",
                                oninput: move |e| manual_token.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-1.5 rounded-lg bg-primary text-primary-foreground font-medium disabled:opacity-50 cursor-pointer",
                                disabled: *locking.read() || manual_token.read().trim().is_empty() || mint_url.is_empty(),
                                onclick: {
                                    let oid = props.trade.order_id.clone();
                                    let m = mint_url.clone();
                                    let toast_api = toast;
                                    move |_| {
                                        let oid = oid.clone();
                                        let m = m.clone();
                                        let tok = manual_token.read().clone();
                                        locking.set(true);
                                        status_error.set(None);
                                        let session_gen = crate::stores::auth_store::session_generation();
                                        crate::platform::spawn::spawn_forever_catch_unwind("mostro_cashu_submit_manual_escrow", async move {
                                            let outcome = cashu_escrow::submit_cashu_escrow_proof(&oid, tok, m, None).await;
                                            if !crate::stores::auth_store::session_current(session_gen) {
                                                return;
                                            }
                                            match outcome {
                                                Ok(()) => {
                                                    let _ = manual_token.try_write().map(|mut w| *w = String::new());
                                                    let mounted = status_ok.try_write().map(|mut w| {
                                                        *w = Some("Manual Cashu escrow proof submitted.".to_string());
                                                    }).is_ok();
                                                    if !mounted {
                                                        toast_api.info(
                                                            "Manual Cashu escrow proof submitted".to_string(),
                                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                                        );
                                                    }
                                                }
                                                Err(e) => {
                                                    let mounted = status_error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                                                    if !mounted {
                                                        toast_api.error(
                                                            format!("Escrow proof submission failed: {e}"),
                                                            ToastOptions::new().duration(Duration::from_secs(5)),
                                                        );
                                                    }
                                                }
                                            }
                                            let _ = locking.try_write().map(|mut w| *w = false);
                                        });
                                    }
                                },
                                "Submit Cashu Lock Proof"
                            }
                        }
                    }
                }
            }

            // Track B: Seller signs & shares P2P release signature directly with Buyer over E2E chat
            if seller_can_sign_release {
                div { class: "p-2.5 rounded-xl bg-muted/40 border border-border space-y-2 text-xs",
                    p { class: "font-medium", "Track B — P2P Cashu Release Signature" }
                    p { class: "text-muted-foreground",
                        "Once you confirm fiat receipt and release, send your 2-of-3 Cashu release signature directly to the buyer in E2E chat (Mostro never sees it)."
                    }
                    if has_cashu_wallet {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white font-medium disabled:opacity-50 cursor-pointer",
                            disabled: *sharing_sig.read(),
                            onclick: {
                                let tok = local_token.clone().unwrap_or_default();
                                let m = mint_url.clone();
                                let trade_idx = props.trade.trade_index;
                                let privacy = props.trade.privacy_mode;
                                let on_share = props.on_share_in_chat;
                                move |_| {
                                    sharing_sig.set(true);
                                    status_error.set(None);
                                    let Some(keys) = mostro::try_get() else {
                                        status_error.set(Some("Mostro keys not initialized.".to_string()));
                                        sharing_sig.set(false);
                                        return;
                                    };
                                    match keys.get_trade_key_for_trade(trade_idx, privacy) {
                                        Ok(tk) => match cashu_escrow::sign_escrow_token_for_peer(
                                            &tok,
                                            &tk,
                                            if m.is_empty() { None } else { Some(m.clone()) },
                                        ) {
                                            Ok(bundle) => match format_peer_escrow_bundle(&bundle) {
                                                Ok(msg) => {
                                                    on_share.call(msg);
                                                    status_ok.set(Some(
                                                        "Signed & sent P2P Cashu release bundle in E2E trade chat.".to_string(),
                                                    ));
                                                }
                                                Err(e) => status_error.set(Some(e)),
                                            },
                                            Err(e) => status_error.set(Some(e)),
                                        },
                                        Err(e) => status_error.set(Some(format!("Key error: {e}"))),
                                    }
                                    sharing_sig.set(false);
                                }
                            },
                            "Sign & Send Release Signature in E2E Chat"
                        }
                    }
                }
            }

            // Track C: Buyer signs cooperative-cancel refund signature for Seller
            if buyer_can_sign_refund && has_cashu_wallet {
                if let Some(ref bundle) = detected_bundle {
                    {
                        let tok = bundle.token.clone();
                        let m = bundle.mint_url.clone();
                        let trade_idx = props.trade.trade_index;
                        let privacy = props.trade.privacy_mode;
                        let on_share = props.on_share_in_chat;
                        rsx! {
                            div { class: "p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2 text-xs",
                                p { class: "font-medium text-amber-800 dark:text-amber-300",
                                    "Track C — Cooperative Cancel Refund Signature"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-medium cursor-pointer",
                                    onclick: move |_| {
                                        let Some(keys) = mostro::try_get() else {
                                            status_error.set(Some("Mostro keys not initialized.".to_string()));
                                            return;
                                        };
                                        match keys.get_trade_key_for_trade(trade_idx, privacy) {
                                            Ok(tk) => match cashu_escrow::sign_escrow_token_for_peer(&tok, &tk, m.clone()) {
                                                Ok(refund_bundle) => match format_peer_escrow_bundle(&refund_bundle) {
                                                    Ok(msg) => {
                                                        on_share.call(msg);
                                                        status_ok.set(Some("Sent cooperative-cancel refund signature in E2E chat.".to_string()));
                                                    }
                                                    Err(e) => status_error.set(Some(e)),
                                                },
                                                Err(e) => status_error.set(Some(e)),
                                            },
                                            Err(e) => status_error.set(Some(format!("Key error: {e}"))),
                                        }
                                    },
                                    "Sign & Send Refund Signature to Seller"
                                }
                            }
                        }
                    }
                }
            }

            // Track D Locktime countdown badge (visible once Seller has locked escrow)
            if is_seller && local_token.is_some() && props.trade.status != TradeStatus::Success {
                div { class: "p-2.5 rounded-xl bg-muted/35 border border-border/70 flex items-center gap-2 text-[11px] text-muted-foreground tabular-nums",
                    ClockIcon { class: "w-3.5 h-3.5 shrink-0 text-purple-500".to_string() }
                    if locktime_remaining > 0 {
                        span {
                            "Track D solo recovery locktime ({locktime_days}d): unlocks in "
                            strong { class: "text-foreground", "{format_locktime_remaining(locktime_remaining)}" }
                        }
                    } else {
                        span { class: "text-emerald-700 dark:text-emerald-300 font-medium",
                            "Track D seller refund locktime reached — solo recovery sweep available below."
                        }
                    }
                }
            }

            // Track B/C/D: Sweep 2-of-3 Cashu Escrow to Wallet (or copy for external wallet)
            if can_sweep {
                div { class: "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/30 space-y-2.5 text-xs",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        span { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                            if !pm_sigs.is_empty() {
                                "Mostro P_M Counter-Signature Received ({pm_sigs.len()} proof(s))"
                            } else if !external_sigs.is_empty() {
                                "Counterparty Signature Received ({external_sigs.len()} proof(s))"
                            } else {
                                "Seller Escrow Recovery Available"
                            }
                        }
                    }
                    if sweep_token_candidate.is_none() {
                        input {
                            class: "w-full p-2 border border-border rounded-lg bg-background text-xs font-mono",
                            r#type: "text",
                            placeholder: "Paste the escrowed 2-of-3 Cashu token (cashuB...) to sweep...",
                            value: "{sweep_token_input}",
                            oninput: move |e| sweep_token_input.set(e.value()),
                        }
                    }
                    if has_cashu_wallet {
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                            disabled: *sweeping.read() || sweep_token_candidate.is_none(),
                            onclick: {
                                let tok_opt = sweep_token_candidate.clone();
                                let sigs = external_sigs.clone();
                                let m = mint_url.clone();
                                let trade_idx = props.trade.trade_index;
                                let privacy = props.trade.privacy_mode;
                                let toast_api = toast;
                                move |_| {
                                    let Some(tok) = tok_opt.clone() else { return };
                                    let Some(keys) = mostro::try_get() else {
                                        status_error.set(Some("Mostro keys not initialized.".to_string()));
                                        return;
                                    };
                                    let Ok(tk) = keys.get_trade_key_for_trade(trade_idx, privacy) else {
                                        status_error.set(Some("Could not derive trade key.".to_string()));
                                        return;
                                    };
                                    let sigs = sigs.clone();
                                    let m = m.clone();
                                    sweeping.set(true);
                                    status_error.set(None);
                                    status_ok.set(None);
                                    let session_gen = crate::stores::auth_store::session_generation();
                                    crate::platform::spawn::spawn_forever_catch_unwind("mostro_cashu_sweep_escrow", async move {
                                        let hint = if m.is_empty() { None } else { Some(m.as_str()) };
                                        let outcome = cashu_escrow::sweep_escrow_token_to_wallet(&tok, &sigs, &tk, hint).await;
                                        if !crate::stores::auth_store::session_current(session_gen) {
                                            return;
                                        }
                                        match outcome {
                                            Ok(sats) => {
                                                let fmt = format_sats_with_separator(sats);
                                                let _ = status_ok.try_write().map(|mut w| {
                                                    *w = Some(format!(
                                                        "Swept {fmt} sats from 2-of-3 Cashu escrow into your wallet!"
                                                    ));
                                                });
                                                toast_api.success(
                                                    "Cashu escrow swept".to_string(),
                                                    ToastOptions::new()
                                                        .description(format!("Received {fmt} sats into your Cashu wallet."))
                                                        .duration(Duration::from_secs(5)),
                                                );
                                            }
                                            Err(e) => {
                                                let mounted = status_error.try_write().map(|mut w| *w = Some(e.clone())).is_ok();
                                                if !mounted {
                                                    toast_api.error(
                                                        format!("Cashu escrow sweep failed: {e}"),
                                                        ToastOptions::new().duration(Duration::from_secs(5)),
                                                    );
                                                }
                                            }
                                        }
                                        let _ = sweeping.try_write().map(|mut w| *w = false);
                                    });
                                }
                            },
                            if *sweeping.read() {
                                "Sweeping to Cashu Wallet…"
                            } else {
                                "Sweep Cashu Escrow to Wallet"
                            }
                        }
                    } else if !props.trade.cashu_pm_signatures.is_empty() {
                        {
                            let sig_json = serde_json::to_string(&props.trade.cashu_pm_signatures)
                                .unwrap_or_default();
                            rsx! {
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-muted-foreground", "Copy P_M signatures for external Cashu wallet:" }
                                    CopyButton {
                                        value: sig_json,
                                        class: "px-2 py-1 border border-border rounded text-xs".to_string(),
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref ok_msg) = *status_ok.read() {
                p { class: "text-xs text-emerald-600 dark:text-emerald-400 font-medium", "{ok_msg}" }
            }
            if let Some(ref err_msg) = *status_error.read() {
                p { class: "text-xs text-destructive", "{err_msg}" }
            }
        }
    }
}
