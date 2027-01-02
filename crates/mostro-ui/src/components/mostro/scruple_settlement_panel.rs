//! Dedicated Scruple (`XSL` / `℈`) On-Chain Settlement & Dispute Verifier panels.
//!
//! - [`ScrupleSettlementPanel`]: auto-mounted in `MostroTradeDetail` on any trade
//!   where `trade.fiat_code == "XSL"`. Handles Seller Bech32m address entry & E2E
//!   payment request sharing, live `scruple-electrum` on-chain verification with
//!   0-conf DSProof double-spend alerts, Buyer ScruplePay QR & TXID broadcast
//!   confirmation, and live release-guard state fed to `TradeActionPanel`.
//! - [`ScrupleSolverVerifier`]: auto-mounted in `MostroAdminDisputeDetail` on
//!   `XSL` disputes so the solver can cryptographically verify grains paid,
//!   `addr_hash`, confirmations, and DSProof status directly via `scruple-electrum`.

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, ScrupleIcon};
#[cfg(feature = "scruple")]
use crate::components::ConfirmModal;
use crate::components::{CopyButton, QrCodeSvg};
use crate::stores::mostro::chat_log::ChatMsg;
use crate::stores::mostro::trade_store::{Trade, TradeStatus};
use crate::stores::mostro::{self, MOSTRO_NODE_CONFIG};
use crate::stores::ui::p2p_settings;
use dioxus::prelude::*;
use nostrblue_mostro::scruple::{
    build_payment_uri, extract_scruple_chat_hints, format_grains_as_xsl, is_scruple_currency,
    parse_xsl_decimal_to_grains, validate_scruple_txid, xsl_to_grains, ScrupleAddress,
    ScrupleAddressKind, ScrupleNetwork, GRAINS_PER_XSL, SCRUPLE_SYMBOL,
};
use nostrblue_services_api::scruple_electrum::{
    self, address_explorer_url, tx_explorer_url, ScruplePaymentVerification,
    ScrupleVerifyConstraints,
};
use std::time::Duration;

fn expected_addr_version(kind: ScrupleAddressKind) -> u8 {
    match kind {
        ScrupleAddressKind::SingleKeyV1 => 1,
        ScrupleAddressKind::MultisigV2 => 2,
    }
}

fn expected_network_name(network: ScrupleNetwork) -> &'static str {
    match network {
        ScrupleNetwork::Mainnet => "mainnet",
        ScrupleNetwork::Testnet => "testnet",
        ScrupleNetwork::Devnet => "devnet",
    }
}

fn collect_excluded_txids(current_order_id: &str) -> Vec<String> {
    mostro::TRADES
        .peek()
        .iter()
        .filter(|t| t.order_id != current_order_id)
        .filter_map(|t| t.scruple_txid.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Isolated ticking leaf so "last checked Xs ago" refreshes every 5s without
/// re-rendering the QR or inputs.
#[component]
fn LastCheckedAgo(electrum_url: String, checked_at: u64) -> Element {
    let mut now_secs = use_signal(crate::platform::timestamp::now_secs);
    use_future(move || async move {
        for _ in 0..720u32 {
            crate::platform::timer::sleep(Duration::from_secs(5)).await;
            now_secs.set(crate::platform::timestamp::now_secs());
        }
    });
    let age_s = now_secs.read().saturating_sub(checked_at);
    let age_label = if age_s < 60 {
        format!("{age_s}s ago")
    } else {
        format!("{}m {}s ago", age_s / 60, age_s % 60)
    };
    rsx! {
        p { class: "text-[11px] text-muted-foreground tabular-nums",
            "Electrum verified via {electrum_url} · last checked {age_label}"
        }
    }
}

/// Live release-guard summary passed from `ScrupleSettlementPanel` to `TradeActionPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrupleReleaseGuard {
    /// Confirmed with at least `required_confs` confirmations and full exact grains.
    Verified {
        txid: String,
        confirmations: u32,
    },
    /// Critical 0-conf DSProof double-spend alert!
    DoubleSpend {
        txid: String,
    },
    /// Transaction found, but paid less than expected grains or wrong address.
    InvalidPayment {
        reason: String,
    },
    /// Transaction seen in mempool (0-conf) or fewer than `required_confs` confirmations.
    InsufficientConfirmations {
        txid: String,
        confirmations: u32,
        required: u32,
    },
    /// No verified XSL payment has been observed on-chain yet.
    Unverified,
}

impl ScrupleReleaseGuard {
    /// Human-readable warning to surface inside Seller's Release `ConfirmModal`
    /// (`None` when payment is fully confirmed with exact grains).
    pub fn release_warning_message(&self) -> Option<String> {
        match self {
            Self::Verified { .. } => None,
            Self::DoubleSpend { txid } => Some(format!(
                "DANGER — DOUBLE-SPEND DETECTED (DSProof) on Scruple tx {}…! DO NOT release BTC escrow. Open a dispute immediately.",
                &txid[..txid.len().min(12)]
            )),
            Self::InvalidPayment { reason } => Some(format!(
                "WARNING — Scruple on-chain verification failed: {reason}. Releasing BTC now is irreversible!"
            )),
            Self::InsufficientConfirmations {
                confirmations,
                required,
                ..
            } => Some(if *confirmations == 0 {
                format!(
                    "WARNING — Scruple payment is still UNCONFIRMED (0/{required} confirmations, 0-conf mempool). Waiting for {required} confirmation(s) (~{} min) is strongly recommended before releasing BTC.",
                    u64::from(*required) * 5
                )
            } else {
                format!(
                    "NOTICE — Scruple payment currently has {confirmations}/{required} confirmations. Releasing BTC is irreversible; consider waiting for {required} confirmations."
                )
            }),
            Self::Unverified => Some(
                "WARNING — No matching Scruple (XSL) payment has been verified on-chain via Electrum yet. Check on-chain status before releasing BTC escrow."
                    .to_string(),
            ),
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ScrupleSettlementPanelProps {
    pub trade: Trade,
    pub peer_messages: Vec<ChatMsg>,
    pub on_share_in_chat: EventHandler<String>,
    pub on_mark_fiat_sent: EventHandler<()>,
    #[props(default)]
    pub on_guard_change: Option<EventHandler<ScrupleReleaseGuard>>,
    pub busy: bool,
}

#[component]
pub fn ScrupleSettlementPanel(props: ScrupleSettlementPanelProps) -> Element {
    if !is_scruple_currency(&props.trade.fiat_code) {
        return rsx! {};
    }
    rsx! {
        ScrupleSettlementPanelInner { inner: props }
    }
}

#[component]
fn ScrupleSettlementPanelInner(inner: ScrupleSettlementPanelProps) -> Element {
    let props = inner;
    let mut address_input = use_signal(|| {
        props
            .trade
            .scruple_receive_address
            .clone()
            .or_else(|| {
                if props.trade.is_seller() {
                    p2p_settings::scruple_default_address()
                } else {
                    None
                }
            })
            .unwrap_or_default()
    });
    let mut txid_input = use_signal(|| props.trade.scruple_txid.clone().unwrap_or_default());
    let mut checking = use_signal(|| false);
    let mut check_error = use_signal(|| Option::<String>::None);
    let mut verification = use_signal(|| Option::<ScruplePaymentVerification>::None);
    let mut last_checked_at = use_signal(|| Option::<u64>::None);
    let mut poll_tick = use_signal(|| 0u32);
    let poll_guard = crate::hooks::use_stale_guard();
    let verify_guard = crate::hooks::use_stale_guard();
    #[cfg(feature = "scruple")]
    let send_guard = crate::hooks::use_stale_guard();
    #[cfg(feature = "scruple")]
    let mut allocating_addr = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut paying_builtin = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut confirm_pay_target = use_signal(|| Option::<String>::None);

    {
        let oid = props.trade.order_id.clone();
        let default_addr = props
            .trade
            .scruple_receive_address
            .clone()
            .or_else(|| {
                if props.trade.is_seller() {
                    p2p_settings::scruple_default_address()
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let default_txid = props.trade.scruple_txid.clone().unwrap_or_default();
        let mut last_order_id = use_signal(|| props.trade.order_id.clone());
        use_effect(use_reactive!(|(oid, default_addr, default_txid)| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                poll_guard.bump();
                verify_guard.bump();
                #[cfg(feature = "scruple")]
                {
                    send_guard.bump();
                    allocating_addr.set(false);
                    paying_builtin.set(false);
                    confirm_pay_target.set(None);
                }
                address_input.set(default_addr);
                txid_input.set(default_txid);
                checking.set(false);
                check_error.set(None);
                verification.set(None);
                last_checked_at.set(None);
                poll_tick.set(0);
            }
        }));
    }

    let node_cfg = mostro::resolve_daemon_for_trade(&props.trade)
        .ok()
        .map(|r| r.config)
        .or_else(|| MOSTRO_NODE_CONFIG.read().clone());
    let lnd_networks: Vec<String> = node_cfg
        .as_ref()
        .map(|c| c.lnd_networks.clone())
        .unwrap_or_default();
    let electrum_url = p2p_settings::effective_scruple_electrum_url();
    let explorer_url = p2p_settings::effective_scruple_explorer_url();
    let required_confs = p2p_settings::scruple_required_confs();

    let expected_grains: u64 =
        parse_xsl_decimal_to_grains(props.trade.fiat_amount.trim()).unwrap_or(0);
    let expected_xsl_display: String = format_grains_as_xsl(expected_grains);
    let implied_rate = props
        .trade
        .sats_amount
        .and_then(|s| u64::try_from(s).ok())
        .filter(|&s| s > 0 && expected_grains > 0)
        .map(|s| (s as f64) * (GRAINS_PER_XSL as f64) / (expected_grains as f64))
        .filter(|r| r.is_finite() && *r > 0.0);

    // Extract any addresses, ScruplePay URIs, txids, and eCash tokens from peer E2E chat.
    let msg_refs: Vec<&str> = props
        .peer_messages
        .iter()
        .map(|m| m.content.as_str())
        .collect();
    let chat_hints = extract_scruple_chat_hints(&msg_refs);
    // For Buyer auto-adoption of Seller's receive address, inspect ONLY counterparty (`!m.is_me`)
    // messages so a Buyer's own pasted address never overrides the Seller's settlement address.
    let counterparty_refs: Vec<&str> = props
        .peer_messages
        .iter()
        .filter(|m| !m.is_me)
        .map(|m| m.content.as_str())
        .collect();
    let counterparty_hints = extract_scruple_chat_hints(&counterparty_refs);

    // Effective receive address: Seller uses their input; Buyer auto-adopts Seller's chat address.
    let effective_addr_str = {
        let manual = address_input.read().trim().to_string();
        if !manual.is_empty() {
            manual
        } else {
            let addr_hints = if props.trade.is_seller() {
                &chat_hints
            } else {
                &counterparty_hints
            };
            if let Some(first_uri) = addr_hints.uris.last() {
                first_uri.address.bech32m.clone()
            } else if let Some(first_addr) = addr_hints.addresses.last() {
                first_addr.bech32m.clone()
            } else {
                String::new()
            }
        }
    };
    let parsed_addr = if effective_addr_str.is_empty() {
        None
    } else {
        Some(ScrupleAddress::parse(&effective_addr_str))
    };

    // Effective txid: manual input or most recently shared txid in E2E chat.
    let effective_txid = {
        let manual = txid_input.read().trim().to_string();
        if !manual.is_empty() {
            Some(manual)
        } else {
            chat_hints.txids.last().cloned()
        }
    };

    // Periodic 20s auto-poll while trade is Active / FiatSent and Seller has a valid address
    // and verification hasn't reached `required_confs` yet.
    let should_auto_poll = matches!(props.trade.status, TradeStatus::Active | TradeStatus::FiatSent)
        && parsed_addr.as_ref().is_some_and(Result::is_ok)
        && expected_grains > 0
        && !matches!(
            verification.read().as_ref(),
            Some(ScruplePaymentVerification::Confirmed { confirmations, .. }) if *confirmations >= required_confs
        );

    {
        let order_id_poll = props.trade.order_id.clone();
        use_effect(use_reactive!(|(should_auto_poll, order_id_poll)| {
            let _ = order_id_poll;
            let stamp = poll_guard.bump();
            if !should_auto_poll {
                return;
            }
            // Bounded 20s polling loop (up to 30 minutes / 90 ticks) stopping
            // immediately if the trade changes, unmounts, or confirms.
            spawn(async move {
                for _ in 0..90u32 {
                    crate::platform::timer::sleep(Duration::from_secs(20)).await;
                    if poll_guard.is_stale(stamp) {
                        break;
                    }
                    let next = poll_tick.peek().wrapping_add(1);
                    poll_tick.set(next);
                }
            });
        }));
    }

    // Trigger check whenever `poll_tick` advances (and on initial address/txid readiness).
    {
        let tick = *poll_tick.read();
        let addr_ok = parsed_addr.as_ref().and_then(|r| r.as_ref().ok()).cloned();
        let txid_opt = effective_txid.clone();
        let e_url = electrum_url.clone();
        let on_guard = props.on_guard_change;
        let order_id_for_poll = props.trade.order_id.clone();
        let trade_created_at = props.trade.created_at;
        use_effect(use_reactive!(|(tick, addr_ok, txid_opt)| {
            if tick == 0 && txid_opt.is_none() {
                return;
            }
            let Some(addr) = addr_ok else { return };
            if expected_grains == 0 || *checking.peek() {
                return;
            }
            let stamp = verify_guard.bump();
            let e_url = e_url.clone();
            let valid_tx = txid_opt.and_then(|t| validate_scruple_txid(&t).ok());
            let excluded_txids = collect_excluded_txids(&order_id_for_poll);
            checking.set(true);
            check_error.set(None);
            spawn(async move {
                let constraints = ScrupleVerifyConstraints {
                    expected_addr_version: Some(expected_addr_version(addr.kind)),
                    min_timestamp_secs: (trade_created_at > 0).then_some(trade_created_at),
                    excluded_txids: &excluded_txids,
                    expected_network: Some(expected_network_name(addr.network)),
                };
                match scruple_electrum::verify_xsl_payment_strict(
                    &e_url,
                    &addr.bech32m,
                    &addr.addr_hash_hex,
                    expected_grains,
                    valid_tx.as_deref(),
                    &constraints,
                )
                .await
                {
                    Ok(res) => {
                        if verify_guard.is_stale(stamp) {
                            return;
                        }
                        let guard = verification_to_guard(&res, required_confs);
                        verification.set(Some(res));
                        last_checked_at.set(Some(crate::platform::timestamp::now_secs()));
                        if let Some(cb) = on_guard {
                            cb.call(guard);
                        }
                    }
                    Err(e) => {
                        if !verify_guard.is_stale(stamp) {
                            check_error.set(Some(e));
                        }
                    }
                }
                if !verify_guard.is_stale(stamp) {
                    checking.set(false);
                }
            });
        }));
    }

    let run_manual_check = {
        let addr_ok = parsed_addr.as_ref().and_then(|r| r.as_ref().ok()).cloned();
        let txid_opt = effective_txid.clone();
        let e_url = electrum_url.clone();
        let on_guard = props.on_guard_change;
        let oid = props.trade.order_id.clone();
        let trade_created_at = props.trade.created_at;
        move |_| {
            let Some(addr) = addr_ok.clone() else {
                check_error.set(Some("Enter a valid Scruple Bech32m address first.".to_string()));
                return;
            };
            if expected_grains == 0 {
                check_error.set(Some("Expected XSL amount is not settled yet (0 grains).".to_string()));
                return;
            }
            let valid_tx = txid_opt.clone().and_then(|t| validate_scruple_txid(&t).ok());
            if let Some(mut t) = mostro::find_by_order_id(&oid) {
                t.scruple_receive_address = Some(addr.bech32m.clone());
                if let Some(ref tx) = valid_tx {
                    t.scruple_txid = Some(tx.clone());
                }
                mostro::upsert_trade(t);
            }
            let stamp = verify_guard.bump();
            let excluded_txids = collect_excluded_txids(&oid);
            let e_url = e_url.clone();
            checking.set(true);
            check_error.set(None);
            spawn(async move {
                let constraints = ScrupleVerifyConstraints {
                    expected_addr_version: Some(expected_addr_version(addr.kind)),
                    min_timestamp_secs: (trade_created_at > 0).then_some(trade_created_at),
                    excluded_txids: &excluded_txids,
                    expected_network: Some(expected_network_name(addr.network)),
                };
                match scruple_electrum::verify_xsl_payment_strict(
                    &e_url,
                    &addr.bech32m,
                    &addr.addr_hash_hex,
                    expected_grains,
                    valid_tx.as_deref(),
                    &constraints,
                )
                .await
                {
                    Ok(res) => {
                        if verify_guard.is_stale(stamp) {
                            return;
                        }
                        let guard = verification_to_guard(&res, required_confs);
                        verification.set(Some(res));
                        last_checked_at.set(Some(crate::platform::timestamp::now_secs()));
                        if let Some(cb) = on_guard {
                            cb.call(guard);
                        }
                    }
                    Err(e) => {
                        if !verify_guard.is_stale(stamp) {
                            check_error.set(Some(e));
                        }
                    }
                }
                if !verify_guard.is_stale(stamp) {
                    checking.set(false);
                }
            });
        }
    };

    let payment_uri = parsed_addr
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|addr| {
            if expected_grains == 0 {
                build_payment_uri(addr, None)
            } else if expected_grains.is_multiple_of(GRAINS_PER_XSL) {
                build_payment_uri(addr, Some(expected_grains / GRAINS_PER_XSL))
            } else {
                format!(
                    "scruple:{}?amount={}",
                    addr.bech32m,
                    format_grains_as_xsl(expected_grains)
                )
            }
        });

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-teal-500/35 rounded-2xl space-y-3",
            // Header
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    ScrupleIcon { class: "w-4 h-4 text-teal-600 dark:text-teal-400 shrink-0".to_string() }
                    span { class: "text-sm font-semibold text-teal-700 dark:text-teal-300",
                        "Scruple (XSL) On-Chain Settlement"
                    }
                    if expected_grains > 0 {
                        span { class: "px-2 py-0.5 text-[11px] font-semibold rounded bg-teal-500/15 text-teal-700 dark:text-teal-300 tabular-nums",
                            "{SCRUPLE_SYMBOL} {expected_xsl_display} XSL"
                        }
                    }
                }
                if let Some(rate) = implied_rate {
                    span { class: "text-[11px] text-muted-foreground tabular-nums",
                        "{rate.round() as u64} sats / XSL"
                    }
                }
            }

            if chat_hints.has_ecash_token {
                div { class: "p-2.5 rounded-lg border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300",
                    "SIP-0002 Scruple eCash (`scashA...`) detected in chat. Bearer eCash tokens MUST be claimed (swapped) immediately upon receipt — for P2P escrow settlement, prefer verifiable L1 on-chain XSL."
                }
            }

            // SELLER VIEW (XSL Receiver)
            if props.trade.is_seller() {
                div { class: "space-y-2.5 text-xs",
                    div { class: "space-y-1",
                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                            label { class: "font-medium text-muted-foreground",
                                "Your Scruple Receive Address (Bech32m xsl1p… or multisig xsl1z…)"
                            }
                            {
                                #[cfg(feature = "scruple")]
                                {
                                    let oid = props.trade.order_id.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "px-2 py-0.5 rounded border border-border hover:bg-accent text-[11px] font-medium disabled:opacity-50",
                                            disabled: *allocating_addr.read(),
                                            onclick: move |_| {
                                                let oid = oid.clone();
                                                let stamp = send_guard.bump();
                                                allocating_addr.set(true);
                                                check_error.set(None);
                                                spawn(async move {
                                                    let addr_res = match nostrblue_core::lifecycle::mostro_host_port() {
                                                        Some(port) => port.scruple_allocate_receive_address().await,
                                                        None => Err("Scruple wallet is not available.".to_string()),
                                                    };
                                                    match addr_res {
                                                        Ok(fresh) => {
                                                            if let Some(mut t) = mostro::find_by_order_id(&oid) {
                                                                t.scruple_receive_address = Some(fresh.clone());
                                                                mostro::upsert_trade(t);
                                                            }
                                                            if !send_guard.is_stale(stamp) {
                                                                address_input.set(fresh);
                                                            }
                                                        }
                                                        Err(e) => {
                                                            if !send_guard.is_stale(stamp) {
                                                                check_error.set(Some(e));
                                                            }
                                                        }
                                                    }
                                                    if !send_guard.is_stale(stamp) {
                                                        allocating_addr.set(false);
                                                    }
                                                });
                                            },
                                            if *allocating_addr.read() { "Generating…" } else { "Fresh Address" }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "scruple"))]
                                {
                                    rsx! {}
                                }
                            }
                        }
                        input {
                            class: "w-full px-3 py-2 border border-border rounded-lg bg-background font-mono text-xs",
                            r#type: "text",
                            placeholder: "xsl1p... or xsl1z...",
                            value: "{address_input}",
                            oninput: move |e| {
                                address_input.set(e.value());
                                check_error.set(None);
                            },
                        }
                        if let Some(ref res) = parsed_addr {
                            match res {
                                Ok(addr) => {
                                    let net_ok = addr.matches_btc_network(&lnd_networks);
                                    rsx! {
                                        div { class: "flex items-center flex-wrap gap-1.5 pt-0.5",
                                            span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[10px] font-medium",
                                                CheckCircleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                "{addr.network.label()} · {addr.kind.label()}"
                                            }
                                            if addr.is_legacy {
                                                span { class: "px-1.5 py-0.5 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 text-[10px]",
                                                    "Legacy unchecksummed format — Bech32m recommended"
                                                }
                                            }
                                            if !net_ok {
                                                span { class: "px-1.5 py-0.5 rounded bg-destructive/15 text-destructive text-[10px] font-semibold",
                                                    "Network mismatch vs daemon Bitcoin network!"
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(err) => rsx! {
                                    p { class: "text-destructive text-[11px]", "{err}" }
                                },
                            }
                        }
                    }

                    if let Some(ref uri) = payment_uri {
                        div { class: "flex items-center gap-2 flex-wrap",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-teal-600 hover:bg-teal-700 text-white font-medium disabled:opacity-50",
                                disabled: props.trade.counterparty_pubkey.is_none(),
                                onclick: {
                                    let uri = uri.clone();
                                    let oid = props.trade.order_id.clone();
                                    let addr_str = parsed_addr
                                        .as_ref()
                                        .and_then(|r| r.as_ref().ok())
                                        .map(|a| a.bech32m.clone());
                                    let on_share = props.on_share_in_chat;
                                    let exp_disp = expected_xsl_display.clone();
                                    move |_| {
                                        if let Some(ref canonical) = addr_str
                                            && let Some(mut t) = mostro::find_by_order_id(&oid)
                                        {
                                            t.scruple_receive_address = Some(canonical.clone());
                                            mostro::upsert_trade(t);
                                        }
                                        on_share.call(format!(
                                            "Scruple payment request ({SCRUPLE_SYMBOL} {exp_disp} XSL = {expected_grains} grains):\n{uri}"
                                        ));
                                    }
                                },
                                "Share Payment Request in E2E Chat"
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg border border-border hover:bg-accent font-medium disabled:opacity-50",
                                disabled: *checking.read(),
                                onclick: run_manual_check,
                                if *checking.read() { "Checking On-Chain…" } else { "Check On-Chain Now" }
                            }
                        }
                    }
                }
            } else {
                // BUYER VIEW (XSL Sender)
                div { class: "space-y-3 text-xs",
                    if let Some(ref uri) = payment_uri {
                        if let Some(Ok(ref addr)) = parsed_addr {
                            div { class: "flex flex-col sm:flex-row gap-3 items-start p-3 rounded-lg bg-muted/30 border border-border",
                                div { class: "bg-white p-2 rounded-lg border border-border shrink-0",
                                    QrCodeSvg {
                                        value: uri.clone(),
                                        label: Some(format!("ScruplePay QR for {expected_xsl_display} XSL")),
                                        class: Some("w-32 h-32".to_string()),
                                    }
                                }
                                div { class: "space-y-2 min-w-0 flex-1",
                                    p { class: "font-semibold text-foreground",
                                        "Send exactly {SCRUPLE_SYMBOL} {expected_xsl_display} XSL"
                                    }
                                    p { class: "text-[11px] text-muted-foreground tabular-nums",
                                        "Exact grains: {expected_grains} · {addr.network.label()} · {addr.kind.label()}"
                                    }
                                    div { class: "p-2 rounded bg-background border border-border font-mono text-[11px] break-all select-all",
                                        "{addr.bech32m}"
                                    }
                                    div { class: "flex items-center gap-2 flex-wrap",
                                        {
                                            #[cfg(feature = "scruple")]
                                            {
                                                let pay_addr = addr.bech32m.clone();
                                                let oid_pay = props.trade.order_id.clone();
                                                let exp_base_pay = explorer_url.clone();
                                                let exp_disp_pay = expected_xsl_display.clone();
                                                let on_share_pay = props.on_share_in_chat;
                                                let on_sent_pay = props.on_mark_fiat_sent;
                                                let is_active_pay = matches!(props.trade.status, TradeStatus::Active);
                                                let already_paid = props.trade.scruple_txid.is_some();
                                                let payer_decl_ok = !node_cfg
                                                    .as_ref()
                                                    .is_some_and(|c| c.payer_declaration_required == Some(true))
                                                    || props.trade.payer_declared_by_me;
                                                let net_matches = addr.matches_btc_network(&lnd_networks);
                                                let wallet_ready = nostrblue_core::lifecycle::mostro_host_port()
                                                    .is_some_and(|p| p.scruple_is_wallet_ready());
                                                let show_pay_confirm = confirm_pay_target
                                                    .read()
                                                    .as_deref()
                                                    == Some(pay_addr.as_str());
                                                rsx! {
                                                    if wallet_ready && is_active_pay && !already_paid && payer_decl_ok && expected_grains >= 5_000 && net_matches {
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 rounded bg-emerald-600 hover:bg-emerald-700 text-white font-semibold disabled:opacity-50 cursor-pointer",
                                                            disabled: props.busy || *paying_builtin.read(),
                                                            onclick: {
                                                                let target = pay_addr.clone();
                                                                move |_| {
                                                                    confirm_pay_target.set(Some(target.clone()));
                                                                }
                                                            },
                                                            if *paying_builtin.read() {
                                                                "Signing & Sending XSL…"
                                                            } else {
                                                                "Pay Exact XSL from Built-in Scruple Wallet"
                                                            }
                                                        }
                                                    }
                                                    if show_pay_confirm {
                                                        ConfirmModal {
                                                            title: "Confirm On-Chain Scruple (XSL) Payment".to_string(),
                                                            message: format!(
                                                                "You are about to broadcast an irreversible Scruple L1 transaction for {SCRUPLE_SYMBOL} {exp_disp_pay} XSL ({expected_grains} grains) to:\n\n{pay_addr}\n\nVerify this address matches the seller's message before continuing."
                                                            ),
                                                            confirm_text: Some(format!("Send {SCRUPLE_SYMBOL} {exp_disp_pay} XSL")),
                                                            destructive: true,
                                                            on_cancel: move |_| confirm_pay_target.set(None),
                                                            on_confirm: move |_| {
                                                                confirm_pay_target.set(None);
                                                                let target = pay_addr.clone();
                                                                let oid = oid_pay.clone();
                                                                let exp_base = exp_base_pay.clone();
                                                                let exp_disp = exp_disp_pay.clone();
                                                                let stamp = send_guard.bump();
                                                                paying_builtin.set(true);
                                                                check_error.set(None);
                                                                spawn(async move {
                                                                    let send_res = match nostrblue_core::lifecycle::mostro_host_port() {
                                                                        Some(port) => {
                                                                            port.scruple_send_l1(
                                                                                target,
                                                                                expected_grains,
                                                                                None,
                                                                                true,
                                                                            )
                                                                            .await
                                                                        }
                                                                        None => Err("Scruple wallet is not available.".to_string()),
                                                                    };
                                                                    match send_res
                                                                    {
                                                                        Ok(sent_txid) => {
                                                                            // Always persist the broadcast txid on its originating trade
                                                                            // even if the user navigated away while sending (`H18`).
                                                                            if let Some(mut t) = mostro::find_by_order_id(&oid) {
                                                                                t.scruple_txid = Some(sent_txid.clone());
                                                                                mostro::upsert_trade(t);
                                                                            }
                                                                            if !send_guard.is_stale(stamp) {
                                                                                txid_input.set(sent_txid.clone());
                                                                                let link = tx_explorer_url(&exp_base, &sent_txid)
                                                                                    .map(|u| format!("\n{u}"))
                                                                                    .unwrap_or_default();
                                                                                on_share_pay.call(format!(
                                                                                    "Sent {SCRUPLE_SYMBOL} {exp_disp} XSL on Scruple L1.\ntxid:{}{link}",
                                                                                    sent_txid
                                                                                ));
                                                                                if is_active_pay {
                                                                                    on_sent_pay.call(());
                                                                                }
                                                                            }
                                                                        }
                                                                        Err(e) => {
                                                                            if !send_guard.is_stale(stamp) {
                                                                                check_error.set(Some(e));
                                                                            }
                                                                        }
                                                                    }
                                                                    if !send_guard.is_stale(stamp) {
                                                                        paying_builtin.set(false);
                                                                    }
                                                                });
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                            #[cfg(not(feature = "scruple"))]
                                            {
                                                rsx! {}
                                            }
                                        }
                                        CopyButton {
                                            value: addr.bech32m.clone(),
                                            class: "px-2.5 py-1 border border-border rounded text-xs".to_string(),
                                        }
                                        {
                                            #[cfg(feature = "external_payment_uris")]
                                            {
                                                rsx! {
                                                    a {
                                                        href: "{uri}",
                                                        class: "px-2.5 py-1 rounded bg-teal-600 hover:bg-teal-700 text-white font-medium",
                                                        "Open in Scruple Wallet"
                                                    }
                                                }
                                            }
                                            #[cfg(not(feature = "external_payment_uris"))]
                                            {
                                                rsx! {}
                                            }
                                        }
                                        if let Some(exp_addr) = address_explorer_url(&explorer_url, &addr.bech32m) {
                                            a {
                                                href: "{exp_addr}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "text-primary hover:underline",
                                                "Explorer ↗"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "space-y-1.5",
                            p { class: "text-muted-foreground",
                                "Waiting for Seller to share their Scruple Bech32m address in E2E chat, or paste it manually below:"
                            }
                            input {
                                class: "w-full px-3 py-1.5 border border-border rounded-lg bg-background font-mono text-xs",
                                r#type: "text",
                                placeholder: "Seller's xsl1p... or xsl1z... address",
                                value: "{address_input}",
                                oninput: move |e| address_input.set(e.value()),
                            }
                        }
                    }

                    // Broadcast TXID + 1-click Share & Mark XSL Sent
                    div { class: "space-y-1.5 pt-2 border-t border-border/60",
                        label { class: "font-medium text-muted-foreground",
                            "Broadcast Scruple TXID (64-hex)"
                        }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-3 py-1.5 border border-border rounded-lg bg-background font-mono text-xs",
                                r#type: "text",
                                placeholder: "64-character hex Scruple txid...",
                                value: "{txid_input}",
                                oninput: move |e| {
                                    txid_input.set(e.value());
                                    check_error.set(None);
                                },
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 border border-border rounded-lg hover:bg-accent font-medium disabled:opacity-50 shrink-0",
                                disabled: *checking.read(),
                                onclick: run_manual_check,
                                if *checking.read() { "Checking…" } else { "Verify" }
                            }
                        }
                        if matches!(props.trade.status, TradeStatus::Active) {
                            {
                                let valid_tx = validate_scruple_txid(&txid_input.read()).ok();
                                let payer_decl_ok = !node_cfg
                                    .as_ref()
                                    .is_some_and(|c| c.payer_declaration_required == Some(true))
                                    || props.trade.payer_declared_by_me;
                                let oid = props.trade.order_id.clone();
                                let exp_base = explorer_url.clone();
                                let on_share = props.on_share_in_chat;
                                let on_sent = props.on_mark_fiat_sent;
                                let exp_disp = expected_xsl_display.clone();
                                rsx! {
                                    if !payer_decl_ok {
                                        p { class: "text-[11px] text-amber-700 dark:text-amber-300",
                                            "This daemon requires a Payer Declaration before marking XSL sent. Complete the Payer Anti-Triangulation card first."
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full px-3 py-2 rounded-lg bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50",
                                        disabled: props.busy || valid_tx.is_none() || !payer_decl_ok,
                                        onclick: move |_| {
                                            if !payer_decl_ok {
                                                return;
                                            }
                                            let Some(txid) = valid_tx.clone() else { return };
                                            if let Some(mut t) = mostro::find_by_order_id(&oid) {
                                                t.scruple_txid = Some(txid.clone());
                                                mostro::upsert_trade(t);
                                            }
                                            let link = tx_explorer_url(&exp_base, &txid)
                                                .map(|u| format!("\n{u}"))
                                                .unwrap_or_default();
                                            on_share.call(format!(
                                                "Sent {SCRUPLE_SYMBOL} {exp_disp} XSL on Scruple L1.\ntxid:{txid}{link}"
                                            ));
                                            on_sent.call(());
                                        },
                                        "Share TXID in E2E Chat & Mark XSL Sent"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // LIVE ON-CHAIN VERIFICATION STATUS BANNER (both Seller & Buyer)
            if let Some(ref res) = *verification.read() {
                {render_verification_card(res, expected_grains, required_confs, &explorer_url)}
            }
            if let Some(ref err) = *check_error.read() {
                p { class: "text-xs text-destructive", "{err}" }
            }
            if let Some(ts) = *last_checked_at.read() {
                for _ in std::iter::once(()) {
                    LastCheckedAgo {
                        key: "{ts}",
                        electrum_url: electrum_url.clone(),
                        checked_at: ts,
                    }
                }
            }
        }
    }
}

/// Read-only Scruple on-chain cryptographic verifier for Dispute Solvers
/// (`MostroAdminDisputeDetail`) on any `XSL` dispute.
#[component]
pub fn ScrupleSolverVerifier(
    expected_xsl: u64,
    detected_addresses: Vec<String>,
    detected_txids: Vec<String>,
) -> Element {
    let mut addr_input = use_signal(|| detected_addresses.last().cloned().unwrap_or_default());
    let mut txid_input = use_signal(|| detected_txids.last().cloned().unwrap_or_default());
    let mut error = use_signal(|| Option::<String>::None);
    let mut result = use_signal(|| Option::<ScruplePaymentVerification>::None);

    let electrum_url = p2p_settings::effective_scruple_electrum_url();
    let explorer_url = p2p_settings::effective_scruple_explorer_url();
    let required_confs = p2p_settings::scruple_required_confs();
    let expected_grains = xsl_to_grains(expected_xsl).unwrap_or(0);

    // Read-only cancellable Electrum verification probe via Dioxus 0.7 `use_action` (`P3-2`).
    let mut verify_action = use_action(
        move |(e_url, parsed, exp_g, tx_opt): (
            String,
            ScrupleAddress,
            u64,
            Option<String>,
        )| async move {
            let constraints = ScrupleVerifyConstraints {
                expected_addr_version: Some(expected_addr_version(parsed.kind)),
                min_timestamp_secs: None,
                excluded_txids: &[],
                expected_network: Some(expected_network_name(parsed.network)),
            };
            scruple_electrum::verify_xsl_payment_strict(
                &e_url,
                &parsed.bech32m,
                &parsed.addr_hash_hex,
                exp_g,
                tx_opt.as_deref(),
                &constraints,
            )
            .await
            .map_err(dioxus::CapturedError::from_display)
        },
    );
    use_effect(move || {
        let Some(val) = verify_action.value() else {
            return;
        };
        match val {
            Ok(sig) => {
                error.set(None);
                result.set(Some(sig.read().clone()));
            }
            Err(e) => error.set(Some(e.to_string())),
        }
    });

    rsx! {
        div { class: "p-4 bg-card border border-teal-500/40 rounded-2xl space-y-3 text-xs",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                h3 { class: "text-sm font-semibold text-teal-700 dark:text-teal-300 inline-flex items-center gap-1.5",
                    ScrupleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    "Solver Scruple On-Chain Verifier"
                }
                span { class: "font-mono text-muted-foreground",
                    "Expected: {SCRUPLE_SYMBOL} {expected_xsl} XSL ({expected_grains} grains)"
                }
            }
            p { class: "text-muted-foreground",
                "Cryptographically verify exact grains paid, recipient addr_hash, confirmations, and 0-conf DSProof status directly via Scruple Electrum."
            }

            if !detected_addresses.is_empty() || !detected_txids.is_empty() {
                div { class: "flex flex-wrap gap-1.5",
                    for a in detected_addresses.iter() {
                        {
                            let val = a.clone();
                            let short = format!("{}…", &a[..a.len().min(14)]);
                            rsx! {
                                button {
                                    key: "addr-{a}",
                                    r#type: "button",
                                    class: "px-2 py-0.5 rounded bg-muted hover:bg-accent font-mono text-[11px]",
                                    onclick: move |_| addr_input.set(val.clone()),
                                    "Use addr {short}"
                                }
                            }
                        }
                    }
                    for tx in detected_txids.iter() {
                        {
                            let val = tx.clone();
                            let short = format!("{}…", &tx[..tx.len().min(12)]);
                            rsx! {
                                button {
                                    key: "tx-{tx}",
                                    r#type: "button",
                                    class: "px-2 py-0.5 rounded bg-muted hover:bg-accent font-mono text-[11px]",
                                    onclick: move |_| txid_input.set(val.clone()),
                                    "Use txid {short}"
                                }
                            }
                        }
                    }
                }
            }

            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                input {
                    class: "px-3 py-1.5 border border-border rounded-lg bg-background font-mono text-xs",
                    r#type: "text",
                    placeholder: "Seller Scruple address (xsl1p... / xsl1z...)",
                    value: "{addr_input}",
                    oninput: move |e| addr_input.set(e.value()),
                }
                input {
                    class: "px-3 py-1.5 border border-border rounded-lg bg-background font-mono text-xs",
                    r#type: "text",
                    placeholder: "Buyer TXID (optional — auto-discovers by address)",
                    value: "{txid_input}",
                    oninput: move |e| txid_input.set(e.value()),
                }
            }

            button {
                r#type: "button",
                class: "px-3 py-1.5 rounded-lg bg-teal-600 hover:bg-teal-700 text-white font-medium disabled:opacity-50",
                disabled: verify_action.pending() || addr_input.read().trim().is_empty(),
                onclick: move |_| {
                    let parsed = match ScrupleAddress::parse(&addr_input.read()) {
                        Ok(a) => a,
                        Err(e) => {
                            error.set(Some(e));
                            return;
                        }
                    };
                    let raw_tx = txid_input.read().trim().to_string();
                    let tx_opt = if raw_tx.is_empty() {
                        None
                    } else {
                        match validate_scruple_txid(&raw_tx) {
                            Ok(t) => Some(t),
                            Err(e) => {
                                error.set(Some(e));
                                return;
                            }
                        }
                    };
                    if expected_grains == 0 {
                        error.set(Some("Expected XSL amount must be greater than 0.".to_string()));
                        return;
                    }
                    error.set(None);
                    verify_action.call((electrum_url.clone(), parsed, expected_grains, tx_opt));
                },
                if verify_action.pending() { "Verifying on Scruple L1…" } else { "Verify On-Chain Payment" }
            }

            if let Some(ref err) = *error.read() {
                p { class: "text-destructive", "{err}" }
            }
            if let Some(ref v) = *result.read() {
                {render_verification_card(v, expected_grains, required_confs, &explorer_url)}
            }
        }
    }
}

fn verification_to_guard(v: &ScruplePaymentVerification, required: u32) -> ScrupleReleaseGuard {
    match v {
        ScruplePaymentVerification::DoubleSpendDetected { txid, .. } => {
            ScrupleReleaseGuard::DoubleSpend { txid: txid.clone() }
        }
        ScruplePaymentVerification::Confirmed {
            txid,
            confirmations,
            ..
        } => {
            if *confirmations >= required {
                ScrupleReleaseGuard::Verified {
                    txid: txid.clone(),
                    confirmations: *confirmations,
                }
            } else {
                ScrupleReleaseGuard::InsufficientConfirmations {
                    txid: txid.clone(),
                    confirmations: *confirmations,
                    required,
                }
            }
        }
        ScruplePaymentVerification::Unconfirmed { txid, .. } => {
            ScrupleReleaseGuard::InsufficientConfirmations {
                txid: txid.clone(),
                confirmations: 0,
                required,
            }
        }
        ScruplePaymentVerification::Underpaid {
            received_grains,
            expected_grains,
            ..
        } => ScrupleReleaseGuard::InvalidPayment {
            reason: format!(
                "Underpaid: received {} XSL ({received_grains} grains), expected {} XSL ({expected_grains} grains)",
                format_grains_as_xsl(*received_grains),
                format_grains_as_xsl(*expected_grains),
            ),
        },
        ScruplePaymentVerification::WrongAddress { txid } => ScrupleReleaseGuard::InvalidPayment {
            reason: format!(
                "Transaction {}… does not pay your Scruple receive address",
                &txid[..txid.len().min(12)]
            ),
        },
        ScruplePaymentVerification::StaleOrReplayed { txid, reason } => {
            ScrupleReleaseGuard::InvalidPayment {
                reason: format!(
                    "Transaction {}… rejected: {reason}",
                    &txid[..txid.len().min(12)]
                ),
            }
        }
        ScruplePaymentVerification::NotFound => ScrupleReleaseGuard::Unverified,
    }
}

fn render_verification_card(
    v: &ScruplePaymentVerification,
    expected_grains: u64,
    required_confs: u32,
    explorer_url: &str,
) -> Element {
    match v {
        ScruplePaymentVerification::DoubleSpendDetected {
            txid,
            received_grains,
        } => {
            let link = tx_explorer_url(explorer_url, txid);
            let rec_xsl = format_grains_as_xsl(*received_grains);
            rsx! {
                div { class: "p-3.5 rounded-xl border-2 border-destructive bg-destructive/15 text-destructive space-y-1.5 text-xs",
                    p { class: "font-bold text-sm inline-flex items-center gap-1.5",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "DOUBLE-SPEND DETECTED — DO NOT RELEASE BTC!"
                    }
                    p {
                        "Scruple Electrum flagged a 0-conf DSProof conflict on tx {txid} ({rec_xsl} XSL). Wait for deep block confirmation or open a dispute immediately."
                    }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium", "Inspect TX on Scruple Explorer ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::Confirmed {
            txid,
            received_grains,
            confirmations,
            block_height,
            ..
        } => {
            let met = *confirmations >= required_confs;
            let link = tx_explorer_url(explorer_url, txid);
            let cls = if met {
                "p-3 rounded-lg border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 space-y-1.5 text-xs"
            } else {
                "p-3 rounded-lg border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 space-y-1.5 text-xs"
            };
            let pct = ((*confirmations).min(required_confs) * 100) / required_confs.max(1);
            let height_text = block_height.map(|h| format!(" · block #{h}")).unwrap_or_default();
            let rec_xsl = format_grains_as_xsl(*received_grains);
            rsx! {
                div { class: "{cls}",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        span { class: "font-semibold",
                            if met {
                                "✓ Confirmed ({confirmations}/{required_confs} confs){height_text}"
                            } else {
                                "Confirming ({confirmations}/{required_confs} confs){height_text}"
                            }
                        }
                        span { class: "font-mono tabular-nums",
                            "{SCRUPLE_SYMBOL} {rec_xsl} XSL ({received_grains} grains)"
                        }
                    }
                    div { class: "w-full h-1.5 rounded-full bg-background/60 overflow-hidden",
                        div {
                            class: if met { "h-full bg-emerald-500" } else { "h-full bg-amber-500" },
                            style: "width: {pct}%",
                        }
                    }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium inline-block", "View TX on Scruple Explorer ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::Unconfirmed {
            txid,
            received_grains,
        } => {
            let link = tx_explorer_url(explorer_url, txid);
            let rec_xsl = format_grains_as_xsl(*received_grains);
            let est_mins = u64::from(required_confs) * 5;
            rsx! {
                div { class: "p-3 rounded-lg border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 space-y-1 text-xs",
                    p { class: "font-semibold",
                        "Seen in Mempool (0/{required_confs} confs) · {SCRUPLE_SYMBOL} {rec_xsl} XSL"
                    }
                    p { "No double-spend detected. Waiting for {required_confs} block(s) (~{est_mins} min)." }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium inline-block", "View Mempool TX ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::Underpaid {
            txid,
            received_grains,
            expected_grains: exp,
            confirmations,
        } => {
            let link = tx_explorer_url(explorer_url, txid);
            let rec_xsl = format_grains_as_xsl(*received_grains);
            let exp_xsl = format_grains_as_xsl(*exp);
            rsx! {
                div { class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive space-y-1 text-xs",
                    p { class: "font-semibold",
                        "Underpaid ({confirmations} confs): received {SCRUPLE_SYMBOL} {rec_xsl} XSL, expected {SCRUPLE_SYMBOL} {exp_xsl} XSL"
                    }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium inline-block", "Inspect TX ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::WrongAddress { txid } => {
            let link = tx_explorer_url(explorer_url, txid);
            rsx! {
                div { class: "p-3 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive space-y-1 text-xs",
                    p { class: "font-semibold",
                        "Address Mismatch — this transaction has no output paying the expected Scruple address."
                    }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium inline-block", "Inspect TX ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::StaleOrReplayed { txid, reason } => {
            let link = tx_explorer_url(explorer_url, txid);
            rsx! {
                div { class: "p-3 rounded-xl border-2 border-destructive/50 bg-destructive/15 text-destructive space-y-1 text-xs",
                    p { class: "font-bold inline-flex items-center gap-1.5",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "Stale or Replayed Transaction Rejected"
                    }
                    p { "{reason}" }
                    if let Some(url) = link {
                        a { href: "{url}", target: "_blank", rel: "noopener noreferrer", class: "underline font-medium inline-block", "Inspect TX ↗" }
                    }
                }
            }
        }
        ScruplePaymentVerification::NotFound => {
            let exp_xsl = format_grains_as_xsl(expected_grains);
            rsx! {
                div { class: "p-2.5 rounded-lg border border-border bg-muted/40 text-muted-foreground text-xs",
                    "No matching payment of {SCRUPLE_SYMBOL} {exp_xsl} XSL observed on-chain or in mempool yet."
                }
            }
        }
    }
}
