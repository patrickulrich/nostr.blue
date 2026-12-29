//! Order wire codecs (`OrderMessageContent`, Kind-16/17 tags & rumor fallback),
//! NIP-17 gift wrap sending, and cryptographic 5-rail payment proof verification.

use super::*;
use crate::utils::event::first_tag_value;
use nostrblue_protocol::nip99_commerce::{
    parse_commerce_extension_tag, WIRE_TAG_COMMERCE_EXT,
};

/// Order message content structure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderMessageContent {
    /// Message type (serializes as string for compatibility).
    pub message_type: String,
    /// Order ID.
    pub order_id: String,
    /// Message payload (depends on type).
    pub payload: serde_json::Value,
    /// Timestamp.
    pub timestamp: u64,
}

impl OrderMessageContent {
    /// Get the message type as enum (supports both string and numeric `"1".."5"` formats).
    pub fn get_type(&self) -> Option<OrderMessageType> {
        if let Some(t) = OrderMessageType::from_str(&self.message_type) {
            return Some(t);
        }
        if let Ok(num) = self.message_type.parse::<u8>() {
            return OrderMessageType::from_u8(num);
        }
        None
    }

    pub fn new_order(
        order_id: &str,
        items: Vec<OrderItem>,
        shipping_address: Option<String>,
        amount_sats: u64,
        shipping_option: Option<String>,
    ) -> Self {
        Self::new_order_with_currency(
            order_id,
            items,
            shipping_address,
            amount_sats,
            None,
            None,
            None,
            shipping_option,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_order_with_currency(
        order_id: &str,
        items: Vec<OrderItem>,
        shipping_address: Option<String>,
        amount_sats: u64,
        currency: Option<&str>,
        amount_grains: Option<u64>,
        amount_bch_sats: Option<u64>,
        shipping_option: Option<String>,
    ) -> Self {
        let mut payload = serde_json::json!({
            "items": items,
            "shipping_address": shipping_address,
            "amount_sats": amount_sats,
            "shipping_option": shipping_option,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(curr) = currency {
                obj.insert(
                    "currency".to_string(),
                    serde_json::Value::String(curr.to_string()),
                );
            }
            if let Some(grains) = amount_grains {
                obj.insert("amount_grains".to_string(), grains.into());
            }
            if let Some(bch_sats) = amount_bch_sats {
                obj.insert("amount_bch_sats".to_string(), bch_sats.into());
            }
        }
        Self {
            message_type: OrderMessageType::OrderCreation.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    /// Attach optional Event Market pickup metadata, buyer contact, or shipping quote snapshot.
    pub fn with_order_extras(
        mut self,
        fulfillment_mode: Option<&str>,
        event_market_coord: Option<&str>,
        event_occurrence_coord: Option<&str>,
        pickup_claim_code: Option<&str>,
        pickup_receipt_commitment: Option<&str>,
        buyer_note: Option<&str>,
    ) -> Self {
        if let Some(obj) = self.payload.as_object_mut() {
            if let Some(fm) = fulfillment_mode.filter(|s| !s.trim().is_empty()) {
                obj.insert("fulfillment_mode".into(), fm.into());
            }
            if let Some(m) = event_market_coord.filter(|s| !s.trim().is_empty()) {
                obj.insert("event_market_coord".into(), m.into());
            }
            if let Some(o) = event_occurrence_coord.filter(|s| !s.trim().is_empty()) {
                obj.insert("event_occurrence_coord".into(), o.into());
            }
            if let Some(c) = pickup_claim_code.filter(|s| !s.trim().is_empty()) {
                obj.insert("pickup_claim_code".into(), c.into());
            }
            if let Some(cm) = pickup_receipt_commitment.filter(|s| !s.trim().is_empty()) {
                obj.insert("pickup_receipt_commitment".into(), cm.into());
            }
            if let Some(n) = buyer_note.filter(|s| !s.trim().is_empty()) {
                obj.insert("note".into(), n.into());
            }
        }
        self
    }

    pub fn new_payment(order_id: &str, payment_method: &str, payment_proof: &str) -> Self {
        Self {
            message_type: OrderMessageType::PaymentRequest.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "method": payment_method,
                "proof": payment_proof,
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct a market-spec Kind-16 Type-2 Payment Request carrying multiple
    /// structured `["payment", medium, reference, detail?]` options.
    pub fn new_payment_options(
        order_id: &str,
        options: Vec<OrderPaymentOption>,
        currency: Option<&str>,
        amount_minor: Option<u64>,
    ) -> Self {
        let first = options.first();
        let method = first.map(|o| o.medium.as_str()).unwrap_or("scruple");
        let reference = first
            .and_then(|o| o.detail.as_deref().or(Some(o.reference.as_str())))
            .unwrap_or("");
        let mut payload = serde_json::json!({
            "kind": "payment_request",
            "method": method,
            "proof": reference,
            "payment_options": options,
        });
        if let Some(obj) = payload.as_object_mut()
            && let Some(curr) = currency
        {
            obj.insert(
                "currency".to_string(),
                serde_json::Value::String(curr.to_string()),
            );
            if curr.eq_ignore_ascii_case("grains") {
                if let Some(amt) = amount_minor {
                    obj.insert("amount_grains".to_string(), amt.into());
                }
            } else if curr.eq_ignore_ascii_case("bch-sat") || curr.eq_ignore_ascii_case("bch_sat") {
                if let Some(amt) = amount_minor {
                    obj.insert("amount_bch_sats".to_string(), amt.into());
                }
            } else if let Some(amt) = amount_minor {
                obj.insert("amount_sats".to_string(), amt.into());
            }
        }
        Self {
            message_type: OrderMessageType::PaymentRequest.as_str().to_string(),
            order_id: order_id.to_string(),
            payload,
            timestamp: now_secs(),
        }
    }

    pub fn new_status(order_id: &str, status: &str, message: Option<&str>) -> Self {
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({ "status": status, "message": message }),
            timestamp: now_secs(),
        }
    }

    /// Construct a causal reopen status update (`["reopens", cancel_event_id]`).
    pub fn new_reopen_status(
        order_id: &str,
        restored_status: &str,
        cancel_event_id: &str,
        message: Option<&str>,
    ) -> Self {
        Self {
            message_type: OrderMessageType::StatusUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "status": restored_status,
                "reopens": cancel_event_id,
                "message": message,
            }),
            timestamp: now_secs(),
        }
    }

    pub fn new_shipping_with_status(
        order_id: &str,
        status: &str,
        carrier: &str,
        tracking_number: &str,
    ) -> Self {
        Self {
            message_type: OrderMessageType::ShippingUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "carrier": carrier,
                "tracking_number": tracking_number,
                "status": status,
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct a digital delivery ShippingUpdate carrying download URL, license key, and hash.
    pub fn new_digital_delivery(
        order_id: &str,
        download_url: Option<String>,
        license_key: Option<String>,
        content_hash: Option<String>,
        note: Option<String>,
    ) -> Self {
        Self {
            message_type: OrderMessageType::ShippingUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "status": "delivered",
                "download_url": download_url,
                "license_key": license_key,
                "content_hash": content_hash,
                "note": note,
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct an inline Kind-16 Type-5 encrypted order chat message.
    pub fn new_chat_message(order_id: &str, text: &str, refund_request: bool) -> Self {
        Self {
            message_type: OrderMessageType::Message.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "text": text,
                "refund_request": refund_request,
            }),
            timestamp: now_secs(),
        }
    }

    /// Construct an Event Market private handoff update (`future_market_ready`,
    /// `future_market_revoked`, or `future_market_handed_out`).
    pub fn new_event_handoff(order_id: &str, handoff_event: &str, note: Option<&str>) -> Self {
        Self {
            message_type: OrderMessageType::Message.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!({
                "handoff_event": handoff_event,
                "text": note.unwrap_or(handoff_event),
            }),
            timestamp: now_secs(),
        }
    }
}

/// Build the market-spec tag set for a kind-16 order message from its structured content.
pub(super) fn build_order_message_tags(msg: &OrderMessageContent) -> Vec<Tag> {
    let type_num = msg
        .get_type()
        .map(|t| t.as_u8().to_string())
        .unwrap_or_else(|| "5".to_string());
    let subject = match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => Some("Order Created"),
        Some(OrderMessageType::PaymentRequest) => Some("Payment Request"),
        Some(OrderMessageType::PaymentReceipt) => Some("Payment Receipt"),
        Some(OrderMessageType::StatusUpdate) => Some("Order Status Update"),
        Some(OrderMessageType::ShippingUpdate) => Some("Shipping Update"),
        _ => None,
    };
    let mut tags = vec![
        Tag::custom("type", vec![type_num]),
        Tag::custom("order", vec![msg.order_id.clone()]),
        Tag::custom("alt", vec!["Order message".to_string()]),
    ];
    if let Some(subj) = subject {
        tags.push(Tag::custom("subject", vec![subj.to_string()]));
    }
    match msg.get_type() {
        Some(OrderMessageType::OrderCreation) => {
            if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("grains"))
                && let Some(grains) = msg.payload.get("amount_grains").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom(
                    "amount",
                    vec![grains.to_string(), "grains".to_string()],
                ));
            } else if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("bch-sat") || c.eq_ignore_ascii_case("bch_sat"))
                && let Some(bch_sats) = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom(
                    "amount",
                    vec![bch_sats.to_string(), "bch-sat".to_string()],
                ));
            } else if let Some(amt) = msg.payload.get("amount_sats").and_then(|v| v.as_u64()) {
                tags.push(Tag::custom("amount", vec![amt.to_string()]));
            }
            if let Some(items) = msg.payload.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    let coord = item.get("product_coordinate").and_then(|v| v.as_str());
                    let qty = item.get("quantity").and_then(|v| v.as_u64());
                    if let (Some(c), Some(q)) = (coord, qty) {
                        tags.push(Tag::custom("item", vec![c.to_string(), q.to_string()]));
                    }
                }
            }
            if let Some(addr) = msg.payload.get("shipping_address").and_then(|v| v.as_str())
                && !addr.is_empty()
            {
                tags.push(Tag::custom("address", vec![addr.to_string()]));
            }
            if let Some(ship) = msg.payload.get("shipping_option").and_then(|v| v.as_str())
                && !ship.is_empty()
            {
                tags.push(Tag::custom("shipping", vec![ship.to_string()]));
            }
            if let Some(fm) = msg.payload.get("fulfillment_mode").and_then(|v| v.as_str())
                && !fm.is_empty()
            {
                tags.push(Tag::custom("fulfillment", vec![fm.to_string()]));
            }
            if let Some(mc) = msg.payload.get("event_market_coord").and_then(|v| v.as_str())
                && !mc.is_empty()
            {
                tags.push(Tag::custom("event_market", vec![mc.to_string()]));
            }
            if let Some(oc) = msg
                .payload
                .get("event_occurrence_coord")
                .and_then(|v| v.as_str())
                && !oc.is_empty()
            {
                tags.push(Tag::custom("event_occurrence", vec![oc.to_string()]));
            }
            if let Some(code) = msg
                .payload
                .get("pickup_claim_code")
                .and_then(|v| v.as_str())
                && !code.is_empty()
            {
                tags.push(Tag::custom("pickup_claim_code", vec![code.to_string()]));
            }
        }
        Some(OrderMessageType::PaymentRequest) | Some(OrderMessageType::PaymentReceipt) => {
            if let Some(opts) = msg
                .payload
                .get("payment_options")
                .and_then(|v| serde_json::from_value::<Vec<OrderPaymentOption>>(v.clone()).ok())
                && !opts.is_empty()
            {
                for opt in opts {
                    let mut values = vec![opt.medium, opt.reference];
                    if let Some(detail) = opt.detail.filter(|d| !d.is_empty()) {
                        values.push(detail);
                    }
                    tags.push(Tag::custom("payment", values));
                }
            } else if let (Some(m), Some(p)) = (
                msg.payload.get("method").and_then(|v| v.as_str()),
                msg.payload.get("proof").and_then(|v| v.as_str()),
            ) {
                tags.push(Tag::custom("payment", vec![m.to_string(), p.to_string()]));
            }
            if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("grains"))
                && let Some(grains) = msg.payload.get("amount_grains").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom(
                    "amount",
                    vec![grains.to_string(), "grains".to_string()],
                ));
            } else if msg
                .payload
                .get("currency")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.eq_ignore_ascii_case("bch-sat") || c.eq_ignore_ascii_case("bch_sat"))
                && let Some(bch_sats) = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64())
            {
                tags.push(Tag::custom(
                    "amount",
                    vec![bch_sats.to_string(), "bch-sat".to_string()],
                ));
            } else if let Some(amt) = msg.payload.get("amount_sats").and_then(|v| v.as_u64()) {
                tags.push(Tag::custom("amount", vec![amt.to_string()]));
            }
            let expires_at = msg
                .payload
                .get("expiration")
                .and_then(|v| v.as_u64())
                .filter(|&ts| ts > 0)
                .unwrap_or_else(|| msg.timestamp.saturating_add(3600));
            tags.push(Tag::custom("expiration", vec![expires_at.to_string()]));
        }
        Some(OrderMessageType::StatusUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status", vec![s.to_string()]));
            }
            if let Some(reopens) = msg.payload.get("reopens").and_then(|v| v.as_str())
                && !reopens.is_empty()
            {
                tags.push(Tag::custom("reopens", vec![reopens.to_string()]));
            }
        }
        Some(OrderMessageType::ShippingUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status", vec![s.to_string()]));
            }
            if let Some(c) = msg.payload.get("carrier").and_then(|v| v.as_str())
                && !c.is_empty()
            {
                tags.push(Tag::custom("carrier", vec![c.to_string()]));
            }
            if let Some(t) = msg.payload.get("tracking_number").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                tags.push(Tag::custom("tracking", vec![t.to_string()]));
            }
            if let Some(u) = msg.payload.get("download_url").and_then(|v| v.as_str())
                && !u.is_empty()
            {
                tags.push(Tag::custom("download", vec![u.to_string()]));
            }
            if let Some(k) = msg.payload.get("license_key").and_then(|v| v.as_str())
                && !k.is_empty()
            {
                tags.push(Tag::custom("license", vec![k.to_string()]));
            }
            if let Some(h) = msg.payload.get("content_hash").and_then(|v| v.as_str())
                && !h.is_empty()
            {
                tags.push(Tag::custom("hash", vec!["sha256".to_string(), h.to_string()]));
            }
        }
        Some(OrderMessageType::Message) => {
            tags.push(Tag::custom(
                "subject",
                vec![format!("Order {} message", msg.order_id)],
            ));
            if let Some(he) = msg.payload.get("handoff_event").and_then(|v| v.as_str())
                && !he.is_empty()
            {
                let ext_json = serde_json::json!({
                    "orderId": msg.order_id,
                    "note": msg.payload.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                });
                tags.push(Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    vec!["1".to_string(), he.to_string(), ext_json.to_string()],
                ));
            }
        }
        None => {}
    }
    tags
}

/// Parse a market-spec kind-16 order message from a rumor's tags and optional
/// structured JSON `rumor.content` (supporting both numeric `1`..`5` tags and
/// string-typed `order`/`payment_request`/`payment_proof`/`status_update`/
/// `shipping_update`/`receipt`/`message` JSON payloads while rejecting conflicts).
pub(super) fn parse_order_message_from_rumor(
    rumor: &nostr::event::UnsignedEvent,
) -> Option<OrderMessageContent> {
    let type_str = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.as_str());

    let content_json = rumor
        .content
        .trim()
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(rumor.content.trim()).ok())
        .flatten();
    let content_obj = content_json.as_ref().and_then(|v| v.as_object());

    let ext = parse_commerce_extension_tag(rumor).ok().flatten();
    let raw_type_lower = type_str.map(|s| s.trim().to_ascii_lowercase());
    let message_type = match type_str {
        Some(raw) => raw
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(raw))?,
        None if ext.is_some() => OrderMessageType::Message,
        None => {
            // Fallback to JSON `type` / `message_type` when `type` tag is absent.
            let json_type = content_obj
                .and_then(|o| {
                    o.get("type")
                        .or_else(|| o.get("message_type"))
                        .and_then(|v| v.as_str())
                })?;
            json_type
                .parse::<u8>()
                .ok()
                .and_then(OrderMessageType::from_u8)
                .or_else(|| OrderMessageType::from_str(json_type))?
        }
    };

    // Reject tag-vs-JSON type conflicts when both specify a type.
    if let (Some(tag_t), Some(json_t)) = (
        type_str,
        content_obj.and_then(|o| {
            o.get("type")
                .or_else(|| o.get("message_type"))
                .and_then(|v| v.as_str())
        }),
    ) {
        let parsed_tag = tag_t
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(tag_t));
        let parsed_json = json_t
            .parse::<u8>()
            .ok()
            .and_then(OrderMessageType::from_u8)
            .or_else(|| OrderMessageType::from_str(json_t));
        if parsed_tag.is_some() && parsed_json.is_some() && parsed_tag != parsed_json {
            return None;
        }
    }

    let tag_order_id = first_tag_value(&rumor.tags, "order").unwrap_or_default();
    let json_order_id = content_obj
        .and_then(|o| {
            o.get("orderId")
                .or_else(|| o.get("order_id"))
                .or_else(|| o.get("id"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !tag_order_id.is_empty()
        && let Some(j_oid) = json_order_id
        && j_oid != tag_order_id
    {
        // Reject conflicting order IDs between tags and JSON body.
        return None;
    }
    let order_id = if !tag_order_id.is_empty() {
        tag_order_id
    } else {
        json_order_id.unwrap_or_default().to_string()
    };

    let mut payload = serde_json::Map::new();

    if let Some(ext_parsed) = ext {
        payload.insert(
            "handoff_event".into(),
            serde_json::Value::String(ext_parsed.extension_type),
        );
        if let Some(note) = ext_parsed.payload.get("note").and_then(|v| v.as_str()) {
            payload.insert("text".into(), serde_json::Value::String(note.to_string()));
        }
    }

    // Parse standard string-typed Kind-16 JSON `rumor.content` fields first (tags override if present).
    if let Some(obj) = content_obj {
        let json_str = |keys: &[&str]| -> Option<String> {
            for k in keys {
                if let Some(s) = obj
                    .get(*k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
            None
        };
        let json_u64 = |keys: &[&str]| -> Option<u64> {
            for k in keys {
                if let Some(v) = obj.get(*k) {
                    if let Some(n) = v.as_u64() {
                        return Some(n);
                    }
                    if let Some(n) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                        return Some(n);
                    }
                }
            }
            None
        };

        match message_type {
            OrderMessageType::OrderCreation => {
                if let Some(addr) = json_str(&["shippingAddress", "shipping_address", "address"]) {
                    payload.insert("shipping_address".into(), addr.into());
                }
                if let Some(note) = json_str(&["note", "message", "text"]) {
                    payload.insert("note".into(), note.into());
                }
                if let Some(ship_opt) = json_str(&["shippingOption", "shipping_option", "shipping"])
                {
                    payload.insert("shipping_option".into(), ship_opt.into());
                }
                if let Some(quote_val) = obj.get("shippingQuote").or_else(|| obj.get("shipping_quote"))
                    && let Ok(q_str) = serde_json::to_string(quote_val)
                {
                    payload.insert("shipping_quote_json".into(), q_str.into());
                }
                if let Some(amt) = json_u64(&["amountSats", "amount_sats", "totalSats", "amount"]) {
                    payload.insert("amount_sats".into(), amt.into());
                }
                if let Some(arr) = obj.get("items").and_then(|v| v.as_array()) {
                    let parsed_items: Vec<serde_json::Value> = arr
                        .iter()
                        .filter_map(|entry| {
                            let o = entry.as_object()?;
                            let coord = o
                                .get("product_coordinate")
                                .or_else(|| o.get("productCoordinate"))
                                .or_else(|| o.get("coordinate"))
                                .or_else(|| o.get("productId"))
                                .and_then(|v| v.as_str())?
                                .trim();
                            let qty = o
                                .get("quantity")
                                .or_else(|| o.get("qty"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(1) as u32;
                            if coord.is_empty() {
                                return None;
                            }
                            Some(serde_json::json!({
                                "product_coordinate": coord,
                                "quantity": qty
                            }))
                        })
                        .collect();
                    if !parsed_items.is_empty() {
                        payload.insert("items".into(), serde_json::Value::Array(parsed_items));
                    }
                }
            }
            OrderMessageType::PaymentRequest => {
                let is_proof = raw_type_lower.as_deref() == Some("payment_proof")
                    || obj.contains_key("preimage")
                    || obj.contains_key("txid")
                    || obj.contains_key("token");
                if is_proof {
                    if let Some(preimage) = json_str(&["preimage", "paymentPreimage"]) {
                        payload.insert("proof".into(), preimage.into());
                        payload.insert("method".into(), "lightning".into());
                    } else if let Some(tok) = json_str(&["token", "proof"]) {
                        payload.insert("proof".into(), tok.into());
                    } else if let Some(txid) = json_str(&["txid", "txHash"]) {
                        payload.insert("proof".into(), txid.into());
                    }
                    if let Some(inv) = json_str(&["invoice", "bolt11", "paymentRequest"]) {
                        payload.insert("reference".into(), inv.into());
                    }
                    if let Some(ph) = json_str(&["paymentHash", "payment_hash"]) {
                        payload.insert("payment_hash".into(), ph.into());
                    }
                    if let Some(m) = json_str(&["method", "medium"]) {
                        payload.insert("method".into(), m.into());
                    }
                } else {
                    payload.insert("kind".into(), "payment_request".into());
                    if let Some(inv) = json_str(&["invoice", "bolt11", "paymentRequest", "payment_request"]) {
                        payload.insert("reference".into(), inv.clone().into());
                        payload.insert("proof".into(), inv.clone().into());
                        if !payload.contains_key("method") {
                            let inferred = if inv.to_ascii_lowercase().starts_with("lnbc")
                                || inv.to_ascii_lowercase().starts_with("lntb")
                            {
                                "lightning"
                            } else {
                                "payment"
                            };
                            payload.insert("method".into(), inferred.into());
                        }
                    }
                    if let Some(m) = json_str(&["method", "medium"]) {
                        payload.insert("method".into(), m.into());
                    }
                    if let Some(amt) = json_u64(&["amountSats", "amount_sats", "amount"]) {
                        payload.insert("amount_sats".into(), amt.into());
                    }
                    if let Some(opts) = obj.get("paymentOptions").or_else(|| obj.get("payment_options")) {
                        payload.insert("payment_options".into(), opts.clone());
                    }
                }
            }
            OrderMessageType::PaymentReceipt => {
                payload.insert("kind".into(), "payment_receipt".into());
                if let Some(preimage) = json_str(&["preimage", "paymentPreimage", "proof"]) {
                    payload.insert("proof".into(), preimage.into());
                }
                if let Some(ph) = json_str(&["paymentHash", "payment_hash"]) {
                    payload.insert("payment_hash".into(), ph.into());
                }
                if let Some(inv) = json_str(&["invoice", "bolt11", "reference"]) {
                    payload.insert("reference".into(), inv.into());
                }
                if let Some(m) = json_str(&["method", "medium"]) {
                    payload.insert("method".into(), m.into());
                }
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(amt) = json_u64(&["amountSats", "amount_sats", "amount"]) {
                    payload.insert("amount_sats".into(), amt.into());
                }
            }
            OrderMessageType::StatusUpdate => {
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(m) = json_str(&["message", "note", "reason", "text"]) {
                    payload.insert("message".into(), m.into());
                }
                if let Some(reopens) = json_str(&["reopens", "reopensEventId"]) {
                    payload.insert("reopens".into(), reopens.into());
                }
            }
            OrderMessageType::ShippingUpdate => {
                if let Some(st) = json_str(&["status"]) {
                    payload.insert("status".into(), st.into());
                }
                if let Some(c) = json_str(&["carrier"]) {
                    payload.insert("carrier".into(), c.into());
                }
                if let Some(t) = json_str(&["trackingNumber", "tracking_number", "tracking"]) {
                    payload.insert("tracking_number".into(), t.into());
                }
                if let Some(url) = json_str(&["trackingUrl", "tracking_url"])
                    && nostrblue_protocol::validation::is_valid_http_url(&url)
                {
                    payload.insert("tracking_url".into(), url.into());
                }
                if let Some(dl) = json_str(&["downloadUrl", "download_url", "download"])
                    && nostrblue_protocol::validation::is_valid_http_url(&dl)
                {
                    payload.insert("download_url".into(), dl.into());
                }
                if let Some(lic) = json_str(&["licenseKey", "license_key", "license"]) {
                    payload.insert("license_key".into(), lic.into());
                }
                if let Some(m) = json_str(&["message", "note"]) {
                    payload.insert("message".into(), m.into());
                }
            }
            OrderMessageType::Message => {
                if let Some(text) = json_str(&["note", "text", "message"]) {
                    payload.insert("text".into(), text.into());
                }
            }
        }
    }

    if message_type == OrderMessageType::Message
        && !rumor.content.trim().is_empty()
        && !payload.contains_key("text")
    {
        payload.insert("text".into(), serde_json::Value::String(rumor.content.clone()));
    }

    let items: Vec<serde_json::Value> = rumor
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("item"))
        .filter_map(|t| {
            let s = t.as_slice();
            let coord = s.get(1)?.as_str();
            let qty = s.get(2).and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
            Some(serde_json::json!({ "product_coordinate": coord, "quantity": qty }))
        })
        .collect();
    if !items.is_empty() {
        payload.insert("items".into(), serde_json::Value::Array(items));
    }
    if let Some(amount_tag) = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("amount"))
    {
        let s = amount_tag.as_slice();
        if let Some(amt_str) = s.get(1)
            && let Ok(n) = amt_str.parse::<u64>()
        {
            let unit = s.get(2).map(|u| u.trim().to_ascii_lowercase());
            if matches!(unit.as_deref(), Some("grains") | Some("grain")) {
                payload.insert("currency".into(), "grains".into());
                payload.insert("amount_grains".into(), n.into());
                payload.insert("amount_sats".into(), 0u64.into());
            } else if matches!(unit.as_deref(), Some("bch-sat") | Some("bch_sat")) {
                payload.insert("currency".into(), "bch-sat".into());
                payload.insert("amount_bch_sats".into(), n.into());
                payload.insert("amount_sats".into(), 0u64.into());
            } else {
                payload.insert("amount_sats".into(), n.into());
            }
        }
    }
    for (payload_key, tag_name) in [
        ("status", "status"),
        ("reopens", "reopens"),
        ("carrier", "carrier"),
        ("tracking_number", "tracking"),
        ("shipping_address", "address"),
        ("shipping_option", "shipping"),
        ("fulfillment_mode", "fulfillment"),
        ("event_market_coord", "event_market"),
        ("event_occurrence_coord", "event_occurrence"),
        ("pickup_claim_code", "pickup_claim_code"),
        ("download_url", "download"),
        ("license_key", "license"),
    ] {
        if let Some(v) = first_tag_value(&rumor.tags, tag_name) {
            if payload_key == "download_url"
                && !nostrblue_protocol::validation::is_valid_http_url(&v)
            {
                continue;
            }
            payload.insert(payload_key.into(), v.into());
        }
    }
    if message_type == OrderMessageType::ShippingUpdate
        && !payload.contains_key("status")
        && (payload.contains_key("carrier")
            || payload.contains_key("tracking_number")
            || payload.contains_key("tracking_url"))
    {
        payload.insert("status".into(), "shipped".into());
    }
    // Extract ALL payment tags (`["payment", medium, reference, proof?]`)
    let payment_tags = nostrblue_protocol::nip99_commerce::parse_commerce_payment_tags(rumor);
    if !payment_tags.is_empty() {
        let options: Vec<OrderPaymentOption> = payment_tags
            .iter()
            .map(|p| OrderPaymentOption {
                medium: p.medium.clone(),
                reference: p.reference.clone(),
                detail: p.proof.clone(),
            })
            .collect();
        if let Ok(val) = serde_json::to_value(&options) {
            payload.insert("payment_options".into(), val);
        }
    }
    if let Some(first_pay) = payment_tags.first() {
        payload.insert("method".into(), first_pay.medium.clone().into());
        payload.insert("reference".into(), first_pay.reference.clone().into());
        if let Some(ref proof) = first_pay.proof {
            payload.insert("proof".into(), proof.clone().into());
        } else {
            payload.insert("proof".into(), first_pay.reference.clone().into());
        }
    }
    let out_type = if raw_type_lower.as_deref() == Some("payment_proof") {
        "payment_proof".to_string()
    } else if raw_type_lower.as_deref() == Some("payment_request") {
        payload.insert("kind".into(), "payment_request".into());
        OrderMessageType::PaymentRequest.as_str().to_string()
    } else {
        message_type.as_str().to_string()
    };
    Some(OrderMessageContent {
        message_type: out_type,
        order_id,
        payload: serde_json::Value::Object(payload),
        timestamp: rumor.created_at.as_secs(),
    })
}

/// Create and send NIP-17 gift-wrapped events strictly to recipient & sender inbox relays.
pub(super) async fn send_gift_wrapped_rumor(
    client: &nostr_sdk::client::Client,
    signer: &crate::stores::signer::SignerType,
    recipient_pk: PublicKey,
    sender_pk: PublicKey,
    rumor: nostr::event::UnsignedEvent,
    _log_context: &str,
) -> Result<(String, String)> {
    let signer_arc = signer.as_nostr_signer();
    let receiver_urls = inbox_relay_urls(client, recipient_pk).await;
    if receiver_urls.is_empty() {
        return Err(
            "Recipient has no inbox relays (NIP-17 kind 10050); the order message \
             was not sent anywhere else."
                .to_string(),
        );
    }
    let sender_urls = inbox_relay_urls(client, sender_pk).await;
    if sender_urls.is_empty() {
        return Err(
            "You have no inbox relays (NIP-17 kind 10050); set them in Settings → \
             Relays so your copy of the order can be stored."
                .to_string(),
        );
    }
    let receiver_gift_wrap =
        crate::stores::signer::gift_wrap(&*signer_arc, recipient_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?;
    let sender_gift_wrap = crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor)
        .await
        .map_err(|e| format!("Failed to create sender gift wrap: {}", e))?;
    let receiver_event_id = receiver_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::Shop,
        receiver_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue the order message: {e}"))?;
    let sender_event_id = sender_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        sender_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::Shop,
        sender_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue your copy of the order message: {e}"))?;
    Ok((receiver_event_id, sender_event_id))
}

/// The NIP-17 inbox relay URLs of `pk` (kind 10050), as strings.
pub(super) async fn inbox_relay_urls(
    _client: &nostr_sdk::client::Client,
    pk: PublicKey,
) -> Vec<String> {
    crate::stores::dms::inbox_relay_urls_for(pk).await
}

/// Whether `sender` may send a merchant-side update for `order`.
pub fn sender_is_merchant(merchant_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(merchant_pubkey))
}

/// Whether `sender` is the authenticated buyer of `order`.
pub fn sender_is_buyer(buyer_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(buyer_pubkey))
}

/// Recompute the merchant's authoritative total from their own cached listings & shipping.
///
/// Outcome of seller-side authoritative total computation for an incoming order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SellerPriceError {
    /// Buyer requested settlement in a currency/asset incompatible with the listing
    /// (e.g. BCH sats or Scruple grains for a BTC-only listing). Reject order outright.
    CrossAssetMismatch(String),
    /// Listing, shipping option, or live FX rate is not currently cached/resolvable.
    /// Order may be stored as `price_unverified = true` and MUST NOT auto-confirm.
    Unresolved(String),
}

/// Order context required for fail-closed authoritative seller total evaluation.
pub(super) struct SellerTotalContext<'a> {
    pub items: &'a [OrderItem],
    pub shipping_option: Option<&'a str>,
    pub shipping_address: Option<&'a str>,
    pub shipping_quote_json: Option<&'a str>,
    pub fulfillment_mode: Option<&'a str>,
    pub event_market_coord: Option<&'a str>,
    pub merchant_pubkey: &'a str,
    pub asset: crate::services::payments::asset::PaymentAsset,
}

fn parse_destination_from_shipping_address(
    addr: &str,
) -> Option<nostrblue_protocol::nip99_commerce::ShippingDestination> {
    let lines: Vec<&str> = addr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Tel:") && !l.starts_with("Note:"))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let country_idx = lines
        .iter()
        .rposition(|l| l.len() == 2 && l.bytes().all(|b| b.is_ascii_alphabetic()))?;
    let country = lines[country_idx].to_ascii_uppercase();
    let (mut subdivision, mut postal_code) = (None, None);
    if country_idx > 0 {
        let parts: Vec<&str> = lines[country_idx - 1]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        match parts.as_slice() {
            [_, sub, postal] => {
                subdivision = Some((*sub).to_string());
                postal_code = Some((*postal).to_string());
            }
            [_, second] => {
                if second.chars().any(|c| c.is_ascii_digit()) {
                    postal_code = Some((*second).to_string());
                } else {
                    subdivision = Some((*second).to_string());
                }
            }
            _ => {}
        }
    }
    Some(nostrblue_protocol::nip99_commerce::ShippingDestination {
        country,
        subdivision,
        postal_code,
    })
}

fn build_seller_shipping_rates() -> nostrblue_protocol::nip99_commerce::ShippingPricingRates {
    use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
    if dioxus::core::Runtime::try_current().is_none() {
        return nostrblue_protocol::nip99_commerce::ShippingPricingRates::default();
    }
    let btc_map = BTC_PRICES.resolve().data().peek().clone();
    let bch_map = BCH_PRICES.resolve().data().peek().clone();
    let btc_usd = btc_map.get("USD").copied().filter(|&v| v > 0.0);
    let bch_usd = bch_map.get("USD").copied().filter(|&v| v > 0.0);
    let mut fiat_usd_rates = std::collections::BTreeMap::new();
    fiat_usd_rates.insert("USD".to_string(), 1.0);
    if let Some(usd_per_btc) = btc_usd {
        for (code, fiat_per_btc) in &btc_map {
            if *fiat_per_btc > 0.0 && code != "USD" {
                fiat_usd_rates.insert(code.to_ascii_uppercase(), usd_per_btc / fiat_per_btc);
            }
        }
    }
    nostrblue_protocol::nip99_commerce::ShippingPricingRates {
        btc_usd,
        bch_usd,
        fiat_usd_rates,
    }
}

fn convert_amount_to_asset(
    amount: f64,
    currency: &str,
    asset: crate::services::payments::asset::PaymentAsset,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> Option<(u64, bool)> {
    use crate::services::payments::asset::PaymentAsset;
    use nostrblue_protocol::nip99_commerce::{
        convert_shipping_minor_exact, money_to_minor_units, normalize_currency_identity,
    };
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    if amount == 0.0 {
        return Some((0, false));
    }
    let norm = normalize_currency_identity(currency);
    let minor = money_to_minor_units(amount, &norm)?;
    let target_currency = match asset {
        PaymentAsset::BtcSats => "SATS",
        PaymentAsset::BchSats => "BCH-SAT",
        PaymentAsset::ScrupleGrains => "GRAINS",
    };
    let is_fiat = !matches!(
        norm.as_str(),
        "BTC" | "SATS" | "MSATS" | "BCH" | "BCH-SAT" | "XSL" | "GRAINS"
    );
    if let Ok(conv) = convert_shipping_minor_exact(minor, &norm, target_currency, rates) {
        return Some((conv, is_fiat));
    }
    // Fallback to crate::services::btc_price helpers when rates snapshot is empty (e.g. unit tests)
    match asset {
        PaymentAsset::BtcSats if is_fiat => {
            crate::services::btc_price::fiat_to_sats(amount, currency).map(|s| (s, true))
        }
        PaymentAsset::BchSats if is_fiat => {
            crate::services::btc_price::fiat_to_bch_sats(amount, currency).map(|s| (s, true))
        }
        _ => None,
    }
}

/// Pure, testable seller authoritative total evaluator operating on resolved catalog,
/// shipping option, FX rates, and Event Market authorization state.
pub(super) fn evaluate_authoritative_seller_total(
    ctx: &SellerTotalContext<'_>,
    resolved_products: &[(OrderItem, Product)],
    resolved_shipping: Option<&ShippingOption>,
    inherited_collection_shipping: &HashSet<String>,
    verified_event_pickup: bool,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> std::result::Result<(u64, bool), SellerPriceError> {
    use crate::services::payments::asset::PaymentAsset;
    use nostrblue_protocol::nip99_commerce::{
        convert_shipping_minor_exact, money_to_minor_units, quote_shipping_policy,
        QuoteItemFulfillment, ShippingPolicyQuote, ShippingQuoteItem, SHIPPING_POLICY_DTAG,
    };

    if resolved_products.is_empty() {
        return Err(SellerPriceError::Unresolved("order has no items".into()));
    }

    let mut total: u64 = 0;
    let mut any_fiat_quoted = false;
    let mut has_physical_items = false;

    for (item, product) in resolved_products {
        if item.quantity == 0 {
            return Err(SellerPriceError::Unresolved("item quantity is zero".into()));
        }
        if product.price_evidence_malformed {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed price evidence",
                product.title
            )));
        }
        if product.shipping_adjustments_malformed {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed shipping adjustments",
                product.title
            )));
        }
        if product
            .shipping_option_refs
            .iter()
            .any(|r| r.extra_cost_malformed)
        {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' has malformed shipping extra_cost",
                product.title
            )));
        }
        if !product.format.is_digital() {
            has_physical_items = true;
        }

        let unit_minor = match ctx.asset {
            PaymentAsset::ScrupleGrains => match product.price.to_grains() {
                Some(g) => g,
                None => {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not Scruple (XSL/grains)",
                        product.title, product.price.currency
                    )));
                }
            },
            PaymentAsset::BchSats => {
                if let Some(native_bch) = product.price.to_bch_sats() {
                    native_bch
                } else if product.price.is_fiat() {
                    any_fiat_quoted = true;
                    convert_amount_to_asset(
                        product.price.amount,
                        &product.price.currency,
                        PaymentAsset::BchSats,
                        rates,
                    )
                    .map(|(v, _)| v)
                    .ok_or_else(|| {
                        SellerPriceError::Unresolved(format!(
                            "BCH FX rate unavailable for {}",
                            product.price.currency
                        ))
                    })?
                } else {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not BCH or fiat",
                        product.title, product.price.currency
                    )));
                }
            }
            PaymentAsset::BtcSats => {
                if product.price.to_grains().is_some() || product.price.to_bch_sats().is_some() {
                    return Err(SellerPriceError::CrossAssetMismatch(format!(
                        "listing '{}' is priced in {}, not BTC/sats",
                        product.title, product.price.currency
                    )));
                }
                if product.price.is_fiat() {
                    any_fiat_quoted = true;
                }
                product
                    .price
                    .to_sats()
                    .or_else(|| {
                        convert_amount_to_asset(
                            product.price.amount,
                            &product.price.currency,
                            PaymentAsset::BtcSats,
                            rates,
                        )
                        .map(|(v, _)| v)
                    })
                    .ok_or_else(|| {
                        SellerPriceError::Unresolved(format!(
                            "BTC FX rate unavailable for {}",
                            product.price.currency
                        ))
                    })?
            }
        };
        let line_total = unit_minor
            .checked_mul(item.quantity as u64)
            .ok_or_else(|| SellerPriceError::Unresolved("line total arithmetic overflow".into()))?;
        total = total
            .checked_add(line_total)
            .ok_or_else(|| SellerPriceError::Unresolved("order total arithmetic overflow".into()))?;
    }

    let selected_ship_ref = ctx.shipping_option.map(str::trim).filter(|s| !s.is_empty());
    match selected_ship_ref {
        Some(ship_ref) => {
            let norm_ship = normalize_shop_coord(ship_ref);
            let Some(shipping) = resolved_shipping else {
                return Err(SellerPriceError::Unresolved(format!(
                    "shipping option '{ship_ref}' not cached locally"
                )));
            };

            // Verify shipping coordinate authorization against ordered products, inherited
            // Kind-30405 collections, or merchant's own weight-banded policy table.
            // Third-party-authored `kind:30406` options referenced by the merchant's product
            // or collection are explicitly valid per market-spec.
            let referenced_by_product = resolved_products.iter().any(|(_, p)| {
                p.shipping_options
                    .iter()
                    .any(|s| normalize_shop_coord(s) == norm_ship)
                    || p.shipping_option_refs
                        .iter()
                        .any(|r| normalize_shop_coord(&r.coordinate) == norm_ship)
            });
            let referenced_by_collection = inherited_collection_shipping.contains(&norm_ship);
            let is_merchant_policy_table = shipping.is_policy_table()
                && shipping.pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey)
                && shipping.d_tag == SHIPPING_POLICY_DTAG;

            if !referenced_by_product && !referenced_by_collection && !is_merchant_policy_table {
                return Err(SellerPriceError::Unresolved(format!(
                    "shipping option '{ship_ref}' is not referenced by ordered products or collections"
                )));
            }

            if let Some(ref policy) = shipping.policy_table {
                // Recompute deterministic weight-banded quote from signed policy + product weights
                // + destination + FX rates (NEVER trust buyer-claimed shipping or shortcut to 0).
                let addr_dest = ctx
                    .shipping_address
                    .and_then(parse_destination_from_shipping_address);
                let quote_dest = ctx
                    .shipping_quote_json
                    .and_then(|raw| serde_json::from_str::<ShippingPolicyQuote>(raw).ok())
                    .map(|q| q.destination);
                let destination = match (addr_dest, quote_dest) {
                    (Some(a), Some(q)) => {
                        if !a.country.eq_ignore_ascii_case(&q.country) {
                            return Err(SellerPriceError::Unresolved(
                                "shipping quote country conflicts with shipping address".into(),
                            ));
                        }
                        // Prefer structured subdivision/postal from address when present, falling back to quote
                        nostrblue_protocol::nip99_commerce::ShippingDestination {
                            country: a.country,
                            subdivision: a.subdivision.or(q.subdivision),
                            postal_code: a.postal_code.or(q.postal_code),
                        }
                    }
                    (Some(a), None) => a,
                    (None, Some(q)) => q,
                    (None, None) => {
                        return Err(SellerPriceError::Unresolved(
                            "weight-banded shipping policy requires buyer destination country"
                                .into(),
                        ));
                    }
                };

                let mut quote_items = Vec::with_capacity(resolved_products.len());
                for (item, product) in resolved_products {
                    let unit_minor = money_to_minor_units(product.price.amount, &product.price.currency)
                        .ok_or_else(|| {
                            SellerPriceError::Unresolved(format!(
                                "invalid price minor units for '{}'",
                                product.title
                            ))
                        })?;
                    let subtotal_minor = unit_minor
                        .checked_mul(item.quantity as u64)
                        .ok_or_else(|| SellerPriceError::Unresolved("subtotal overflow".into()))?;
                    quote_items.push(ShippingQuoteItem {
                        is_digital: product.format.is_digital(),
                        fulfillment: if product.format.is_digital() {
                            QuoteItemFulfillment::Digital
                        } else {
                            QuoteItemFulfillment::Shipping
                        },
                        quantity: item.quantity,
                        weight_grams: product.weight_grams(),
                        shipping_weight_allowance_grams: product
                            .shipping_adjustments
                            .as_ref()
                            .and_then(|a| a.weight_allowance_grams),
                        shipping_handling: product
                            .shipping_adjustments
                            .as_ref()
                            .and_then(|a| a.handling.clone()),
                        currency: product.price.currency.clone(),
                        subtotal_minor,
                    });
                }

                let policy_quote =
                    quote_shipping_policy(policy, &quote_items, &destination, rates).map_err(
                        |err| {
                            SellerPriceError::Unresolved(format!(
                                "weight-banded shipping quote failed ({err:?})"
                            ))
                        },
                    )?;
                let target_currency = match ctx.asset {
                    PaymentAsset::BtcSats => "SATS",
                    PaymentAsset::BchSats => "BCH-SAT",
                    PaymentAsset::ScrupleGrains => "GRAINS",
                };
                if !matches!(
                    policy.currency.as_str(),
                    "BTC" | "SATS" | "MSATS" | "BCH" | "BCH-SAT" | "XSL" | "GRAINS"
                ) {
                    any_fiat_quoted = true;
                }
                let ship_cost = convert_shipping_minor_exact(
                    policy_quote.amount_minor,
                    &policy_quote.currency,
                    target_currency,
                    rates,
                )
                .map_err(|err| {
                    SellerPriceError::Unresolved(format!(
                        "shipping policy currency conversion failed ({err:?})"
                    ))
                })?;
                total = total
                    .checked_add(ship_cost)
                    .ok_or_else(|| SellerPriceError::Unresolved("shipping total overflow".into()))?;
            } else {
                // Flat Kind-30406 shipping option + per-product `extra_cost`.
                let ship_cost = match ctx.asset {
                    PaymentAsset::ScrupleGrains => shipping.to_grains(),
                    PaymentAsset::BchSats => {
                        if let Some(native_bch) = shipping.to_bch_sats() {
                            Some(native_bch)
                        } else {
                            convert_amount_to_asset(
                                shipping.base_price,
                                &shipping.currency,
                                PaymentAsset::BchSats,
                                rates,
                            )
                            .map(|(v, fiat)| {
                                if fiat {
                                    any_fiat_quoted = true;
                                }
                                v
                            })
                        }
                    }
                    PaymentAsset::BtcSats => shipping.to_sats().or_else(|| {
                        convert_amount_to_asset(
                            shipping.base_price,
                            &shipping.currency,
                            PaymentAsset::BtcSats,
                            rates,
                        )
                        .map(|(v, fiat)| {
                            if fiat {
                                any_fiat_quoted = true;
                            }
                            v
                        })
                    }),
                }
                .ok_or_else(|| {
                    SellerPriceError::Unresolved(format!(
                        "shipping option '{ship_ref}' could not be converted to settlement asset"
                    ))
                })?;
                total = total
                    .checked_add(ship_cost)
                    .ok_or_else(|| SellerPriceError::Unresolved("shipping total overflow".into()))?;

                // Add per-product `extra_cost` declared on matching `shipping_option` tags.
                for (item, product) in resolved_products {
                    if let Some(opt_ref) = product
                        .shipping_option_refs
                        .iter()
                        .find(|r| normalize_shop_coord(&r.coordinate) == norm_ship)
                        && let Some(extra) = opt_ref.extra_cost
                        && extra > 0.0
                    {
                        let extra_currency = if !shipping.currency.trim().is_empty() {
                            shipping.currency.as_str()
                        } else {
                            product.price.currency.as_str()
                        };
                        let (unit_extra, fiat) =
                            convert_amount_to_asset(extra, extra_currency, ctx.asset, rates)
                                .ok_or_else(|| {
                                    SellerPriceError::Unresolved(format!(
                                        "failed to convert extra_cost for '{}'",
                                        product.title
                                    ))
                                })?;
                        if fiat {
                            any_fiat_quoted = true;
                        }
                        let line_extra = unit_extra
                            .checked_mul(item.quantity as u64)
                            .ok_or_else(|| {
                                SellerPriceError::Unresolved("extra_cost overflow".into())
                            })?;
                        total = total.checked_add(line_extra).ok_or_else(|| {
                            SellerPriceError::Unresolved("extra_cost total overflow".into())
                        })?;
                    }
                }
            }
        }
        None if has_physical_items => {
            // Legitimate Event Market pickup orders omit shipping_option and carry 0 shipping
            // ONLY once verified against authorized Event Market evidence; all other physical
            // orders omitting shipping_option MUST fail closed.
            if !verified_event_pickup {
                return Err(SellerPriceError::Unresolved(
                    "physical order omits shipping_option without verified Event Market pickup authorization"
                        .into(),
                ));
            }
        }
        None => {}
    }

    Ok((total, any_fiat_quoted))
}

/// Returns `Ok((authoritative_minor_units, is_fiat_quoted))` or a fail-closed `SellerPriceError`:
/// - `is_fiat_quoted == false` for native currency listings (exact match enforced).
/// - `is_fiat_quoted == true` when a fiat-denominated listing is settled in BCH or BTC
///   via live FX rates (allowing a small FX slippage tolerance during verification).
pub(super) fn compute_authoritative_seller_total(
    ctx: &SellerTotalContext<'_>,
) -> std::result::Result<(u64, bool), SellerPriceError> {
    if ctx.items.is_empty() {
        return Err(SellerPriceError::Unresolved("order has no items".into()));
    }
    let my_products = if dioxus::core::Runtime::try_current().is_some() {
        MY_PRODUCTS.peek().clone()
    } else {
        Vec::new()
    };

    let mut resolved_products = Vec::with_capacity(ctx.items.len());
    let mut inherited_collection_shipping: HashSet<String> = HashSet::new();
    for item in ctx.items {
        let item_coord = normalize_shop_coord(&item.product_coordinate);
        let Some(product) = my_products
            .iter()
            .find(|p| {
                normalize_shop_coord(&p.coordinate) == item_coord
                    && p.pubkey.eq_ignore_ascii_case(ctx.merchant_pubkey)
            })
            .cloned()
            .or_else(|| get_cached_product_by_coord(&item_coord))
        else {
            return Err(SellerPriceError::Unresolved(format!(
                "listing '{}' not cached locally",
                item.product_coordinate
            )));
        };
        // Collect inherited Kind-30406 coordinates from cached Kind-30405 collections.
        if dioxus::core::Runtime::try_current().is_some() && !product.collections.is_empty() {
            let my_cols = MY_COLLECTIONS.peek().clone();
            let all_cols = ALL_COLLECTIONS.peek().clone();
            for col_coord in &product.collections {
                let norm_col = normalize_shop_coord(col_coord);
                if let Some(col) = my_cols
                    .iter()
                    .chain(all_cols.iter())
                    .find(|c| normalize_shop_coord(&c.coordinate) == norm_col)
                {
                    for s in &col.shipping_options {
                        inherited_collection_shipping.insert(normalize_shop_coord(s));
                    }
                }
            }
        }
        resolved_products.push((item.clone(), product));
    }

    let resolved_shipping = ctx
        .shipping_option
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(get_cached_shipping);

    let verified_event_pickup = ctx
        .fulfillment_mode
        .is_some_and(|m| m.eq_ignore_ascii_case("pickup"))
        && ctx.event_market_coord.is_some_and(|mkt| {
            let key = normalize_shop_coord(mkt);
            dioxus::core::Runtime::try_current().is_some()
                && EVENT_MARKETS_STORE
                    .resolve()
                    .peek_entry(&key)
                    .is_some_and(|bundle| {
                        bundle
                            .authorized_merchants
                            .iter()
                            .any(|pk| pk.eq_ignore_ascii_case(ctx.merchant_pubkey))
                    })
        });

    let rates = build_seller_shipping_rates();
    evaluate_authoritative_seller_total(
        ctx,
        &resolved_products,
        resolved_shipping.as_ref(),
        &inherited_collection_shipping,
        verified_event_pickup,
        &rates,
    )
}

/// Cryptographically / economically verify an incoming buyer payment proof across
/// Cashu, Scruple eCash, Scruple L1, BCH L1 (SPV + DSProof), and Lightning preimages.
pub(super) async fn verify_incoming_seller_payment(
    order: &ShopOrder,
    method: Option<&str>,
    proof: &str,
) -> bool {
    // Fail closed: never auto-confirm an order whose authoritative seller total could not be
    // verified against the merchant's catalog/FX/shipping rules.
    if order.price_unverified {
        log::warn!(
            "Skipping auto-verification for seller order {}: authoritative total is unverified",
            order.order_id
        );
        return false;
    }

    let trimmed = proof.trim();
    if trimmed.is_empty()
        || trimmed == "manual_payment"
        || trimmed == "manual_bch_payment"
        || trimmed == "manual_scruple_payment"
        || trimmed.starts_with("nwc_settled:")
        || trimmed.starts_with("spark_settled:")
        || trimmed.starts_with("manual_settled:")
    {
        return false;
    }

    // 1. Direct Cashu ecash token — enforce trusted mint, sat unit, sufficient amount,
    // and anti-replay BEFORE swapping/claiming.
    if trimmed.starts_with("cashu") {
        #[cfg(feature = "cashu")]
        {
            if order.is_scruple() || order.is_bch() || order.amount_sats == 0 {
                return false;
            }
            use bitcoin_hashes::sha256::Hash as Sha256;
            let token_fp = format!("cashu:{}", Sha256::hash(trimmed.as_bytes()));
            if is_proof_consumed_by_other_order(&token_fp, &order.order_id).await {
                log::warn!(
                    "Rejected replayed Cashu proof on seller order {}",
                    order.order_id
                );
                return false;
            }
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            match port
                .validate_and_claim_seller_cashu_token(trimmed.to_string(), order.amount_sats)
                .await
            {
                Ok(received_sats) if received_sats >= order.amount_sats => {
                    record_consumed_proof_for_order(&token_fp, &order.order_id).await;
                    return true;
                }
                Ok(received_sats) => {
                    log::warn!(
                        "Seller Cashu proof for order {} underpaid: received {} < expected {} sats",
                        order.order_id,
                        received_sats,
                        order.amount_sats
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Cashu proof verification failed for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "cashu"))]
        {
            return false;
        }
    }

    // 2. Scruple eCash token (`scashA...`)
    if trimmed.starts_with("scashA") {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            // Cross-order anti-replay against durable verified proofs AND verified SELLER_ORDERS
            // (never unverified buyer claims, preventing attacker tx/token DoS pollution).
            let candidate_nfs = port.extract_scruple_token_nullifiers_offline(trimmed);
            if candidate_nfs.is_empty() {
                log::warn!(
                    "Rejected malformed Scruple eCash token (no extractable nullifiers) on seller order {}",
                    order.order_id
                );
                return false;
            }
            let unique_nfs: std::collections::HashSet<&str> =
                candidate_nfs.iter().map(String::as_str).collect();
            if unique_nfs.len() != candidate_nfs.len() {
                log::warn!(
                    "Rejected Scruple eCash token with duplicate internal nullifiers on seller order {}",
                    order.order_id
                );
                return false;
            }
            for nf in &candidate_nfs {
                if is_proof_consumed_by_other_order(&format!("xsl_nf:{nf}"), &order.order_id).await
                {
                    log::warn!(
                        "Rejected replayed Scruple eCash nullifier on seller order {}",
                        order.order_id
                    );
                    return false;
                }
            }
            let mut excluded_nullifiers: Vec<String> = Vec::new();
            for other in SELLER_ORDERS.peek().iter() {
                if other.order_id == order.order_id || other.payment_verified_at.is_none() {
                    continue;
                }
                if let Some(ref other_proof) = other.payment_proof {
                    let other_trimmed = other_proof.trim();
                    if other_trimmed == trimmed {
                        log::warn!(
                            "Rejected replayed Scruple eCash token on seller order {}",
                            order.order_id
                        );
                        return false;
                    }
                    if other_trimmed.starts_with("scashA") {
                        excluded_nullifiers.extend(
                            port.extract_scruple_token_nullifiers_offline(other_trimmed),
                        );
                    }
                }
            }
            let accepted_feds: Vec<String> = order
                .scruple_ecash_option()
                .map(|(fid, _)| vec![fid])
                .unwrap_or_default();
            match port
                .receive_scruple_ecash_for_settlement(
                    trimmed.to_string(),
                    expected_grains,
                    accepted_feds,
                    excluded_nullifiers,
                )
                .await
            {
                Ok(_) => {
                    for nf in &candidate_nfs {
                        record_consumed_proof_for_order(&format!("xsl_nf:{nf}"), &order.order_id)
                            .await;
                    }
                    return true;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Scruple eCash verification failed for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "scruple"))]
        {
            return false;
        }
    }

    // 3. Scruple L1 on-chain TXID
    let is_scruple_l1 = order.is_scruple()
        || matches!(method, Some("scruple_onchain") | Some("scruple"));
    if is_scruple_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            let norm_txid = trimmed.to_ascii_lowercase();
            let fp = format!("xsl_l1:{norm_txid}");
            if is_proof_consumed_by_other_order(&fp, &order.order_id).await {
                log::warn!(
                    "Rejected replayed Scruple L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let excluded_txids: Vec<String> = SELLER_ORDERS
                .peek()
                .iter()
                .filter(|o| o.order_id != order.order_id && o.payment_verified_at.is_some())
                .filter_map(|o| o.payment_proof.clone())
                .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
                .collect();
            let already_used = excluded_txids
                .iter()
                .any(|p| p.eq_ignore_ascii_case(trimmed));
            if already_used {
                log::warn!(
                    "Rejected replayed Scruple L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let expected_addr = order.scruple_l1_option().or_else(|| {
                order.payment_request.clone().filter(|a| {
                    nostrblue_protocol::scruple_tips::parse_scruple_l1_address(a).is_ok()
                })
            });
            let Some(addr) = expected_addr else {
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            let min_ts = i64::try_from(order.created_at.saturating_sub(300)).ok();
            match port
                .verify_scruple_l1_payment(
                    trimmed.to_string(),
                    addr,
                    expected_grains,
                    min_ts,
                    excluded_txids,
                )
                .await
            {
                Ok(Some((paid, true))) if paid >= expected_grains => {
                    record_consumed_proof_for_order(&fp, &order.order_id).await;
                    return true;
                }
                Ok(other) => {
                    log::info!(
                        "Seller Scruple L1 tx {} for order {} not yet confirmed: {:?}",
                        trimmed,
                        order.order_id,
                        other
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller Scruple L1 verification error for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "scruple"))]
        {
            return false;
        }
    }

    // 4. Bitcoin Cash L1 on-chain TXID
    let is_bch_l1 = order.is_bch()
        || matches!(method, Some("bch_onchain") | Some("bch") | Some("bitcoincash"));
    if is_bch_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "bch")]
        {
            let Some(expected_bch_sats) = order.amount_bch_sats.filter(|&s| s > 0) else {
                return false;
            };
            let norm_txid = trimmed.to_ascii_lowercase();
            let fp = format!("bch:{norm_txid}");
            if is_proof_consumed_by_other_order(&fp, &order.order_id).await {
                log::warn!(
                    "Rejected replayed BCH L1 txid {} on seller order {} (durable anti-replay)",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let already_used = SELLER_ORDERS.peek().iter().any(|o| {
                o.order_id != order.order_id
                    && o.payment_verified_at.is_some()
                    && o.payment_proof
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
            });
            if already_used {
                log::warn!(
                    "Rejected replayed BCH L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let Some(order_bch_addr) = order.bch_onchain_option() else {
                log::info!(
                    "Seller BCH L1 tx {} for order {} requires manual merchant verification (no order-unique HD address issued)",
                    trimmed,
                    order.order_id
                );
                return false;
            };
            let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() else {
                return false;
            };
            let min_ts = Some(order.created_at.saturating_sub(300));
            match port
                .verify_bch_payment(
                    trimmed.to_string(),
                    vec![order_bch_addr],
                    expected_bch_sats,
                    min_ts,
                    true,
                )
                .await
            {
                Ok(v)
                    if v.confirmed
                        && !v.double_spend_detected
                        && v.paid_sats >= expected_bch_sats =>
                {
                    record_consumed_proof_for_order(&fp, &order.order_id).await;
                    return true;
                }
                Ok(v) => {
                    log::info!(
                        "Seller BCH L1 tx {} for order {} not auto-confirmed (paid={}, conf={}, dsproof={})",
                        trimmed,
                        order.order_id,
                        v.paid_sats,
                        v.confirmations,
                        v.double_spend_detected
                    );
                    return false;
                }
                Err(e) => {
                    log::warn!(
                        "Seller BCH L1 verification error for order {}: {}",
                        order.order_id,
                        e
                    );
                    return false;
                }
            }
        }
        #[cfg(not(feature = "bch"))]
        {
            return false;
        }
    }

    // 5. Lightning preimage matching the issued BOLT11 invoice payment_hash
    if !order.is_scruple()
        && !order.is_bch()
        && order.amount_sats > 0
        && trimmed.len() == 64
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some(ref bolt11) = order.payment_request
        && let Ok(invoice) = bolt11.trim().parse::<lightning_invoice::Bolt11Invoice>()
        && let Some(inv_msats) = invoice.amount_milli_satoshis()
        && let Some(expected_msats) = order.amount_sats.checked_mul(1000)
        && inv_msats >= expected_msats
        && let Ok(preimage_bytes) = hex::decode(trimmed)
    {
        use bitcoin_hashes::sha256::Hash as Sha256;
        let computed_hash = Sha256::hash(&preimage_bytes);
        let computed_bytes: &[u8] = computed_hash.as_ref();
        let invoice_bytes: &[u8] = invoice.payment_hash().as_ref();
        if computed_bytes == invoice_bytes {
            let fp = format!("ln:{computed_hash}");
            if is_proof_consumed_by_other_order(&fp, &order.order_id).await {
                log::warn!(
                    "Rejected replayed Lightning preimage on seller order {}",
                    order.order_id
                );
                return false;
            }
            record_consumed_proof_for_order(&fp, &order.order_id).await;
            return true;
        }
    }

    false
}

/// Validate payment proof format based on payment method.
pub(super) fn validate_payment_proof(payment_method: &str, payment_proof: &str) -> Result<()> {
    if payment_proof.is_empty() {
        return Err("Payment proof is required".to_string());
    }
    match payment_method {
        "lightning" => {
            for preimage in payment_proof.split(',') {
                let trimmed = preimage.trim();
                if trimmed == "manual_payment" {
                    continue;
                }
                if let Some(hash) = trimmed
                    .strip_prefix("nwc_settled:")
                    .or_else(|| trimmed.strip_prefix("spark_settled:"))
                    .or_else(|| trimmed.strip_prefix("manual_settled:"))
                {
                    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Err(
                            "Invalid settlement reference: expected 64 hex chars after prefix"
                                .to_string(),
                        );
                    }
                    continue;
                }
                if trimmed.len() != 64 {
                    return Err(format!(
                        "Invalid Lightning preimage length: expected 64 hex chars, got {}",
                        trimmed.len(),
                    ));
                }
                if !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("Invalid Lightning preimage: must be hexadecimal".to_string());
                }
            }
        }
        "cashu" => {
            if !payment_proof.starts_with("cashu") {
                return Err("Invalid Cashu token format: must start with 'cashu'".to_string());
            }
        }
        "bitcoin" => {
            if payment_proof.len() != 64 || !payment_proof.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("Invalid Bitcoin txid: expected 64 hex chars".to_string());
            }
        }
        "scruple_ecash" => {
            for token in payment_proof.split(',') {
                let trimmed = token.trim();
                if trimmed == "manual_payment" || trimmed == "manual_scruple_payment" {
                    continue;
                }
                if !trimmed.starts_with("scashA") {
                    return Err(
                        "Invalid Scruple eCash token format: must start with 'scashA'".to_string(),
                    );
                }
                nostrblue_protocol::scruple_tips::decode_scash_token_offline(trimmed)
                    .map_err(|e| format!("Invalid Scruple eCash token: {e}"))?;
            }
        }
        "scruple_onchain" => {
            for txid in payment_proof.split(',') {
                let trimmed = txid.trim();
                if trimmed == "manual_payment" || trimmed == "manual_scruple_payment" {
                    continue;
                }
                if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Scruple L1 txid: expected 64 hexadecimal characters".to_string(),
                    );
                }
            }
        }
        "bch_onchain" | "bch" | "bitcoincash" => {
            for txid in payment_proof.split(',') {
                let trimmed = txid.trim();
                if trimmed == "manual_payment" || trimmed == "manual_bch_payment" {
                    continue;
                }
                if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Bitcoin Cash txid: expected 64 hexadecimal characters".to_string(),
                    );
                }
            }
        }
        "scruple" => {
            for part in payment_proof.split(',') {
                let trimmed = part.trim();
                if trimmed == "manual_payment" || trimmed == "manual_scruple_payment" {
                    continue;
                }
                if trimmed.starts_with("scashA") {
                    nostrblue_protocol::scruple_tips::decode_scash_token_offline(trimmed)
                        .map_err(|e| format!("Invalid Scruple eCash token: {e}"))?;
                } else if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(
                        "Invalid Scruple proof: expected scashA token or 64-hex L1 txid"
                            .to_string(),
                    );
                }
            }
        }
        _ => {
            log::warn!(
                "Unknown payment method '{}', skipping proof validation",
                payment_method
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod merchant_check_tests {
    use super::*;

    const MERCHANT: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    #[test]
    fn only_the_order_merchant_may_send_merchant_side_updates() {
        assert!(sender_is_merchant(MERCHANT, Some(MERCHANT)));
        assert!(sender_is_merchant(MERCHANT, Some(&MERCHANT.to_uppercase())));
        assert!(!sender_is_merchant(MERCHANT, Some(&"00".repeat(32))));
        assert!(!sender_is_merchant(MERCHANT, None));
        assert!(!sender_is_merchant("", Some(MERCHANT)));
    }

    #[test]
    fn order_chat_and_reopen_tags_round_trip() {
        let chat = OrderMessageContent::new_chat_message("ord-1", "See you at booth 3", false);
        let tags = build_order_message_tags(&chat);
        assert!(tags.iter().any(|t| t.kind() == "type" && t.content() == Some("5")));

        let reopen = OrderMessageContent::new_reopen_status("ord-1", "processing", "cancel123", None);
        let rtags = build_order_message_tags(&reopen);
        assert!(rtags.iter().any(|t| t.kind() == "reopens" && t.content() == Some("cancel123")));
    }

    #[test]
    fn validate_payment_proof_accepts_checkout_settlement_sentinels() {
        let hash = "ab".repeat(32);
        assert!(validate_payment_proof("lightning", &format!("spark_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", &format!("manual_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", &format!("nwc_settled:{hash}")).is_ok());
        assert!(validate_payment_proof("lightning", "manual_payment").is_ok());
        assert!(validate_payment_proof("lightning", "spark_settled:short").is_err());
        assert!(validate_payment_proof("bch_onchain", "manual_bch_payment").is_ok());
        assert!(validate_payment_proof("scruple_onchain", "manual_scruple_payment").is_ok());
    }

    #[test]
    fn authoritative_seller_total_enforces_weight_banded_policy_extra_cost_and_physical_shipping() {
        use crate::services::payments::asset::PaymentAsset;
        use crate::utils::nip99::{ProductFormat, ProductPrice, ProductType, ProductVisibility, ShippingService};
        use nostrblue_protocol::nip99_commerce::{
            ProductShippingOptionRef, ShippingDestinationRule, ShippingPolicyTable,
            ShippingPricingRates, ShippingWeightBand, ShippingZoneTable, SHIPPING_POLICY_DTAG,
        };

        let third_party = "77".repeat(32);
        let tp_ship_coord = format!("30406:{third_party}:FedEx-Express");
        let policy_coord = format!("30406:{MERCHANT}:{SHIPPING_POLICY_DTAG}");

        let product = Product {
            d_tag: "CoffeeBag".into(),
            event_id: "11".repeat(32),
            pubkey: MERCHANT.into(),
            naddr: "naddr1test".into(),
            coordinate: format!("30402:{MERCHANT}:CoffeeBag"),
            created_at: 100,
            published_at: None,
            title: "Coffee Bag".into(),
            price: ProductPrice::new(20_000.0, "sats"),
            description: None,
            summary: None,
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            stock: Some(10),
            images: Vec::new(),
            specs: Vec::new(),
            categories: Vec::new(),
            shipping_options: vec![tp_ship_coord.clone()],
            shipping_option_refs: vec![ProductShippingOptionRef {
                coordinate: tp_ship_coord.clone(),
                d_tag: Some("FedEx-Express".into()),
                extra_cost: Some(1_500.0),
                extra_cost_malformed: false,
            }],
            shipping_adjustments: None,
            shipping_adjustments_malformed: false,
            price_evidence_malformed: false,
            collections: Vec::new(),
            parent_product: None,
            location: None,
            geohash: None,
            weight: Some((500.0, "g".into())),
            dimensions: None,
            condition: None,
            download_url: None,
            license_key: None,
            content_hash: None,
            file_size: None,
            file_type: None,
            status: None,
            content_warning: None,
        };

        let item = OrderItem {
            product_coordinate: product.coordinate.clone(),
            quantity: 2,
        };
        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            bch_usd: Some(500.0),
            fiat_usd_rates: std::collections::BTreeMap::from([("USD".into(), 1.0)]),
        };

        // 1. Omitted shipping_option on physical non-pickup order MUST fail closed.
        let ctx_no_ship = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: None,
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: None,
            event_market_coord: None,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        assert!(matches!(
            evaluate_authoritative_seller_total(
                &ctx_no_ship,
                &[(item.clone(), product.clone())],
                None,
                &HashSet::new(),
                false,
                &rates,
            ),
            Err(SellerPriceError::Unresolved(_))
        ));

        // 2. Verified Event Market pickup allows omitted shipping_option (total = 40_000 sats).
        let (pickup_total, _) = evaluate_authoritative_seller_total(
            &ctx_no_ship,
            &[(item.clone(), product.clone())],
            None,
            &HashSet::new(),
            true,
            &rates,
        )
        .expect("verified Event Market pickup succeeds");
        assert_eq!(pickup_total, 40_000);

        // 3. Weight-banded policy table evaluates real band price (never 0!)
        let policy = ShippingPolicyTable {
            version: 2,
            title: Some("Weight Policy".into()),
            currency: "USD".into(),
            origin_country: "US".into(),
            weight_allowance_grams: 0,
            handling_minor: 0,
            domestic: Some(ShippingZoneTable {
                free_shipping_threshold_minor: None,
                rules: vec![ShippingDestinationRule {
                    country: "US".into(),
                    subdivision: None,
                    postal_prefix: None,
                    bands: vec![ShippingWeightBand {
                        max_weight_grams: 2_000,
                        price_minor: 1_000, // $10.00 = 10_000 sats @ $100k/BTC
                    }],
                }],
            }),
            international: None,
        };
        let policy_opt = ShippingOption {
            d_tag: SHIPPING_POLICY_DTAG.into(),
            event_id: "22".repeat(32),
            pubkey: MERCHANT.into(),
            naddr: "naddr1pol".into(),
            coordinate: policy_coord.clone(),
            created_at: 100,
            title: "Weight Policy".into(),
            base_price: 0.0,
            currency: "USD".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            policy_table: Some(policy),
            ..Default::default()
        };
        assert_eq!(policy_opt.to_sats(), None);
        assert_eq!(policy_opt.to_bch_sats(), None);
        assert_eq!(policy_opt.to_grains(), None);

        let ctx_policy = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: Some(&policy_coord),
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: Some("shipping"),
            event_market_coord: None,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        let (policy_total, is_fiat) = evaluate_authoritative_seller_total(
            &ctx_policy,
            &[(item.clone(), product.clone())],
            Some(&policy_opt),
            &HashSet::new(),
            false,
            &rates,
        )
        .expect("weight-banded policy evaluates exact band cost");
        assert!(is_fiat);
        assert_eq!(policy_total, 40_000 + 10_000);

        // 4. Third-party authored flat Kind-30406 referenced by product + per-item extra_cost.
        let tp_opt = ShippingOption {
            d_tag: "FedEx-Express".into(),
            event_id: "33".repeat(32),
            pubkey: third_party,
            naddr: "naddr1tp".into(),
            coordinate: tp_ship_coord.clone(),
            created_at: 100,
            title: "FedEx Express".into(),
            base_price: 5_000.0,
            currency: "sats".into(),
            countries: vec!["US".into()],
            service: ShippingService::Express,
            carrier: Some("FedEx".into()),
            policy_table: None,
            ..Default::default()
        };
        let ctx_tp = SellerTotalContext {
            items: std::slice::from_ref(&item),
            shipping_option: Some(&tp_ship_coord),
            shipping_address: Some("Alice\n123 Main\nAustin, TX, 78701\nUS"),
            shipping_quote_json: None,
            fulfillment_mode: Some("shipping"),
            event_market_coord: None,
            merchant_pubkey: MERCHANT,
            asset: PaymentAsset::BtcSats,
        };
        let (tp_total, _) = evaluate_authoritative_seller_total(
            &ctx_tp,
            &[(item.clone(), product)],
            Some(&tp_opt),
            &HashSet::new(),
            false,
            &rates,
        )
        .expect("third-party referenced 30406 + extra_cost succeeds");
        assert_eq!(tp_total, 40_000 + 5_000 + (1_500 * 2));
    }

    #[test]
    fn parse_string_typed_kind16_json_rumors_and_reject_conflicts() {
        use nostr::event::{Kind, Tag, UnsignedEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let keys = Keys::generate();
        let make_rumor = |content: &str, tags: Vec<Tag>| {
            UnsignedEvent::new(
                keys.public_key(),
                Timestamp::from(1_700_000_000),
                Kind::Custom(16),
                tags,
                content,
            )
        };
        // 1. payment_request JSON rumor carries invoice in content and flags kind="payment_request"
        let pr_rumor = make_rumor(
            r#"{"invoice":"lnbc100n1ptest","amountSats":10,"note":"Pay soon"}"#,
            vec![
                Tag::custom("type", vec!["payment_request".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_pr = parse_order_message_from_rumor(&pr_rumor).expect("payment_request parses");
        assert_eq!(parsed_pr.get_type(), Some(OrderMessageType::PaymentRequest));
        assert_eq!(
            parsed_pr.payload.get("kind").and_then(|v| v.as_str()),
            Some("payment_request")
        );
        assert_eq!(
            parsed_pr.payload.get("reference").and_then(|v| v.as_str()),
            Some("lnbc100n1ptest")
        );

        // 2. shipping_update without status tag defaults to "shipped" when carrier/tracking present
        let ship_rumor = make_rumor(
            r#"{"carrier":"USPS","trackingNumber":"9400111899","trackingUrl":"https://tools.usps.com/go/TrackConfirmAction?tLabels=9400111899"}"#,
            vec![
                Tag::custom("type", vec!["shipping_update".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_ship = parse_order_message_from_rumor(&ship_rumor).expect("shipping_update parses");
        assert_eq!(parsed_ship.get_type(), Some(OrderMessageType::ShippingUpdate));
        assert_eq!(
            parsed_ship.payload.get("status").and_then(|v| v.as_str()),
            Some("shipped")
        );
        assert_eq!(
            parsed_ship.payload.get("tracking_number").and_then(|v| v.as_str()),
            Some("9400111899")
        );

        // 3. receipt maps distinctly to PaymentReceipt (not Message)
        let rcpt_rumor = make_rumor(
            r#"{"preimage":"aa","paymentHash":"bb","status":"paid"}"#,
            vec![
                Tag::custom("type", vec!["receipt".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        let parsed_rcpt = parse_order_message_from_rumor(&rcpt_rumor).expect("receipt parses");
        assert_eq!(parsed_rcpt.get_type(), Some(OrderMessageType::PaymentReceipt));

        // 4. Conflicting orderId between tag and JSON is rejected
        let conflict_rumor = make_rumor(
            r#"{"orderId":"ord-OTHER","status":"confirmed"}"#,
            vec![
                Tag::custom("type", vec!["status_update".to_string()]),
                Tag::custom("order", vec!["ord-99".to_string()]),
            ],
        );
        assert!(parse_order_message_from_rumor(&conflict_rumor).is_none());
    }
}
