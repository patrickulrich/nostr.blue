//! Order sync & incoming rumor ingestion: processes Kind-16/17 NIP-17 rumors,
//! updates buyer/seller order state, appends chronological timeline entries and
//! inline Type-5 chat messages, and handles causal `reopens` & Event Market handoffs.

use nostrblue_protocol::CompactSortExt;
use super::codec::{
    compute_authoritative_seller_total, parse_order_message_from_rumor,
    verify_incoming_seller_payment, OrderMessageContent, SellerPriceError, SellerTotalContext,
};
use super::*;
use crate::utils::event::first_tag_value;
use crate::utils::nip99::{OrderChatEntry, OrderMessageKind, OrderTimelineEntry};

pub(super) fn push_timeline_entry(order: &mut ShopOrder, entry: OrderTimelineEntry) {
    if !entry.event_id.is_empty()
        && order.timeline.iter().any(|e| e.event_id == entry.event_id)
    {
        return;
    }
    order.timeline.push(entry);
    order.timeline.sort_compact_by_key(|e| e.timestamp);
}

pub(super) fn push_chat_entry(order: &mut ShopOrder, entry: OrderChatEntry) {
    if !entry.event_id.is_empty()
        && order.chat_messages.iter().any(|m| m.event_id == entry.event_id)
    {
        return;
    }
    order.chat_messages.push(entry);
    order.chat_messages.sort_compact_by_key(|m| m.timestamp);
}

/// Process an incoming order message with its real 64-hex rumor event ID when available
/// (used for causal `reopens` matching and same-second deduplication).
pub async fn process_order_message_with_id(
    msg: &OrderMessageContent,
    sender_pubkey: Option<&str>,
    rumor_event_id: Option<&str>,
) -> Result<()> {
    let order_id = &msg.order_id;
    let actor = sender_pubkey.unwrap_or_default().to_string();
    let synthetic_id = rumor_event_id
        .filter(|id| !id.trim().is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("{}:{}:{}", msg.message_type, msg.order_id, msg.timestamp));

    // Payment confirmations, status, and shipping updates speak for the merchant;
    // only the merchant may mutate a buyer order's status/shipping.
    if matches!(
        msg.get_type(),
        Some(OrderMessageType::PaymentRequest)
            | Some(OrderMessageType::PaymentReceipt)
            | Some(OrderMessageType::StatusUpdate)
            | Some(OrderMessageType::ShippingUpdate)
    ) && let Some(order) = BUYER_ORDERS.read().iter().find(|o| o.order_id == *order_id)
        && !sender_is_merchant(&order.merchant_pubkey, sender_pubkey)
    {
        log::warn!(
            "Ignoring {:?} for order {} from {} (not the merchant {})",
            msg.get_type(),
            order_id,
            sender_pubkey.unwrap_or("<unknown>"),
            order.merchant_pubkey
        );
        return Ok(());
    }

    let updated_order: Option<ShopOrder> = match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => {
            log::info!("Received new order: {}", order_id);
            if let Some(buyer) = sender_pubkey
                && let Some(items_value) = msg.payload.get("items")
                && let Ok(items) = serde_json::from_value::<Vec<OrderItem>>(items_value.clone())
            {
                if items.is_empty() || items.iter().any(|i| i.quantity == 0) {
                    log::warn!("Ignoring malformed order {} with empty or zero-qty items", order_id);
                    return Ok(());
                }
                let merchant_pubkey = match nostr_client::get_cached_pubkey() {
                    Ok(pk) => pk.to_hex(),
                    Err(_) => {
                        log::warn!("Deferring order message - not authenticated");
                        return Err(
                            "Not authenticated - order message will be reprocessed".to_string(),
                        );
                    }
                };
                if let Some(existing) = SELLER_ORDERS
                    .peek()
                    .iter()
                    .find(|o| o.order_id == *order_id)
                {
                    log::warn!(
                        "Ignoring duplicate OrderCreation for {} from {} (already owned by {})",
                        order_id,
                        truncate_pubkey(buyer),
                        truncate_pubkey(&existing.buyer_pubkey)
                    );
                    return Ok(());
                }
                for item in &items {
                    let parts: Vec<&str> = item.product_coordinate.splitn(3, ':').collect();
                    if parts.len() != 3 || !parts[1].eq_ignore_ascii_case(&merchant_pubkey) {
                        log::warn!(
                            "Ignoring order {} containing malformed or foreign item coordinate {}",
                            order_id,
                            item.product_coordinate
                        );
                        return Ok(());
                    }
                }
                let shipping_address = msg
                    .payload
                    .get("shipping_address")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let shipping_option = msg
                    .payload
                    .get("shipping_option")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut total_sats = msg
                    .payload
                    .get("amount_sats")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let currency = msg
                    .payload
                    .get("currency")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut amount_grains = msg
                    .payload
                    .get("amount_grains")
                    .and_then(|v| v.as_u64());
                let mut amount_bch_sats = msg
                    .payload
                    .get("amount_bch_sats")
                    .and_then(|v| v.as_u64());
                let is_scruple = currency
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("grains") || c.eq_ignore_ascii_case("xsl"))
                    || amount_grains.is_some();
                let is_bch = !is_scruple
                    && (currency.as_deref().is_some_and(|c| {
                        c.eq_ignore_ascii_case("bch-sat")
                            || c.eq_ignore_ascii_case("bch_sat")
                            || c.eq_ignore_ascii_case("bch")
                    }) || amount_bch_sats.is_some());
                let order_asset = if is_scruple {
                    crate::services::payments::asset::PaymentAsset::ScrupleGrains
                } else if is_bch {
                    crate::services::payments::asset::PaymentAsset::BchSats
                } else {
                    crate::services::payments::asset::PaymentAsset::BtcSats
                };
                let shipping_quote_json = msg
                    .payload
                    .get("shipping_quote_json")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let fulfillment_mode = msg
                    .payload
                    .get("fulfillment_mode")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let event_market_coord = msg
                    .payload
                    .get("event_market_coord")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut note = msg
                    .payload
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut price_unverified = false;
                let total_ctx = SellerTotalContext {
                    items: &items,
                    shipping_option: shipping_option.as_deref(),
                    shipping_address: shipping_address.as_deref(),
                    shipping_quote_json: shipping_quote_json.as_deref(),
                    fulfillment_mode: fulfillment_mode.as_deref(),
                    event_market_coord: event_market_coord.as_deref(),
                    merchant_pubkey: &merchant_pubkey,
                    asset: order_asset,
                };
                match compute_authoritative_seller_total(&total_ctx) {
                    Ok((authoritative, is_fiat_quoted)) => {
                        // For fiat-denominated listings settled via live FX quote, allow a 2%
                        // slippage floor so minor rate movement between checkout and receipt does
                        // not falsely flag honest orders while still catching underpayment spoofing.
                        let min_acceptable = if is_fiat_quoted {
                            authoritative.saturating_mul(98) / 100
                        } else {
                            authoritative
                        };
                        if is_scruple {
                            let claimed = amount_grains.unwrap_or(0);
                            if claimed < min_acceptable {
                                amount_grains = Some(authoritative);
                                note = Some(format!(
                                    "Buyer claimed {} grains; enforced catalog total ({} grains).",
                                    claimed, authoritative
                                ));
                            }
                        } else if is_bch {
                            let claimed = amount_bch_sats.unwrap_or(0);
                            if claimed < min_acceptable {
                                amount_bch_sats = Some(authoritative);
                                note = Some(format!(
                                    "Buyer claimed {} BCH sats; enforced catalog total ({} BCH sats).",
                                    claimed, authoritative
                                ));
                            }
                        } else if total_sats < min_acceptable {
                            note = Some(format!(
                                "Buyer claimed {} sats; enforced catalog total ({} sats).",
                                total_sats, authoritative
                            ));
                            total_sats = authoritative;
                        }
                    }
                    Err(SellerPriceError::CrossAssetMismatch(reason)) => {
                        log::warn!(
                            "Rejecting order {} from {}: cross-asset price mismatch ({})",
                            order_id,
                            truncate_pubkey(buyer),
                            reason
                        );
                        return Ok(());
                    }
                    Err(SellerPriceError::Unresolved(reason)) => {
                        log::warn!(
                            "Order {} total could not be verified locally ({}); marking price_unverified to block auto-confirm",
                            order_id,
                            reason
                        );
                        price_unverified = true;
                        let warning = format!(
                            "Catalog/FX/shipping total unverified ({reason}); manual merchant confirmation required."
                        );
                        note = Some(match note {
                            Some(existing) if !existing.trim().is_empty() => {
                                format!("{existing}\n{warning}")
                            }
                            _ => warning,
                        });
                    }
                }
                let shipping_cost_minor = msg
                    .payload
                    .get("shipping_cost_minor")
                    .and_then(|v| v.as_u64());
                let shipping_currency = msg
                    .payload
                    .get("shipping_currency")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let mut order = ShopOrder {
                    order_id: order_id.clone(),
                    buyer_pubkey: buyer.to_string(),
                    merchant_pubkey,
                    items,
                    amount_sats: total_sats,
                    currency,
                    amount_grains,
                    amount_bch_sats,
                    status: OrderStatus::Pending,
                    shipping_option,
                    shipping_address,
                    created_at: msg.timestamp,
                    updated_at: msg.timestamp,
                    note,
                    shipping_cost_minor,
                    shipping_currency,
                    shipping_quote_json,
                    price_unverified,
                    event_market_coord,
                    event_occurrence_coord: msg
                        .payload
                        .get("event_occurrence_coord")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    fulfillment_mode,
                    pickup_claim_code: msg
                        .payload
                        .get("pickup_claim_code")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    pickup_receipt_commitment: msg
                        .payload
                        .get("pickup_receipt_commitment")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    ..Default::default()
                };
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: synthetic_id,
                        timestamp: msg.timestamp,
                        actor_pubkey: buyer.to_string(),
                        kind: OrderMessageKind::Order,
                        status: Some("pending".into()),
                        summary: "Order placed".into(),
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                add_seller_order(order).await;
                log::info!("Added order {} to seller orders", order_id);
            }
            None
        }
        Some(OrderMessageType::PaymentRequest) => {
            let proof_or_req = msg
                .payload
                .get("proof")
                .or_else(|| msg.payload.get("reference"))
                .and_then(|v| v.as_str())
                .map(String::from);
            let method = msg
                .payload
                .get("method")
                .and_then(|v| v.as_str())
                .map(String::from);
            let is_explicit_request = msg
                .payload
                .get("kind")
                .and_then(|v| v.as_str())
                .is_some_and(|k| k.eq_ignore_ascii_case("payment_request"));
            let is_explicit_buyer_proof = msg.message_type.eq_ignore_ascii_case("payment_proof");
            let parsed_options: Vec<OrderPaymentOption> = msg
                .payload
                .get("payment_options")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let options_look_like_request = !parsed_options.is_empty()
                && parsed_options.iter().any(|opt| {
                    let m = opt.medium.to_ascii_lowercase();
                    let r = opt.reference.trim();
                    let d = opt.detail.as_deref().unwrap_or("").trim();
                    let low_r = r.to_ascii_lowercase();
                    let low_d = d.to_ascii_lowercase();
                    low_r.starts_with("lnbc")
                        || low_r.starts_with("lntb")
                        || low_r.starts_with("creq")
                        || low_r.starts_with("lightning:")
                        || low_r.starts_with("xsl1")
                        || low_r.starts_with("scruple:")
                        || low_r.starts_with("scruple-ecash:")
                        || low_r.starts_with("bitcoincash:")
                        || low_r.starts_with("https://")
                        || nostrblue_protocol::bch_tips::is_valid_cashaddr(r)
                        || (m == "bch"
                            && r.eq_ignore_ascii_case("onchain")
                            && (low_d.starts_with("bitcoincash:")
                                || nostrblue_protocol::bch_tips::is_valid_cashaddr(d)))
                        || (m == "scruple"
                            && (r.eq_ignore_ascii_case("ecash")
                                || r.eq_ignore_ascii_case("onchain"))
                            && !d.starts_with("scashA")
                            && !(d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit()))
                            && (low_d.starts_with("xsl1")
                                || low_d.starts_with("https://")
                                || d.contains(':')))
                });
            let looks_like_invoice = is_explicit_request
                || options_look_like_request
                || proof_or_req.as_deref().is_some_and(|s| {
                    let trimmed = s.trim();
                    let low = trimmed.to_ascii_lowercase();
                    low.starts_with("lnbc")
                        || low.starts_with("lntb")
                        || low.starts_with("creq")
                        || low.starts_with("lightning:")
                        || low.starts_with("xsl1")
                        || low.starts_with("scruple:")
                        || low.starts_with("scruple-ecash:")
                        || low.starts_with("bitcoincash:")
                        || low.starts_with("https://")
                        || nostrblue_protocol::bch_tips::is_valid_cashaddr(trimmed)
                });

            let buyer_update = if is_explicit_buyer_proof {
                None
            } else {
                let mut orders = BUYER_ORDERS.write();
                orders
                    .iter_mut()
                    .find(|o| {
                        o.order_id == *order_id
                            && sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
                    })
                    .map(|order| {
                        // Never auto-confirm an unpaid order on an incoming Kind-16 PaymentRequest;
                        // explicit merchant payment receipts arrive via `OrderMessageType::PaymentReceipt`
                        // or verified Kind-17 / StatusUpdate("paid"|"confirmed").
                        if looks_like_invoice || proof_or_req.is_some() || !parsed_options.is_empty()
                        {
                            order.payment_request = proof_or_req.clone();
                            order.payment_method = method.clone();
                            if !parsed_options.is_empty() {
                                order.payment_options = parsed_options.clone();
                            } else if let (Some(m), Some(r)) =
                                (method.clone(), proof_or_req.clone())
                            {
                                order.payment_options = vec![OrderPaymentOption {
                                    medium: m,
                                    reference: r,
                                    detail: None,
                                }];
                            }
                            push_timeline_entry(
                                order,
                                OrderTimelineEntry {
                                    event_id: synthetic_id.clone(),
                                    timestamp: msg.timestamp,
                                    actor_pubkey: actor.clone(),
                                    kind: OrderMessageKind::PaymentRequest,
                                    status: None,
                                    summary: "Merchant sent payment request".into(),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                        }
                        order.updated_at = order.updated_at.max(msg.timestamp);
                        order.clone()
                    })
            };
            if buyer_update.is_some() {
                buyer_update
            } else {
                let seller_snapshot = SELLER_ORDERS
                    .peek()
                    .iter()
                    .find(|o| o.order_id == *order_id)
                    .cloned();
                if let Some(order_snap) = seller_snapshot {
                    if !sender_is_buyer(&order_snap.buyer_pubkey, sender_pubkey) {
                        None
                    } else {
                        let verified = match proof_or_req.as_deref() {
                            Some(p) => {
                                verify_incoming_seller_payment(&order_snap, method.as_deref(), p)
                                    .await
                            }
                            None => false,
                        };
                        let mut auto_confirmed_buyer: Option<String> = None;
                        let updated = {
                            let mut seller_orders = SELLER_ORDERS.write();
                            seller_orders
                                .iter_mut()
                                .find(|o| o.order_id == *order_id)
                                .map(|order| {
                                    if verified {
                                        order.paid_at = Some(msg.timestamp);
                                        order.payment_verified_at = Some(msg.timestamp);
                                        if order.status == OrderStatus::Pending {
                                            order.status = OrderStatus::Confirmed;
                                            auto_confirmed_buyer = Some(order.buyer_pubkey.clone());
                                        }
                                    }
                                    if let Some(ref p) = proof_or_req {
                                        order.payment_proof = Some(p.clone());
                                    }
                                    if let Some(ref m) = method {
                                        order.payment_method = Some(m.clone());
                                    }
                                    push_timeline_entry(
                                        order,
                                        OrderTimelineEntry {
                                            event_id: synthetic_id.clone(),
                                            timestamp: msg.timestamp,
                                            actor_pubkey: actor.clone(),
                                            kind: OrderMessageKind::PaymentReceipt,
                                            status: verified.then(|| "confirmed".into()),
                                            summary: if verified {
                                                "Payment proof cryptographically verified".into()
                                            } else {
                                                "Buyer submitted payment proof (pending verification)"
                                                    .into()
                                            },
                                            reopens_event_id: None,
                                            tracking_number: None,
                                            carrier: None,
                                        },
                                    );
                                    order.updated_at = order.updated_at.max(msg.timestamp);
                                    order.clone()
                                })
                        };
                        if let Some(buyer_pk) = auto_confirmed_buyer {
                            let oid_notify = order_id.clone();
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "shop_auto_confirm_notify",
                                async move {
                                    let _ = super::actions::send_order_message(
                                        &buyer_pk,
                                        OrderMessageContent::new_status(
                                            &oid_notify,
                                            "confirmed",
                                            Some("Payment cryptographically verified"),
                                        ),
                                    )
                                    .await;
                                },
                            );
                        }
                        updated
                    }
                } else {
                    None
                }
            }
        }
        Some(OrderMessageType::PaymentReceipt) => {
            let proof = msg
                .payload
                .get("proof")
                .or_else(|| msg.payload.get("payment_hash"))
                .or_else(|| msg.payload.get("reference"))
                .and_then(|v| v.as_str())
                .map(String::from);
            let method = msg
                .payload
                .get("method")
                .and_then(|v| v.as_str())
                .map(String::from);
            let mut orders = BUYER_ORDERS.write();
            orders
                .iter_mut()
                .find(|o| {
                    o.order_id == *order_id && sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
                })
                .map(|order| {
                    if !matches!(order.status, OrderStatus::Completed | OrderStatus::Cancelled) {
                        order.status = OrderStatus::Confirmed;
                    }
                    order.paid_at = order.paid_at.or(Some(msg.timestamp));
                    order.payment_verified_at = Some(msg.timestamp);
                    if let Some(ref p) = proof {
                        order.payment_proof = Some(p.clone());
                    }
                    if let Some(ref m) = method {
                        order.payment_method = Some(m.clone());
                    }
                    order.updated_at = order.updated_at.max(msg.timestamp);
                    push_timeline_entry(
                        order,
                        OrderTimelineEntry {
                            event_id: synthetic_id,
                            timestamp: msg.timestamp,
                            actor_pubkey: actor,
                            kind: OrderMessageKind::PaymentReceipt,
                            status: Some("confirmed".into()),
                            summary: "Merchant confirmed payment receipt".into(),
                            reopens_event_id: None,
                            tracking_number: None,
                            carrier: None,
                        },
                    );
                    order.clone()
                })
        }
        Some(OrderMessageType::StatusUpdate) => {
            let reopens_id = msg
                .payload
                .get("reopens")
                .and_then(|v| v.as_str())
                .map(String::from);
            let status_str = msg.payload.get("status").and_then(|v| v.as_str());
            if status_str.is_some_and(|s| s.trim().eq_ignore_ascii_case("refund_requested")) {
                // Handle refund_requested distinctly on both buyer and seller views without
                // dropping it as an unknown OrderStatus.
                let buyer_hit = {
                    let mut orders = BUYER_ORDERS.write();
                    orders
                        .iter_mut()
                        .find(|o| {
                            o.order_id == *order_id
                                && sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
                        })
                        .map(|order| {
                            order.refund_requested = true;
                            order.updated_at = order.updated_at.max(msg.timestamp);
                            push_timeline_entry(
                                order,
                                OrderTimelineEntry {
                                    event_id: synthetic_id.clone(),
                                    timestamp: msg.timestamp,
                                    actor_pubkey: actor.clone(),
                                    kind: OrderMessageKind::StatusUpdate,
                                    status: Some("refund_requested".into()),
                                    summary: "Refund requested".into(),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                            order.clone()
                        })
                };
                if buyer_hit.is_some() {
                    buyer_hit
                } else {
                    let mut s_orders = SELLER_ORDERS.write();
                    s_orders
                        .iter_mut()
                        .find(|o| {
                            o.order_id == *order_id
                                && sender_is_buyer(&o.buyer_pubkey, sender_pubkey)
                        })
                        .map(|order| {
                            order.refund_requested = true;
                            order.updated_at = order.updated_at.max(msg.timestamp);
                            push_timeline_entry(
                                order,
                                OrderTimelineEntry {
                                    event_id: synthetic_id,
                                    timestamp: msg.timestamp,
                                    actor_pubkey: actor,
                                    kind: OrderMessageKind::StatusUpdate,
                                    status: Some("refund_requested".into()),
                                    summary: "Buyer requested a refund".into(),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                            order.clone()
                        })
                }
            } else {
            let mut orders = BUYER_ORDERS.write();
            if let Some(s) = status_str
                && let Some(new_status) = OrderStatus::from_str(s)
                && let Some(order) = orders.iter_mut().find(|o| {
                    o.order_id == *order_id
                        && sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
                })
            {
                // Sticky terminal state invariant: never regress Completed; only exit Cancelled
                // when an explicit causal `reopens` event ID is present.
                let terminal_blocked = (order.status == OrderStatus::Completed
                    && new_status != OrderStatus::Completed)
                    || (order.status == OrderStatus::Cancelled
                        && new_status != OrderStatus::Cancelled
                        && reopens_id.is_none());
                if !terminal_blocked {
                    order.status = new_status;
                    if reopens_id.is_some() {
                        order.reopened_from = reopens_id.clone();
                    }
                    if s.trim().eq_ignore_ascii_case("shipped") {
                        order.shipping_status = Some(ShippingStatus::Shipped);
                        order.shipped_at = order.shipped_at.or(Some(msg.timestamp));
                    }
                    if matches!(new_status, OrderStatus::Confirmed | OrderStatus::Processing)
                        && order.paid_at.is_some()
                    {
                        order.payment_verified_at =
                            order.payment_verified_at.or(Some(msg.timestamp));
                    }
                }
                order.updated_at = order.updated_at.max(msg.timestamp);
                let note_msg = msg
                    .payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .filter(|m| !m.trim().is_empty());
                let raw_label = s.trim().to_ascii_lowercase();
                let summary = if reopens_id.is_some() {
                    format!("Order reopened ({})", new_status.as_str())
                } else if raw_label == "accepted" {
                    match note_msg {
                        Some(note) => format!("Merchant accepted order ({note})"),
                        None => "Merchant accepted order".to_string(),
                    }
                } else if let Some(note) = note_msg {
                    format!("Status → {} ({note})", new_status.as_str())
                } else {
                    format!("Status updated to {}", new_status.as_str())
                };
                push_timeline_entry(
                    order,
                    OrderTimelineEntry {
                        event_id: synthetic_id,
                        timestamp: msg.timestamp,
                        actor_pubkey: actor,
                        kind: OrderMessageKind::StatusUpdate,
                        status: Some(if raw_label == "accepted" {
                            "accepted".to_string()
                        } else {
                            new_status.as_str().to_string()
                        }),
                        summary,
                        reopens_event_id: reopens_id,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                Some(order.clone())
            } else {
                // Buyer-sent cancellation on an unpaid seller order
                drop(orders);
                if status_str.is_some_and(|s| s.eq_ignore_ascii_case("cancelled")) {
                    let mut s_orders = SELLER_ORDERS.write();
                    s_orders
                        .iter_mut()
                        .find(|o| {
                            o.order_id == *order_id
                                && sender_is_buyer(&o.buyer_pubkey, sender_pubkey)
                                && o.paid_at.is_none()
                                && o.payment_verified_at.is_none()
                                && !matches!(o.status, OrderStatus::Cancelled | OrderStatus::Completed)
                        })
                        .map(|order| {
                            order.status = OrderStatus::Cancelled;
                            order.updated_at = order.updated_at.max(msg.timestamp);
                            push_timeline_entry(
                                order,
                                OrderTimelineEntry {
                                    event_id: synthetic_id,
                                    timestamp: msg.timestamp,
                                    actor_pubkey: actor,
                                    kind: OrderMessageKind::StatusUpdate,
                                    status: Some("cancelled".into()),
                                    summary: "Buyer cancelled unpaid pending order".into(),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                            order.clone()
                        })
                } else {
                    None
                }
            }
            }
        }
        Some(OrderMessageType::ShippingUpdate) => {
            let tracking = msg.payload.get("tracking_number").and_then(|v| v.as_str());
            let carrier = msg.payload.get("carrier").and_then(|v| v.as_str());
            let status_str = msg.payload.get("status").and_then(|v| v.as_str());
            let download_url = msg.payload.get("download_url").and_then(|v| v.as_str());
            let license_key = msg.payload.get("license_key").and_then(|v| v.as_str());
            let content_hash = msg.payload.get("content_hash").and_then(|v| v.as_str());

            let mut orders = BUYER_ORDERS.write();
            if let Some(order) = orders.iter_mut().find(|o| {
                o.order_id == *order_id && sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
            }) {
                if let Some(t) = tracking.filter(|s| !s.trim().is_empty()) {
                    order.tracking_number = Some(t.to_string());
                }
                if let Some(c) = carrier.filter(|s| !s.trim().is_empty()) {
                    order.carrier = Some(c.to_string());
                }
                if let Some(u) = download_url
                    .filter(|s| nostrblue_protocol::validation::is_valid_http_url(s))
                {
                    order.download_url = Some(u.to_string());
                }
                if let Some(k) = license_key.filter(|s| !s.trim().is_empty()) {
                    order.license_key = Some(k.to_string());
                }
                if let Some(h) = content_hash.filter(|s| !s.trim().is_empty()) {
                    order.digital_content_hash = Some(h.to_string());
                }
                let effective_ship_status = status_str
                    .and_then(ShippingStatus::from_str)
                    .or_else(|| {
                        (tracking.is_some_and(|s| !s.trim().is_empty())
                            || carrier.is_some_and(|s| !s.trim().is_empty()))
                        .then_some(ShippingStatus::Shipped)
                    });
                if let Some(ship_status) = effective_ship_status {
                    order.shipping_status = Some(ship_status);
                    if ship_status == ShippingStatus::Shipped {
                        order.shipped_at = order.shipped_at.or(Some(msg.timestamp));
                    } else if ship_status == ShippingStatus::Delivered {
                        order.delivered_at = Some(msg.timestamp);
                        if order.download_url.is_some() || order.license_key.is_some() {
                            order.status = OrderStatus::Completed;
                        }
                    }
                }
                order.updated_at = order.updated_at.max(msg.timestamp);
                let summary = if download_url.is_some() || license_key.is_some() {
                    "Digital delivery details received".to_string()
                } else if let Some(trk) = tracking.filter(|s| !s.is_empty()) {
                    format!(
                        "Shipped via {} (tracking: {trk})",
                        carrier.unwrap_or("carrier")
                    )
                } else {
                    format!(
                        "Fulfillment updated: {}",
                        status_str.unwrap_or("in progress")
                    )
                };
                push_timeline_entry(
                    order,
                    OrderTimelineEntry {
                        event_id: synthetic_id,
                        timestamp: msg.timestamp,
                        actor_pubkey: actor,
                        kind: OrderMessageKind::ShippingUpdate,
                        status: status_str.map(str::to_string),
                        summary,
                        reopens_event_id: None,
                        tracking_number: tracking.map(str::to_string),
                        carrier: carrier.map(str::to_string),
                    },
                );
                Some(order.clone())
            } else {
                None
            }
        }
        Some(OrderMessageType::Message) => {
            let text = msg
                .payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let handoff = msg.payload.get("handoff_event").and_then(|v| v.as_str());
            let is_refund = msg
                .payload
                .get("refund_request")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let (timeline_kind, summary) = match handoff {
                Some("future_market_ready") => (
                    OrderMessageKind::FutureMarketReady,
                    "Order ready for Event Market pickup".to_string(),
                ),
                Some("future_market_revoked") => (
                    OrderMessageKind::FutureMarketRevoked,
                    "Event Market handoff rescheduled".to_string(),
                ),
                Some("future_market_handed_out") => (
                    OrderMessageKind::FutureMarketHandedOut,
                    "Order handed out at Event Market".to_string(),
                ),
                _ => (
                    OrderMessageKind::Message,
                    if is_refund {
                        format!("Refund requested: {text}")
                    } else {
                        text.to_string()
                    },
                ),
            };

            let mut apply_to = |order: &mut ShopOrder| -> ShopOrder {
                if !text.is_empty() {
                    push_chat_entry(
                        order,
                        OrderChatEntry {
                            event_id: synthetic_id.clone(),
                            sender_pubkey: actor.clone(),
                            timestamp: msg.timestamp,
                            body: text.to_string(),
                        },
                    );
                }
                if is_refund && sender_is_buyer(&order.buyer_pubkey, sender_pubkey) {
                    order.refund_requested = true;
                }
                if handoff == Some("future_market_handed_out")
                    && sender_is_merchant(&order.merchant_pubkey, sender_pubkey)
                    && matches!(order.status, OrderStatus::Confirmed | OrderStatus::Processing)
                {
                    order.status = OrderStatus::Completed;
                    order.delivered_at = Some(msg.timestamp);
                    order.shipping_status = Some(ShippingStatus::Delivered);
                }
                push_timeline_entry(
                    order,
                    OrderTimelineEntry {
                        event_id: synthetic_id.clone(),
                        timestamp: msg.timestamp,
                        actor_pubkey: actor.clone(),
                        kind: timeline_kind,
                        status: None,
                        summary: summary.clone(),
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                order.updated_at = order.updated_at.max(msg.timestamp);
                order.clone()
            };

            let buyer_hit = {
                let mut orders = BUYER_ORDERS.write();
                orders
                    .iter_mut()
                    .find(|o| {
                        o.order_id == *order_id
                            && (sender_is_merchant(&o.merchant_pubkey, sender_pubkey)
                                || sender_is_buyer(&o.buyer_pubkey, sender_pubkey))
                    })
                    .map(&mut apply_to)
            };
            if buyer_hit.is_some() {
                buyer_hit
            } else {
                let mut s_orders = SELLER_ORDERS.write();
                s_orders
                    .iter_mut()
                    .find(|o| {
                        o.order_id == *order_id
                            && (sender_is_buyer(&o.buyer_pubkey, sender_pubkey)
                                || sender_is_merchant(&o.merchant_pubkey, sender_pubkey))
                    })
                    .map(&mut apply_to)
            }
        }
        None => {
            log::warn!("Unknown order message type: {}", msg.message_type);
            None
        }
    };

    if let Some(order) = updated_order
        && let Err(e) = update_persisted_order(&order).await
    {
        log::warn!("Failed to persist order update to ShopDatabase: {}", e);
    }
    Ok(())
}

/// Live ingestion entry point called by `dms/sync.rs` whenever a NIP-17 `kind 1059`
/// gift wrap unwraps to a commerce rumor (`kind 16` or `kind 17`).
pub fn ingest_unwrapped_commerce_rumor(
    gift_wrap_id: String,
    unwrapped: &nostr::nips::nip59::UnwrappedGift,
) {
    {
        let mut seen = PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if seen.contains(&gift_wrap_id) {
            return;
        }
        seen.put(gift_wrap_id, ());
    }

    let rumor = unwrapped.rumor.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("commerce_rumor_ingest", async move {
        if let Err(e) = apply_commerce_rumor(&rumor).await {
            log::debug!("Commerce rumor ingest note: {e}");
        }
    });
}

/// Apply a single unwrapped Kind-16 or Kind-17 commerce rumor to `BUYER_ORDERS` / `SELLER_ORDERS`.
async fn apply_commerce_rumor(rumor: &nostr::event::UnsignedEvent) -> Result<()> {
    let my_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|_| "Not authenticated".to_string())?;
    let sender_hex = rumor.pubkey.to_hex();
    let is_self_copy = sender_hex.eq_ignore_ascii_case(&my_pubkey);
    let kind_num = rumor.kind.as_u16();

    if kind_num == KIND_PAYMENT_RECEIPT {
        let order_id = first_tag_value(&rumor.tags, "order").unwrap_or_default();
        if order_id.is_empty() {
            return Ok(());
        }
        let payments = nostrblue_protocol::nip99_commerce::parse_commerce_payment_tags(rumor);
        let first_pay = payments.first();
        let method = first_pay.map(|p| {
            if p.medium == "scruple" && p.reference.eq_ignore_ascii_case("ecash") {
                "scruple_ecash".to_string()
            } else if p.medium == "scruple" && p.reference.eq_ignore_ascii_case("onchain") {
                "scruple_onchain".to_string()
            } else {
                p.medium.clone()
            }
        });
        let proof = first_pay.and_then(|p| p.proof.clone().or_else(|| Some(p.reference.clone())));
        let ts = rumor.created_at.as_secs();
        let rumor_id = rumor
            .id
            .map(|i| i.to_hex())
            .unwrap_or_else(|| format!("receipt:{order_id}:{ts}"));

        let target_updated = if is_self_copy {
            let mut orders = BUYER_ORDERS.write();
            orders.iter_mut().find(|o| o.order_id == order_id).map(|o| {
                o.paid_at = o.paid_at.or(Some(ts));
                if method.is_some() {
                    o.payment_method = method.clone();
                }
                if proof.is_some() {
                    o.payment_proof = proof.clone();
                }
                push_timeline_entry(
                    o,
                    OrderTimelineEntry {
                        event_id: rumor_id.clone(),
                        timestamp: ts,
                        actor_pubkey: sender_hex.clone(),
                        kind: OrderMessageKind::PaymentReceipt,
                        status: None,
                        summary: "Payment receipt sent".into(),
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                o.updated_at = o.updated_at.max(ts);
                o.clone()
            })
        } else {
            let seller_snap = SELLER_ORDERS
                .peek()
                .iter()
                .find(|o| o.order_id == order_id)
                .cloned();
            if let Some(order_snap) = seller_snap {
                if !order_snap.buyer_pubkey.eq_ignore_ascii_case(&sender_hex) {
                    None
                } else {
                    let verified = match proof.as_deref() {
                        Some(p) => {
                            verify_incoming_seller_payment(&order_snap, method.as_deref(), p).await
                        }
                        None => false,
                    };
                    let mut auto_confirmed_buyer: Option<String> = None;
                    let updated = {
                        let mut orders = SELLER_ORDERS.write();
                        orders.iter_mut().find(|o| o.order_id == order_id).map(|o| {
                            if verified {
                                o.paid_at = Some(ts);
                                o.payment_verified_at = Some(ts);
                                if o.status == OrderStatus::Pending {
                                    o.status = OrderStatus::Confirmed;
                                    auto_confirmed_buyer = Some(o.buyer_pubkey.clone());
                                }
                            }
                            if method.is_some() {
                                o.payment_method = method.clone();
                            }
                            if proof.is_some() {
                                o.payment_proof = proof.clone();
                            }
                            push_timeline_entry(
                                o,
                                OrderTimelineEntry {
                                    event_id: rumor_id.clone(),
                                    timestamp: ts,
                                    actor_pubkey: sender_hex.clone(),
                                    kind: OrderMessageKind::PaymentReceipt,
                                    status: verified.then(|| "confirmed".into()),
                                    summary: if verified {
                                        "Kind-17 payment receipt verified".into()
                                    } else {
                                        "Kind-17 payment receipt received (needs verification)"
                                            .into()
                                    },
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                            o.updated_at = o.updated_at.max(ts);
                            o.clone()
                        })
                    };
                    if let Some(buyer_pk) = auto_confirmed_buyer {
                        let oid_notify = order_id.clone();
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "shop_k17_auto_confirm_notify",
                            async move {
                                let _ = super::actions::send_order_message(
                                    &buyer_pk,
                                    OrderMessageContent::new_status(
                                        &oid_notify,
                                        "confirmed",
                                        Some("Payment cryptographically verified"),
                                    ),
                                )
                                .await;
                            },
                        );
                    }
                    updated
                }
            } else {
                None
            }
        };
        if let Some(updated) = target_updated {
            let _ = update_persisted_order(&updated).await;
        }
        return Ok(());
    }

    if kind_num == KIND_ORDER_MESSAGE {
        let rumor_id = rumor.id.map(|id| id.to_hex());
        let has_type_tag = rumor
            .tags
            .iter()
            .any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"));
        // When a `type` tag is present, decode via `parse_order_message_from_rumor` FIRST so
        // tag-vs-JSON conflicts are rejected and string-typed Kind-16 rumors unpack properly.
        let parsed = if has_type_tag {
            serde_json::from_str::<OrderMessageContent>(&rumor.content)
                .ok()
                .filter(|c| {
                    let tag_oid = first_tag_value(&rumor.tags, "order").unwrap_or_default();
                    tag_oid.is_empty() || c.order_id == tag_oid
                })
                .or_else(|| parse_order_message_from_rumor(rumor))
        } else {
            serde_json::from_str::<OrderMessageContent>(&rumor.content)
                .ok()
                .or_else(|| parse_order_message_from_rumor(rumor))
        };
        let Some(msg) = parsed else {
            return Ok(());
        };

        if is_self_copy {
            if msg.get_type() == Some(OrderMessageType::OrderCreation)
                && let Some(merchant_pk) =
                    nostrblue_protocol::nip99_commerce::resolve_commerce_counterparty(
                        rumor,
                        &my_pubkey,
                    )
                && !BUYER_ORDERS.read().iter().any(|o| o.order_id == msg.order_id)
                && let Some(items_val) = msg.payload.get("items")
                && let Ok(items) = serde_json::from_value::<Vec<OrderItem>>(items_val.clone())
            {
                let order = ShopOrder {
                    order_id: msg.order_id.clone(),
                    buyer_pubkey: my_pubkey,
                    merchant_pubkey: merchant_pk,
                    items,
                    amount_sats: msg
                        .payload
                        .get("amount_sats")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    currency: msg
                        .payload
                        .get("currency")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    amount_grains: msg
                        .payload
                        .get("amount_grains")
                        .and_then(|v| v.as_u64()),
                    amount_bch_sats: msg
                        .payload
                        .get("amount_bch_sats")
                        .and_then(|v| v.as_u64()),
                    status: OrderStatus::Pending,
                    shipping_option: msg
                        .payload
                        .get("shipping_option")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    shipping_address: msg
                        .payload
                        .get("shipping_address")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    created_at: msg.timestamp,
                    updated_at: msg.timestamp,
                    event_market_coord: msg
                        .payload
                        .get("event_market_coord")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    event_occurrence_coord: msg
                        .payload
                        .get("event_occurrence_coord")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    fulfillment_mode: msg
                        .payload
                        .get("fulfillment_mode")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    pickup_claim_code: msg
                        .payload
                        .get("pickup_claim_code")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    ..Default::default()
                };
                add_buyer_order(order).await;
            } else if msg.get_type() == Some(OrderMessageType::Message) {
                // Sync our own outgoing Type-5 chat messages across devices
                let _ = process_order_message_with_id(&msg, Some(&sender_hex), rumor_id.as_deref())
                    .await;
            } else if matches!(
                msg.get_type(),
                Some(OrderMessageType::PaymentRequest)
                    | Some(OrderMessageType::StatusUpdate)
                    | Some(OrderMessageType::ShippingUpdate)
            ) {
                // Sync our own merchant-sent PaymentRequest/StatusUpdate/ShippingUpdate self-copies
                // across multi-device Seller Studio sessions.
                let updated = {
                    let mut s_orders = SELLER_ORDERS.write();
                    s_orders
                        .iter_mut()
                        .find(|o| {
                            o.order_id == msg.order_id
                                && o.merchant_pubkey.eq_ignore_ascii_case(&my_pubkey)
                        })
                        .map(|order| {
                            match msg.get_type() {
                                Some(OrderMessageType::PaymentRequest) => {
                                    if let Some(req) = msg
                                        .payload
                                        .get("proof")
                                        .or_else(|| msg.payload.get("reference"))
                                        .and_then(|v| v.as_str())
                                    {
                                        order.payment_request = Some(req.to_string());
                                    }
                                    if let Ok(opts) = serde_json::from_value::<Vec<OrderPaymentOption>>(
                                        msg.payload
                                            .get("payment_options")
                                            .cloned()
                                            .unwrap_or(serde_json::Value::Null),
                                    ) && !opts.is_empty()
                                    {
                                        order.payment_options = opts;
                                    }
                                }
                                Some(OrderMessageType::StatusUpdate) => {
                                    let reopens_id = msg
                                        .payload
                                        .get("reopens")
                                        .and_then(|v| v.as_str())
                                        .map(String::from);
                                    if let Some(st) = msg
                                        .payload
                                        .get("status")
                                        .and_then(|v| v.as_str())
                                        .and_then(OrderStatus::from_str)
                                    {
                                        let blocked = (order.status == OrderStatus::Completed
                                            && st != OrderStatus::Completed)
                                            || (order.status == OrderStatus::Cancelled
                                                && st != OrderStatus::Cancelled
                                                && reopens_id.is_none());
                                        if !blocked {
                                            order.status = st;
                                            if reopens_id.is_some() {
                                                order.reopened_from = reopens_id;
                                            }
                                        }
                                    }
                                }
                                Some(OrderMessageType::ShippingUpdate) => {
                                    if let Some(ss) = msg
                                        .payload
                                        .get("status")
                                        .and_then(|v| v.as_str())
                                        .and_then(ShippingStatus::from_str)
                                    {
                                        order.shipping_status = Some(ss);
                                    }
                                    if let Some(c) = msg
                                        .payload
                                        .get("carrier")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        order.carrier = Some(c.to_string());
                                    }
                                    if let Some(t) = msg
                                        .payload
                                        .get("tracking_number")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        order.tracking_number = Some(t.to_string());
                                    }
                                }
                                _ => {}
                            }
                            order.updated_at = order.updated_at.max(msg.timestamp);
                            order.clone()
                        })
                };
                if let Some(ord) = updated {
                    let _ = update_persisted_order(&ord).await;
                }
            }
            return Ok(());
        }

        process_order_message_with_id(&msg, Some(&sender_hex), rumor_id.as_deref()).await?;
    }
    Ok(())
}

/// Listen for order updates via NIP-17 gift wrap messages (manual refresh / catch-up).
pub async fn listen_for_order_updates() -> Result<()> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let my_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "shop::listen_for_order_updates",
    )
    .await;
    let dm_relays = crate::stores::relay::specialty::ensure_dm_relays_connected(&client).await;
    if dm_relays.is_empty() {
        return Err("No DM relays could be connected".to_string());
    }
    let filter = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(my_pubkey)
        .limit(100);
    let events = crate::stores::relay::connection::fetch_events_from_relays(
        &client,
        filter,
        dm_relays,
        Duration::from_secs(10),
    )
    .await
    .map_err(|e| format!("Failed to fetch gift wraps: {}", e))?;
    let unwrap_signer = crate::stores::signer::get_signer().map(|s| s.as_nostr_signer());
    let is_local = crate::stores::signer::is_active_signer_local();
    for event in events.iter() {
        let event_id = event.id.to_hex();
        if PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&event_id)
        {
            continue;
        }
        let Some(ref signer) = unwrap_signer else {
            continue;
        };
        if let Ok(unwrapped) =
            crate::stores::signer::unwrap_gift_wrap_typed(&**signer, event, is_local).await
        {
            if nostrblue_protocol::nip99_commerce::is_commerce_rumor(&unwrapped.rumor)
                && let Err(e) = apply_commerce_rumor(&unwrapped.rumor).await
            {
                log::warn!("Failed to apply commerce rumor: {e}");
            }
            PROCESSED_ORDER_EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(event_id, ());
        }
    }
    Ok(())
}
