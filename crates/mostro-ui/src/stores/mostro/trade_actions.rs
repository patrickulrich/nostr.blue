//! High-level v0.20.5 trade actions:
//! - Buyer payer-account declaration (`Action::DeclarePayer`) for anti-triangulation.
//! - Maker pre-trade key rotation (`Action::TradePubkey`) with confirm-before-switch safety.

use crate::stores::nostr_client;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use mostro_core::prelude::{Action as MostroAction, Message, Payload as MostroPayload};
use nostr::prelude::*;
use std::time::Duration;
use uuid::Uuid;

/// Pure reply matcher for `Action::DeclarePayer` ACK (`P2-46`).
///
/// Upstream `mostro` echoes the buyer's `request_id` on both `PayerDeclared`
/// and `CantDo`. Requiring an exact `request_id` match via
/// `validate_correlated_rpc_reply` (`mostro_core::prelude::validate_response`)
/// ensures unsolicited `request_id: None` pushes cannot terminate our watcher.
fn matches_declare_payer_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    matches!(
        inner.action,
        MostroAction::PayerDeclared | MostroAction::CantDo
    ) && super::client::validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

/// Pure reply matcher for `Action::TradePubkey` rotation confirmation (`P2-46`).
fn matches_trade_pubkey_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    matches!(
        inner.action,
        MostroAction::TradePubkey | MostroAction::CantDo
    ) && super::client::validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

/// Submit a buyer's hash-only payer declaration (`Action::DeclarePayer`) for an active
/// or waiting trade. Automatically applies the privacy contract:
/// - Reputation mode → `payment_hash(canonical)`
/// - Full Privacy mode → `order_bound_payment_hash(&order_id, canonical)`
pub async fn declare_payer_for_trade(order_id: &str, canonical: &str) -> Result<String, String> {
    let trade = super::trade_store::find_by_order_id(order_id)
        .ok_or_else(|| "Trade not found locally".to_string())?;
    if !trade.is_buyer() {
        return Err("Only the buyer can declare a fiat payer account.".to_string());
    }
    if !matches!(
        trade.status,
        super::trade_store::TradeStatus::WaitingSellerToPay
            | super::trade_store::TradeStatus::WaitingBuyerInvoice
            | super::trade_store::TradeStatus::Active
    ) {
        return Err(
            "Payer declaration is only allowed while waiting for payment/invoice or active (before fiat is sent)."
                .to_string(),
        );
    }
    let order_uuid = Uuid::parse_str(&trade.order_id)
        .map_err(|_| "Cannot declare payer on an unconfirmed placeholder order.".to_string())?;
    let keys = super::keys::try_get().ok_or("Mostro keys not initialized")?;
    let resolved = super::node_config::resolve_daemon_for_trade(&trade)?;
    let node = resolved.config;
    let daemon_pk = resolved.pubkey;

    let payment_hash = nostrblue_mostro::payer::compute_buyer_payment_hash(
        order_uuid,
        canonical,
        trade.privacy_mode,
    );
    let trade_keys = keys
        .get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)
        .map_err(|e| format!("Failed to derive trade key: {e}"))?;
    let wire_idx = trade.trade_index.unwrap_or(0);
    let message = super::flow::declare_payer(
        trade.privacy_mode,
        order_uuid,
        wire_idx,
        payment_hash.clone(),
    )?;
    let sent_req_id = message.get_inner_message_kind().request_id;
    let identity_keys = keys
        .signing_identity_keys(&trade_keys, trade.privacy_mode)
        .clone();
    let trade_pk = trade_keys.public_key();

    let session = crate::stores::auth_store::session_generation();
    let client = nostr_client::get_client().ok_or("Nostr client not ready")?;
    let _ = crate::stores::relay::specialty::ensure_gossip_relays_connected_bounded(
        &client,
        &[],
        &node.relays,
        Duration::from_secs(4),
    )
    .await;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        daemon_pk,
        &MostroAction::DeclarePayer,
    )
    .await;
    if !crate::stores::auth_store::session_current(session) {
        return Err("Session changed while declaring payer account.".to_string());
    }

    // Subscribe BEFORE sending and await daemon `PayerDeclared` ACK (or `CantDo`
    // refusal) instead of optimistically marking `payer_declared_by_me = true`.
    let reply_filter = Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(trade_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<_> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|u| (u, vec![reply_filter.clone()]))
        .collect();
    if targets.is_empty() {
        return Err("No valid daemon relays configured for payer declaration.".to_string());
    }
    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro declare_payer",
    )
    .await?;

    if let Err(e) = super::client::send_mostro_message(
        &message,
        &identity_keys,
        &trade_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }

    let watch_keys = trade_keys.clone();
    let (reply, _) = reply_watch
        .wait(Duration::from_secs(15), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                let unwrapped =
                    super::client::unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk)
                        .await
                        .ok()??;
                if matches_declare_payer_reply(&unwrapped.message, sent_req_id) {
                    Some((event.id, unwrapped))
                } else {
                    None
                }
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(session) {
        return Err("Session changed while declaring payer account.".to_string());
    }

    let Some((reply_event_id, unwrapped)) = reply else {
        return Err(
            "Daemon did not acknowledge payer declaration within 15s. Please try again."
                .to_string(),
        );
    };
    super::dedup::mark_seen(reply_event_id);
    let inner = unwrapped.message.get_inner_message_kind();
    match &inner.action {
        MostroAction::PayerDeclared => {
            if let Some(mut latest) = super::trade_store::find_by_order_id(order_id) {
                latest.payer_declaration_hash = Some(payment_hash.clone());
                latest.payer_declared_by_me = true;
                latest.updated_at = crate::platform::timestamp::now_secs() as i64;
                super::trade_store::upsert(latest);
                let _ = super::trade_store::publish().await;
            }
            Ok(payment_hash)
        }
        MostroAction::CantDo => {
            let reason = match &inner.payload {
                Some(MostroPayload::CantDo(Some(r))) => super::helpers::cant_do_message(r),
                _ => "Daemon refused payer declaration.".to_string(),
            };
            Err(reason)
        }
        other => Err(format!("Unexpected daemon response: {other:?}")),
    }
}

/// Seller manually queries aggregate payer history (`Action::PaymentHistory`, `payload: None`).
/// Retained for protocol completeness; UI trigger hidden while `mostro` v0.20.5 only pushes.
#[allow(dead_code)]
pub async fn query_payment_history_for_trade(order_id: &str) -> Result<(), String> {
    let trade = super::trade_store::find_by_order_id(order_id)
        .ok_or_else(|| "Trade not found locally".to_string())?;
    if !trade.is_seller() {
        return Err("Only the seller can query payer history.".to_string());
    }
    let order_uuid = Uuid::parse_str(&trade.order_id)
        .map_err(|_| "Cannot query payer history on an unconfirmed placeholder order.".to_string())?;
    let keys = super::keys::try_get().ok_or("Mostro keys not initialized")?;
    let resolved = super::node_config::resolve_daemon_for_trade(&trade)?;
    let node = resolved.config;
    let daemon_pk = resolved.pubkey;
    let trade_keys = keys
        .get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)
        .map_err(|e| format!("Failed to derive trade key: {e}"))?;
    let wire_idx = trade.trade_index.unwrap_or(0);
    let message = super::flow::query_payment_history(trade.privacy_mode, order_uuid, wire_idx);
    let identity_keys = keys
        .signing_identity_keys(&trade_keys, trade.privacy_mode)
        .clone();
    if let Some(client) = nostr_client::get_client() {
        let _ = crate::stores::relay::specialty::ensure_gossip_relays_connected_bounded(
            &client,
            &[],
            &node.relays,
            Duration::from_secs(4),
        )
        .await;
    }
    let trade_pk_hex = trade_keys.public_key().to_hex();
    let pow = super::client::resolve_effective_pow_for_action_from_sender(
        &node,
        daemon_pk,
        &MostroAction::PaymentHistory,
        Some(&trade_pk_hex),
    )
    .await;
    super::client::send_mostro_message(
        &message,
        &identity_keys,
        &trade_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
}

/// Rotate the maker's pre-trade pubkey on a `Pending` / `WaitingTakerBond` order
/// (`mostro/src/app/trade_pubkey.rs`).
///
/// Safety: allocates a fresh trade key, subscribes to it BEFORE sending, awaits
/// the daemon's `Action::TradePubkey` confirmation (or `CantDo` refusal), and
/// ONLY mutates `trade.trade_index` / `trade.my_trade_pubkey` AFTER confirmation
/// so a compare-and-swap race with an incoming take never strands the maker.
pub async fn rotate_maker_trade_pubkey(order_id: &str) -> Result<String, String> {
    let trade = super::trade_store::find_by_order_id(order_id)
        .ok_or_else(|| "Trade not found locally".to_string())?;
    if trade.role != super::trade_store::TradeRole::Maker {
        return Err("Only the order maker can rotate a trade pubkey.".to_string());
    }
    if trade.privacy_mode {
        return Err(
            "Trade key rotation requires Reputation (Identity) mode so the daemon can verify maker ownership."
                .to_string(),
        );
    }
    if !matches!(
        trade.status,
        super::trade_store::TradeStatus::Pending
            | super::trade_store::TradeStatus::WaitingTakerBond
    ) {
        return Err(
            "Trade pubkey can only be rotated while the order is Pending or Waiting for Taker Bond."
                .to_string(),
        );
    }
    let order_uuid = Uuid::parse_str(&trade.order_id)
        .map_err(|_| "Cannot rotate key on an unconfirmed placeholder order.".to_string())?;

    let resolved = super::node_config::resolve_daemon_for_trade(&trade)?;
    let node = resolved.config;
    let daemon_pk = resolved.pubkey;
    let client = nostr_client::get_client().ok_or("Nostr client not ready")?;

    let (new_trade_keys, new_idx_opt) = super::keys::allocate_next_protocol_trade_keys()
        .map_err(|e| format!("Failed to allocate next trade key: {e}"))?;
    let Some(new_idx) = new_idx_opt else {
        return Err("Cannot rotate trade pubkey in privacy mode.".to_string());
    };
    let identity_keys = super::keys::try_get()
        .ok_or("Mostro keys not initialized")?
        .identity_keys
        .clone();
    let new_pk = new_trade_keys.public_key();
    let new_pk_hex = new_pk.to_hex();

    let session = crate::stores::auth_store::session_generation();
    let _ = crate::stores::relay::specialty::ensure_gossip_relays_connected_bounded(
        &client,
        &[],
        &node.relays,
        Duration::from_secs(4),
    )
    .await;
    let message = super::flow::rotate_trade_pubkey(order_uuid);
    let sent_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        daemon_pk,
        &MostroAction::TradePubkey,
    )
    .await;
    if !crate::stores::auth_store::session_current(session) {
        return Err("Session changed while rotating trade pubkey.".to_string());
    }

    // Subscribe to the NEW trade pubkey BEFORE sending so the daemon's confirmation
    // arrives cleanly without ever modifying the existing trade record prematurely.
    let reply_filter = Filter::new()
        .kind(Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(new_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<_> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|u| (u, vec![reply_filter.clone()]))
        .collect();
    if targets.is_empty() {
        return Err("No valid daemon relays configured for trade key rotation.".to_string());
    }
    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro rotate_trade_pubkey",
    )
    .await?;

    // Record pending rotation target BEFORE sending and publish to NIP-78 so
    // another device learns the allocated rotation index AND if the daemon
    // commits after our 15s wait times out, `use_mostro_session` is still
    // subscribed to `new_pk_hex` and will finalize the rotation on late ACK.
    if let Some(mut pending) = super::trade_store::find_by_order_id(order_id) {
        let now = crate::platform::timestamp::now_secs() as i64;
        pending.pending_rotation_pubkey = Some(new_pk_hex.clone());
        pending.pending_rotation_index = Some(new_idx);
        pending.updated_at = pending.updated_at.max(now);
        super::trade_store::upsert(pending);
        let _ = super::trade_store::publish().await;
    }

    if !crate::stores::auth_store::session_current(session) {
        reply_watch.close().await;
        return Err("Session changed while rotating trade pubkey.".to_string());
    }

    if let Err(e) = super::client::send_mostro_message(
        &message,
        &identity_keys,
        &new_trade_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        if let Some(mut revert) = super::trade_store::find_by_order_id(order_id) {
            let now = crate::platform::timestamp::now_secs() as i64;
            revert.pending_rotation_pubkey = None;
            revert.pending_rotation_index = None;
            revert.updated_at = revert.updated_at.max(now);
            super::trade_store::upsert(revert);
            let _ = super::trade_store::publish().await;
        }
        return Err(e);
    }

    let watch_keys = new_trade_keys.clone();
    let (reply, _) = reply_watch
        .wait(Duration::from_secs(15), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                let unwrapped =
                    super::client::unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk)
                        .await
                        .ok()??;
                if matches_trade_pubkey_reply(&unwrapped.message, sent_req_id) {
                    Some((event.id, unwrapped))
                } else {
                    None
                }
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(session) {
        return Err("Session changed while rotating trade pubkey.".to_string());
    }

    let Some((reply_event_id, unwrapped)) = reply else {
        return Err(
            "Daemon did not confirm key rotation within 15s; watching both keys in case confirmation arrives late."
                .to_string(),
        );
    };
    super::dedup::mark_seen(reply_event_id);
    let inner = unwrapped.message.get_inner_message_kind();
    match &inner.action {
        MostroAction::TradePubkey => {
            // P2-44: upstream `mostro` does not immediately add rotated trade keys
            // to `SpamGate::known` (`introduces_trade_key` excludes `TradePubkey`).
            // Mark the new key so follow-up actions within the 60s refresh window
            // mine `pow_first_contact` and are never silently dropped.
            super::node_config::mark_trade_pubkey_needs_first_contact_pow(&new_pk_hex);
            if let Some(mut latest) = super::trade_store::find_by_order_id(order_id) {
                // Keep watching the pre-rotation key briefly for takes that
                // were already in flight before the daemon CAS committed.
                if let (Some(prev_pk), Some(prev_idx)) = (
                    latest.my_trade_pubkey.as_deref(),
                    latest.trade_index,
                ) && !prev_pk.eq_ignore_ascii_case(&new_pk_hex)
                {
                    super::client::register_recent_pre_rotation_key(
                        &latest.order_id,
                        prev_pk,
                        prev_idx,
                        latest.privacy_mode,
                        latest.last_request_id,
                    );
                }
                latest.trade_index = Some(new_idx);
                latest.my_trade_pubkey = Some(new_pk_hex.clone());
                if latest.role == super::trade_store::TradeRole::Maker {
                    latest.maker_pubkey = new_pk_hex.clone();
                }
                latest.pending_rotation_pubkey = None;
                latest.pending_rotation_index = None;
                latest.updated_at = crate::platform::timestamp::now_secs() as i64;
                super::trade_store::upsert(latest.clone());
                super::creation_ledger::append(super::creation_ledger::CreationLedgerEntry {
                    order_id: latest.order_id.clone(),
                    role: latest.role,
                    kind: latest.kind.clone(),
                    trade_index: Some(new_idx),
                    privacy_mode: false,
                    my_trade_pubkey: Some(new_pk_hex.clone()),
                    daemon_pubkey: latest.daemon_pubkey.clone(),
                    created_at: latest.created_at,
                    confirmed: true,
                });
                let _ = super::trade_store::publish().await;
            }
            Ok(new_pk_hex)
        }
        MostroAction::CantDo => {
            if let Some(mut latest) = super::trade_store::find_by_order_id(order_id) {
                let now = crate::platform::timestamp::now_secs() as i64;
                latest.pending_rotation_pubkey = None;
                latest.pending_rotation_index = None;
                latest.updated_at = latest.updated_at.max(now);
                super::trade_store::upsert(latest);
                let _ = super::trade_store::publish().await;
            }
            let reason = match &inner.payload {
                Some(MostroPayload::CantDo(Some(r))) => super::helpers::cant_do_message(r),
                _ => "Daemon refused trade key rotation.".to_string(),
            };
            Err(reason)
        }
        other => Err(format!("Unexpected daemon response: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mostro_core::prelude::CantDoReason;

    #[test]
    fn declare_payer_and_trade_pubkey_matchers_reject_missing_or_mismatched_request_ids() {
        let oid = Uuid::new_v4();
        let req_id = Some(77u64);

        // Exact request_id matches succeed.
        let ok_payer = Message::new_order(Some(oid), req_id, None, MostroAction::PayerDeclared, None);
        assert!(matches_declare_payer_reply(&ok_payer, req_id));
        let ok_rot = Message::new_order(Some(oid), req_id, None, MostroAction::TradePubkey, None);
        assert!(matches_trade_pubkey_reply(&ok_rot, req_id));
        let ok_cant_do = Message::cant_do(
            Some(oid),
            req_id,
            Some(MostroPayload::CantDo(Some(CantDoReason::NotAllowedByStatus))),
        );
        assert!(matches_declare_payer_reply(&ok_cant_do, req_id));
        assert!(matches_trade_pubkey_reply(&ok_cant_do, req_id));

        // Missing `request_id: None` (e.g. unsolicited push) MUST be rejected!
        let no_id_payer =
            Message::new_order(Some(oid), None, None, MostroAction::PayerDeclared, None);
        assert!(!matches_declare_payer_reply(&no_id_payer, req_id));
        let no_id_rot = Message::new_order(Some(oid), None, None, MostroAction::TradePubkey, None);
        assert!(!matches_trade_pubkey_reply(&no_id_rot, req_id));
        let no_id_cant_do = Message::cant_do(
            Some(oid),
            None,
            Some(MostroPayload::CantDo(Some(CantDoReason::NotAllowedByStatus))),
        );
        assert!(!matches_declare_payer_reply(&no_id_cant_do, req_id));
        assert!(!matches_trade_pubkey_reply(&no_id_cant_do, req_id));

        // Mismatched `request_id` MUST be rejected.
        let wrong_payer =
            Message::new_order(Some(oid), Some(88), None, MostroAction::PayerDeclared, None);
        assert!(!matches_declare_payer_reply(&wrong_payer, req_id));
        let wrong_rot =
            Message::new_order(Some(oid), Some(88), None, MostroAction::TradePubkey, None);
        assert!(!matches_trade_pubkey_reply(&wrong_rot, req_id));
    }
}
