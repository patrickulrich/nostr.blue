//! Order placement, payment receipts, seller invoicing, causal reopens,
//! digital delivery, buyer pending-order cancel, and Event Market handoff actions.

use super::codec::{
    build_order_message_tags, send_gift_wrapped_rumor, validate_payment_proof, OrderMessageContent,
};
use super::sync::push_timeline_entry;
use super::*;
use crate::utils::nip99::{OrderMessageKind, OrderTimelineEntry};
use nostrblue_protocol::nip99_commerce::{
    compute_event_receipt_commitment, format_pickup_claim_code,
};

/// Send an encrypted order message to a recipient via NIP-17 gift wrap.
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

/// Send a Kind 17 payment receipt to merchant via NIP-17 gift wrap.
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
/// `["amount", "<amount>", "<currency_unit>"]`.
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

fn generate_pickup_claim_pair(
    first_item: Option<&CartItem>,
    order_id: &str,
    merchant_pubkey: &str,
) -> (Option<String>, Option<String>) {
    let is_pickup = first_item.is_some_and(|i| {
        i.fulfillment_mode.as_deref() == Some("pickup") || i.event_market_coord.is_some()
    });
    if !is_pickup {
        return (None, None);
    }
    let secret = crate::utils::format::generate_unique_id();
    let commitment = compute_event_receipt_commitment(order_id, merchant_pubkey, &secret);
    let code = format_pickup_claim_code(&commitment);
    (Some(code), Some(commitment))
}

/// Per-merchant checkout metadata (exact paid total including shipping + quote snapshot)
/// passed from direct checkout into Kind-16 `OrderCreation` & Kind-17 `PaymentReceipt`.
#[derive(Clone, Debug, Default)]
pub struct MerchantCheckoutMeta {
    pub total_minor: Option<u64>,
    pub shipping_option: Option<String>,
    pub shipping_cost_minor: Option<u64>,
    pub shipping_currency: Option<String>,
    pub shipping_quote_json: Option<String>,
}

/// Create and place a BTC/Lightning/Cashu shop order with one payment proof per merchant.
pub async fn create_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, String>,
    merchant_meta: HashMap<String, MerchantCheckoutMeta>,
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
        let price_sats = item.product.price.to_sats().ok_or_else(|| {
            format!(
                "Cannot checkout: \"{}\" price of {} {} could not be converted to sats.",
                item.product.title, item.product.price.amount, item.product.price.currency,
            )
        })?;
        let item_total = price_sats
            .checked_mul(item.quantity as u64)
            .ok_or_else(|| format!("Arithmetic overflow calculating total for '{}'", item.product.title))?;
        let entry = merchants
            .entry(merchant_pubkey)
            .or_insert((Vec::new(), 0u64));
        entry.0.push(order_item);
        entry.1 = entry
            .1
            .checked_add(item_total)
            .ok_or_else(|| "Arithmetic overflow calculating merchant subtotal".to_string())?;
    }
    let medium_reference = match payment_method {
        "cashu" => "ecash".to_string(),
        "lightning" => "lightning".to_string(),
        "bitcoin" => "bitcoin".to_string(),
        _ => payment_method.to_string(),
    };
    let merchant_count = merchants.len();
    let now = now_secs();
    let mut created_orders = Vec::with_capacity(merchant_count);

    for (merchant_pubkey, (merchant_items, item_subtotal)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let first_item = items.iter().find(|i| &i.product.pubkey == merchant_pubkey);
        let meta = merchant_meta.get(merchant_pubkey);
        let effective_total = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*item_subtotal);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| first_item.and_then(|i| i.selected_shipping.clone()));
        let (claim_code, claim_commitment) =
            generate_pickup_claim_pair(first_item, &merchant_order_id, merchant_pubkey);

        let mut order_msg = OrderMessageContent::new_order(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            effective_total,
            eff_shipping_option.clone(),
        )
        .with_order_extras(
            first_item.and_then(|i| i.fulfillment_mode.as_deref()),
            first_item.and_then(|i| i.event_market_coord.as_deref()),
            first_item.and_then(|i| i.event_occurrence_coord.as_deref()),
            claim_code.as_deref(),
            claim_commitment.as_deref(),
            None,
        );
        if let Some(m) = meta
            && let Some(obj) = order_msg.payload.as_object_mut()
        {
            if let Some(sc) = m.shipping_cost_minor {
                obj.insert("shipping_cost_minor".into(), sc.into());
            }
            if let Some(ref curr) = m.shipping_currency {
                obj.insert("shipping_currency".into(), curr.clone().into());
            }
            if let Some(ref qj) = m.shipping_quote_json {
                obj.insert("shipping_quote_json".into(), qj.clone().into());
            }
        }
        send_order_message(merchant_pubkey, order_msg).await?;
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        // Per market-spec, buyer payment proofs are sent as Kind-17 PaymentReceipt (not overloaded
        // onto Kind-16 Type-2 PaymentRequest, which is merchant -> buyer).
        if let Err(e) = send_payment_receipt(
            merchant_pubkey,
            &merchant_order_id,
            effective_total,
            payment_method,
            &medium_reference,
            &merchant_proof,
        )
        .await
        {
            log::warn!("Failed to send payment receipt: {}", e);
        }

        let mut order = ShopOrder {
            order_id: merchant_order_id.clone(),
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: effective_total,
            currency: Some("sat".to_string()),
            status: OrderStatus::Pending,
            shipping_option: eff_shipping_option,
            shipping_address: shipping_address.clone(),
            shipping_cost_minor: meta.and_then(|m| m.shipping_cost_minor),
            shipping_currency: meta.and_then(|m| m.shipping_currency.clone()),
            shipping_quote_json: meta.and_then(|m| m.shipping_quote_json.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some(payment_method.to_string()),
            payment_proof: Some(merchant_proof),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
            pickup_claim_code: claim_code,
            pickup_receipt_commitment: claim_commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: format!("created:{merchant_order_id}:{now}"),
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: format!("Order placed & paid via {payment_method}"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        created_orders.push(order);
    }

    for order in created_orders {
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Create and place a Scruple-denominated (`XSL` / `grains`) marketplace order.
pub async fn create_scruple_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, (String, String)>,
    merchant_meta: HashMap<String, MerchantCheckoutMeta>,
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
    let now = now_secs();
    let mut created_orders = Vec::with_capacity(merchant_count);

    for (merchant_pubkey, (merchant_items, item_subtotal_grains)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let first_item = items.iter().find(|i| &i.product.pubkey == merchant_pubkey);
        let meta = merchant_meta.get(merchant_pubkey);
        let subtotal_grains = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*item_subtotal_grains);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| first_item.and_then(|i| i.selected_shipping.clone()));
        let (claim_code, claim_commitment) =
            generate_pickup_claim_pair(first_item, &merchant_order_id, merchant_pubkey);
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
        let mut order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            0,
            Some("grains"),
            Some(subtotal_grains),
            None,
            eff_shipping_option.clone(),
        )
        .with_order_extras(
            first_item.and_then(|i| i.fulfillment_mode.as_deref()),
            first_item.and_then(|i| i.event_market_coord.as_deref()),
            first_item.and_then(|i| i.event_occurrence_coord.as_deref()),
            claim_code.as_deref(),
            claim_commitment.as_deref(),
            None,
        );
        if let Some(m) = meta
            && let Some(obj) = order_msg.payload.as_object_mut()
        {
            if let Some(sc) = m.shipping_cost_minor {
                obj.insert("shipping_cost_minor".into(), sc.into());
            }
            if let Some(ref curr) = m.shipping_currency {
                obj.insert("shipping_currency".into(), curr.clone().into());
            }
            if let Some(ref qj) = m.shipping_quote_json {
                obj.insert("shipping_quote_json".into(), qj.clone().into());
            }
        }
        send_order_message(merchant_pubkey, order_msg).await?;
        let _ = send_payment_receipt_with_currency(
            merchant_pubkey,
            &merchant_order_id,
            subtotal_grains,
            "grains",
            "scruple",
            receipt_sub_medium,
            &merchant_proof,
        )
        .await;

        let mut order = ShopOrder {
            order_id: merchant_order_id.clone(),
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: 0,
            currency: Some("grains".to_string()),
            amount_grains: Some(subtotal_grains),
            status: OrderStatus::Pending,
            shipping_option: eff_shipping_option,
            shipping_address: shipping_address.clone(),
            shipping_cost_minor: meta.and_then(|m| m.shipping_cost_minor),
            shipping_currency: meta.and_then(|m| m.shipping_currency.clone()),
            shipping_quote_json: meta.and_then(|m| m.shipping_quote_json.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some(merchant_medium),
            payment_proof: Some(merchant_proof),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
            pickup_claim_code: claim_code,
            pickup_receipt_commitment: claim_commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: format!("created:{merchant_order_id}:{now}"),
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: "Scruple order placed & paid".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        created_orders.push(order);
    }

    for order in created_orders {
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Create and place a Bitcoin Cash (`BCH` / `bch-sat`) marketplace order.
#[allow(clippy::too_many_arguments)]
pub async fn create_bch_shop_order_with_proofs(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    payment_method: &str,
    payment_proof: &str,
    merchant_proofs: HashMap<String, String>,
    merchant_amounts: HashMap<String, u64>,
    merchant_meta: HashMap<String, MerchantCheckoutMeta>,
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
    let now = now_secs();
    let mut created_orders = Vec::with_capacity(merchant_count);

    for (merchant_pubkey, (merchant_items, subtotal_bch_sats)) in &merchants {
        let merchant_order_id = if merchant_count > 1 {
            format!("{}-{}", order_id, truncate_pubkey(merchant_pubkey))
        } else {
            order_id.clone()
        };
        let first_item = items.iter().find(|i| &i.product.pubkey == merchant_pubkey);
        let meta = merchant_meta.get(merchant_pubkey);
        let effective_bch_sats = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*subtotal_bch_sats);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| first_item.and_then(|i| i.selected_shipping.clone()));
        let (claim_code, claim_commitment) =
            generate_pickup_claim_pair(first_item, &merchant_order_id, merchant_pubkey);
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        let mut order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            0,
            Some("bch-sat"),
            None,
            Some(effective_bch_sats),
            eff_shipping_option.clone(),
        )
        .with_order_extras(
            first_item.and_then(|i| i.fulfillment_mode.as_deref()),
            first_item.and_then(|i| i.event_market_coord.as_deref()),
            first_item.and_then(|i| i.event_occurrence_coord.as_deref()),
            claim_code.as_deref(),
            claim_commitment.as_deref(),
            None,
        );
        if let Some(m) = meta
            && let Some(obj) = order_msg.payload.as_object_mut()
        {
            if let Some(sc) = m.shipping_cost_minor {
                obj.insert("shipping_cost_minor".into(), sc.into());
            }
            if let Some(ref curr) = m.shipping_currency {
                obj.insert("shipping_currency".into(), curr.clone().into());
            }
            if let Some(ref qj) = m.shipping_quote_json {
                obj.insert("shipping_quote_json".into(), qj.clone().into());
            }
        }
        send_order_message(merchant_pubkey, order_msg).await?;
        let _ = send_payment_receipt_with_currency(
            merchant_pubkey,
            &merchant_order_id,
            effective_bch_sats,
            "bch-sat",
            "bch",
            "onchain",
            &merchant_proof,
        )
        .await;

        let mut order = ShopOrder {
            order_id: merchant_order_id.clone(),
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats: 0,
            currency: Some("bch-sat".to_string()),
            amount_bch_sats: Some(effective_bch_sats),
            status: OrderStatus::Pending,
            shipping_option: eff_shipping_option,
            shipping_address: shipping_address.clone(),
            shipping_cost_minor: meta.and_then(|m| m.shipping_cost_minor),
            shipping_currency: meta.and_then(|m| m.shipping_currency.clone()),
            shipping_quote_json: meta.and_then(|m| m.shipping_quote_json.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some("bch_onchain".to_string()),
            payment_proof: Some(merchant_proof),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
            pickup_claim_code: claim_code,
            pickup_receipt_commitment: claim_commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: format!("created:{merchant_order_id}:{now}"),
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: "Bitcoin Cash order placed & paid".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        created_orders.push(order);
    }

    for order in created_orders {
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Place a Pay-Later / Request-Invoice order partitioned strictly by `(merchant, asset)`.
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
    let mut groups: HashMap<(String, PaymentAsset), (Vec<OrderItem>, u64)> = HashMap::new();
    for item in &items {
        let asset = item_payment_asset(item);
        let item_minor = match asset {
            PaymentAsset::BtcSats => calculate_item_total_sats(item).unwrap_or_else(|_| {
                item.product
                    .price
                    .to_sats()
                    .unwrap_or(0)
                    .saturating_mul(item.quantity as u64)
            }),
            PaymentAsset::ScrupleGrains => calculate_item_total_grains(item).unwrap_or_else(|_| {
                item.product
                    .price
                    .to_grains()
                    .unwrap_or(0)
                    .saturating_mul(item.quantity as u64)
            }),
            PaymentAsset::BchSats => calculate_item_total_bch_sats(item).unwrap_or_else(|_| {
                item.product
                    .price
                    .to_bch_sats()
                    .unwrap_or(0)
                    .saturating_mul(item.quantity as u64)
            }),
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
        let first_item = items.iter().find(|item| {
            &item.product.pubkey == merchant_pubkey && item_payment_asset(item) == *asset
        });
        let (claim_code, claim_commitment) =
            generate_pickup_claim_pair(first_item, &merchant_order_id, merchant_pubkey);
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
        )
        .with_order_extras(
            first_item.and_then(|i| i.fulfillment_mode.as_deref()),
            first_item.and_then(|i| i.event_market_coord.as_deref()),
            first_item.and_then(|i| i.event_occurrence_coord.as_deref()),
            claim_code.as_deref(),
            claim_commitment.as_deref(),
            buyer_note.as_deref(),
        );
        send_order_message(merchant_pubkey, order_msg).await?;

        let mut order = ShopOrder {
            order_id: merchant_order_id.clone(),
            buyer_pubkey: buyer_pubkey.clone(),
            merchant_pubkey: merchant_pubkey.clone(),
            items: merchant_items.clone(),
            amount_sats,
            currency: currency.map(str::to_string),
            amount_grains,
            amount_bch_sats,
            status: OrderStatus::Pending,
            shipping_option: first_item.and_then(|i| i.selected_shipping.clone()),
            shipping_address: shipping_address.clone(),
            created_at: now,
            updated_at: now,
            note: buyer_note.clone(),
            payment_method: Some("pay_later".to_string()),
            event_market_coord: first_item.and_then(|i| i.event_market_coord.clone()),
            event_occurrence_coord: first_item.and_then(|i| i.event_occurrence_coord.clone()),
            fulfillment_mode: first_item.and_then(|i| i.fulfillment_mode.clone()),
            pickup_claim_code: claim_code,
            pickup_receipt_commitment: claim_commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: format!("created:{merchant_order_id}:{now}"),
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: "Invoice requested (Pay Later)".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        add_buyer_order(order).await;
    }
    Ok(order_id)
}

/// Seller action: send a Kind-16 Type-2 Payment Request.
pub async fn send_seller_payment_request(
    order_id: &str,
    method: &str,
    payment_request: &str,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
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
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("payreq:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::PaymentRequest,
                status: None,
                summary: format!("Sent {method} payment request"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_payment(order_id, method, payment_request);
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: send a multi-option Kind-16 Type-2 Payment Request.
#[cfg_attr(not(any(feature = "scruple", feature = "bch")), allow(dead_code))]
pub async fn send_seller_payment_options(
    order_id: &str,
    options: Vec<OrderPaymentOption>,
) -> Result<()> {
    if options.is_empty() {
        return Err("At least one payment option is required".to_string());
    }
    let now = now_secs();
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
        order.updated_at = now;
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

/// Seller 1-click Lightning invoicing via connected NWC wallet (`nwc_store::make_invoice`).
pub async fn generate_and_send_seller_nwc_invoice(
    order_id: &str,
    amount_sats: u64,
    memo: &str,
) -> Result<String> {
    let amount_msats = amount_sats
        .checked_mul(1_000)
        .ok_or("Invoice amount overflow")?;
    let resp = crate::stores::nwc_store::make_invoice(
        amount_msats,
        Some(memo.to_string()),
        Some(3_600),
    )
    .await?;
    let bolt11 = resp.invoice;
    send_seller_payment_request(order_id, "lightning", &bolt11).await?;
    Ok(bolt11)
}

/// Seller 1-click Lightning invoicing via active Cashu mint (`cashu::lightning::create_mint_quote`).
#[cfg(feature = "cashu")]
pub async fn generate_and_send_seller_cashu_invoice(
    order_id: &str,
    mint_url: String,
    amount_sats: u64,
    memo: &str,
) -> Result<String> {
    let port = nostrblue_core::lifecycle::shop_wallet_settlement_port()
        .ok_or_else(|| "Cashu wallet settlement is not available".to_string())?;
    let bolt11 = port
        .create_cashu_mint_quote(mint_url, amount_sats, Some(memo.to_string()))
        .await?;
    send_seller_payment_request(order_id, "lightning", &bolt11).await?;
    Ok(bolt11)
}

/// Buyer action: record payment for an existing Pay-Later / invoiced order.
pub async fn record_buyer_order_payment(
    order_id: &str,
    payment_method: &str,
    payment_proof: &str,
) -> Result<()> {
    validate_payment_proof(payment_method, payment_proof)?;
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (merchant_pubkey, unit, amount_minor, updated) = {
        let mut orders = BUYER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.paid_at = Some(now);
        order.updated_at = now;
        order.payment_method = Some(payment_method.to_string());
        order.payment_proof = Some(payment_proof.to_string());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("paid:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::PaymentReceipt,
                status: None,
                summary: format!("Submitted {payment_method} payment proof"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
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

/// Update order status / shipping (seller action).
pub async fn update_order_status(
    order_id: &str,
    new_status: OrderStatus,
    shipping_status: Option<ShippingStatus>,
    tracking_number: Option<String>,
    carrier: Option<String>,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (buyer_pubkey, order_for_persist, messages) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.status = new_status;
        order.updated_at = now;
        if let Some(ref ship_status) = shipping_status {
            order.shipping_status = Some(*ship_status);
            if *ship_status == ShippingStatus::Shipped {
                order.shipped_at = Some(now);
            } else if *ship_status == ShippingStatus::Delivered {
                order.delivered_at = Some(now);
            }
        }
        if let Some(ref tracking) = tracking_number {
            order.tracking_number = Some(tracking.clone());
        }
        if let Some(ref c) = carrier {
            order.carrier = Some(c.clone());
        }
        let summary = if shipping_status.is_some() || tracking_number.is_some() {
            format!(
                "Fulfillment updated ({})",
                shipping_status
                    .map(|s| s.as_str())
                    .unwrap_or(new_status.as_str())
            )
        } else {
            format!("Order marked {}", new_status.as_str())
        };
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("status:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: if shipping_status.is_some() {
                    OrderMessageKind::ShippingUpdate
                } else {
                    OrderMessageKind::StatusUpdate
                },
                status: Some(new_status.as_str().to_string()),
                summary,
                reopens_event_id: None,
                tracking_number: tracking_number.clone(),
                carrier: carrier.clone(),
            },
        );
        let mut messages = Vec::new();
        if let Some(ship_status) = shipping_status {
            messages.push(OrderMessageContent::new_shipping_with_status(
                order_id,
                ship_status.as_str(),
                carrier.as_deref().unwrap_or(""),
                tracking_number.as_deref().unwrap_or(""),
            ));
            if new_status == OrderStatus::Completed {
                messages.push(OrderMessageContent::new_status(
                    order_id,
                    new_status.as_str(),
                    None,
                ));
            }
        } else if tracking_number.is_some() {
            messages.push(OrderMessageContent::new_shipping_with_status(
                order_id,
                ShippingStatus::Shipped.as_str(),
                carrier.as_deref().unwrap_or(""),
                tracking_number.as_deref().unwrap_or(""),
            ));
        } else {
            messages.push(OrderMessageContent::new_status(
                order_id,
                new_status.as_str(),
                None,
            ));
        }
        (order.buyer_pubkey.clone(), order.clone(), messages)
    };
    for content in messages {
        send_order_message(&buyer_pubkey, content).await?;
    }
    if let Err(e) = update_persisted_order(&order_for_persist).await {
        log::warn!("Failed to persist seller order update: {}", e);
    }
    Ok(())
}

/// Seller action: explicitly verify & confirm a buyer's reported payment.
pub async fn mark_seller_payment_verified(order_id: &str) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (buyer_pubkey, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.paid_at = order.paid_at.or(Some(now));
        order.payment_verified_at = Some(now);
        if order.status == OrderStatus::Pending {
            order.status = OrderStatus::Confirmed;
        }
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("verified:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some(order.status.as_str().to_string()),
                summary: "Merchant verified payment".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_status(order_id, "confirmed", Some("Payment verified"));
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: causally reopen an accidentally cancelled order (`["reopens", cancel_id]`).
pub async fn reopen_cancelled_seller_order(
    order_id: &str,
    restored_status: OrderStatus,
    cancel_event_id: &str,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (buyer_pubkey, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.status = restored_status;
        order.reopened_from = Some(cancel_event_id.to_string());
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("reopen:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some(restored_status.as_str().to_string()),
                summary: format!("Order reopened → {}", restored_status.as_str()),
                reopens_event_id: Some(cancel_event_id.to_string()),
                tracking_number: None,
                carrier: None,
            },
        );
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_reopen_status(
        order_id,
        restored_status.as_str(),
        cancel_event_id,
        Some("Order reopened by merchant"),
    );
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: deliver digital download URL / license key / SHA-256 hash to buyer.
pub async fn deliver_digital_order(
    order_id: &str,
    download_url: Option<String>,
    license_key: Option<String>,
    content_hash: Option<String>,
    note: Option<String>,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (buyer_pubkey, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        order.download_url = download_url.clone();
        order.license_key = license_key.clone();
        order.digital_content_hash = content_hash.clone();
        order.status = OrderStatus::Completed;
        order.shipping_status = Some(ShippingStatus::Delivered);
        order.delivered_at = Some(now);
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("digital:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::ShippingUpdate,
                status: Some("delivered".into()),
                summary: "Digital goods delivered".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_digital_delivery(
        order_id,
        download_url,
        license_key,
        content_hash,
        note,
    );
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Buyer action: cancel an unpaid pending order and notify the merchant.
pub async fn cancel_buyer_pending_order(order_id: &str, reason: Option<&str>) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (merchant_pubkey, updated) = {
        let mut orders = BUYER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        if order.paid_at.is_some()
            || order.payment_verified_at.is_some()
            || matches!(order.status, OrderStatus::Cancelled | OrderStatus::Completed)
        {
            return Err("Only unpaid open orders can be cancelled directly by the buyer".into());
        }
        order.status = OrderStatus::Cancelled;
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("cancel:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some("cancelled".into()),
                summary: reason
                    .map(|r| format!("Cancelled by buyer ({r})"))
                    .unwrap_or_else(|| "Cancelled by buyer".into()),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        (order.merchant_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_status(order_id, "cancelled", reason);
    send_order_message(&merchant_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller/Organizer action: send an Event Market pickup handoff update
/// (`future_market_ready`, `future_market_revoked`, `future_market_handed_out`).
pub async fn send_event_handoff_update(
    order_id: &str,
    handoff_event: &str,
    note: Option<&str>,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .unwrap_or_default();
    let (buyer_pubkey, updated) = {
        let mut orders = SELLER_ORDERS.write();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or("Order not found")?;
        if handoff_event == "future_market_handed_out" {
            order.status = OrderStatus::Completed;
            order.shipping_status = Some(ShippingStatus::Delivered);
            order.delivered_at = Some(now);
        }
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("handoff:{order_id}:{now}"),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: match handoff_event {
                    "future_market_ready" => OrderMessageKind::FutureMarketReady,
                    "future_market_revoked" => OrderMessageKind::FutureMarketRevoked,
                    _ => OrderMessageKind::FutureMarketHandedOut,
                },
                status: None,
                summary: note.unwrap_or(handoff_event).to_string(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        (order.buyer_pubkey.clone(), order.clone())
    };
    let msg = OrderMessageContent::new_event_handoff(order_id, handoff_event, note);
    send_order_message(&buyer_pubkey, msg).await?;
    let _ = update_persisted_order(&updated).await;
    Ok(())
}
