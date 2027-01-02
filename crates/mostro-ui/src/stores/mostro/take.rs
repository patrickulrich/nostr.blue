//! Mostro trade execution orchestrator
//!
//! Top-level "take this order" flow: wires single-flight locking, order/daemon
//! verification, range bounds validation, invoice validation, trade-key
//! allocation, `Trade` persistence, and GiftWrap/v2 dispatch.

use mostro_core::prelude::*;
#[cfg(test)]
use nostr::nips::nip19::ToBech32;
#[cfg(test)]
use nostr::prelude::*;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

use super::client::{
    apply_mostro_action_from, ensure_node_relays_connected,
    resolve_effective_pow_for_action, send_mostro_message, unwrap_mostro_response_from,
    validate_correlated_rpc_reply,
};
use super::discovery::validate_daemon_relays;
use super::flow;
use super::helpers::parse_node_pubkey;
use super::keys;
use super::node_config::{self, MostroNodeConfig};
use super::source_tag::parse_source_tag;
use super::trade_store::{self, Trade, TradeRole};
use crate::stores::auth_store;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::utils::nip69::{FiatAmount, OrderStatus, P2POrder};
use nostr::prelude::{Filter, Kind};
use std::time::Duration;

/// Process-wide single-flight guard keyed by `order_id` so concurrent clicks
/// or retries never allocate two trade indices for the same order.
static IN_FLIGHT_TAKES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn in_flight_takes() -> &'static Mutex<HashSet<String>> {
    IN_FLIGHT_TAKES.get_or_init(|| Mutex::new(HashSet::new()))
}

struct InFlightTakeGuard {
    order_id: String,
}

impl Drop for InFlightTakeGuard {
    fn drop(&mut self) {
        let mut set = in_flight_takes().lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.order_id);
    }
}

fn acquire_in_flight_take(order_id: &str) -> Result<InFlightTakeGuard, String> {
    let key = order_id.trim().to_ascii_lowercase();
    let mut set = in_flight_takes().lock().unwrap_or_else(|e| e.into_inner());
    if !set.insert(key.clone()) {
        return Err("Already taking this order — please wait a moment.".to_string());
    }
    Ok(InFlightTakeGuard { order_id: key })
}

/// Pure, testable matcher for `take_order`'s `ReqWatcher` (`P2-29` / `P2-46`).
///
/// Uses `mostro_core::prelude::validate_response` (via [`validate_correlated_rpc_reply`])
/// and rejects unsolicited `request_id: None` / `Payload::Peer` reputation notices
/// so they never prematurely terminate the watcher or downgrade `TakeSell`
/// `AddInvoice` verification from `ExactRequired` to `ExactOrUpperBound`.
fn matches_take_order_reply(
    message: &Message,
    expected_request_id: Option<u64>,
    order_uuid: Uuid,
) -> bool {
    let inner = message.get_inner_message_kind();
    if matches!(inner.action, Action::AddInvoice | Action::PayInvoice)
        && matches!(inner.payload, Some(Payload::Peer(_)))
    {
        return false;
    }
    if validate_correlated_rpc_reply(message, expected_request_id, false).is_err() {
        return false;
    }
    if expected_request_id.is_some() && inner.request_id.is_none() {
        return inner.id == Some(order_uuid)
            && matches!(
                inner.action,
                Action::WaitingSellerToPay
                    | Action::WaitingBuyerInvoice
                    | Action::HoldInvoicePaymentAccepted
            );
    }
    true
}

/// Pure guard (`P2-28`) validating the payload shape of a daemon-sent `Action::AddInvoice`
/// reply during `take_order` before `apply_mostro_action_from` runs.
fn validate_take_add_invoice_reply(
    order: &P2POrder,
    payload: Option<&Payload>,
    range_fiat_amount: Option<i64>,
    node_fee: Option<f64>,
) -> Result<Option<String>, String> {
    if matches!(payload, Some(Payload::PaymentRequest(_, _, _))) {
        return Err(
            "Daemon sent unexpected AddInvoice(PaymentRequest) payload (rejected per MOSTRO-078)"
                .to_string(),
        );
    }
    if matches!(order.order_type, crate::utils::nip69::OrderType::Sell) {
        match payload {
            Some(Payload::Order(returned_order)) => {
                let (_trusted_net, drift_warning) =
                    super::client::validate_take_sell_add_invoice_reply(
                        order,
                        returned_order,
                        range_fiat_amount,
                        node_fee,
                        super::client::AddInvoiceFeeCheck::ExactRequired,
                    )?;
                return Ok(drift_warning);
            }
            _ if order.amount_sats > 0 && range_fiat_amount.is_none() => {
                return Err(
                    "Daemon AddInvoice reply missing Order payload required for fixed-price quote verification"
                        .to_string(),
                );
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Pure validation helper for range-order take amounts.
pub(crate) fn validate_range_override(
    fiat_amount: &FiatAmount,
    fiat_override: Option<f64>,
) -> Result<(), String> {
    if let FiatAmount::Range { min, max } = fiat_amount {
        let Some(chosen) = fiat_override else {
            return Err(format!(
                "Choose a fiat amount between {min:.0} and {max:.0} to take this range order."
            ));
        };
        if !chosen.is_finite() || chosen < *min || chosen > *max {
            return Err(format!(
                "Amount must be between {min:.0} and {max:.0} for this range order."
            ));
        }
    }
    Ok(())
}

/// Pure validation helper ensuring an order is still `Pending` and unexpired
/// before allocating a trade index or sending a take command (`M4`).
pub(crate) fn validate_order_takeable(order: &P2POrder, now_secs: u64) -> Result<(), String> {
    if order.status != OrderStatus::Pending {
        return Err(format!(
            "This order is no longer available (status: {}).",
            order.status.as_str()
        ));
    }
    if order.is_expired_at(now_secs) {
        return Err("This order has already expired.".to_string());
    }
    Ok(())
}

/// Live progress stages emitted by [`take_order_with_progress`] for the
/// await-before-close `PreTakeReviewModal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeStage {
    Validating,
    ConnectingRelays,
    MiningPow(u8),
    Sending,
    WaitingAck,
    Done,
}

impl TakeStage {
    pub fn label(&self) -> String {
        match self {
            Self::Validating => "Validating order & reserving trade key…".to_string(),
            Self::ConnectingRelays => "Connecting to daemon relays…".to_string(),
            Self::MiningPow(bits) if *bits > 0 => format!("Mining PoW ({bits} bits)…"),
            Self::MiningPow(_) => "Preparing encrypted request…".to_string(),
            Self::Sending => "Sending encrypted request to Mostro…".to_string(),
            Self::WaitingAck => "Waiting for daemon confirmation…".to_string(),
            Self::Done => "Opening trade workspace…".to_string(),
        }
    }
}

/// What the user provided when they hit "Take".
#[derive(Clone, Debug)]
pub struct TakeRequest {
    pub order: P2POrder,
    pub buyer_invoice: Option<String>,
    pub fiat_amount_override: Option<f64>,
}

/// Result of a successful take.
#[derive(Clone, Debug)]
pub struct TakeResult {
    /// Stable identifier of the trade record we created.
    pub order_id: String,
    /// The on-wire `Message` we sent, for debug logging.
    pub sent_action: Action,
}

/// Top-level entrypoint: take a Mostro order.
pub async fn take_order(req: TakeRequest) -> Result<TakeResult, String> {
    take_order_with_progress(req, |_| {}).await
}

/// Take a Mostro order while reporting live execution stages to `on_stage`.
pub async fn take_order_with_progress<F>(
    req: TakeRequest,
    mut on_stage: F,
) -> Result<TakeResult, String>
where
    F: FnMut(TakeStage),
{
    on_stage(TakeStage::Validating);

    // 1. Auth + signer + session generation
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    let session_gen = auth_store::session_generation();

    // Refuse to take a new order while a session restore is in flight so trade
    // indices cannot race with restore's `LastTradeIndex` sync.
    if crate::stores::mostro::restore::is_restore_in_progress() {
        return Err(
            "Session restore in progress — please wait a few seconds and try again.".to_string(),
        );
    }

    // Hard-error on unparseable order_id or unavailable/expired order BEFORE
    // acquiring lock or burning an index (`M4`).
    let order_uuid = Uuid::parse_str(&req.order.order_id).map_err(|_| {
        format!(
            "Invalid order id: {:?} — expected a UUID. \
             The order may have been deleted or the relay returned a malformed event.",
            req.order.order_id
        )
    })?;
    validate_order_takeable(&req.order, crate::platform::timestamp::now_secs())?;

    // Single-flight guard per order_id.
    let _in_flight = acquire_in_flight_take(&req.order.order_id)?;

    // Validate range bounds BEFORE allocating keys.
    validate_range_override(&req.order.fiat_amount, req.fiat_amount_override)?;

    let node = node_config::try_get().ok_or_else(|| {
        "Mostro node not configured. Visit /settings/mostro to pick a daemon.".to_string()
    })?;

    // Refuse to silently switch active daemons when an order's `source` tag
    // targets a different Mostro daemon; callers must obtain explicit user
    // confirmation via `check_source_tag_daemon_switch` first.
    let mut node = match auto_config_from_source(&node, &req.order).await {
        Some((cfg, false)) => cfg,
        Some((_cfg, true)) => {
            return Err(
                "This order belongs to a different Mostro daemon. Please confirm switching daemons before taking it."
                    .to_string(),
            );
        }
        None => node,
    };

    // Verify order author pubkey matches the target Mostro daemon so we never
    // send a take for daemon A's order to daemon B.
    if req.order.platform.as_deref() == Some("mostro")
        && !req.order.pubkey.is_empty()
        && !req.order.pubkey.eq_ignore_ascii_case(&node.pubkey)
    {
        return Err(
            "This order was published by a different Mostro daemon. Switch to that daemon first."
                .to_string(),
        );
    }

    // Pre-flight daemon protocol & maintenance guards BEFORE allocating a trade index.
    if node.is_legacy_v1() {
        return Err(
            "This daemon only supports legacy protocol v1 (NIP-59). Switch to a protocol v2 daemon."
                .to_string(),
        );
    }
    if node.maintenance_mode {
        return Err(
            "This daemon is currently in maintenance mode and is not accepting new takes."
                .to_string(),
        );
    }

    // Estimate expected gross sats (fixed-price or range/market with premium) BEFORE
    // validating the buyer's optional invoice and allocating a trade index.
    let premium_factor = 1.0 - req.order.premium.unwrap_or(0.0) / 100.0;
    let fiat_for_quote = req.fiat_amount_override.or(match req.order.fiat_amount {
        FiatAmount::Fixed(v) if v > 0.0 => Some(v),
        _ => None,
    });
    let sats_from_override = req.fiat_amount_override.and_then(|f| {
        crate::services::btc_price::get_btc_price(&req.order.currency).and_then(|btc_price| {
            let raw = (f / btc_price) * 100_000_000.0 * premium_factor;
            if raw.is_finite() && raw > 0.0 {
                Some((raw.round() as u64).min(i64::MAX as u64) as i64)
            } else {
                None
            }
        })
    });
    let expected_gross_sats: Option<u64> = if let Some(s) = sats_from_override
        && s > 0
    {
        Some(s as u64)
    } else if req.order.amount_sats > 0 {
        Some(req.order.amount_sats)
    } else {
        fiat_for_quote.and_then(|f| {
            crate::services::btc_price::get_btc_price(&req.order.currency).and_then(|btc_price| {
                let raw = (f / btc_price) * 100_000_000.0 * premium_factor;
                if raw.is_finite() && raw > 0.0 {
                    Some(raw.round() as u64)
                } else {
                    None
                }
            })
        })
    };

    let is_cashu_order = req.order.layer == crate::utils::nip69::Layer::Cashu
        || req.order.cashu_mint_url.is_some()
        || node.is_cashu_escrow();
    let effective_buyer_invoice = if is_cashu_order {
        None
    } else {
        req.buyer_invoice
            .as_deref()
            .map(flow::normalize_payment_request)
            .filter(|s| !s.is_empty())
    };
    if let Some(ref inv) = effective_buyer_invoice {
        // Only pin exact amount when order sats are fixed; for market/range orders
        // allow amountless invoices or Lightning Addresses while still checking
        // network, expiry window, and daemon minimum.
        let is_fixed_sats_order =
            req.order.amount_sats > 0 && req.fiat_amount_override.is_none();
        let expected_for_val = if is_fixed_sats_order {
            expected_gross_sats
        } else {
            None
        };
        let now_secs = crate::platform::timestamp::now_secs();
        if let Err(e) = flow::validate_invoice_for_node_full(
            inv,
            expected_for_val,
            node.fee,
            &node.lnd_networks,
            node.invoice_expiration_window,
            node.min_order_amount,
            now_secs,
        ) {
            return Err(format!("Invalid buyer invoice: {e}"));
        }
    }

    // MOSTRO-078: before taking a fixed-price Sell order without an upfront buyer
    // invoice, ensure the daemon's `fee` rate is known (refreshing kind-38385 once
    // if missing) so the daemon's `AddInvoice` quote can be strictly verified.
    let is_fixed_price = req.order.amount_sats > 0 && req.fiat_amount_override.is_none();
    if is_fixed_price
        && matches!(req.order.order_type, crate::utils::nip69::OrderType::Sell)
        && !is_cashu_order
        && effective_buyer_invoice.is_none()
        && node.fee.is_none()
    {
        if let Ok(node_pk) = parse_node_pubkey(&node.pubkey) {
            ensure_node_relays_connected().await;
            if let Some(fresh_info) =
                super::client::fetch_and_apply_daemon_info(node_pk, &node.relays).await
            {
                node.apply_info(&fresh_info);
            }
            if auth_store::session_generation() != session_gen {
                return Err("Account session changed while fetching daemon fee info.".to_string());
            }
        }
        if node.fee.is_none() {
            return Err(
                "Cannot verify fixed-price payout sats because this daemon's fee rate (kind 38385) is unavailable. Refresh Node Info or supply a Lightning Address."
                    .to_string(),
            );
        }
    }

    // Currency check: fixed-price orders (amount_sats > 0) do not depend on
    // Yadio at all; for market-price orders accept any currency backed by
    // fresh daemon MOSTRO_RATES, daemon fiat_currencies_accepted, or Yadio.
    let daemon_accepts_currency = !node.fiat_currencies_accepted.is_empty()
        && node
            .fiat_currencies_accepted
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&req.order.currency));
    let has_any_price_quote =
        crate::services::btc_price::get_btc_price(&req.order.currency).is_some();
    if !is_fixed_price && !daemon_accepts_currency && !has_any_price_quote {
        use crate::services::btc_price::RateTableStoreExt;
        use dioxus::prelude::ReadableExt;
        if crate::services::payments::yadio::YADIO_RATES
            .resolve()
            .data()
            .read()
            .is_empty()
        {
            let _ = crate::services::payments::yadio::fetch_yadio_rates().await;
            if auth_store::session_generation() != session_gen {
                return Err("Account session changed while preparing order.".to_string());
            }
        }
        if !crate::services::payments::yadio::is_currency_supported(&req.order.currency)
            && !crate::services::payments::yadio::YADIO_RATES
                .resolve()
                .data()
                .read()
                .is_empty()
            && crate::services::btc_price::get_btc_price(&req.order.currency).is_none()
        {
            return Err(format!(
                "Currency {} is not supported by the active daemon or available exchange rate feeds.",
                req.order.currency
            ));
        }
    }

    // Record passively so if the daemon responds with `CantDo::InvalidTradeIndex`,
    // `use_mostro_session` activates a 1-click retry after `LastTradeIndex` syncs.
    super::pending_retry::record_attempt(
        super::pending_retry::PendingRetryIntent::TakeOrder {
            order: Box::new(req.order.clone()),
            fiat_amount_override: req.fiat_amount_override,
            buyer_invoice: req.buyer_invoice.clone(),
        },
        node.pubkey.clone(),
    );

    // 2. Enforce self-take guard BEFORE allocating a monotonic trade index.
    let stable_id = req.order.order_id.clone();
    if trade_store::find_by_order_id(&stable_id).is_some_and(|t| t.role == TradeRole::Maker)
        || crate::stores::mostro::creation_ledger::entries_for_order(&stable_id)
            .iter()
            .any(|e| e.role == TradeRole::Maker)
    {
        return Err("You can't take your own order.".to_string());
    }

    // 3. Atomically allocate trade keys & snapshot privacy_mode under the lock.
    keys::init();
    let (trade_keys, trade_index_u32, is_privacy_trade) =
        keys::allocate_next_protocol_trade_keys_with_mode()
            .map_err(|e| format!("failed to derive trade key: {e}"))?;
    let trade_index = Some(trade_index_u32);
    let trade_pubkey = trade_keys.public_key().to_hex();
    let wire_trade_index = trade_index_u32;

    // 4. Build the wire message
    let kind_str = req.order.order_type.as_str();
    let range_fiat_amount = req.fiat_amount_override.map(|f| f.round() as i64);

    let (message, sent_action) = match req.order.order_type {
        crate::utils::nip69::OrderType::Sell => {
            let m = flow::take_sell(
                is_privacy_trade,
                order_uuid,
                wire_trade_index,
                effective_buyer_invoice.clone(),
                range_fiat_amount,
            );
            (m, Action::TakeSell)
        }
        crate::utils::nip69::OrderType::Buy => {
            let m = flow::take_buy(
                is_privacy_trade,
                order_uuid,
                wire_trade_index,
                range_fiat_amount,
            );
            (m, Action::TakeBuy)
        }
    };
    let sent_request_id = message.get_inner_message_kind().request_id;

    // 5. Persist a new trade record (never store daemon pubkey as `maker_pubkey`).
    let role = TradeRole::Taker;
    let fiat_amount_str = req
        .fiat_amount_override
        .map(|f| format!("{f}"))
        .unwrap_or_else(|| match &req.order.fiat_amount {
            FiatAmount::Fixed(amt) => format!("{amt}"),
            FiatAmount::Range { min, max } => {
                if (min - max).abs() < f64::EPSILON {
                    format!("{min}")
                } else {
                    format!("{min}-{max}")
                }
            }
        });
    let sats_amount = sats_from_override.or({
        if req.order.amount_sats > 0 {
            Some(req.order.amount_sats as i64)
        } else {
            None
        }
    });
    let mut trade = Trade::new_pending(
        stable_id.clone(),
        req.order.order_id.clone(),
        String::new(),
        role,
        kind_str.to_string(),
        fiat_amount_str,
        req.order.currency.clone(),
        sats_amount,
        req.order.premium.unwrap_or(0.0),
        req.order.payment_methods.clone(),
        trade_index,
    );
    trade.my_trade_pubkey = Some(trade_pubkey.clone());
    trade.last_request_id = sent_request_id;
    trade.privacy_mode = is_privacy_trade;
    trade.daemon_pubkey = node.pubkey.clone();
    trade.daemon_relays = node.relays.clone();
    trade.fixed_price_sats = if is_fixed_price {
        i64::try_from(req.order.amount_sats).ok()
    } else {
        None
    };
    trade.daemon_fee_rate = node.fee;
    trade.cashu_mint_url = req
        .order
        .cashu_mint_url
        .as_deref()
        .and_then(|u| nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(u).ok())
        .or_else(|| {
            if is_cashu_order {
                node.all_cashu_mint_urls().into_iter().next()
            } else {
                None
            }
        });
    if matches!(req.order.order_type, crate::utils::nip69::OrderType::Sell)
        && let Some(ref inv) = effective_buyer_invoice
    {
        trade.my_payout_invoice = Some(inv.clone());
    }
    if let FiatAmount::Range { min, max } = &req.order.fiat_amount {
        trade.min_fiat = Some(*min);
        trade.max_fiat = Some(*max);
    }
    trade_store::upsert(trade);
    crate::stores::mostro::creation_ledger::append(
        crate::stores::mostro::creation_ledger::CreationLedgerEntry {
            order_id: stable_id.clone(),
            role: TradeRole::Taker,
            kind: kind_str.to_string(),
            trade_index,
            privacy_mode: is_privacy_trade,
            my_trade_pubkey: Some(trade_pubkey.clone()),
            daemon_pubkey: node.pubkey.clone(),
            created_at: crate::platform::timestamp::now_secs() as i64,
            confirmed: false,
        },
    );
    let _ = trade_store::publish().await;

    // 6. Ensure relays + resolve PoW + subscribe BEFORE sending (`C8`) + wrap + send
    if auth_store::session_generation() != session_gen {
        return Err("Account session changed before sending request.".to_string());
    }
    let identity_keys = {
        let k2 = keys::try_get().ok_or_else(|| "Mostro keys vanished mid-flight".to_string())?;
        k2.signing_identity_keys(&trade_keys, is_privacy_trade).clone()
    };
    on_stage(TakeStage::ConnectingRelays);
    ensure_node_relays_connected().await;
    if auth_store::session_generation() != session_gen {
        return Err("Account session changed while connecting relays.".to_string());
    }
    let node_pubkey = parse_node_pubkey(&node.pubkey)?;
    let pow = resolve_effective_pow_for_action(&node, node_pubkey, &sent_action).await;
    if auth_store::session_generation() != session_gen {
        return Err("Account session changed while resolving PoW.".to_string());
    }

    // Open a targeted `ReqWatcher` for our brand-new `trade_keys.public_key()`
    // BEFORE transmitting the take DM so fast daemon replies (`PayInvoice`,
    // `AddInvoice`, `PayBondInvoice`, `WaitingSellerToPay`, `CantDo`) are never
    // missed while `use_mostro_session` asynchronously rebuilds its subscription.
    let reply_watch = if let Some(client) = crate::stores::nostr_client::get_client() {
        let sub_filter = super::client::active_trade_filter_for_daemon(
            node_pubkey,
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
            match ReqWatcher::open(
                client,
                SubTarget::Targeted(sub_targets),
                None,
                "mostro take_order",
            )
            .await
            {
                Ok(w) => Some(w),
                Err(e) => {
                    log::warn!("mostro take_order: pre-send ReqWatcher open failed: {e}");
                    None
                }
            }
        }
    } else {
        None
    };

    on_stage(TakeStage::MiningPow(pow));
    if pow == 0 {
        on_stage(TakeStage::Sending);
    }
    if let Err(e) = send_mostro_message(
        &message,
        &identity_keys,
        &trade_keys,
        node_pubkey,
        &node.relays,
        pow,
    )
    .await
    {
        if let Some(w) = reply_watch {
            w.close().await;
        }
        if auth_store::session_generation() == session_gen {
            trade_store::remove(&stable_id);
            crate::stores::mostro::creation_ledger::remove_by_order_id(&stable_id);
            let _ = trade_store::publish().await;
        }
        return Err(e);
    }

    // Bounded wait for immediate daemon reply so the hold/bond/buyer invoice is
    // hydrated immediately (or `CantDo` is surfaced before navigating away).
    if let Some(mut watcher) = reply_watch {
        on_stage(TakeStage::WaitingAck);
        let trade_pk_for_filter = trade_keys.public_key();
        let trade_keys_for_unwrap = trade_keys.clone();
        let (ack, _ack_end) = watcher
            .wait(Duration::from_secs(6), move |event: nostr::event::Event| {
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
                    let unwrapped = match unwrap_mostro_response_from(
                        &event,
                        &trade_keys,
                        &node_pubkey,
                    )
                    .await
                    {
                        Ok(Some(u)) => u,
                        _ => return None,
                    };
                    if !matches_take_order_reply(&unwrapped.message, sent_request_id, order_uuid) {
                        return None;
                    }
                    let action = unwrapped
                        .message
                        .inner_action()
                        .unwrap_or(Action::CantDo);
                    Some((event.id, action, unwrapped))
                }
            })
            .await;
        watcher.close().await;

        if auth_store::session_generation() != session_gen {
            return Err("Account session changed while awaiting daemon reply.".to_string());
        }

        if let Some((ack_event_id, action, unwrapped)) = ack {
            super::dedup::mark_seen(ack_event_id);
            let inner = unwrapped.message.get_inner_message_kind();
            if action == Action::CantDo {
                let reason = match &inner.payload {
                    Some(Payload::CantDo(r)) => r.clone(),
                    _ => None,
                };
                let msg = reason
                    .as_ref()
                    .map(super::helpers::cant_do_message)
                    .unwrap_or_else(|| "Daemon rejected take request.".to_string());
                if matches!(reason, Some(CantDoReason::InvalidTradeIndex)) {
                    super::pending_retry::activate();
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "mostro_take_sync_trade_index",
                        async move {
                            let _ = super::restore::request_last_trade_index().await;
                        },
                    );
                }
                trade_store::remove(&stable_id);
                crate::stores::mostro::creation_ledger::remove_by_order_id(&stable_id);
                let _ = trade_store::publish().await;
                return Err(msg);
            }

            if let Some(mut live_trade) = trade_store::find_by_order_id(&stable_id) {
                // MOSTRO-078 + P2-28: strictly reject daemon-sent AddInvoice(PaymentRequest)
                // and validate sync TakeSell AddInvoice quotes against the book order BEFORE
                // applying status or persisting `buyer_net_sats`.
                if action == Action::AddInvoice {
                    match validate_take_add_invoice_reply(
                        &req.order,
                        inner.payload.as_ref(),
                        range_fiat_amount,
                        node.fee,
                    ) {
                        Ok(drift_warning) => {
                            live_trade.add_invoice_drift_warning = drift_warning;
                        }
                        Err(reason) => {
                            live_trade.add_invoice_drift_warning = Some(reason.clone());
                            trade_store::upsert(live_trade);
                            let _ = trade_store::publish().await;
                            return Err(format!("Daemon AddInvoice quote failed verification: {reason}"));
                        }
                    }
                }
                let action_for_status = action.clone();
                let (new_status, _toasts) = apply_mostro_action_from(
                    &mut live_trade,
                    action,
                    &inner.payload,
                    unwrapped.sender,
                    &node_pubkey,
                    &trade_pubkey,
                );
                if let Some(status) = new_status {
                    live_trade =
                        trade_store::apply_status_for_action(&live_trade, status, &action_for_status);
                }
                trade_store::upsert(live_trade);
                crate::stores::mostro::creation_ledger::append(
                    crate::stores::mostro::creation_ledger::CreationLedgerEntry {
                        order_id: stable_id.clone(),
                        role: TradeRole::Taker,
                        kind: kind_str.to_string(),
                        trade_index,
                        privacy_mode: is_privacy_trade,
                        my_trade_pubkey: Some(trade_pubkey.clone()),
                        daemon_pubkey: node.pubkey.clone(),
                        created_at: crate::platform::timestamp::now_secs() as i64,
                        confirmed: true,
                    },
                );
                let _ = trade_store::publish().await;
            }
        }
    }

    on_stage(TakeStage::Done);
    Ok(TakeResult {
        order_id: stable_id,
        sent_action,
    })
}

#[cfg(test)]
pub fn trade_pubkey_npub(trade: &super::trade_store::Trade) -> Option<String> {
    trade
        .my_trade_pubkey
        .as_ref()
        .and_then(|h| PublicKey::from_hex(h).ok())
        .and_then(|pk| pk.to_bech32().ok())
}

fn validated_source_relays(raw_relays: &[String], fallback: &[String]) -> Vec<String> {
    if raw_relays.is_empty() {
        return fallback.to_vec();
    }
    match validate_daemon_relays(raw_relays) {
        Ok(valid) if !valid.is_empty() => valid,
        _ => fallback.to_vec(),
    }
}

/// Try to auto-configure the node from the order's source tag.
async fn auto_config_from_source(
    current: &MostroNodeConfig,
    order: &P2POrder,
) -> Option<(MostroNodeConfig, bool)> {
    let source_str = order.source.as_deref()?;
    let parsed = parse_source_tag(source_str)?;
    let is_same = parsed
        .mostro_pubkey
        .to_hex()
        .eq_ignore_ascii_case(&current.pubkey);
    if is_same {
        return Some((current.clone(), false));
    }
    let relays = validated_source_relays(&parsed.relays, &current.relays);
    let new_cfg = MostroNodeConfig::new(
        parsed.mostro_pubkey.to_hex(),
        relays,
        Some("auto (source tag)".to_string()),
    )
    .ok()?;
    Some((new_cfg, true))
}

/// Pre-check whether taking `order` targets a different Mostro daemon via
/// either its `source` tag or its NIP-69 publisher `order.pubkey`.
pub fn check_source_tag_daemon_switch(
    order: &P2POrder,
) -> Result<Option<MostroNodeConfig>, String> {
    let current = node_config::try_get().ok_or_else(|| {
        "Mostro node not configured. Visit /settings/mostro to pick a daemon.".to_string()
    })?;
    if let Some(source_str) = order.source.as_deref()
        && let Some(parsed) = parse_source_tag(source_str)
    {
        if parsed
            .mostro_pubkey
            .to_hex()
            .eq_ignore_ascii_case(&current.pubkey)
        {
            return Ok(None);
        }
        let relays = validated_source_relays(&parsed.relays, &current.relays);
        let new_cfg = MostroNodeConfig::new(
            parsed.mostro_pubkey.to_hex(),
            relays,
            Some("auto (source tag)".to_string()),
        )
        .map_err(|e| format!("Failed to build switched config: {e}"))?;
        return Ok(Some(new_cfg));
    }

    // Also detect cross-daemon orders in `All Networks` when no `source` tag is present.
    if order.platform.as_deref() == Some("mostro")
        && !order.pubkey.is_empty()
        && !order.pubkey.eq_ignore_ascii_case(&current.pubkey)
        && parse_node_pubkey(&order.pubkey).is_ok()
    {
        let fallback_relays = super::communities::find_by_pubkey(&order.pubkey)
            .map(|c| c.relays.iter().map(|s| (*s).to_string()).collect())
            .unwrap_or_else(|| current.relays.clone());
        let label = order
            .instance_name
            .clone()
            .or_else(|| super::communities::find_by_pubkey(&order.pubkey).map(|c| c.region.to_string()));
        let new_cfg = MostroNodeConfig::new(order.pubkey.clone(), fallback_relays, label)
            .map_err(|e| format!("Failed to build switched config: {e}"))?;
        return Ok(Some(new_cfg));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip69::{FiatAmount, OrderType};

    fn sample_order_sell() -> P2POrder {
        P2POrder {
            order_id: "550e8400-e29b-41d4-a716-446655440000".to_string(),
            event_id: "abc123def456".to_string(),
            pubkey: "1111111111111111111111111111111111111111111111111111111111111111".to_string(),
            naddr: "naddr1...".to_string(),
            coordinate: "38383:1111:order".to_string(),
            created_at: 1_700_000_000,
            order_type: OrderType::Sell,
            currency: "EUR".to_string(),
            status: crate::utils::nip69::OrderStatus::Pending,
            amount_sats: 100_000,
            fiat_amount: FiatAmount::Fixed(50.0),
            premium: Some(1.0),
            payment_methods: vec!["SEPA".to_string()],
            network: crate::utils::nip69::Network::Mainnet,
            layer: crate::utils::nip69::Layer::Lightning,
            platform: Some("mostro".to_string()),
            source: None,
            maker_name: None,
            rating: None,
            geohash: None,
            bond: None,
            expires_at: None,
            expiration: None,
            published_at: None,
            cashu_mint_url: None,
            instance_name: None,
        }
    }

    #[test]
    fn test_parse_node_pubkey_accepts_hex() {
        let hex = "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390";
        let result = super::super::helpers::parse_node_pubkey(hex);
        assert!(result.is_ok());
    }

    #[test]
    fn test_take_request_constructs() {
        let order = sample_order_sell();
        let req = TakeRequest {
            order,
            buyer_invoice: None,
            fiat_amount_override: None,
        };
        assert_eq!(req.order.order_type, OrderType::Sell);
        assert!(req.buyer_invoice.is_none());
    }

    #[test]
    fn test_trade_pubkey_npub_handles_missing() {
        let trade = Trade::new_pending_at(
            1_700_000_000,
            "1".into(),
            "d".into(),
            "m".into(),
            TradeRole::Taker,
            "sell".into(),
            "100".into(),
            "EUR".into(),
            Some(1000),
            0.0,
            vec![],
            Some(0),
        );
        assert!(trade_pubkey_npub(&trade).is_none());
    }

    #[test]
    fn test_malformed_order_id_fails_uuid_parse() {
        let bad_ids = &["not-a-uuid", "", "12345", "abc-def-ghi"];
        for id in bad_ids {
            assert!(
                Uuid::parse_str(id).is_err(),
                "expected {id:?} to fail UUID parse"
            );
        }
        assert!(Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").is_ok());
    }

    #[test]
    fn test_malformed_invoice_fails_validation() {
        let bad_invoices = &["not-an-invoice", "", "lightning:abc", "lnbcxinvalid"];
        for inv in bad_invoices {
            if !inv.contains('@') {
                assert!(
                    super::flow::validate_invoice(inv).is_err(),
                    "expected {inv:?} to fail invoice validation"
                );
            }
        }
    }

    #[test]
    fn single_flight_guard_blocks_duplicate_order_and_releases_on_drop() {
        let oid = "550e8400-e29b-41d4-a716-446655440099";
        let g1 = acquire_in_flight_take(oid).expect("first lock succeeds");
        assert!(acquire_in_flight_take(oid).is_err(), "duplicate must fail");
        drop(g1);
        let _g2 = acquire_in_flight_take(oid).expect("released lock can be re-acquired");
    }

    #[test]
    fn validate_range_override_enforces_bounds() {
        let range = FiatAmount::Range {
            min: 50.0,
            max: 200.0,
        };
        assert!(validate_range_override(&range, None).is_err());
        assert!(validate_range_override(&range, Some(49.0)).is_err());
        assert!(validate_range_override(&range, Some(201.0)).is_err());
        assert!(validate_range_override(&range, Some(f64::NAN)).is_err());
        assert!(validate_range_override(&range, Some(50.0)).is_ok());
        assert!(validate_range_override(&range, Some(125.0)).is_ok());
        assert!(validate_range_override(&range, Some(200.0)).is_ok());
        assert!(validate_range_override(&FiatAmount::Fixed(100.0), None).is_ok());
    }

    #[test]
    fn validate_order_takeable_rejects_expired_and_non_pending_orders() {
        let mut order = sample_order_sell();
        order.status = OrderStatus::Pending;
        order.expires_at = Some(1_700_000_100);
        assert!(validate_order_takeable(&order, 1_700_000_000).is_ok());
        // Expired order is rejected before allocating a trade key.
        assert!(validate_order_takeable(&order, 1_700_000_100).is_err());
        assert!(validate_order_takeable(&order, 1_700_000_200).is_err());

        // Non-Pending statuses are rejected upfront.
        order.expires_at = None;
        order.status = OrderStatus::InProgress;
        assert!(validate_order_takeable(&order, 1_700_000_000).is_err());
        order.status = OrderStatus::Canceled;
        assert!(validate_order_takeable(&order, 1_700_000_000).is_err());
        order.status = OrderStatus::Expired;
        assert!(validate_order_takeable(&order, 1_700_000_000).is_err());
    }

    #[test]
    fn take_req_watcher_rejects_unsolicited_peer_and_mismatched_request_ids() {
        let oid = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let req_id = Some(42u64);

        // Unsolicited `notify_taker_reputation` (`request_id: None`, `Payload::Peer`) MUST NOT
        // prematurely terminate `take_order`'s `ReqWatcher` (P2-29).
        let peer_notice_add = Message::new_order(
            Some(oid),
            None,
            None,
            Action::AddInvoice,
            Some(Payload::Peer(Peer::new(String::new(), None))),
        );
        assert!(!matches_take_order_reply(&peer_notice_add, req_id, oid));

        let peer_notice_pay = Message::new_order(
            Some(oid),
            None,
            None,
            Action::PayInvoice,
            Some(Payload::Peer(Peer::new(String::new(), None))),
        );
        assert!(!matches_take_order_reply(&peer_notice_pay, req_id, oid));

        // Even with matching `request_id`, a pure `Payload::Peer` notice on `AddInvoice`
        // must not short-circuit the watcher before the real quote arrives.
        let peer_with_id = Message::new_order(
            Some(oid),
            req_id,
            None,
            Action::AddInvoice,
            Some(Payload::Peer(Peer::new(String::new(), None))),
        );
        assert!(!matches_take_order_reply(&peer_with_id, req_id, oid));

        // Wrong `request_id` MUST be rejected even when `inner.id == Some(oid)`!
        let wrong_req = Message::new_order(
            Some(oid),
            Some(99),
            None,
            Action::AddInvoice,
            Some(Payload::Order(SmallOrder::default())),
        );
        assert!(!matches_take_order_reply(&wrong_req, req_id, oid));

        // Uncorrelated `CantDo` (`request_id: None` or wrong id) MUST be rejected.
        let bad_cant_do = Message::cant_do(
            Some(oid),
            None,
            Some(Payload::CantDo(Some(CantDoReason::NotFound))),
        );
        assert!(!matches_take_order_reply(&bad_cant_do, req_id, oid));

        // Correlated `AddInvoice(Payload::Order)` and correlated `CantDo` MUST be accepted.
        let valid_add = Message::new_order(
            Some(oid),
            req_id,
            None,
            Action::AddInvoice,
            Some(Payload::Order(SmallOrder::default())),
        );
        assert!(matches_take_order_reply(&valid_add, req_id, oid));

        let valid_cant_do = Message::cant_do(
            Some(oid),
            req_id,
            Some(Payload::CantDo(Some(CantDoReason::PriceTooStale))),
        );
        assert!(matches_take_order_reply(&valid_cant_do, req_id, oid));

        // Server-push `WaitingSellerToPay` for THIS exact order UUID is accepted,
        // while another order's push or unrelated `SendDm` is ignored.
        let wait_seller =
            Message::new_order(Some(oid), None, None, Action::WaitingSellerToPay, None);
        assert!(matches_take_order_reply(&wait_seller, req_id, oid));

        let other_oid = Uuid::new_v4();
        let other_wait =
            Message::new_order(Some(other_oid), None, None, Action::WaitingSellerToPay, None);
        assert!(!matches_take_order_reply(&other_wait, req_id, oid));

        let dm_push = Message::new_order(Some(oid), None, None, Action::SendDm, None);
        assert!(!matches_take_order_reply(&dm_push, req_id, oid));
    }

    #[test]
    fn take_add_invoice_validation_rejects_smuggled_payment_request_and_missing_order() {
        let order = sample_order_sell();
        let oid = Uuid::parse_str(&order.order_id).unwrap();

        // Smuggled `Payload::PaymentRequest` on `Action::AddInvoice` MUST fail closed (`P2-28`).
        let forged = SmallOrder {
            id: Some(oid),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::WaitingBuyerInvoice),
            amount: 10_000,
            fiat_code: "EUR".to_string(),
            fiat_amount: 50,
            ..Default::default()
        };
        let smuggled_payload = Payload::PaymentRequest(Some(forged), "lnbc1evil".to_string(), None);
        assert!(
            validate_take_add_invoice_reply(&order, Some(&smuggled_payload), None, Some(0.006))
                .is_err()
        );

        // Fixed-price `TakeSell` `AddInvoice` with `None` payload MUST fail closed.
        assert!(validate_take_add_invoice_reply(&order, None, None, Some(0.006)).is_err());

        // Valid `Payload::Order` with exact split-fee net sats (`100_000 - 300 = 99_700`) passes.
        let valid_quote = SmallOrder {
            id: Some(oid),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::WaitingBuyerInvoice),
            amount: 99_700,
            fiat_code: "EUR".to_string(),
            fiat_amount: 50,
            ..Default::default()
        };
        assert!(validate_take_add_invoice_reply(
            &order,
            Some(&Payload::Order(valid_quote)),
            None,
            Some(0.006),
        )
        .is_ok());
    }
}
