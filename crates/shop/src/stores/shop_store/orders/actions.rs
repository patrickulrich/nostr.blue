//! Order placement, payment receipts, seller invoicing, causal reopens,
//! digital delivery, buyer pending-order cancel, and Event Market handoff actions.
//!
//! Delivery invariant (`P1-156`): every outbound order mutation sends the NIP-17
//! gift wrap and awaits recipient relay ACK FIRST, captures the real 64-hex
//! `rumor.id` (`P1-153`), records the rumor durably in `ShopDatabase`, and ONLY
//! then mutates local `BUYER_ORDERS`/`SELLER_ORDERS` state.

use super::codec::{
    build_order_encrypted_file_rumor, build_order_message_wire_parts, canonical_payment_medium,
    canonicalize_shipping_coord, is_valid_scruplepay_settled_proof, normalize_type2_payment_option,
    parse_order_encrypted_file_rumor, proof_anti_replay_fingerprints, send_gift_wrapped_rumor,
    validate_payment_proof, OrderEncryptedFileDelivery, OrderMessageContent,
    OrderReturnRequestRecord, ReturnRequestKind, ReturnRequestResolution,
    MAX_ORDER_ENCRYPTED_FILE_BYTES,
};
use super::sync::{
    active_future_market_ready_event_id, get_order_return_request, pending_type2_amount_update,
    persist_local_order_rumor, push_timeline_entry, record_order_encrypted_file,
    record_order_return_request, resolve_order_causal_status,
};
use super::*;
use crate::stores::shop_database::{composite_order_key, composite_order_key_for_order};
use crate::utils::nip99::{sanitize_commerce_http_url, OrderMessageKind, OrderTimelineEntry};
use nostrblue_protocol::nip99_commerce::{
    build_event_order_tags_v2, build_future_market_handoff_rumor_parts,
    compute_pickup_claim_commitment, decode_pickup_claim_qr_payload, derive_pickup_claim_bundle,
    derive_pickup_claim_ref, format_pickup_claim_code, is_valid_nostr_event_id_hex,
    parse_coord_parts, sanitize_public_https_commerce_url, try_build_reopen_status_tags,
    verify_event_receipt_commitment, verify_pickup_claim_preimage,
    verify_pickup_claim_preimage_for_market, EventOrderTagsInput, FutureMarketHandoffKind,
    FutureMarketHandoffRumor, WIRE_TAG_OPENMARKETS,
};

/// Send an encrypted Kind-16 order message with optional validated extra tags (e.g. Open
/// Markets v2 `event_market` + embedded `evidence`), returning
/// `(real_64_hex_rumor_id, finalized_rumor)`.
pub(super) async fn send_order_message_internal(
    recipient_pubkey: &str,
    content: OrderMessageContent,
    extra_tags: Vec<Tag>,
) -> Result<(String, nostr::event::UnsignedEvent)> {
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
    let (base_tags, wire_content) = build_order_message_wire_parts(&content);

    let order_tags = {
        let mut t = base_tags;
        if !extra_tags.is_empty() {
            // Strip any base tags that `extra_tags` authoritatively replaces (such as 2-element
            // `event_market`/`event_occurrence` replaced by 3-element v2 tags, or `reopens`).
            let override_kinds: HashSet<&str> = extra_tags.iter().map(|tag| tag.kind()).collect();
            t.retain(|tag| {
                let k = tag.kind();
                !(override_kinds.contains(k)
                    && matches!(
                        k,
                        "event_market"
                            | "event_occurrence"
                            | "event_schedule"
                            | "event_auth"
                            | "event_assignment"
                            | "fulfillment"
                            | "claim"
                            | "evidence"
                            | "reopens"
                            | "p"
                    )
                    || (override_kinds.contains(WIRE_TAG_OPENMARKETS)
                        && k == WIRE_TAG_OPENMARKETS))
            });
            t.extend(extra_tags);
        }
        // Enforce strictly one `p` tag matching `recipient_pk` (two-party participant invariant).
        t.retain(|tag| tag.kind() != "p");
        t.push(Tag::public_key(recipient_pk));
        t
    };

    let rumor_kind = if content.get_type() == Some(OrderMessageType::PaymentReceipt) {
        KIND_PAYMENT_RECEIPT
    } else {
        KIND_ORDER_MESSAGE
    };
    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        let mut rumor = EventBuilder::new(Kind::Custom(rumor_kind), wire_content)
            .tags(order_tags)
            .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
    let rumor_id = rumor
        .id
        .ok_or("Failed to compute deterministic rumor ID")?
        .to_hex()
        .to_ascii_lowercase();

    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor.clone(),
        "order message",
    )
    .await?;
    Ok((rumor_id, rumor))
}

/// Send an encrypted Kind-16 order message to a recipient via NIP-17 gift wrap,
/// returning the real 64-character hex `rumor.id` (`P1-153`).
pub async fn send_order_message(
    recipient_pubkey: &str,
    content: OrderMessageContent,
) -> Result<String> {
    let (rumor_id, _) = send_order_message_internal(recipient_pubkey, content, Vec::new()).await?;
    Ok(rumor_id)
}

/// Send a Kind 17 payment receipt to merchant via NIP-17 gift wrap, returning the real
/// 64-character hex `rumor.id`.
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

/// Currency-aware Kind 17 payment receipt builder emitting:
/// - Canonical medium (`"ecash"` not `"cashu"`) on 4-element `["payment", medium, ref, proof]`
/// - Strictly 2-element `["amount", "<sats>"]` for BTC receipts (`P1-115`)
/// - 2-element `["amount", "<minor>"]` + explicit `["currency", "grains"|"bch-sat"]` for
///   Scruple / BCH receipts (`P1-115`)
///
/// Returns the real 64-character hex `rumor.id` (`P1-153`).
pub async fn send_payment_receipt_with_currency(
    merchant_pubkey: &str,
    order_id: &str,
    amount_minor: u64,
    currency_unit: &str,
    payment_method: &str,
    medium_reference: &str,
    proof: &str,
) -> Result<String> {
    let (rumor_id, _) = send_payment_receipt_internal(
        merchant_pubkey,
        order_id,
        amount_minor,
        currency_unit,
        payment_method,
        medium_reference,
        proof,
    )
    .await?;
    Ok(rumor_id)
}

async fn send_payment_receipt_internal(
    merchant_pubkey: &str,
    order_id: &str,
    amount_minor: u64,
    currency_unit: &str,
    payment_method: &str,
    medium_reference: &str,
    proof: &str,
) -> Result<(String, nostr::event::UnsignedEvent)> {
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
    let unit_low = currency_unit.trim().to_ascii_lowercase();
    let is_grains = unit_low == "grains" || unit_low == "xsl";
    let is_bch = unit_low == "bch-sat" || unit_low == "bch_sat" || unit_low == "bch";
    let wire_medium = canonical_payment_medium(payment_method);
    let amount_label = if is_grains {
        nostrblue_protocol::scruple_tips::format_scruple_auto(amount_minor)
    } else if is_bch {
        nostrblue_protocol::bch_tips::format_bch_auto(amount_minor)
    } else {
        format!("{amount_minor} sats")
    };
    let content = format!(
        "Payment receipt for order {} - {} via {}",
        order_id, amount_label, wire_medium,
    );
    let mut tags = vec![
        Tag::public_key(recipient_pk),
        Tag::custom("alt", vec!["Payment receipt".to_string()]),
        Tag::custom("subject", vec!["order-receipt".to_string()]),
        Tag::custom("order", vec![order_id.to_string()]),
        Tag::custom(
            "payment",
            vec![
                wire_medium,
                medium_reference.to_string(),
                proof.to_string(),
            ],
        ),
        // Market-spec 2-element `["amount", "<value>"]` (`P1-115`)
        Tag::custom("amount", vec![amount_minor.to_string()]),
    ];
    if is_grains {
        tags.push(Tag::custom("currency", vec!["grains".to_string()]));
    } else if is_bch {
        tags.push(Tag::custom("currency", vec!["bch-sat".to_string()]));
    }

    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        let mut rumor = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), &content)
            .tags(tags)
            .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
    let rumor_id = rumor
        .id
        .ok_or("Failed to compute payment receipt rumor ID")?
        .to_hex()
        .to_ascii_lowercase();
    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor.clone(),
        "payment receipt",
    )
    .await?;
    Ok((rumor_id, rumor))
}

/// Generated Open Markets v2 pickup claim material for a buyer order (`P1-164`).
/// `claim_secret` stays strictly device-local on the buyer's `ShopOrder` and is
/// NEVER transmitted in any Nostr rumor.
#[derive(Clone, Debug, Default)]
struct GeneratedPickupClaim {
    /// Device-local secret preimage (NEVER sent over the wire).
    claim_secret: Option<String>,
    /// Commitment hash sent in the order rumor (`sha256([domain, 2, "commitment", secret])`).
    commitment: Option<String>,
    /// Privacy-preserving Event Market `claimRef` (`["claim", claim_ref]`).
    claim_ref: Option<String>,
    /// Human-readable `XXXX-XXXX-XXXX` lookup code.
    display_code: Option<String>,
}

/// Locate the actual pickup / Event Market item for a merchant across ALL of their cart
/// items rather than arbitrarily inspecting `first_item` (`P1-165`).
fn find_merchant_pickup_item<'a>(
    items: &'a [CartItem],
    merchant_pubkey: &str,
    asset_filter: Option<crate::services::payments::asset::PaymentAsset>,
) -> Option<&'a CartItem> {
    items.iter().find(|i| {
        i.product.pubkey == merchant_pubkey
            && asset_filter.is_none_or(|a| item_payment_asset(i) == a)
            && (i.event_market_coord.is_some()
                || i.fulfillment_mode.as_deref() == Some("pickup"))
    })
}

/// Find the first selected shipping option across all cart items for a merchant.
fn find_merchant_shipping_selection(
    items: &[CartItem],
    merchant_pubkey: &str,
    asset_filter: Option<crate::services::payments::asset::PaymentAsset>,
) -> Option<String> {
    items
        .iter()
        .filter(|i| {
            i.product.pubkey == merchant_pubkey
                && asset_filter.is_none_or(|a| item_payment_asset(i) == a)
        })
        .find_map(|i| i.selected_shipping.clone())
}

/// Generate a 256-bit random `claim_secret` and derive the Open Markets v2
/// [`GeneratedPickupClaim`] (using `derive_pickup_claim_bundle` for Event Markets or
/// `compute_pickup_claim_commitment` for non-event in-person pickup) (`P1-164`).
fn generate_pickup_claim_info(
    pickup_item: Option<&CartItem>,
    event_tags: Option<&EventOrderTagsInput>,
    merchant_pubkey: &str,
) -> GeneratedPickupClaim {
    let market_coord = event_tags
        .map(|t| t.market_coordinate.as_str())
        .or_else(|| pickup_item.and_then(|i| i.event_market_coord.as_deref()));
    let occurrence_coord = event_tags
        .map(|t| t.occurrence_coordinate.as_str())
        .or_else(|| pickup_item.and_then(|i| i.event_occurrence_coord.as_deref()));
    let fulfillment = event_tags
        .map(|t| t.fulfillment_mode.as_str())
        .or_else(|| pickup_item.and_then(|i| i.fulfillment_mode.as_deref()));

    let is_pickup = fulfillment.is_some_and(|f| f.eq_ignore_ascii_case("pickup"))
        || market_coord.is_some();
    if !is_pickup {
        return GeneratedPickupClaim::default();
    }

    // 256 bits of CSPRNG hex via two UUID v4 values (works on WASM and native, zero std::time).
    let claim_secret = format!(
        "{:032x}{:032x}",
        uuid::Uuid::new_v4().as_u128(),
        uuid::Uuid::new_v4().as_u128()
    );

    if let (Some(mkt), Some(occ)) = (market_coord, occurrence_coord)
        && let Ok(bundle) = derive_pickup_claim_bundle(&claim_secret, mkt, occ, merchant_pubkey)
    {
        return GeneratedPickupClaim {
            claim_secret: Some(bundle.claim_secret),
            commitment: Some(bundle.commitment),
            claim_ref: Some(bundle.claim_ref),
            display_code: Some(bundle.display_code),
        };
    }

    if let Ok(commitment) = compute_pickup_claim_commitment(&claim_secret) {
        let display_code = format_pickup_claim_code(&commitment);
        return GeneratedPickupClaim {
            claim_secret: Some(claim_secret),
            commitment: Some(commitment),
            claim_ref: None,
            display_code: Some(display_code),
        };
    }

    GeneratedPickupClaim::default()
}

/// Build validated Open Markets v2 Event Market order tags from `meta.event_order_tags`,
/// injecting `claim_ref` when generated locally (`P1-163`, `P1-164`).
fn build_event_extra_tags(
    meta: Option<&MerchantCheckoutMeta>,
    claim: &GeneratedPickupClaim,
) -> Result<Vec<Tag>> {
    let Some(mut evt_input) = meta.and_then(|m| m.event_order_tags.clone()) else {
        return Ok(Vec::new());
    };
    if evt_input.claim_ref.is_none() {
        evt_input.claim_ref = claim.claim_ref.clone();
    }
    build_event_order_tags_v2(&evt_input)
}

/// Apply shipping quote & organizer fee fields from `MerchantCheckoutMeta` onto an
/// `OrderMessageContent` payload (`P1-26`).
fn apply_meta_to_order_message(
    order_msg: &mut OrderMessageContent,
    meta: Option<&MerchantCheckoutMeta>,
    claim: &GeneratedPickupClaim,
) {
    if let Some(ref cref) = claim.claim_ref {
        *order_msg = order_msg.clone().with_pickup_claim_ref(Some(cref));
    }
    let Some(m) = meta else {
        return;
    };
    if m.organizer_fee_sats.is_some() || m.organizer_fee_proof.is_some() {
        *order_msg = order_msg
            .clone()
            .with_organizer_fee(m.organizer_fee_sats, m.organizer_fee_proof.as_deref());
    }
    if let Some(obj) = order_msg.payload.as_object_mut() {
        if let Some(sc) = m.shipping_cost_minor {
            obj.insert("shipping_cost_minor".into(), sc.into());
        }
        if let Some(ref curr) = m.shipping_currency {
            obj.insert("shipping_currency".into(), curr.clone().into());
        }
        if let Some(ref qj) = m.shipping_quote_json {
            obj.insert("shipping_quote_json".into(), qj.clone().into());
        }
        if let Some(email) = m
            .buyer_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("email".into(), email.into());
        }
        if let Some(phone) = m
            .buyer_phone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("phone".into(), phone.into());
        }
    }
}

/// Per-merchant checkout metadata passed from direct or pay-later checkout into
/// Kind-16 `OrderCreation` & Kind-17 `PaymentReceipt` (shared contract across checkout & orders).
#[derive(Clone, Debug, Default)]
pub struct MerchantCheckoutMeta {
    /// Explicit settlement asset selected by checkout (e.g. `PaymentAsset::BchSats`
    /// when settling fiat-priced items in Bitcoin Cash — `P0-18`).
    pub settlement_asset: Option<crate::services::payments::asset::PaymentAsset>,
    pub total_minor: Option<u64>,
    pub shipping_option: Option<String>,
    pub shipping_cost_minor: Option<u64>,
    pub shipping_currency: Option<String>,
    pub shipping_quote_json: Option<String>,
    pub buyer_email: Option<String>,
    pub buyer_phone: Option<String>,
    pub payment_method_override: Option<String>,
    pub payment_reference_override: Option<String>,
    pub organizer_fee_sats: Option<u64>,
    pub organizer_fee_proof: Option<String>,
    pub event_order_tags: Option<nostrblue_protocol::nip99_commerce::EventOrderTagsInput>,
    pub order_id_override: Option<String>,
    /// True if this merchant's Kind-16/17 order was already submitted and persisted
    /// during an earlier partial multi-merchant attempt (prevents duplicate sends on retry).
    pub already_submitted: bool,
}

/// Deterministically derive a collision-free per-merchant order ID from an optional
/// `override_id` or fallback `base_order_id` (`P2-44`).
///
/// When `total_groups > 1`, appends `-{truncate_pubkey(merchant_pubkey)}` (idempotently)
/// and optional `-{asset_suffix}` so multi-merchant / multi-asset checkouts never collide.
pub fn derive_merchant_order_id(
    override_id: Option<&str>,
    base_order_id: &str,
    merchant_pubkey: &str,
    total_groups: usize,
    asset_suffix: Option<&str>,
) -> String {
    let pk_tag = format!("-{}", truncate_pubkey(merchant_pubkey));
    let asset_tag = asset_suffix
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("-{s}"));

    let root = override_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(base_order_id);

    if total_groups <= 1 {
        return root.to_string();
    }

    let mut out = root.to_string();
    let already_has_pk = out.ends_with(&pk_tag)
        || asset_tag
            .as_deref()
            .is_some_and(|at| out.ends_with(&format!("{pk_tag}{at}")));
    if !already_has_pk {
        out.push_str(&pk_tag);
    }
    if let Some(ref at) = asset_tag
        && !out.ends_with(at)
    {
        out.push_str(at);
    }
    out
}

/// Returns `true` if `BUYER_ORDERS` already holds a persisted order matching
/// `(order_id, buyer_pubkey, merchant_pubkey)` (used to prevent duplicate Kind-16/17
/// sends when retrying a partially delivered multi-merchant checkout).
fn buyer_order_already_persisted(
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let key = composite_order_key(order_id, buyer_pubkey, merchant_pubkey);
    BUYER_ORDERS
        .peek()
        .iter()
        .any(|o| composite_order_key_for_order(o) == key)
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
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    if merchant_proofs.is_empty() {
        validate_payment_proof(payment_method, payment_proof)?;
    }
    let base_order_id = crate::utils::format::generate_unique_id();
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
            .ok_or_else(|| {
                format!(
                    "Arithmetic overflow calculating total for '{}'",
                    item.product.title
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

    let merchant_count = merchants.len();
    let now = now_secs();
    let mut primary_return_order_id: Option<String> = None;

    for (merchant_pubkey, (merchant_items, item_subtotal)) in &merchants {
        let meta = merchant_meta.get(merchant_pubkey);
        let merchant_order_id = derive_merchant_order_id(
            meta.and_then(|m| m.order_id_override.as_deref()),
            &base_order_id,
            merchant_pubkey,
            merchant_count,
            None,
        );
        if primary_return_order_id.is_none() {
            primary_return_order_id = Some(merchant_order_id.clone());
        }
        if meta.is_some_and(|m| m.already_submitted)
            || buyer_order_already_persisted(&merchant_order_id, &buyer_pubkey, merchant_pubkey)
        {
            continue;
        }

        let eff_method = meta
            .and_then(|m| m.payment_method_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(payment_method);
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        validate_payment_proof(eff_method, &merchant_proof)?;

        let medium_reference = meta
            .and_then(|m| m.payment_reference_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| match eff_method.trim().to_ascii_lowercase().as_str() {
                "cashu" | "ecash" => "ecash".to_string(),
                "lightning" => "lightning".to_string(),
                "bitcoin" => "bitcoin".to_string(),
                other => other.to_string(),
            });

        let pickup_item = find_merchant_pickup_item(&items, merchant_pubkey, None);
        let effective_total = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*item_subtotal);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| find_merchant_shipping_selection(&items, merchant_pubkey, None))
            .map(|s| canonicalize_shipping_coord(&s))
            .filter(|s| !s.is_empty());

        let claim = generate_pickup_claim_info(
            pickup_item,
            meta.and_then(|m| m.event_order_tags.as_ref()),
            merchant_pubkey,
        );
        let evt_extra_tags = build_event_extra_tags(meta, &claim)?;

        let eff_market_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.market_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_market_coord.clone()));
        let eff_occ_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.occurrence_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_occurrence_coord.clone()));
        let eff_fulfillment = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.fulfillment_mode.clone())
            .or_else(|| pickup_item.and_then(|i| i.fulfillment_mode.clone()));

        let mut order_msg = OrderMessageContent::new_order(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            effective_total,
            eff_shipping_option.clone(),
        )
        .with_order_extras(
            eff_fulfillment.as_deref(),
            eff_market_coord.as_deref(),
            eff_occ_coord.as_deref(),
            claim.display_code.as_deref(),
            claim.commitment.as_deref(),
            None,
        );
        apply_meta_to_order_message(&mut order_msg, meta, &claim);

        // 1. Send Kind-16 OrderCreation and await recipient relay ACK FIRST.
        let (order_rumor_id, order_rumor) =
            send_order_message_internal(merchant_pubkey, order_msg, evt_extra_tags).await?;

        // 2. Send Kind-17 PaymentReceipt and PROPAGATE ANY ERROR (`P1-156`) so crash-recovery
        //    receipts are never deleted when receipt delivery fails!
        let (receipt_rumor_id, receipt_rumor) = send_payment_receipt_internal(
            merchant_pubkey,
            &merchant_order_id,
            effective_total,
            "sat",
            eff_method,
            &medium_reference,
            &merchant_proof,
        )
        .await?;

        let order_key = composite_order_key(&merchant_order_id, &buyer_pubkey, merchant_pubkey);
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &order_rumor,
        )
        .await;
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &receipt_rumor,
        )
        .await;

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
            email: meta.and_then(|m| m.buyer_email.clone()),
            phone: meta.and_then(|m| m.buyer_phone.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some(eff_method.to_string()),
            payment_proof: Some(merchant_proof),
            event_market_coord: eff_market_coord,
            event_occurrence_coord: eff_occ_coord,
            fulfillment_mode: eff_fulfillment,
            pickup_claim_code: claim.display_code,
            pickup_claim_secret: claim.claim_secret,
            pickup_claim_ref: claim.claim_ref,
            pickup_receipt_commitment: claim.commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: order_rumor_id,
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: format!("Order placed & paid via {eff_method}"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: receipt_rumor_id,
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::PaymentReceipt,
                status: None,
                summary: format!("Sent {eff_method} payment receipt"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        // Persist each succeeded merchant immediately so partial multi-merchant delivery
        // never loses an already-delivered order or its pickup claim secret (`P2-44`).
        add_buyer_order(order).await;
    }

    Ok(primary_return_order_id.unwrap_or(base_order_id))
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
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    if merchant_proofs.is_empty() {
        validate_payment_proof(payment_method, payment_proof)?;
    }
    let base_order_id = crate::utils::format::generate_unique_id();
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
            .ok_or_else(|| {
                "Arithmetic overflow calculating merchant Scruple subtotal".to_string()
            })?;
    }
    let merchant_count = merchants.len();
    let now = now_secs();
    let mut primary_return_order_id: Option<String> = None;

    for (merchant_pubkey, (merchant_items, item_subtotal_grains)) in &merchants {
        let meta = merchant_meta.get(merchant_pubkey);
        let merchant_order_id = derive_merchant_order_id(
            meta.and_then(|m| m.order_id_override.as_deref()),
            &base_order_id,
            merchant_pubkey,
            merchant_count,
            None,
        );
        if primary_return_order_id.is_none() {
            primary_return_order_id = Some(merchant_order_id.clone());
        }
        if meta.is_some_and(|m| m.already_submitted)
            || buyer_order_already_persisted(&merchant_order_id, &buyer_pubkey, merchant_pubkey)
        {
            continue;
        }

        let (base_medium, merchant_proof) = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| (payment_method.to_string(), payment_proof.to_string()));
        let merchant_medium = meta
            .and_then(|m| m.payment_method_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(base_medium);
        validate_payment_proof(&merchant_medium, &merchant_proof)?;

        let pickup_item = find_merchant_pickup_item(&items, merchant_pubkey, None);
        let subtotal_grains = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*item_subtotal_grains);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| find_merchant_shipping_selection(&items, merchant_pubkey, None))
            .map(|s| canonicalize_shipping_coord(&s))
            .filter(|s| !s.is_empty());

        let claim = generate_pickup_claim_info(
            pickup_item,
            meta.and_then(|m| m.event_order_tags.as_ref()),
            merchant_pubkey,
        );
        let evt_extra_tags = build_event_extra_tags(meta, &claim)?;

        let receipt_sub_medium = meta
            .and_then(|m| m.payment_reference_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if merchant_medium == "scruple_ecash" || merchant_proof.starts_with("scashA") {
                    "ecash"
                } else {
                    "onchain"
                }
            });

        let eff_market_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.market_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_market_coord.clone()));
        let eff_occ_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.occurrence_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_occurrence_coord.clone()));
        let eff_fulfillment = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.fulfillment_mode.clone())
            .or_else(|| pickup_item.and_then(|i| i.fulfillment_mode.clone()));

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
            eff_fulfillment.as_deref(),
            eff_market_coord.as_deref(),
            eff_occ_coord.as_deref(),
            claim.display_code.as_deref(),
            claim.commitment.as_deref(),
            None,
        );
        apply_meta_to_order_message(&mut order_msg, meta, &claim);

        let (order_rumor_id, order_rumor) =
            send_order_message_internal(merchant_pubkey, order_msg, evt_extra_tags).await?;

        // Propagate Kind-17 receipt error (`P1-156`)!
        let (receipt_rumor_id, receipt_rumor) = send_payment_receipt_internal(
            merchant_pubkey,
            &merchant_order_id,
            subtotal_grains,
            "grains",
            "scruple",
            receipt_sub_medium,
            &merchant_proof,
        )
        .await?;

        let order_key = composite_order_key(&merchant_order_id, &buyer_pubkey, merchant_pubkey);
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &order_rumor,
        )
        .await;
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &receipt_rumor,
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
            email: meta.and_then(|m| m.buyer_email.clone()),
            phone: meta.and_then(|m| m.buyer_phone.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some(merchant_medium),
            payment_proof: Some(merchant_proof),
            event_market_coord: eff_market_coord,
            event_occurrence_coord: eff_occ_coord,
            fulfillment_mode: eff_fulfillment,
            pickup_claim_code: claim.display_code,
            pickup_claim_secret: claim.claim_secret,
            pickup_claim_ref: claim.claim_ref,
            pickup_receipt_commitment: claim.commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: order_rumor_id,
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
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: receipt_rumor_id,
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::PaymentReceipt,
                status: None,
                summary: "Sent Scruple payment receipt".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        // Persist each succeeded merchant immediately so partial multi-merchant delivery
        // never loses an already-delivered order or its pickup claim secret (`P2-44`).
        add_buyer_order(order).await;
    }

    Ok(primary_return_order_id.unwrap_or(base_order_id))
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
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    if merchant_proofs.is_empty() {
        validate_payment_proof(payment_method, payment_proof)?;
    }
    let base_order_id = crate::utils::format::generate_unique_id();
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
                .ok_or_else(|| {
                    "Arithmetic overflow calculating merchant BCH subtotal".to_string()
                })?;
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
    let mut primary_return_order_id: Option<String> = None;

    for (merchant_pubkey, (merchant_items, subtotal_bch_sats)) in &merchants {
        let meta = merchant_meta.get(merchant_pubkey);
        let merchant_order_id = derive_merchant_order_id(
            meta.and_then(|m| m.order_id_override.as_deref()),
            &base_order_id,
            merchant_pubkey,
            merchant_count,
            None,
        );
        if primary_return_order_id.is_none() {
            primary_return_order_id = Some(merchant_order_id.clone());
        }
        if meta.is_some_and(|m| m.already_submitted)
            || buyer_order_already_persisted(&merchant_order_id, &buyer_pubkey, merchant_pubkey)
        {
            continue;
        }

        let eff_method = meta
            .and_then(|m| m.payment_method_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(payment_method);
        let merchant_proof = merchant_proofs
            .get(merchant_pubkey)
            .cloned()
            .unwrap_or_else(|| payment_proof.to_string());
        validate_payment_proof(eff_method, &merchant_proof)?;

        let pickup_item = find_merchant_pickup_item(&items, merchant_pubkey, None);
        let effective_bch_sats = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(*subtotal_bch_sats);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| find_merchant_shipping_selection(&items, merchant_pubkey, None))
            .map(|s| canonicalize_shipping_coord(&s))
            .filter(|s| !s.is_empty());

        let claim = generate_pickup_claim_info(
            pickup_item,
            meta.and_then(|m| m.event_order_tags.as_ref()),
            merchant_pubkey,
        );
        let evt_extra_tags = build_event_extra_tags(meta, &claim)?;

        let medium_ref = meta
            .and_then(|m| m.payment_reference_override.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("onchain");

        let eff_market_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.market_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_market_coord.clone()));
        let eff_occ_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.occurrence_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_occurrence_coord.clone()));
        let eff_fulfillment = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.fulfillment_mode.clone())
            .or_else(|| pickup_item.and_then(|i| i.fulfillment_mode.clone()));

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
            eff_fulfillment.as_deref(),
            eff_market_coord.as_deref(),
            eff_occ_coord.as_deref(),
            claim.display_code.as_deref(),
            claim.commitment.as_deref(),
            None,
        );
        apply_meta_to_order_message(&mut order_msg, meta, &claim);

        let (order_rumor_id, order_rumor) =
            send_order_message_internal(merchant_pubkey, order_msg, evt_extra_tags).await?;

        // Propagate Kind-17 receipt error (`P1-156`)!
        let (receipt_rumor_id, receipt_rumor) = send_payment_receipt_internal(
            merchant_pubkey,
            &merchant_order_id,
            effective_bch_sats,
            "bch-sat",
            "bch",
            medium_ref,
            &merchant_proof,
        )
        .await?;

        let order_key = composite_order_key(&merchant_order_id, &buyer_pubkey, merchant_pubkey);
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &order_rumor,
        )
        .await;
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &receipt_rumor,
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
            email: meta.and_then(|m| m.buyer_email.clone()),
            phone: meta.and_then(|m| m.buyer_phone.clone()),
            created_at: now,
            updated_at: now,
            paid_at: Some(now),
            payment_method: Some("bch_onchain".to_string()),
            payment_proof: Some(merchant_proof),
            event_market_coord: eff_market_coord,
            event_occurrence_coord: eff_occ_coord,
            fulfillment_mode: eff_fulfillment,
            pickup_claim_code: claim.display_code,
            pickup_claim_secret: claim.claim_secret,
            pickup_claim_ref: claim.claim_ref,
            pickup_receipt_commitment: claim.commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: order_rumor_id,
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
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: receipt_rumor_id,
                timestamp: now,
                actor_pubkey: buyer_pubkey.clone(),
                kind: OrderMessageKind::PaymentReceipt,
                status: None,
                summary: "Sent Bitcoin Cash payment receipt".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        // Persist each succeeded merchant immediately so partial multi-merchant delivery
        // never loses an already-delivered order or its pickup claim secret (`P2-44`).
        add_buyer_order(order).await;
    }

    Ok(primary_return_order_id.unwrap_or(base_order_id))
}

/// Pure, resolved `(merchant, settlement_asset)` Pay-Later order partition (`P0-18`).
#[derive(Clone, Debug)]
pub(crate) struct ResolvedPayLaterGroup {
    pub merchant_pubkey: String,
    pub asset: crate::services::payments::asset::PaymentAsset,
    pub order_items: Vec<OrderItem>,
    pub cart_items: Vec<CartItem>,
    pub currency: &'static str,
    pub amount_sats: u64,
    pub amount_grains: Option<u64>,
    pub amount_bch_sats: Option<u64>,
}

/// Partition Pay-Later cart items by `(merchant_pubkey, effective_settlement_asset)`
/// BEFORE grouping and subtotaling (`P0-18`), resolving fiat-to-BCH settlement from
/// `merchant_meta` keyed by `(merchant_pubkey, PaymentAsset)` and failing closed on
/// incompatible native-asset overrides.
pub(crate) fn resolve_pay_later_groups(
    items: &[CartItem],
    merchant_meta: &HashMap<(String, crate::services::payments::asset::PaymentAsset), MerchantCheckoutMeta>,
) -> Result<Vec<ResolvedPayLaterGroup>> {
    use crate::services::payments::asset::PaymentAsset;
    if items.is_empty() {
        return Err("Cannot create order with no items".to_string());
    }
    for ((pk, key_asset), meta) in merchant_meta {
        if let Some(sa) = meta.settlement_asset
            && sa != *key_asset
        {
            return Err(format!(
                "Checkout metadata settlement asset mismatch for merchant {}",
                truncate_pubkey(pk)
            ));
        }
    }

    type PayLaterGroupValue = (Vec<OrderItem>, Vec<CartItem>, u64);
    let mut groups: HashMap<(String, PaymentAsset), PayLaterGroupValue> = HashMap::new();
    for item in items {
        let pk = &item.product.pubkey;
        let asset = if item.product.price.is_fiat() {
            let has_btc = merchant_meta.contains_key(&(pk.clone(), PaymentAsset::BtcSats));
            let has_bch = merchant_meta
                .get(&(pk.clone(), PaymentAsset::BchSats))
                .is_some_and(|m| m.settlement_asset == Some(PaymentAsset::BchSats));
            let has_xsl = merchant_meta
                .get(&(pk.clone(), PaymentAsset::ScrupleGrains))
                .is_some_and(|m| m.settlement_asset == Some(PaymentAsset::ScrupleGrains));
            if has_bch && !has_btc {
                PaymentAsset::BchSats
            } else if has_btc {
                PaymentAsset::BtcSats
            } else if has_xsl {
                return Err(format!(
                    "Fiat-priced item '{}' cannot settle in Scruple (XSL)",
                    item.product.title
                ));
            } else {
                PaymentAsset::BtcSats
            }
        } else {
            item_payment_asset(item)
        };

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
            PaymentAsset::BchSats => {
                if item.product.price.is_fiat() {
                    calculate_fiat_item_total_bch_sats(item).unwrap_or(0)
                } else {
                    calculate_item_total_bch_sats(item).unwrap_or_else(|_| {
                        item.product
                            .price
                            .to_bch_sats()
                            .unwrap_or(0)
                            .saturating_mul(item.quantity as u64)
                    })
                }
            }
        };

        let entry = groups
            .entry((pk.clone(), asset))
            .or_insert_with(|| (Vec::new(), Vec::new(), 0u64));
        entry.0.push(OrderItem {
            product_coordinate: item.product.coordinate.clone(),
            quantity: item.quantity,
        });
        entry.1.push(item.clone());
        entry.2 = entry.2.saturating_add(item_minor);
    }

    // Reject explicit `settlement_asset` overrides that conflict with a merchant's native items.
    for ((meta_pk, meta_asset), meta) in merchant_meta {
        if meta.settlement_asset.is_some()
            && !groups.contains_key(&(meta_pk.clone(), *meta_asset))
            && items.iter().any(|i| &i.product.pubkey == meta_pk)
        {
            return Err(format!(
                "Settlement asset {:?} is incompatible with item currencies for merchant {}",
                meta_asset,
                truncate_pubkey(meta_pk)
            ));
        }
    }

    let mut out: Vec<ResolvedPayLaterGroup> = Vec::with_capacity(groups.len());
    for ((merchant_pubkey, asset), (order_items, cart_items, subtotal)) in groups {
        let meta = merchant_meta.get(&(merchant_pubkey.clone(), asset));
        let effective_minor = meta
            .and_then(|m| m.total_minor)
            .filter(|&v| v > 0)
            .unwrap_or(subtotal);
        let (amount_sats, currency, amount_grains, amount_bch_sats) = match asset {
            PaymentAsset::BtcSats => (effective_minor, "sat", None, None),
            PaymentAsset::ScrupleGrains => (0, "grains", Some(effective_minor), None),
            PaymentAsset::BchSats => (0, "bch-sat", None, Some(effective_minor)),
        };
        out.push(ResolvedPayLaterGroup {
            merchant_pubkey,
            asset,
            order_items,
            cart_items,
            currency,
            amount_sats,
            amount_grains,
            amount_bch_sats,
        });
    }
    Ok(out)
}

/// Place a Pay-Later / Request-Invoice order partitioned strictly by `(merchant, settlement_asset)`
/// with full per-`(merchant, asset)` shipping/policy/Event Market checkout metadata (`P0-18`, `P1-26`, `P1-116`).
pub async fn create_pay_later_order_with_meta(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    buyer_note: Option<String>,
    merchant_meta: HashMap<(String, crate::services::payments::asset::PaymentAsset), MerchantCheckoutMeta>,
) -> Result<String> {
    use crate::services::payments::asset::PaymentAsset;
    let buyer_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Cannot checkout - not authenticated".to_string())?;
    let base_order_id = crate::utils::format::generate_unique_id();
    let resolved_groups = resolve_pay_later_groups(&items, &merchant_meta)?;

    let now = now_secs();
    let group_count = resolved_groups.len();
    let mut primary_return_order_id: Option<String> = None;

    for group in &resolved_groups {
        let merchant_pubkey = &group.merchant_pubkey;
        let asset = group.asset;
        let merchant_items = &group.order_items;
        let meta = merchant_meta.get(&(merchant_pubkey.clone(), asset));
        let asset_suffix = match asset {
            PaymentAsset::BtcSats => "btc",
            PaymentAsset::ScrupleGrains => "xsl",
            PaymentAsset::BchSats => "bch",
        };
        let merchant_order_id = derive_merchant_order_id(
            meta.and_then(|m| m.order_id_override.as_deref()),
            &base_order_id,
            merchant_pubkey,
            group_count,
            Some(asset_suffix),
        );
        if primary_return_order_id.is_none() {
            primary_return_order_id = Some(merchant_order_id.clone());
        }
        if meta.is_some_and(|m| m.already_submitted)
            || buyer_order_already_persisted(&merchant_order_id, &buyer_pubkey, merchant_pubkey)
        {
            continue;
        }

        let pickup_item = find_merchant_pickup_item(&group.cart_items, merchant_pubkey, None);
        let eff_shipping_option = meta
            .and_then(|m| m.shipping_option.clone())
            .or_else(|| shipping_option.clone())
            .or_else(|| find_merchant_shipping_selection(&group.cart_items, merchant_pubkey, None))
            .map(|s| canonicalize_shipping_coord(&s))
            .filter(|s| !s.is_empty());

        let claim = generate_pickup_claim_info(
            pickup_item,
            meta.and_then(|m| m.event_order_tags.as_ref()),
            merchant_pubkey,
        );
        let evt_extra_tags = build_event_extra_tags(meta, &claim)?;

        let eff_market_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.market_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_market_coord.clone()));
        let eff_occ_coord = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.occurrence_coordinate.clone())
            .or_else(|| pickup_item.and_then(|i| i.event_occurrence_coord.clone()));
        let eff_fulfillment = meta
            .and_then(|m| m.event_order_tags.as_ref())
            .map(|t| t.fulfillment_mode.clone())
            .or_else(|| pickup_item.and_then(|i| i.fulfillment_mode.clone()));

        let amount_sats = group.amount_sats;
        let currency = Some(group.currency);
        let amount_grains = group.amount_grains;
        let amount_bch_sats = group.amount_bch_sats;

        let mut order_msg = OrderMessageContent::new_order_with_currency(
            &merchant_order_id,
            merchant_items.clone(),
            shipping_address.clone(),
            amount_sats,
            currency,
            amount_grains,
            amount_bch_sats,
            eff_shipping_option.clone(),
        )
        .with_order_extras(
            eff_fulfillment.as_deref(),
            eff_market_coord.as_deref(),
            eff_occ_coord.as_deref(),
            claim.display_code.as_deref(),
            claim.commitment.as_deref(),
            buyer_note.as_deref(),
        );
        apply_meta_to_order_message(&mut order_msg, meta, &claim);

        let (order_rumor_id, order_rumor) =
            send_order_message_internal(merchant_pubkey, order_msg, evt_extra_tags).await?;

        let order_key = composite_order_key(&merchant_order_id, &buyer_pubkey, merchant_pubkey);
        persist_local_order_rumor(
            &order_key,
            &merchant_order_id,
            &buyer_pubkey,
            merchant_pubkey,
            &order_rumor,
        )
        .await;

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
            shipping_option: eff_shipping_option,
            shipping_address: shipping_address.clone(),
            shipping_cost_minor: meta.and_then(|m| m.shipping_cost_minor),
            shipping_currency: meta.and_then(|m| m.shipping_currency.clone()),
            shipping_quote_json: meta.and_then(|m| m.shipping_quote_json.clone()),
            email: meta.and_then(|m| m.buyer_email.clone()),
            phone: meta.and_then(|m| m.buyer_phone.clone()),
            created_at: now,
            updated_at: now,
            note: buyer_note.clone(),
            payment_method: Some("pay_later".to_string()),
            event_market_coord: eff_market_coord,
            event_occurrence_coord: eff_occ_coord,
            fulfillment_mode: eff_fulfillment,
            pickup_claim_code: claim.display_code,
            pickup_claim_secret: claim.claim_secret,
            pickup_claim_ref: claim.claim_ref,
            pickup_receipt_commitment: claim.commitment,
            ..Default::default()
        };
        push_timeline_entry(
            &mut order,
            OrderTimelineEntry {
                event_id: order_rumor_id,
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
    Ok(primary_return_order_id.unwrap_or(base_order_id))
}

/// Place a Pay-Later / Request-Invoice order partitioned strictly by `(merchant, asset)`.
pub async fn create_pay_later_order(
    items: Vec<CartItem>,
    shipping_address: Option<String>,
    shipping_option: Option<String>,
    buyer_note: Option<String>,
) -> Result<String> {
    create_pay_later_order_with_meta(
        items,
        shipping_address,
        shipping_option,
        buyer_note,
        HashMap::new(),
    )
    .await
}

/// Seller action: send a Kind-16 Type-2 Payment Request with mandatory `["amount", ...]`
/// and strictly 3-element `["payment", canonical_medium, real_reference]` (`P1-115`, `P1-156`).
pub async fn send_seller_payment_request(
    order_id: &str,
    method: &str,
    payment_request: &str,
) -> Result<()> {
    let (canon_method, real_ref) = normalize_type2_payment_option(method, payment_request, None)
        .ok_or_else(|| {
            "Payment request requires a real invoice, address, mint URL, or offer (placeholders are not allowed)"
                .to_string()
        })?;
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to send a payment request".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if matches!(snapshot.status, OrderStatus::Cancelled | OrderStatus::Completed) {
        return Err("Cannot send a payment request on a closed order".to_string());
    }
    let (unit, amount_minor) = if snapshot.is_scruple() {
        (Some("grains"), snapshot.amount_grains)
    } else if snapshot.is_bch() {
        (Some("bch-sat"), snapshot.amount_bch_sats)
    } else {
        (
            Some("sat"),
            (snapshot.amount_sats > 0).then_some(snapshot.amount_sats),
        )
    };
    let msg = OrderMessageContent::new_payment_request_with_amount(
        &snapshot.order_id,
        &canon_method,
        &real_ref,
        unit,
        amount_minor,
    );
    // Send and await recipient relay ACK FIRST before mutating local state (`P1-156`).
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.payment_request = Some(real_ref.clone());
        order.payment_method = Some(canon_method.clone());
        order.payment_options = vec![OrderPaymentOption {
            medium: canon_method.clone(),
            reference: real_ref,
            detail: None,
        }];
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::PaymentRequest,
                status: None,
                summary: format!("Sent {canon_method} payment request"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: send a multi-option Kind-16 Type-2 Payment Request with strictly 3-element
/// `["payment", medium, real_reference]` tags and mandatory `["amount", ...]` (`P1-115`, `P1-156`).
#[cfg_attr(not(any(feature = "scruple", feature = "bch")), allow(dead_code))]
pub async fn send_seller_payment_options(
    order_id: &str,
    options: Vec<OrderPaymentOption>,
) -> Result<()> {
    let normalized_options: Vec<OrderPaymentOption> = options
        .into_iter()
        .filter_map(|opt| {
            normalize_type2_payment_option(&opt.medium, &opt.reference, opt.detail.as_deref()).map(
                |(m, r)| OrderPaymentOption {
                    medium: m,
                    reference: r,
                    detail: None,
                },
            )
        })
        .collect();
    if normalized_options.is_empty() {
        return Err("At least one valid payment option with a real reference is required".to_string());
    }
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to send payment options".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if matches!(snapshot.status, OrderStatus::Cancelled | OrderStatus::Completed) {
        return Err("Cannot send payment options on a closed order".to_string());
    }
    let (curr, amt) = if snapshot.is_scruple() {
        (Some("grains"), snapshot.amount_grains)
    } else if snapshot.is_bch() {
        (Some("bch-sat"), snapshot.amount_bch_sats)
    } else {
        (Some("sat"), Some(snapshot.amount_sats))
    };
    let msg = OrderMessageContent::new_payment_options(
        &snapshot.order_id,
        normalized_options.clone(),
        curr,
        amt,
    );
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.payment_request = normalized_options.first().map(|o| o.reference.clone());
        order.payment_method = normalized_options.first().map(|o| o.medium.clone());
        order.payment_options = normalized_options;
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::PaymentRequest,
                status: None,
                summary: "Sent payment options to buyer".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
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

/// Buyer action: explicitly approve a merchant's Type-2 updated order total (`P1-114`).
pub async fn accept_buyer_updated_payment_amount(order_key_or_id: &str) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to review order total".to_string())?;
    let updated = {
        let mut orders = BUYER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, order_key_or_id)
            .ok_or("Order not found")?;
        let (new_minor, unit) = pending_type2_amount_update(order)
            .ok_or("No pending updated total to approve on this order")?;
        if order.is_scruple() {
            order.amount_grains = Some(new_minor);
        } else if order.is_bch() {
            order.amount_bch_sats = Some(new_minor);
        } else {
            order.amount_sats = new_minor;
        }
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: format!("accept_amt:{}:{new_minor}:{now}", order.order_id),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some(format!("accepted_amount:{new_minor}:{unit}")),
                summary: format!("Buyer approved updated total ({new_minor} {unit})"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    update_persisted_order(&updated).await?;
    Ok(())
}

/// Buyer action: record payment for an existing Pay-Later / invoiced order.
/// Delivers the Kind-17 receipt and awaits recipient relay ACK BEFORE mutating local state (`P1-156`).
pub async fn record_buyer_order_payment(
    order_id: &str,
    payment_method: &str,
    payment_proof: &str,
) -> Result<()> {
    validate_payment_proof(payment_method, payment_proof)?;
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to submit payment receipt".to_string())?;
    let snapshot = find_order_by_key_or_id(&BUYER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    let (unit, amount_minor) = if snapshot.is_scruple() {
        ("grains", snapshot.amount_grains.unwrap_or(0))
    } else if snapshot.is_bch() {
        ("bch-sat", snapshot.amount_bch_sats.unwrap_or(0))
    } else {
        ("sat", snapshot.amount_sats)
    };
    let payment_method_lower = payment_method.trim().to_ascii_lowercase();
    let (wire_method, medium_ref) = match payment_method_lower.as_str() {
        "cashu" | "ecash" => ("ecash", "ecash"),
        "lightning" => ("lightning", "lightning"),
        "bitcoin" => ("bitcoin", "bitcoin"),
        "bch_onchain" | "bch" | "bitcoincash" => ("bch", "onchain"),
        "scruple_ecash" => ("scruple", "ecash"),
        "scruple_onchain" => ("scruple", "onchain"),
        "scruple" => {
            if payment_proof.starts_with("scashA")
                || is_valid_scruplepay_settled_proof(payment_proof)
            {
                ("scruple", "ecash")
            } else {
                ("scruple", "onchain")
            }
        }
        other => (other, other),
    };

    // Deliver Kind-17 receipt and propagate any relay ACK error (`P1-156`)!
    let (rumor_id, rumor) = send_payment_receipt_internal(
        &snapshot.merchant_pubkey,
        &snapshot.order_id,
        amount_minor,
        unit,
        wire_method,
        medium_ref,
        payment_proof,
    )
    .await?;

    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = BUYER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.paid_at = Some(now);
        order.updated_at = now;
        order.payment_method = Some(payment_method.to_string());
        order.payment_proof = Some(payment_proof.to_string());
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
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
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Update order status / shipping (seller action, backward-compatible wrapper).
pub async fn update_order_status(
    order_id: &str,
    new_status: OrderStatus,
    shipping_status: Option<ShippingStatus>,
    tracking_number: Option<String>,
    carrier: Option<String>,
) -> Result<()> {
    update_order_status_with_tracking_url(
        order_id,
        new_status,
        shipping_status,
        tracking_number,
        carrier,
        None,
    )
    .await
}

/// Update order status / shipping / optional validated `tracking_url` (seller action).
/// Enforces `http://`/`https://` URL validation (`P1-28`), non-regression & `Cancelled`
/// shipping guard (`P1-153`), and relay ACK before local mutation (`P1-156`).
pub async fn update_order_status_with_tracking_url(
    order_id: &str,
    new_status: OrderStatus,
    shipping_status: Option<ShippingStatus>,
    tracking_number: Option<String>,
    carrier: Option<String>,
    tracking_url: Option<String>,
) -> Result<()> {
    let clean_tracking_url = match tracking_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(sanitize_commerce_http_url(raw).ok_or_else(|| {
            "Tracking URL must use a valid http:// or https:// address".to_string()
        })?),
        None => None,
    };
    let clean_tracking_num = tracking_number
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_carrier = carrier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to update order status".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;

    // Guard sticky terminal states (`P1-153`).
    if snapshot.status == OrderStatus::Completed && new_status != OrderStatus::Completed {
        return Err("Completed orders cannot regress to an earlier status".to_string());
    }
    if snapshot.status == OrderStatus::Cancelled && new_status != OrderStatus::Cancelled {
        return Err(
            "Cancelled orders cannot be updated directly; use Reopen Order instead".to_string(),
        );
    }

    let mut messages = Vec::new();
    if let Some(ship_status) = shipping_status {
        messages.push(OrderMessageContent::new_shipping_with_tracking_url(
            &snapshot.order_id,
            ship_status.as_str(),
            clean_carrier.as_deref().unwrap_or(""),
            clean_tracking_num.as_deref().unwrap_or(""),
            clean_tracking_url.as_deref(),
        ));
        if new_status == OrderStatus::Completed {
            messages.push(OrderMessageContent::new_status(
                &snapshot.order_id,
                new_status.as_str(),
                None,
            ));
        }
    } else if clean_tracking_num.is_some() || clean_tracking_url.is_some() {
        messages.push(OrderMessageContent::new_shipping_with_tracking_url(
            &snapshot.order_id,
            ShippingStatus::Shipped.as_str(),
            clean_carrier.as_deref().unwrap_or(""),
            clean_tracking_num.as_deref().unwrap_or(""),
            clean_tracking_url.as_deref(),
        ));
    } else {
        messages.push(OrderMessageContent::new_status(
            &snapshot.order_id,
            new_status.as_str(),
            None,
        ));
    }

    let order_key = order_composite_key(&snapshot);
    let mut sent_rumor_ids: Vec<(String, OrderMessageKind)> = Vec::with_capacity(messages.len());
    for content in messages {
        let kind = match content.get_type() {
            Some(OrderMessageType::ShippingUpdate) => OrderMessageKind::ShippingUpdate,
            _ => OrderMessageKind::StatusUpdate,
        };
        let (rumor_id, rumor) =
            send_order_message_internal(&snapshot.buyer_pubkey, content, Vec::new()).await?;
        persist_local_order_rumor(
            &order_key,
            &snapshot.order_id,
            &snapshot.buyer_pubkey,
            &snapshot.merchant_pubkey,
            &rumor,
        )
        .await;
        sent_rumor_ids.push((rumor_id, kind));
    }

    let order_for_persist = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.status = new_status;
        order.updated_at = now;
        if let Some(ref ship_status) = shipping_status {
            order.shipping_status = Some(*ship_status);
            if *ship_status == ShippingStatus::Shipped {
                order.shipped_at = order.shipped_at.or(Some(now));
            } else if *ship_status == ShippingStatus::Delivered {
                order.delivered_at = Some(now);
            }
        }
        if let Some(ref tracking) = clean_tracking_num {
            order.tracking_number = Some(tracking.clone());
        }
        if let Some(ref c) = clean_carrier {
            order.carrier = Some(c.clone());
        }
        if let Some(ref tu) = clean_tracking_url {
            order.tracking_url = Some(tu.clone());
        }
        for (rumor_id, kind) in sent_rumor_ids {
            let summary = if kind == OrderMessageKind::ShippingUpdate {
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
                    event_id: rumor_id,
                    timestamp: now,
                    actor_pubkey: my_pk.clone(),
                    kind,
                    status: Some(if kind == OrderMessageKind::ShippingUpdate {
                        shipping_status
                            .map(|s| s.as_str().to_string())
                            .unwrap_or_else(|| "shipped".to_string())
                    } else {
                        new_status.as_str().to_string()
                    }),
                    summary,
                    reopens_event_id: None,
                    tracking_number: clean_tracking_num.clone(),
                    carrier: clean_carrier.clone(),
                },
            );
        }
        order.clone()
    };
    if let Err(e) = update_persisted_order(&order_for_persist).await {
        log::warn!("Failed to persist seller order update: {}", e);
    }
    Ok(())
}

/// Collect `scashA...` payment proofs from OTHER **verified** seller orders
/// (`o.payment_verified_at.is_some()`) for Scruple eCash nullifier collision checks.
/// Unverified buyer orders are deliberately excluded so an attacker cannot DoS a
/// real buyer's valid token by submitting a spoofed unverified order first (`P2-26`).
pub fn collect_verified_scruple_ecash_proofs<'a>(
    orders: &'a [ShopOrder],
    exclude_order_key: &str,
) -> Vec<&'a str> {
    orders
        .iter()
        .filter(|o| {
            order_composite_key(o) != exclude_order_key && o.payment_verified_at.is_some()
        })
        .filter_map(|o| o.payment_proof.as_deref().map(str::trim))
        .filter(|p| p.starts_with("scashA"))
        .collect()
}

/// Seller action: explicitly verify & confirm a buyer's reported payment.
/// Checks and durably records `consumed_proofs` anti-replay fingerprints (`P2-26`),
/// and sends confirmation awaiting relay ACK BEFORE mutating local state (`P1-156`).
pub async fn mark_seller_payment_verified(order_id: &str) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to verify payment".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.status == OrderStatus::Cancelled {
        return Err("Cannot confirm payment on a cancelled order; reopen it first".to_string());
    }
    let order_key = order_composite_key(&snapshot);

    // Durable & in-memory verified-order anti-replay guard (`P2-26`).
    let proof_fingerprints: Vec<String> = snapshot
        .payment_proof
        .as_deref()
        .map(|proof| proof_anti_replay_fingerprints(&snapshot, proof))
        .unwrap_or_default();
    for fp in &proof_fingerprints {
        if is_proof_consumed_by_other_scoped_order(fp, &snapshot).await {
            return Err(
                "REPLAY DETECTED: this payment proof was already verified on another order."
                    .to_string(),
            );
        }
    }
    if let Some(raw_proof) = snapshot
        .payment_proof
        .as_deref()
        .map(str::trim)
        .filter(|p| {
            !p.is_empty()
                && *p != "manual_payment"
                && *p != "manual_scruple_payment"
                && *p != "manual_bch_payment"
        })
        && dioxus::core::Runtime::try_current().is_some()
        && SELLER_ORDERS.peek().iter().any(|o| {
            order_composite_key(o) != order_key
                && o.payment_verified_at.is_some()
                && o.payment_proof
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|p| p.eq_ignore_ascii_case(raw_proof))
        })
    {
        return Err(
            "REPLAY DETECTED: this payment proof was already verified on another order."
                .to_string(),
        );
    }

    let msg = OrderMessageContent::new_status(
        &snapshot.order_id,
        "confirmed",
        Some("Payment verified"),
    );
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    for fp in &proof_fingerprints {
        record_consumed_proof_for_order(fp, &order_key).await;
    }
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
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
                event_id: rumor_id,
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
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: causally reopen an accidentally cancelled order (`["reopens", cancel_id]`).
/// Enforces real 64-hex `cancel_event_id` matching the active cancellation, restores
/// pre-cancellation status (never promoting unpaid orders to `Confirmed`), validates wire
/// tags via `try_build_reopen_status_tags`, and awaits relay ACK BEFORE mutating local state (`P1-153`, `P1-156`).
pub async fn reopen_cancelled_seller_order(
    order_id: &str,
    restored_status: OrderStatus,
    cancel_event_id: &str,
) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to reopen order".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.status != OrderStatus::Cancelled {
        return Err("Order is not currently cancelled".to_string());
    }

    let causal = resolve_order_causal_status(&snapshot);
    let active_cancel = causal
        .as_ref()
        .and_then(|c| c.active_cancellation.as_ref());

    let real_cancel_id = if is_valid_nostr_event_id_hex(cancel_event_id) {
        let norm = cancel_event_id.trim().to_ascii_lowercase();
        if let Some(active) = active_cancel
            && is_valid_nostr_event_id_hex(&active.event_id)
            && !active.event_id.eq_ignore_ascii_case(&norm)
        {
            return Err(format!(
                "Reopen ID does not match active cancellation ({})",
                active.event_id
            ));
        }
        norm
    } else if let Some(active) = active_cancel
        && is_valid_nostr_event_id_hex(&active.event_id)
    {
        active.event_id.clone()
    } else {
        return Err(
            "Cannot reopen this cancelled order: missing real 64-hex cancellation rumor ID"
                .to_string(),
        );
    };

    // Never reopen an unpaid order as Confirmed/Processing; restore Pending instead (`P1-153`).
    let is_paid = snapshot.paid_at.is_some() || snapshot.payment_verified_at.is_some();
    let effective_status = if !is_paid
        && matches!(
            restored_status,
            OrderStatus::Confirmed | OrderStatus::Processing | OrderStatus::Completed
        ) {
        OrderStatus::Pending
    } else if matches!(restored_status, OrderStatus::Cancelled) {
        return Err("Reopen target status cannot be cancelled".to_string());
    } else {
        restored_status
    };

    // Validate tags via protocol checked builder (`P1-153`); `build_order_message_tags`
    // emits the canonical single-occurrence `order`/`type`/`status`/`reopens`/`subject` tags.
    let _ = try_build_reopen_status_tags(
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        effective_status.as_str(),
        &real_cancel_id,
    )?;

    let msg = OrderMessageContent::new_reopen_status(
        &snapshot.order_id,
        effective_status.as_str(),
        &real_cancel_id,
        Some("Order reopened by merchant"),
    );
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.status = effective_status;
        order.reopened_from = Some(real_cancel_id.clone());
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some(effective_status.as_str().to_string()),
                summary: format!("Order reopened → {}", effective_status.as_str()),
                reopens_event_id: Some(real_cancel_id),
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Pure validation for seller digital delivery (`3.14-CRIT`):
/// - Rejects `Cancelled` orders.
/// - Fails closed on unpaid `Pending` orders (`payment_verified_at.is_none()`) unless
///   `allow_unpaid == true` (explicit merchant confirmation).
/// - Restricts `download_url` strictly to public `https://` URLs (`is_public_host`,
///   rejecting `http://`, loopback, RFC1918/link-local IPs, and embedded credentials).
pub(crate) fn validate_digital_delivery_input(
    status: OrderStatus,
    payment_verified_at: Option<u64>,
    allow_unpaid: bool,
    download_url: Option<&str>,
    license_key: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    if status == OrderStatus::Cancelled {
        return Err("Cannot deliver digital goods for a cancelled order".to_string());
    }
    if !allow_unpaid && status == OrderStatus::Pending && payment_verified_at.is_none() {
        return Err(
            "Payment has not been verified for this Pending order. Confirm payment before delivering digital goods."
                .to_string(),
        );
    }
    let clean_download_url = match download_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(sanitize_public_https_commerce_url(raw).ok_or_else(|| {
            "Download URL must use a public https:// address".to_string()
        })?),
        None => None,
    };
    let clean_license_key = license_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if clean_download_url.is_none() && clean_license_key.is_none() {
        return Err("Provide a valid public https:// download URL or license key".to_string());
    }
    Ok((clean_download_url, clean_license_key))
}

/// Seller action: deliver digital download URL / license key / SHA-256 hash to buyer
/// via encrypted NIP-17 Kind-16 Type-4 fulfillment (`3.14-CRIT`).
///
/// Fails closed on unpaid `Pending` orders unless explicit merchant override is passed
/// via [`deliver_digital_order_with_confirmation`].
#[allow(dead_code)]
pub async fn deliver_digital_order(
    order_id: &str,
    download_url: Option<String>,
    license_key: Option<String>,
    content_hash: Option<String>,
    note: Option<String>,
) -> Result<()> {
    deliver_digital_order_with_confirmation(
        order_id,
        download_url,
        license_key,
        content_hash,
        note,
        false,
    )
    .await
}

/// Seller action: deliver digital download URL / license key / SHA-256 hash to buyer
/// via encrypted NIP-17 Kind-16 Type-4 fulfillment, enforcing public `https://` URLs
/// (`is_public_host`), unpaid `Pending` gating, `Cancelled` rejection, and relay ACK
/// BEFORE mutating local state (`3.14-CRIT`, `P1-153`, `P1-156`).
pub async fn deliver_digital_order_with_confirmation(
    order_id: &str,
    download_url: Option<String>,
    license_key: Option<String>,
    content_hash: Option<String>,
    note: Option<String>,
    allow_unpaid: bool,
) -> Result<()> {
    let clean_content_hash = content_hash
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_note = note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to deliver digital goods".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    let (clean_download_url, clean_license_key) = validate_digital_delivery_input(
        snapshot.status,
        snapshot.payment_verified_at,
        allow_unpaid,
        download_url.as_deref(),
        license_key.as_deref(),
    )?;

    let msg = OrderMessageContent::new_digital_delivery(
        &snapshot.order_id,
        clean_download_url.clone(),
        clean_license_key.clone(),
        clean_content_hash.clone(),
        clean_note,
    );
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.download_url = clean_download_url;
        order.license_key = clean_license_key;
        order.digital_content_hash = clean_content_hash;
        order.status = OrderStatus::Completed;
        order.shipping_status = Some(ShippingStatus::Delivered);
        order.delivered_at = Some(now);
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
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
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Seller action: encrypt digital file bytes with AES-256-GCM, upload ciphertext to
/// Blossom over public HTTPS, send a NIP-17 `kind:15` encrypted file rumor bound to
/// `order_id`, await recipient relay ACK BEFORE mutating local state, and persist both
/// the rumor and updated seller order (`3.14e`).
pub async fn deliver_encrypted_digital_file(
    order_id: &str,
    plaintext_bytes: Vec<u8>,
    filename: &str,
    mime_type: &str,
    note: Option<String>,
    allow_unpaid: bool,
) -> Result<OrderEncryptedFileDelivery> {
    if plaintext_bytes.is_empty() {
        return Err("Select a non-empty file to encrypt and deliver".to_string());
    }
    if plaintext_bytes.len() > MAX_ORDER_ENCRYPTED_FILE_BYTES {
        return Err(format!(
            "File exceeds maximum encrypted delivery size ({} MiB)",
            MAX_ORDER_ENCRYPTED_FILE_BYTES / (1024 * 1024)
        ));
    }

    let now = now_secs();
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to deliver encrypted digital goods".to_string());
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = nostr_client::get_cached_pubkey()
        .map_err(|_| "Sign in to deliver encrypted digital goods".to_string())?;
    let my_pk = sender_pk.to_hex().to_ascii_lowercase();

    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.status == OrderStatus::Cancelled {
        return Err("Cannot deliver encrypted files for a cancelled order".to_string());
    }
    if !allow_unpaid
        && snapshot.status == OrderStatus::Pending
        && snapshot.payment_verified_at.is_none()
    {
        return Err(
            "Payment has not been verified for this Pending order. Confirm payment before delivering encrypted digital goods."
                .to_string(),
        );
    }

    let recipient_pk = PublicKey::parse(&snapshot.buyer_pubkey)
        .map_err(|e| format!("Invalid buyer pubkey: {e}"))?;

    // 1. Encrypt plaintext with fresh random AES-256-GCM key + 12-byte nonce (`x` + `ox`).
    let encrypted = nostrblue_protocol::nip17_media::encrypt_nip17_file(&plaintext_bytes)?;

    // 2. Upload ciphertext to Blossom via ephemeral keypair over public HTTPS.
    let uploaded_url = crate::stores::media::blossom_store::upload_encrypted_blob_ephemeral(
        encrypted.ciphertext.clone(),
        None,
    )
    .await
    .map_err(|e| format!("Encrypted file upload to Blossom failed: {e}"))?;

    let clean_filename = nostrblue_protocol::nip17_media::sanitize_nip17_filename(filename);
    let clean_note = note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // 3. Build NIP-17 `kind:15` rumor and await recipient relay ACK BEFORE local mutation.
    let rumor = build_order_encrypted_file_rumor(
        sender_pk,
        recipient_pk,
        &snapshot.order_id,
        &uploaded_url,
        mime_type,
        &encrypted,
        clean_filename.as_deref(),
        clean_note.as_deref(),
    )?;
    let (_, delivery) = parse_order_encrypted_file_rumor(&rumor)
        .ok_or("Constructed encrypted file rumor failed validation")?;

    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor.clone(),
        "encrypted order file",
    )
    .await?;

    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;
    record_order_encrypted_file(&order_key, delivery.clone());

    let fname_label = delivery
        .filename
        .as_deref()
        .unwrap_or("encrypted-file")
        .to_string();
    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.digital_content_hash = Some(delivery.plaintext_sha256.clone());
        order.status = OrderStatus::Completed;
        order.shipping_status = Some(ShippingStatus::Delivered);
        order.delivered_at = Some(now);
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: delivery.rumor_id.clone(),
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::ShippingUpdate,
                status: Some("delivered".into()),
                summary: format!("Encrypted digital file delivered ({fname_label})"),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(delivery)
}

/// Buyer action: submit a structured Return / Refund / Exchange request (`3.14e`) via
/// encrypted Kind-16 StatusUpdate (`status: "refund_requested"`, `request_type: ...`).
pub async fn submit_buyer_return_request(
    order_id: &str,
    request_kind: ReturnRequestKind,
    reason: &str,
) -> Result<OrderReturnRequestRecord> {
    let clean_reason = reason.trim();
    if clean_reason.is_empty() {
        return Err("Please provide a brief reason for your request".to_string());
    }
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to submit a return or refund request".to_string())?;
    let snapshot = find_order_by_key_or_id(&BUYER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.status == OrderStatus::Cancelled {
        return Err("Cannot request a return or refund on a cancelled order".to_string());
    }

    let msg = OrderMessageContent::new_return_request(&snapshot.order_id, request_kind, clean_reason);
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.merchant_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let record = OrderReturnRequestRecord {
        order_id: snapshot.order_id.clone(),
        request_rumor_id: rumor_id.clone(),
        request_kind,
        reason: clean_reason.to_string(),
        requested_by: my_pk.clone(),
        requested_at: now,
        resolution: ReturnRequestResolution::PendingReview,
    };
    record_order_return_request(&order_key, record.clone());

    let updated = {
        let mut orders = BUYER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.refund_requested = true;
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some("refund_requested".into()),
                summary: format!("Buyer requested {}: {}", request_kind.label(), clean_reason),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(record)
}

/// Seller action: Accept or Decline a buyer's pending Return / Refund / Exchange request (`3.14e`).
pub async fn resolve_seller_return_request(
    order_id: &str,
    accept: bool,
    note: Option<&str>,
) -> Result<OrderReturnRequestRecord> {
    let clean_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to review return requests".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    let existing = get_order_return_request(&snapshot);
    if existing.is_none() && !snapshot.refund_requested {
        return Err("No pending return, refund, or exchange request on this order".to_string());
    }

    let msg = OrderMessageContent::new_return_resolution(
        &snapshot.order_id,
        accept,
        clean_note.as_deref(),
    );
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let resolution = if accept {
        ReturnRequestResolution::Accepted {
            note: clean_note.clone(),
            resolved_at: now,
            rumor_id: rumor_id.clone(),
        }
    } else {
        ReturnRequestResolution::Declined {
            note: clean_note.clone(),
            resolved_at: now,
            rumor_id: rumor_id.clone(),
        }
    };
    let mut record = existing.unwrap_or(OrderReturnRequestRecord {
        order_id: snapshot.order_id.clone(),
        request_rumor_id: rumor_id.clone(),
        request_kind: ReturnRequestKind::Refund,
        reason: String::new(),
        requested_by: snapshot.buyer_pubkey.clone(),
        requested_at: snapshot.created_at,
        resolution: ReturnRequestResolution::PendingReview,
    });
    record.resolution = resolution;
    let kind_label = record.request_kind.label();
    record_order_return_request(&order_key, record.clone());

    let status_wire = if accept {
        "refund_accepted"
    } else {
        "refund_declined"
    };
    let verb = if accept { "accepted" } else { "declined" };
    let summary = match clean_note {
        Some(ref n) => format!("Merchant {verb} {kind_label} request: {n}"),
        None => format!("Merchant {verb} {kind_label} request"),
    };

    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.refund_requested = false;
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: OrderMessageKind::StatusUpdate,
                status: Some(status_wire.into()),
                summary,
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(record)
}

/// Buyer action: cancel an unpaid pending order and notify the merchant.
/// Sends cancellation and awaits relay ACK BEFORE mutating local state (`P1-156`).
pub async fn cancel_buyer_pending_order(order_id: &str, reason: Option<&str>) -> Result<()> {
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to cancel order".to_string())?;
    let snapshot = find_order_by_key_or_id(&BUYER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.paid_at.is_some()
        || snapshot.payment_verified_at.is_some()
        || matches!(
            snapshot.status,
            OrderStatus::Cancelled | OrderStatus::Completed
        )
    {
        return Err("Only unpaid open orders can be cancelled directly by the buyer".into());
    }
    let msg = OrderMessageContent::new_status(&snapshot.order_id, "cancelled", reason);
    let (rumor_id, rumor) =
        send_order_message_internal(&snapshot.merchant_pubkey, msg, Vec::new()).await?;
    let order_key = order_composite_key(&snapshot);
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &rumor,
    )
    .await;

    let updated = {
        let mut orders = BUYER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        order.status = OrderStatus::Cancelled;
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: rumor_id,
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
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Cryptographically verify a buyer's scanned or typed pickup QR payload / `claim_secret`
/// preimage against an order's stored commitment / Event Market `claimRef` (`P1-164`).
pub fn verify_order_pickup_claim(order: &ShopOrder, scanned_or_entered_qr: &str) -> Result<String> {
    let (claim_secret, qr_claim_ref) = decode_pickup_claim_qr_payload(scanned_or_entered_qr)?;
    if let (Some(qr_ref), Some(expected_ref)) = (&qr_claim_ref, &order.pickup_claim_ref)
        && !qr_ref.eq_ignore_ascii_case(expected_ref)
    {
        return Err("Scanned pickup QR belongs to a different order claim reference".to_string());
    }

    let commitment_ok = order
        .pickup_receipt_commitment
        .as_deref()
        .is_some_and(|comm| verify_pickup_claim_preimage(&claim_secret, comm));

    let market_ref_ok = match (
        order.pickup_claim_ref.as_deref(),
        order.event_market_coord.as_deref(),
        order.event_occurrence_coord.as_deref(),
    ) {
        (Some(expected_ref), Some(mkt), Some(occ)) => verify_pickup_claim_preimage_for_market(
            &claim_secret,
            expected_ref,
            mkt,
            occ,
            &order.merchant_pubkey,
        ),
        _ => false,
    };

    if commitment_ok || market_ref_ok {
        return Ok(claim_secret);
    }

    // Legacy v1 compatibility (only for orders created prior to v2 preimage claims).
    if order.pickup_claim_ref.is_none()
        && let Some(comm) = order.pickup_receipt_commitment.as_deref()
        && verify_event_receipt_commitment(comm, &order.order_id, &order.merchant_pubkey, &claim_secret)
    {
        return Ok(claim_secret);
    }

    Err("Pickup claim secret does not match this order's commitment".to_string())
}

/// Send an Open Markets v2 Merchant↔Organizer `future_market_*` Kind-16 machine rumor
/// strictly via `build_future_market_handoff_rumor_parts` (ZERO `WIRE_TAG_COMMERCE_EXT`,
/// ZERO `order`/`orderId`, ZERO buyer pubkey leakage) (`P1-152`).
async fn send_future_market_handoff_rumor(
    counterparty_pubkey: &str,
    handoff: &FutureMarketHandoffRumor,
) -> Result<(String, nostr::event::UnsignedEvent)> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let recipient_pk = PublicKey::parse(counterparty_pubkey)
        .map_err(|e| format!("Invalid handoff recipient pubkey: {e}"))?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {e}"))?;

    let (tags, content_json) =
        build_future_market_handoff_rumor_parts(counterparty_pubkey, handoff)?;
    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        let mut r = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), content_json)
            .tags(tags)
            .finalize_unsigned(sender_pk);
        r.ensure_id();
        r
    };
    let rumor_id = rumor
        .id
        .ok_or("Failed to compute handoff rumor ID")?
        .to_hex()
        .to_ascii_lowercase();
    send_gift_wrapped_rumor(
        &client,
        &signer,
        recipient_pk,
        sender_pk,
        rumor.clone(),
        "event market handoff",
    )
    .await?;
    Ok((rumor_id, rumor))
}

/// Seller/Organizer action: send an Event Market pickup handoff update
/// (`future_market_ready`, `future_market_revoked`, `future_market_handed_out`).
///
/// Enforces:
/// - Verified payment & non-terminal order state before `ready`/`handed_out` (`P1-153`)
/// - Privacy-preserving v2 Merchant↔Organizer handoff rumors via
///   `build_future_market_handoff_rumor_parts` (`P1-152`)
/// - Standard buyer Kind-16 Type-3 status notifications (never leaking organizer handoff tags)
/// - Relay ACK before local state mutation (`P1-156`).
pub async fn send_event_handoff_update(
    order_id: &str,
    handoff_event: &str,
    note: Option<&str>,
) -> Result<()> {
    let handoff_kind = FutureMarketHandoffKind::from_wire(handoff_event)
        .ok_or_else(|| format!("Unsupported Event Market handoff action '{handoff_event}'"))?;
    let now = now_secs();
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to update Event Market handoff".to_string())?;
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;

    // Payment & terminal guards (`P1-153`)
    if matches!(
        snapshot.status,
        OrderStatus::Cancelled | OrderStatus::Completed
    ) {
        return Err("Cannot change Event Market handoff on a cancelled or completed order".into());
    }
    let payment_verified = snapshot.payment_verified_at.is_some()
        || matches!(snapshot.status, OrderStatus::Confirmed | OrderStatus::Processing);
    if matches!(
        handoff_kind,
        FutureMarketHandoffKind::FutureMarketReady | FutureMarketHandoffKind::FutureMarketHandedOut
    ) && !payment_verified
    {
        return Err(
            "Verify payment before marking an Event Market order ready or handed out".into(),
        );
    }

    let order_key = order_composite_key(&snapshot);
    let organizer_pk = snapshot
        .event_market_coord
        .as_deref()
        .and_then(parse_coord_parts)
        .map(|(_, pk, _)| pk)
        .filter(|pk| !pk.eq_ignore_ascii_case(&my_pk));

    let effective_claim_ref = snapshot.pickup_claim_ref.clone().or_else(|| {
        let mkt = snapshot.event_market_coord.as_deref()?;
        let occ = snapshot.event_occurrence_coord.as_deref()?;
        let comm = snapshot.pickup_receipt_commitment.as_deref()?;
        derive_pickup_claim_ref(mkt, occ, &snapshot.merchant_pubkey, comm).ok()
    });
    let active_ready_id = active_future_market_ready_event_id(&snapshot);

    // 1. If there is a distinct Event Market organizer AND we have a `claim_ref`, send the
    //    Open Markets v2 Merchant↔Organizer machine rumor (ZERO `orderId`/buyer leakage!).
    let mut primary_rumor_id: Option<String> = None;
    if let (Some(org_pk), Some(claim_ref)) = (&organizer_pk, &effective_claim_ref) {
        let ready_id_for_wire = match handoff_kind {
            FutureMarketHandoffKind::FutureMarketReady => None,
            FutureMarketHandoffKind::FutureMarketRevoked
            | FutureMarketHandoffKind::FutureMarketHandedOut => {
                let Some(rid) = active_ready_id.clone() else {
                    return Err(
                        "Mark order ready for organizer handoff before revoking or handing out"
                            .to_string(),
                    );
                };
                Some(rid)
            }
        };
        let handoff = FutureMarketHandoffRumor {
            kind: handoff_kind,
            claim_ref: claim_ref.clone(),
            ready_event_id: ready_id_for_wire,
            market_coordinate: snapshot.event_market_coord.clone(),
            occurrence_coordinate: snapshot.event_occurrence_coord.clone(),
            note: note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        };
        let (rid, rumor) = send_future_market_handoff_rumor(org_pk, &handoff).await?;
        persist_local_order_rumor(
            &order_key,
            &snapshot.order_id,
            &snapshot.buyer_pubkey,
            &snapshot.merchant_pubkey,
            &rumor,
        )
        .await;
        primary_rumor_id = Some(rid);
    }

    // 2. Notify buyer via standard Kind-16 Type-3 status update (never emitting non-standard
    //    `type="5"` or leaking organizer handoff machine rumors to buyer!).
    let (buyer_status, buyer_note) = match handoff_kind {
        FutureMarketHandoffKind::FutureMarketReady => (
            "processing",
            note.unwrap_or("Order ready for Event Market pickup"),
        ),
        FutureMarketHandoffKind::FutureMarketRevoked => (
            snapshot.status.as_str(),
            note.unwrap_or("Event Market pickup handoff rescheduled"),
        ),
        FutureMarketHandoffKind::FutureMarketHandedOut => (
            "completed",
            note.unwrap_or("Order handed out at Event Market"),
        ),
    };
    let buyer_msg =
        OrderMessageContent::new_status(&snapshot.order_id, buyer_status, Some(buyer_note));
    let (buyer_rumor_id, buyer_rumor) =
        send_order_message_internal(&snapshot.buyer_pubkey, buyer_msg, Vec::new()).await?;
    persist_local_order_rumor(
        &order_key,
        &snapshot.order_id,
        &snapshot.buyer_pubkey,
        &snapshot.merchant_pubkey,
        &buyer_rumor,
    )
    .await;

    let timeline_event_id = primary_rumor_id.unwrap_or(buyer_rumor_id);
    let updated = {
        let mut orders = SELLER_ORDERS.write();
        let order = find_order_mut_by_key_or_id(&mut orders, &order_key)
            .ok_or("Order not found")?;
        if order.pickup_claim_ref.is_none() {
            order.pickup_claim_ref = effective_claim_ref;
        }
        if handoff_kind == FutureMarketHandoffKind::FutureMarketHandedOut {
            order.status = OrderStatus::Completed;
            order.shipping_status = Some(ShippingStatus::Delivered);
            order.delivered_at = Some(now);
        }
        order.updated_at = now;
        push_timeline_entry(
            order,
            OrderTimelineEntry {
                event_id: timeline_event_id,
                timestamp: now,
                actor_pubkey: my_pk,
                kind: match handoff_kind {
                    FutureMarketHandoffKind::FutureMarketReady => {
                        OrderMessageKind::FutureMarketReady
                    }
                    FutureMarketHandoffKind::FutureMarketRevoked => {
                        OrderMessageKind::FutureMarketRevoked
                    }
                    FutureMarketHandoffKind::FutureMarketHandedOut => {
                        OrderMessageKind::FutureMarketHandedOut
                    }
                },
                status: (handoff_kind == FutureMarketHandoffKind::FutureMarketHandedOut)
                    .then(|| "completed".to_string()),
                summary: note.unwrap_or(handoff_kind.as_str()).to_string(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        order.clone()
    };
    let _ = update_persisted_order(&updated).await;
    Ok(())
}

/// Verify the buyer's scanned/typed pickup claim QR preimage against the order's
/// commitment / Event Market `claimRef` BEFORE marking the order handed out (`P1-164`).
pub async fn verify_and_hand_out_event_order(
    order_id: &str,
    scanned_or_entered_qr: &str,
    note: Option<&str>,
) -> Result<()> {
    let snapshot = find_order_by_key_or_id(&SELLER_ORDERS.peek(), order_id)
        .cloned()
        .ok_or("Order not found")?;
    if snapshot.pickup_receipt_commitment.is_some() || snapshot.pickup_claim_ref.is_some() {
        let _ = verify_order_pickup_claim(&snapshot, scanned_or_entered_qr)?;
    }
    send_event_handoff_update(&order_composite_key(&snapshot), "future_market_handed_out", note)
        .await
}

#[cfg(test)]
mod order_action_tests {
    use super::*;
    use crate::utils::nip99::{ProductFormat, ProductPrice, ProductType, ProductVisibility};
    use nostrblue_protocol::nip99_commerce::encode_pickup_claim_qr_payload;

    fn sample_cart_item(
        merchant_pk: &str,
        d_tag: &str,
        fulfillment_mode: Option<&str>,
        event_market_coord: Option<&str>,
        event_occurrence_coord: Option<&str>,
    ) -> CartItem {
        CartItem {
            product: Product {
                d_tag: d_tag.into(),
                event_id: "11".repeat(32),
                pubkey: merchant_pk.into(),
                naddr: format!("naddr1{d_tag}"),
                coordinate: format!("30402:{merchant_pk}:{d_tag}"),
                created_at: 100,
                published_at: None,
                title: d_tag.into(),
                price: ProductPrice::new(10_000.0, "sats"),
                description: None,
                summary: None,
                product_type: ProductType::Simple,
                format: ProductFormat::Physical,
                visibility: ProductVisibility::OnSale,
                stock: Some(5),
                images: Vec::new(),
                specs: Vec::new(),
                categories: Vec::new(),
                shipping_options: Vec::new(),
                shipping_option_refs: Vec::new(),
                shipping_adjustments: None,
                shipping_adjustments_malformed: false,
                price_evidence_malformed: false,
                collections: Vec::new(),
                parent_product: None,
                location: None,
                geohash: None,
                weight: None,
                dimensions: None,
                condition: None,
                download_url: None,
                license_key: None,
                content_hash: None,
                file_size: None,
                file_type: None,
                status: None,
                content_warning: None,
            },
            quantity: 1,
            selected_shipping: None,
            event_market_coord: event_market_coord.map(str::to_string),
            event_occurrence_coord: event_occurrence_coord.map(str::to_string),
            fulfillment_mode: fulfillment_mode.map(str::to_string),
        }
    }

    #[test]
    fn find_merchant_pickup_item_locates_non_first_pickup_item() {
        let merch = "22".repeat(32);
        let org = "33".repeat(32);
        let mkt = format!("30409:{org}:farmers-market");
        let occ = format!("31923:{org}:farmers-market-sat");

        let shipping_item = sample_cart_item(&merch, "first-shipped", Some("shipping"), None, None);
        let pickup_item =
            sample_cart_item(&merch, "second-pickup", Some("pickup"), Some(&mkt), Some(&occ));
        let cart = vec![shipping_item, pickup_item];

        let found = find_merchant_pickup_item(&cart, &merch, None).expect("finds 2nd item");
        assert_eq!(found.product.d_tag, "second-pickup");
        assert_eq!(found.event_market_coord.as_deref(), Some(mkt.as_str()));
        assert_eq!(found.event_occurrence_coord.as_deref(), Some(occ.as_str()));
    }

    #[test]
    fn pickup_claim_secret_qr_verifies_and_rejects_commitment_replay() {
        let merch = "22".repeat(32);
        let org = "33".repeat(32);
        let mkt = format!("30409:{org}:farmers-market");
        let occ = format!("31923:{org}:farmers-market-sat");
        let pickup_item =
            sample_cart_item(&merch, "bread", Some("pickup"), Some(&mkt), Some(&occ));

        let generated = generate_pickup_claim_info(Some(&pickup_item), None, &merch);
        let secret = generated.claim_secret.as_deref().expect("claim_secret generated");
        let commitment = generated.commitment.as_deref().expect("commitment derived");
        let claim_ref = generated.claim_ref.as_deref().expect("claim_ref derived");
        assert_ne!(secret, commitment);
        assert_ne!(secret, claim_ref);

        let seller_order = ShopOrder {
            order_id: "ord-qr-1".into(),
            buyer_pubkey: "44".repeat(32),
            merchant_pubkey: merch,
            event_market_coord: Some(mkt),
            event_occurrence_coord: Some(occ),
            fulfillment_mode: Some("pickup".into()),
            pickup_claim_ref: Some(claim_ref.to_string()),
            pickup_receipt_commitment: Some(commitment.to_string()),
            pickup_claim_code: generated.display_code,
            // Seller NEVER has `pickup_claim_secret`!
            pickup_claim_secret: None,
            ..Default::default()
        };

        // Buyer QR encodes `claim_secret` (NEVER commitment hash!)
        let qr = encode_pickup_claim_qr_payload(secret, Some(claim_ref)).unwrap();
        assert!(verify_order_pickup_claim(&seller_order, &qr).is_ok());

        // Presenting the transmitted commitment hash instead of the secret MUST fail!
        assert!(verify_order_pickup_claim(&seller_order, commitment).is_err());
        assert!(verify_order_pickup_claim(&seller_order, claim_ref).is_err());
    }

    #[test]
    fn scruple_ecash_collision_scan_ignores_unverified_spoofed_orders() {
        let merch = "22".repeat(32);
        let real_buyer = "44".repeat(32);
        let attacker = "99".repeat(32);

        let real_order = ShopOrder {
            order_id: "ord-real".into(),
            buyer_pubkey: real_buyer.clone(),
            merchant_pubkey: merch.clone(),
            currency: Some("grains".into()),
            amount_grains: Some(500),
            payment_proof: Some("scashA_real_buyer_token".into()),
            payment_verified_at: None,
            ..Default::default()
        };
        // Attacker submits an unverified spoofed order quoting the exact same token.
        let spoofed_unverified = ShopOrder {
            order_id: "ord-spoof".into(),
            buyer_pubkey: attacker,
            merchant_pubkey: merch.clone(),
            currency: Some("grains".into()),
            amount_grains: Some(500),
            payment_proof: Some("scashA_real_buyer_token".into()),
            payment_verified_at: None,
            ..Default::default()
        };
        // A genuinely verified previous order MUST still be included to prevent replay.
        let verified_prior = ShopOrder {
            order_id: "ord-verified".into(),
            buyer_pubkey: "55".repeat(32),
            merchant_pubkey: merch,
            currency: Some("grains".into()),
            amount_grains: Some(500),
            payment_proof: Some("scashA_already_claimed_token".into()),
            payment_verified_at: Some(1_700_000_000),
            ..Default::default()
        };

        let real_key = order_composite_key(&real_order);
        let orders = [real_order, spoofed_unverified, verified_prior];
        let excluded = collect_verified_scruple_ecash_proofs(&orders, &real_key);
        assert_eq!(excluded, vec!["scashA_already_claimed_token"]);
    }

    #[test]
    fn derive_merchant_order_id_is_deterministic_collision_free_and_idempotent() {
        let pk_a = "1111111122222222333333334444444455555555666666667777777788888888";
        let pk_b = "aaaaaaaabbbbbbbbccccccccddddddddeeeeeeeeffffffff0000000011111111";

        // Single merchant preserves exact override
        assert_eq!(
            derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_a, 1, None),
            "ord-claim"
        );

        // Multi-merchant disambiguates even if both receive the same base override
        let id_a = derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_a, 2, None);
        let id_b = derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_b, 2, None);
        assert_ne!(id_a, id_b);
        assert!(id_a.starts_with("ord-claim-"));
        assert!(id_b.starts_with("ord-claim-"));

        // Passing an already-disambiguated override is idempotent (no double suffix!)
        assert_eq!(
            derive_merchant_order_id(Some(&id_a), "ord-rand", pk_a, 2, None),
            id_a
        );

        // Multi-merchant + multi-asset disambiguates by BOTH merchant pubkey AND asset
        let id_a_btc = derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_a, 2, Some("btc"));
        let id_b_btc = derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_b, 2, Some("btc"));
        let id_a_bch = derive_merchant_order_id(Some("ord-claim"), "ord-rand", pk_a, 2, Some("bch"));
        assert_ne!(id_a_btc, id_b_btc);
        assert_ne!(id_a_btc, id_a_bch);
        assert_eq!(
            derive_merchant_order_id(Some(&id_a_btc), "ord-rand", pk_a, 2, Some("btc")),
            id_a_btc
        );
    }

    #[test]
    fn pay_later_fiat_to_bch_preserves_bch_asset_and_never_overcharges_btc_sats() {
        use crate::services::payments::asset::PaymentAsset;

        let merch = "22".repeat(32);
        let mut usd_item = sample_cart_item(&merch, "hoodie", Some("shipping"), None, None);
        usd_item.product.price = ProductPrice::new(100.0, "USD");

        // Buyer chose "Pay Fiat in BCH" -> total_minor = 25,000,000 BCH sats (~0.25 BCH @ $400)
        let mut meta_map = HashMap::new();
        meta_map.insert(
            (merch.clone(), PaymentAsset::BchSats),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::BchSats),
                total_minor: Some(25_000_000),
                ..Default::default()
            },
        );

        let groups = resolve_pay_later_groups(&[usd_item], &meta_map)
            .expect("fiat->BCH pay-later grouping succeeds");
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(g.asset, PaymentAsset::BchSats);
        assert_eq!(g.currency, "bch-sat");
        // CRITICAL (`P0-18`): BCH sats MUST NEVER be stamped into BTC `amount_sats`!
        assert_eq!(g.amount_sats, 0);
        assert_eq!(g.amount_bch_sats, Some(25_000_000));
        assert_eq!(g.amount_grains, None);
    }

    #[test]
    fn pay_later_mixed_asset_same_merchant_never_collides_and_rejects_bad_override() {
        use crate::services::payments::asset::PaymentAsset;

        let merch = "33".repeat(32);
        let mut btc_item = sample_cart_item(&merch, "sticker", None, None, None);
        btc_item.product.price = ProductPrice::new(5_000.0, "sats");
        let mut bch_item = sample_cart_item(&merch, "tea", None, None, None);
        bch_item.product.price = ProductPrice::new(0.05, "BCH");
        let mut xsl_item = sample_cart_item(&merch, "art", None, None, None);
        xsl_item.product.price = ProductPrice::new(1.5, "XSL");

        let mut meta_map = HashMap::new();
        meta_map.insert(
            (merch.clone(), PaymentAsset::BtcSats),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::BtcSats),
                total_minor: Some(6_500),
                ..Default::default()
            },
        );
        meta_map.insert(
            (merch.clone(), PaymentAsset::BchSats),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::BchSats),
                total_minor: Some(5_500_000),
                ..Default::default()
            },
        );
        meta_map.insert(
            (merch.clone(), PaymentAsset::ScrupleGrains),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::ScrupleGrains),
                total_minor: Some(150_000_000),
                ..Default::default()
            },
        );

        let groups = resolve_pay_later_groups(&[btc_item, bch_item, xsl_item.clone()], &meta_map)
            .expect("mixed-asset same-merchant resolves cleanly");
        assert_eq!(groups.len(), 3);
        let btc_g = groups.iter().find(|g| g.asset == PaymentAsset::BtcSats).unwrap();
        let bch_g = groups.iter().find(|g| g.asset == PaymentAsset::BchSats).unwrap();
        let xsl_g = groups
            .iter()
            .find(|g| g.asset == PaymentAsset::ScrupleGrains)
            .unwrap();
        assert_eq!(btc_g.amount_sats, 6_500);
        assert_eq!(btc_g.amount_bch_sats, None);
        assert_eq!(bch_g.amount_sats, 0);
        assert_eq!(bch_g.amount_bch_sats, Some(5_500_000));
        assert_eq!(xsl_g.amount_sats, 0);
        assert_eq!(xsl_g.amount_grains, Some(150_000_000));

        // Conflicting settlement_asset override on native XSL item MUST fail closed
        let mut bad_override = HashMap::new();
        bad_override.insert(
            (merch.clone(), PaymentAsset::BchSats),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::BchSats),
                total_minor: Some(123_456),
                ..Default::default()
            },
        );
        assert!(resolve_pay_later_groups(&[xsl_item], &bad_override).is_err());

        // Map-key vs `meta.settlement_asset` mismatch MUST fail closed
        let mut bad_key = HashMap::new();
        bad_key.insert(
            (merch, PaymentAsset::BtcSats),
            MerchantCheckoutMeta {
                settlement_asset: Some(PaymentAsset::BchSats),
                total_minor: Some(123_456),
                ..Default::default()
            },
        );
        assert!(resolve_pay_later_groups(&[sample_cart_item(&"33".repeat(32), "a", None, None, None)], &bad_key).is_err());
    }

    #[test]
    fn digital_delivery_validation_enforces_public_https_and_unpaid_pending_gate() {
        // Unpaid Pending fails closed by default (`allow_unpaid == false`)
        assert!(validate_digital_delivery_input(
            OrderStatus::Pending,
            None,
            false,
            Some("https://downloads.example.com/file.zip"),
            None,
        )
        .is_err());

        // Explicit merchant confirmation permits Pending delivery with public https:// URL
        let (dl, lic) = validate_digital_delivery_input(
            OrderStatus::Pending,
            None,
            true,
            Some("https://downloads.example.com/file.zip"),
            Some("KEY-123"),
        )
        .expect("explicit unpaid override succeeds");
        assert_eq!(dl.as_deref(), Some("https://downloads.example.com/file.zip"));
        assert_eq!(lic.as_deref(), Some("KEY-123"));

        // Verified/Confirmed orders deliver without override
        assert!(validate_digital_delivery_input(
            OrderStatus::Confirmed,
            Some(1_700_000_000),
            false,
            Some("https://downloads.example.com/file.zip"),
            None,
        )
        .is_ok());

        // Plaintext http://, loopback, RFC1918, link-local, and Cancelled MUST fail closed
        for bad_url in [
            "http://downloads.example.com/file.zip",
            "https://127.0.0.1/file.zip",
            "https://localhost/file.zip",
            "https://10.0.0.5/file.zip",
            "https://169.254.169.254/latest",
            "https://user:pass@downloads.example.com/file.zip",
        ] {
            assert!(
                validate_digital_delivery_input(
                    OrderStatus::Confirmed,
                    Some(1_700_000_000),
                    false,
                    Some(bad_url),
                    None,
                )
                .is_err(),
                "expected '{bad_url}' to be rejected"
            );
        }
        assert!(validate_digital_delivery_input(
            OrderStatus::Cancelled,
            Some(1_700_000_000),
            true,
            Some("https://downloads.example.com/file.zip"),
            None,
        )
        .is_err());
    }
}
