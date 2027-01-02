//! Inline encrypted Kind-16 order chat messages (`chat.rs`).
//!
//! Emits standard `["type", "message"]` (NEVER non-standard `["type", "5"]`) without
//! `WIRE_TAG_COMMERCE_EXT` (`P1-152`), stays isolated from `/dms`, awaits recipient
//! relay ACK BEFORE mutating local order state (`P1-156`), records the real 64-hex
//! `rumor.id` (`P1-153`), and keys lookups by composite order scope (`P1-154`).

use super::actions::send_order_message_internal;
use super::codec::OrderMessageContent;
use super::sync::{persist_local_order_rumor, push_chat_entry, push_timeline_entry};
use super::*;
use crate::utils::nip99::{OrderChatEntry, OrderMessageKind, OrderTimelineEntry};

/// Send an inline encrypted Kind-16 `["type", "message"]` chat message attached to an
/// order (resolved by canonical composite key `"v2:..."` or bare `order_id`).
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
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to message about an order".to_string())?;

    // 1. Read order snapshot FIRST without mutating reactive state before relay ACK (`P1-156`).
    let snapshot = if is_seller_side {
        find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id).cloned()
    } else {
        find_order_by_key_or_id(&BUYER_ORDERS.peek(), order_id).cloned()
    }
    .ok_or("Order not found")?;

    let counterparty = if is_seller_side {
        snapshot.buyer_pubkey.clone()
    } else {
        snapshot.merchant_pubkey.clone()
    };
    let wire_order_id = snapshot.order_id.clone();
    let order_key = order_composite_key(&snapshot);

    // 2. Send Kind-16 `["type", "message"]` and await recipient relay ACK FIRST (`P1-152`, `P1-156`).
    let msg = OrderMessageContent::new_chat_message(&wire_order_id, clean, refund_request);
    let (real_event_id, rumor) =
        send_order_message_internal(&counterparty, msg, Vec::new()).await?;
    persist_local_order_rumor(
        &order_key,
        &wire_order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;
    let now = now_secs();

    let entry = OrderChatEntry {
        event_id: real_event_id.clone(),
        sender_pubkey: my_pk.clone(),
        timestamp: now,
        body: clean.to_string(),
    };

    // 3. Mutate local state ONLY after relay ACK succeeds, using the real 64-hex `rumor.id` (`P1-153`).
    let updated = if is_seller_side {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        push_chat_entry(order, entry.clone());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: real_event_id,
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
        order.clone()
    } else {
        let mut orders = BUYER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        if refund_request {
            order.refund_requested = true;
        }
        push_chat_entry(order, entry.clone());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: real_event_id,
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
        order.clone()
    };

    let _ = update_persisted_order(&updated).await;
    Ok(entry)
}
