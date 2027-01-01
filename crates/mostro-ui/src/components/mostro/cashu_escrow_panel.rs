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
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{ConfirmModal, CopyButton};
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

/// Filter peer-shared Cashu escrow bundles strictly offline so bogus,
/// wrong-mint, non-`sat`, wrong-amount, or invalid NUT-11 2-of-3 P2PK
/// counterparty chat messages are never trusted or allowed to shadow a valid
/// trade bundle (`P0-17`, `P1-21`).
fn filter_valid_peer_bundles(
    bundles: Vec<CashuPeerEscrowBundle>,
    expected_spec: Option<&nostrblue_core::lifecycle::MostroCashuEscrowSpec>,
) -> Vec<CashuPeerEscrowBundle> {
    let Some(spec) = expected_spec else {
        return Vec::new();
    };
    bundles
        .into_iter()
        .filter(|b| cashu_escrow::validate_escrow_sweep_token_offline(&b.token, spec).is_ok())
        .collect()
}

/// Pure Track C buyer refund eligibility gate: buyer may co-sign a cooperative
/// cancel refund strictly AFTER cooperative cancel completes
/// (`TradeStatus::CooperativelyCanceled`), NEVER during `CancelPending`.
fn buyer_can_sign_track_c_refund(
    is_buyer: bool,
    status: TradeStatus,
    has_valid_bundle: bool,
) -> bool {
    is_buyer && matches!(status, TradeStatus::CooperativelyCanceled) && has_valid_bundle
}

/// Select the escrow token candidate for sweeping with strict `local_token`
/// priority (`local_token` > validated peer bundle > manual paste) so a
/// counterparty chat message can NEVER shadow the seller's locked token (`P1-21`).
fn select_sweep_token_candidate(
    local_token: Option<&str>,
    validated_peer_token: Option<&str>,
    manual_input: &str,
) -> Option<String> {
    local_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            validated_peer_token
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            let manual = manual_input.trim();
            if manual.is_empty() {
                None
            } else {
                Some(manual.to_string())
            }
        })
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

/// Isolated ticking leaf for Track D NUT-11 locktime countdown (`H7`).
#[component]
fn LocktimeCountdownBadge(
    locktime_deadline: i64,
    locktime_days: u64,
    from_token: bool,
    on_unlocked: EventHandler<()>,
) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    let mut notified = use_signal(|| false);

    use_future(move || async move {
        loop {
            let cur = crate::platform::timestamp::now_secs() as i64;
            now_secs.set(cur);
            if cur >= locktime_deadline {
                if !*notified.peek() {
                    notified.set(true);
                    on_unlocked.call(());
                }
                break;
            }
            let sleep_secs = if locktime_deadline - cur <= 300 { 5 } else { 30 };
            crate::platform::timer::sleep(Duration::from_secs(sleep_secs)).await;
        }
    });

    let remaining = locktime_deadline - *now_secs.read();
    let label_suffix = if from_token {
        "NUT-11 token locktime".to_string()
    } else {
        format!("estimated {locktime_days}d locktime")
    };

    rsx! {
        div { class: "p-2.5 rounded-xl bg-muted/35 border border-border/70 flex items-center gap-2 text-[11px] text-muted-foreground tabular-nums",
            ClockIcon { class: "w-3.5 h-3.5 shrink-0 text-purple-500".to_string() }
            if remaining > 0 {
                span {
                    "Track D solo recovery ({label_suffix}): unlocks in "
                    strong { class: "text-foreground", "{format_locktime_remaining(remaining)}" }
                }
            } else {
                span { class: "text-emerald-700 dark:text-emerald-300 font-medium",
                    "Track D seller refund locktime reached — solo recovery sweep is now unlocked."
                }
            }
        }
    }
}

#[component]
pub fn CashuEscrowPanel(props: CashuEscrowPanelProps) -> Element {
    let mut locking = use_signal(|| false);
    let mut sweeping = use_signal(|| false);
    let mut sharing_sig = use_signal(|| false);
    let mut confirm_release_sig_open = use_signal(|| false);
    let mut confirm_refund_sig_open = use_signal(|| false);
    let mut locktime_unlocked_live = use_signal(|| false);
    let mut manual_open = use_signal(|| false);
    let mut manual_token = use_signal(String::new);
    let mut status_error = use_signal(|| Option::<String>::None);
    let mut status_ok = use_signal(|| Option::<String>::None);
    let mut sweep_token_input = use_signal(String::new);
    // Hoist toast handle into component render scope — never call `consume_toast()`
    // inside `async move` / detached tasks.
    let toast = consume_toast();
    let any_confirm_open = *confirm_release_sig_open.read() || *confirm_refund_sig_open.read();
    use_mostro_back_dismiss(
        any_confirm_open,
        use_callback(move |()| {
            confirm_release_sig_open.set(false);
            confirm_refund_sig_open.set(false);
        }),
    );
    {
        let oid = props.trade.order_id.clone();
        let mut last_order_id = use_signal(|| props.trade.order_id.clone());
        use_effect(use_reactive!(|oid| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                locking.set(false);
                sweeping.set(false);
                sharing_sig.set(false);
                confirm_release_sig_open.set(false);
                confirm_refund_sig_open.set(false);
                locktime_unlocked_live.set(false);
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
    let resolved_daemon = mostro::resolve_daemon_for_trade(&props.trade).ok();
    let node_cfg = resolved_daemon
        .as_ref()
        .map(|r| r.config.clone())
        .or_else(|| MOSTRO_NODE_CONFIG.read().clone());
    if !cashu_escrow::is_cashu_trade(&props.trade, node_cfg.as_ref()) {
        return rsx! {};
    }
    let node_pk_hex = resolved_daemon
        .as_ref()
        .map(|r| r.pubkey.to_hex())
        .or_else(|| {
            node_cfg
                .as_ref()
                .and_then(|c| crate::stores::mostro::helpers::parse_node_pubkey(&c.pubkey).ok())
                .map(|pk| pk.to_hex())
        });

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

    // Detect counterparty-shared 2-of-3 Cashu release/refund bundles from NIP-44
    // trade chat (`!m.is_me` ONLY — never treat our own echoed message as a
    // counterparty signature!), validating offline against the trade's full
    // NUT-11 2-of-3 P2PK structure (`{P_B, P_S, P_M}`, `n_sigs == 2`, `SIG_INPUTS`,
    // `refund == [P_S]`, `locktime > 0`, explicit `Sat`, canonical mint, exact
    // sats, zero duplicate secrets) BEFORE trusting (`P0-17`, `P1-21`).
    let our_trade_pk_hex = mostro::try_get()
        .and_then(|k| {
            k.require_ephemeral_trade_key(
                props.trade.trade_index,
                props.trade.my_trade_pubkey.as_deref(),
            )
            .ok()
        })
        .map(|tk| tk.public_key().to_hex());
    let escrow_spec = our_trade_pk_hex
        .as_deref()
        .zip(node_pk_hex.as_deref())
        .and_then(|(our_pk, node_pk)| {
            cashu_escrow::build_escrow_spec_for_trade(
                &props.trade,
                our_pk,
                node_pk,
                (!mint_url.trim().is_empty()).then_some(mint_url.as_str()),
            )
            .ok()
        });
    let raw_peer_bundles: Vec<CashuPeerEscrowBundle> = props
        .peer_messages
        .iter()
        .rev()
        .filter(|m| !m.is_me)
        .filter_map(|m| extract_peer_escrow_bundle(&m.content))
        .collect();
    let peer_bundles = filter_valid_peer_bundles(raw_peer_bundles, escrow_spec.as_ref());
    let detected_signed_bundle: Option<CashuPeerEscrowBundle> = peer_bundles
        .iter()
        .find(|b| !b.signatures.is_empty())
        .cloned();
    let detected_bundle: Option<CashuPeerEscrowBundle> =
        detected_signed_bundle.clone().or_else(|| peer_bundles.first().cloned());
    let cashu_experimental = node_cfg
        .as_ref()
        .is_some_and(|c| c.is_cashu_experimental());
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

    // Track D seller solo-recovery locktime deadline: parse the actual NUT-11
    // `locktime` tag from the locked token when available, falling back to
    // `created_at + locktime_days * 86_400` (`H7`).
    let locktime_days = node_cfg
        .as_ref()
        .and_then(|c| c.cashu_escrow_locktime_days)
        .unwrap_or(15);
    let parsed_token_locktime = local_token
        .as_deref()
        .or_else(|| detected_bundle.as_ref().map(|b| b.token.as_str()))
        .and_then(cashu_escrow::extract_token_locktime);
    let locktime_from_token = parsed_token_locktime.is_some();
    let locktime_deadline = parsed_token_locktime.unwrap_or_else(|| {
        props
            .trade
            .created_at
            .saturating_add((locktime_days as i64).saturating_mul(86_400))
    });
    let locktime_unlocked = *locktime_unlocked_live.read()
        || (crate::platform::timestamp::now_secs() as i64) >= locktime_deadline;

    // Determine effective token + external signatures available for sweeping:
    // strictly prioritize `local_token` over peer chat bundles so a losing
    // counterparty can never shadow the seller's real locked token (`P1-21`).
    let sweep_token_candidate = select_sweep_token_candidate(
        local_token.as_deref(),
        detected_bundle.as_ref().map(|b| b.token.as_str()),
        sweep_token_input.read().as_str(),
    );
    let mut external_sigs = pm_sigs.clone();
    if let Some(ref bundle) = detected_signed_bundle {
        for sig in &bundle.signatures {
            if !external_sigs.iter().any(|e| e.secret == sig.secret && e.signature == sig.signature) {
                external_sigs.push(sig.clone());
            }
        }
    }

    let seller_needs_lock = is_seller && props.trade.status == TradeStatus::WaitingSellerToPay;
    // Track B: restrict release signature strictly to `FiatSent | Settled` (NEVER `Active`
    // before buyer marks fiat sent!) and gate behind an irreversible ConfirmModal (`H7`).
    let seller_can_sign_release = is_seller
        && local_token.is_some()
        && matches!(
            props.trade.status,
            TradeStatus::FiatSent | TradeStatus::Settled
        );
    // Track C: allow seller in cooperative cancel to share the UNSIGNED escrowed token
    // over E2E chat so buyer receives `detected_bundle` and can co-sign the refund (`H7`).
    let seller_can_share_unsigned_refund = is_seller
        && local_token.is_some()
        && matches!(
            props.trade.status,
            TradeStatus::CancelPending | TradeStatus::CooperativelyCanceled
        );
    // Track C: per Mostro Cashu Track C, buyer MUST ONLY co-sign the cooperative
    // refund AFTER cooperative cancel completes (`TradeStatus::CooperativelyCanceled`),
    // NEVER during `CancelPending` (`P0-17`).
    let buyer_in_coop_cancel =
        is_buyer && matches!(props.trade.status, TradeStatus::CooperativelyCanceled);
    let buyer_can_sign_refund =
        buyer_can_sign_track_c_refund(is_buyer, props.trade.status, detected_bundle.is_some());
    // Track D solo sweep is ONLY unlocked once `now >= locktime` (or external counter-sigs arrived) (`H7`).
    let seller_solo_recovery_eligible = is_seller
        && local_token.is_some()
        && locktime_unlocked
        && matches!(
            props.trade.status,
            TradeStatus::Canceled
                | TradeStatus::CooperativelyCanceled
                | TradeStatus::CanceledByAdmin
                | TradeStatus::Expired
                | TradeStatus::Dispute
        );
    let can_sweep = !external_sigs.is_empty() || seller_solo_recovery_eligible;
    let cashu_dispute_awaiting_pm =
        props.trade.status == TradeStatus::Dispute && external_sigs.is_empty();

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

            if cashu_experimental {
                div {
                    role: "alert",
                    class: "p-3 rounded-xl border border-amber-500/40 bg-amber-500/10 text-xs text-amber-800 dark:text-amber-300 flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span {
                        "Experimental Cashu Escrow (mostrod < 0.21.0): this daemon version does not process post-lock Lightning actions (FiatSent / Release / Cancel / Dispute) for Cashu orders. Settlement and recovery rely on client-side 2-of-3 P2PK signatures in E2E chat or seller locktime recovery."
                    }
                }
            }

            // Track A: Seller locks 2-of-3 Cashu escrow token
            if seller_needs_lock {
                div { class: "space-y-2.5 text-xs",
                    p { class: "text-muted-foreground",
                        "Lock exactly {order_sats_fmt} sats into a non-custodial 2-of-3 P2PK Cashu escrow token on this mint. Mostro verifies the exact amount, DLEQ proof, and unspent state before advancing the trade to Active. Fee-charging mints require a small extra balance (typically 1–5 sats) in your wallet to cover the mint swap fee."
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
                        "Once you have verified receipt of fiat payment, send your 2-of-3 Cashu release signature directly to the buyer in E2E chat (Mostro never sees it)."
                    }
                    if has_cashu_wallet {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white font-medium disabled:opacity-50 cursor-pointer",
                            disabled: *sharing_sig.read(),
                            onclick: move |_| confirm_release_sig_open.set(true),
                            "Sign & Send Release Signature in E2E Chat"
                        }
                    } else {
                        p { class: "text-[11px] text-amber-700 dark:text-amber-300",
                            "Built-in Cashu wallet is disabled in this build. Sign your 2-of-3 P2PK escrow token in an external Cashu wallet and share the signed bundle in E2E trade chat."
                        }
                    }
                }
            }

            if *confirm_release_sig_open.read() {
                {
                    let tok = local_token.clone().unwrap_or_default();
                    let m = mint_url.clone();
                    let trade_for_release = props.trade.clone();
                    let node_pk_for_release = node_pk_hex.clone();
                    let on_share = props.on_share_in_chat;
                    rsx! {
                        ConfirmModal {
                            title: "Send Irreversible Cashu Release Signature?".to_string(),
                            message: format!(
                                "Sending your 2-of-3 Cashu release signature in E2E chat irreversibly allows the buyer to sweep {order_sats_fmt} sats immediately at the mint. Only proceed after you have verified receipt of fiat payment."
                            ),
                            confirm_text: Some("Send Release Signature".to_string()),
                            destructive: true,
                            on_confirm: move |_| {
                                confirm_release_sig_open.set(false);
                                sharing_sig.set(true);
                                status_error.set(None);
                                let Some(keys) = mostro::try_get() else {
                                    status_error.set(Some("Mostro keys not initialized.".to_string()));
                                    sharing_sig.set(false);
                                    return;
                                };
                                let Some(ref node_pk) = node_pk_for_release else {
                                    status_error.set(Some("Hosting Mostro daemon pubkey not available.".to_string()));
                                    sharing_sig.set(false);
                                    return;
                                };
                                match keys.require_ephemeral_trade_key(
                                    trade_for_release.trade_index,
                                    trade_for_release.my_trade_pubkey.as_deref(),
                                ) {
                                    Ok(tk) => {
                                        let fallback_mint = (!m.trim().is_empty()).then_some(m.as_str());
                                        match cashu_escrow::build_escrow_spec_for_trade(
                                            &trade_for_release,
                                            &tk.public_key().to_hex(),
                                            node_pk,
                                            fallback_mint,
                                        ) {
                                            Ok(spec) => match cashu_escrow::sign_escrow_token_for_peer(
                                                &tok,
                                                &tk,
                                                if m.is_empty() { None } else { Some(m.clone()) },
                                                &spec,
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
                                            Err(e) => status_error.set(Some(e)),
                                        }
                                    }
                                    Err(e) => status_error.set(Some(format!("Key error: {e}"))),
                                }
                                sharing_sig.set(false);
                            },
                            on_cancel: move |_| confirm_release_sig_open.set(false),
                        }
                    }
                }
            }

            // Track C (Seller side): share unsigned escrow token so Buyer can co-sign cooperative refund (`H7`)
            if seller_can_share_unsigned_refund {
                {
                    let tok = local_token.clone().unwrap_or_default();
                    let m = mint_url.clone();
                    let on_share = props.on_share_in_chat;
                    rsx! {
                        div { class: "p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2 text-xs",
                            p { class: "font-medium text-amber-800 dark:text-amber-300",
                                "Track C — Cooperative Cancel Refund"
                            }
                            p { class: "text-muted-foreground",
                                "Share the unsigned 2-of-3 escrow token with the buyer in E2E chat so they can co-sign an immediate refund to your wallet (cannot be swept by the buyer without your signature)."
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-medium cursor-pointer",
                                onclick: move |_| {
                                    let unsigned_bundle = CashuPeerEscrowBundle {
                                        token: tok.clone(),
                                        mint_url: if m.is_empty() { None } else { Some(m.clone()) },
                                        signatures: Vec::new(),
                                    };
                                    match format_peer_escrow_bundle(&unsigned_bundle) {
                                        Ok(msg) => {
                                            on_share.call(msg);
                                            status_ok.set(Some(
                                                "Shared unsigned escrow token in E2E chat. Waiting for buyer's refund signature…".to_string(),
                                            ));
                                        }
                                        Err(e) => status_error.set(Some(e)),
                                    }
                                },
                                "Share Unsigned Escrow Token for Buyer Refund Signature"
                            }
                        }
                    }
                }
            }

            // Track C (Buyer side): sign cooperative-cancel refund signature for Seller
            // strictly in `CooperativelyCanceled` and gated behind a destructive `ConfirmModal` (`P0-17`).
            if buyer_can_sign_refund && has_cashu_wallet {
                div { class: "p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2 text-xs",
                    p { class: "font-medium text-amber-800 dark:text-amber-300",
                        "Track C — Cooperative Cancel Refund Signature"
                    }
                    if props.trade.fiat_was_sent {
                        p { class: "text-destructive font-medium",
                            "Warning: Fiat was previously marked sent on this trade. Only co-sign this refund if your fiat transfer bounced or was fully returned by the seller."
                        }
                    } else {
                        p { class: "text-muted-foreground",
                            "Both parties cooperatively canceled this trade. Co-signing lets the seller sweep the 2-of-3 Cashu escrow back immediately without waiting for the locktime."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-medium disabled:opacity-50 cursor-pointer",
                        disabled: *sharing_sig.read() || props.busy,
                        onclick: move |_| confirm_refund_sig_open.set(true),
                        "Sign & Send Refund Signature to Seller"
                    }
                }
            } else if buyer_in_coop_cancel && detected_bundle.is_none() {
                div { class: "p-2.5 rounded-xl bg-muted/40 border border-border text-xs text-muted-foreground",
                    "To co-sign a cooperative refund, ask the seller to click \"Share Unsigned Escrow Token\" in their Cashu Escrow panel."
                }
            }

            if *confirm_refund_sig_open.read() && buyer_can_sign_refund && has_cashu_wallet {
                if let Some(ref bundle) = detected_bundle {
                    {
                        let tok = bundle.token.clone();
                        let m = bundle.mint_url.clone();
                        let mint_fallback = mint_url.clone();
                        let trade_for_refund = props.trade.clone();
                        let node_pk_for_refund = node_pk_hex.clone();
                        let on_share = props.on_share_in_chat;
                        let fiat_sent = props.trade.fiat_was_sent;
                        rsx! {
                            ConfirmModal {
                                title: if fiat_sent {
                                    "WARNING: Sign Cashu Refund After Fiat Sent?".to_string()
                                } else {
                                    "Send Irreversible Cashu Refund Signature?".to_string()
                                },
                                message: if fiat_sent {
                                    format!(
                                        "DANGER: Fiat was already marked as sent on this trade. Sending your 2-of-3 Cashu refund signature in E2E chat irreversibly returns {order_sats_fmt} sats to the seller immediately and CANNOT reverse your fiat payment. Only proceed if you confirmed a full fiat refund or your transfer bounced."
                                    )
                                } else {
                                    format!(
                                        "This trade is cooperatively canceled. Sending your 2-of-3 Cashu refund signature in E2E chat irreversibly allows the seller to sweep {order_sats_fmt} sats back immediately at the mint."
                                    )
                                },
                                confirm_text: Some(if fiat_sent {
                                    "I Understand — Send Refund Signature".to_string()
                                } else {
                                    "Send Refund Signature".to_string()
                                }),
                                cancel_text: Some("Cancel".to_string()),
                                destructive: true,
                                on_confirm: move |_| {
                                    confirm_refund_sig_open.set(false);
                                    if trade_for_refund.status != TradeStatus::CooperativelyCanceled {
                                        status_error.set(Some(
                                            "Refusing Track C refund signature: trade must be in CooperativelyCanceled status."
                                                .to_string(),
                                        ));
                                        return;
                                    }
                                    sharing_sig.set(true);
                                    status_error.set(None);
                                    let Some(keys) = mostro::try_get() else {
                                        status_error.set(Some("Mostro keys not initialized.".to_string()));
                                        sharing_sig.set(false);
                                        return;
                                    };
                                    let Some(ref node_pk) = node_pk_for_refund else {
                                        status_error.set(Some("Hosting Mostro daemon pubkey not available.".to_string()));
                                        sharing_sig.set(false);
                                        return;
                                    };
                                    match keys.require_ephemeral_trade_key(
                                        trade_for_refund.trade_index,
                                        trade_for_refund.my_trade_pubkey.as_deref(),
                                    ) {
                                        Ok(tk) => {
                                            let fb = (!mint_fallback.trim().is_empty())
                                                .then_some(mint_fallback.as_str());
                                            match cashu_escrow::build_escrow_spec_for_trade(
                                                &trade_for_refund,
                                                &tk.public_key().to_hex(),
                                                node_pk,
                                                fb,
                                            ) {
                                                Ok(spec) => match cashu_escrow::sign_escrow_token_for_peer(
                                                    &tok,
                                                    &tk,
                                                    m.clone(),
                                                    &spec,
                                                ) {
                                                    Ok(refund_bundle) => match format_peer_escrow_bundle(&refund_bundle) {
                                                        Ok(msg) => {
                                                            on_share.call(msg);
                                                            status_ok.set(Some(
                                                                "Sent cooperative-cancel refund signature in E2E chat."
                                                                    .to_string(),
                                                            ));
                                                        }
                                                        Err(e) => status_error.set(Some(e)),
                                                    },
                                                    Err(e) => status_error.set(Some(e)),
                                                },
                                                Err(e) => status_error.set(Some(e)),
                                            }
                                        }
                                        Err(e) => status_error.set(Some(format!("Key error: {e}"))),
                                    }
                                    sharing_sig.set(false);
                                },
                                on_cancel: move |_| confirm_refund_sig_open.set(false),
                            }
                        }
                    }
                }
            }

            if cashu_dispute_awaiting_pm {
                div { class: "p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs text-amber-800 dark:text-amber-300",
                    if is_seller {
                        "Dispute open: awaiting Mostro daemon P_M dispute counter-signatures (if supported by this daemon). Seller solo recovery also unlocks automatically once the NUT-11 locktime below expires."
                    } else {
                        "Dispute open: awaiting Mostro daemon P_M dispute counter-signatures or a seller release signature to sweep the 2-of-3 Cashu escrow."
                    }
                }
            }

            // Track D Locktime countdown badge (ticks live in isolated leaf component, keyed on deadline, `M15`)
            if is_seller && local_token.is_some() && props.trade.status != TradeStatus::Success {
                for _ in std::iter::once(()) {
                    LocktimeCountdownBadge {
                        key: "{locktime_deadline}-{locktime_from_token}",
                        locktime_deadline,
                        locktime_days,
                        from_token: locktime_from_token,
                        on_unlocked: move |_| locktime_unlocked_live.set(true),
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
                                let trade_for_sweep = props.trade.clone();
                                let node_pk_for_sweep = node_pk_hex.clone();
                                let toast_api = toast;
                                move |_| {
                                    let Some(tok) = tok_opt.clone() else { return };
                                    let Some(keys) = mostro::try_get() else {
                                        status_error.set(Some("Mostro keys not initialized.".to_string()));
                                        return;
                                    };
                                    let Some(ref node_pk) = node_pk_for_sweep else {
                                        status_error.set(Some("Hosting Mostro daemon pubkey not available.".to_string()));
                                        return;
                                    };
                                    let tk = match keys.require_ephemeral_trade_key(
                                        trade_for_sweep.trade_index,
                                        trade_for_sweep.my_trade_pubkey.as_deref(),
                                    ) {
                                        Ok(k) => k,
                                        Err(e) => {
                                            status_error.set(Some(format!("Key error: {e}")));
                                            return;
                                        }
                                    };
                                    let fallback_mint = (!m.trim().is_empty()).then_some(m.as_str());
                                    let spec = match cashu_escrow::build_escrow_spec_for_trade(
                                        &trade_for_sweep,
                                        &tk.public_key().to_hex(),
                                        node_pk,
                                        fallback_mint,
                                    ) {
                                        Ok(s) => s,
                                        Err(e) => {
                                            status_error.set(Some(e));
                                            return;
                                        }
                                    };
                                    let sigs = sigs.clone();
                                    sweeping.set(true);
                                    status_error.set(None);
                                    status_ok.set(None);
                                    let session_gen = crate::stores::auth_store::session_generation();
                                    crate::platform::spawn::spawn_forever_catch_unwind("mostro_cashu_sweep_escrow", async move {
                                        let outcome = cashu_escrow::sweep_escrow_token_to_wallet(
                                            &tok,
                                            &sigs,
                                            &tk,
                                            &spec,
                                        )
                                        .await;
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
                            let parsed_sigs: Vec<serde_json::Value> = props
                                .trade
                                .cashu_pm_signatures
                                .iter()
                                .map(|s| {
                                    serde_json::from_str::<serde_json::Value>(s)
                                        .unwrap_or_else(|_| serde_json::Value::String(s.clone()))
                                })
                                .collect();
                            let sig_json =
                                serde_json::to_string(&parsed_sigs).unwrap_or_default();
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

#[cfg(test)]
mod tests {
    use super::{
        buyer_can_sign_track_c_refund, filter_valid_peer_bundles, select_sweep_token_candidate,
    };
    use crate::stores::mostro::cashu_escrow::CashuPeerEscrowBundle;
    use crate::stores::mostro::trade_store::TradeStatus;

    fn mk_token(mint: &str, unit: Option<&str>, amount: u64, secret: String) -> String {
        use base64::Engine;
        let mut body = serde_json::json!({
            "token": [{
                "mint": mint,
                "proofs": [{
                    "id": "009a1f293253e41e",
                    "amount": amount,
                    "secret": secret,
                    "C": format!("02{}", "11".repeat(32))
                }]
            }]
        });
        if let Some(u) = unit {
            body["unit"] = serde_json::Value::String(u.to_string());
        }
        format!(
            "cashuA{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&body).unwrap())
        )
    }

    #[test]
    fn sweep_candidate_prioritizes_local_token_and_filters_invalid_peer_bundles() {
        let buyer = nostr::key::Keys::generate().public_key().to_hex();
        let seller = nostr::key::Keys::generate().public_key().to_hex();
        let node = nostr::key::Keys::generate().public_key().to_hex();
        let p_b = format!("02{buyer}");
        let p_s = format!("02{seller}");
        let p_m = format!("02{node}");
        let valid_secret = serde_json::json!([
            "P2PK",
            {
                "nonce": "panel-n1",
                "data": p_b,
                "tags": [
                    ["pubkeys", p_s, p_m],
                    ["n_sigs", "2"],
                    ["locktime", "1800003600"],
                    ["refund", p_s],
                    ["sigflag", "SIG_INPUTS"]
                ]
            }
        ])
        .to_string();

        let spec = nostrblue_core::lifecycle::MostroCashuEscrowSpec {
            buyer_pk: buyer.clone(),
            seller_pk: seller,
            node_pk: node,
            canonical_mint_url: Some("https://mint.example.com".to_string()),
            expected_sats: Some(5_000),
            min_locktime_secs: None,
        };

        let good_tok = mk_token(
            "https://MINT.example.com/",
            Some("sat"),
            5_000,
            valid_secret.clone(),
        );
        let wrong_mint = mk_token(
            "https://evil.example.com",
            Some("sat"),
            5_000,
            valid_secret.clone(),
        );
        let wrong_unit = mk_token(
            "https://mint.example.com",
            Some("msat"),
            5_000,
            valid_secret.clone(),
        );
        let no_unit = mk_token("https://mint.example.com", None, 5_000, valid_secret.clone());
        let wrong_amt = mk_token("https://mint.example.com", Some("sat"), 4_999, valid_secret);
        let plain_oracle = mk_token(
            "https://mint.example.com",
            Some("sat"),
            5_000,
            format!("[0,\"{buyer}\",1700000000,1,[],\"forged-event\"]"),
        );

        let filtered = filter_valid_peer_bundles(
            vec![
                CashuPeerEscrowBundle {
                    token: wrong_mint,
                    mint_url: None,
                    signatures: vec![],
                },
                CashuPeerEscrowBundle {
                    token: wrong_unit,
                    mint_url: None,
                    signatures: vec![],
                },
                CashuPeerEscrowBundle {
                    token: no_unit,
                    mint_url: None,
                    signatures: vec![],
                },
                CashuPeerEscrowBundle {
                    token: wrong_amt,
                    mint_url: None,
                    signatures: vec![],
                },
                CashuPeerEscrowBundle {
                    token: plain_oracle,
                    mint_url: None,
                    signatures: vec![],
                },
                CashuPeerEscrowBundle {
                    token: good_tok.clone(),
                    mint_url: None,
                    signatures: vec![],
                },
            ],
            Some(&spec),
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].token, good_tok);
        // Without a resolved escrow spec, peer bundles fail closed.
        assert!(filter_valid_peer_bundles(filtered.clone(), None).is_empty());

        // Track C buyer refund signing is strictly forbidden during CancelPending.
        assert!(!buyer_can_sign_track_c_refund(
            true,
            TradeStatus::CancelPending,
            true
        ));
        assert!(buyer_can_sign_track_c_refund(
            true,
            TradeStatus::CooperativelyCanceled,
            true
        ));
        assert!(!buyer_can_sign_track_c_refund(
            false,
            TradeStatus::CooperativelyCanceled,
            true
        ));

        // Local seller token MUST take precedence over any peer chat bundle.
        assert_eq!(
            select_sweep_token_candidate(Some("cashuBlocal"), Some(&good_tok), "cashuBmanual"),
            Some("cashuBlocal".to_string())
        );
        // Without local token, validated peer bundle is used; otherwise manual paste.
        assert_eq!(
            select_sweep_token_candidate(None, Some(&good_tok), "cashuBmanual"),
            Some(good_tok)
        );
        assert_eq!(
            select_sweep_token_candidate(None, None, "  cashuBmanual  "),
            Some("cashuBmanual".to_string())
        );
    }
}
