//! NIP-17 Commerce Order / Payment Receipt wire helpers (`kind 14`, `kind 16`, & `kind 17`),
//! composite order keys, strict two-party participant validation, Open Markets v2
//! Merchant↔Organizer `future_market_*` handoffs, causal `reopens` status resolution,
//! Event Market order evidence builders/verifiers, and seller triage queues.

use crate::event::first_tag_value;
use crate::sort::CompactSortExt;
use nostr::event::{Event, Tag, UnsignedEvent};
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use super::{
    classify_event_market_auth_event, collect_event_deletion_ids_by_target,
    collect_scoped_auth_deletion_ids_by_target, is_valid_hex_64, normalize_coordinate,
    parse_coord_parts, parse_event_market_assignment, parse_event_market_roster,
    reduce_event_market_auth_dag_with_scoped_deletions, EventAssignmentInventory,
    EventAssignmentState, EventAuthReductionState, EventFulfillmentMethod, EventMarketStatus,
    KIND_COMMERCE_CHAT, KIND_COMMERCE_ORDER_MESSAGE, KIND_COMMERCE_PAYMENT_RECEIPT,
    KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT, KIND_EVENT_MARKET_AUTH, KIND_PRODUCT,
    WIRE_TAG_COMMERCE_EXT, WIRE_TAG_OPENMARKETS,
};

/// Maximum distinct signed Nostr events permitted inside an Event Market v2 order's
/// `evidence` tags (`W1-P1-17`).
pub const MAX_EVENT_ORDER_EVIDENCE_EVENTS: usize = 64;

/// Returns true if an unwrapped NIP-17 rumor belongs to the marketplace order
/// / payment receipt protocol (`kind 16` or `kind 17`).
pub fn is_commerce_rumor(rumor: &UnsignedEvent) -> bool {
    matches!(
        rumor.kind.as_u16(),
        KIND_COMMERCE_ORDER_MESSAGE | KIND_COMMERCE_PAYMENT_RECEIPT
    )
}

/// Payment rail entry attached to a Kind-16 Payment Request or Kind-17 Receipt
/// via `["payment", medium, reference, proof?]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercePaymentTag {
    pub medium: String,
    pub reference: String,
    pub proof: Option<String>,
}

/// Extract all `["payment", medium, reference, proof?]` tags from a rumor.
pub fn parse_commerce_payment_tags(rumor: &UnsignedEvent) -> Vec<CommercePaymentTag> {
    rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "payment")
        .filter_map(|t| {
            let slice = t.as_slice();
            let medium = slice.get(1)?.trim().to_ascii_lowercase();
            let reference = slice.get(2)?.trim().to_string();
            if medium.is_empty() || reference.is_empty() {
                return None;
            }
            let proof = slice
                .get(3)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Some(CommercePaymentTag {
                medium,
                reference,
                proof,
            })
        })
        .collect()
}

/// Returns `true` if `id` is a real 64-character hex Nostr event/rumor ID
/// (rejecting synthetic local IDs such as `"status:..."`, `"cancel:..."`, etc.).
pub fn is_valid_nostr_event_id_hex(id: &str) -> bool {
    is_valid_hex_64(id)
}

/// Canonical composite identity for a marketplace order:
/// `(order_id, lowercase_buyer_pubkey, lowercase_merchant_pubkey)`.
///
/// Prevents cross-buyer or cross-merchant collisions when distinct counterparties
/// reuse the same `order_id` string.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CompositeOrderKey {
    pub order_id: String,
    pub buyer_pubkey: String,
    pub merchant_pubkey: String,
}

impl CompositeOrderKey {
    /// Construct a validated composite key with normalized lowercase 64-hex pubkeys
    /// and strict non-self participant check (`buyer_pubkey != merchant_pubkey`).
    pub fn new(
        order_id: &str,
        buyer_pubkey: &str,
        merchant_pubkey: &str,
    ) -> Result<Self, String> {
        let oid = order_id.trim();
        if oid.is_empty() {
            return Err("Order ID cannot be empty".to_string());
        }
        let buyer = buyer_pubkey.trim().to_ascii_lowercase();
        let merchant = merchant_pubkey.trim().to_ascii_lowercase();
        if !is_valid_hex_64(&buyer) {
            return Err("Invalid buyer pubkey hex".to_string());
        }
        if !is_valid_hex_64(&merchant) {
            return Err("Invalid merchant pubkey hex".to_string());
        }
        if buyer == merchant {
            return Err("Buyer and merchant pubkeys must be distinct".to_string());
        }
        Ok(Self {
            order_id: oid.to_string(),
            buyer_pubkey: buyer,
            merchant_pubkey: merchant,
        })
    }

    /// Canonical stable string key (`"{order_id}:{buyer_pubkey}:{merchant_pubkey}"`).
    pub fn canonical_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.order_id, self.buyer_pubkey, self.merchant_pubkey
        )
    }

    /// Returns `true` if `(order_id, buyer_pubkey, merchant_pubkey)` matches this composite key.
    pub fn matches(&self, order_id: &str, buyer_pubkey: &str, merchant_pubkey: &str) -> bool {
        self.order_id == order_id.trim()
            && self.buyer_pubkey.eq_ignore_ascii_case(buyer_pubkey.trim())
            && self
                .merchant_pubkey
                .eq_ignore_ascii_case(merchant_pubkey.trim())
    }
}

/// Convenience constructor for [`CompositeOrderKey`].
pub fn composite_order_key(
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> Result<CompositeOrderKey, String> {
    CompositeOrderKey::new(order_id, buyer_pubkey, merchant_pubkey)
}

/// Validated two-party NIP-17 commerce rumor participants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedCommerceParticipants {
    pub sender_pubkey: String,
    pub recipient_pubkey: String,
    pub counterparty_pubkey: String,
    pub is_self_copy: bool,
}

/// Strictly validate NIP-17 two-party commerce rumor participants:
/// - Rumor MUST carry **exactly one** `p` tag containing a valid 64-hex pubkey.
/// - `sender_pubkey != recipient_pubkey` (non-self participant check).
/// - `our_pubkey_hex` MUST match either `sender_pubkey` (self-copy) or `recipient_pubkey` (incoming).
pub fn validate_commerce_participants(
    rumor: &UnsignedEvent,
    our_pubkey_hex: &str,
) -> Result<ValidatedCommerceParticipants, String> {
    let our_pk = our_pubkey_hex.trim().to_ascii_lowercase();
    if !is_valid_hex_64(&our_pk) {
        return Err("Invalid local pubkey hex".to_string());
    }
    let sender = rumor.pubkey.to_hex().to_ascii_lowercase();
    let p_tags: Vec<String> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .map(|t| {
            t.as_slice()
                .get(1)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default()
        })
        .collect();
    if p_tags.len() != 1 {
        return Err(format!(
            "Commerce rumor must have exactly 1 'p' tag, found {}",
            p_tags.len()
        ));
    }
    let recipient = p_tags.into_iter().next().unwrap();
    if !is_valid_hex_64(&recipient) {
        return Err("Commerce rumor 'p' tag is not a valid 64-hex pubkey".to_string());
    }
    if sender == recipient {
        return Err("Commerce rumor sender and recipient must be distinct".to_string());
    }
    if sender == our_pk {
        Ok(ValidatedCommerceParticipants {
            sender_pubkey: sender,
            recipient_pubkey: recipient.clone(),
            counterparty_pubkey: recipient,
            is_self_copy: true,
        })
    } else if recipient == our_pk {
        Ok(ValidatedCommerceParticipants {
            sender_pubkey: sender.clone(),
            recipient_pubkey: recipient,
            counterparty_pubkey: sender,
            is_self_copy: false,
        })
    } else {
        Err("Local pubkey is neither sender nor recipient of commerce rumor".to_string())
    }
}

/// Extract the counterparty pubkey from a validated two-party commerce rumor,
/// handling both incoming rumors (`sender != us`) AND cross-device self-copies
/// (`sender == us`, single counterparty in `p` tag) while rejecting multi-`p`
/// or self-addressed rumors.
pub fn resolve_commerce_counterparty(
    rumor: &UnsignedEvent,
    our_pubkey_hex: &str,
) -> Option<String> {
    validate_commerce_participants(rumor, our_pubkey_hex)
        .ok()
        .map(|p| p.counterparty_pubkey)
}

/// Immutable fulfillment flow derived from an order's initial snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OrderFlowKind {
    Digital,
    Shipping,
    EventPickup,
    #[default]
    Unknown,
}

/// Kind-16 / Kind-17 message subtype inside an encrypted order conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderMessageKind {
    /// `kind 16`, `type = "1"` — Initial order creation.
    Order,
    /// `kind 16`, `type = "2"` — Merchant payment request / invoice.
    PaymentRequest,
    /// `kind 16`, `type = "3"` — Status update (or causal reopen).
    StatusUpdate,
    /// `kind 16`, `type = "4"` — Shipping / tracking / digital delivery update.
    ShippingUpdate,
    /// Order chat message (`kind 14` with `["subject", order_id]` or `kind 16` `["type","message"]`).
    Message,
    /// `kind 17` — Buyer or merchant payment receipt / proof.
    PaymentReceipt,
    /// Event market Merchant↔Organizer handoff: ready for pickup at future market.
    FutureMarketReady,
    /// Event market Merchant↔Organizer handoff revoked / rescheduled.
    FutureMarketRevoked,
    /// Event market Organizer→Merchant item handed out in person.
    FutureMarketHandedOut,
    Unknown,
}

impl OrderMessageKind {
    pub fn from_rumor(rumor: &UnsignedEvent) -> Self {
        let kind_u16 = rumor.kind.as_u16();
        if kind_u16 == KIND_COMMERCE_PAYMENT_RECEIPT {
            return Self::PaymentReceipt;
        }
        if kind_u16 == KIND_COMMERCE_CHAT {
            let has_order_subject = first_tag_value(&rumor.tags, "subject")
                .or_else(|| first_tag_value(&rumor.tags, "order"))
                .is_some_and(|s| !s.trim().is_empty());
            return if has_order_subject {
                Self::Message
            } else {
                Self::Unknown
            };
        }
        if kind_u16 != KIND_COMMERCE_ORDER_MESSAGE {
            return Self::Unknown;
        }
        match first_tag_value(&rumor.tags, "type")
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("future_market_ready") => Self::FutureMarketReady,
            Some("future_market_revoked") => Self::FutureMarketRevoked,
            Some("future_market_handed_out") => Self::FutureMarketHandedOut,
            Some("1") | Some("order") => Self::Order,
            Some("2") | Some("payment_request") => Self::PaymentRequest,
            Some("3") | Some("status_update") => Self::StatusUpdate,
            Some("4") | Some("shipping_update") => Self::ShippingUpdate,
            // Legacy read compatibility for `"5"` without ever emitting `"5"`.
            Some("message") | Some("chat") | Some("5") => Self::Message,
            _ => Self::Unknown,
        }
    }
}

/// Decoded structured commerce extension tag (`[WIRE_TAG_COMMERCE_EXT, "1", type, json]`),
/// strictly reserved for Kind-16 numeric message types `1`..`4`.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommerceExtension {
    pub message_type_num: u8,
    pub extension_type: String,
    pub payload: serde_json::Value,
}

fn extension_subtype_matches_numeric_type(type_num: u8, subtype: &str) -> bool {
    match type_num {
        1 => matches!(subtype, "1" | "order" | "order_creation"),
        2 => matches!(subtype, "2" | "payment" | "payment_request"),
        3 => matches!(subtype, "3" | "status" | "status_update"),
        4 => matches!(subtype, "4" | "shipping" | "shipping_update"),
        _ => false,
    }
}

/// Parse and consistency-check an optional structured commerce extension tag on a rumor.
///
/// Enforces:
/// - Strictly reserved for `kind 16` numeric `["type", "1"|"2"|"3"|"4"]` rumors
///   (rejects `type="5"`, `"message"`, `"future_market_*"`, and `kind 14`/`17`).
/// - Tag shape must be exactly 4 elements `[WIRE_TAG_COMMERCE_EXT, "1", subtype, json]`.
/// - Extension subtype and optional JSON `type`/`message_type` must agree with the
///   numeric `type` tag.
/// - Tag-vs-JSON consistency on `order`/`orderId`, `status`, `reopens`, and `amount`.
pub fn parse_commerce_extension_tag(
    rumor: &UnsignedEvent,
) -> Result<Option<ParsedCommerceExtension>, String> {
    let ext_tags: Vec<&Tag> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == WIRE_TAG_COMMERCE_EXT)
        .collect();
    if ext_tags.is_empty() {
        return Ok(None);
    }
    if ext_tags.len() > 1 {
        return Err("Duplicate commerce extension tags are not allowed".to_string());
    }
    if rumor.kind.as_u16() != KIND_COMMERCE_ORDER_MESSAGE {
        return Err(format!(
            "Commerce extension tag is only valid on kind {KIND_COMMERCE_ORDER_MESSAGE}"
        ));
    }
    let raw_type = first_tag_value(&rumor.tags, "type")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let message_type_num = match raw_type.as_str() {
        "1" => 1u8,
        "2" => 2u8,
        "3" => 3u8,
        "4" => 4u8,
        _ => {
            return Err(format!(
                "Commerce extension tag is strictly reserved for numeric types 1..4 (got '{raw_type}')"
            ));
        }
    };

    let slice = ext_tags[0].as_slice();
    if slice.len() != 4 {
        return Err(format!(
            "Expected 4 elements in commerce extension tag, found {}",
            slice.len()
        ));
    }
    let version = slice.get(1).map(|s| s.trim()).unwrap_or_default();
    if version != "1" {
        return Err(format!("Unsupported commerce extension version '{version}'"));
    }
    let extension_type = slice
        .get(2)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or("Missing commerce extension subtype")?;
    if !extension_subtype_matches_numeric_type(message_type_num, &extension_type) {
        return Err(format!(
            "Commerce extension subtype '{extension_type}' conflicts with numeric type '{message_type_num}'"
        ));
    }
    let raw_json = slice
        .get(3)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("Missing commerce extension JSON payload")?;
    let payload: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("Invalid commerce extension JSON: {e}"))?;
    let obj = payload
        .as_object()
        .ok_or("Commerce extension JSON payload must be an object")?;

    // Consistency check 1: JSON `type`/`message_type` vs numeric `type` tag
    if let Some(json_type) = obj
        .get("type")
        .or_else(|| obj.get("message_type"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        && !extension_subtype_matches_numeric_type(message_type_num, &json_type)
    {
        return Err(format!(
            "Commerce extension JSON type '{json_type}' conflicts with tag type '{message_type_num}'"
        ));
    }

    // Consistency check 2: `order` tag vs JSON `orderId`/`order_id`
    if let (Some(tag_order), Some(json_order)) = (
        first_tag_value(&rumor.tags, "order"),
        obj.get("orderId")
            .or_else(|| obj.get("order_id"))
            .and_then(|v| v.as_str()),
    ) && tag_order.trim() != json_order.trim()
    {
        return Err(format!(
            "Commerce extension orderId mismatch ('{json_order}' != '{tag_order}')"
        ));
    }

    // Consistency check 3: `status` tag vs JSON `status`
    if let (Some(tag_status), Some(json_status)) = (
        first_tag_value(&rumor.tags, "status"),
        obj.get("status").and_then(|v| v.as_str()),
    ) && !tag_status.trim().eq_ignore_ascii_case(json_status.trim())
    {
        return Err(format!(
            "Commerce extension status mismatch ('{json_status}' != '{tag_status}')"
        ));
    }

    // Consistency check 4: `reopens` tag vs JSON `reopens`/`reopensEventId`
    if let (Some(tag_reopens), Some(json_reopens)) = (
        first_tag_value(&rumor.tags, "reopens"),
        obj.get("reopens")
            .or_else(|| obj.get("reopensEventId"))
            .and_then(|v| v.as_str()),
    ) && !tag_reopens.trim().eq_ignore_ascii_case(json_reopens.trim())
    {
        return Err(format!(
            "Commerce extension reopens mismatch ('{json_reopens}' != '{tag_reopens}')"
        ));
    }

    // Consistency check 5: `amount` tag vs JSON `amountSats`/`amount_sats`/`amount`
    if let Some(tag_amt) = first_tag_value(&rumor.tags, "amount")
        .and_then(|s| s.trim().parse::<u64>().ok())
        && let Some(json_amt) = obj
            .get("amountSats")
            .or_else(|| obj.get("amount_sats"))
            .or_else(|| obj.get("amount"))
            .and_then(|v| v.as_u64())
        && tag_amt != json_amt
    {
        return Err(format!(
            "Commerce extension amount mismatch ({json_amt} != {tag_amt})"
        ));
    }

    Ok(Some(ParsedCommerceExtension {
        message_type_num,
        extension_type,
        payload,
    }))
}

/// Open Markets v2 Merchant↔Organizer handoff rumor subtype (`kind 16`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FutureMarketHandoffKind {
    FutureMarketReady,
    FutureMarketRevoked,
    FutureMarketHandedOut,
}

impl FutureMarketHandoffKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FutureMarketReady => "future_market_ready",
            Self::FutureMarketRevoked => "future_market_revoked",
            Self::FutureMarketHandedOut => "future_market_handed_out",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "future_market_ready" => Some(Self::FutureMarketReady),
            "future_market_revoked" => Some(Self::FutureMarketRevoked),
            "future_market_handed_out" => Some(Self::FutureMarketHandedOut),
            _ => None,
        }
    }
}

/// Parsed Open Markets v2 Merchant↔Organizer `future_market_*` machine rumor (`kind 16`).
///
/// Privacy invariant: MUST NOT carry `WIRE_TAG_COMMERCE_EXT`, `["order", ...]`,
/// `orderId`, or buyer pubkey fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FutureMarketHandoffRumor {
    pub kind: FutureMarketHandoffKind,
    pub claim_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_coordinate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence_coordinate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Parse and validate an Open Markets v2 Merchant↔Organizer `future_market_*`
/// Kind-16 machine rumor (`["type","future_market_*"]`, `["claim", claim_ref]`,
/// `["e", ready_receipt_id]`, v2 JSON without `WIRE_TAG_COMMERCE_EXT` or
/// buyer/`orderId` leakage).
pub fn parse_future_market_handoff_rumor(
    rumor: &UnsignedEvent,
) -> Result<Option<FutureMarketHandoffRumor>, String> {
    if rumor.kind.as_u16() != KIND_COMMERCE_ORDER_MESSAGE {
        return Ok(None);
    }
    let Some(raw_type) = first_tag_value(&rumor.tags, "type") else {
        return Ok(None);
    };
    let Some(kind) = FutureMarketHandoffKind::from_wire(&raw_type) else {
        return Ok(None);
    };
    if rumor.tags.iter().any(|t| t.kind() == WIRE_TAG_COMMERCE_EXT) {
        return Err(
            "future_market_* rumors must not carry the commerce extension tag".to_string(),
        );
    }
    if rumor.tags.iter().any(|t| t.kind() == "order") {
        return Err("future_market_* rumors must not leak an 'order' tag".to_string());
    }
    let claim_ref = first_tag_value(&rumor.tags, "claim")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("Missing required 'claim' tag on future_market_* rumor")?;

    let ready_event_id = match first_tag_value(&rumor.tags, "e")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        Some(eid) => {
            if !is_valid_hex_64(&eid) {
                return Err(format!("Malformed 'e' ready receipt event ID '{eid}'"));
            }
            Some(eid)
        }
        None => None,
    };
    if matches!(
        kind,
        FutureMarketHandoffKind::FutureMarketRevoked
            | FutureMarketHandoffKind::FutureMarketHandedOut
    ) && ready_event_id.is_none()
    {
        return Err(format!(
            "{} rumor requires an 'e' tag referencing the ready receipt event ID",
            kind.as_str()
        ));
    }

    let mut market_coordinate = first_tag_value(&rumor.tags, "event_market")
        .and_then(|c| normalize_coordinate(&c));
    let mut occurrence_coordinate = first_tag_value(&rumor.tags, "event_occurrence")
        .and_then(|c| normalize_coordinate(&c));
    let mut note: Option<String> = None;

    let trimmed_content = rumor.content.trim();
    if !trimmed_content.is_empty() {
        let val: serde_json::Value = serde_json::from_str(trimmed_content)
            .map_err(|e| format!("Invalid future_market_* JSON content: {e}"))?;
        let obj = val
            .as_object()
            .ok_or("future_market_* content must be a JSON object")?;
        for forbidden in ["orderId", "order_id", "buyerPubkey", "buyer_pubkey", "buyer"] {
            if obj.contains_key(forbidden) {
                return Err(format!(
                    "future_market_* JSON must not leak '{forbidden}' to the organizer"
                ));
            }
        }
        if let Some(json_type) = obj.get("type").and_then(|v| v.as_str())
            && !json_type.trim().eq_ignore_ascii_case(kind.as_str())
        {
            return Err(format!(
                "future_market_* JSON type '{json_type}' conflicts with tag '{}'",
                kind.as_str()
            ));
        }
        if let Some(json_claim) = obj
            .get("claimRef")
            .or_else(|| obj.get("claim_ref"))
            .and_then(|v| v.as_str())
            && json_claim.trim() != claim_ref
        {
            return Err("future_market_* JSON claimRef conflicts with 'claim' tag".to_string());
        }
        if let Some(json_ready) = obj
            .get("readyEventId")
            .or_else(|| obj.get("ready_event_id"))
            .and_then(|v| v.as_str())
            && let Some(ref tag_ready) = ready_event_id
            && !json_ready.trim().eq_ignore_ascii_case(tag_ready)
        {
            return Err(
                "future_market_* JSON readyEventId conflicts with 'e' tag".to_string(),
            );
        }
        if market_coordinate.is_none()
            && let Some(mc) = obj
                .get("marketCoordinate")
                .or_else(|| obj.get("market_coordinate"))
                .and_then(|v| v.as_str())
        {
            market_coordinate = normalize_coordinate(mc);
        }
        if occurrence_coordinate.is_none()
            && let Some(oc) = obj
                .get("occurrenceCoordinate")
                .or_else(|| obj.get("occurrence_coordinate"))
                .and_then(|v| v.as_str())
        {
            occurrence_coordinate = normalize_coordinate(oc);
        }
        note = obj
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }

    Ok(Some(FutureMarketHandoffRumor {
        kind,
        claim_ref,
        ready_event_id,
        market_coordinate,
        occurrence_coordinate,
        note,
    }))
}

/// Build tags and privacy-preserving v2 JSON content for an Open Markets v2
/// Merchant↔Organizer `future_market_*` Kind-16 machine rumor.
pub fn build_future_market_handoff_rumor_parts(
    counterparty_pubkey: &str,
    handoff: &FutureMarketHandoffRumor,
) -> Result<(Vec<Tag>, String), String> {
    let cp = counterparty_pubkey.trim().to_ascii_lowercase();
    let pk = PublicKey::from_hex(&cp).map_err(|e| format!("Invalid counterparty pubkey: {e}"))?;
    let claim_ref = handoff.claim_ref.trim();
    if claim_ref.is_empty() {
        return Err("claim_ref cannot be empty".to_string());
    }
    let ready_id = match handoff
        .ready_event_id
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            if !is_valid_hex_64(&id) {
                return Err(format!("Invalid ready_event_id '{id}'"));
            }
            Some(id)
        }
        None => None,
    };
    if matches!(
        handoff.kind,
        FutureMarketHandoffKind::FutureMarketRevoked
            | FutureMarketHandoffKind::FutureMarketHandedOut
    ) && ready_id.is_none()
    {
        return Err(format!(
            "{} requires a 64-hex ready_event_id",
            handoff.kind.as_str()
        ));
    }

    let mut tags = vec![
        Tag::public_key(pk),
        Tag::custom("type", vec![handoff.kind.as_str().to_string()]),
        Tag::custom("claim", vec![claim_ref.to_string()]),
    ];
    if let Some(ref eid) = ready_id {
        tags.push(Tag::custom("e", vec![eid.clone()]));
    }
    let norm_mkt = handoff
        .market_coordinate
        .as_deref()
        .and_then(normalize_coordinate);
    let norm_occ = handoff
        .occurrence_coordinate
        .as_deref()
        .and_then(normalize_coordinate);
    if let Some(ref mc) = norm_mkt {
        tags.push(Tag::custom("event_market", vec![mc.clone()]));
    }
    if let Some(ref oc) = norm_occ {
        tags.push(Tag::custom("event_occurrence", vec![oc.clone()]));
    }

    let mut json_obj = serde_json::Map::new();
    json_obj.insert("version".into(), serde_json::Value::from(2u8));
    json_obj.insert(
        "type".into(),
        serde_json::Value::String(handoff.kind.as_str().to_string()),
    );
    json_obj.insert(
        "claimRef".into(),
        serde_json::Value::String(claim_ref.to_string()),
    );
    if let Some(eid) = ready_id {
        json_obj.insert("readyEventId".into(), serde_json::Value::String(eid));
    }
    if let Some(mc) = norm_mkt {
        json_obj.insert("marketCoordinate".into(), serde_json::Value::String(mc));
    }
    if let Some(oc) = norm_occ {
        json_obj.insert(
            "occurrenceCoordinate".into(),
            serde_json::Value::String(oc),
        );
    }
    if let Some(n) = handoff
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        json_obj.insert("note".into(), serde_json::Value::String(n.to_string()));
    }
    let content = serde_json::Value::Object(json_obj).to_string();
    Ok((tags, content))
}

/// Extract the `order_id` carried by a standard market-spec `kind 14` order chat
/// rumor (`["subject", "<order_id>"]`).
pub fn parse_kind14_order_chat_subject(rumor: &UnsignedEvent) -> Option<String> {
    if rumor.kind.as_u16() != KIND_COMMERCE_CHAT {
        return None;
    }
    first_tag_value(&rumor.tags, "subject")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Build standard market-spec `kind 14` order communication tags
/// (`["p", counterparty]`, `["subject", order_id]`).
pub fn build_kind14_order_chat_tags(order_id: &str, counterparty_pubkey: &str) -> Vec<Tag> {
    let mut tags = Vec::with_capacity(2);
    if let Ok(pk) = PublicKey::from_hex(counterparty_pubkey.trim()) {
        tags.push(Tag::public_key(pk));
    }
    let oid = order_id.trim();
    if !oid.is_empty() {
        tags.push(Tag::custom("subject", vec![oid.to_string()]));
    }
    tags
}

/// Chronological entry for the Order Detail timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderTimelineEntry {
    pub event_id: String,
    pub timestamp: u64,
    pub actor_pubkey: String,
    pub kind: OrderMessageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopens_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<String>,
}

/// Inline encrypted Type-5 chat message attached to an order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderChatEntry {
    pub event_id: String,
    pub sender_pubkey: String,
    pub timestamp: u64,
    pub body: String,
}

/// 6-bucket Seller Studio order triage queues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SellerOrderQueue {
    #[default]
    All,
    PaidFulfill,
    VerifyPayment,
    UnpaidReview,
    Shipped,
    Closed,
}

impl SellerOrderQueue {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::PaidFulfill => "Paid — Fulfill",
            Self::VerifyPayment => "Payment Reported — Verify",
            Self::UnpaidReview => "Unpaid — Review",
            Self::Shipped => "Shipped",
            Self::Closed => "Closed",
        }
    }

    pub const fn all_queues() -> [Self; 6] {
        [
            Self::All,
            Self::PaidFulfill,
            Self::VerifyPayment,
            Self::UnpaidReview,
            Self::Shipped,
            Self::Closed,
        ]
    }
}

/// Minimal state snapshot used to classify and rank a seller order deterministically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SellerOrderTriageInput {
    pub status: String,
    pub has_buyer_payment_evidence: bool,
    pub is_merchant_paid_confirmed: bool,
    pub refund_requested: bool,
    pub has_tracking_or_shipped: bool,
}

/// Classify a seller order into one of the 5 actionable queues (or `Closed`).
pub fn classify_seller_order_queue(input: &SellerOrderTriageInput) -> SellerOrderQueue {
    let status = input.status.trim().to_ascii_lowercase();
    match status.as_str() {
        "completed" | "delivered" | "cancelled" | "canceled" | "refunded" | "declined" => {
            SellerOrderQueue::Closed
        }
        "shipped" | "in_transit" => SellerOrderQueue::Shipped,
        _ if input.has_tracking_or_shipped => SellerOrderQueue::Shipped,
        "paid" | "processing" | "ready_for_pickup" => SellerOrderQueue::PaidFulfill,
        _ if input.is_merchant_paid_confirmed => SellerOrderQueue::PaidFulfill,
        _ if input.has_buyer_payment_evidence => SellerOrderQueue::VerifyPayment,
        _ => SellerOrderQueue::UnpaidReview,
    }
}

/// Priority rank for sorting Seller Studio triage lists (lower rank = higher urgency):
/// `0: refund_requested` -> `1: paid_fulfill` -> `2: verify_payment` -> `3: new unpaid_review`
/// -> `4: processing/shipped` -> `5: accepted/invoiced` -> `6: closed`.
pub fn seller_order_priority_rank(input: &SellerOrderTriageInput) -> u8 {
    if input.refund_requested {
        return 0;
    }
    let status = input.status.trim().to_ascii_lowercase();
    match classify_seller_order_queue(input) {
        SellerOrderQueue::Closed => 6,
        SellerOrderQueue::PaidFulfill => {
            if status == "processing" {
                4
            } else {
                1
            }
        }
        SellerOrderQueue::VerifyPayment => 2,
        SellerOrderQueue::Shipped => 4,
        SellerOrderQueue::UnpaidReview | SellerOrderQueue::All => {
            if matches!(status.as_str(), "accepted" | "invoiced" | "confirmed") {
                5
            } else {
                3
            }
        }
    }
}

/// Minimal status transition record for causal `reopens` replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusTransitionRecord {
    pub event_id: String,
    pub timestamp: u64,
    pub status: String,
    pub reopens_event_id: Option<String>,
}

/// Active cancellation record tracked during causal status resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveCancellationRecord {
    /// Real 64-hex event/rumor ID of the active cancellation event.
    pub event_id: String,
    /// Last non-cancelled operational status before cancellation.
    pub pre_cancel_status: String,
}

/// Detailed result of causal order status resolution across chronological transitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CausalOrderStatusResolution {
    pub effective_status: String,
    pub pre_cancel_status: Option<String>,
    pub active_cancellation: Option<ActiveCancellationRecord>,
    pub last_reopened_event_id: Option<String>,
}

/// Monotonic progression rank for non-cancelled operational order statuses:
/// `pending/invoiced/accepted` (0) < `confirmed/paid` (1) < `processing/shipped/ready_for_pickup` (2)
/// < `completed/delivered` (3).
pub fn operational_status_rank(status: &str) -> Option<u8> {
    match status.trim().to_ascii_lowercase().as_str() {
        "pending" | "invoiced" | "accepted" => Some(0),
        "confirmed" | "paid" => Some(1),
        "processing" | "shipped" | "ready_for_pickup" => Some(2),
        "completed" | "complete" | "delivered" => Some(3),
        _ => None,
    }
}

/// Verify whether a causal `reopens` transition is valid against `active_cancellation`:
/// - `reopens_event_id` MUST be a real 64-char hex Nostr event/rumor ID (rejects
///   synthetic IDs such as `"status:..."` or `"cancel:..."`).
/// - The order MUST currently be cancelled (`active_cancellation.is_some()`).
/// - `reopens_event_id` MUST strictly equal `active_cancellation.event_id`.
/// - `requested_status` (when provided) MUST NOT be `"cancelled"` / unknown and MUST
///   NOT regress below `active_cancellation.pre_cancel_status`.
///
/// Returns `Ok(effective_restored_status)` (restoring `pre_cancel_status` when
/// `requested_status` is `None`/empty).
pub fn verify_causal_reopen(
    active_cancellation: Option<&ActiveCancellationRecord>,
    reopens_event_id: &str,
    requested_status: Option<&str>,
) -> Result<String, String> {
    let reopen_norm = reopens_event_id.trim().to_ascii_lowercase();
    if !is_valid_nostr_event_id_hex(&reopen_norm) {
        return Err(format!(
            "reopens must be a real 64-char hex event/rumor ID (got '{reopens_event_id}')"
        ));
    }
    let Some(active) = active_cancellation else {
        return Err("Cannot reopen an order that is not currently cancelled".to_string());
    };
    if !is_valid_nostr_event_id_hex(&active.event_id) {
        return Err("Active cancellation lacks a real 64-char hex event/rumor ID".to_string());
    }
    if !active.event_id.eq_ignore_ascii_case(&reopen_norm) {
        return Err(format!(
            "reopens ID '{reopen_norm}' does not match active cancellation '{}'",
            active.event_id
        ));
    }
    let pre_status = active.pre_cancel_status.trim().to_ascii_lowercase();
    let pre_effective = if operational_status_rank(&pre_status).is_some() {
        pre_status
    } else {
        "pending".to_string()
    };
    let pre_rank = operational_status_rank(&pre_effective).unwrap_or(0);

    match requested_status
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        None => Ok(pre_effective),
        Some(req) => {
            if matches!(req.as_str(), "cancelled" | "canceled") {
                return Err("Reopen transition cannot target cancelled status".to_string());
            }
            let Some(req_rank) = operational_status_rank(&req) else {
                return Err(format!("Unsupported reopen target status '{req}'"));
            };
            if req_rank < pre_rank {
                return Err(format!(
                    "Reopen status '{req}' regresses below pre-cancellation status '{pre_effective}'"
                ));
            }
            Ok(req)
        }
    }
}

/// Resolve the effective order status and active cancellation state across
/// chronological transitions, enforcing:
/// - Real 64-hex `reopens` ID matching `active_cancellation.event_id`
/// - Non-regression of operational statuses & sticky terminal `completed`
/// - Restoration of pre-cancellation operational status on valid causal reopen.
pub fn resolve_causal_order_status_detailed(
    transitions: &[StatusTransitionRecord],
) -> Option<CausalOrderStatusResolution> {
    if transitions.is_empty() {
        return None;
    }
    let mut ordered: Vec<&StatusTransitionRecord> = transitions.iter().collect();
    ordered.sort_compact_by(|a, b| (a.timestamp, &a.event_id).cmp(&(b.timestamp, &b.event_id)));

    let mut current: Option<String> = None;
    let mut pre_cancel_status: Option<String> = None;
    let mut active_cancellation: Option<ActiveCancellationRecord> = None;
    let mut last_reopened: Option<String> = None;

    for t in ordered {
        let status_norm = t.status.trim().to_ascii_lowercase();
        if let Some(reopened_id) = t
            .reopens_event_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let req = (!status_norm.is_empty()).then_some(status_norm.as_str());
            if let Ok(restored) = verify_causal_reopen(active_cancellation.as_ref(), reopened_id, req)
            {
                current = Some(restored);
                active_cancellation = None;
                last_reopened = Some(reopened_id.to_ascii_lowercase());
            }
            continue;
        }

        if matches!(status_norm.as_str(), "cancelled" | "canceled") {
            // Sticky terminal invariant: completed orders can never regress to cancelled.
            if current
                .as_deref()
                .and_then(operational_status_rank)
                .is_some_and(|r| r >= 3)
            {
                continue;
            }
            let prev = if let Some(ref existing) = active_cancellation {
                existing.pre_cancel_status.clone()
            } else {
                current.clone().unwrap_or_else(|| "pending".to_string())
            };
            pre_cancel_status = Some(prev.clone());
            active_cancellation = Some(ActiveCancellationRecord {
                event_id: t.event_id.trim().to_ascii_lowercase(),
                pre_cancel_status: prev,
            });
            current = Some("cancelled".to_string());
        } else if let Some(new_rank) = operational_status_rank(&status_norm) {
            // Cannot exit cancelled without a valid causal `reopens` matching active_cancellation.
            if active_cancellation.is_some() {
                continue;
            }
            let cur_rank = current.as_deref().and_then(operational_status_rank);
            if cur_rank.is_none_or(|r| new_rank >= r) {
                current = Some(status_norm);
            }
        }
    }

    current.map(|effective_status| CausalOrderStatusResolution {
        effective_status,
        pre_cancel_status,
        active_cancellation,
        last_reopened_event_id: last_reopened,
    })
}

/// Resolve the effective order status across chronological status transitions,
/// honoring verified causal `["reopens", cancel_event_id]` overrides.
pub fn resolve_causal_order_status(transitions: &[StatusTransitionRecord]) -> Option<String> {
    resolve_causal_order_status_detailed(transitions).map(|r| r.effective_status)
}

/// Build tags for an inline Kind-16 order chat message (`["type", "message"]` — never emits
/// non-standard `["type", "5"]`). For standard NIP-17 Kind-14 order chat, prefer
/// [`build_kind14_order_chat_tags`].
pub fn build_order_chat_tags(
    order_id: &str,
    counterparty_pubkey: &str,
    subject: Option<&str>,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("order", vec![order_id.to_string()]),
        Tag::custom("type", vec!["message".to_string()]),
    ];
    if let Ok(pk) = PublicKey::from_hex(counterparty_pubkey.trim()) {
        tags.push(Tag::public_key(pk));
    }
    let subj = subject
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Order {order_id} message"));
    tags.push(Tag::custom("subject", vec![subj]));
    tags
}

/// Checked builder for a Kind-16 Type-3 status update that causally reopens a prior
/// cancellation (`["reopens", cancel_event_id]`), rejecting synthetic/non-64-hex IDs
/// and invalid/cancelled target statuses.
pub fn try_build_reopen_status_tags(
    order_id: &str,
    counterparty_pubkey: &str,
    restored_status: &str,
    cancel_event_id: &str,
) -> Result<Vec<Tag>, String> {
    let oid = order_id.trim();
    if oid.is_empty() {
        return Err("Order ID cannot be empty".to_string());
    }
    let cancel_norm = cancel_event_id.trim().to_ascii_lowercase();
    if !is_valid_nostr_event_id_hex(&cancel_norm) {
        return Err(format!(
            "reopens requires a real 64-char hex cancellation event ID (got '{cancel_event_id}')"
        ));
    }
    let status_norm = restored_status.trim().to_ascii_lowercase();
    if operational_status_rank(&status_norm).is_none() {
        return Err(format!("Invalid reopen status '{restored_status}'"));
    }
    let pk = PublicKey::from_hex(counterparty_pubkey.trim())
        .map_err(|e| format!("Invalid counterparty pubkey: {e}"))?;
    Ok(vec![
        Tag::custom("order", vec![oid.to_string()]),
        Tag::custom("type", vec!["3".to_string()]),
        Tag::custom("status", vec![status_norm]),
        Tag::custom("reopens", vec![cancel_norm]),
        Tag::custom("subject", vec![format!("Order {oid} reopened")]),
        Tag::public_key(pk),
    ])
}

/// Build tags for a Kind-16 Type-3 status update that causally reopens a prior
/// cancellation (`["reopens", cancel_event_id]`). Omits `reopens` if
/// `cancel_event_id` is not a valid 64-hex event ID; prefer [`try_build_reopen_status_tags`].
pub fn build_reopen_status_tags(
    order_id: &str,
    counterparty_pubkey: &str,
    restored_status: &str,
    cancel_event_id: &str,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("order", vec![order_id.to_string()]),
        Tag::custom("type", vec!["3".to_string()]),
        Tag::custom("status", vec![restored_status.trim().to_ascii_lowercase()]),
        Tag::custom("subject", vec![format!("Order {order_id} reopened")]),
    ];
    let cancel_norm = cancel_event_id.trim().to_ascii_lowercase();
    if is_valid_nostr_event_id_hex(&cancel_norm) {
        tags.push(Tag::custom("reopens", vec![cancel_norm]));
    }
    if let Ok(pk) = PublicKey::from_hex(counterparty_pubkey.trim()) {
        tags.push(Tag::public_key(pk));
    }
    tags
}

/// Product-to-assignment binding attached to an Open Markets v2 Event Market order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventOrderAssignmentRef {
    pub product_coordinate: String,
    pub assignment_coordinate: String,
    pub assignment_event_id: String,
}

/// Complete Open Markets v2 Event Market order tag input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventOrderTagsInput {
    pub market_coordinate: String,
    pub market_event_id: String,
    pub occurrence_coordinate: String,
    pub occurrence_event_id: String,
    /// Optional schedule coordinate + event ID (`31922`, `31923`, or `31924`).
    pub schedule_coordinate: Option<String>,
    pub schedule_event_id: Option<String>,
    /// Organizer-signed active `kind 3841` DAG tip event ID.
    pub auth_grant_event_id: Option<String>,
    /// Per-product `kind 30410` assignment bindings.
    pub assignments: Vec<EventOrderAssignmentRef>,
    /// Fulfillment mode (`"pickup"`, `"shipping"`, `"digital"`). Defaults to `"pickup"`.
    pub fulfillment_mode: String,
    /// Optional pickup claim reference (`["claim", claim_ref]`).
    pub claim_ref: Option<String>,
    /// Embedded signed Nostr event snapshots (`["evidence", event_id, raw_json]`).
    pub evidence_events: Vec<Event>,
}

/// Verified Open Markets v2 Event Market tags parsed from a Kind-16 order rumor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedEventOrderTags {
    pub market_coordinate: String,
    pub market_event_id: String,
    pub occurrence_coordinate: String,
    pub occurrence_event_id: String,
    pub schedule_coordinate: Option<String>,
    pub schedule_event_id: Option<String>,
    pub auth_grant_event_id: Option<String>,
    pub assignments: Vec<EventOrderAssignmentRef>,
    pub fulfillment_mode: String,
    pub claim_ref: Option<String>,
    /// Cryptographically verified embedded `evidence` events keyed by lowercase event ID.
    pub verified_evidence: HashMap<String, Event>,
}

/// Cryptographically parse and verify an embedded signed Nostr event snapshot
/// (e.g. from an order `["evidence", expected_event_id, raw_json]` tag).
///
/// Enforces:
/// 1. `raw_json` parses as a valid Nostr `Event`.
/// 2. `event.verify()` passes (ID hash + Schnorr signature).
/// 3. If `expected_event_id` is supplied, it MUST be valid 64-hex and match `event.id`.
pub fn verify_embedded_evidence_event(
    raw_json: &str,
    expected_event_id: Option<&str>,
) -> Result<Event, String> {
    let ev = Event::from_json(raw_json)
        .map_err(|e| format!("Invalid embedded evidence JSON: {e}"))?;
    ev.verify()
        .map_err(|e| format!("Embedded evidence signature verification failed: {e}"))?;
    if let Some(expected) = expected_event_id {
        let norm = expected.trim().to_ascii_lowercase();
        if !is_valid_hex_64(&norm) {
            return Err(format!("Malformed expected evidence event ID '{expected}'"));
        }
        let actual = ev.id.to_hex().to_ascii_lowercase();
        if actual != norm {
            return Err(format!(
                "Embedded evidence event ID mismatch: tag '{norm}' != signed '{actual}'"
            ));
        }
    }
    Ok(ev)
}

/// Build validated, complete Open Markets v2 Event Market order tags:
/// `openmarkets`, 3-element `event_market`, 3-element `event_occurrence`,
/// optional 3-element `event_schedule`, `event_auth`, `event_assignment`,
/// `fulfillment`, optional `claim`, and cryptographically verified embedded `evidence`.
pub fn build_event_order_tags_v2(input: &EventOrderTagsInput) -> Result<Vec<Tag>, String> {
    let (mkt_k, mkt_org, mkt_d) = parse_coord_parts(&input.market_coordinate)
        .filter(|(k, _, _)| *k == KIND_EVENT_MARKET)
        .ok_or("Invalid 30409 event_market coordinate")?;
    let mkt_coord = format!("{mkt_k}:{mkt_org}:{mkt_d}");
    let mkt_id = input.market_event_id.trim().to_ascii_lowercase();
    if !is_valid_hex_64(&mkt_id) {
        return Err("Invalid 64-hex market_event_id".to_string());
    }

    let (occ_k, occ_org, occ_d) = parse_coord_parts(&input.occurrence_coordinate)
        .filter(|(k, _, _)| matches!(*k, 31922 | 31923))
        .ok_or("Invalid NIP-52 event_occurrence coordinate")?;
    if occ_org != mkt_org {
        return Err("Occurrence organizer pubkey must match market organizer".to_string());
    }
    let occ_coord = format!("{occ_k}:{occ_org}:{occ_d}");
    let occ_id = input.occurrence_event_id.trim().to_ascii_lowercase();
    if !is_valid_hex_64(&occ_id) {
        return Err("Invalid 64-hex occurrence_event_id".to_string());
    }

    let mode = {
        let m = input.fulfillment_mode.trim().to_ascii_lowercase();
        if m.is_empty() {
            "pickup".to_string()
        } else if matches!(m.as_str(), "pickup" | "shipping" | "digital") {
            m
        } else {
            return Err(format!("Unsupported event fulfillment mode '{m}'"));
        }
    };

    let mut tags = vec![
        Tag::custom(
            WIRE_TAG_OPENMARKETS,
            vec!["event-market-order".to_string(), "1".to_string()],
        ),
        Tag::custom("event_market", vec![mkt_coord, mkt_id]),
        Tag::custom("event_occurrence", vec![occ_coord, occ_id]),
        Tag::custom("fulfillment", vec![mode]),
    ];

    match (
        input.schedule_coordinate.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        input.schedule_event_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(sc), Some(sid)) => {
            let (sk, sorg, sd) = parse_coord_parts(sc)
                .filter(|(k, _, _)| matches!(*k, 31922..=31924))
                .ok_or("Invalid NIP-52 event_schedule coordinate")?;
            if sorg != mkt_org {
                return Err("Schedule organizer pubkey must match market organizer".to_string());
            }
            let sid_norm = sid.to_ascii_lowercase();
            if !is_valid_hex_64(&sid_norm) {
                return Err("Invalid 64-hex schedule_event_id".to_string());
            }
            tags.push(Tag::custom(
                "event_schedule",
                vec![format!("{sk}:{sorg}:{sd}"), sid_norm],
            ));
        }
        (None, None) => {}
        _ => {
            return Err(
                "event_schedule requires both schedule_coordinate and schedule_event_id".to_string(),
            );
        }
    }

    if let Some(grant) = input
        .auth_grant_event_id
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        if !is_valid_hex_64(&grant) {
            return Err("Invalid 64-hex auth_grant_event_id".to_string());
        }
        tags.push(Tag::custom("event_auth", vec![grant]));
    }

    for asg in &input.assignments {
        let (pk, p_merch, pd) = parse_coord_parts(&asg.product_coordinate)
            .filter(|(k, _, _)| *k == KIND_PRODUCT)
            .ok_or("Invalid 30402 product coordinate in event_assignment")?;
        let (ak, a_auth, ad) = parse_coord_parts(&asg.assignment_coordinate)
            .filter(|(k, _, _)| *k == KIND_EVENT_MARKET_ASSIGNMENT)
            .ok_or("Invalid 30410 assignment coordinate in event_assignment")?;
        if a_auth != p_merch {
            return Err(
                "event_assignment 30410 author pubkey must match 30402 merchant pubkey".to_string(),
            );
        }
        let aid = asg.assignment_event_id.trim().to_ascii_lowercase();
        if !is_valid_hex_64(&aid) {
            return Err("Invalid 64-hex assignment_event_id in event_assignment".to_string());
        }
        tags.push(Tag::custom(
            "event_assignment",
            vec![
                format!("{pk}:{p_merch}:{pd}"),
                format!("{ak}:{a_auth}:{ad}"),
                aid,
            ],
        ));
    }

    if let Some(claim) = input
        .claim_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tags.push(Tag::custom("claim", vec![claim.to_string()]));
    }

    let mut seen_evidence = HashSet::new();
    for ev in &input.evidence_events {
        ev.verify()
            .map_err(|e| format!("Cannot embed unverified evidence event: {e}"))?;
        let eid = ev.id.to_hex().to_ascii_lowercase();
        if seen_evidence.insert(eid.clone()) {
            if seen_evidence.len() > MAX_EVENT_ORDER_EVIDENCE_EVENTS {
                return Err(format!(
                    "Event order evidence exceeds maximum of {MAX_EVENT_ORDER_EVIDENCE_EVENTS} distinct events"
                ));
            }
            let json = serde_json::to_string(ev)
                .map_err(|e| format!("Failed to serialize evidence event: {e}"))?;
            tags.push(Tag::custom("evidence", vec![eid, json]));
        }
    }

    Ok(tags)
}

fn verify_single_exact_d_tag(ev: &Event, expected_d: &str) -> Result<(), String> {
    let d_tags: Vec<&[String]> = ev
        .tags
        .iter()
        .filter(|t| t.kind() == "d")
        .map(|t| t.as_slice())
        .collect();
    if d_tags.len() != 1 || d_tags[0].len() != 2 || d_tags[0][1] != expected_d {
        return Err(format!(
            "Evidence event {} must carry exactly one 2-element 'd' tag matching '{}'",
            ev.id.to_hex(),
            expected_d
        ));
    }
    Ok(())
}

fn is_valid_iso_date_yyyy_mm_dd(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let year_ok = b[0..4].iter().all(u8::is_ascii_digit);
    let month: u8 = match raw[5..7].parse() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let day: u8 = match raw[8..10].parse() {
        Ok(d) => d,
        Err(_) => return false,
    };
    year_ok && (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn verify_nip52_occurrence_bounds(occ_ev: &Event, occ_kind: u16) -> Result<(), String> {
    let start_raw = first_tag_value(&occ_ev.tags, "start")
        .ok_or("NIP-52 occurrence evidence missing required 'start' tag")?;
    let start_trim = start_raw.trim();
    let end_opt = first_tag_value(&occ_ev.tags, "end")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match occ_kind {
        31923 => {
            let start_ts = start_trim
                .parse::<u64>()
                .map_err(|_| format!("Invalid NIP-52 31923 'start' timestamp '{start_trim}'"))?;
            if let Some(end_raw) = end_opt {
                let end_ts = end_raw
                    .parse::<u64>()
                    .map_err(|_| format!("Invalid NIP-52 31923 'end' timestamp '{end_raw}'"))?;
                if end_ts < start_ts {
                    return Err(format!(
                        "NIP-52 occurrence end ({end_ts}) precedes start ({start_ts})"
                    ));
                }
            }
            Ok(())
        }
        31922 => {
            if !is_valid_iso_date_yyyy_mm_dd(start_trim) {
                return Err(format!(
                    "Invalid NIP-52 31922 'start' date '{start_trim}' (expected YYYY-MM-DD)"
                ));
            }
            if let Some(end_raw) = end_opt {
                if !is_valid_iso_date_yyyy_mm_dd(&end_raw) {
                    return Err(format!(
                        "Invalid NIP-52 31922 'end' date '{end_raw}' (expected YYYY-MM-DD)"
                    ));
                }
                if end_raw.as_str() < start_trim {
                    return Err(format!(
                        "NIP-52 date occurrence end ({end_raw}) precedes start ({start_trim})"
                    ));
                }
            }
            Ok(())
        }
        other => Err(format!("Unsupported NIP-52 occurrence kind {other}")),
    }
}

fn verify_product_evidence_event(
    prod_ev: &Event,
    expected_merchant: &str,
    expected_d: &str,
    fulfillment_mode: &str,
    verified_evidence: &HashMap<String, Event>,
) -> Result<(), String> {
    if prod_ev.kind.as_u16() != KIND_PRODUCT {
        return Err("Embedded product evidence must be kind 30402".to_string());
    }
    if prod_ev.pubkey.to_hex().to_ascii_lowercase() != expected_merchant {
        return Err("Embedded kind 30402 product author does not match merchant".to_string());
    }
    verify_single_exact_d_tag(prod_ev, expected_d)?;

    let type_tag = prod_ev
        .tags
        .iter()
        .find(|t| t.kind() == "type")
        .map(|t| t.as_slice())
        .ok_or("Embedded kind 30402 product evidence missing required 'type' tag")?;
    if type_tag.len() < 3 {
        return Err(
            "Embedded kind 30402 product 'type' tag must include [\"type\", kind, format]"
                .to_string(),
        );
    }
    let prod_type = type_tag[1].trim().to_ascii_lowercase();
    let format = type_tag[2].trim().to_ascii_lowercase();
    if !matches!(prod_type.as_str(), "simple" | "variation") {
        return Err(format!(
            "Embedded kind 30402 product type '{prod_type}' is not purchasable"
        ));
    }
    match fulfillment_mode {
        "pickup" | "shipping" => {
            if format != "physical" {
                return Err(format!(
                    "Event Market '{fulfillment_mode}' order requires physical product format (found '{format}')"
                ));
            }
        }
        "digital" => {
            if format != "digital" {
                return Err(format!(
                    "Event Market 'digital' order requires digital product format (found '{format}')"
                ));
            }
        }
        other => return Err(format!("Unsupported fulfillment mode '{other}'")),
    }

    if prod_type == "variation" {
        let parent_ref = prod_ev
            .tags
            .iter()
            .filter(|t| t.kind() == "a")
            .filter_map(|t| t.as_slice().get(1))
            .find_map(|raw| {
                let (pk, merch, pd) = parse_coord_parts(raw)?;
                (pk == KIND_PRODUCT && merch == expected_merchant).then_some(pd)
            })
            .ok_or("Embedded variation kind 30402 evidence missing merchant parent 'a' tag")?;
        let parent_ev = verified_evidence
            .values()
            .find(|ev| {
                ev.kind.as_u16() == KIND_PRODUCT
                    && ev.pubkey.to_hex().to_ascii_lowercase() == expected_merchant
                    && verify_single_exact_d_tag(ev, &parent_ref).is_ok()
            })
            .ok_or("Missing embedded signed kind 30402 variation parent evidence")?;
        let parent_type = parent_ev
            .tags
            .iter()
            .find(|t| t.kind() == "type")
            .and_then(|t| t.as_slice().get(1))
            .map(|s| s.trim().to_ascii_lowercase());
        if parent_type.as_deref() != Some("variable") {
            return Err("Embedded variation parent kind 30402 must have type 'variable'".to_string());
        }
    }

    Ok(())
}

/// Parse and cryptographically bind Open Markets v2 Event Market order tags and
/// embedded signed `evidence` snapshots from a Kind-16 order rumor (`W1-P1-17`).
///
/// Enforces complete causal evidence binding:
/// - Exact `["openmarkets", "event-market-order", "1"]` marker tag
/// - At most `64` distinct verified embedded evidence events, each with `ev.created_at <= rumor.created_at`
/// - `30409` roster (`content == ""`, single `["event_market", "2", "open"]`, single `a` tag,
///   exact `d` tag, organizer authorship, merchant listed via 4-element `merchant` row)
/// - `31924` calendar schedule (mandatory whenever `30409`'s `a` tag references `31924:`,
///   organizer-authored, containing `occurrence_coordinate`)
/// - `31922`/`31923` occurrence (organizer-authored, exact `d` tag, valid `end >= start`)
/// - `3841` merchant authorization + causal `3841`/`kind:5` ancestry resolving to `Active` tip
///   matching `auth_grant_event_id`
/// - `30410` assignments (merchant-authored, exact `d` tag, matching market/occurrence/product,
///   `state == "active"`, fulfillment method allowed, `ordered_qty <= tracked_qty`)
/// - `30402` product (and optional variation parent) evidence (merchant-authored, physical format
///   on pickup/shipping, zero shipping option/cost on pickup orders).
pub fn parse_event_order_tags(
    rumor: &UnsignedEvent,
) -> Result<Option<ParsedEventOrderTags>, String> {
    let marker_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|s| {
            s.first().map(String::as_str) == Some(WIRE_TAG_OPENMARKETS)
                && s.get(1).map(String::as_str) == Some("event-market-order")
        })
        .collect();
    let mkt_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "event_market")
        .map(|t| t.as_slice())
        .collect();
    let has_other_v2_tag = rumor.tags.iter().any(|t| {
        let s = t.as_slice();
        matches!(
            s.first().map(String::as_str),
            Some("evidence" | "event_schedule" | "event_auth" | "event_assignment")
        ) || (s.first().map(String::as_str) == Some("event_occurrence") && s.len() >= 3)
    });
    if marker_tags.is_empty() && mkt_tags.is_empty() && !has_other_v2_tag {
        return Ok(None);
    }
    if marker_tags.len() != 1 || marker_tags[0].len() != 3 || marker_tags[0][2] != "1" {
        return Err(
            "Event Market order requires exactly one [\"openmarkets\", \"event-market-order\", \"1\"] tag"
                .to_string(),
        );
    }
    if mkt_tags.len() != 1 {
        return Err(format!(
            "Event Market order requires exactly 1 event_market tag, found {}",
            mkt_tags.len()
        ));
    }
    let mkt_slice = mkt_tags[0];
    if mkt_slice.len() != 3 {
        return Err(format!(
            "event_market tag must have 3 elements, found {}",
            mkt_slice.len()
        ));
    }
    let (mk, m_org, md) = parse_coord_parts(&mkt_slice[1])
        .filter(|(k, _, _)| *k == KIND_EVENT_MARKET)
        .ok_or("Malformed 30409 event_market coordinate")?;
    let market_coord = format!("{mk}:{m_org}:{md}");
    let market_event_id = mkt_slice[2].trim().to_ascii_lowercase();
    if !is_valid_hex_64(&market_event_id) {
        return Err("Malformed event_market event ID".to_string());
    }

    let occ_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "event_occurrence")
        .map(|t| t.as_slice())
        .collect();
    if occ_tags.len() != 1 {
        return Err(format!(
            "Event Market order requires exactly 1 event_occurrence tag, found {}",
            occ_tags.len()
        ));
    }
    let occ_slice = occ_tags[0];
    if occ_slice.len() != 3 {
        return Err(format!(
            "event_occurrence tag must have 3 elements, found {}",
            occ_slice.len()
        ));
    }
    let (ok, o_org, od) = parse_coord_parts(&occ_slice[1])
        .filter(|(k, _, _)| matches!(*k, 31922 | 31923))
        .ok_or("Malformed NIP-52 event_occurrence coordinate")?;
    if o_org != m_org {
        return Err("event_occurrence organizer does not match event_market organizer".to_string());
    }
    let occ_coord = format!("{ok}:{o_org}:{od}");
    let occurrence_event_id = occ_slice[2].trim().to_ascii_lowercase();
    if !is_valid_hex_64(&occurrence_event_id) {
        return Err("Malformed event_occurrence event ID".to_string());
    }

    let sched_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "event_schedule")
        .map(|t| t.as_slice())
        .collect();
    if sched_tags.len() > 1 {
        return Err("Duplicate event_schedule tags on Event Market order".to_string());
    }
    let (schedule_coordinate, schedule_event_id) = if let Some(ss) = sched_tags.first().copied() {
        if ss.len() != 3 {
            return Err(format!(
                "event_schedule tag must have 3 elements, found {}",
                ss.len()
            ));
        }
        let (sk, s_org, sd) = parse_coord_parts(&ss[1])
            .filter(|(k, _, _)| matches!(*k, 31922..=31924))
            .ok_or("Malformed NIP-52 event_schedule coordinate")?;
        if s_org != m_org {
            return Err(
                "event_schedule organizer does not match event_market organizer".to_string(),
            );
        }
        let sid = ss[2].trim().to_ascii_lowercase();
        if !is_valid_hex_64(&sid) {
            return Err("Malformed event_schedule event ID".to_string());
        }
        (Some(format!("{sk}:{s_org}:{sd}")), Some(sid))
    } else {
        (None, None)
    };

    let auth_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "event_auth")
        .map(|t| t.as_slice())
        .collect();
    if auth_tags.len() != 1 || auth_tags[0].len() != 2 {
        return Err(
            "Event Market v2 order requires exactly one 2-element event_auth tag".to_string(),
        );
    }
    let auth_tip_id = auth_tags[0][1].trim().to_ascii_lowercase();
    if !is_valid_hex_64(&auth_tip_id) {
        return Err("Malformed event_auth event ID".to_string());
    }

    let mut assignments = Vec::new();
    let mut seen_assigned_products: HashSet<String> = HashSet::new();
    let mut order_merchant_pubkey: Option<String> = None;
    for asg_tag in rumor.tags.iter().filter(|t| t.kind() == "event_assignment") {
        let s = asg_tag.as_slice();
        if s.len() != 4 {
            return Err(format!(
                "event_assignment tag must have 4 elements, found {}",
                s.len()
            ));
        }
        let (pk, p_merch, pd) = parse_coord_parts(&s[1])
            .filter(|(k, _, _)| *k == KIND_PRODUCT)
            .ok_or("Malformed 30402 product coordinate in event_assignment")?;
        let (ak, a_auth, ad) = parse_coord_parts(&s[2])
            .filter(|(k, _, _)| *k == KIND_EVENT_MARKET_ASSIGNMENT)
            .ok_or("Malformed 30410 assignment coordinate in event_assignment")?;
        if a_auth != p_merch {
            return Err("event_assignment author must match product merchant".to_string());
        }
        if let Some(ref prev_merch) = order_merchant_pubkey {
            if prev_merch != &p_merch {
                return Err(
                    "All event_assignment entries in an order must belong to one merchant"
                        .to_string(),
                );
            }
        } else {
            order_merchant_pubkey = Some(p_merch.clone());
        }
        let aid = s[3].trim().to_ascii_lowercase();
        if !is_valid_hex_64(&aid) {
            return Err("Malformed event_assignment event ID".to_string());
        }
        let prod_coord = format!("{pk}:{p_merch}:{pd}");
        if !seen_assigned_products.insert(prod_coord.clone()) {
            return Err(format!(
                "Duplicate event_assignment entry for product '{prod_coord}'"
            ));
        }
        assignments.push(EventOrderAssignmentRef {
            product_coordinate: prod_coord,
            assignment_coordinate: format!("{ak}:{a_auth}:{ad}"),
            assignment_event_id: aid,
        });
    }
    if assignments.is_empty() {
        return Err("Event Market v2 order requires at least one event_assignment tag".to_string());
    }
    let merchant_pubkey = order_merchant_pubkey
        .ok_or("Unable to determine merchant pubkey from event_assignment tags")?;

    // If the order rumor carries a recipient `p` tag, it must match the assigned merchant.
    if let Some(p_tag) = first_tag_value(&rumor.tags, "p") {
        let p_norm = p_tag.trim().to_ascii_lowercase();
        if is_valid_hex_64(&p_norm) && p_norm != merchant_pubkey {
            return Err(
                "Event Market order recipient 'p' tag does not match assigned merchant".to_string(),
            );
        }
    }

    // Parse ordered `item` tags and verify exact 1:1 coverage with `event_assignment` entries.
    let mut ordered_qty_by_product: HashMap<String, u32> = HashMap::new();
    for item_tag in rumor.tags.iter().filter(|t| t.kind() == "item") {
        let s = item_tag.as_slice();
        let raw_coord = s.get(1).ok_or("Malformed item tag missing coordinate")?;
        let (ik, im, id_tag) = parse_coord_parts(raw_coord)
            .filter(|(k, _, _)| *k == KIND_PRODUCT)
            .ok_or("Malformed 30402 coordinate in order item tag")?;
        if im != merchant_pubkey {
            return Err("Order item merchant does not match Event Market merchant".to_string());
        }
        let qty = s
            .get(2)
            .map(|v| v.trim().parse::<u32>())
            .transpose()
            .map_err(|_| "Invalid item quantity integer on Event Market order".to_string())?
            .unwrap_or(1);
        if qty == 0 {
            return Err("Order item quantity must be >= 1".to_string());
        }
        let norm_item = format!("{ik}:{im}:{id_tag}");
        let entry = ordered_qty_by_product.entry(norm_item).or_insert(0);
        *entry = entry
            .checked_add(qty)
            .ok_or("Order item quantity overflow")?;
    }
    if !ordered_qty_by_product.is_empty() {
        for prod_coord in ordered_qty_by_product.keys() {
            if !seen_assigned_products.contains(prod_coord) {
                return Err(format!(
                    "Ordered product '{prod_coord}' lacks a matching event_assignment tag"
                ));
            }
        }
        for prod_coord in &seen_assigned_products {
            if !ordered_qty_by_product.contains_key(prod_coord) {
                return Err(format!(
                    "event_assignment for '{prod_coord}' does not match any ordered item"
                ));
            }
        }
    }

    let fulfillment_mode = first_tag_value(&rumor.tags, "fulfillment")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pickup".to_string());
    let req_fulfillment_method = EventFulfillmentMethod::from_str_lossy(&fulfillment_mode)
        .ok_or_else(|| format!("Unsupported Event Market fulfillment mode '{fulfillment_mode}'"))?;

    // Pickup orders MUST carry zero shipping option / zero shipping cost.
    if fulfillment_mode == "pickup" {
        if rumor.tags.iter().any(|t| {
            t.kind() == "shipping"
                && t.as_slice()
                    .get(1)
                    .is_some_and(|v| !v.trim().is_empty())
        }) {
            return Err(
                "Event Market pickup order must not include a 'shipping' option tag".to_string(),
            );
        }
        for ext_tag in rumor
            .tags
            .iter()
            .filter(|t| matches!(t.kind(), "nb_commerce" | WIRE_TAG_COMMERCE_EXT))
        {
            if let Some(raw_json) = ext_tag.as_slice().get(3)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json)
            {
                let has_nonzero_ship_cost = val
                    .get("shipping_cost_minor")
                    .or_else(|| val.get("shippingCost"))
                    .and_then(|v| v.as_u64())
                    .is_some_and(|c| c > 0);
                let has_ship_opt = val
                    .get("shipping_option")
                    .or_else(|| val.get("shippingOption"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if has_nonzero_ship_cost || has_ship_opt {
                    return Err(
                        "Event Market pickup order must declare zero shipping cost and no shipping option"
                            .to_string(),
                    );
                }
            }
        }
    }

    let claim_ref = first_tag_value(&rumor.tags, "claim")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Verify all embedded signed evidence events (`<= 64` distinct, `created_at <= rumor.created_at`).
    let evidence_tags: Vec<&[String]> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "evidence")
        .map(|t| t.as_slice())
        .collect();
    if evidence_tags.len() > MAX_EVENT_ORDER_EVIDENCE_EVENTS {
        return Err(format!(
            "Event Market order carries {} evidence tags (max {MAX_EVENT_ORDER_EVIDENCE_EVENTS})",
            evidence_tags.len()
        ));
    }
    let mut verified_evidence = HashMap::new();
    for s in evidence_tags {
        if s.len() != 3 {
            return Err(format!(
                "evidence tag must have 3 elements, found {}",
                s.len()
            ));
        }
        let verified = verify_embedded_evidence_event(&s[2], Some(&s[1]))?;
        if verified.created_at > rumor.created_at {
            return Err(format!(
                "Embedded evidence event {} created_at ({}) exceeds order created_at ({})",
                verified.id.to_hex(),
                verified.created_at.as_secs(),
                rumor.created_at.as_secs()
            ));
        }
        verified_evidence.insert(verified.id.to_hex().to_ascii_lowercase(), verified);
        if verified_evidence.len() > MAX_EVENT_ORDER_EVIDENCE_EVENTS {
            return Err(format!(
                "Event Market order exceeds maximum of {MAX_EVENT_ORDER_EVIDENCE_EVENTS} distinct evidence events"
            ));
        }
    }

    // 1. Bind `kind 30409` Event Market Roster evidence.
    let roster_ev = verified_evidence
        .get(&market_event_id)
        .ok_or("Missing embedded signed kind 30409 event_market evidence")?;
    if roster_ev.kind.as_u16() != KIND_EVENT_MARKET {
        return Err(format!(
            "Embedded event_market evidence must be kind {KIND_EVENT_MARKET}, got {}",
            roster_ev.kind.as_u16()
        ));
    }
    if roster_ev.pubkey.to_hex().to_ascii_lowercase() != m_org {
        return Err("Embedded event_market evidence author does not match organizer".to_string());
    }
    verify_single_exact_d_tag(roster_ev, &md)?;
    if !roster_ev.content.is_empty() {
        return Err("Embedded kind 30409 event_market content must be empty".to_string());
    }
    let roster_em_tags: Vec<&[String]> = roster_ev
        .tags
        .iter()
        .filter(|t| t.kind() == "event_market")
        .map(|t| t.as_slice())
        .collect();
    if roster_em_tags.len() != 1
        || roster_em_tags[0].len() != 3
        || roster_em_tags[0][1] != "2"
        || roster_em_tags[0][2] != "open"
    {
        return Err(
            "Embedded kind 30409 roster must carry exactly one [\"event_market\", \"2\", \"open\"] tag"
                .to_string(),
        );
    }
    let roster_a_tags: Vec<&[String]> = roster_ev
        .tags
        .iter()
        .filter(|t| t.kind() == "a")
        .map(|t| t.as_slice())
        .collect();
    if roster_a_tags.len() != 1 || roster_a_tags[0].len() < 2 {
        return Err(
            "Embedded kind 30409 roster must carry exactly one schedule/occurrence 'a' tag"
                .to_string(),
        );
    }
    let roster_a_coord = normalize_coordinate(&roster_a_tags[0][1])
        .ok_or("Embedded kind 30409 roster 'a' tag is malformed")?;
    let expected_roster_target = schedule_coordinate.as_deref().unwrap_or(&occ_coord);
    if roster_a_coord != expected_roster_target {
        return Err(format!(
            "Embedded kind 30409 roster target '{roster_a_coord}' does not match order schedule/occurrence '{expected_roster_target}'"
        ));
    }
    let roster = parse_event_market_roster(roster_ev)?;
    if roster.protocol_version < 2 || roster.status != EventMarketStatus::Open {
        return Err("Embedded kind 30409 roster must be an open v2 Event Market".to_string());
    }
    if !roster.merchants.iter().any(|m| m.pubkey == merchant_pubkey) {
        return Err(
            "Order merchant is not listed in embedded kind 30409 Event Market roster".to_string(),
        );
    }

    // 2. Bind `kind 31924` calendar schedule when `30409` targets a calendar series.
    if roster_a_coord.starts_with("31924:") {
        let Some(ref sched_coord) = schedule_coordinate else {
            return Err(
                "Event Market series roster (31924:) requires an event_schedule tag".to_string(),
            );
        };
        let Some(ref sched_id) = schedule_event_id else {
            return Err(
                "Event Market series roster (31924:) requires an event_schedule event ID"
                    .to_string(),
            );
        };
        if sched_coord != &roster_a_coord {
            return Err("event_schedule coordinate does not match roster 31924 target".to_string());
        }
        let (_, _, sd) = parse_coord_parts(sched_coord)
            .filter(|(k, pk, _)| *k == 31924 && pk == &m_org)
            .ok_or("Malformed 31924 schedule coordinate")?;
        let sched_ev = verified_evidence
            .get(sched_id)
            .ok_or("Missing embedded signed kind 31924 event_schedule evidence")?;
        if sched_ev.kind.as_u16() != 31924 {
            return Err(format!(
                "Embedded event_schedule evidence must be kind 31924, got {}",
                sched_ev.kind.as_u16()
            ));
        }
        if sched_ev.pubkey.to_hex().to_ascii_lowercase() != m_org {
            return Err(
                "Embedded kind 31924 schedule author does not match organizer".to_string(),
            );
        }
        verify_single_exact_d_tag(sched_ev, &sd)?;
        let sched_contains_occ = sched_ev
            .tags
            .iter()
            .filter(|t| t.kind() == "a")
            .filter_map(|t| t.as_slice().get(1).and_then(|raw| normalize_coordinate(raw)))
            .any(|c| c == occ_coord);
        if !sched_contains_occ {
            return Err(format!(
                "Embedded kind 31924 schedule does not reference occurrence '{occ_coord}'"
            ));
        }
    } else {
        if roster_a_coord != occ_coord {
            return Err(format!(
                "Embedded kind 30409 roster occurrence '{roster_a_coord}' does not match '{occ_coord}'"
            ));
        }
        if let Some(ref sc) = schedule_coordinate
            && sc != &occ_coord
        {
            return Err("event_schedule coordinate does not match occurrence".to_string());
        }
        if let Some(ref sid) = schedule_event_id
            && sid != &occurrence_event_id
        {
            return Err("event_schedule event ID does not match occurrence event ID".to_string());
        }
    }

    // 3. Bind `kind 31922`/`31923` NIP-52 occurrence evidence.
    let occ_ev = verified_evidence
        .get(&occurrence_event_id)
        .ok_or("Missing embedded signed NIP-52 event_occurrence evidence")?;
    if occ_ev.kind.as_u16() != ok {
        return Err(format!(
            "Embedded event_occurrence evidence kind mismatch: expected {ok}, got {}",
            occ_ev.kind.as_u16()
        ));
    }
    if occ_ev.pubkey.to_hex().to_ascii_lowercase() != m_org {
        return Err(
            "Embedded event_occurrence evidence author does not match organizer".to_string(),
        );
    }
    verify_single_exact_d_tag(occ_ev, &od)?;
    verify_nip52_occurrence_bounds(occ_ev, ok)?;

    // 4. Bind `kind 3841` merchant authorization + causal `3841`/`kind:5` DAG ancestry.
    let auth_ev = verified_evidence
        .get(&auth_tip_id)
        .ok_or("Missing embedded signed kind 3841 event_auth evidence")?;
    if auth_ev.kind.as_u16() != KIND_EVENT_MARKET_AUTH {
        return Err(format!(
            "Embedded event_auth evidence must be kind {KIND_EVENT_MARKET_AUTH}, got {}",
            auth_ev.kind.as_u16()
        ));
    }
    if auth_ev.pubkey.to_hex().to_ascii_lowercase() != m_org {
        return Err("Embedded event_auth evidence author does not match organizer".to_string());
    }
    let deletion_events: Vec<Event> = verified_evidence
        .values()
        .filter(|ev| ev.kind.as_u16() == 5)
        .cloned()
        .collect();
    let deleted_by_target = collect_event_deletion_ids_by_target(
        &deletion_events,
        &m_org,
        Some(KIND_EVENT_MARKET_AUTH),
    );
    let scoped_deleted = collect_scoped_auth_deletion_ids_by_target(
        &deletion_events,
        &m_org,
        &market_coord,
        &merchant_pubkey,
    );
    let mut auth_transitions = Vec::new();
    let mut malformed_auth = Vec::new();
    for ev in verified_evidence.values() {
        if ev.kind.as_u16() == KIND_EVENT_MARKET_AUTH
            && let Some(classified) = classify_event_market_auth_event(ev)
        {
            match classified {
                Ok(t) => auth_transitions.push(t),
                Err(notice) => malformed_auth.push(notice),
            }
        }
    }
    let auth_state = reduce_event_market_auth_dag_with_scoped_deletions(
        &market_coord,
        &m_org,
        &merchant_pubkey,
        &auth_transitions,
        &deleted_by_target,
        &scoped_deleted,
        &malformed_auth,
    );
    match auth_state {
        EventAuthReductionState::Active { ref tip_id, .. } if tip_id == &auth_tip_id => {}
        EventAuthReductionState::Active { tip_id, .. } => {
            return Err(format!(
                "Embedded kind 3841 authorization tip '{tip_id}' does not match event_auth '{auth_tip_id}'"
            ));
        }
        other => {
            return Err(format!(
                "Embedded kind 3841 authorization DAG did not resolve to active ({other:?})"
            ));
        }
    }

    // 5. Bind every `kind 30410` assignment AND every `kind 30402` product (plus variation parent).
    for asg_ref in &assignments {
        let asg_ev = verified_evidence
            .get(&asg_ref.assignment_event_id)
            .ok_or_else(|| {
                format!(
                    "Missing embedded signed kind 30410 event_assignment evidence '{}'",
                    asg_ref.assignment_event_id
                )
            })?;
        let asg = parse_event_market_assignment(asg_ev)?;
        verify_single_exact_d_tag(asg_ev, &asg.d_tag)?;
        if asg.coordinate != asg_ref.assignment_coordinate
            || asg.merchant_pubkey != merchant_pubkey
            || asg.market_coordinate != market_coord
            || asg.occurrence_coordinate != occ_coord
            || asg.product_coordinate != asg_ref.product_coordinate
        {
            return Err(format!(
                "Embedded kind 30410 assignment '{}' binding mismatch",
                asg_ref.assignment_event_id
            ));
        }
        if asg.state != EventAssignmentState::Active {
            return Err(format!(
                "Embedded kind 30410 assignment '{}' is not active",
                asg_ref.assignment_event_id
            ));
        }
        if !asg.fulfillment_methods.contains(&req_fulfillment_method) {
            return Err(format!(
                "Embedded kind 30410 assignment '{}' does not permit '{}' fulfillment",
                asg_ref.assignment_event_id, fulfillment_mode
            ));
        }
        let ordered_qty = ordered_qty_by_product
            .get(&asg_ref.product_coordinate)
            .copied()
            .unwrap_or(1);
        if let EventAssignmentInventory::Tracked(tracked_qty) = asg.inventory
            && (tracked_qty == 0 || ordered_qty > tracked_qty)
        {
            return Err(format!(
                "Ordered quantity ({ordered_qty}) exceeds kind 30410 tracked inventory ({tracked_qty})"
            ));
        }
        if let Some(ref pool) = asg.stock_pool
            && pool.state.eq_ignore_ascii_case("active")
        {
            let remaining = pool.quantity.saturating_sub(pool.imported_quantity);
            if ordered_qty > remaining {
                return Err(format!(
                    "Ordered quantity ({ordered_qty}) exceeds kind 30410 stock pool remaining ({remaining})"
                ));
            }
        }

        let (_, p_merch, pd) = parse_coord_parts(&asg_ref.product_coordinate)
            .ok_or("Malformed product coordinate in verified assignment")?;
        let prod_ev = verified_evidence
            .values()
            .find(|ev| {
                ev.kind.as_u16() == KIND_PRODUCT
                    && ev.pubkey.to_hex().to_ascii_lowercase() == p_merch
                    && verify_single_exact_d_tag(ev, &pd).is_ok()
            })
            .ok_or_else(|| {
                format!(
                    "Missing embedded signed kind 30402 product evidence for '{}'",
                    asg_ref.product_coordinate
                )
            })?;
        verify_product_evidence_event(
            prod_ev,
            &p_merch,
            &pd,
            &fulfillment_mode,
            &verified_evidence,
        )?;
    }

    Ok(Some(ParsedEventOrderTags {
        market_coordinate: market_coord,
        market_event_id,
        occurrence_coordinate: occ_coord,
        occurrence_event_id,
        schedule_coordinate,
        schedule_event_id,
        auth_grant_event_id: Some(auth_tip_id),
        assignments,
        fulfillment_mode,
        claim_ref,
        verified_evidence,
    }))
}

/// Build Open Markets v2 Event Market pickup tags attached to a Kind-16 order rumor.
/// For full `event_schedule` and embedded signed `evidence` support, use
/// [`build_event_order_tags_v2`].
pub fn build_event_order_tags(
    market_coord: &str,
    market_event_id: &str,
    occurrence_coord: &str,
    occurrence_event_id: &str,
    auth_grant_id: Option<&str>,
    assignments: &[(String, String, String)],
) -> Vec<Tag> {
    let norm_mkt = normalize_coordinate(market_coord).unwrap_or_else(|| market_coord.trim().to_string());
    let norm_occ =
        normalize_coordinate(occurrence_coord).unwrap_or_else(|| occurrence_coord.trim().to_string());
    let mut tags = vec![
        Tag::custom(
            WIRE_TAG_OPENMARKETS,
            vec!["event-market-order".to_string(), "1".to_string()],
        ),
        Tag::custom(
            "event_market",
            vec![norm_mkt, market_event_id.trim().to_ascii_lowercase()],
        ),
        Tag::custom(
            "event_occurrence",
            vec![norm_occ, occurrence_event_id.trim().to_ascii_lowercase()],
        ),
        Tag::custom("fulfillment", vec!["pickup".to_string()]),
    ];
    if let Some(grant) = auth_grant_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_valid_hex_64(s))
    {
        tags.push(Tag::custom("event_auth", vec![grant]));
    }
    for (prod_coord, assign_coord, assign_id) in assignments {
        let p_norm = normalize_coordinate(prod_coord).unwrap_or_else(|| prod_coord.trim().to_string());
        let a_norm =
            normalize_coordinate(assign_coord).unwrap_or_else(|| assign_coord.trim().to_string());
        tags.push(Tag::custom(
            "event_assignment",
            vec![p_norm, a_norm, assign_id.trim().to_ascii_lowercase()],
        ));
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{FinalizeEvent, FinalizeUnsignedEvent};
    use nostr::prelude::{EventBuilder, Keys, Kind};

    #[test]
    fn test_order_chat_standard_tags_and_kind14() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let tags = build_order_chat_tags("ord-123", &merchant.public_key().to_hex(), None);
        // Never emit non-standard ["type","5"]
        assert!(tags
            .iter()
            .any(|t| t.as_slice() == ["type", "message"]));
        assert!(!tags.iter().any(|t| t.as_slice() == ["type", "5"]));

        let rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "Running 10m late")
            .tags(tags)
            .finalize_unsigned(buyer.public_key());
        assert!(is_commerce_rumor(&rumor));
        assert_eq!(OrderMessageKind::from_rumor(&rumor), OrderMessageKind::Message);
        assert_eq!(
            resolve_commerce_counterparty(&rumor, &buyer.public_key().to_hex()).as_deref(),
            Some(merchant.public_key().to_hex().as_str())
        );

        // Standard market-spec Kind 14 order chat
        let k14_tags = build_kind14_order_chat_tags("ord-123", &merchant.public_key().to_hex());
        let k14 = EventBuilder::new(Kind::Custom(KIND_COMMERCE_CHAT), "Where is the booth?")
            .tags(k14_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(!is_commerce_rumor(&k14));
        assert_eq!(parse_kind14_order_chat_subject(&k14).as_deref(), Some("ord-123"));
        assert_eq!(OrderMessageKind::from_rumor(&k14), OrderMessageKind::Message);
    }

    #[test]
    fn test_composite_order_key_and_strict_two_party_participants() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let intruder = Keys::generate();
        let b_hex = buyer.public_key().to_hex();
        let m_hex = merchant.public_key().to_hex();

        let key = CompositeOrderKey::new("ord-1", &b_hex.to_uppercase(), &m_hex).unwrap();
        assert!(key.matches("ord-1", &b_hex, &m_hex.to_uppercase()));
        assert!(!key.matches("ord-1", &intruder.public_key().to_hex(), &m_hex));
        // Self-purchase key rejected
        assert!(CompositeOrderKey::new("ord-1", &b_hex, &b_hex).is_err());

        // Multi-p rumor MUST be rejected
        let multi_p = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![
                Tag::public_key(merchant.public_key()),
                Tag::public_key(intruder.public_key()),
            ])
            .finalize_unsigned(buyer.public_key());
        assert!(validate_commerce_participants(&multi_p, &m_hex).is_err());
        assert!(resolve_commerce_counterparty(&multi_p, &m_hex).is_none());

        // Self-addressed rumor MUST be rejected
        let self_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![Tag::public_key(buyer.public_key())])
            .finalize_unsigned(buyer.public_key());
        assert!(validate_commerce_participants(&self_rumor, &b_hex).is_err());
    }

    #[test]
    fn test_causal_reopen_requires_real_64_hex_active_cancel_and_non_regression() {
        let e1 = "1".repeat(64);
        let e2_cancel = "2".repeat(64);
        let e3_reopen = "3".repeat(64);
        let wrong_cancel = "9".repeat(64);

        // Synthetic "status:..." reopen ID MUST be rejected
        let synthetic_rejected = resolve_causal_order_status(&[
            StatusTransitionRecord {
                event_id: e1.clone(),
                timestamp: 100,
                status: "processing".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: e2_cancel.clone(),
                timestamp: 200,
                status: "cancelled".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: e3_reopen.clone(),
                timestamp: 300,
                status: "processing".into(),
                reopens_event_id: Some("status:ord-1:200".into()),
            },
        ]);
        assert_eq!(synthetic_rejected.as_deref(), Some("cancelled"));

        // Wrong 64-hex cancel ID MUST be rejected
        assert!(verify_causal_reopen(
            Some(&ActiveCancellationRecord {
                event_id: e2_cancel.clone(),
                pre_cancel_status: "processing".into(),
            }),
            &wrong_cancel,
            Some("processing"),
        )
        .is_err());

        // Regressing reopen (processing -> pending) MUST be rejected
        assert!(verify_causal_reopen(
            Some(&ActiveCancellationRecord {
                event_id: e2_cancel.clone(),
                pre_cancel_status: "processing".into(),
            }),
            &e2_cancel,
            Some("pending"),
        )
        .is_err());

        // Exact active cancel ID restores pre-cancel operational status ("paid")
        let resolved = resolve_causal_order_status(&[
            StatusTransitionRecord {
                event_id: e1,
                timestamp: 100,
                status: "paid".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: e2_cancel.clone(),
                timestamp: 200,
                status: "cancelled".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: e3_reopen,
                timestamp: 300,
                status: "".into(),
                reopens_event_id: Some(e2_cancel),
            },
        ]);
        assert_eq!(resolved.as_deref(), Some("paid"));
        assert!(try_build_reopen_status_tags("ord-1", &"a".repeat(64), "paid", "status:bad").is_err());
    }

    #[test]
    fn test_seller_queue_and_priority_ranking() {
        let refund = SellerOrderTriageInput {
            status: "paid".into(),
            has_buyer_payment_evidence: true,
            is_merchant_paid_confirmed: true,
            refund_requested: true,
            has_tracking_or_shipped: false,
        };
        let paid = SellerOrderTriageInput {
            status: "paid".into(),
            has_buyer_payment_evidence: true,
            is_merchant_paid_confirmed: true,
            refund_requested: false,
            has_tracking_or_shipped: false,
        };
        let verify = SellerOrderTriageInput {
            status: "pending".into(),
            has_buyer_payment_evidence: true,
            is_merchant_paid_confirmed: false,
            refund_requested: false,
            has_tracking_or_shipped: false,
        };
        let unpaid = SellerOrderTriageInput {
            status: "pending".into(),
            has_buyer_payment_evidence: false,
            is_merchant_paid_confirmed: false,
            refund_requested: false,
            has_tracking_or_shipped: false,
        };

        assert_eq!(classify_seller_order_queue(&paid), SellerOrderQueue::PaidFulfill);
        assert_eq!(classify_seller_order_queue(&verify), SellerOrderQueue::VerifyPayment);
        assert_eq!(classify_seller_order_queue(&unpaid), SellerOrderQueue::UnpaidReview);
        assert!(seller_order_priority_rank(&refund) < seller_order_priority_rank(&paid));
        assert!(seller_order_priority_rank(&paid) < seller_order_priority_rank(&verify));
        assert!(seller_order_priority_rank(&verify) < seller_order_priority_rank(&unpaid));
    }

    #[test]
    fn test_commerce_extension_reserved_for_types_1_to_4_and_future_market_v2() {
        let merchant = Keys::generate();
        let organizer = Keys::generate();
        let org_hex = organizer.public_key().to_hex();

        // WIRE_TAG_COMMERCE_EXT on mismatched orderId -> Err
        let bad_oid = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![
                Tag::custom("type", vec!["1".to_string()]),
                Tag::custom("order", vec!["ord-1".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    vec![
                        "1".to_string(),
                        "order".to_string(),
                        r#"{"orderId":"ord-2"}"#.to_string(),
                    ],
                ),
            ])
            .finalize_unsigned(merchant.public_key());
        assert!(parse_commerce_extension_tag(&bad_oid).is_err());

        // WIRE_TAG_COMMERCE_EXT on type=5 / future_market_ready -> Err
        let bad_ext_type = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![
                Tag::custom("type", vec!["5".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    vec![
                        "1".to_string(),
                        "future_market_ready".to_string(),
                        r#"{"claimRef":"abc"}"#.to_string(),
                    ],
                ),
            ])
            .finalize_unsigned(merchant.public_key());
        assert!(parse_commerce_extension_tag(&bad_ext_type).is_err());

        // Valid Type-3 commerce extension succeeds
        let good_ext = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![
                Tag::custom("type", vec!["3".to_string()]),
                Tag::custom("order", vec!["ord-1".to_string()]),
                Tag::custom("status", vec!["confirmed".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    vec![
                        "1".to_string(),
                        "status_update".to_string(),
                        r#"{"orderId":"ord-1","status":"confirmed"}"#.to_string(),
                    ],
                ),
            ])
            .finalize_unsigned(merchant.public_key());
        let parsed_ext = parse_commerce_extension_tag(&good_ext).unwrap().unwrap();
        assert_eq!(parsed_ext.message_type_num, 3);

        // Open Markets v2 Merchant->Organizer future_market_ready & handed_out
        let claim_ref = "c".repeat(64);
        let ready = FutureMarketHandoffRumor {
            kind: FutureMarketHandoffKind::FutureMarketReady,
            claim_ref: claim_ref.clone(),
            ready_event_id: None,
            market_coordinate: Some(format!("30409:{org_hex}:spring")),
            occurrence_coordinate: Some(format!("31923:{org_hex}:spring-day1")),
            note: Some("Box #4".into()),
        };
        let (r_tags, r_content) =
            build_future_market_handoff_rumor_parts(&org_hex, &ready).unwrap();
        assert!(!r_tags.iter().any(|t| t.kind() == WIRE_TAG_COMMERCE_EXT));
        assert!(!r_content.contains("orderId"));
        let ready_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), r_content)
            .tags(r_tags)
            .finalize_unsigned(merchant.public_key());
        assert_eq!(
            OrderMessageKind::from_rumor(&ready_rumor),
            OrderMessageKind::FutureMarketReady
        );
        let decoded = parse_future_market_handoff_rumor(&ready_rumor)
            .unwrap()
            .unwrap();
        assert_eq!(decoded.claim_ref, claim_ref);

        // Leaking orderId in JSON MUST fail closed
        let leaky = EventBuilder::new(
            Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE),
            r#"{"version":2,"type":"future_market_ready","claimRef":"abc","orderId":"secret-1"}"#,
        )
        .tags(vec![
            Tag::public_key(organizer.public_key()),
            Tag::custom("type", vec!["future_market_ready".to_string()]),
            Tag::custom("claim", vec!["abc".to_string()]),
        ])
        .finalize_unsigned(merchant.public_key());
        assert!(parse_future_market_handoff_rumor(&leaky).is_err());
    }

    #[test]
    fn test_event_order_tags_v2_and_embedded_evidence_verification() {
        use super::super::compute_event_assignment_d_tag;

        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let buyer = Keys::generate();
        let org_hex = organizer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();

        let mkt_coord = format!("30409:{org_hex}:spring");
        let sched_coord = format!("31924:{org_hex}:spring-series");
        let occ_coord = format!("31923:{org_hex}:spring-day1");
        let prod_coord = format!("30402:{merch_hex}:beans");
        let asg_d = compute_event_assignment_d_tag(&mkt_coord, &occ_coord, &prod_coord);
        let asg_coord = format!("30410:{merch_hex}:{asg_d}");

        let roster_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("spring"),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom("a", [sched_coord.clone()]),
                Tag::custom("merchant", [merch_hex.as_str(), "merchant_present", "Booth 1"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let sched_ev = EventBuilder::new(Kind::Custom(31924), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("spring-series"),
                Tag::custom("a", [occ_coord.clone()]),
            ])
            .finalize(&organizer)
            .unwrap();
        let occ_ev = EventBuilder::new(Kind::Custom(31923), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("spring-day1"),
                Tag::custom("start", ["1700001000"]),
                Tag::custom("end", ["1700010000"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let auth_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-auth", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("p", [merch_hex.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("seq", ["0"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let prod_ev = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Roasted beans")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("beans"),
                Tag::custom("title", ["Coffee Beans"]),
                Tag::custom("price", ["10000", "SATS"]),
                Tag::custom("type", ["simple", "physical"]),
            ])
            .finalize(&merchant)
            .unwrap();
        let asg_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier(asg_d.clone()),
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-assignment", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("a", [occ_coord.clone()]),
                Tag::custom("a", [prod_coord.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("inventory", ["tracked", "3"]),
                Tag::custom("fulfillment", ["pickup"]),
            ])
            .finalize(&merchant)
            .unwrap();

        let base_input = EventOrderTagsInput {
            market_coordinate: mkt_coord.clone(),
            market_event_id: roster_ev.id.to_hex(),
            occurrence_coordinate: occ_coord.clone(),
            occurrence_event_id: occ_ev.id.to_hex(),
            schedule_coordinate: Some(sched_coord.clone()),
            schedule_event_id: Some(sched_ev.id.to_hex()),
            auth_grant_event_id: Some(auth_ev.id.to_hex()),
            assignments: vec![EventOrderAssignmentRef {
                product_coordinate: prod_coord.clone(),
                assignment_coordinate: asg_coord.clone(),
                assignment_event_id: asg_ev.id.to_hex(),
            }],
            fulfillment_mode: "pickup".into(),
            claim_ref: Some("a".repeat(64)),
            evidence_events: vec![
                roster_ev.clone(),
                sched_ev.clone(),
                occ_ev.clone(),
                auth_ev.clone(),
                asg_ev.clone(),
                prod_ev.clone(),
            ],
        };
        let mut tags = build_event_order_tags_v2(&base_input).expect("build v2 event order tags");
        tags.push(Tag::public_key(merchant.public_key()));
        tags.push(Tag::custom("item", [prod_coord.as_str(), "2"]));
        let rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(tags.clone())
            .finalize_unsigned(buyer.public_key());
        let parsed = parse_event_order_tags(&rumor).unwrap().unwrap();
        assert_eq!(parsed.market_event_id, roster_ev.id.to_hex());
        assert_eq!(parsed.occurrence_event_id, occ_ev.id.to_hex());
        assert_eq!(
            parsed.schedule_event_id.as_deref(),
            Some(sched_ev.id.to_hex().as_str())
        );
        assert_eq!(
            parsed.auth_grant_event_id.as_deref(),
            Some(auth_ev.id.to_hex().as_str())
        );
        assert_eq!(parsed.assignments.len(), 1);
        assert_eq!(parsed.verified_evidence.len(), 6);

        // 1. Forged/unrelated dummy evidence (missing bound events) MUST fail closed
        let mut forged = base_input.clone();
        let unrelated = EventBuilder::new(Kind::TextNote, "hi")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .finalize(&buyer)
            .unwrap();
        forged.evidence_events = vec![unrelated];
        let mut forged_tags = build_event_order_tags_v2(&forged).unwrap();
        forged_tags.push(Tag::custom("item", [prod_coord.as_str(), "1"]));
        let forged_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(forged_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&forged_rumor).is_err());

        // 2. Ordered qty > tracked 30410 inventory (4 > 3) MUST fail closed
        let mut over_qty_tags = build_event_order_tags_v2(&base_input).unwrap();
        over_qty_tags.push(Tag::custom("item", [prod_coord.as_str(), "4"]));
        let over_qty_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(over_qty_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&over_qty_rumor).is_err());

        // 3. Future-dated evidence (`ev.created_at > order.created_at`) MUST fail closed
        let early_order = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_699_999_999))
            .tags(tags.clone())
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&early_order).is_err());

        // 4. Pickup order carrying a `shipping` tag MUST fail closed
        let mut shipped_pickup_tags = tags.clone();
        shipped_pickup_tags.push(Tag::custom("shipping", [format!("30406:{merch_hex}:std")]));
        let shipped_pickup = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(shipped_pickup_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&shipped_pickup).is_err());

        // 5. Wrong marker version (`"2"`) MUST fail closed
        let mut bad_ver_tags: Vec<Tag> = tags
            .iter()
            .filter(|t| t.kind() != WIRE_TAG_OPENMARKETS)
            .cloned()
            .collect();
        bad_ver_tags.push(Tag::custom(
            WIRE_TAG_OPENMARKETS,
            ["event-market-order", "2"],
        ));
        let bad_ver = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(bad_ver_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&bad_ver).is_err());

        // 6. Revoked 3841 causal DAG tip MUST fail closed
        let revoke_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_100))
            .tags([
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-auth", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("p", [merch_hex.clone()]),
                Tag::custom("state", ["revoked"]),
                Tag::custom("seq", ["1"]),
                Tag::custom("auth_parent", [auth_ev.id.to_hex()]),
            ])
            .finalize(&organizer)
            .unwrap();
        let mut revoked_input = base_input.clone();
        revoked_input.auth_grant_event_id = Some(revoke_ev.id.to_hex());
        revoked_input.evidence_events.push(revoke_ev);
        let mut revoked_tags = build_event_order_tags_v2(&revoked_input).unwrap();
        revoked_tags.push(Tag::custom("item", [prod_coord.as_str(), "1"]));
        let revoked_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(revoked_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&revoked_rumor).is_err());

        // 7. Missing 31924 schedule evidence on series-backed roster MUST fail closed
        let mut no_sched_input = base_input.clone();
        no_sched_input.schedule_coordinate = None;
        no_sched_input.schedule_event_id = None;
        no_sched_input
            .evidence_events
            .retain(|ev| ev.id != sched_ev.id);
        let mut no_sched_tags = build_event_order_tags_v2(&no_sched_input).unwrap();
        no_sched_tags.push(Tag::custom("item", [prod_coord.as_str(), "1"]));
        let no_sched_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(no_sched_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&no_sched_rumor).is_err());

        // 8. Digital product on pickup order MUST fail closed
        let dig_prod_ev = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "E-Book")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("beans"),
                Tag::custom("title", ["Digital Beans"]),
                Tag::custom("price", ["10000", "SATS"]),
                Tag::custom("type", ["simple", "digital"]),
            ])
            .finalize(&merchant)
            .unwrap();
        let mut dig_input = base_input;
        dig_input.evidence_events.retain(|ev| ev.id != prod_ev.id);
        dig_input.evidence_events.push(dig_prod_ev);
        let mut dig_tags = build_event_order_tags_v2(&dig_input).unwrap();
        dig_tags.push(Tag::custom("item", [prod_coord.as_str(), "1"]));
        let dig_rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_500))
            .tags(dig_tags)
            .finalize_unsigned(buyer.public_key());
        assert!(parse_event_order_tags(&dig_rumor).is_err());

        // Mismatched expected event ID MUST fail verification
        let raw_json = serde_json::to_string(&roster_ev).unwrap();
        assert!(verify_embedded_evidence_event(&raw_json, Some(&"0".repeat(64))).is_err());
        assert!(verify_embedded_evidence_event(&raw_json, Some(&roster_ev.id.to_hex())).is_ok());
    }
}
