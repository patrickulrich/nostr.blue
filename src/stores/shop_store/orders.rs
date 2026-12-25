//! Order management for the shop store
//!
//! Handles order creation, processing, status updates, gift-wrap messaging,
//! payment receipts, DB persistence, and order lifecycle management.

use crate::utils::event::{first_tag_value};
use super::*;

/// Ensure orders are loaded from DB (call when auth becomes available)
/// CDK pattern: idempotent, returns Ok(()) if already loaded or no DB
pub async fn ensure_orders_loaded() -> Result<()> {
    use std::sync::atomic::Ordering;
    let db = match SHOP_DB.read().as_ref() {
        Some(db) => db.clone(),
        None => return Ok(()),
    };
    if !ORDERS_LOADED_FROM_DB.load(Ordering::SeqCst) && restore_orders_from_db(&db).await? {
        ORDERS_LOADED_FROM_DB.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// Reset orders loaded flag (call on logout)
pub fn reset_orders_loaded_flag() {
    use std::sync::atomic::Ordering;
    ORDERS_LOADED_FROM_DB.store(false, Ordering::SeqCst);
    log::debug!("Orders loaded flag reset");
}

/// Initialize the shop store and restore persisted orders from IndexedDB
pub async fn init_shop_store() -> Result<()> {
    if *SHOP_INITIALIZED.read() {
        log::debug!("Shop store already initialized");
        return Ok(());
    }
    log::info!("Initializing shop store...");
    restore_persisted_cart();
    match ShopDatabase::new().await {
        Ok(db) => {
            let db_arc = Arc::new(db);
            *SHOP_DB.write() = Some(db_arc.clone());
            log::info!("Shop database initialized");
            match restore_orders_from_db(&db_arc).await {
                Ok(true) => {
                    use std::sync::atomic::Ordering;
                    ORDERS_LOADED_FROM_DB.store(true, Ordering::SeqCst);
                    log::info!("Orders restored from database, flag set");
                }
                Ok(false) => {
                    log::debug!("Order restore skipped (no auth), will retry on auth");
                }
                Err(e) => {
                    log::warn!("Failed to restore orders from database: {}", e);
                }
            }
        }
        Err(e) => {
            log::warn!("Failed to initialize shop database: {:?}", e);
        }
    }
    *SHOP_INITIALIZED.write() = true;
    Ok(())
}

/// Restore orders from IndexedDB into memory signals
/// Returns true if orders were actually processed (or none exist), false if skipped due to missing auth
async fn restore_orders_from_db(db: &ShopDatabase) -> Result<bool> {
    log::info!("Restoring orders from database...");
    let orders = db
        .get_all_orders()
        .await
        .map_err(|e| format!("Failed to load orders: {:?}", e))?;
    if orders.is_empty() {
        log::info!("No persisted orders found");
        return Ok(true);
    }
    let user_pubkey = match nostr_client::get_cached_pubkey() {
        Ok(pk) => pk.to_hex(),
        Err(_) => {
            log::warn!("Cannot load orders - not authenticated");
            return Ok(false);
        }
    };
    let mut buyer_orders = Vec::new();
    let mut seller_orders = Vec::new();
    for order in orders {
        if order.buyer_pubkey.eq_ignore_ascii_case(&user_pubkey) {
            buyer_orders.push(order.clone());
        }
        if order.merchant_pubkey.eq_ignore_ascii_case(&user_pubkey) {
            seller_orders.push(order);
        }
    }
    log::info!(
        "Restored {} buyer orders, {} seller orders",
        buyer_orders.len(),
        seller_orders.len()
    );
    *BUYER_ORDERS.write() = buyer_orders;
    *SELLER_ORDERS.write() = seller_orders;
    Ok(true)
}

/// Persist an order to IndexedDB
pub async fn persist_order(order: &ShopOrder) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.save_order(order)
            .await
            .map_err(|e| format!("Failed to persist order: {:?}", e))?;
        log::debug!("Persisted order {} to IndexedDB", order.order_id);
    }
    Ok(())
}

/// Update a persisted order in IndexedDB
pub async fn update_persisted_order(order: &ShopOrder) -> Result<()> {
    let db = SHOP_DB.read().clone();
    if let Some(db) = db.as_ref() {
        db.update_order(order)
            .await
            .map_err(|e| format!("Failed to update order: {:?}", e))?;
        log::debug!("Updated order {} in IndexedDB", order.order_id);
    }
    Ok(())
}

/// Order message content structure
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrderMessageContent {
    /// Message type (serializes as string for compatibility)
    pub message_type: String,
    /// Order ID
    pub order_id: String,
    /// Message payload (depends on type)
    pub payload: serde_json::Value,
    /// Timestamp
    pub timestamp: u64,
}

impl OrderMessageContent {
    /// Get the message type as enum (for type-safe matching)
    /// Supports both string ("order", "payment") and numeric ("1", "2") formats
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
                obj.insert("currency".to_string(), serde_json::Value::String(curr.to_string()));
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

    pub fn new_payment(order_id: &str, payment_method: &str, payment_proof: &str) -> Self {
        Self {
            message_type: OrderMessageType::PaymentRequest.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!(
                { "method" : payment_method, "proof" : payment_proof, }
            ),
            timestamp: now_secs(),
        }
    }

    /// Construct a market-spec Kind-16 Type-2 Payment Request carrying multiple
    /// structured `["payment", medium, reference, detail?]` options (e.g., Scruple
    /// eCash + L1 on-chain simultaneously).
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
            payload: serde_json::json!({ "status" : status, "message" : message, }),
            timestamp: now_secs(),
        }
    }

    pub fn new_shipping(order_id: &str, carrier: &str, tracking_number: &str) -> Self {
        Self {
            message_type: OrderMessageType::ShippingUpdate.as_str().to_string(),
            order_id: order_id.to_string(),
            payload: serde_json::json!(
                { "carrier" : carrier, "tracking_number" : tracking_number, }
            ),
            timestamp: now_secs(),
        }
    }
}

/// Build the market-spec tag set for a kind-16 order message from its structured content.
///
/// Emits the numeric `type` tag (1/2/3/4 per spec) plus `order`, `amount`, `item`,
/// `payment`, `status`, `shipping`, `carrier`, `tracking`, `address` as applicable.
/// The JSON content is still carried alongside for our own richer parsing/back-compat.
fn build_order_message_tags(msg: &OrderMessageContent) -> Vec<Tag> {
    let type_num = msg
        .get_type()
        .map(|t| t.as_u8().to_string())
        .unwrap_or_else(|| "5".to_string());
    let mut tags = vec![
        Tag::custom("type", vec![type_num]),
        Tag::custom("order", vec![msg.order_id.clone()]),
        Tag::custom("alt",
            vec!["Order message".to_string()],
        ),
    ];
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
                        tags.push(Tag::custom("item",
                            vec![c.to_string(), q.to_string()],
                        ));
                    }
                }
            }
            if let Some(addr) = msg.payload.get("shipping_address").and_then(|v| v.as_str())
                && !addr.is_empty() {
                    tags.push(Tag::custom("address",
                        vec![addr.to_string()],
                    ));
                }
            if let Some(ship) = msg.payload.get("shipping_option").and_then(|v| v.as_str())
                && !ship.is_empty() {
                    tags.push(Tag::custom("shipping",
                        vec![ship.to_string()],
                    ));
                }
        }
        Some(OrderMessageType::PaymentRequest) => {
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
        }
        Some(OrderMessageType::StatusUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status",
                    vec![s.to_string()],
                ));
            }
        }
        Some(OrderMessageType::ShippingUpdate) => {
            if let Some(s) = msg.payload.get("status").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("status",
                    vec![s.to_string()],
                ));
            }
            if let Some(c) = msg.payload.get("carrier").and_then(|v| v.as_str()) {
                tags.push(Tag::custom("carrier",
                    vec![c.to_string()],
                ));
            }
            if let Some(t) = msg
                .payload
                .get("tracking_number")
                .and_then(|v| v.as_str())
            {
                tags.push(Tag::custom("tracking",
                    vec![t.to_string()],
                ));
            }
        }
        _ => {}
    }
    tags
}

/// Parse a market-spec kind-16 order message from a foreign (spec-compliant) rumor's TAGS.
///
/// Used as a fallback when the JSON-content parse fails (i.e. for messages from other
/// Open Markets clients that put structured data in tags rather than content). Maps both
/// numeric (`type: "1"`) and string (`type: "order"`) type values.
fn parse_order_message_from_rumor(rumor: &nostr::event::UnsignedEvent) -> Option<OrderMessageContent> {
    let type_str = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.as_str())?;
    let message_type = type_str
        .parse::<u8>()
        .ok()
        .and_then(OrderMessageType::from_u8)
        .or_else(|| OrderMessageType::from_str(type_str))?;
    let order_id = first_tag_value(&rumor.tags, "order").unwrap_or_default();
    let mut payload = serde_json::Map::new();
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
        ("carrier", "carrier"),
        ("tracking_number", "tracking"),
        ("shipping_address", "address"),
        ("shipping_option", "shipping"),
        ("fulfillment_mode", "fulfillment"),
    ] {
        if let Some(v) = first_tag_value(&rumor.tags, tag_name) {
            payload.insert(payload_key.into(), v.into());
        }
    }
    // Extract ALL payment tags (`["payment", medium, reference, proof?]`) without dropping options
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
    Some(OrderMessageContent {
        message_type: message_type.as_str().to_string(),
        order_id,
        payload: serde_json::Value::Object(payload),
        timestamp: rumor.created_at.as_secs(),
    })
}

/// Helper to create and send gift-wrapped events to both recipient and sender
///
/// Creates NIP-17 gift wraps for both the recipient and sender (for their records),
/// then sends both events. Returns (receiver_event_id, sender_event_id).
async fn send_gift_wrapped_rumor(
    client: &nostr_sdk::client::Client,
    signer: &crate::stores::signer::SignerType,
    recipient_pk: PublicKey,
    sender_pk: PublicKey,
    rumor: nostr::event::UnsignedEvent,
    _log_context: &str,
) -> Result<(String, String)> {
    let signer_arc = signer.as_nostr_signer();
    // NIP-17: each gift wrap goes only to its addressee's inbox relays —
    // never broadcast, which would tell every write relay who is trading
    // with whom. A recipient without an inbox list cannot receive private
    // messages (NIP-17), so the send fails instead of widening.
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
    let receiver_gift_wrap = crate::stores::signer::gift_wrap(&*signer_arc, recipient_pk, rumor.clone())
        .await
        .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?;
    let sender_gift_wrap = crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor)
        .await
        .map_err(|e| format!("Failed to create sender gift wrap: {}", e))?;
    let receiver_event_id = receiver_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        receiver_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue the order message: {e}"))?;
    let sender_event_id = sender_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        sender_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        sender_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue your copy of the order message: {e}"))?;
    Ok((receiver_event_id, sender_event_id))
}

/// The NIP-17 inbox relay URLs of `pk` (kind 10050), as strings.
async fn inbox_relay_urls(
    client: &nostr_sdk::client::Client,
    pk: PublicKey,
) -> Vec<String> {
    crate::stores::social::dms::inbox_relay_urls_for(client, pk)
        .await
        .iter()
        .map(|url| url.as_str().to_string())
        .collect()
}

/// Whether `sender` may send a merchant-side update for `order`: a payment
/// confirmation, status or shipping update is only trusted from the merchant
/// the order was placed with — anything else is a third party (or the buyer)
/// forging the order's state.
pub fn sender_is_merchant(merchant_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(merchant_pubkey))
}

/// Whether `sender` is the authenticated buyer of `order` (required before
/// applying buyer-side payment receipts or payment proofs to a seller order).
pub fn sender_is_buyer(buyer_pubkey: &str, sender: Option<&str>) -> bool {
    sender.is_some_and(|sender| sender.eq_ignore_ascii_case(buyer_pubkey))
}

/// Recompute the merchant's authoritative total (sats or Scruple grains) from
/// the merchant's own cached product listings and shipping options.
///
/// Returns `Some(authoritative_total)` when every item in `items` matches a
/// listing owned by `merchant_pubkey` in `MY_PRODUCTS`/`PRODUCTS_CACHE` and
/// converts cleanly in the order's currency.
fn compute_authoritative_seller_total(
    items: &[OrderItem],
    shipping_option: Option<&str>,
    merchant_pubkey: &str,
    asset: crate::services::payments::asset::PaymentAsset,
) -> Option<u64> {
    use crate::services::payments::asset::PaymentAsset;
    if items.is_empty() {
        return None;
    }
    let my_products = MY_PRODUCTS.peek().clone();
    let mut total: u64 = 0;
    for item in items {
        if item.quantity == 0 {
            return None;
        }
        let product = my_products
            .iter()
            .find(|p| {
                p.coordinate == item.product_coordinate
                    && p.pubkey.eq_ignore_ascii_case(merchant_pubkey)
            })
            .cloned()
            .or_else(|| {
                let cache = PRODUCTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .iter()
                    .find(|(_, p)| {
                        p.coordinate == item.product_coordinate
                            && p.pubkey.eq_ignore_ascii_case(merchant_pubkey)
                    })
                    .map(|(_, p)| p.clone())
            })?;
        let unit_minor = match asset {
            PaymentAsset::ScrupleGrains => product.price.to_grains()?,
            PaymentAsset::BchSats => product.price.to_bch_sats()?,
            PaymentAsset::BtcSats => product.price.to_sats()?,
        };
        let line_total = unit_minor.checked_mul(item.quantity as u64)?;
        total = total.checked_add(line_total)?;
    }
    if let Some(ship_ref) = shipping_option.map(str::trim).filter(|s| !s.is_empty())
        && let Some(shipping) = get_cached_shipping(ship_ref)
    {
        let ship_cost = match asset {
            PaymentAsset::ScrupleGrains => shipping.to_grains(),
            PaymentAsset::BchSats => shipping.to_bch_sats(),
            PaymentAsset::BtcSats => shipping.to_sats(),
        };
        if let Some(cost) = ship_cost {
            total = total.checked_add(cost)?;
        }
    }
    Some(total)
}

/// Cryptographically / economically verify an incoming buyer payment proof
/// before a seller order may auto-transition to `OrderStatus::Confirmed`.
///
/// Fails closed (returns `false`) for manual/unverifiable strings, replayed
/// TXIDs, mismatched preimages, locked/uninitialized wallets, or underpayments,
/// keeping the order in `OrderStatus::Pending` for explicit merchant review.
async fn verify_incoming_seller_payment(
    order: &ShopOrder,
    method: Option<&str>,
    proof: &str,
) -> bool {
    let trimmed = proof.trim();
    if trimmed.is_empty()
        || trimmed == "manual_payment"
        || trimmed.starts_with("nwc_settled:")
    {
        return false;
    }

    // 1. Direct Cashu ecash token — claim into our Cashu wallet and check redeemed sats.
    if trimmed.starts_with("cashu") {
        #[cfg(feature = "cashu")]
        {
            if order.is_scruple() || order.is_bch() || order.amount_sats == 0 {
                return false;
            }
            match crate::stores::cashu::receive_tokens(trimmed.to_string()).await {
                Ok(received_sats) if received_sats >= order.amount_sats => return true,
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

    // 2. Scruple eCash token (`scashA...`) — swap-on-receipt and verify redeemed grains.
    if trimmed.starts_with("scashA") {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            match crate::stores::scruple::receive_ecash_token(trimmed).await {
                Ok(note) if note.amount >= expected_grains => return true,
                Ok(note) => {
                    log::warn!(
                        "Seller Scruple eCash proof for order {} underpaid: {} < {} grains",
                        order.order_id,
                        note.amount,
                        expected_grains
                    );
                    return false;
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

    // 3. Scruple L1 on-chain TXID — reject TXIDs already used by another order,
    //    then confirm on Electrum to the merchant's requested L1 address.
    let is_scruple_l1 = order.is_scruple()
        || matches!(method, Some("scruple_onchain") | Some("scruple"));
    if is_scruple_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "scruple")]
        {
            let Some(expected_grains) = order.amount_grains.filter(|&g| g > 0) else {
                return false;
            };
            let already_used = SELLER_ORDERS.peek().iter().any(|o| {
                o.order_id != order.order_id
                    && o.payment_proof
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
            });
            if already_used {
                log::warn!(
                    "Rejected replayed Scruple L1 txid {} on seller order {}",
                    trimmed,
                    order.order_id
                );
                return false;
            }
            let expected_addr = order
                .scruple_l1_option()
                .or_else(|| {
                    order
                        .payment_request
                        .clone()
                        .filter(|a| nostrblue_protocol::scruple_tips::parse_scruple_l1_address(a).is_ok())
                });
            let Some(addr) = expected_addr else {
                return false;
            };
            match crate::stores::scruple::verify_l1_payment(trimmed, &addr, expected_grains).await {
                Ok(Some((paid, true))) if paid >= expected_grains => return true,
                Ok(other) => {
                    log::info!(
                        "Seller Scruple L1 tx {} for order {} not yet confirmed/sufficient: {:?}",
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

    // 4. Bitcoin Cash L1 on-chain TXID — reject TXIDs already used by another order,
    //    then confirm on Fulcrum (SPV Merkle + DSProof check) to the merchant's BCH address.
    let is_bch_l1 = order.is_bch()
        || matches!(method, Some("bch_onchain") | Some("bch") | Some("bitcoincash"));
    if is_bch_l1 && trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        #[cfg(feature = "bch")]
        {
            let Some(expected_bch_sats) = order.amount_bch_sats.filter(|&s| s > 0) else {
                return false;
            };
            let already_used = SELLER_ORDERS.peek().iter().any(|o| {
                o.order_id != order.order_id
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
            let Some(addr) = order.bch_onchain_option() else {
                return false;
            };
            match crate::stores::bch::verify_bch_payment(
                trimmed,
                &[addr],
                expected_bch_sats,
                true,
            )
            .await
            {
                Ok(v)
                    if v.confirmed
                        && !v.double_spend_detected
                        && v.paid_sats >= expected_bch_sats =>
                {
                    return true;
                }
                Ok(v) => {
                    log::info!(
                        "Seller BCH L1 tx {} for order {} not auto-confirmed (paid={}, expected={}, conf={}, dsproof={})",
                        trimmed,
                        order.order_id,
                        v.paid_sats,
                        expected_bch_sats,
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

    // 5. Lightning preimage — verify SHA-256(preimage) == invoice.payment_hash()
    //    for the exact BOLT11 invoice the merchant issued for this order, and verify
    //    the invoice encodes at least `order.amount_sats`.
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
        use bitcoin::hashes::{Hash as _, sha256::Hash as Sha256};
        let computed_hash = Sha256::hash(&preimage_bytes);
        if computed_hash.as_byte_array() == invoice.payment_hash().as_byte_array() {
            return true;
        }
    }

    false
}

/// Send an encrypted order message to a recipient via NIP-17 gift wrap
pub async fn send_order_message(
    recipient_pubkey: &str,
    content: OrderMessageContent,
) -> Result<String> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let recipient_pk = PublicKey::parse(recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    let message_json = serde_json::to_string(&content)
        .map_err(|e| format!("Failed to serialize order message: {}", e))?;
    log::info!(
        "Sending order message to {}: type={}",
        recipient_pubkey,
        content.message_type
    );
    // market-spec: order lifecycle messages are kind 16 with a numeric `type` tag and
    // structured data in tags (item/amount/payment/status/...). JSON content is kept
    // alongside for richer back-compat with our own parse path.
    let order_tags = {
        let mut t = build_order_message_tags(&content);
        if !t.iter().any(|tag| tag.kind() == "p") {
            t.push(Tag::public_key(recipient_pk));
        }
        t
    };
    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        let mut rumor = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), message_json)
            .tags(order_tags)
            .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor,
        "order message",
    )
    .await?;
    Ok(content.order_id)
}

/// Send a Kind 17 payment receipt to merchant via NIP-17 gift wrap
///
/// This is sent by the buyer after successful payment to confirm the transaction.
/// Includes payment proof that the merchant can verify.
pub async fn send_payment_receipt(
    merchant_pubkey: &str,
    order_id: &str,
    amount_sats: u64,
    payment_method: &str,
    medium_reference: &str,
    proof: &str,
) -> Result<String> {
    send_payment_receipt_with_currency(
        merchant_pubkey,
        order_id,
        amount_sats,
        "sat",
        payment_method,
        medium_reference,
        proof,
    )
    .await
}

/// Currency-aware Kind 17 payment receipt builder emitting a market-spec 4-element
/// `["payment", payment_method, medium_reference, proof]` tag and
/// `["amount", "<amount>", "<currency_unit>"]` (`"sat"` or `"grains"`).
pub async fn send_payment_receipt_with_currency(
    merchant_pubkey: &str,
    order_id: &str,
    amount_minor: u64,
    currency_unit: &str,
    payment_method: &str,
    medium_reference: &str,
    proof: &str,
) -> Result<String> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let recipient_pk =
        PublicKey::parse(merchant_pubkey).map_err(|e| format!("Invalid merchant pubkey: {}", e))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    let amount_label = if currency_unit.eq_ignore_ascii_case("grains") {
        nostrblue_protocol::scruple_tips::format_scruple_auto(amount_minor)
    } else if currency_unit.eq_ignore_ascii_case("bch-sat")
        || currency_unit.eq_ignore_ascii_case("bch_sat")
    {
        nostrblue_protocol::bch_tips::format_bch_auto(amount_minor)
    } else {
        format!("{amount_minor} sats")
    };
    let content = format!(
        "Payment receipt for order {} - {} via {}",
        order_id, amount_label, payment_method,
    );
    let tags = vec![
        Tag::public_key(recipient_pk),
        Tag::custom("alt", vec!["Payment receipt".to_string()]),
        Tag::custom("subject", vec!["order-receipt".to_string()]),
        Tag::custom("order", vec![order_id.to_string()]),
        Tag::custom(
            "payment",
            vec![
                payment_method.to_string(),
                medium_reference.to_string(),
                proof.to_string(),
            ],
        ),
        Tag::custom(
            "amount",
            vec![amount_minor.to_string(), currency_unit.to_string()],
        ),
    ];
    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        let mut rumor = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), &content)
            .tags(tags)
            .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
    log::info!(
        "Sending payment receipt for order {} to merchant {}",
        order_id,
        merchant_pubkey
    );
    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor,
        "payment receipt",
    )
    .await?;
    Ok(order_id.to_string())
}

/// Validate payment proof format based on payment method
///
/// Returns Ok(()) if valid, Err with message if invalid.
fn validate_payment_proof(payment_method: &str, payment_proof: &str) -> Result<()> {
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
                if let Some(hash) = trimmed.strip_prefix("nwc_settled:") {
                    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Err(
                            "Invalid NWC settlement reference: expected 64 hex chars after 'nwc_settled:'"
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
            if payment_proof.len() != 64 {
                return Err("Invalid Bitcoin txid: expected 64 hex chars".to_string());
            }
            if !payment_proof.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("Invalid Bitcoin txid: must be hexadecimal".to_string());
            }
        }
        "scruple_ecash" => {
            for token in payment_proof.split(',') {
                let trimmed = token.trim();
                if trimmed == "manual_payment" {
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
                if trimmed == "manual_payment" {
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
                if trimmed == "manual_payment" {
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
                if trimmed == "manual_payment" {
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

/// Create and place a shop order with one payment proof per merchant.
///
/// A multi-merchant checkout pays each merchant separately; the proof
/// (Lightning preimage) of one merchant's payment is a secret that must not
/// be handed to the others. `merchant_proofs` maps merchant pubkey → proof;
/// a merchant missing from it gets `payment_proof` (the single-merchant
/// case). Each merchant's receipt names that merchant's own subtotal.
pub async fn create_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, String>,
) -> Result<String> {
    let buyer_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    validate_payment_proof(payment_method, payment_proof)?;
    let order_id = crate::utils::format::generate_unique_id();
    let mut merchants: HashMap<String, (Vec<OrderItem>, u64)> = HashMap::new();
    for item in &items {
        let merchant_pubkey = item.product.pubkey.clone();
        let order_item = OrderItem {
            product_coordinate: item.product.coordinate.clone(),
            quantity: item.quantity,
        };
        // P3.3: convert any currency to sats (sats pass through; fiat uses the BTC price
        // service) so fiat-priced listings are checkoutable. Returns None if no rate exists.
        let price_sats = item.product.price.to_sats().ok_or_else(|| {
            format!(
                "Cannot checkout: \"{}\" price of {} {} could not be converted to sats (no exchange rate available).",
                item.product.title,
                item.product.price.amount,
                item.product.price.currency,
            )
        })?;
        let item_total = price_sats
            .checked_mul(item.quantity as u64)
            .ok_or_else(|| {
                format!(
                    "Arithmetic overflow calculating total for '{}' (price {} x quantity {})",
                    item.product.title, price_sats, item.quantity,
                )
            })?;
        let entry = merchants
            .entry(merchant_pubkey)
            .or_insert((Vec::new(), 0u64));
        entry.0.push(order_item);
        entry.1 = entry
            .1
            .checked_add(item_total)
            .ok_or_else(|| "Arithmetic overflow calculating merchant subtotal".to_string())?;
    }
    let total_sats: u64 = {
        let mut total = 0u64;
        for (_, subtotal) in merchants.values() {
            total = total
                .checked_add(*subtotal)
                .ok_or_else(|| "Arithmetic overflow calculating order total".to_string())?;
        }
        total
    };
    let medium_reference = match payment_method {
        "cashu" => "ecash".to_string(),
        "lightning" => "lightning".to_string(),
        "bitcoin" => "bitcoin".to_string(),
        _ => payment_method.to_string(),
    };
    let merchant_count = merchants.len();
    for (merchant_pubkey, (merchant_items, subtotal)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        // N-C: resolve the merchant's payment preference to inform the order flow.
        let pref = resolve_merchant_payment(merchant_pubkey);
        log::info!(
            "Order {} → merchant {} prefers {:?} payment",
            merchant_order_id,
            truncate_pubkey(merchant_pubkey),
            pref
        );
        let order_msg = OrderMessageContent::new_order(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            *subtotal,
            shipping_option.clone(),
        );
        send_order_message(merchant_pubkey, order_msg).await?;
        // Only this merchant's own proof and subtotal leave the client.
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        let payment_msg = OrderMessageContent::new_payment(
            &merchant_order_id,
            payment_method,
            &merchant_proof,
        );
        send_order_message(merchant_pubkey, payment_msg).await?;
        if let Err(e) = send_payment_receipt(
            merchant_pubkey,
            &merchant_order_id,
            *subtotal,
            payment_method,
            &medium_reference,
            &merchant_proof,
        )
        .await
        {
            log::warn!("Failed to send payment receipt: {}", e);
        }
    }
    let now = now_secs();
    for (merchant_pubkey, (merchant_items, merchant_total)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let merchant_shipping = items
            .iter()
            .find(|item| &item.product.pubkey == merchant_pubkey)
            .and_then(|item| item.selected_shipping.clone());
        let first_merchant_item = items
            .iter()
            .find(|item| &item.product.pubkey == merchant_pubkey);
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        let order = ShopOrder {
            order_id: merchant_order_id,
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: *merchant_total,
            currency: Some("sat".to_string()),
            amount_grains: None,
            amount_bch_sats: None,
            status: OrderStatus::Pending,
            shipping_status: None,
            shipping_option: merchant_shipping,
            shipping_address: shipping_address.clone(),
            tracking_number: None,
            carrier: None,
            email: None,
            phone: None,
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            shipped_at: None,
            delivered_at: None,
            note: None,
            download_url: None,
            license_key: None,
            payment_method: Some(payment_method.to_string()),
            payment_proof: Some(merchant_proof),
            payment_request: None,
            payment_options: Vec::new(),
            event_market_coord: first_merchant_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_merchant_item
                .and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_merchant_item.and_then(|i| i.fulfillment_mode.clone()),
        };
        add_buyer_order(order).await;
    }
    log::info!(
        "Created order: {} with {} items, total: {} sats",
        order_id,
        items.len(),
        total_sats
    );
    Ok(order_id)
}

/// Create and place a Scruple-denominated (`XSL` / `grains`) marketplace order with per-merchant
/// eCash (`scashA...`) or L1 (`txid`) payment proofs and market-spec 4-element Kind-17 receipts.
pub async fn create_scruple_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, (String, String)>,
) -> Result<String> {
    let buyer_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    validate_payment_proof(payment_method, payment_proof)?;
    let order_id = crate::utils::format::generate_unique_id();
    let mut merchants: HashMap<String, (Vec<OrderItem>, u64)> = HashMap::new();
    for item in &items {
        let item_grains = calculate_item_total_grains(item)?;
        let entry = merchants
            .entry(item.product.pubkey.clone())
            .or_insert((Vec::new(), 0u64));
        entry.0.push(OrderItem {
            product_coordinate: item.product.coordinate.clone(),
            quantity: item.quantity,
        });
        entry.1 = entry
            .1
            .checked_add(item_grains)
            .ok_or_else(|| "Arithmetic overflow calculating merchant Scruple subtotal".to_string())?;
    }
    let merchant_count = merchants.len();
    for (merchant_pubkey, (merchant_items, subtotal_grains)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let (merchant_medium, merchant_proof) = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| (payment_method.to_string(), payment_proof.to_string()));
        let receipt_sub_medium = if merchant_medium == "scruple_ecash"
            || merchant_proof.starts_with("scashA")
        {
            "ecash"
        } else {
            "onchain"
        };
        let order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            0,
            Some("grains"),
            Some(*subtotal_grains),
            None,
            shipping_option.clone(),
        );
        send_order_message(merchant_pubkey, order_msg).await?;
        let payment_msg =
            OrderMessageContent::new_payment(&merchant_order_id, &merchant_medium, &merchant_proof);
        send_order_message(merchant_pubkey, payment_msg).await?;
        if let Err(e) = send_payment_receipt_with_currency(
            merchant_pubkey,
            &merchant_order_id,
            *subtotal_grains,
            "grains",
            "scruple",
            receipt_sub_medium,
            &merchant_proof,
        )
        .await
        {
            log::warn!("Failed to send Scruple payment receipt: {}", e);
        }
    }
    let now = now_secs();
    for (merchant_pubkey, (merchant_items, subtotal_grains)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let first_item = items
            .iter()
            .find(|item| &item.product.pubkey == merchant_pubkey);
        let (merchant_medium, merchant_proof) = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| (payment_method.to_string(), payment_proof.to_string()));
        let order = ShopOrder {
            order_id: merchant_order_id,
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: 0,
            currency: Some("grains".to_string()),
            amount_grains: Some(*subtotal_grains),
            amount_bch_sats: None,
            status: OrderStatus::Pending,
            shipping_status: None,
            shipping_option: first_item.and_then(|i| i.selected_shipping.clone()),
            shipping_address: shipping_address.clone(),
            tracking_number: None,
            carrier: None,
            email: None,
            phone: None,
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            shipped_at: None,
            delivered_at: None,
            note: None,
            download_url: None,
            license_key: None,
            payment_method: Some(merchant_medium),
            payment_proof: Some(merchant_proof),
            payment_request: None,
            payment_options: Vec::new(),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
        };
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Create and place a Bitcoin Cash (`BCH` / `bch-sat`) marketplace order with per-merchant
/// L1 `txid` proofs and market-spec Kind-17 receipts (`["payment", "bch", "onchain", "<txid>"]`
/// + `["amount", "<sats>", "bch-sat"]`).
///
/// Supports both native BCH listings and fiat-priced listings settled via a locked live BCH
/// quote (`merchant_amounts` overrides the native subtotal when present).
pub async fn create_bch_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, String>,
    merchant_amounts: HashMap<String, u64>,
) -> Result<String> {
    let buyer_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    validate_payment_proof(payment_method, payment_proof)?;
    let order_id = crate::utils::format::generate_unique_id();
    let mut merchants: HashMap<String, (Vec<OrderItem>, u64)> = HashMap::new();
    for item in &items {
        let entry = merchants
            .entry(item.product.pubkey.clone())
            .or_insert((Vec::new(), 0u64));
        entry.0.push(OrderItem {
            product_coordinate: item.product.coordinate.clone(),
            quantity: item.quantity,
        });
        if !merchant_amounts.contains_key(&item.product.pubkey) {
            let item_bch = calculate_item_total_bch_sats(item)?;
            entry.1 = entry
                .1
                .checked_add(item_bch)
                .ok_or_else(|| "Arithmetic overflow calculating merchant BCH subtotal".to_string())?;
        }
    }
    for (pk, entry) in &mut merchants {
        if let Some(&locked) = merchant_amounts.get(pk) {
            entry.1 = locked;
        }
        if entry.1 == 0 {
            return Err("Invalid zero Bitcoin Cash order subtotal".to_string());
        }
    }

    let merchant_count = merchants.len();
    for (merchant_pubkey, (merchant_items, subtotal_bch_sats)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        let order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            0,
            Some("bch-sat"),
            None,
            Some(*subtotal_bch_sats),
            shipping_option.clone(),
        );
        send_order_message(merchant_pubkey, order_msg).await?;
        let payment_msg =
            OrderMessageContent::new_payment(&merchant_order_id, "bch_onchain", &merchant_proof);
        send_order_message(merchant_pubkey, payment_msg).await?;
        if let Err(e) = send_payment_receipt_with_currency(
            merchant_pubkey,
            &merchant_order_id,
            *subtotal_bch_sats,
            "bch-sat",
            "bch",
            "onchain",
            &merchant_proof,
        )
        .await
        {
            log::warn!("Failed to send Bitcoin Cash payment receipt: {}", e);
        }
    }
    let now = now_secs();
    for (merchant_pubkey, (merchant_items, subtotal_bch_sats)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let first_item = items
            .iter()
            .find(|item| &item.product.pubkey == merchant_pubkey);
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        let order = ShopOrder {
            order_id: merchant_order_id,
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: 0,
            currency: Some("bch-sat".to_string()),
            amount_grains: None,
            amount_bch_sats: Some(*subtotal_bch_sats),
            status: OrderStatus::Pending,
            shipping_status: None,
            shipping_option: first_item.and_then(|i| i.selected_shipping.clone()),
            shipping_address: shipping_address.clone(),
            tracking_number: None,
            carrier: None,
            email: None,
            phone: None,
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            shipped_at: None,
            delivered_at: None,
            note: None,
            download_url: None,
            license_key: None,
            payment_method: Some("bch_onchain".to_string()),
            payment_proof: Some(merchant_proof),
            payment_request: None,
            payment_options: Vec::new(),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
        };
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Place a Pay-Later / Request-Invoice order (sends Kind-16 Type-1 order without
/// upfront payment; the merchant can reply with a Kind-16 Type-2 Payment Request
/// or buyer can settle later from `/marketplace/orders`).
pub async fn create_pay_later_order(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    buyer_note: Option<String>,
) -> Result<String> {
    use crate::services::payments::asset::PaymentAsset;
    let buyer_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    let order_id = crate::utils::format::generate_unique_id();
    // Partition strictly by (merchant_pubkey, PaymentAsset) — never mix BTC sats and Scruple grains!
    let mut groups: HashMap<(String, PaymentAsset), (Vec<OrderItem>, u64)> = HashMap::new();
    for item in &items {
        let asset = item_payment_asset(item);
        let item_minor = match asset {
            PaymentAsset::BtcSats => calculate_item_total_sats(item)
                .unwrap_or_else(|_| item.product.price.to_sats().unwrap_or(0).saturating_mul(item.quantity as u64)),
            PaymentAsset::ScrupleGrains => calculate_item_total_grains(item)
                .unwrap_or_else(|_| item.product.price.to_grains().unwrap_or(0).saturating_mul(item.quantity as u64)),
            PaymentAsset::BchSats => calculate_item_total_bch_sats(item)
                .unwrap_or_else(|_| item.product.price.to_bch_sats().unwrap_or(0).saturating_mul(item.quantity as u64)),
        };
        let entry = groups
            .entry((item.product.pubkey.clone(), asset))
            .or_insert((Vec::new(), 0u64));
        entry.0.push(OrderItem {
            product_coordinate: item.product.coordinate.clone(),
            quantity: item.quantity,
        });
        entry.1 = entry.1.saturating_add(item_minor);
    }

    let now = now_secs();
    let group_count = groups.len();
    for ((merchant_pubkey, asset), (merchant_items, subtotal)) in &groups {
        let merchant_order_id = if group_count > 1 {
            let suffix = match asset {
                PaymentAsset::BtcSats => "btc",
                PaymentAsset::ScrupleGrains => "xsl",
                PaymentAsset::BchSats => "bch",
            };
            format!("{}-{}-{}", order_id, truncate_pubkey(merchant_pubkey), suffix)
        } else {
            order_id.clone()
        };
        let (amount_sats, currency, amount_grains, amount_bch_sats) = match asset {
            PaymentAsset::BtcSats => (*subtotal, Some("sat"), None, None),
            PaymentAsset::ScrupleGrains => (0, Some("grains"), Some(*subtotal), None),
            PaymentAsset::BchSats => (0, Some("bch-sat"), None, Some(*subtotal)),
        };
        let order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            amount_sats,
            currency,
            amount_grains,
            amount_bch_sats,
            shipping_option.clone(),
        );
        send_order_message(merchant_pubkey, order_msg).await?;

        let first_item = items
            .iter()
            .find(|item| &item.product.pubkey == merchant_pubkey && item_payment_asset(item) == *asset);
        let order = ShopOrder {
            order_id: merchant_order_id,
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats,
            currency: currency.map(str::to_string),
            amount_grains,
            amount_bch_sats,
            status: OrderStatus::Pending,
            shipping_status: None,
            shipping_option: first_item.and_then(|i| i.selected_shipping.clone()),
            shipping_address: shipping_address.clone(),
            tracking_number: None,
            carrier: None,
            email: None,
            phone: None,
            created_at: now,
            updated_at: now,
            paid_at: None,
            shipped_at: None,
            delivered_at: None,
            note: buyer_note.clone(),
            download_url: None,
            license_key: None,
            payment_method: Some("pay_later".to_string()),
            payment_proof: None,
            payment_request: None,
            payment_options: Vec::new(),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
        };
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Seller action: send a Kind-16 Type-2 Payment Request (BOLT11, Cashu request, or payto target)
/// to the buyer of an existing seller order.
pub async fn send_seller_payment_request(
    order_id: &str,
    method: &str,
    payment_request: &str,
) -> Result<()> {
    let (buyer_pubkey, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.payment_request = Some(payment_request.to_string());
        order.payment_method = Some(method.to_string());
        order.payment_options = vec![OrderPaymentOption {
            medium: method.to_string(),
            reference: payment_request.to_string(),
            detail: None,
        }];
        order.updated_at = now_secs();
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_payment(order_id, method, payment_request);
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: send a multi-option Kind-16 Type-2 Payment Request carrying multiple
/// `["payment", ...]` tags (e.g. Scruple eCash + L1 on-chain simultaneously).
#[cfg_attr(not(feature = "scruple"), allow(dead_code))]
pub async fn send_seller_payment_options(
    order_id: &str,
    options: Vec<OrderPaymentOption>,
) -> Result<()> {
    if options.is_empty() {
        return Err("At least one payment option is required".to_string());
    }
    let (buyer_pubkey, currency, amount_minor, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        let first_display = options
            .first()
            .and_then(|o| o.detail.clone().or_else(|| Some(o.reference.clone())));
        order.payment_request = first_display;
        order.payment_method = options.first().map(|o| o.medium.clone());
        order.payment_options = options.clone();
        order.updated_at = now_secs();
        let (curr, amt) = if order.is_scruple() {
            (Some("grains"), order.amount_grains)
        } else if order.is_bch() {
            (Some("bch-sat"), order.amount_bch_sats)
        } else {
            (Some("sat"), Some(order.amount_sats))
        };
        (order.buyer_pubkey.clone(), curr, amt, order.clone())
    };
    let msg = OrderMessageContent::new_payment_options(order_id, options, currency, amount_minor);
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Buyer action: record payment for an existing Pay-Later / invoice-requested order
/// and send the Kind-17 Payment Receipt to the merchant.
pub async fn record_buyer_order_payment(
    order_id: &str,
    payment_method: &str,
    payment_proof: &str,
) -> Result<()> {
    validate_payment_proof(payment_method, payment_proof)?;
    let (merchant_pubkey, unit, amount_minor, updated) = {
        let mut orders = BUYER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        let now = now_secs();
        order.paid_at = Some(now);
        order.updated_at = now;
        order.payment_method = Some(payment_method.to_string());
        order.payment_proof = Some(payment_proof.to_string());
        let (u, amt) = if order.is_scruple() {
            ("grains", order.amount_grains.unwrap_or(0))
        } else if order.is_bch() {
            ("bch-sat", order.amount_bch_sats.unwrap_or(0))
        } else {
            ("sat", order.amount_sats)
        };
        (order.merchant_pubkey.clone(), u, amt, order.clone())
    };
    let (wire_method, medium_ref) = match payment_method {
        "cashu" => ("cashu", "ecash"),
        "lightning" => ("lightning", "lightning"),
        "bitcoin" => ("bitcoin", "bitcoin"),
        "bch_onchain" | "bch" | "bitcoincash" => ("bch", "onchain"),
        "scruple_ecash" => ("scruple", "ecash"),
        "scruple_onchain" => ("scruple", "onchain"),
        "scruple" => {
            if payment_proof.starts_with("scashA") {
                ("scruple", "ecash")
            } else {
                ("scruple", "onchain")
            }
        }
        other => (other, other),
    };
    let _ = send_payment_receipt_with_currency(
        &merchant_pubkey,
        order_id,
        amount_minor,
        unit,
        wire_method,
        medium_ref,
        payment_proof,
    )
    .await;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Fetch orders for the current user (as buyer)
pub async fn fetch_my_orders() -> Result<Vec<ShopOrder>> {
    Ok(BUYER_ORDERS.read().clone())
}

/// Fetch orders for the current user (as seller)
pub async fn fetch_seller_orders() -> Result<Vec<ShopOrder>> {
    Ok(SELLER_ORDERS.read().clone())
}

/// Process an incoming order message and update local state
/// Uses OrderStatus::from_str() and ShippingStatus::from_str() for parsing
/// sender_pubkey is provided when message comes from gift wrap to identify buyer
pub async fn process_order_message(
    msg: &OrderMessageContent,
    sender_pubkey: Option<&str>,
) -> Result<()> {
    let order_id = &msg.order_id;
    // Payment confirmations, status and shipping updates speak for the
    // merchant; only the merchant may send them.
    if matches!(
        msg.get_type(),
        Some(OrderMessageType::PaymentRequest)
            | Some(OrderMessageType::StatusUpdate)
            | Some(OrderMessageType::ShippingUpdate)
    )
        && let Some(order) = BUYER_ORDERS.read().iter().find(|o| o.order_id == *order_id)
            && !sender_is_merchant(&order.merchant_pubkey, sender_pubkey) {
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
                // Reject cross-buyer order_id collisions so another user cannot overwrite an existing order.
                if let Some(existing) = SELLER_ORDERS
                    .peek()
                    .iter()
                    .find(|o| o.order_id == *order_id)
                    && !existing.buyer_pubkey.eq_ignore_ascii_case(buyer)
                {
                    log::warn!(
                        "Ignoring OrderCreation for {} from {}: order_id already owned by {}",
                        order_id,
                        truncate_pubkey(buyer),
                        truncate_pubkey(&existing.buyer_pubkey)
                    );
                    return Ok(());
                }
                // Reject items whose NIP-99 coordinate belongs to a different merchant.
                for item in &items {
                    let parts: Vec<&str> = item.product_coordinate.splitn(3, ':').collect();
                    if parts.len() == 3 && !parts[1].eq_ignore_ascii_case(&merchant_pubkey) {
                        log::warn!(
                            "Ignoring order {} containing item coordinate {} not owned by merchant",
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
                let mut note = None;
                // Recompute authoritative order total from merchant's own catalog listings & shipping.
                if let Some(authoritative) = compute_authoritative_seller_total(
                    &items,
                    shipping_option.as_deref(),
                    &merchant_pubkey,
                    order_asset,
                ) {
                    if is_scruple {
                        let claimed = amount_grains.unwrap_or(0);
                        if claimed < authoritative {
                            log::warn!(
                                "Order {} claimed {} grains < authoritative catalog total {} grains; enforcing catalog total",
                                order_id,
                                claimed,
                                authoritative
                            );
                            amount_grains = Some(authoritative);
                            note = Some(format!(
                                "Buyer claimed {} grains; enforced catalog total ({} grains).",
                                claimed, authoritative
                            ));
                        }
                    } else if is_bch {
                        let claimed = amount_bch_sats.unwrap_or(0);
                        if claimed < authoritative {
                            log::warn!(
                                "Order {} claimed {} bch-sat < authoritative catalog total {} bch-sat; enforcing catalog total",
                                order_id,
                                claimed,
                                authoritative
                            );
                            amount_bch_sats = Some(authoritative);
                            note = Some(format!(
                                "Buyer claimed {} BCH sats; enforced catalog total ({} BCH sats).",
                                claimed, authoritative
                            ));
                        }
                    } else if total_sats < authoritative {
                        log::warn!(
                            "Order {} claimed {} sats < authoritative catalog total {} sats; enforcing catalog total",
                            order_id,
                            total_sats,
                            authoritative
                        );
                        note = Some(format!(
                            "Buyer claimed {} sats; enforced catalog total ({} sats).",
                            total_sats, authoritative
                        ));
                        total_sats = authoritative;
                    }
                }
                let order = ShopOrder {
                    order_id: order_id.clone(),
                    buyer_pubkey: buyer.to_string(),
                    merchant_pubkey,
                    items,
                    amount_sats: total_sats,
                    currency,
                    amount_grains,
                    amount_bch_sats,
                    status: OrderStatus::Pending,
                    shipping_status: None,
                    shipping_option,
                    shipping_address,
                    tracking_number: None,
                    carrier: None,
                    email: None,
                    phone: None,
                    created_at: msg.timestamp,
                    updated_at: msg.timestamp,
                    paid_at: None,
                    shipped_at: None,
                    delivered_at: None,
                    note,
                    download_url: None,
                    license_key: None,
                    payment_method: None,
                    payment_proof: None,
                    payment_request: None,
                    payment_options: Vec::new(),
                    event_market_coord: None,
                    event_occurrence_coord: None,
                    fulfillment_mode: msg
                        .payload
                        .get("fulfillment_mode")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                };
                add_seller_order(order).await;
                log::info!("Added order {} to seller orders", order_id);
            }
            None
        }
        Some(OrderMessageType::PaymentRequest) => {
            log::info!("Received payment message for order: {}", order_id);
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
                        || (m == "scruple"
                            && (r.eq_ignore_ascii_case("ecash") || r.eq_ignore_ascii_case("onchain"))
                            && !d.starts_with("scashA")
                            && !(d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit()))
                            && (low_d.starts_with("xsl1") || d.contains(':')))
                });
            let looks_like_invoice = options_look_like_request
                || proof_or_req.as_deref().is_some_and(|s| {
                    let low = s.trim().to_ascii_lowercase();
                    low.starts_with("lnbc")
                        || low.starts_with("lntb")
                        || low.starts_with("creq")
                        || low.starts_with("lightning:")
                        || low.starts_with("xsl1")
                        || low.starts_with("scruple:")
                });

            // Check buyer orders first (merchant sent us a payment request or confirmation).
            let buyer_update = {
                let mut orders = BUYER_ORDERS.write();
                orders.iter_mut().find(|o| o.order_id == *order_id).map(|order| {
                    if looks_like_invoice {
                        order.payment_request = proof_or_req.clone();
                        order.payment_method = method.clone();
                        if !parsed_options.is_empty() {
                            order.payment_options = parsed_options.clone();
                        } else if let (Some(m), Some(r)) = (method.clone(), proof_or_req.clone()) {
                            order.payment_options = vec![OrderPaymentOption {
                                medium: m,
                                reference: r,
                                detail: None,
                            }];
                        }
                    } else {
                        order.status = OrderStatus::Confirmed;
                        order.paid_at = Some(msg.timestamp);
                        if let Some(ref p) = proof_or_req {
                            order.payment_proof = Some(p.clone());
                        }
                        if let Some(ref m) = method {
                            order.payment_method = Some(m.clone());
                        }
                    }
                    order.updated_at = msg.timestamp;
                    order.clone()
                })
            };
            if buyer_update.is_some() {
                buyer_update
            } else {
                // Check seller orders (buyer sent payment proof for an order we are fulfilling).
                // Strictly authenticate `sender == order.buyer_pubkey` and NEVER auto-confirm
                // without cryptographic/economic settlement verification.
                let seller_snapshot = SELLER_ORDERS
                    .peek()
                    .iter()
                    .find(|o| o.order_id == *order_id)
                    .cloned();
                if let Some(order_snap) = seller_snapshot {
                    if !sender_is_buyer(&order_snap.buyer_pubkey, sender_pubkey) {
                        log::warn!(
                            "Ignoring PaymentRequest for seller order {} from {} (not the buyer {})",
                            order_id,
                            sender_pubkey.unwrap_or("<unknown>"),
                            truncate_pubkey(&order_snap.buyer_pubkey)
                        );
                        None
                    } else {
                        let verified = match proof_or_req.as_deref() {
                            Some(p) => {
                                verify_incoming_seller_payment(&order_snap, method.as_deref(), p)
                                    .await
                            }
                            None => false,
                        };
                        let mut seller_orders = SELLER_ORDERS.write();
                        seller_orders
                            .iter_mut()
                            .find(|o| o.order_id == *order_id)
                            .map(|order| {
                                if verified {
                                    order.paid_at = Some(msg.timestamp);
                                    if order.status == OrderStatus::Pending {
                                        order.status = OrderStatus::Confirmed;
                                    }
                                }
                                if let Some(ref p) = proof_or_req {
                                    order.payment_proof = Some(p.clone());
                                }
                                if let Some(ref m) = method {
                                    order.payment_method = Some(m.clone());
                                }
                                order.updated_at = order.updated_at.max(msg.timestamp);
                                order.clone()
                            })
                    }
                } else {
                    None
                }
            }
        }
        Some(OrderMessageType::StatusUpdate) => {
            let mut orders = BUYER_ORDERS.write();
            if let Some(status_str) = msg.payload.get("status").and_then(|v| v.as_str()) {
                if let Some(new_status) = OrderStatus::from_str(status_str) {
                    log::info!("Order {} status updated to: {}", order_id, new_status);
                    if let Some(order) = orders.iter_mut().find(|o| o.order_id == *order_id) {
                        order.status = new_status;
                        order.updated_at = msg.timestamp;
                        if !new_status.is_active() {
                            log::info!("Order {} is no longer active", order_id);
                        }
                        Some(order.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
        Some(OrderMessageType::ShippingUpdate) => {
            let tracking = msg.payload.get("tracking_number").and_then(|v| v.as_str());
            let carrier = msg.payload.get("carrier").and_then(|v| v.as_str());
            let status_str = msg.payload.get("status").and_then(|v| v.as_str());
            log::info!(
                "Shipping update for order {}: tracking={:?}",
                order_id,
                tracking
            );
            let mut orders = BUYER_ORDERS.write();
            if let Some(order) = orders.iter_mut().find(|o| o.order_id == *order_id) {
                if let Some(t) = tracking {
                    order.tracking_number = Some(t.to_string());
                }
                if let Some(c) = carrier {
                    order.carrier = Some(c.to_string());
                }
                if let Some(s) = status_str
                    && let Some(ship_status) = ShippingStatus::from_str(s) {
                        order.shipping_status = Some(ship_status);
                        if ship_status == ShippingStatus::Shipped {
                            order.shipped_at = Some(msg.timestamp);
                        } else if ship_status == ShippingStatus::Delivered {
                            order.delivered_at = Some(msg.timestamp);
                        }
                    }
                order.updated_at = msg.timestamp;
                Some(order.clone())
            } else {
                None
            }
        }
        Some(OrderMessageType::Message) => {
            if let Some(text) = msg.payload.get("text").and_then(|v| v.as_str()) {
                log::info!("Message for order {}: {}", order_id, text);
            }
            None
        }
        None => {
            log::warn!("Unknown order message type: {}", msg.message_type);
            None
        }
    };
    if let Some(order) = updated_order
        && let Err(e) = update_persisted_order(&order).await {
            log::warn!("Failed to persist order update to IndexedDB: {}", e);
        }
    Ok(())
}

/// Live ingestion entry point called by `dms/sync.rs` whenever a NIP-17
/// `kind 1059` gift wrap unwraps to a commerce rumor (`kind 16` or `kind 17`).
///
/// Handles both counterparty messages AND cross-device self-copies so buyer &
/// seller orders stay live and synchronized across devices without leaking into `/dms`.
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

        let target_updated = if is_self_copy {
            // Own outgoing Kind-17 receipt synced across devices: record our submitted proof
            // and paid timestamp, but never self-confirm status (only merchant's Kind-16 confirms).
            let mut orders = BUYER_ORDERS.write();
            orders.iter_mut().find(|o| o.order_id == order_id).map(|o| {
                o.paid_at = o.paid_at.or(Some(ts));
                if method.is_some() {
                    o.payment_method = method.clone();
                }
                if proof.is_some() {
                    o.payment_proof = proof.clone();
                }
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
                    log::warn!(
                        "Ignoring Kind-17 receipt for order {} from {} (not the buyer {})",
                        order_id,
                        truncate_pubkey(&sender_hex),
                        truncate_pubkey(&order_snap.buyer_pubkey)
                    );
                    None
                } else {
                    let verified = match proof.as_deref() {
                        Some(p) => {
                            verify_incoming_seller_payment(&order_snap, method.as_deref(), p).await
                        }
                        None => false,
                    };
                    let mut orders = SELLER_ORDERS.write();
                    orders.iter_mut().find(|o| o.order_id == order_id).map(|o| {
                        if verified {
                            o.paid_at = Some(ts);
                            if o.status == OrderStatus::Pending {
                                o.status = OrderStatus::Confirmed;
                            }
                        }
                        if method.is_some() {
                            o.payment_method = method.clone();
                        }
                        if proof.is_some() {
                            o.payment_proof = proof.clone();
                        }
                        o.updated_at = o.updated_at.max(ts);
                        o.clone()
                    })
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
        let parsed = serde_json::from_str::<OrderMessageContent>(&rumor.content)
            .ok()
            .or_else(|| parse_order_message_from_rumor(rumor));
        let Some(msg) = parsed else {
            return Ok(());
        };

        // Reconstruct buyer-placed orders from cross-device self-addressed copies!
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
                    shipping_status: None,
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
                    tracking_number: None,
                    carrier: None,
                    email: None,
                    phone: None,
                    created_at: msg.timestamp,
                    updated_at: msg.timestamp,
                    paid_at: None,
                    shipped_at: None,
                    delivered_at: None,
                    note: None,
                    download_url: None,
                    license_key: None,
                    payment_method: None,
                    payment_proof: None,
                    payment_request: None,
                    payment_options: Vec::new(),
                    event_market_coord: None,
                    event_occurrence_coord: None,
                    fulfillment_mode: msg
                        .payload
                        .get("fulfillment_mode")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                };
                add_buyer_order(order).await;
            }
            return Ok(());
        }

        process_order_message(&msg, Some(&sender_hex)).await?;
    }
    Ok(())
}

/// Listen for order updates via NIP-17 gift wrap messages (manual refresh / catch-up)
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
        if let Ok(unwrapped) = crate::stores::signer::unwrap_gift_wrap(&**signer, event).await {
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

/// Get count of active orders (pending, confirmed, processing)
pub fn get_active_order_count() -> usize {
    BUYER_ORDERS
        .read()
        .iter()
        .filter(|o| o.status.is_active())
        .count()
}

/// Get count of seller's active orders
pub fn get_seller_active_order_count() -> usize {
    SELLER_ORDERS
        .read()
        .iter()
        .filter(|o| o.status.is_active())
        .count()
}

/// Update order status (seller action)
pub async fn update_order_status(
    order_id: &str,
    new_status: OrderStatus,
    shipping_status: Option<ShippingStatus>,
    tracking_number: Option<String>,
    carrier: Option<String>,
) -> Result<()> {
    let mut orders = SELLER_ORDERS.write();
    let order = orders
        .iter_mut()
        .find(|o| o.order_id == order_id)
        .ok_or("Order not found")?;
    order.status = new_status;
    order.updated_at = now_secs();
    if let Some(ref ship_status) = shipping_status {
        order.shipping_status = Some(*ship_status);
        if *ship_status == ShippingStatus::Shipped {
            order.shipped_at = Some(order.updated_at);
        } else if *ship_status == ShippingStatus::Delivered {
            order.delivered_at = Some(order.updated_at);
        }
    }
    if let Some(ref tracking) = tracking_number {
        order.tracking_number = Some(tracking.clone());
    }
    if let Some(ref c) = carrier {
        order.carrier = Some(c.clone());
    }
    let buyer_pubkey = order.buyer_pubkey.clone();
    let order_for_persist = order.clone();
    let content = if shipping_status.is_some() || tracking_number.is_some() {
        OrderMessageContent::new_shipping(
            order_id,
            carrier.as_deref().unwrap_or(""),
            tracking_number.as_deref().unwrap_or(""),
        )
    } else {
        OrderMessageContent::new_status(order_id, new_status.as_str(), None)
    };
    drop(orders);
    send_order_message(&buyer_pubkey, content).await?;
    if let Err(e) = update_persisted_order(&order_for_persist).await {
        log::warn!("Failed to persist seller order update to IndexedDB: {}", e);
    }
    Ok(())
}

/// Add an order to seller orders (deduplicating by order_id and rejecting cross-buyer collisions)
pub async fn add_seller_order(order: ShopOrder) {
    if let Some(existing) = SELLER_ORDERS
        .peek()
        .iter()
        .find(|o| o.order_id == order.order_id)
        && !existing.buyer_pubkey.eq_ignore_ascii_case(&order.buyer_pubkey)
    {
        log::warn!(
            "Refusing to overwrite seller order {} owned by buyer {} with order from {}",
            order.order_id,
            truncate_pubkey(&existing.buyer_pubkey),
            truncate_pubkey(&order.buyer_pubkey)
        );
        return;
    }
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist seller order: {}", e);
    }
    let mut orders = SELLER_ORDERS.write();
    if let Some(existing) = orders.iter_mut().find(|o| o.order_id == order.order_id) {
        if !existing.buyer_pubkey.eq_ignore_ascii_case(&order.buyer_pubkey) {
            return;
        }
        if order.updated_at >= existing.updated_at {
            *existing = order;
        }
    } else {
        orders.insert(0, order);
    }
}

/// Add an order to buyer orders (deduplicating by order_id)
pub async fn add_buyer_order(order: ShopOrder) {
    if let Err(e) = persist_order(&order).await {
        log::warn!("Failed to persist buyer order: {}", e);
    }
    let mut orders = BUYER_ORDERS.write();
    if let Some(existing) = orders.iter_mut().find(|o| o.order_id == order.order_id) {
        if order.updated_at >= existing.updated_at {
            *existing = order;
        }
    } else {
        orders.insert(0, order);
    }
}

#[cfg(test)]
mod merchant_check_tests {
    use super::*;

    const MERCHANT: &str = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";

    #[test]
    fn only_the_order_merchant_may_send_merchant_side_updates() {
        assert!(sender_is_merchant(MERCHANT, Some(MERCHANT)));
        assert!(sender_is_merchant(MERCHANT, Some(&MERCHANT.to_uppercase())));
        assert!(!sender_is_merchant(MERCHANT, Some(&"00".repeat(32))), "a third party");
        assert!(!sender_is_merchant(MERCHANT, None), "an unknown sender");
        assert!(!sender_is_merchant("", Some(MERCHANT)), "an order without a merchant");
    }
}
