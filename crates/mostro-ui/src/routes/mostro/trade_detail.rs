//! Mostro trade detail workspace — reactive 2-column flat layout
//!
//! `/mostro/trade/:order_id` — single-source-of-truth view backed directly by
//! `TRADES` (updated by the always-mounted `use_mostro_session` hook), with
//! memoized ECDH chat keys, isolated leaf countdowns, verifiable `PayoutProof`
//! receipts (`mostro-core 0.18.0`), and a 2-column desktop split workspace.

use crate::components::icons::{
    AlertTriangleIcon, BoltIcon, CheckCircleIcon, ClockIcon, RefreshIcon, StarFilledIcon,
};
use crate::components::mostro::hold_invoice_panel::HoldInvoicePanel;
use crate::components::mostro::trade_action_panel::{TradeAction, TradeActionPanel};
use crate::components::mostro::trade_status_badge::TradeStatusBadge;
use crate::components::mostro::trade_timeline::TradeTimeline;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{ChatFlavor, ClientInitializing, ConfirmModal, EncryptedChat};
use crate::hooks::{use_mostro_chat_channel_with_visibility, ChatChannelMode};
use crate::routes::mostro::header::MostroHeader;
use crate::stores::mostro::chat_log::ChatHistory;
use crate::stores::mostro::chat_read_state;
use crate::stores::mostro::i18n;
use crate::stores::mostro::trade_store::{PayoutProofRecord, Trade, TradeRole, TradeStatus};
use crate::stores::mostro::{self, parse_node_pubkey};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use mostro_core::chat::SharedKey;
use nostr::prelude::*;
use std::time::Duration;

#[derive(Clone)]
struct MemoSharedKey {
    cache_key: String,
    shared: SharedKey,
}

impl PartialEq for MemoSharedKey {
    fn eq(&self, other: &Self) -> bool {
        self.cache_key == other.cache_key
    }
}

#[derive(Clone)]
struct PlaceholderHint {
    order_id: String,
    trade_pubkey: Option<String>,
    last_request_id: Option<u64>,
    privacy_mode: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobilePane {
    Trade,
    Chat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatTab {
    Peer,
    Solver,
}

/// Isolated 1-second leaf component for active order expiration countdown so
/// ticking never re-renders the trade detail workspace or chat panels.
#[component]
fn OrderExpirationBanner(expires_at: i64, created_at: i64) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(Duration::from_secs(1)).await;
            let now = crate::platform::timestamp::now_secs() as i64;
            now_secs.set(now);
            if now >= expires_at {
                break;
            }
        }
    });

    let now = *now_secs.read();
    let remaining = (expires_at - now).max(0);
    let total = expires_at - created_at;
    let fraction = if total > 0 {
        remaining as f64 / total as f64
    } else {
        0.0
    };
    let (color_cls, bg_cls) = if remaining == 0 || fraction < 0.25 {
        ("text-destructive", "bg-destructive/10 border-destructive/20")
    } else if fraction < 0.5 {
        (
            "text-amber-600 dark:text-amber-400",
            "bg-amber-500/10 border-amber-500/20",
        )
    } else {
        (
            "text-emerald-600 dark:text-emerald-400",
            "bg-emerald-500/10 border-emerald-500/20",
        )
    };
    let label = if remaining == 0 {
        "Order expired".to_string()
    } else {
        let d = remaining / 86400;
        let h = (remaining % 86400) / 3600;
        let m = (remaining % 3600) / 60;
        let s = remaining % 60;
        if d > 0 {
            format!("Expires in {d}d {h}h {m}m {s}s")
        } else if h > 0 {
            format!("Expires in {h}h {m}m {s}s")
        } else {
            format!("Expires in {m}m {s}s")
        }
    };

    rsx! {
        div { class: "p-3 {bg_cls} border rounded-lg",
            p { class: "text-xs font-medium tabular-nums {color_cls}", "{label}" }
        }
    }
}

/// Verifiable Lightning payout proof receipt card (`mostro-core 0.18.0`
/// `Action::PurchaseCompleted` + `Payload::PayoutProof`).
///
/// Cryptographically verifies `SHA-256(preimage) == bolt11.payment_hash()`
/// and amount consistency before claiming verification.
#[component]
fn PayoutProofCard(
    proof: PayoutProofRecord,
    my_payout_invoice: Option<String>,
    expected_trade_net_sats: Option<u64>,
    lnd_networks: Vec<String>,
) -> Element {
    use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon};
    use nostrblue_mostro::payout_verify::{verify_payout_proof_full, PayoutVerificationStatus};

    let mut copied_field = use_signal(|| Option::<&'static str>::None);
    let preimage_for_copy = proof.preimage.clone();
    let pr_for_copy = proof.payment_request.clone();
    let claimed_sats = (proof.amount > 0).then_some(proof.amount as u64);
    let verification = verify_payout_proof_full(
        &proof.payment_request,
        &proof.preimage,
        claimed_sats,
        expected_trade_net_sats,
        my_payout_invoice.as_deref(),
        &lnd_networks,
    );

    let (border_bg, title_cls, badge_cls, heading, subtitle) = match &verification {
        PayoutVerificationStatus::Verified {
            amount_matches: true,
            ..
        } => (
            "bg-emerald-500/5 border-emerald-500/30",
            "text-emerald-600 dark:text-emerald-400",
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            "Cryptographically Verified (SHA-256 match)".to_string(),
            "SHA-256(preimage) matches this BOLT-11 invoice's payment hash, network, and settlement amount."
                .to_string(),
        ),
        PayoutVerificationStatus::HashVerifiedAmountless { .. } => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Hash Verified (Amountless Invoice)".to_string(),
            "SHA-256(preimage) matches the invoice payment hash, but the invoice did not encode an amount — verify the received satoshis in your wallet."
                .to_string(),
        ),
        PayoutVerificationStatus::NetworkMismatch { expected, actual } => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Unverified Proof (Network Mismatch)".to_string(),
            format!(
                "Proof invoice network ({actual}) does not match daemon network(s) ({}).",
                expected.join(", ")
            ),
        ),
        PayoutVerificationStatus::InvoiceMismatch { .. } => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Unverified Proof (Invoice Mismatch)".to_string(),
            "This receipt's payment hash does NOT match the BOLT-11 invoice you submitted for this trade. Verify receipt directly in your wallet."
                .to_string(),
        ),
        PayoutVerificationStatus::Verified {
            amount_matches: false,
            invoice_sats,
            ..
        } => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Unverified Proof (Amount Mismatch)".to_string(),
            format!(
                "Preimage matches payment hash, but invoice encodes {} sats while receipt/trade expects {} sats.",
                invoice_sats.unwrap_or(0),
                expected_trade_net_sats.unwrap_or(proof.amount.max(0) as u64)
            ),
        ),
        PayoutVerificationStatus::HashMismatch { .. } => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Unverified Proof (SHA-256 Mismatch)".to_string(),
            "The supplied preimage does NOT hash to this invoice's payment hash. Verify settlement directly in your wallet."
                .to_string(),
        ),
        PayoutVerificationStatus::InvalidPreimage(err)
        | PayoutVerificationStatus::InvalidInvoice(err) => (
            "bg-amber-500/10 border-amber-500/40",
            "text-amber-700 dark:text-amber-300",
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
            "Unverified Payout Proof".to_string(),
            format!("Could not verify proof locally: {err}"),
        ),
    };

    rsx! {
        div { class: "p-4 {border_bg} border rounded-2xl space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    if verification.is_verified() {
                        CheckCircleIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0".to_string() }
                    } else {
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                    }
                    span { class: "{title_cls} font-semibold text-sm", "{heading}" }
                }
                span { class: "text-xs font-semibold px-2 py-0.5 rounded-full {badge_cls} tabular-nums",
                    "{crate::utils::format::format_sats_with_separator(proof.amount.max(0) as u64)} sats"
                }
            }
            p { class: "text-xs text-muted-foreground", "{subtitle}" }
            div { class: "space-y-2 text-xs",
                div { class: "space-y-1",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground font-medium", "Payment Preimage" }
                        button {
                            class: "text-primary hover:underline text-[11px] font-medium cursor-pointer",
                            r#type: "button",
                            onclick: move |_| {
                                let val = preimage_for_copy.clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                        copied_field.set(Some("preimage"));
                                    }
                                });
                            },
                            if *copied_field.read() == Some("preimage") { "Copied" } else { "Copy" }
                        }
                    }
                    div { class: "p-2 rounded-lg bg-muted/70 font-mono text-[11px] break-all select-all",
                        "{proof.preimage}"
                    }
                }
                div { class: "space-y-1",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground font-medium", "Paid Invoice" }
                        button {
                            class: "text-primary hover:underline text-[11px] font-medium cursor-pointer",
                            r#type: "button",
                            onclick: move |_| {
                                let val = pr_for_copy.clone();
                                spawn(async move {
                                    if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                        copied_field.set(Some("invoice"));
                                    }
                                });
                            },
                            if *copied_field.read() == Some("invoice") { "Copied" } else { "Copy" }
                        }
                    }
                    div { class: "p-2 rounded-lg bg-muted/70 font-mono text-[11px] break-all max-h-20 overflow-y-auto scrollbar-styled select-all",
                        "{proof.payment_request}"
                    }
                }
            }
        }
    }
}

#[component]
pub fn MostroTradeDetail(order_id: String) -> Element {
    let nav = navigator();
    let mut action_busy = use_signal(|| false);
    let mut action_error = use_signal(|| Option::<String>::None);
    let mut recovering = use_signal(|| false);
    let mut rotating_key = use_signal(|| false);
    let mut switching_daemon = use_signal(|| false);
    let mut orphan_tick = use_signal(|| 0u32);
    let mut syncing_state = use_signal(|| false);
    let mut show_share_chat_confirm = use_signal(|| false);
    let mut scruple_guard = use_signal(|| {
        crate::components::mostro::scruple_settlement_panel::ScrupleReleaseGuard::Unverified
    });
    let mut mobile_pane = use_signal(|| MobilePane::Trade);
    let mut active_chat_tab = use_signal(|| ChatTab::Peer);
    let action_guard = crate::hooks::use_stale_guard();
    let sync_guard = crate::hooks::use_stale_guard();
    let recover_guard = crate::hooks::use_stale_guard();
    // Hoist toast handle to component render scope — never call `consume_toast()`
    // inside async `spawn(...)` tasks after `.await` (`H8`).
    let toast = consume_toast();

    use_mostro_back_dismiss(
        *show_share_chat_confirm.read(),
        use_callback(move |()| show_share_chat_confirm.set(false)),
    );

    // Track which trade is actively open so background session/chat listeners
    // never double-count unread badges for the open trade. Store our mounted
    // order_id so `use_drop` only clears `ACTIVE_TRADE_VIEW_ID` if another
    // `MostroTradeDetail` instance hasn't already superseded it.
    let mut mounted_order_id = use_signal(|| order_id.clone());
    {
        let oid = order_id.clone();
        use_effect(use_reactive!(|oid| {
            mounted_order_id.set(oid.clone());
            *mostro::ACTIVE_TRADE_VIEW_ID.write() = Some(oid);
        }));
    }
    use_drop(move || {
        let mine = mounted_order_id.peek().clone();
        let mut guard = mostro::ACTIVE_TRADE_VIEW_ID.write();
        if guard.as_deref() == Some(mine.as_str()) {
            *guard = None;
        }
        drop(guard);
        let mut ch_guard = mostro::ACTIVE_TRADE_CHAT_CHANNEL.write();
        if ch_guard.as_ref().is_some_and(|(id, _)| id == &mine) {
            *ch_guard = None;
        }
    });

    // Track placeholder metadata so if `use_mostro_session` migrates the
    // placeholder ID to a real UUID while this page is open, we smoothly
    // replace the URL instead of flashing "Trade not found".
    let mut placeholder_hint: Signal<Option<PlaceholderHint>> = use_signal(|| None);

    // Reset transient UI state & invalidate in-flight async tasks inside an effect
    // (never mutating signals during render) when navigating between trades (`H18`).
    {
        let oid = order_id.clone();
        let mut last_order_id = use_signal(|| order_id.clone());
        use_effect(use_reactive!(|oid| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                action_guard.bump();
                sync_guard.bump();
                recover_guard.bump();
                action_busy.set(false);
                action_error.set(None);
                syncing_state.set(false);
                recovering.set(false);
                rotating_key.set(false);
                switching_daemon.set(false);
                show_share_chat_confirm.set(false);
                scruple_guard.set(
                    crate::components::mostro::scruple_settlement_panel::ScrupleReleaseGuard::Unverified,
                );
                mobile_pane.set(MobilePane::Trade);
                active_chat_tab.set(ChatTab::Peer);
            }
        }));
    }

    // O(1) per-trade reactive lookup backed by `TRADE_REGISTRY` so unrelated
    // trade updates never re-render this workspace.
    let trade_memo = {
        let oid = order_id.clone();
        use_memo(use_reactive!(|oid| {
            mostro::trade_store::get_trade_tracked(&oid)
        }))
    };
    let trade: Option<Trade> = trade_memo.read().clone();

    // Capture placeholder identity while visible, and redirect if migrated to real UUID.
    {
        let oid = order_id.clone();
        use_effect(use_reactive!(|oid| {
            let trades_snapshot = mostro::TRADES.read().clone();
            if let Some(found) = trades_snapshot.iter().find(|t| t.order_id == oid) {
                if found.is_placeholder() {
                    placeholder_hint.set(Some(PlaceholderHint {
                        order_id: found.order_id.clone(),
                        trade_pubkey: found.my_trade_pubkey.clone(),
                        last_request_id: found.last_request_id,
                        privacy_mode: found.privacy_mode,
                    }));
                } else {
                    placeholder_hint.set(None);
                }
                return;
            }
            let hint_opt = placeholder_hint.peek().clone();
            if let Some(hint) = hint_opt
                && hint.order_id == oid
            {
                let migrated = trades_snapshot.iter().find(|t| {
                    !t.is_placeholder()
                        && ((hint.last_request_id.is_some()
                            && t.last_request_id == hint.last_request_id)
                            || (!hint.privacy_mode
                                && hint.trade_pubkey.is_some()
                                && t.my_trade_pubkey == hint.trade_pubkey))
                });
                if let Some(real_trade) = migrated {
                    placeholder_hint.set(None);
                    nav.replace(crate::route_paths::mostro_trade_detail(&(real_trade.order_id.clone())));
                }
            }
        }));
    }

    let active_node_cfg = mostro::MOSTRO_NODE_CONFIG.read().clone();
    let trade_daemon_cfg = trade
        .as_ref()
        .and_then(|t| mostro::resolve_daemon_for_trade(t).ok().map(|r| r.config))
        .or_else(|| active_node_cfg.clone());
    let node_relays: Vec<String> = trade_daemon_cfg
        .as_ref()
        .map(|n| n.relays.clone())
        .filter(|r| !r.is_empty())
        .or_else(|| active_node_cfg.as_ref().map(|n| n.relays.clone()))
        .unwrap_or_default();
    let serbero_pubkey = trade_daemon_cfg.as_ref().and_then(|n| n.serbero.clone());
    let active_daemon_pk = active_node_cfg
        .as_ref()
        .map(|n| n.pubkey.clone())
        .unwrap_or_default();
    let daemon_mismatch = trade.as_ref().is_some_and(|t| {
        !t.daemon_pubkey.is_empty()
            && !active_daemon_pk.is_empty()
            && !t.daemon_pubkey.eq_ignore_ascii_case(&active_daemon_pk)
    });

    // Reactive 30-second wake-up timer so the orphan-placeholder discard banner
    // appears automatically without requiring another unrelated state change.
    {
        let placeholder_created = trade
            .as_ref()
            .filter(|t| t.status == TradeStatus::Pending && t.is_placeholder())
            .map(|t| (t.order_id.clone(), t.created_at));
        use_effect(use_reactive!(|placeholder_created| {
            if let Some((_oid, created_at)) = placeholder_created {
                let now = crate::platform::timestamp::now_secs() as i64;
                let remaining = (created_at + 31 - now).max(0) as u64;
                if remaining > 0 {
                    spawn(async move {
                        crate::platform::timer::sleep(Duration::from_secs(remaining)).await;
                        let next = orphan_tick.peek().wrapping_add(1);
                        orphan_tick.set(next);
                    });
                }
            }
        }));
    }

    // Derive trade key for this specific trade (respecting its recorded privacy_mode).
    let trade_keys = trade.as_ref().and_then(|t| {
        let keys = mostro::try_get()?;
        keys.get_trade_key_for_trade(t.trade_index, t.privacy_mode).ok()
    });
    let trade_pubkey = trade_keys.as_ref().map(|k| k.public_key());
    let my_pubkey_hex = trade_pubkey.map(|p| p.to_hex()).unwrap_or_default();

    let counterparty = trade.as_ref().and_then(|t| t.counterparty_pubkey.clone());
    let solver_pubkey = trade.as_ref().and_then(|t| t.solver_pubkey.clone());
    let dispute_id = trade.as_ref().and_then(|t| t.dispute_id.clone());

    // Memoize ECDH shared-key derivation so secp256k1 point multiplication
    // runs only when `(trade_pubkey, peer_pubkey)` actually changes.
    let shared_key_memo = {
        let tk = trade_keys.clone();
        let cp = counterparty.clone();
        use_memo(use_reactive!(|(tk, cp)| {
            let tk = tk?;
            let cp_hex = cp?;
            let cp_pk = PublicKey::from_hex(&cp_hex).ok()?;
            let shared = SharedKey::derive(tk.secret_key(), &cp_pk).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{cp_hex}", tk.public_key().to_hex()),
                shared,
            })
        }))
    };
    let admin_shared_key_memo = {
        let tk = trade_keys.clone();
        let sp = solver_pubkey.clone();
        use_memo(use_reactive!(|(tk, sp)| {
            let tk = tk?;
            let sp_hex = sp?;
            let sp_pk = PublicKey::from_hex(&sp_hex).ok()?;
            let shared = SharedKey::derive(tk.secret_key(), &sp_pk).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{sp_hex}", tk.public_key().to_hex()),
                shared,
            })
        }))
    };

    let shared_key = shared_key_memo.read().as_ref().map(|m| m.shared.clone());
    let admin_shared_key = admin_shared_key_memo
        .read()
        .as_ref()
        .map(|m| m.shared.clone());

    // Use `SessionBacked` mode when this trade is already monitored by the root
    // `use_mostro_session` live chat subscription (avoids duplicate long-lived
    // kind-14 REQs); use `StandaloneLive` only for archived/unmonitored trades.
    let chat_mode = {
        let now = crate::platform::timestamp::now_secs() as i64;
        let all = mostro::trade_store::TRADES.peek().clone();
        if trade
            .as_ref()
            .is_some_and(|t| t.needs_monitoring_in_list(&all, now))
        {
            ChatChannelMode::SessionBacked
        } else {
            ChatChannelMode::StandaloneLive
        }
    };

    let solver_tab_visible =
        solver_pubkey.is_some() && *active_chat_tab.read() == ChatTab::Solver;
    let peer_tab_visible = !solver_tab_visible;
    {
        let oid_ch = order_id.clone();
        let ch_name = if solver_tab_visible {
            chat_read_state::DISPUTE
        } else {
            chat_read_state::PEER
        };
        use_effect(use_reactive!(|(oid_ch, ch_name)| {
            *mostro::ACTIVE_TRADE_CHAT_CHANNEL.write() = Some((oid_ch, ch_name));
        }));
    }

    // Peer chat & solver dispute chat channels (always called unconditionally;
    // visibility-gated so viewing Peer chat never marks Solver chat read, `M8`).
    let chat = use_mostro_chat_channel_with_visibility(
        trade_keys.clone(),
        shared_key.clone(),
        counterparty.clone(),
        my_pubkey_hex.clone(),
        node_relays.clone(),
        ChatHistory::Trade(order_id.clone()),
        true,
        chat_mode,
        peer_tab_visible,
    );
    // M3 / M4: Migrate any early solver DMs saved under `order-{order_id}` once
    // `dispute_id` arrives inside a reactive effect (never in the render body).
    {
        let oid_mig = order_id.clone();
        let did_mig = dispute_id.clone();
        use_effect(use_reactive!(|(oid_mig, did_mig)| {
            if let Some(did) = did_mig {
                mostro::chat_log::migrate_dispute_fallback_key(&oid_mig, &did);
            }
        }));
    }
    let effective_dispute_chat_id = if let Some(ref did) = dispute_id {
        Some(did.clone())
    } else if solver_pubkey.is_some() {
        Some(format!("order-{order_id}"))
    } else {
        None
    };
    let dispute_chat = use_mostro_chat_channel_with_visibility(
        trade_keys.clone(),
        admin_shared_key.clone(),
        solver_pubkey.clone(),
        my_pubkey_hex,
        node_relays.clone(),
        ChatHistory::Dispute(effective_dispute_chat_id),
        false,
        chat_mode,
        solver_tab_visible,
    );

    // Ensure this trade's specific hosting daemon relays are connected on mount/change.
    {
        let relays = node_relays.clone();
        use_effect(use_reactive!(|relays| {
            if !relays.is_empty() {
                spawn(async move {
                    if let Some(client) = crate::stores::nostr_client::get_client() {
                        crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
                            &client, &relays,
                        )
                        .await;
                    }
                });
            }
        }));
    }

    // Targeted one-shot backfill when opening a non-terminal trade (covers any
    // messages that arrived while the app was closed or offline). Live updates
    // are driven solely by the root `use_mostro_session` hook.
    {
        let oid = order_id.clone();
        use_effect(use_reactive!(|oid| {
            let _ = oid;
            spawn(async move {
                mostro::backfill_active_trades().await;
            });
        }));
    }

    // Reactive one-shot counterparty rating fetch (kind 38384) keyed by
    // `(daemon_hex, counterparty_hex)` so switching daemons refetches cleanly.
    let mut fetched_rating_for = use_signal(|| Option::<String>::None);
    let mut rating_loading = use_signal(|| false);
    let rating_guard = crate::hooks::use_stale_guard();
    {
        let cp = counterparty.clone();
        let has_inline_rep = trade
            .as_ref()
            .is_some_and(|t| t.counterparty_reputation.is_some());
        let is_privacy = trade.as_ref().is_some_and(|t| t.privacy_mode);
        let relays = node_relays.clone();
        let daemon_hex = trade_daemon_cfg.as_ref().map(|n| n.pubkey.clone());
        use_effect(use_reactive!(|(cp, has_inline_rep, is_privacy, daemon_hex)| {
            if has_inline_rep || is_privacy {
                rating_loading.set(false);
                return;
            }
            let Some(cpk) = cp else {
                rating_loading.set(false);
                return;
            };
            let Some(d_hex) = daemon_hex else {
                rating_loading.set(false);
                return;
            };
            let key = format!("{}:{cpk}", d_hex.to_ascii_lowercase());
            if fetched_rating_for.peek().as_deref() == Some(key.as_str()) {
                return;
            }
            let Ok(daemon_pk) = parse_node_pubkey(&d_hex) else {
                rating_loading.set(false);
                return;
            };
            let stamp = rating_guard.bump();
            fetched_rating_for.set(Some(key));
            rating_loading.set(true);
            let relays = relays.clone();
            spawn(async move {
                let filter = crate::stores::mostro::ratings::rating_filter(daemon_pk, &cpk);
                if let Ok(events) = mostro::client::fetch_from_daemon_relays(
                    &relays,
                    vec![filter],
                    crate::stores::nostr_client::FetchProfile::Std,
                )
                .await
                {
                    if rating_guard.is_stale(stamp) {
                        return;
                    }
                    let mut newest: Option<(Timestamp, String, mostro_core::prelude::Rating)> =
                        None;
                    for event in events {
                        if let Some((pubkey, rating)) =
                            crate::stores::mostro::ratings::parse_rating_event(&event, &daemon_pk)
                            && pubkey.eq_ignore_ascii_case(&cpk)
                            && newest
                                .as_ref()
                                .is_none_or(|(prev_ts, _, _)| event.created_at >= *prev_ts)
                        {
                            newest = Some((event.created_at, pubkey, rating));
                        }
                    }
                    if let Some((_, pubkey, rating)) = newest {
                        crate::stores::mostro::ratings::upsert_rating(pubkey, rating);
                    }
                }
                if !rating_guard.is_stale(stamp) {
                    rating_loading.set(false);
                }
            });
        }));
    }

    // Auto-switch right chat tab to Solver when a dispute becomes active and a solver joins.
    {
        let is_disputed_with_solver = trade.as_ref().is_some_and(|t| {
            t.status == TradeStatus::Dispute && t.solver_pubkey.is_some()
        });
        use_effect(use_reactive!(|is_disputed_with_solver| {
            if is_disputed_with_solver {
                active_chat_tab.set(ChatTab::Solver);
            }
        }));
    }

    let on_action = use_callback(move |action: TradeAction| {
        if *action_busy.peek() {
            return;
        }
        let oid = mounted_order_id.peek().clone();
        let stamp = action_guard.bump();
        action_busy.set(true);
        action_error.set(None);
        spawn(async move {
            let mut t = match mostro::find_by_order_id(&oid) {
                Some(t) => t,
                None => {
                    if !action_guard.is_stale(stamp) {
                        action_error.set(Some("Trade not found".to_string()));
                        action_busy.set(false);
                    }
                    return;
                }
            };
            let keys = match mostro::try_get() {
                Some(k) => k,
                None => {
                    if !action_guard.is_stale(stamp) {
                        action_error.set(Some("Mostro keys not ready".to_string()));
                        action_busy.set(false);
                    }
                    return;
                }
            };
            let idx = t.trade_index.unwrap_or(0);
            let trade_keys = match keys.get_trade_key_for_trade(t.trade_index, t.privacy_mode) {
                Ok(k) => k,
                Err(e) => {
                    if !action_guard.is_stale(stamp) {
                        action_error.set(Some(format!("Key derivation failed: {e}")));
                        action_busy.set(false);
                    }
                    return;
                }
            };
            let resolved = match mostro::resolve_daemon_for_trade(&t) {
                Ok(r) => r,
                Err(e) => {
                    if !action_guard.is_stale(stamp) {
                        action_error.set(Some(e));
                        action_busy.set(false);
                    }
                    return;
                }
            };
            let node = resolved.config;
            let node_pk = resolved.pubkey;
            let relays = node.relays.clone();

                if t.is_placeholder()
                    && !matches!(action, TradeAction::Cancel | TradeAction::Discard)
                {
                    if !action_guard.is_stale(stamp) {
                        toast.warning(
                            "Order not yet confirmed".to_string(),
                            ToastOptions::new()
                                .description(
                                    "Wait for the daemon's confirmation before performing actions."
                                        .to_string(),
                                )
                                .duration(Duration::from_secs(5)),
                        );
                        action_busy.set(false);
                    }
                    return;
                }

                if t.is_placeholder()
                    && matches!(action, TradeAction::Cancel | TradeAction::Discard)
                {
                    mostro::remove_trade(&t.order_id);
                    mostro::creation_ledger::remove_by_order_id(&t.order_id);
                    let _ = mostro::publish_trades().await;
                    if !action_guard.is_stale(stamp) {
                        toast.info(
                            "Trade discarded".to_string(),
                            ToastOptions::new().duration(Duration::from_secs(3)),
                        );
                        let _ = nav.push(crate::route_paths::mostro_my_trades());
                        action_busy.set(false);
                    }
                    return;
                }

                let order_uuid = match uuid::Uuid::parse_str(&t.order_id) {
                    Ok(u) => u,
                    Err(_) => {
                        log::error!(
                            "mostro: order_id is neither placeholder nor UUID: {}",
                            t.order_id
                        );
                        if !action_guard.is_stale(stamp) {
                            action_busy.set(false);
                        }
                        return;
                    }
                };

                // Allocate (or REUSE on retry, `H19`) a range child `NextTrade` key
                // ONLY on the specific maker action that spawns the remainder slice
                // (Buy maker → FiatSent, Sell maker → Release) — NEVER on Cancel,
                // Dispute, Rate, or AddInvoice.
                let triggers_range_child = t.should_send_next_trade()
                    && !t.privacy_mode
                    && ((t.kind.eq_ignore_ascii_case("buy")
                        && matches!(action, TradeAction::FiatSent))
                        || (t.kind.eq_ignore_ascii_case("sell")
                            && matches!(action, TradeAction::Release)));

                let next_trade = if triggers_range_child {
                    if let (Some(pk), Some(nidx)) =
                        (t.next_trade_pubkey.clone(), t.next_trade_index)
                    {
                        Some((pk, nidx))
                    } else if let Some(persisted) =
                        crate::stores::mostro::trade_store::lookup_pending_next_trade_for_parent(
                            &t.order_id,
                        )
                    {
                        t.next_trade_pubkey = Some(persisted.child_trade_pubkey.clone());
                        t.next_trade_index = Some(persisted.child_trade_index);
                        Some((persisted.child_trade_pubkey, persisted.child_trade_index))
                    } else {
                        match mostro::keys::allocate_next_protocol_trade_keys() {
                            Ok((k, Some(nidx))) => {
                                let pk = k.public_key().to_hex();
                                t.next_trade_pubkey = Some(pk.clone());
                                t.next_trade_index = Some(nidx);
                                Some((pk, nidx))
                            }
                            _ => None,
                        }
                    }
                } else {
                    None
                };

                // Capture snapshot AFTER binding `next_trade_pubkey`/`next_trade_index`
                // so a send-failure rollback never discards the allocated child key
                // or causes retries to burn a fresh trade index (`H19`).
                if let Some((ref next_pk, next_idx)) = next_trade {
                    mostro::node_config::mark_trade_pubkey_needs_first_contact_pow(next_pk);
                    mostro::upsert_trade(t.clone());
                    let _ = crate::stores::mostro::trade_store::insert_range_child_placeholder(
                        &t,
                        next_pk.clone(),
                        next_idx,
                    );
                }
                let prev_trade_snapshot = t.clone();

                let now_secs = crate::platform::timestamp::now_secs();
                let trade_privacy = t.privacy_mode;
                let message = match &action {
                    TradeAction::AddInvoice(input) => {
                        let trimmed = mostro::flow::normalize_payment_request(input);
                        let lower = trimmed.to_ascii_lowercase();
                        // Run offline validation FIRST (before any outbound network probe) so
                        // malformed, private-IP, or SSRF Lightning Addresses never trigger HTTP
                        // requests (`W1-P1-16` / `P0-04`).
                        let validation = if t.has_authoritative_buyer_net_sats() {
                            mostro::flow::validate_invoice_for_node_exact_net(
                                &trimmed,
                                t.effective_buyer_payout_sats(node.fee),
                                &node.lnd_networks,
                                node.invoice_expiration_window,
                                node.min_order_amount,
                                now_secs,
                            )
                        } else {
                            mostro::flow::validate_invoice_for_node_full(
                                &trimmed,
                                t.sats_amount.and_then(|s| u64::try_from(s).ok()),
                                node.fee,
                                &node.lnd_networks,
                                node.invoice_expiration_window,
                                node.min_order_amount,
                                now_secs,
                            )
                        };
                        if let Err(e) = validation {
                            action_error.set(Some(e));
                            action_busy.set(false);
                            return;
                        }
                        // Per `mostro/src/lightning/invoice.rs:293-297`, Mostro accepts
                        // Lightning Addresses (`user@domain`) and Bech32 LNURL (`lnurl1...`)
                        // natively and resolves them at payout time for the exact net amount.
                        // Never pre-resolve to a short-lived BOLT-11 with gross sats.
                        if lower.contains('@')
                            && lower.contains('.')
                            && let Err(e) =
                                crate::services::payments::lnurl::check_lud16_reachable(&trimmed)
                                    .await
                        {
                            if !action_guard.is_stale(stamp) {
                                action_error.set(Some(format!(
                                    "Lightning Address {trimmed} appears unreachable: {e}. Try a direct invoice instead."
                                )));
                                action_busy.set(false);
                            }
                            return;
                        }
                        if action_guard.is_stale(stamp) {
                            return;
                        }
                        // Record our submitted payout invoice on the trade so `PayoutProofCard`
                        // can pin the receipt's payment hash. During `Settled` / `PaymentFailed`,
                        // stage it in `pending_payout_invoice` until `Action::InvoiceUpdated`
                        // confirms the swap (if the daemon rejects with `CantDo(NotAllowedByStatus)`
                        // while the original payout is still in flight, the original invoice stays intact).
                        if matches!(
                            t.status,
                            mostro::TradeStatus::Settled | mostro::TradeStatus::PaymentFailed
                        ) {
                            t.pending_payout_invoice = Some(trimmed.clone());
                        } else {
                            t.my_payout_invoice = Some(trimmed.clone());
                        }
                        mostro::upsert_trade(t.clone());
                        mostro::add_invoice(trade_privacy, order_uuid, idx, trimmed)
                    }
                    TradeAction::AddBondInvoice(input) => {
                        let trimmed = mostro::flow::normalize_payment_request(input);
                        let lower = trimmed.to_ascii_lowercase();
                        // Run offline validation FIRST (before `check_lud16_reachable`) to close
                        // pre-validation SSRF. Per `mostro/src/lightning/invoice.rs:279-284`,
                        // bond payout invoices have `min_amount_sats = 0` (payouts can be below
                        // `min_payment_amount`) and must match `bond_payout_amount_sats` exactly
                        // (no ±1 sat tolerance) or be amountless.
                        if let Err(e) = mostro::flow::validate_invoice_for_node_exact_net(
                            &trimmed,
                            t.bond_payout_amount_sats.and_then(|s| u64::try_from(s).ok()),
                            &node.lnd_networks,
                            node.invoice_expiration_window,
                            Some(0),
                            now_secs,
                        ) {
                            action_error.set(Some(e));
                            action_busy.set(false);
                            return;
                        }
                        if lower.contains('@')
                            && lower.contains('.')
                            && let Err(e) =
                                crate::services::payments::lnurl::check_lud16_reachable(&trimmed)
                                    .await
                        {
                            if !action_guard.is_stale(stamp) {
                                action_error.set(Some(format!(
                                    "Lightning Address {trimmed} appears unreachable: {e}. Try a direct invoice instead."
                                )));
                                action_busy.set(false);
                            }
                            return;
                        }
                        if action_guard.is_stale(stamp) {
                            return;
                        }
                        mostro::add_bond_invoice(trade_privacy, order_uuid, idx, trimmed)
                    }
                    TradeAction::FiatSent => {
                        mostro::fiat_sent(trade_privacy, order_uuid, idx, next_trade)
                    }
                    TradeAction::Release => {
                        mostro::release(trade_privacy, order_uuid, idx, next_trade)
                    }
                    TradeAction::Cancel => {
                        // CRITICAL FUND SAFETY (`P0-17`): If the counterparty initiated Cancel
                        // before `FiatSent`, `mostrod` keeps `order.cancel_initiator_pubkey`
                        // armed in SQLite. Sending `Cancel` as the buyer now would execute
                        // cooperative cancel step 2 and refund the seller's escrow after fiat
                        // was sent. Refuse and direct the buyer to Dispute instead.
                        if crate::components::mostro::trade_action_panel::is_buyer_cancel_blocked_after_fiat_sent(&t) {
                            action_error.set(Some(
                                "Cannot send Cancel: counterparty's prior cancel request is still armed on the daemon after fiat was sent. Sending Cancel would immediately refund the seller's escrow — open a Dispute instead."
                                    .to_string(),
                            ));
                            action_busy.set(false);
                            return;
                        }
                        if t.cancel_initiator.is_none() {
                            t.cancel_initiator =
                                Some(crate::stores::mostro::trade_store::CancelInitiator::User);
                        }
                        mostro::cancel(trade_privacy, order_uuid, idx)
                    }
                    TradeAction::AcceptCancel => {
                        // Mutate `t` directly so the subsequent `t.last_request_id` upsert
                        // preserves `cancel_initiator = Some(User)` instead of clobbering it.
                        if t.cancel_initiator.is_none() {
                            t.cancel_initiator =
                                Some(crate::stores::mostro::trade_store::CancelInitiator::User);
                        }
                        mostro::accept_cancel(trade_privacy, order_uuid, idx)
                    }
                    TradeAction::Dispute => mostro::dispute(trade_privacy, order_uuid, idx),
                    TradeAction::Rate(r) => {
                        match mostro::rate_user(trade_privacy, order_uuid, idx, *r) {
                            Ok(m) => m,
                            Err(e) => {
                                action_error.set(Some(e));
                                action_busy.set(false);
                                return;
                            }
                        }
                    }
                    TradeAction::Discard => unreachable!("Discard handled above"),
                };

                // Step 1: Resolve effective PoW BEFORE registering the waiter
                // timeout so PoW resolution/mining never consumes the 15s reply budget.
                // P2-44: range-child `NextTrade` orders (even across page reload within the
                // daemon's 60s `SpamGate` refresh window) and recently rotated `TradePubkey`
                // identities mine `pow_first_contact` so `SpamGate` never drops follow-ups.
                let sent_req_id = message.get_inner_message_kind().request_id;
                let sent_action = message.get_inner_message_kind().action.clone();
                let trade_pk_hex = trade_keys.public_key().to_hex();
                if t.parent_order_id.is_some()
                    && crate::platform::timestamp::now_secs()
                        .saturating_sub(t.created_at.max(0) as u64)
                        < mostro::node_config::SPAM_GATE_FIRST_CONTACT_GRACE_SECS
                {
                    mostro::node_config::mark_trade_pubkey_needs_first_contact_pow(&trade_pk_hex);
                }
                let pow = mostro::resolve_effective_pow_for_action_from_sender(
                    &node,
                    node_pk,
                    &sent_action,
                    Some(&trade_pk_hex),
                )
                .await;

                // Step 2: Register the waiter BEFORE sending so fast daemon ACKs
                // are captured race-free, without starting the 15s timeout yet.
                let register_ack_waiter = !matches!(action, TradeAction::Rate(_));
                let mut waiter_rx = None;
                let mut waiter_registered = false;
                if register_ack_waiter && let Some(rid) = sent_req_id {
                    t.last_request_id = Some(rid);
                    mostro::upsert_trade(t.clone());
                    waiter_rx = Some((rid, mostro::waiter::register_waiter(oid.clone(), rid)));
                    waiter_registered = true;
                } else {
                    t.last_request_id = sent_req_id;
                    mostro::upsert_trade(t.clone());
                }

                // Step 3: Send the signed message.
                let signing_identity = keys.signing_identity_keys(&trade_keys, trade_privacy);
                if let Err(e) = mostro::send_mostro_message(
                    &message,
                    signing_identity,
                    &trade_keys,
                    node_pk,
                    &relays,
                    pow,
                )
                .await
                {
                    // Roll back speculative local mutations on send failure (preserving
                    // any bound range-child key & placeholder so retries reuse them).
                    mostro::upsert_trade(prev_trade_snapshot);
                    if let Some(rid) = sent_req_id {
                        mostro::waiter::prune_waiter(&oid, rid);
                    }
                    let err_msg = if let Some(required_pow) =
                        mostro::client::fetch_daemon_pow(node_pk, &relays).await
                    {
                        let effective_req = mostro::node_config::try_get()
                            .filter(|c| c.pubkey.eq_ignore_ascii_case(&node_pk.to_hex()))
                            .map(|c| {
                                c.effective_pow_for_action_from_sender(
                                    &sent_action,
                                    Some(&trade_pk_hex),
                                )
                            })
                            .unwrap_or(required_pow);
                        if effective_req > pow {
                            format!(
                                "Send failed: daemon requires PoW of {effective_req} bits for this action but we sent {pow}. Try again or switch daemons."
                            )
                        } else {
                            format!("Send failed: {e}")
                        }
                    } else {
                        format!("Send failed: {e}")
                    };
                    if !action_guard.is_stale(stamp) {
                        action_error.set(Some(err_msg));
                        action_busy.set(false);
                    }
                    return;
                }

                // Step 4: Now that send succeeded, start the 15s reply timeout (`H2`, `H18`).
                if let Some((rid, rx)) = waiter_rx {
                    let mut busy_signal = action_busy;
                    let mut err_signal = action_error;
                    let log_oid = oid.clone();
                    spawn(async move {
                        use futures::future::{select, Either};
                        use futures::pin_mut;

                        let sleep_fut = crate::platform::timer::sleep(Duration::from_secs(15));
                        pin_mut!(rx, sleep_fut);
                        match select(rx, sleep_fut).await {
                            Either::Left(_) => {
                                if !action_guard.is_stale(stamp) {
                                    busy_signal.set(false);
                                }
                            }
                            Either::Right(_) => {
                                log::warn!(
                                    "mostro: timed out after 15s waiting for ack on {log_oid} (request_id {rid})"
                                );
                                mostro::waiter::prune_waiter(&log_oid, rid);
                                if !action_guard.is_stale(stamp) {
                                    err_signal.set(Some(
                                        "No confirmation received from the Mostro daemon within 15s. Tap Sync above to check live trade status before retrying."
                                            .to_string(),
                                    ));
                                    busy_signal.set(false);
                                }
                            }
                        }
                    });
                }

                // Mark trade rated once the RateUser DM is accepted by target relays,
                // persisting the submitted star score (`my_rating`).
                if let TradeAction::Rate(r) = action
                    && let Some(mut updated) = mostro::find_by_order_id(&order_uuid.to_string())
                {
                    updated.rated = true;
                    updated.my_rating = Some(r);
                    mostro::upsert_trade(updated);
                    let _ = mostro::publish_trades().await;
                }

                if action_guard.is_stale(stamp) {
                    return;
                }

                // Emit neutral "Sent — awaiting daemon confirmation" feedback until the
                // daemon replies (`H2`).
                let (label, desc) = match &action {
                    TradeAction::AddInvoice(_) => (
                        "Invoice sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::AddBondInvoice(_) => (
                        "Bond invoice sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::FiatSent => (
                        "Fiat-sent notice sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::Release => (
                        "Release command sent",
                        Some("Waiting for daemon settlement confirmation…"),
                    ),
                    TradeAction::Cancel => (
                        "Cancel request sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::AcceptCancel => (
                        "Cancel acceptance sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::Dispute => (
                        "Dispute request sent",
                        Some("Waiting for daemon confirmation…"),
                    ),
                    TradeAction::Rate(_) => ("Rating sent", None),
                    TradeAction::Discard => ("Trade discarded", None),
                };
                let mut opts = ToastOptions::new().duration(Duration::from_secs(3));
                if let Some(d) = desc {
                    opts = opts.description(d.to_string());
                }
                toast.info(label.to_string(), opts);
                if !waiter_registered {
                    action_busy.set(false);
                }
            });
    });

    let peer_msgs_count = chat.messages.read().len();
    let solver_msgs_count = dispute_chat.messages.read().len();
    let total_unread_chat = chat_read_state::unread_count_for(&order_id, chat_read_state::PEER)
        + dispute_id
            .as_deref()
            .map(|did| chat_read_state::unread_count_for(did, chat_read_state::DISPUTE))
            .unwrap_or(0);
    let short_order_id = nostrblue_protocol::format::truncate_mid(&order_id, 8, 4, "…");
    let requires_payer_decl = trade_daemon_cfg
        .as_ref()
        .and_then(|c| c.payer_declaration_required)
        .unwrap_or(false);
    let oid_for_sync = order_id.clone();
    let trade_for_sync_meta = trade.as_ref().map(|t| (t.privacy_mode, t.is_placeholder()));
    let sync_daemon_cfg = trade_daemon_cfg.clone();
    let header_status_badge = trade.as_ref().map(|t| t.status);

    let right_extra = rsx! {
        div { class: "flex items-center gap-1.5",
            button {
                r#type: "button",
                class: "inline-flex items-center gap-1 px-2 min-[400px]:px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                title: "Sync latest trade state and messages from Mostro daemon",
                "aria-label": "Sync trade state",
                disabled: *syncing_state.read(),
                onclick: move |_| {
                    if *syncing_state.peek() {
                        return;
                    }
                    let stamp = sync_guard.bump();
                    syncing_state.set(true);
                    let oid = oid_for_sync.clone();
                    let meta = trade_for_sync_meta;
                    let cfg_opt = sync_daemon_cfg.clone();
                    spawn(async move {
                        mostro::backfill_active_trades().await;
                        if let Some((privacy, is_placeholder)) = meta
                            && !privacy
                            && !is_placeholder
                            && let Ok(uuid) = uuid::Uuid::parse_str(&oid)
                        {
                            let _ = match cfg_opt {
                                Some(ref cfg) => {
                                    mostro::restore::recover_order_by_id_on(uuid, cfg).await
                                }
                                None => mostro::recover_order_by_id(uuid).await,
                            };
                        }
                        if !sync_guard.is_stale(stamp) {
                            toast.info(
                                "Trade state synced".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(2)),
                            );
                            syncing_state.set(false);
                        }
                    });
                },
                RefreshIcon {
                    class: if *syncing_state.read() {
                        "w-3.5 h-3.5 animate-spin".to_string()
                    } else {
                        "w-3.5 h-3.5".to_string()
                    },
                }
                span { class: "hidden min-[400px]:inline",
                    if *syncing_state.read() { "Syncing…" } else { "Sync" }
                }
            }
            if let Some(st) = header_status_badge {
                TradeStatusBadge { status: st }
            }
        }
    };

    let has_trade = trade.is_some();

    rsx! {
        div { class: "bg-background",
            MostroHeader {
                back_to: Some(crate::route_paths::mostro_my_trades().into()),
                title: Some("Trade Workspace".to_string()),
                subtitle: Some(short_order_id),
                right_extra: Some(right_extra),
            }

            // Sticky mobile Trade | Chat bar right below compact 52px header
            // (and cleared below the mobile warning dock via CSS variable).
            if has_trade && *crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                div { class: "lg:hidden sticky top-[52px] z-20 bg-background/95 backdrop-blur-md border-b border-border/70 px-3 py-2 mt-[var(--shell-warning-dock-height,0px)]",
                    div { class: "flex rounded-xl border border-border overflow-hidden text-xs bg-card",
                        button {
                            r#type: "button",
                            class: if *mobile_pane.read() == MobilePane::Trade {
                                "flex-1 py-2 font-semibold bg-primary text-primary-foreground cursor-pointer"
                            } else {
                                "flex-1 py-2 text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| mobile_pane.set(MobilePane::Trade),
                            "Trade"
                        }
                        button {
                            r#type: "button",
                            class: if *mobile_pane.read() == MobilePane::Chat {
                                "flex-1 py-2 font-semibold bg-primary text-primary-foreground border-l border-border cursor-pointer inline-flex items-center justify-center gap-1.5"
                            } else {
                                "flex-1 py-2 text-muted-foreground hover:text-foreground border-l border-border cursor-pointer inline-flex items-center justify-center gap-1.5"
                            },
                            onclick: move |_| mobile_pane.set(MobilePane::Chat),
                            span { "Chat ({peer_msgs_count + solver_msgs_count})" }
                            if total_unread_chat > 0 {
                                span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-emerald-500 text-white tabular-nums",
                                    "{total_unread_chat}"
                                }
                            }
                        }
                    }
                }
            }

            div {
                class: if has_trade && *crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                    "max-w-5xl mx-auto px-3 sm:px-4 py-4"
                } else {
                    "max-w-5xl mx-auto px-3 sm:px-4 py-4 pt-[var(--shell-warning-dock-height,0px)] lg:pt-4"
                },
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else {
                div { class: "space-y-4",
                    if let Some(t) = trade {
                        // 2-column flat desktop split workspace
                        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 items-start",
                            // LEFT COLUMN: Next-Step Hero, Trade Details, Active Escrow/Actions, Payout Proof, Progress
                            div {
                                class: if *mobile_pane.read() == MobilePane::Trade {
                                    "lg:col-span-7 space-y-4"
                                } else {
                                    "hidden lg:block lg:col-span-7 space-y-4"
                                },

                                // Hero Next-Step Guidance Banner (canonical state machine)
                                {
                                    use nostrblue_mostro::next_step::NextStepTone;
                                    let now_s = crate::platform::timestamp::now_secs() as i64;
                                    let step = t.next_step(now_s, requires_payer_decl);
                                    let step_title = step.short_label();
                                    let step_guidance = step.guidance();
                                    let (hero_cls, icon_cls, tone) = match step.tone() {
                                        NextStepTone::ActionRequired => (
                                            "border-primary/40 bg-primary/8 text-foreground",
                                            "bg-primary/15 text-primary",
                                            NextStepTone::ActionRequired,
                                        ),
                                        NextStepTone::Urgent => (
                                            "border-amber-500/45 bg-amber-500/10 text-foreground",
                                            "bg-amber-500/20 text-amber-700 dark:text-amber-300",
                                            NextStepTone::Urgent,
                                        ),
                                        NextStepTone::Dispute => (
                                            "border-destructive/45 bg-destructive/10 text-foreground",
                                            "bg-destructive/15 text-destructive",
                                            NextStepTone::Dispute,
                                        ),
                                        NextStepTone::Completed => (
                                            "border-emerald-500/40 bg-emerald-500/10 text-foreground",
                                            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                                            NextStepTone::Completed,
                                        ),
                                        NextStepTone::Waiting => (
                                            "border-border bg-card text-foreground",
                                            "bg-muted text-muted-foreground",
                                            NextStepTone::Waiting,
                                        ),
                                        NextStepTone::Closed => (
                                            "border-border/80 bg-muted/30 text-foreground",
                                            "bg-muted text-muted-foreground",
                                            NextStepTone::Closed,
                                        ),
                                    };
                                    rsx! {
                                        div { class: "p-4 rounded-2xl border {hero_cls} flex items-start gap-3",
                                            div { class: "w-9 h-9 rounded-xl flex items-center justify-center shrink-0 {icon_cls}",
                                                match tone {
                                                    NextStepTone::Dispute | NextStepTone::Urgent => rsx! {
                                                        AlertTriangleIcon { class: "w-4.5 h-4.5".to_string() }
                                                    },
                                                    NextStepTone::ActionRequired => rsx! {
                                                        BoltIcon { class: "w-4.5 h-4.5".to_string() }
                                                    },
                                                    NextStepTone::Completed => rsx! {
                                                        CheckCircleIcon { class: "w-4.5 h-4.5".to_string() }
                                                    },
                                                    NextStepTone::Waiting | NextStepTone::Closed => rsx! {
                                                        ClockIcon { class: "w-4.5 h-4.5".to_string() }
                                                    },
                                                }
                                            }
                                            div { class: "min-w-0 space-y-0.5",
                                                p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                                    if step.is_user_action() { "Your Turn" } else { "Current Step" }
                                                }
                                                h2 { class: "text-sm font-bold text-foreground", "{step_title}" }
                                                p { class: "text-xs text-muted-foreground leading-relaxed", "{step_guidance}" }
                                            }
                                        }
                                    }
                                }

                                // Flat Summary Card
                                div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
                                    div { class: "grid grid-cols-2 sm:grid-cols-4 gap-3 text-sm tabular-nums",
                                        div {
                                            p { class: "text-[11px] uppercase tracking-wider text-muted-foreground", "Side" }
                                            p { class: "mt-0.5",
                                                span {
                                                    class: if t.is_buyer() {
                                                        "inline-flex px-2 py-0.5 rounded-full text-xs font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                                    } else {
                                                        "inline-flex px-2 py-0.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                                    },
                                                    if t.is_buyer() { "Buying BTC" } else { "Selling BTC" }
                                                }
                                            }
                                        }
                                        div {
                                            p { class: "text-[11px] uppercase tracking-wider text-muted-foreground",
                                                if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
                                                    "Scruple"
                                                } else {
                                                    "Fiat"
                                                }
                                            }
                                            p { class: "font-semibold mt-0.5",
                                                if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
                                                    "{nostrblue_mostro::scruple::format_xsl_display(&t.fiat_amount)}"
                                                } else {
                                                    "{t.fiat_amount} {t.fiat_code}"
                                                }
                                            }
                                        }
                                        div {
                                            p { class: "text-[11px] uppercase tracking-wider text-muted-foreground", "Bitcoin" }
                                            p { class: "font-semibold mt-0.5",
                                                if let Some(sats) = t.display_sats() {
                                                    "{crate::utils::format::format_sats_with_separator(sats.max(0) as u64)} sats"
                                                } else {
                                                    "Market quote"
                                                }
                                            }
                                        }
                                        div {
                                            p { class: "text-[11px] uppercase tracking-wider text-muted-foreground", "Role" }
                                            p { class: "font-semibold capitalize mt-0.5", "{t.role.as_str()}" }
                                        }
                                    }
                                    if !t.payment_methods.is_empty() {
                                        div { class: "flex flex-wrap gap-1.5 pt-2 border-t border-border/60",
                                            for pm in &t.payment_methods {
                                                span { class: "px-2 py-0.5 text-xs bg-muted rounded", "{pm}" }
                                            }
                                        }
                                    }
                                    if let Some(ref cpk) = t.counterparty_pubkey {
                                        {
                                            let profile = crate::stores::profiles::get_profile_tracked(cpk);
                                            if profile.is_none() {
                                                crate::stores::profiles::queue_profile_request(cpk.clone());
                                            }
                                            let display_name = profile
                                                .as_ref()
                                                .and_then(crate::stores::profiles::display_name_or_name)
                                                .unwrap_or_else(|| {
                                                    crate::utils::format::format_npub_short(cpk)
                                                });
                                            rsx! {
                                                div { class: "pt-2 border-t border-border/60 flex items-center justify-between gap-2 flex-wrap",
                                                    div { class: "text-xs",
                                                        span { class: "text-muted-foreground", {format!("{}: ", i18n::tr("mostro.counterparty"))} }
                                                        span { class: "font-medium", "{display_name}" }
                                                    }
                                                    if let Some(ref rep) = t.counterparty_reputation {
                                                        div { class: "inline-flex items-center gap-1.5 px-2.5 py-1 bg-accent/40 rounded-xl text-xs tabular-nums",
                                                            if rep.reviews > 0 {
                                                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                                                span { class: "font-semibold", "{rep.rating:.2}" }
                                                                span { class: "text-muted-foreground", "({rep.reviews} reviews · {rep.days}d)" }
                                                            } else {
                                                                span { class: "text-muted-foreground", "New trader (0 reviews · {rep.days}d)" }
                                                            }
                                                        }
                                                    } else {
                                                        crate::components::mostro::reputation_card::ReputationCard {
                                                            pubkey_hex: cpk.clone(),
                                                            loading: *rating_loading.read(),
                                                            privacy_mode: t.privacy_mode,
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if t.child_order_id.is_some() || t.parent_order_id.is_some() {
                                        div { class: "pt-2 border-t border-border/60 flex flex-wrap gap-2 text-xs",
                                            if let Some(ref parent_id) = t.parent_order_id {
                                                {
                                                    let short_p = nostrblue_protocol::format::truncate_mid(parent_id, 6, 4, "…");
                                                    rsx! {
                                                        Link {
                                                            to: crate::route_paths::mostro_trade_detail(&(parent_id.clone())),
                                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-muted/50 hover:bg-accent text-foreground font-mono text-[11px] transition",
                                                            "← Parent slice {short_p}"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref child_id) = t.child_order_id {
                                                {
                                                    let short_c = nostrblue_protocol::format::truncate_mid(child_id, 6, 4, "…");
                                                    rsx! {
                                                        Link {
                                                            to: crate::route_paths::mostro_trade_detail(&(child_id.clone())),
                                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-primary/30 bg-primary/10 hover:bg-primary/15 text-primary font-mono text-[11px] transition",
                                                            "Next slice {short_c} →"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Multi-daemon hosted notice: trade actions route safely to this trade's
                                // pinned daemon (`resolve_daemon_for_trade`), and the user can also switch
                                // active browsing context preserving the trade's snapshotted `daemon_relays`.
                                if daemon_mismatch {
                                    {
                                        let target_pk = t.daemon_pubkey.clone();
                                        let snapshotted_relays = t.daemon_relays.clone();
                                        let short_target = crate::utils::format::format_npub_short(&target_pk);
                                        let fallback_relays = node_relays.clone();
                                        rsx! {
                                            div { class: "p-3.5 bg-amber-500/10 border border-amber-500/40 rounded-lg space-y-2.5 text-xs text-amber-800 dark:text-amber-300",
                                                div { class: "space-y-1",
                                                    p { class: "font-semibold", "Different Mostro Daemon Active" }
                                                    p {
                                                        "This trade belongs to daemon "
                                                        code { class: "font-mono", "{short_target}" }
                                                        ", which is not your currently active daemon. Actions are pinned to this trade's daemon, or you can switch back now."
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50",
                                                    disabled: *switching_daemon.read(),
                                                    onclick: move |_| {
                                                        let pk = target_pk.clone();
                                                        let relays = if !snapshotted_relays.is_empty() {
                                                            snapshotted_relays.clone()
                                                        } else {
                                                            crate::stores::mostro::communities::find_by_pubkey(&pk)
                                                                .map(|c| c.relays.iter().map(|r| r.to_string()).collect::<Vec<_>>())
                                                                .filter(|r| !r.is_empty())
                                                                .unwrap_or_else(|| {
                                                                    if fallback_relays.is_empty() {
                                                                        vec!["wss://relay.mostro.network".to_string()]
                                                                    } else {
                                                                        fallback_relays.clone()
                                                                    }
                                                                })
                                                        };
                                                        let label = crate::stores::mostro::communities::find_by_pubkey(&pk)
                                                            .map(|c| c.region.to_string());
                                                        switching_daemon.set(true);
                                                        action_error.set(None);
                                                        spawn(async move {
                                                            match mostro::MostroNodeConfig::new(pk, relays, label) {
                                                                Ok(cfg) => {
                                                                    if let Err(e) = mostro::switch_active_daemon(cfg, None, true).await {
                                                                        action_error.set(Some(format!("Failed to switch daemon: {e}")));
                                                                    } else {
                                                                        toast.info(
                                                                            "Switched daemon".to_string(),
                                                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                                                        );
                                                                    }
                                                                }
                                                                Err(e) => action_error.set(Some(e)),
                                                            }
                                                            switching_daemon.set(false);
                                                        });
                                                    },
                                                    if *switching_daemon.read() { "Switching…" } else { "Switch to this trade's daemon" }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Order expiration countdown (isolated ticking leaf, keyed by order_id + expires_at, `M15`)
                                if let Some(expires) = t.expires_at {
                                    if !t.status.is_terminal() {
                                        for _ in std::iter::once(()) {
                                            OrderExpirationBanner {
                                                key: "{t.order_id}-{expires}",
                                                expires_at: expires,
                                                created_at: t.created_at,
                                            }
                                        }
                                    }
                                }

                                // Phase 10.3: Hold-invoice guardian deadline safety warning on active/disputed Lightning trades.
                                if matches!(t.status, TradeStatus::Active | TradeStatus::FiatSent | TradeStatus::Dispute)
                                    && !trade_daemon_cfg.as_ref().is_some_and(|n| n.is_cashu_escrow())
                                {
                                    if let Some(margin) = trade_daemon_cfg.as_ref().and_then(|n| n.escrow_deadline_margin_blocks) {
                                        if margin > 0 {
                                            {
                                                let approx_mins = margin.saturating_mul(10);
                                                rsx! {
                                                    div { class: "p-2.5 bg-muted/40 border border-border rounded-xl text-[11px] text-muted-foreground",
                                                        "Escrow guardian margin: {margin} Bitcoin blocks (~{approx_mins}m before HTLC expiry). Complete fiat settlement or dispute resolution well ahead of the hold-invoice deadline."
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Maker waiting banner
                                if t.status == TradeStatus::Pending && t.role == TradeRole::Maker {
                                    div { class: "p-3 bg-blue-500/10 border border-blue-500/20 rounded-xl",
                                        p { class: "text-xs text-blue-600 dark:text-blue-400",
                                            "Your order is live on the order book. You'll be notified as soon as a counterparty takes it."
                                        }
                                    }
                                }

                                // Orphan trade discard banner (placeholder still unconfirmed after 30s)
                                if t.status == TradeStatus::Pending && t.is_placeholder() {
                                    {
                                        let _tick = *orphan_tick.read();
                                        let elapsed =
                                            crate::platform::timestamp::now_secs() as i64 - t.created_at;
                                        if elapsed > 30 {
                                            rsx! {
                                                div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-xl space-y-2",
                                                    p { class: "text-xs text-amber-700 dark:text-amber-300",
                                                        "The daemon has not confirmed this trade yet. It may have been rejected or relays may be slow."
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 text-xs font-medium border border-amber-500/40 text-amber-700 dark:text-amber-300 rounded-lg hover:bg-amber-500/20 transition cursor-pointer",
                                                        onclick: move |_| on_action.call(TradeAction::Discard),
                                                        "Discard Unconfirmed Trade"
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                }

                                // Range order info banner (maker only)
                                if t.is_range_order() && t.role == TradeRole::Maker {
                                    {
                                        let (min, max) = (t.min_fiat.unwrap_or(0.0), t.max_fiat.unwrap_or(0.0));
                                        let taken: f64 = t.fiat_amount.parse().unwrap_or(0.0);
                                        let remaining = (max - taken).max(0.0);
                                        let has_more = remaining >= min;
                                        rsx! {
                                            div { class: "p-3 bg-blue-500/10 border border-blue-500/20 rounded-xl text-xs text-blue-700 dark:text-blue-300",
                                                p { class: "font-medium",
                                                    "Range order: {min:.0} – {max:.0} {t.fiat_code}"
                                                }
                                                if has_more {
                                                    p { class: "opacity-85 mt-0.5",
                                                        "Remaining capacity: {remaining:.0} {t.fiat_code}. A fresh child trade key rotates automatically when this slice completes."
                                                    }
                                                } else {
                                                    p { class: "opacity-85 mt-0.5",
                                                        "Fully filled ({taken:.0} {t.fiat_code} taken)."
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Cashu 2-of-3 Escrow panel (Cashu-mode daemons / orders)
                                if crate::stores::mostro::cashu_escrow::is_cashu_trade(&t, trade_daemon_cfg.as_ref()) {
                                    crate::components::mostro::cashu_escrow_panel::CashuEscrowPanel {
                                        trade: t.clone(),
                                        peer_messages: chat.messages.read().clone(),
                                        on_share_in_chat: chat.send,
                                        busy: *action_busy.read(),
                                    }
                                }

                                // Hold invoice panel (Lightning seller escrow OR anti-abuse bond)
                                if let Some(ref invoice) = t.pending_hold_invoice {
                                    if !invoice.starts_with("cashuA")
                                        && !invoice.starts_with("cashuB")
                                        && matches!(
                                            t.status,
                                            TradeStatus::WaitingSellerToPay
                                                | TradeStatus::WaitingMakerBond
                                                | TradeStatus::WaitingTakerBond
                                                | TradeStatus::WaitingBond
                                        )
                                    {
                                        {
                                            let is_bond = t.is_bond_invoice.unwrap_or(matches!(
                                                t.status,
                                                TradeStatus::WaitingMakerBond
                                                    | TradeStatus::WaitingTakerBond
                                                    | TradeStatus::WaitingBond
                                            ));
                                            let is_maker_bond = match t.status {
                                                TradeStatus::WaitingMakerBond => true,
                                                TradeStatus::WaitingTakerBond => false,
                                                _ => t.role == TradeRole::Maker,
                                            };
                                            let is_range = t.is_range_order()
                                                || t.max_fiat
                                                    .is_some_and(|m| m.is_finite() && m > 0.0);
                                            let parsed_fiat = t
                                                .fiat_amount
                                                .trim()
                                                .parse::<f64>()
                                                .ok()
                                                .filter(|&v| v.is_finite() && v > 0.0);
                                            let spot_btc =
                                                crate::services::btc_price::get_btc_price(&t.fiat_code);
                                            let bond_notional_sats = if is_bond {
                                                nostrblue_mostro::resolve_mostro_bond_notional_sats(
                                                    nostrblue_mostro::BondNotionalInput {
                                                        is_maker: is_maker_bond,
                                                        is_range,
                                                        fixed_price_sats: t
                                                            .fixed_price_sats
                                                            .and_then(|s| u64::try_from(s).ok())
                                                            .filter(|&s| s > 0),
                                                        sats_amount: t
                                                            .sats_amount
                                                            .and_then(|s| u64::try_from(s).ok())
                                                            .filter(|&s| s > 0),
                                                        fiat_amount: parsed_fiat,
                                                        max_fiat: t
                                                            .max_fiat
                                                            .filter(|&m| m.is_finite() && m > 0.0),
                                                        premium: t.premium,
                                                        spot_btc_price: spot_btc,
                                                    },
                                                )
                                            } else {
                                                None
                                            };
                                            rsx! {
                                                HoldInvoicePanel {
                                                    invoice: invoice.clone(),
                                                    updated_at: Some(t.updated_at),
                                                    is_bond,
                                                    expected_order_sats: if is_bond {
                                                        None
                                                    } else {
                                                        t.sats_amount
                                                            .or(t.seller_total_sats)
                                                            .and_then(|s| u64::try_from(s).ok())
                                                            .filter(|&s| s > 0)
                                                    },
                                                    bond_notional_sats,
                                                    daemon_config: trade_daemon_cfg.clone(),
                                                }
                                            }
                                        }
                                    }
                                }

                                // Dedicated Scruple (XSL / ℈) On-Chain Settlement panel
                                if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
                                    crate::components::mostro::scruple_settlement_panel::ScrupleSettlementPanel {
                                        trade: t.clone(),
                                        peer_messages: chat.messages.read().clone(),
                                        on_share_in_chat: chat.send,
                                        on_mark_fiat_sent: move |_| on_action.call(TradeAction::FiatSent),
                                        on_guard_change: move |g| scruple_guard.set(g),
                                        busy: *action_busy.read(),
                                    }
                                }

                                // Primary Actions Panel (actions route cleanly to `resolve_daemon_for_trade`)
                                TradeActionPanel {
                                    trade: t.clone(),
                                    on_action: on_action,
                                    busy: *action_busy.read(),
                                    scruple_release_warning: if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
                                        scruple_guard.read().release_warning_message()
                                    } else {
                                        None
                                    },
                                    action_error: action_error.read().clone(),
                                    requires_payer_declaration: requires_payer_decl,
                                }

                                // Payer anti-triangulation declaration & seller verification (mostro v0.20.5)
                                crate::components::mostro::payer_verification_panel::PayerVerificationPanel {
                                    trade: t.clone(),
                                    peer_messages: chat.messages.read().clone(),
                                    on_share_in_chat: Some(chat.send),
                                }

                                // Maker pre-trade pubkey rotation (Pending / WaitingTakerBond in Reputation mode)
                                if t.role == TradeRole::Maker
                                    && !t.privacy_mode
                                    && !t.is_placeholder()
                                    && matches!(t.status, TradeStatus::Pending | TradeStatus::WaitingTakerBond)
                                {
                                    div { class: "p-3 bg-card border border-border rounded-xl flex items-center justify-between gap-3 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-medium text-foreground", "Pre-Trade Key Rotation" }
                                            p { class: "text-[11px] text-muted-foreground",
                                                "Rotate your maker trade pubkey on the daemon before a taker locks escrow."
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 border border-border rounded-lg text-xs font-medium hover:bg-accent transition disabled:opacity-50 shrink-0 cursor-pointer",
                                            disabled: *rotating_key.read() || *action_busy.read(),
                                            onclick: {
                                                let oid = t.order_id.clone();
                                                move |_| {
                                                    let oid = oid.clone();
                                                    rotating_key.set(true);
                                                    action_error.set(None);
                                                    spawn(async move {
                                                        match mostro::trade_actions::rotate_maker_trade_pubkey(&oid).await {
                                                            Ok(new_pk) => {
                                                                toast.info(
                                                                    "Trade key rotated".to_string(),
                                                                    ToastOptions::new()
                                                                        .description(format!(
                                                                            "Confirmed new pubkey {}…",
                                                                            &new_pk[..new_pk.len().min(12)]
                                                                        ))
                                                                        .duration(Duration::from_secs(4)),
                                                                );
                                                            }
                                                            Err(e) => action_error.set(Some(e)),
                                                        }
                                                        rotating_key.set(false);
                                                    });
                                                }
                                            },
                                            if *rotating_key.read() { "Rotating…" } else { "Rotate Key" }
                                        }
                                    }
                                }

                                if *action_busy.read() {
                                    div { class: "flex items-center justify-center gap-2 py-2 text-xs text-muted-foreground",
                                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                        "Waiting for daemon response…"
                                    }
                                }

                                // Verifiable Payout Proof receipt (mostro-core 0.18.0)
                                if t.status == TradeStatus::Success {
                                    if let Some(ref proof) = t.payout_proof {
                                        {
                                            let lnd_nets = trade_daemon_cfg
                                                .as_ref()
                                                .map(|c| c.lnd_networks.clone())
                                                .unwrap_or_default();
                                            let fee_rate = trade_daemon_cfg
                                                .as_ref()
                                                .and_then(|c| c.fee)
                                                .filter(|f| f.is_finite() && *f >= 0.0 && *f <= 0.5);
                                            let expected_net_sats =
                                                t.effective_buyer_payout_sats(fee_rate);
                                            rsx! {
                                                PayoutProofCard {
                                                    proof: proof.clone(),
                                                    my_payout_invoice: t.my_payout_invoice.clone(),
                                                    expected_trade_net_sats: expected_net_sats,
                                                    lnd_networks: lnd_nets,
                                                }
                                            }
                                        }
                                    }
                                }

                                // Progress timeline
                                TradeTimeline { trade: t.clone() }
                            }

                            // RIGHT COLUMN: Sticky Peer Chat / Solver Dispute Chat
                            div {
                                class: if *mobile_pane.read() == MobilePane::Chat {
                                    "lg:col-span-5 space-y-3 lg:sticky lg:top-20"
                                } else {
                                    "hidden lg:block lg:col-span-5 space-y-3 lg:sticky lg:top-20"
                                },

                                if t.solver_pubkey.is_some() {
                                    {
                                        let peer_unread = chat_read_state::unread_count_for(
                                            &t.order_id,
                                            chat_read_state::PEER,
                                        );
                                        let fallback_id = format!("order-{}", t.order_id);
                                        let solver_unread = chat_read_state::unread_count_for(
                                            &fallback_id,
                                            chat_read_state::DISPUTE,
                                        ) + t
                                            .dispute_id
                                            .as_deref()
                                            .filter(|d| *d != fallback_id)
                                            .map(|d| {
                                                chat_read_state::unread_count_for(
                                                    d,
                                                    chat_read_state::DISPUTE,
                                                )
                                            })
                                            .unwrap_or(0);
                                        rsx! {
                                            div { class: "flex rounded-xl border border-border overflow-hidden text-xs bg-card",
                                                button {
                                                    r#type: "button",
                                                    class: if *active_chat_tab.read() == ChatTab::Peer {
                                                        "flex-1 py-2 font-semibold bg-accent text-foreground cursor-pointer inline-flex items-center justify-center gap-1.5"
                                                    } else {
                                                        "flex-1 py-2 text-muted-foreground hover:text-foreground cursor-pointer inline-flex items-center justify-center gap-1.5"
                                                    },
                                                    onclick: move |_| active_chat_tab.set(ChatTab::Peer),
                                                    span { "Counterparty Chat ({peer_msgs_count})" }
                                                    if peer_unread > 0 {
                                                        span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-primary text-primary-foreground tabular-nums",
                                                            "{peer_unread}"
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if *active_chat_tab.read() == ChatTab::Solver {
                                                        "flex-1 py-2 font-semibold bg-amber-500/20 text-amber-700 dark:text-amber-300 border-l border-border cursor-pointer inline-flex items-center justify-center gap-1.5"
                                                    } else {
                                                        "flex-1 py-2 text-muted-foreground hover:text-foreground border-l border-border cursor-pointer inline-flex items-center justify-center gap-1.5"
                                                    },
                                                    onclick: move |_| active_chat_tab.set(ChatTab::Solver),
                                                    span { "Solver Chat ({solver_msgs_count})" }
                                                    if solver_unread > 0 {
                                                        span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-amber-600 text-white tabular-nums",
                                                            "{solver_unread}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if *active_chat_tab.read() == ChatTab::Peer || t.solver_pubkey.is_none() {
                                    {
                                        let chat_locked = t.counterparty_pubkey.is_none();
                                        let shared_key_hex = shared_key.as_ref().map(|sk| sk.to_hex());
                                        rsx! {
                                            EncryptedChat {
                                                flavor: ChatFlavor::Trade,
                                                title_override: Some("Counterparty Chat".to_string()),
                                                header_badge: Some("E2E · NIP-44".to_string()),
                                                room_key: Some(format!("trade:{}", t.order_id)),
                                                messages: chat.messages.read().clone(),
                                                locked: chat_locked,
                                                on_send: chat.send,
                                                on_upload_file: chat.upload_file,
                                                shared_key_hex: shared_key_hex,
                                                uploading: *chat.uploading.read(),
                                                upload_error: chat.upload_error.read().clone(),
                                                has_pending_attachment: *chat.has_pending_attachment.read(),
                                                on_retry_attachment: Some(chat.retry_pending_attachment),
                                            }
                                        }
                                    }
                                } else {
                                    {
                                        let dispute_locked = admin_shared_key.is_none()
                                            || !matches!(t.status, TradeStatus::Dispute);
                                        let admin_sk_hex =
                                            admin_shared_key.as_ref().map(|sk| sk.to_hex());
                                        let solver_is_serbero = match (
                                            t.solver_pubkey.as_deref(),
                                            serbero_pubkey.as_deref(),
                                        ) {
                                            (Some(sp), Some(serb)) => {
                                                sp.eq_ignore_ascii_case(serb)
                                            }
                                            _ => false,
                                        };
                                        let (solver_title, solver_badge) = if solver_is_serbero {
                                            (
                                                "Serbero Dispute Assistant".to_string(),
                                                Some("Serbero AI · E2E".to_string()),
                                            )
                                        } else {
                                            (
                                                "Solver Dispute Chat".to_string(),
                                                Some("Human Solver · E2E".to_string()),
                                            )
                                        };
                                        rsx! {
                                            EncryptedChat {
                                                flavor: ChatFlavor::Dispute,
                                                title_override: Some(solver_title),
                                                header_badge: solver_badge,
                                                room_key: Some(format!("dispute:{}", t.dispute_id.as_deref().unwrap_or(&t.order_id))),
                                                is_serbero: solver_is_serbero,
                                                messages: dispute_chat.messages.read().clone(),
                                                locked: dispute_locked,
                                                on_send: dispute_chat.send,
                                                on_upload_file: dispute_chat.upload_file,
                                                shared_key_hex: admin_sk_hex,
                                                uploading: *dispute_chat.uploading.read(),
                                                upload_error: dispute_chat.upload_error.read().clone(),
                                                has_pending_attachment: *dispute_chat.has_pending_attachment.read(),
                                                on_retry_attachment: Some(dispute_chat.retry_pending_attachment),
                                            }
                                            // Phase 10.5: Consent-gated read-only trade chat sharing with solver
                                            if t.status == TradeStatus::Dispute && shared_key.is_some() && !dispute_locked {
                                                div { class: "p-3 rounded-lg bg-card border border-border flex items-center justify-between gap-2 text-xs",
                                                    div { class: "min-w-0",
                                                        p { class: "font-medium", "Observer Mode (Trade Chat)" }
                                                        p { class: "text-[11px] text-muted-foreground",
                                                            "Optionally let the solver read your buyer↔seller trade chat and attachments."
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2.5 py-1.5 rounded-lg border border-border hover:bg-accent font-medium shrink-0",
                                                        onclick: move |_| show_share_chat_confirm.set(true),
                                                        "Share Read-Only"
                                                    }
                                                }
                                            }
                                            if *show_share_chat_confirm.read() {
                                                if let Some(ref peer_sk) = shared_key {
                                                    {
                                                        let share_payload = nostrblue_mostro::observer::format_observer_key_share_from_shared(peer_sk);
                                                        let send_to_solver = dispute_chat.send;
                                                        rsx! {
                                                            ConfirmModal {
                                                                title: "Share Trade Chat With Solver?".to_string(),
                                                                message: "This sends your trade's read-only conversation key (K_conv) over your encrypted solver chat so the solver can decrypt your buyer↔seller messages in Observer Mode. They cannot derive your signing key or send messages into the trade chat, and you should only share this with a trusted assigned solver.".to_string(),
                                                                confirm_text: Some("Share Read-Only Key".to_string()),
                                                                destructive: false,
                                                                on_confirm: move |_| {
                                                                    if let Ok(ref payload) = share_payload {
                                                                        send_to_solver.call(payload.clone());
                                                                        toast.info(
                                                                            "Shared read-only chat key".to_string(),
                                                                            ToastOptions::new()
                                                                                .description("Sent read-only K_conv observer key to the assigned solver.")
                                                                                .duration(Duration::from_secs(4)),
                                                                        );
                                                                    }
                                                                    show_share_chat_confirm.set(false);
                                                                },
                                                                on_cancel: move |_| show_share_chat_confirm.set(false),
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
                    } else {
                        {
                            let oid_recover = order_id.clone();
                            rsx! {
                                div { class: "p-8 text-center bg-card border border-border rounded-lg space-y-4",
                                    h3 { class: "text-lg font-semibold", "Trade not found locally" }
                                    p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                        "No local record exists for this trade ID. If you own this order on the configured daemon, you can recover it directly."
                                    }
                                    div { class: "flex flex-wrap gap-2 justify-center",
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 border border-border rounded-xl hover:bg-accent transition disabled:opacity-50 text-sm font-medium cursor-pointer",
                                            disabled: *recovering.read()
                                                || crate::stores::mostro::is_restore_in_progress(),
                                            onclick: move |_| {
                                                let oid = oid_recover.clone();
                                                let stamp = recover_guard.bump();
                                                spawn(async move {
                                                    let uuid = match uuid::Uuid::parse_str(&oid) {
                                                        Ok(u) => u,
                                                        Err(_) => {
                                                            if !recover_guard.is_stale(stamp) {
                                                                toast.error(
                                                                    "Cannot recover".to_string(),
                                                                    ToastOptions::new()
                                                                        .description("Order id is not a valid UUID.")
                                                                        .duration(Duration::from_secs(4)),
                                                                );
                                                            }
                                                            return;
                                                        }
                                                    };
                                                    recovering.set(true);
                                                    let res = mostro::recover_order_by_id(uuid).await;
                                                    if recover_guard.is_stale(stamp) {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok(1) => {
                                                            toast.success(
                                                                "Order recovered".to_string(),
                                                                ToastOptions::new()
                                                                    .description("Restored your trade record from the daemon.")
                                                                    .duration(Duration::from_secs(3)),
                                                            );
                                                        }
                                                        Ok(_) => {
                                                            toast.error(
                                                                "Not found".to_string(),
                                                                ToastOptions::new()
                                                                    .description("The daemon has no record of you owning this order.")
                                                                    .duration(Duration::from_secs(5)),
                                                            );
                                                        }
                                                        Err(e) => {
                                                            toast.error(
                                                                "Recovery failed".to_string(),
                                                                ToastOptions::new()
                                                                    .description(e)
                                                                    .duration(Duration::from_secs(6)),
                                                            );
                                                        }
                                                    }
                                                    recovering.set(false);
                                                });
                                            },
                                            if *recovering.read() { "Recovering…" } else { "Recover from Daemon" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer",
                                            onclick: move |_| {
                                                let _ = nav.push(crate::route_paths::mostro_home());
                                            },
                                            "Back to Order Book"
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
