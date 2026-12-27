//! Inline encrypted Kind-16 Type-5 order chat messages (`chat.rs`).
//!
//! Stays completely isolated from `/dms` because `is_commerce_rumor` matches
//! all `kind 16 | kind 17` rumors inside `src/stores/social/dms/sync.rs`.

use super::actions::send_order_message;
use super::codec::OrderMessageContent;
use super::sync::{push_chat_entry, push_timeline_entry};
use super::*;
use crate::utils::nip99::{OrderChatEntry, OrderMessageKind, OrderTimelineEntry};

/// Send an inline encrypted Kind-16 Type-5 chat message attached to `order_id`.
pub async fn send_order_chat_message(
    order_id: &str,
    body: &str,
    is_seller_side: bool,
    refund_request: bool,
) -> Result<OrderChatEntry> {
    let clean = body.trim();
    if clean.is_empty() {
        return Err("Message cannot be empty".to_string());
    }
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .map_err(|_| "Sign in to message about an order".to_string())?;
    let now = now_secs();
    let event_id = format!("chat:{order_id}:{now}");

    let entry = OrderChatEntry {
        event_id: event_id.clone(),
        sender_pubkey: my_pk.clone(),
        timestamp: now,
        body: clean.to_string(),
    };

    let (counterparty, updated) = if is_seller_side {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        push_chat_entry(order, entry.clone());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: event_id.clone(),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::Message,
                status: None,
                summary: clean.to_string(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.updated_at = now;
        (order.buyer_pubkey.clone(), order.clone())
    } else {
        let mut orders = BUYER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        if refund_request {
            order.refund_requested = true;
        }
        push_chat_entry(order, entry.clone());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: event_id.clone(),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::Message,
                status: None,
                summary: if refund_request {
                    format!("Refund requested: {clean}")
                } else {
                    clean.to_string()
                },
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.updated_at = now;
        (order.merchant_pubkey.clone(), order.clone())
    };

    let msg = OrderMessageContent::new_chat_message(order_id, clean, refund_request);
    send_order_message(&counterparty, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(entry)
}
