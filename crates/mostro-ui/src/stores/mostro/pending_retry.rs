//! Stashed order command for 1-click retry after `CantDo::InvalidTradeIndex`
//! triggers an automatic `LastTradeIndex` sync.

use crate::stores::mostro::take::{take_order, TakeRequest};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::utils::nip69::P2POrder;
use dioxus::prelude::*;
use mostro_core::order::{Kind as MostroKind, SmallOrder, Status as MostroStatus};
use mostro_core::prelude::{Action as MostroAction, Payload as MostroPayload};
use nostr::prelude::{Filter, Kind};
use std::time::Duration;

/// Maximum lifetime (seconds) for a stashed retry intent before it expires.
const RETRY_TTL_SECS: i64 = 300;

/// What the user attempted right before the daemon returned `InvalidTradeIndex`.
#[derive(Clone, Debug, PartialEq)]
pub enum PendingRetryIntent {
    NewOrder {
        kind: String,
        fiat_code: String,
        fiat_amount: i64,
        min_amount: Option<i64>,
        max_amount: Option<i64>,
        sats_amount: i64,
        premium: i64,
        payment_method: String,
        buyer_invoice: Option<String>,
        expires_at: Option<i64>,
        cashu_mint_url: Option<String>,
    },
    TakeOrder {
        order: Box<P2POrder>,
        fiat_amount_override: Option<f64>,
        buyer_invoice: Option<String>,
    },
}

impl PendingRetryIntent {
    pub fn summary(&self) -> String {
        match self {
            Self::NewOrder {
                kind,
                fiat_code,
                fiat_amount,
                min_amount,
                max_amount,
                ..
            } => {
                let amt = match (min_amount, max_amount) {
                    (Some(mn), Some(mx)) => format!("{mn}–{mx} {fiat_code}"),
                    _ => format!("{fiat_amount} {fiat_code}"),
                };
                format!("New {kind} order ({amt})")
            }
            Self::TakeOrder {
                order,
                fiat_amount_override,
                ..
            } => {
                let amt = fiat_amount_override
                    .map(|v| format!("{v:.0} {}", order.currency))
                    .unwrap_or_else(|| order.fiat_amount.display(&order.currency));
                format!("Take {} order ({amt})", order.order_type)
            }
        }
    }
}

/// Active stashed retry state surfaced in a 1-click banner once `InvalidTradeIndex`
/// fires and `LastTradeIndex` arrives.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRetryState {
    pub intent: PendingRetryIntent,
    pub daemon_pubkey: String,
    /// Becomes `true` only once the daemon returns `CantDo::InvalidTradeIndex`.
    pub active: bool,
    pub synced: bool,
    pub created_at: i64,
}

/// Reactive stashed intent waiting for (or ready after) a `LastTradeIndex` sync.
pub static PENDING_TRADE_RETRY: GlobalSignal<Option<PendingRetryState>> = Signal::global(|| None);

/// Record an outgoing order/take attempt passively (hidden until `InvalidTradeIndex`).
pub fn record_attempt(intent: PendingRetryIntent, daemon_pubkey: String) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    *PENDING_TRADE_RETRY.write() = Some(PendingRetryState {
        intent,
        daemon_pubkey,
        active: false,
        synced: false,
        created_at: now,
    });
}

/// Stash an order command that already failed with `InvalidTradeIndex` (immediately visible).
pub fn stash(intent: PendingRetryIntent, daemon_pubkey: String) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    *PENDING_TRADE_RETRY.write() = Some(PendingRetryState {
        intent,
        daemon_pubkey,
        active: true,
        synced: false,
        created_at: now,
    });
}

/// Promote a passively recorded attempt to an active retry prompt when
/// `CantDo::InvalidTradeIndex` arrives from the daemon.
pub fn activate() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    let mut guard = PENDING_TRADE_RETRY.write();
    if let Some(ref mut state) = *guard {
        if now - state.created_at > RETRY_TTL_SECS {
            *guard = None;
        } else {
            state.active = true;
        }
    }
}

/// Mark a stashed retry intent as ready to execute once `LastTradeIndex` sync completes.
pub fn mark_synced() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let now = crate::platform::timestamp::now_secs() as i64;
    let mut guard = PENDING_TRADE_RETRY.write();
    if let Some(ref mut state) = *guard {
        if now - state.created_at > RETRY_TTL_SECS {
            *guard = None;
        } else if state.active {
            state.synced = true;
        }
    }
}

/// Read the active retry state for the current daemon (dropping expired or inactive entries).
pub fn current_for_daemon(daemon_pubkey: &str) -> Option<PendingRetryState> {
    let now = crate::platform::timestamp::now_secs() as i64;
    let state = PENDING_TRADE_RETRY.read().clone()?;
    if !state.active
        || now - state.created_at > RETRY_TTL_SECS
        || !state.daemon_pubkey.eq_ignore_ascii_case(daemon_pubkey)
    {
        return None;
    }
    Some(state)
}

/// Clear any stashed retry state (called on dismiss, completion, daemon switch, or logout).
pub fn clear() {
    if dioxus::core::Runtime::try_current().is_some() {
        *PENDING_TRADE_RETRY.write() = None;
    }
}

/// Re-execute the stashed `TakeOrder` or `NewOrder` intent using the freshly
/// synced trade index, returning the resulting `order_id` for navigation.
pub async fn execute_retry() -> Result<String, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    // Validate transient preconditions BEFORE consuming `PENDING_TRADE_RETRY`
    // so a temporary rejection (restore in progress, maintenance, daemon switch)
    // never permanently discards the stashed retry (`L3`).
    let snapshot = PENDING_TRADE_RETRY
        .peek()
        .clone()
        .ok_or_else(|| "No pending order retry available.".to_string())?;
    if super::restore::is_restore_in_progress() {
        return Err(
            "Session restore in progress — please wait a few seconds before retrying.".to_string(),
        );
    }
    let node =
        super::node_config::try_get().ok_or_else(|| "Mostro node not configured.".to_string())?;
    if !snapshot.daemon_pubkey.is_empty()
        && !node.pubkey.eq_ignore_ascii_case(&snapshot.daemon_pubkey)
    {
        return Err(
            "Active daemon changed since this order was stashed. Switch back or recreate the order."
                .to_string(),
        );
    }
    if node.is_unsupported_protocol() {
        return Err(
            "This daemon advertises an unsupported Mostro protocol version. Switch to a protocol v2 daemon."
                .to_string(),
        );
    }
    if node.maintenance_mode {
        return Err(
            "This daemon is currently in maintenance mode and is not accepting orders.".to_string(),
        );
    }

    let state = PENDING_TRADE_RETRY
        .write()
        .take()
        .ok_or_else(|| "No pending order retry available.".to_string())?;

    match state.intent {
        PendingRetryIntent::TakeOrder {
            order,
            fiat_amount_override,
            buyer_invoice,
        } => {
            let res = take_order(TakeRequest {
                order: *order,
                buyer_invoice,
                fiat_amount_override,
            })
            .await?;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Session changed during order retry.".to_string());
            }
            Ok(res.order_id)
        }
        PendingRetryIntent::NewOrder {
            kind,
            fiat_code,
            fiat_amount,
            min_amount,
            max_amount,
            sats_amount,
            premium,
            payment_method,
            buyer_invoice,
            expires_at,
            cashu_mint_url,
        } => {
            let node_pk = super::helpers::parse_node_pubkey(&node.pubkey)?;
            let (trade_keys, trade_index_used, is_privacy_trade) =
                super::keys::allocate_next_protocol_trade_keys_with_mode()?;
            let k = super::keys::try_get().ok_or("Mostro keys not initialized.")?;
            let identity_keys = k
                .signing_identity_keys(&trade_keys, is_privacy_trade)
                .clone();
            drop(k);

            let mostro_kind = if kind.eq_ignore_ascii_case("buy") {
                MostroKind::Buy
            } else {
                MostroKind::Sell
            };
            let mut order = SmallOrder::new(
                None,
                Some(mostro_kind),
                Some(MostroStatus::Pending),
                sats_amount,
                fiat_code.clone(),
                min_amount,
                max_amount,
                fiat_amount,
                payment_method.clone(),
                premium,
                None,
                None,
                buyer_invoice,
                Some(0),
                expires_at,
            );
            order.cashu_mint_url = cashu_mint_url.clone();
            let message = super::flow::new_order(is_privacy_trade, order, trade_index_used);
            let req_id = message.get_inner_message_kind().request_id;
            let placeholder_id = if is_privacy_trade {
                format!("maker-priv-{}", req_id.unwrap_or(0))
            } else {
                format!("maker-{trade_index_used}")
            };
            let fiat_display = match (min_amount, max_amount) {
                (Some(mn), Some(mx)) => format!("{mn}-{mx}"),
                _ => fiat_amount.to_string(),
            };
            let methods: Vec<String> = payment_method
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mut trade = super::trade_store::Trade::new_pending(
                placeholder_id.clone(),
                String::new(),
                String::new(),
                super::trade_store::TradeRole::Maker,
                format!("{mostro_kind}"),
                fiat_display,
                fiat_code.clone(),
                if sats_amount > 0 { Some(sats_amount) } else { None },
                premium as f64,
                methods,
                Some(trade_index_used),
            );
            trade.my_trade_pubkey = Some(trade_keys.public_key().to_hex());
            trade.last_request_id = req_id;
            trade.privacy_mode = is_privacy_trade;
            trade.min_fiat = min_amount.map(|v| v as f64);
            trade.max_fiat = max_amount.map(|v| v as f64);
            trade.expires_at = expires_at;
            trade.daemon_pubkey = node.pubkey.clone();
            trade.daemon_relays = node.relays.clone();
            trade.cashu_mint_url = cashu_mint_url;
            super::trade_store::upsert(trade);
            super::creation_ledger::append(super::creation_ledger::CreationLedgerEntry {
                order_id: placeholder_id.clone(),
                role: super::trade_store::TradeRole::Maker,
                kind: format!("{mostro_kind}"),
                trade_index: Some(trade_index_used),
                privacy_mode: is_privacy_trade,
                my_trade_pubkey: Some(trade_keys.public_key().to_hex()),
                daemon_pubkey: node.pubkey.clone(),
                created_at: crate::platform::timestamp::now_secs() as i64,
                confirmed: false,
            });

            super::client::ensure_node_relays_connected().await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Session changed during order retry.".to_string());
            }
            let pow = super::client::resolve_effective_pow(&node, node_pk).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Session changed during order retry.".to_string());
            }

            // Subscribe BEFORE sending (`C8`) so fast daemon ACKs (`NewOrder`,
            // `PayBondInvoice`, `CantDo`) are captured immediately.
            let reply_watch = if let Some(client) = crate::stores::nostr_client::get_client() {
                let sub_filter = super::client::active_trade_filter_for_daemon(
                    node_pk,
                    &[trade_keys.public_key()],
                );
                let sub_targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = node
                    .relays
                    .iter()
                    .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                    .map(|url| (url, vec![sub_filter.clone()]))
                    .collect();
                if sub_targets.is_empty() {
                    None
                } else {
                    ReqWatcher::open(
                        client,
                        SubTarget::Targeted(sub_targets),
                        None,
                        "mostro pending_retry new_order",
                    )
                    .await
                    .ok()
                }
            } else {
                None
            };
            if !crate::stores::auth_store::session_current(session_gen) {
                if let Some(w) = reply_watch {
                    w.close().await;
                }
                return Err("Session changed during order retry.".to_string());
            }

            if let Err(e) = super::client::send_mostro_message(
                &message,
                &identity_keys,
                &trade_keys,
                node_pk,
                &node.relays,
                pow,
            )
            .await
            {
                if let Some(w) = reply_watch {
                    w.close().await;
                }
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err("Session changed during order retry.".to_string());
                }
                super::trade_store::remove(&placeholder_id);
                super::creation_ledger::remove_by_order_id(&placeholder_id);
                let _ = super::trade_store::publish().await;
                return Err(format!("Retry send failed: {e}"));
            }
            if !crate::stores::auth_store::session_current(session_gen) {
                if let Some(w) = reply_watch {
                    w.close().await;
                }
                return Err("Session changed during order retry.".to_string());
            }

            let mut final_order_id = placeholder_id.clone();
            if let Some(mut watcher) = reply_watch {
                let trade_pk_for_filter = trade_keys.public_key();
                let trade_keys_for_unwrap = trade_keys.clone();
                let (ack, _end) = watcher
                    .wait(Duration::from_secs(8), move |event: nostr::event::Event| {
                        let trade_keys = trade_keys_for_unwrap.clone();
                        async move {
                            if event.kind != Kind::GiftWrap
                                && event.kind != Kind::PrivateDirectMessage
                            {
                                return None;
                            }
                            if !event
                                .tags
                                .public_keys()
                                .any(|pk| pk == trade_pk_for_filter)
                            {
                                return None;
                            }
                            let unwrapped = match super::client::unwrap_mostro_response_from(
                                &event,
                                &trade_keys,
                                &node_pk,
                            )
                            .await
                            {
                                Ok(Some(u)) => u,
                                _ => return None,
                            };
                            let inner_req_id =
                                unwrapped.message.get_inner_message_kind().request_id;
                            if let (Some(expected), Some(actual)) = (req_id, inner_req_id)
                                && actual != expected
                            {
                                return None;
                            }
                            let action = unwrapped
                                .message
                                .inner_action()
                                .unwrap_or(MostroAction::CantDo);
                            Some((event.id, action, unwrapped))
                        }
                    })
                    .await;
                watcher.close().await;

                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err("Session changed during order retry.".to_string());
                }

                if let Some((ack_event_id, action, unwrapped)) = ack {
                    super::dedup::mark_seen(ack_event_id);
                    let inner = unwrapped.message.get_inner_message_kind();
                    match action {
                        MostroAction::CantDo => {
                            let msg = match &inner.payload {
                                Some(MostroPayload::CantDo(Some(r))) => {
                                    super::helpers::cant_do_message(r)
                                }
                                _ => "Order rejected by daemon.".to_string(),
                            };
                            super::trade_store::remove(&placeholder_id);
                            super::creation_ledger::remove_by_order_id(&placeholder_id);
                            let _ = super::trade_store::publish().await;
                            return Err(msg);
                        }
                        MostroAction::NewOrder | MostroAction::PayBondInvoice => {
                            let mut real_id = inner.id.map(|u| u.to_string());
                            let mut bond_bolt11 = None;
                            match &inner.payload {
                                Some(MostroPayload::Order(ord)) => {
                                    if real_id.is_none() {
                                        real_id = ord.id.map(|u| u.to_string());
                                    }
                                }
                                Some(MostroPayload::PaymentRequest(maybe_ord, bolt11, _)) => {
                                    if real_id.is_none() {
                                        real_id = maybe_ord
                                            .as_ref()
                                            .and_then(|o| o.id.map(|u| u.to_string()));
                                    }
                                    bond_bolt11 = Some(bolt11.clone());
                                }
                                _ => {}
                            }
                            if let Some(rid) = real_id {
                                let existing = super::trade_store::find_by_order_id(&rid)
                                    .or_else(|| super::trade_store::find_by_order_id(&placeholder_id));
                                if let Some(mut live) = existing {
                                    live.order_id = rid.clone();
                                    if live.d_tag.is_empty() {
                                        live.d_tag = rid.clone();
                                    }
                                    if let Some(bolt11) = bond_bolt11 {
                                        if live.status == super::trade_store::TradeStatus::Pending {
                                            live.status =
                                                super::trade_store::TradeStatus::WaitingMakerBond;
                                        }
                                        live.pending_hold_invoice = Some(bolt11);
                                        live.is_bond_invoice = Some(true);
                                    }
                                    if rid != placeholder_id {
                                        super::trade_store::remove(&placeholder_id);
                                        super::creation_ledger::remove_by_order_id(&placeholder_id);
                                    }
                                    super::trade_store::upsert(live);
                                    super::creation_ledger::append(
                                        super::creation_ledger::CreationLedgerEntry {
                                            order_id: rid.clone(),
                                            role: super::trade_store::TradeRole::Maker,
                                            kind: format!("{mostro_kind}"),
                                            trade_index: Some(trade_index_used),
                                            privacy_mode: is_privacy_trade,
                                            my_trade_pubkey: Some(
                                                trade_keys.public_key().to_hex(),
                                            ),
                                            daemon_pubkey: node.pubkey.clone(),
                                            created_at: crate::platform::timestamp::now_secs()
                                                as i64,
                                            confirmed: true,
                                        },
                                    );
                                    final_order_id = rid;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Session changed during order retry.".to_string());
            }
            let _ = super::trade_store::publish().await;
            Ok(final_order_id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_and_mark_synced_roundtrip() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        stash(
            PendingRetryIntent::NewOrder {
                kind: "sell".to_string(),
                fiat_code: "USD".to_string(),
                fiat_amount: 100,
                min_amount: None,
                max_amount: None,
                sats_amount: 0,
                premium: 0,
                payment_method: "Zelle".to_string(),
                buyer_invoice: None,
                expires_at: None,
                cashu_mint_url: None,
            },
            "aa".repeat(32),
        );
        let cur = current_for_daemon(&"aa".repeat(32)).expect("stashed");
        assert!(!cur.synced);
        assert!(cur.intent.summary().contains("100 USD"));
        mark_synced();
        assert!(current_for_daemon(&"aa".repeat(32)).unwrap().synced);
        clear();
        assert!(current_for_daemon(&"aa".repeat(32)).is_none());
    }
}
