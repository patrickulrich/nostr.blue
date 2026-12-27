//! NIP-17 Commerce Order / Payment Receipt wire helpers (`kind 16` & `kind 17`),
//! Type-5 inline encrypted order chat, causal `reopens` status resolution,
//! and seller triage queues.

use crate::sort::CompactSortExt;
use crate::event::first_tag_value;
use nostr::event::{Tag, UnsignedEvent};
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};

use super::{
    KIND_COMMERCE_ORDER_MESSAGE, KIND_COMMERCE_PAYMENT_RECEIPT, WIRE_TAG_COMMERCE_EXT,
    WIRE_TAG_OPENMARKETS,
};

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

/// Extract the counterparty pubkey from a commerce rumor, handling both incoming
/// rumors (sender != us) AND cross-device self-copies (sender == us, counterparty in `p` tag).
pub fn resolve_commerce_counterparty(
    rumor: &UnsignedEvent,
    our_pubkey_hex: &str,
) -> Option<String> {
    let sender = rumor.pubkey.to_hex();
    if !sender.eq_ignore_ascii_case(our_pubkey_hex) {
        return Some(sender);
    }
    first_tag_value(&rumor.tags, "p")
        .map(|s| s.to_ascii_lowercase())
        .filter(|p| !p.eq_ignore_ascii_case(our_pubkey_hex))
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
    /// `kind 16`, `type = "5"` — Inline encrypted order chat message.
    Message,
    /// `kind 17` — Buyer or merchant payment receipt / proof.
    PaymentReceipt,
    /// Event market organizer/merchant handoff: ready for pickup at future market.
    FutureMarketReady,
    /// Event market handoff revoked / rescheduled.
    FutureMarketRevoked,
    /// Event market item handed out in person.
    FutureMarketHandedOut,
    Unknown,
}

impl OrderMessageKind {
    pub fn from_rumor(rumor: &UnsignedEvent) -> Self {
        if rumor.kind.as_u16() == KIND_COMMERCE_PAYMENT_RECEIPT {
            return Self::PaymentReceipt;
        }
        if rumor.kind.as_u16() != KIND_COMMERCE_ORDER_MESSAGE {
            return Self::Unknown;
        }
        // Check structured commerce extension subtype first for Event Market handoffs
        if let Ok(Some(ext)) = parse_commerce_extension_tag(rumor) {
            match ext.extension_type.as_str() {
                "future_market_ready" => return Self::FutureMarketReady,
                "future_market_revoked" => return Self::FutureMarketRevoked,
                "future_market_handed_out" => return Self::FutureMarketHandedOut,
                _ => {}
            }
        }
        match first_tag_value(&rumor.tags, "type").as_deref().map(str::trim) {
            Some("1") | Some("order") => Self::Order,
            Some("2") | Some("payment_request") => Self::PaymentRequest,
            Some("3") | Some("status_update") => Self::StatusUpdate,
            Some("4") | Some("shipping_update") => Self::ShippingUpdate,
            Some("5") | Some("message") | Some("chat") => Self::Message,
            _ => Self::Unknown,
        }
    }
}

/// Decoded structured commerce extension tag (`[WIRE_TAG_COMMERCE_EXT, "1", type, json]`).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommerceExtension {
    pub extension_type: String,
    pub payload: serde_json::Value,
}

/// Parse and consistency-check an optional structured commerce extension tag on a rumor.
pub fn parse_commerce_extension_tag(
    rumor: &UnsignedEvent,
) -> Result<Option<ParsedCommerceExtension>, String> {
    let Some(tag) = rumor.tags.iter().find(|t| t.kind() == WIRE_TAG_COMMERCE_EXT) else {
        return Ok(None);
    };
    let slice = tag.as_slice();
    let version = slice.get(1).map(|s| s.trim()).unwrap_or_default();
    if version != "1" {
        return Err(format!("Unsupported commerce extension version '{version}'"));
    }
    let extension_type = slice
        .get(2)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or("Missing commerce extension subtype")?;
    let raw_json = slice
        .get(3)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("Missing commerce extension JSON payload")?;
    let payload: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("Invalid commerce extension JSON: {e}"))?;

    // Consistency check: if both `order` tag and JSON `orderId` exist, they must match
    if let (Some(tag_order), Some(json_order)) = (
        first_tag_value(&rumor.tags, "order"),
        payload
            .get("orderId")
            .or_else(|| payload.get("order_id"))
            .and_then(|v| v.as_str()),
    ) && tag_order.trim() != json_order.trim()
    {
        return Err(format!(
            "Commerce extension orderId mismatch ('{json_order}' != '{tag_order}')"
        ));
    }

    Ok(Some(ParsedCommerceExtension {
        extension_type,
        payload,
    }))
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

/// Resolve the effective order status across chronological status transitions,
/// honoring causal `["reopens", cancel_event_id]` overrides so merchants can
/// cleanly undo an accidental cancellation back to its pre-cancel status.
pub fn resolve_causal_order_status(transitions: &[StatusTransitionRecord]) -> Option<String> {
    if transitions.is_empty() {
        return None;
    }
    let mut ordered: Vec<&StatusTransitionRecord> = transitions.iter().collect();
    ordered.sort_compact_by(|a, b| (a.timestamp, &a.event_id).cmp(&(b.timestamp, &b.event_id)));

    let mut current: Option<String> = None;
    let mut pre_cancel_by_event: std::collections::HashMap<&str, String> =
        std::collections::HashMap::new();

    for t in ordered {
        let status_norm = t.status.trim().to_ascii_lowercase();
        if let Some(reopened_id) = t.reopens_event_id.as_deref().map(str::trim)
            && !reopened_id.is_empty()
        {
            if !status_norm.is_empty() && !matches!(status_norm.as_str(), "cancelled" | "canceled")
            {
                current = Some(status_norm);
            } else if let Some(prev) = pre_cancel_by_event.get(reopened_id) {
                current = Some(prev.clone());
            } else {
                current = Some("pending".to_string());
            }
            continue;
        }

        if matches!(status_norm.as_str(), "cancelled" | "canceled") {
            let prev = current.clone().unwrap_or_else(|| "pending".to_string());
            pre_cancel_by_event.insert(t.event_id.as_str(), prev);
            current = Some("cancelled".to_string());
        } else if !status_norm.is_empty() {
            current = Some(status_norm);
        }
    }
    current
}

/// Build tags for an inline Kind-16 Type-5 encrypted order chat message.
pub fn build_order_chat_tags(
    order_id: &str,
    counterparty_pubkey: &str,
    subject: Option<&str>,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("order", vec![order_id.to_string()]),
        Tag::custom("type", vec!["5".to_string()]),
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

/// Build tags for a Kind-16 Type-3 status update that causally reopens a prior
/// cancellation (`["reopens", cancel_event_id]`).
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
        Tag::custom("reopens", vec![cancel_event_id.trim().to_ascii_lowercase()]),
        Tag::custom("subject", vec![format!("Order {order_id} reopened")]),
    ];
    if let Ok(pk) = PublicKey::from_hex(counterparty_pubkey.trim()) {
        tags.push(Tag::public_key(pk));
    }
    tags
}

/// Build Open Markets v2 Event Market pickup tags attached to a Kind-16 order rumor.
pub fn build_event_order_tags(
    market_coord: &str,
    market_event_id: &str,
    occurrence_coord: &str,
    occurrence_event_id: &str,
    auth_grant_id: Option<&str>,
    assignments: &[(String, String, String)],
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom(
            WIRE_TAG_OPENMARKETS,
            vec!["event-market-order".to_string(), "1".to_string()],
        ),
        Tag::custom(
            "event_market",
            vec![market_coord.to_string(), market_event_id.to_string()],
        ),
        Tag::custom(
            "event_occurrence",
            vec![occurrence_coord.to_string(), occurrence_event_id.to_string()],
        ),
        Tag::custom("fulfillment", vec!["pickup".to_string()]),
    ];
    if let Some(grant) = auth_grant_id.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("event_auth", vec![grant.to_string()]));
    }
    for (prod_coord, assign_coord, assign_id) in assignments {
        tags.push(Tag::custom(
            "event_assignment",
            vec![
                prod_coord.clone(),
                assign_coord.clone(),
                assign_id.clone(),
            ],
        ));
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeUnsignedEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind};

    #[test]
    fn test_order_chat_type_5_and_dm_isolation() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let tags = build_order_chat_tags("ord-123", &merchant.public_key().to_hex(), None);
        let rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "Running 10m late")
            .tags(tags)
            .finalize_unsigned(buyer.public_key());

        assert!(is_commerce_rumor(&rumor));
        assert_eq!(OrderMessageKind::from_rumor(&rumor), OrderMessageKind::Message);
        assert_eq!(
            resolve_commerce_counterparty(&rumor, &buyer.public_key().to_hex()).as_deref(),
            Some(merchant.public_key().to_hex().as_str())
        );
    }

    #[test]
    fn test_causal_reopen_restores_pre_cancel_status() {
        let resolved = resolve_causal_order_status(&[
            StatusTransitionRecord {
                event_id: "e1".into(),
                timestamp: 100,
                status: "paid".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: "e2".into(),
                timestamp: 200,
                status: "cancelled".into(),
                reopens_event_id: None,
            },
            StatusTransitionRecord {
                event_id: "e3".into(),
                timestamp: 300,
                status: "".into(),
                reopens_event_id: Some("e2".into()),
            },
        ]);
        assert_eq!(resolved.as_deref(), Some("paid"));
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
    fn test_commerce_extension_order_id_consistency_guard() {
        let buyer = Keys::generate();
        let rumor = EventBuilder::new(Kind::Custom(KIND_COMMERCE_ORDER_MESSAGE), "")
            .tags(vec![
                Tag::custom("order", vec!["ord-1".to_string()]),
                Tag::custom(
                    WIRE_TAG_COMMERCE_EXT,
                    vec![
                        "1".to_string(),
                        "future_market_ready".to_string(),
                        r#"{"orderId":"ord-2"}"#.to_string(),
                    ],
                ),
            ])
            .finalize_unsigned(buyer.public_key());
        assert!(parse_commerce_extension_tag(&rumor).is_err());
    }
}
