//! Order sync & incoming rumor ingestion:
//! - Durably persists every validated NIP-17 commerce rumor (`kind 16`, `kind 17`,
//!   and `kind 14` order chat) in `ShopDatabase` keyed by composite
//!   `(order_id, buyer_pubkey, merchant_pubkey)` + `rumor_id` (`P1-25`, `P1-154`).
//! - Deterministically projects order state in `(created_at, rumor_id)` chronological
//!   order so out-of-order payment receipts, causal `reopens`, and Event Market
//!   `future_market_*` handoff rumors never get permanently dropped.
//! - Enforces strict two-party participant checks (`validate_commerce_participants`),
//!   Type-2 BOLT11 validation & updated-amount review (`P1-114`), URL sanitization
//!   (`P1-28`), ScruplePay settlement handling (`P1-27`), causal `reopens` & terminal
//!   guards (`P1-153`), per-order verification mutex & cancelled-order claim guard
//!   (`P1-155`), and paginated catch-up sync without a hard 100-wrap cap (`P1-156`).

use nostrblue_protocol::CompactSortExt;
use super::codec::{
    build_order_message_wire_parts, build_seller_shipping_rates, canonical_payment_medium,
    canonicalize_shipping_coord, compute_authoritative_seller_total,
    has_oversized_commerce_ext_tag, has_v2_event_order_tags, is_bolt11_string,
    is_placeholder_payment_reference, is_valid_scruplepay_settled_proof, order_verify_mutex,
    parse_order_encrypted_file_rumor, parse_order_message_from_rumor,
    validate_type2_bolt11_invoice, validate_type2_payment_reference_for_asset,
    verify_incoming_seller_payment, OrderEncryptedFileDelivery, OrderMessageContent,
    OrderReturnRequestRecord, ReturnRequestKind, ReturnRequestResolution, SellerPriceError,
    SellerTotalBreakdown, SellerTotalContext,
};
use super::*;
use crate::stores::shop_database::{
    composite_order_key, composite_order_key_for_order, sort_order_rumors_chronologically,
    PersistedOrderRumor,
};
use crate::utils::event::first_tag_value;
use crate::utils::nip99::{
    sanitize_commerce_http_url, OrderChatEntry, OrderMessageKind, OrderTimelineEntry,
};
use nostrblue_protocol::nip99_commerce::{
    is_valid_nostr_event_id_hex, parse_commerce_extension_tag, parse_commerce_payment_tags,
    parse_coord_parts, parse_event_order_tags, parse_future_market_handoff_rumor,
    parse_kind14_order_chat_subject, resolve_causal_order_status_detailed,
    validate_commerce_participants, CausalOrderStatusResolution, FutureMarketHandoffKind,
    StatusTransitionRecord, KIND_COMMERCE_CHAT,
};

/// Guard set of gift-wrap IDs currently being ingested so concurrent duplicate callbacks
/// do not race while `PROCESSED_ORDER_EVENTS` waits for durable persistence to succeed.
static IN_FLIGHT_ORDER_WRAPS: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// Seller-side organizer fee verification & proof record keyed by composite order key.
/// Deterministically recomputed whenever persisted order rumors are projected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SellerOrganizerFeeRecord {
    pub expected_sats: u64,
    pub reported_sats: Option<u64>,
    pub proof: Option<String>,
    pub verified: bool,
    pub warning: Option<String>,
}

const MAX_SELLER_ORGANIZER_FEE_RECORDS: usize = 512;

static SELLER_ORGANIZER_FEE_RECORDS: std::sync::LazyLock<
    std::sync::Mutex<lru::LruCache<String, SellerOrganizerFeeRecord>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(lru::LruCache::new(
        std::num::NonZeroUsize::new(MAX_SELLER_ORGANIZER_FEE_RECORDS)
            .expect("non-zero organizer fee cache capacity"),
    ))
});

/// Look up the seller-side organizer fee verification record for `order`, if any.
pub fn get_order_organizer_fee_record(order: &ShopOrder) -> Option<SellerOrganizerFeeRecord> {
    let key = composite_order_key_for_order(order);
    SELLER_ORGANIZER_FEE_RECORDS
        .lock()
        .ok()
        .and_then(|mut map| map.get(&key).cloned())
}

fn record_seller_organizer_fee(order_key: &str, record: SellerOrganizerFeeRecord) {
    if let Ok(mut map) = SELLER_ORGANIZER_FEE_RECORDS.lock() {
        map.put(order_key.to_string(), record);
    }
}

/// Clear all seller-side organizer fee verification records, encrypted file projections,
/// and structured return/refund/exchange projections (called on logout via `shop_store::clear_caches`).
pub(super) fn clear_organizer_fee_records() {
    SELLER_ORGANIZER_FEE_RECORDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ORDER_ENCRYPTED_FILES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ORDER_RETURN_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

static ORDER_ENCRYPTED_FILES: std::sync::LazyLock<
    std::sync::Mutex<lru::LruCache<String, Vec<OrderEncryptedFileDelivery>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(lru::LruCache::new(
        std::num::NonZeroUsize::new(MAX_SELLER_ORGANIZER_FEE_RECORDS)
            .expect("non-zero encrypted files cache capacity"),
    ))
});

/// Look up projected NIP-17 `kind:15` encrypted digital-goods files delivered for `order`.
pub fn get_order_encrypted_files(order: &ShopOrder) -> Vec<OrderEncryptedFileDelivery> {
    let key = composite_order_key_for_order(order);
    ORDER_ENCRYPTED_FILES
        .lock()
        .ok()
        .and_then(|mut map| map.get(&key).cloned())
        .unwrap_or_default()
}

pub(super) fn record_order_encrypted_file(
    order_key: &str,
    delivery: OrderEncryptedFileDelivery,
) {
    if let Ok(mut map) = ORDER_ENCRYPTED_FILES.lock() {
        let mut list = map.get(order_key).cloned().unwrap_or_default();
        if !list
            .iter()
            .any(|existing| existing.rumor_id == delivery.rumor_id)
        {
            list.push(delivery);
        }
        map.put(order_key.to_string(), list);
    }
}

fn set_order_encrypted_files(order_key: &str, files: Vec<OrderEncryptedFileDelivery>) {
    if let Ok(mut map) = ORDER_ENCRYPTED_FILES.lock() {
        if files.is_empty() {
            map.pop(order_key);
        } else {
            map.put(order_key.to_string(), files);
        }
    }
}

static ORDER_RETURN_REQUESTS: std::sync::LazyLock<
    std::sync::Mutex<lru::LruCache<String, OrderReturnRequestRecord>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(lru::LruCache::new(
        std::num::NonZeroUsize::new(MAX_SELLER_ORGANIZER_FEE_RECORDS)
            .expect("non-zero return requests cache capacity"),
    ))
});

/// Look up the structured return/refund/exchange request & merchant review status for `order`.
pub fn get_order_return_request(order: &ShopOrder) -> Option<OrderReturnRequestRecord> {
    let key = composite_order_key_for_order(order);
    ORDER_RETURN_REQUESTS
        .lock()
        .ok()
        .and_then(|mut map| map.get(&key).cloned())
}

pub(super) fn record_order_return_request(order_key: &str, record: OrderReturnRequestRecord) {
    if let Ok(mut map) = ORDER_RETURN_REQUESTS.lock() {
        map.put(order_key.to_string(), record);
    }
}

/// Returns `true` if `proof` matches a structured Lightning settlement proof format
/// emitted for organizer fees (64-hex preimage, or `nwc_settled:`/`spark_settled:`/
/// `manual_settled:` followed by a 64-hex payment hash).
pub(super) fn is_valid_organizer_fee_proof_format(proof: &str) -> bool {
    let trimmed = proof.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if let Some(hash) = trimmed
        .strip_prefix("nwc_settled:")
        .or_else(|| trimmed.strip_prefix("spark_settled:"))
        .or_else(|| trimmed.strip_prefix("manual_settled:"))
    {
        return hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Outcome of seller-side organizer fee verification against the Event Market roster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SellerOrganizerFeeCheck {
    NotRequired,
    Verified {
        expected_sats: u64,
        reported_sats: u64,
        proof: String,
    },
    Unverified {
        expected_sats: u64,
        reason: String,
    },
}

/// Convert an Event Market order's authorized **product-plus-shipping** total (no fee-on-fee;
/// pickup orders have `shipping == 0`) from its settlement asset into BTC satoshis (`W1-P1-17`).
pub(super) fn convert_order_total_to_sats_for_organizer_fee(
    order_asset: crate::services::payments::asset::PaymentAsset,
    commerce_total_minor: u64,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> std::result::Result<u64, String> {
    use crate::services::payments::asset::PaymentAsset;
    match order_asset {
        PaymentAsset::BtcSats => Ok(commerce_total_minor),
        PaymentAsset::BchSats => nostrblue_protocol::nip99_commerce::convert_shipping_minor_exact(
            commerce_total_minor,
            "BCH-SAT",
            "SATS",
            rates,
        )
        .map_err(|_| {
            "Live BTC/BCH FX rates unavailable to verify Event Market organizer fee".to_string()
        }),
        PaymentAsset::ScrupleGrains => {
            nostrblue_protocol::nip99_commerce::convert_shipping_minor_exact(
                commerce_total_minor,
                "GRAINS",
                "SATS",
                rates,
            )
            .map_err(|_| {
                "Live BTC/Scruple FX rates unavailable to verify Event Market organizer fee"
                    .to_string()
            })
        }
    }
}

/// Asset-aware seller-side Event Market organizer fee verifier (`W1-P1-17`):
/// - Computes fees over the canonical **product-plus-shipping** total (no fee-on-fee).
/// - Returns `NotRequired` cleanly for fee-free markets across ALL assets (even offline).
/// - Fails closed (`Unverified`) on malformed fee metadata, future-dated rosters, expired
///   active fees (`order_created_at >= expires_at`), or missing FX rates for BCH/Scruple
///   orders on active-fee markets.
pub(super) fn verify_seller_organizer_fee_for_asset(
    order_asset: crate::services::payments::asset::PaymentAsset,
    commerce_total_minor: u64,
    roster: &nostrblue_protocol::nip99_commerce::EventMarketRoster,
    order_created_at: u64,
    claimed_fee_sats: Option<u64>,
    claimed_fee_proof: Option<&str>,
    rates: &nostrblue_protocol::nip99_commerce::ShippingPricingRates,
) -> SellerOrganizerFeeCheck {
    if roster.organizer_fee_malformed {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: 0,
            reason: "Event market declares malformed organizer fee terms".to_string(),
        };
    }
    if roster.created_at > order_created_at {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: 0,
            reason: format!(
                "Event market roster created_at ({}) is in the future (now={order_created_at})",
                roster.created_at
            ),
        };
    }
    let Some(ref fee) = roster.organizer_fee else {
        return SellerOrganizerFeeCheck::NotRequired;
    };
    if !fee.is_active() {
        return SellerOrganizerFeeCheck::NotRequired;
    }
    if fee.is_expired_at(order_created_at) {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: 0,
            reason: "Event market organizer fee terms have expired".to_string(),
        };
    }
    let commerce_total_sats =
        match convert_order_total_to_sats_for_organizer_fee(order_asset, commerce_total_minor, rates)
        {
            Ok(sats) => sats,
            Err(reason) => {
                return SellerOrganizerFeeCheck::Unverified {
                    expected_sats: 0,
                    reason,
                };
            }
        };
    verify_seller_organizer_fee(
        commerce_total_sats,
        roster,
        order_created_at,
        claimed_fee_sats,
        claimed_fee_proof,
    )
}

/// Verify buyer-reported `organizer_fee_sats` and `organizer_fee_proof` against the
/// Event Market roster's fee terms at `order_created_at` (failing closed on malformed
/// fee metadata, future-dated rosters, expired active fees, underpayment, or invalid proof).
pub(super) fn verify_seller_organizer_fee(
    order_subtotal_sats: u64,
    roster: &nostrblue_protocol::nip99_commerce::EventMarketRoster,
    order_created_at: u64,
    claimed_fee_sats: Option<u64>,
    claimed_fee_proof: Option<&str>,
) -> SellerOrganizerFeeCheck {
    let expected = match nostrblue_protocol::nip99_commerce::calculate_organizer_fee_sats_for_roster_at(
        order_subtotal_sats,
        roster,
        order_created_at,
    ) {
        Ok(sats) => sats,
        Err(reason) => {
            return SellerOrganizerFeeCheck::Unverified {
                expected_sats: 0,
                reason,
            };
        }
    };
    if expected == 0 {
        if roster
            .organizer_fee
            .as_ref()
            .is_some_and(|f| f.is_active() && f.is_expired_at(order_created_at))
        {
            return SellerOrganizerFeeCheck::Unverified {
                expected_sats: 0,
                reason: "Event Market organizer fee terms expired before order creation".into(),
            };
        }
        return SellerOrganizerFeeCheck::NotRequired;
    }
    let Some(reported) = claimed_fee_sats else {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: expected,
            reason: format!("Missing required Event Market organizer fee ({expected} sats)"),
        };
    };
    if reported < expected {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: expected,
            reason: format!(
                "Buyer reported organizer fee {reported} sats, below required {expected} sats"
            ),
        };
    }
    let Some(proof) = claimed_fee_proof.map(str::trim).filter(|s| !s.is_empty()) else {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: expected,
            reason: format!(
                "Missing organizer fee settlement proof for required {expected} sats fee"
            ),
        };
    };
    if !is_valid_organizer_fee_proof_format(proof) {
        return SellerOrganizerFeeCheck::Unverified {
            expected_sats: expected,
            reason: format!(
                "Invalid organizer fee settlement proof format for required {expected} sats fee"
            ),
        };
    }
    SellerOrganizerFeeCheck::Verified {
        expected_sats: expected,
        reported_sats: reported,
        proof: proof.to_string(),
    }
}

/// Returns `true` if `event_id` is a legacy synthetic local placeholder ID rather than
/// a deterministic 64-hex Nostr rumor ID (`CM-ORD-10`).
fn is_synthetic_local_event_id(event_id: &str) -> bool {
    let trimmed = event_id.trim();
    if trimmed.is_empty() || is_valid_nostr_event_id_hex(trimmed) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "chat:",
        "status:",
        "created:",
        "receipt:",
        "shipping:",
        "payment:",
        "cancel:",
        "reopen:",
        "handoff:",
        "base:",
        "base_verified:",
        "local:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn timeline_entries_semantically_match(a: &OrderTimelineEntry, b: &OrderTimelineEntry) -> bool {
    if a.kind != b.kind || !a.actor_pubkey.eq_ignore_ascii_case(&b.actor_pubkey) {
        return false;
    }
    if a.timestamp.abs_diff(b.timestamp) > 120 {
        return false;
    }
    if a.kind == OrderMessageKind::StatusUpdate {
        match (a.status.as_deref(), b.status.as_deref()) {
            (Some(sa), Some(sb)) => sa.trim().eq_ignore_ascii_case(sb.trim()),
            _ => true,
        }
    } else {
        true
    }
}

pub(super) fn push_timeline_entry(order: &mut ShopOrder, entry: OrderTimelineEntry) {
    if !entry.event_id.is_empty()
        && order
            .timeline
            .iter()
            .any(|e| e.event_id.eq_ignore_ascii_case(&entry.event_id))
    {
        return;
    }
    if is_valid_nostr_event_id_hex(&entry.event_id) {
        // Reconcile/upgrade any legacy synthetic local entry matching this real rumor ID
        // so relay self-copy ingestion never creates duplicate timeline rows (`CM-ORD-10`).
        if let Some(existing) = order.timeline.iter_mut().find(|e| {
            is_synthetic_local_event_id(&e.event_id)
                && timeline_entries_semantically_match(e, &entry)
        }) {
            *existing = entry;
            order.timeline.sort_compact_by(|a, b| {
                a.timestamp
                    .cmp(&b.timestamp)
                    .then_with(|| a.event_id.cmp(&b.event_id))
            });
            return;
        }
    } else if is_synthetic_local_event_id(&entry.event_id)
        && order.timeline.iter().any(|e| {
            is_valid_nostr_event_id_hex(&e.event_id)
                && timeline_entries_semantically_match(e, &entry)
        })
    {
        return;
    }
    order.timeline.push(entry);
    order.timeline.sort_compact_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
}

pub(super) fn push_chat_entry(order: &mut ShopOrder, entry: OrderChatEntry) {
    if !entry.event_id.is_empty()
        && order
            .chat_messages
            .iter()
            .any(|m| m.event_id.eq_ignore_ascii_case(&entry.event_id))
    {
        return;
    }
    if is_valid_nostr_event_id_hex(&entry.event_id) {
        // Upgrade legacy synthetic `"chat:..."` entry in place on relay self-copy sync (`CM-ORD-10`).
        if let Some(existing) = order.chat_messages.iter_mut().find(|m| {
            is_synthetic_local_event_id(&m.event_id)
                && m.sender_pubkey.eq_ignore_ascii_case(&entry.sender_pubkey)
                && m.body.trim() == entry.body.trim()
                && m.timestamp.abs_diff(entry.timestamp) <= 120
        }) {
            existing.event_id = entry.event_id;
            existing.timestamp = entry.timestamp;
            order.chat_messages.sort_compact_by(|a, b| {
                a.timestamp
                    .cmp(&b.timestamp)
                    .then_with(|| a.event_id.cmp(&b.event_id))
            });
            return;
        }
    } else if is_synthetic_local_event_id(&entry.event_id)
        && order.chat_messages.iter().any(|m| {
            is_valid_nostr_event_id_hex(&m.event_id)
                && m.sender_pubkey.eq_ignore_ascii_case(&entry.sender_pubkey)
                && m.body.trim() == entry.body.trim()
                && m.timestamp.abs_diff(entry.timestamp) <= 120
        })
    {
        return;
    }
    order.chat_messages.push(entry);
    order.chat_messages.sort_compact_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
}

/// Deterministic staging key for rumors (e.g. Kind-17 receipt or Type-2/3/4 update) that
/// arrive before Type-1 `OrderCreation` establishes which party is buyer vs. merchant.
fn pending_order_key(order_id: &str, pk_a: &str, pk_b: &str) -> String {
    let a = pk_a.trim().to_ascii_lowercase();
    let b = pk_b.trim().to_ascii_lowercase();
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    format!("pending:{lo}:{hi}:{}", order_id.trim())
}

/// Deterministic staging key for Merchant↔Organizer `future_market_*` rumors that arrive
/// before the corresponding order carrying `pickup_claim_ref` is persisted locally.
fn claim_staging_key(claim_ref: &str) -> String {
    format!("claim:{}", claim_ref.trim().to_ascii_lowercase())
}

/// Resolve the causal status state (effective status, `pre_cancel_status`, and active
/// cancellation's real 64-hex event ID) from an order's timeline (`P1-153`).
pub fn resolve_order_causal_status(order: &ShopOrder) -> Option<CausalOrderStatusResolution> {
    let transitions: Vec<StatusTransitionRecord> = order
        .timeline
        .iter()
        .filter_map(|entry| {
            let status = match entry.kind {
                OrderMessageKind::Order => Some("pending".to_string()),
                OrderMessageKind::PaymentReceipt => entry
                    .status
                    .as_deref()
                    .filter(|s| s.eq_ignore_ascii_case("confirmed") || s.eq_ignore_ascii_case("paid"))
                    .map(|s| s.to_ascii_lowercase()),
                OrderMessageKind::StatusUpdate => {
                    let st = entry.status.as_deref()?.trim().to_ascii_lowercase();
                    if matches!(
                        st.as_str(),
                        "refund_requested" | "refund_accepted" | "refund_declined"
                    ) {
                        return None;
                    }
                    Some(st)
                }
                OrderMessageKind::ShippingUpdate => entry
                    .status
                    .as_deref()
                    .filter(|s| s.eq_ignore_ascii_case("completed"))
                    .map(|s| s.to_ascii_lowercase()),
                OrderMessageKind::FutureMarketHandedOut => Some("completed".to_string()),
                _ => None,
            }?;
            Some(StatusTransitionRecord {
                event_id: entry.event_id.clone(),
                timestamp: entry.timestamp,
                status,
                reopens_event_id: entry.reopens_event_id.clone(),
            })
        })
        .collect();
    resolve_causal_order_status_detailed(&transitions)
}

/// Inspect `order.timeline` for an unacknowledged merchant Type-2 PaymentRequest that
/// requests a different total than the order's current minor amount (`P1-114`).
///
/// Returns `Some((requested_minor, unit))` until the buyer explicitly approves the updated
/// total (which appends an `"accepted_amount:<minor>:<unit>"` marker and updates `order.amount_*`).
pub fn pending_type2_amount_update(order: &ShopOrder) -> Option<(u64, String)> {
    let current_minor = if order.is_scruple() {
        order.amount_grains.unwrap_or(0)
    } else if order.is_bch() {
        order.amount_bch_sats.unwrap_or(0)
    } else {
        order.amount_sats
    };
    let mut latest_proposal: Option<(u64, String)> = None;
    for entry in &order.timeline {
        let Some(status) = entry.status.as_deref() else {
            continue;
        };
        if let Some(rest) = status.strip_prefix("updated_amount:")
            && let Some((amt_str, unit)) = rest.split_once(':')
            && let Ok(amt) = amt_str.parse::<u64>()
            && amt > 0
        {
            latest_proposal = Some((amt, unit.to_string()));
        } else if let Some(rest) = status.strip_prefix("accepted_amount:")
            && let Some((amt_str, unit)) = rest.split_once(':')
            && let Ok(amt) = amt_str.parse::<u64>()
            && latest_proposal
                .as_ref()
                .is_some_and(|(p_amt, p_unit)| *p_amt == amt && p_unit == unit)
        {
            latest_proposal = None;
        }
    }
    latest_proposal.filter(|(amt, _)| *amt != current_minor)
}

/// Return the currently active 64-hex `future_market_ready` rumor ID for an Event Market
/// order (needed when building `future_market_revoked` / `future_market_handed_out`).
pub fn active_future_market_ready_event_id(order: &ShopOrder) -> Option<String> {
    let mut active: Option<String> = None;
    for entry in &order.timeline {
        match entry.kind {
            OrderMessageKind::FutureMarketReady => {
                if is_valid_nostr_event_id_hex(&entry.event_id) {
                    active = Some(entry.event_id.to_ascii_lowercase());
                }
            }
            OrderMessageKind::FutureMarketRevoked | OrderMessageKind::FutureMarketHandedOut => {
                active = None;
            }
            _ => {}
        }
    }
    active
}

/// Durably append an outbound or inbound rumor to `ShopDatabase`'s per-order rumor log
/// so deterministic chronological projection works identically across restarts even if
/// the sender has no Kind-10050 self-copy relays.
pub(super) async fn persist_local_order_rumor(
    order_key: &str,
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
    rumor: &nostr::event::UnsignedEvent,
) {
    let db = if dioxus::core::Runtime::try_current().is_some() {
        super::ensure_shop_db_for_current_account().await.ok()
    } else {
        None
    };
    let Some(db) = db else {
        return;
    };
    let mut owned = rumor.clone();
    owned.ensure_id();
    let Some(rid) = owned.id.map(|id| id.to_hex().to_ascii_lowercase()) else {
        return;
    };
    let Ok(rumor_json) = serde_json::to_string(&owned) else {
        return;
    };
    let record = PersistedOrderRumor {
        order_key: order_key.to_string(),
        order_id: order_id.to_string(),
        buyer_pubkey: buyer_pubkey.trim().to_ascii_lowercase(),
        merchant_pubkey: merchant_pubkey.trim().to_ascii_lowercase(),
        rumor_id: rid,
        created_at: owned.created_at.as_secs(),
        sender_pubkey: owned.pubkey.to_hex().to_ascii_lowercase(),
        kind: owned.kind.as_u16(),
        rumor_json,
    };
    if let Err(e) = db.save_order_rumor(&record).await {
        log::warn!("Failed to persist local order rumor for {order_key}: {e}");
    }
}

/// Decode a Kind-16 order rumor with strict `WIRE_TAG_COMMERCE_EXT` and Open Markets v2
/// `event_market` embedded-evidence verification (`P1-152`, `P1-163`, `P1-28`).
fn decode_validated_kind16_rumor(rumor: &nostr::event::UnsignedEvent) -> Option<OrderMessageContent> {
    if rumor.kind.as_u16() != KIND_ORDER_MESSAGE {
        return None;
    }
    if has_oversized_commerce_ext_tag(rumor) {
        return None;
    }
    if parse_commerce_extension_tag(rumor).is_err() {
        return None;
    }
    if has_v2_event_order_tags(rumor) && !matches!(parse_event_order_tags(rumor), Ok(Some(_))) {
        return None;
    }
    let has_type_tag = rumor
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"));
    if has_type_tag {
        // Always parse through `parse_order_message_from_rumor` when a `type` tag is present
        // so tag-vs-JSON consistency, URL sanitization, shipping canonicalization, and
        // payment-tag extraction all run consistently.
        parse_order_message_from_rumor(rumor).or_else(|| {
            let mut msg = serde_json::from_str::<OrderMessageContent>(&rumor.content).ok()?;
            let tag_oid = first_tag_value(&rumor.tags, "order").unwrap_or_default();
            if !tag_oid.is_empty() && msg.order_id != tag_oid {
                return None;
            }
            sanitize_order_message_payload(&mut msg);
            Some(msg)
        })
    } else {
        let mut msg = serde_json::from_str::<OrderMessageContent>(&rumor.content)
            .ok()
            .or_else(|| parse_order_message_from_rumor(rumor))?;
        sanitize_order_message_payload(&mut msg);
        Some(msg)
    }
}

fn sanitize_order_message_payload(msg: &mut OrderMessageContent) {
    let Some(obj) = msg.payload.as_object_mut() else {
        return;
    };
    for url_key in ["download_url", "tracking_url"] {
        if let Some(raw) = obj.get(url_key).and_then(|v| v.as_str()).map(str::to_string) {
            match sanitize_commerce_http_url(&raw) {
                Some(clean) => {
                    obj.insert(url_key.into(), clean.into());
                }
                None => {
                    obj.remove(url_key);
                }
            }
        }
    }
    if let Some(ship) = obj
        .get("shipping_option")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    {
        let canon = canonicalize_shipping_coord(&ship);
        if canon.is_empty() {
            obj.remove("shipping_option");
        } else {
            obj.insert("shipping_option".into(), canon.into());
        }
    }
}

/// Payment proof discovered during deterministic projection that needs serialized
/// asynchronous verification under `order_verify_mutex(&order_key)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingSellerPaymentProof {
    pub rumor_id: String,
    pub timestamp: u64,
    pub actor_pubkey: String,
    pub method: Option<String>,
    pub proof: String,
    pub is_kind17: bool,
    pub receipt_note: Option<String>,
}

/// Verify strict two-party counterparty binding on a Kind-17 `PaymentReceipt` rumor:
/// requires strictly one `p` tag and exact directed match `{sender, p} == {buyer, merchant}`
/// (`buyer -> merchant` or `merchant -> buyer`) so receipts addressed to/from an unrelated
/// pubkey can never attach to the order (`CM-ORD-11`).
fn verify_kind17_counterparty(
    rumor: &nostr::event::UnsignedEvent,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> bool {
    let sender = rumor.pubkey.to_hex().to_ascii_lowercase();
    let p_tags: Vec<String> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.as_slice().get(1))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if p_tags.len() != 1 {
        return false;
    }
    let recipient = &p_tags[0];
    let buyer = buyer_pubkey.trim().to_ascii_lowercase();
    let merchant = merchant_pubkey.trim().to_ascii_lowercase();
    if buyer.is_empty() || merchant.is_empty() {
        return false;
    }
    (sender == buyer && recipient.as_str() == merchant.as_str())
        || (sender == merchant && recipient.as_str() == buyer.as_str())
}

/// Validate the Kind-17 `["amount", ...]` (and optional `["currency", ...]`) tag against
/// the order's expected asset and total. Rejects missing, malformed, zero, wrong-currency,
/// or mismatched amounts (`CM-ORD-11`).
fn validate_kind17_amount_tag(
    rumor: &nostr::event::UnsignedEvent,
    order: &ShopOrder,
) -> std::result::Result<u64, String> {
    let amount_tag = rumor
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("amount"))
        .ok_or_else(|| "Missing required 'amount' tag on Kind-17 receipt".to_string())?;
    let slice = amount_tag.as_slice();
    let raw_amt = slice
        .get(1)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Empty 'amount' tag on Kind-17 receipt".to_string())?;
    let amount = raw_amt
        .parse::<u64>()
        .map_err(|_| format!("Malformed 'amount' tag '{raw_amt}' on Kind-17 receipt"))?;
    if amount == 0 {
        return Err("Zero 'amount' tag on Kind-17 receipt".to_string());
    }

    let unit_opt = first_tag_value(&rumor.tags, "currency")
        .or_else(|| slice.get(2).cloned())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    if order.is_scruple() {
        if let Some(ref u) = unit_opt
            && !matches!(u.as_str(), "grains" | "grain" | "xsl")
        {
            return Err(format!(
                "Kind-17 receipt currency '{u}' mismatches Scruple order"
            ));
        }
        if let Some(expected) = order.amount_grains.filter(|&v| v > 0)
            && amount != expected
        {
            return Err(format!(
                "Kind-17 receipt amount {amount} grains != expected {expected} grains"
            ));
        }
    } else if order.is_bch() {
        if let Some(ref u) = unit_opt
            && !matches!(u.as_str(), "bch-sat" | "bch_sat" | "bch")
        {
            return Err(format!(
                "Kind-17 receipt currency '{u}' mismatches BCH order"
            ));
        }
        if let Some(expected) = order.amount_bch_sats.filter(|&v| v > 0)
            && amount != expected
        {
            return Err(format!(
                "Kind-17 receipt amount {amount} bch-sat != expected {expected} bch-sat"
            ));
        }
    } else {
        if let Some(ref u) = unit_opt
            && !matches!(u.as_str(), "sat" | "sats" | "btc")
        {
            return Err(format!(
                "Kind-17 receipt currency '{u}' mismatches BTC order"
            ));
        }
        if order.amount_sats > 0 && amount != order.amount_sats {
            return Err(format!(
                "Kind-17 receipt amount {amount} sats != expected {} sats",
                order.amount_sats
            ));
        }
    }
    Ok(amount)
}

fn append_receipt_note(base: &str, note: Option<&str>) -> String {
    match note.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => format!("{base} — {n}"),
        None => base.to_string(),
    }
}

/// Deterministic projection output for a single scoped order.
#[derive(Clone, Debug)]
pub(super) struct ProjectedOrderOutcome {
    pub order: ShopOrder,
    pub pending_seller_proofs: Vec<PendingSellerPaymentProof>,
}

fn extract_type2_requested_amount(
    order: &ShopOrder,
    payload: &serde_json::Value,
) -> Option<(u64, &'static str)> {
    if order.is_scruple() {
        payload
            .get("amount_grains")
            .and_then(|v| v.as_u64())
            .filter(|&v| v > 0)
            .map(|v| (v, "grains"))
    } else if order.is_bch() {
        payload
            .get("amount_bch_sats")
            .and_then(|v| v.as_u64())
            .filter(|&v| v > 0)
            .map(|v| (v, "bch-sat"))
    } else {
        payload
            .get("amount_sats")
            .and_then(|v| v.as_u64())
            .filter(|&v| v > 0)
            .map(|v| (v, "sat"))
    }
}

fn order_current_minor_amount(order: &ShopOrder) -> u64 {
    if order.is_scruple() {
        order.amount_grains.unwrap_or(0)
    } else if order.is_bch() {
        order.amount_bch_sats.unwrap_or(0)
    } else {
        order.amount_sats
    }
}

fn map_causal_status_to_enum(status: &str) -> OrderStatus {
    match status.trim().to_ascii_lowercase().as_str() {
        "confirmed" | "paid" => OrderStatus::Confirmed,
        "processing" | "shipped" | "ready_for_pickup" => OrderStatus::Processing,
        "completed" | "complete" | "delivered" => OrderStatus::Completed,
        "cancelled" | "canceled" => OrderStatus::Cancelled,
        _ => OrderStatus::Pending,
    }
}

/// Pure, deterministic order projection over a scoped order's persisted rumor log sorted
/// by `(created_at, rumor_id)`.
///
/// Guarantees:
/// - Out-of-order Kind-17 receipts, Type-2 requests, causal `reopens`, and `future_market_*`
///   handoffs converge identically regardless of relay delivery order (`P1-25`).
/// - Strict two-party participant validation (`validate_commerce_participants`) on every rumor (`P1-154`).
/// - Buyer-local `pickup_claim_secret`, `pickup_claim_ref`, `pickup_receipt_commitment`, and
///   `pickup_claim_code` are NEVER wiped by self-copy merges (`P1-164`).
/// - Seller order-creation/invoice-time totals and `price_unverified` are preserved from
///   `existing_base` so replay never drifts against later live FX rates (`P1-155`).
/// - Native BTC/BCH/Scruple items receive ZERO 2% FX discount (`SellerTotalBreakdown`, `P1-155`).
/// - Type-2 PaymentRequest NEVER marks an order `Confirmed`, rejects expired/mismatched/non-mainnet
///   BOLT11 invoices, and surfaces updated amounts for explicit buyer review (`P1-114`).
/// - Causal `reopens` requires real 64-hex active cancellation ID, restores pre-cancel status,
///   never reopens unpaid orders as `Confirmed`, prevents status regression, and prevents
///   `ShippingUpdate` from bypassing `Cancelled` (`P1-153`).
/// - `future_market_*` handoff rumors require verified payment, non-terminal state, and
///   matching `claim_ref` / `ready_event_id` (`P1-152`, `P1-153`).
pub(super) fn project_order_from_rumors<F>(
    existing_base: Option<&ShopOrder>,
    rumors: &[PersistedOrderRumor],
    my_pubkey: &str,
    is_seller_side: bool,
    now_secs_val: u64,
    evaluate_seller_total: F,
) -> Option<ProjectedOrderOutcome>
where
    F: Fn(&SellerTotalContext<'_>) -> std::result::Result<SellerTotalBreakdown, SellerPriceError>,
{
    let my_pk_norm = my_pubkey.trim().to_ascii_lowercase();
    let mut sorted = rumors.to_vec();
    sort_order_rumors_chronologically(&mut sorted);

    // Decode & participant-validate every rumor once in chronological order.
    struct DecodedRumor {
        rumor: nostr::event::UnsignedEvent,
        rumor_id: String,
        created_at: u64,
        sender_pubkey: String,
        counterparty_pubkey: String,
        is_self_copy: bool,
    }

    let mut decoded: Vec<DecodedRumor> = Vec::with_capacity(sorted.len());
    let mut seen_ids: HashSet<String> = HashSet::new();
    for rec in &sorted {
        let Ok(mut rumor) = serde_json::from_str::<nostr::event::UnsignedEvent>(&rec.rumor_json)
        else {
            continue;
        };
        rumor.ensure_id();
        let rid = rumor
            .id
            .map(|id| id.to_hex().to_ascii_lowercase())
            .unwrap_or_else(|| rec.rumor_id.to_ascii_lowercase());
        if !seen_ids.insert(rid.clone()) {
            continue;
        }
        let Ok(participants) = validate_commerce_participants(&rumor, &my_pk_norm) else {
            log::warn!(
                "Dropping commerce rumor {} with invalid participant structure",
                rid
            );
            continue;
        };
        decoded.push(DecodedRumor {
            created_at: rumor.created_at.as_secs(),
            rumor,
            rumor_id: rid,
            sender_pubkey: participants.sender_pubkey,
            counterparty_pubkey: participants.counterparty_pubkey,
            is_self_copy: participants.is_self_copy,
        });
    }

    // Locate the first valid Type-1 OrderCreation rumor if present.
    let mut creation_idx: Option<usize> = None;
    let mut creation_msg: Option<OrderMessageContent> = None;
    for (idx, item) in decoded.iter().enumerate() {
        if item.rumor.kind.as_u16() == KIND_ORDER_MESSAGE
            && let Some(msg) = decode_validated_kind16_rumor(&item.rumor)
            && msg.get_type() == Some(OrderMessageType::OrderCreation)
        {
            creation_idx = Some(idx);
            creation_msg = Some(msg);
            break;
        }
    }

    // Seed initial ShopOrder from `existing_base` (preserving local secrets & locked creation
    // total benchmark) OR from Type-1 `OrderCreation`.
    let mut transitions: Vec<StatusTransitionRecord> = Vec::new();
    let mut order = if let Some(base) = existing_base {
        let mut seeded = ShopOrder {
            order_id: base.order_id.clone(),
            buyer_pubkey: base.buyer_pubkey.clone(),
            merchant_pubkey: base.merchant_pubkey.clone(),
            items: base.items.clone(),
            amount_sats: base.amount_sats,
            currency: base.currency.clone(),
            amount_grains: base.amount_grains,
            amount_bch_sats: base.amount_bch_sats,
            status: OrderStatus::Pending,
            shipping_option: base.shipping_option.clone(),
            shipping_address: base.shipping_address.clone(),
            shipping_cost_minor: base.shipping_cost_minor,
            shipping_currency: base.shipping_currency.clone(),
            shipping_quote_json: base.shipping_quote_json.clone(),
            email: base.email.clone(),
            phone: base.phone.clone(),
            created_at: base.created_at,
            updated_at: base.created_at,
            paid_at: base.paid_at,
            payment_verified_at: base.payment_verified_at,
            payment_method: base.payment_method.clone(),
            payment_proof: base.payment_proof.clone(),
            payment_request: base.payment_request.clone(),
            payment_options: base.payment_options.clone(),
            note: base.note.clone(),
            price_unverified: base.price_unverified,
            event_market_coord: base.event_market_coord.clone(),
            event_occurrence_coord: base.event_occurrence_coord.clone(),
            fulfillment_mode: base.fulfillment_mode.clone(),
            pickup_claim_code: base.pickup_claim_code.clone(),
            pickup_claim_secret: base.pickup_claim_secret.clone(),
            pickup_claim_ref: base.pickup_claim_ref.clone(),
            pickup_receipt_commitment: base.pickup_receipt_commitment.clone(),
            refund_requested: base.refund_requested,
            ..Default::default()
        };
        // Preserve any non-rumor-backed local timeline/chat entries (e.g. buyer's
        // "accepted_amount:...", or legacy orders persisted before rumor log existed),
        // skipping legacy synthetic local IDs superseded by a real rumor in `decoded`
        // so replay never blocks causal transitions or duplicates entries (`CM-ORD-10`).
        for entry in &base.timeline {
            if is_synthetic_local_event_id(&entry.event_id) {
                let superseded_by_real_rumor = (creation_idx.is_some()
                    && entry.kind == OrderMessageKind::Order)
                    || decoded.iter().any(|r| {
                        is_valid_nostr_event_id_hex(&r.rumor_id)
                            && r.sender_pubkey.eq_ignore_ascii_case(&entry.actor_pubkey)
                            && r.created_at.abs_diff(entry.timestamp) <= 120
                    });
                if superseded_by_real_rumor {
                    continue;
                }
            }
            if !seen_ids.contains(&entry.event_id.to_ascii_lowercase()) {
                push_timeline_entry(&mut seeded, entry.clone());
                match entry.kind {
                    OrderMessageKind::Order => transitions.push(StatusTransitionRecord {
                        event_id: entry.event_id.clone(),
                        timestamp: entry.timestamp,
                        status: "pending".into(),
                        reopens_event_id: None,
                    }),
                    OrderMessageKind::PaymentReceipt => {
                        if entry.status.as_deref().is_some_and(|s| {
                            s.eq_ignore_ascii_case("confirmed") || s.eq_ignore_ascii_case("paid")
                        }) {
                            transitions.push(StatusTransitionRecord {
                                event_id: entry.event_id.clone(),
                                timestamp: entry.timestamp,
                                status: "confirmed".into(),
                                reopens_event_id: None,
                            });
                        }
                    }
                    OrderMessageKind::StatusUpdate => {
                        if let Some(ref st) = entry.status
                            && !st.eq_ignore_ascii_case("refund_requested")
                            && !st.eq_ignore_ascii_case("refund_accepted")
                            && !st.eq_ignore_ascii_case("refund_declined")
                            && !st.starts_with("accepted_amount:")
                        {
                            transitions.push(StatusTransitionRecord {
                                event_id: entry.event_id.clone(),
                                timestamp: entry.timestamp,
                                status: st.to_ascii_lowercase(),
                                reopens_event_id: entry.reopens_event_id.clone(),
                            });
                        }
                    }
                    OrderMessageKind::FutureMarketHandedOut => {
                        transitions.push(StatusTransitionRecord {
                            event_id: entry.event_id.clone(),
                            timestamp: entry.timestamp,
                            status: "completed".into(),
                            reopens_event_id: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        for chat in &base.chat_messages {
            if !seen_ids.contains(&chat.event_id.to_ascii_lowercase()) {
                push_chat_entry(&mut seeded, chat.clone());
            }
        }
        // Preserve already-known shipping/digital fields only if no rumor in log updates them
        if let Some(ref trk) = base.tracking_number {
            seeded.tracking_number = Some(trk.clone());
        }
        if let Some(ref car) = base.carrier {
            seeded.carrier = Some(car.clone());
        }
        if let Some(ref turl) = base.tracking_url.as_deref().and_then(sanitize_commerce_http_url) {
            seeded.tracking_url = Some(turl.clone());
        }
        if let Some(ref durl) = base.download_url.as_deref().and_then(sanitize_commerce_http_url) {
            seeded.download_url = Some(durl.clone());
        }
        if let Some(ref lic) = base.license_key {
            seeded.license_key = Some(lic.clone());
        }
        if let Some(ref dh) = base.digital_content_hash {
            seeded.digital_content_hash = Some(dh.clone());
        }
        seeded.shipping_status = base.shipping_status;
        seeded.shipped_at = base.shipped_at;
        seeded.delivered_at = base.delivered_at;
        if let Some(c_idx) = creation_idx {
            let c_rec = &decoded[c_idx];
            if let Some(ref msg) = creation_msg {
                // Fill missing order/shipping/contact/event metadata from self-copy without ever
                // clobbering buyer-local `pickup_claim_secret` or existing values (`P1-164`, `CM-ORD-10`).
                if seeded.shipping_option.is_none() {
                    seeded.shipping_option = msg
                        .payload
                        .get("shipping_option")
                        .and_then(|v| v.as_str())
                        .map(canonicalize_shipping_coord)
                        .filter(|s| !s.is_empty());
                }
                if seeded.shipping_address.is_none() {
                    seeded.shipping_address = msg
                        .payload
                        .get("shipping_address")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.shipping_cost_minor.is_none() {
                    seeded.shipping_cost_minor = msg
                        .payload
                        .get("shipping_cost_minor")
                        .and_then(|v| v.as_u64());
                }
                if seeded.shipping_currency.is_none() {
                    seeded.shipping_currency = msg
                        .payload
                        .get("shipping_currency")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.shipping_quote_json.is_none() {
                    seeded.shipping_quote_json = msg
                        .payload
                        .get("shipping_quote_json")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.email.is_none() {
                    seeded.email = msg
                        .payload
                        .get("email")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.phone.is_none() {
                    seeded.phone = msg
                        .payload
                        .get("phone")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.note.is_none() {
                    seeded.note = msg
                        .payload
                        .get("note")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.fulfillment_mode.is_none() {
                    seeded.fulfillment_mode = msg
                        .payload
                        .get("fulfillment_mode")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.event_market_coord.is_none() {
                    seeded.event_market_coord = msg
                        .payload
                        .get("event_market_coord")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.event_occurrence_coord.is_none() {
                    seeded.event_occurrence_coord = msg
                        .payload
                        .get("event_occurrence_coord")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.pickup_receipt_commitment.is_none() {
                    seeded.pickup_receipt_commitment = msg
                        .payload
                        .get("pickup_receipt_commitment")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.pickup_claim_ref.is_none() {
                    seeded.pickup_claim_ref = msg
                        .payload
                        .get("pickup_claim_ref")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
                if seeded.pickup_claim_code.is_none() {
                    seeded.pickup_claim_code = msg
                        .payload
                        .get("pickup_claim_code")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
            }
            push_timeline_entry(
                &mut seeded,
                OrderTimelineEntry {
                    event_id: c_rec.rumor_id.clone(),
                    timestamp: c_rec.created_at,
                    actor_pubkey: c_rec.sender_pubkey.clone(),
                    kind: OrderMessageKind::Order,
                    status: Some("pending".into()),
                    summary: "Order placed".into(),
                    reopens_event_id: None,
                    tracking_number: None,
                    carrier: None,
                },
            );
            transitions.push(StatusTransitionRecord {
                event_id: c_rec.rumor_id.clone(),
                timestamp: c_rec.created_at,
                status: "pending".into(),
                reopens_event_id: None,
            });
        } else if transitions.is_empty() {
            transitions.push(StatusTransitionRecord {
                event_id: format!("base:{}", base.order_id),
                timestamp: base.created_at,
                status: base.status.as_str().to_string(),
                reopens_event_id: None,
            });
        }
        if let Some(ver_ts) = base.payment_verified_at
            && !transitions.iter().any(|t| {
                matches!(
                    t.status.as_str(),
                    "confirmed" | "paid" | "processing" | "shipped" | "completed"
                )
            })
        {
            transitions.push(StatusTransitionRecord {
                event_id: format!("base_verified:{}", base.order_id),
                timestamp: ver_ts,
                status: "confirmed".into(),
                reopens_event_id: None,
            });
        }
        seeded
    } else {
        let c_idx = creation_idx?;
        let c_rec = &decoded[c_idx];
        let msg = creation_msg.as_ref()?;
        let items_val = msg.payload.get("items")?;
        let items: Vec<OrderItem> = serde_json::from_value(items_val.clone()).ok()?;
        if items.is_empty() || items.iter().any(|i| i.quantity == 0) {
            return None;
        }
        let (buyer_pubkey, merchant_pubkey) = if is_seller_side {
            if c_rec.is_self_copy {
                return None;
            }
            (c_rec.sender_pubkey.clone(), my_pk_norm.clone())
        } else {
            if !c_rec.is_self_copy {
                return None;
            }
            (my_pk_norm.clone(), c_rec.counterparty_pubkey.clone())
        };
        if is_seller_side {
            for item in &items {
                let parts: Vec<&str> = item.product_coordinate.splitn(3, ':').collect();
                if parts.len() != 3 || !parts[1].eq_ignore_ascii_case(&merchant_pubkey) {
                    log::warn!(
                        "Ignoring order {} containing malformed or foreign item coordinate {}",
                        msg.order_id,
                        item.product_coordinate
                    );
                    return None;
                }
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
            .map(canonicalize_shipping_coord)
            .filter(|s| !s.is_empty());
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
        let mut amount_grains = msg.payload.get("amount_grains").and_then(|v| v.as_u64());
        let mut amount_bch_sats = msg.payload.get("amount_bch_sats").and_then(|v| v.as_u64());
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
        let event_occurrence_coord = msg
            .payload
            .get("event_occurrence_coord")
            .and_then(|v| v.as_str())
            .map(String::from);
        let event_evidence_verified = msg
            .payload
            .get("event_evidence_verified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let claimed_organizer_fee_sats = msg
            .payload
            .get("organizer_fee_sats")
            .and_then(|v| v.as_u64())
            .filter(|&v| v > 0);
        let claimed_organizer_fee_proof = msg
            .payload
            .get("organizer_fee_proof")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let mut note = msg
            .payload
            .get("note")
            .and_then(|v| v.as_str())
            .map(String::from);
        let mut price_unverified = false;
        let mut organizer_fee_timeline_summary: Option<String> = None;

        if is_seller_side {
            let total_ctx = SellerTotalContext {
                items: &items,
                shipping_option: shipping_option.as_deref(),
                shipping_address: shipping_address.as_deref(),
                shipping_quote_json: shipping_quote_json.as_deref(),
                fulfillment_mode: fulfillment_mode.as_deref(),
                event_market_coord: event_market_coord.as_deref(),
                event_occurrence_coord: event_occurrence_coord.as_deref(),
                event_evidence_verified,
                order_created_at: c_rec.created_at,
                merchant_pubkey: &merchant_pubkey,
                asset: order_asset,
            };
            match evaluate_seller_total(&total_ctx) {
                Ok(breakdown) => {
                    let authoritative = breakdown.total_minor;
                    let min_acceptable = breakdown.min_acceptable_minor();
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
                        msg.order_id,
                        truncate_pubkey(&buyer_pubkey),
                        reason
                    );
                    return None;
                }
                Err(SellerPriceError::Unresolved(reason)) => {
                    log::warn!(
                        "Order {} total could not be verified locally ({}); marking price_unverified to block auto-confirm",
                        msg.order_id,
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

            // Verify and store Event Market organizer fee sats/proof on seller sync (`P1-40`, `W1-P1-17`):
            // - Uses live cached roster when available, falling back directly to the embedded
            //   verified `kind:30409` roster snapshot from `verified_evidence` (eliminating cold-cache bypass).
            // - Computes fees over the canonical product-plus-shipping total across BTC, BCH, and Scruple,
            //   converting BCH/Scruple via exact rational FX and failing closed when FX is absent.
            let order_composite_key =
                composite_order_key(&msg.order_id, &buyer_pubkey, &merchant_pubkey);
            let cached_roster = event_market_coord.as_deref().and_then(|mkt| {
                if dioxus::core::Runtime::try_current().is_some() {
                    let key = normalize_shop_coord(mkt);
                    EVENT_MARKETS_STORE
                        .resolve()
                        .peek_entry(&key)
                        .map(|b| b.roster)
                } else {
                    None
                }
            });
            let embedded_roster = if cached_roster.is_none() && has_v2_event_order_tags(&c_rec.rumor)
            {
                parse_event_order_tags(&c_rec.rumor)
                    .ok()
                    .flatten()
                    .and_then(|et| {
                        et.verified_evidence
                            .get(&et.market_event_id)
                            .and_then(|ev| {
                                nostrblue_protocol::nip99_commerce::parse_event_market_roster(ev)
                                    .ok()
                            })
                    })
            } else {
                None
            };
            let resolved_roster = cached_roster.or(embedded_roster);
            if let Some(roster) = resolved_roster {
                let commerce_total_minor = if is_scruple {
                    amount_grains.unwrap_or(0)
                } else if is_bch {
                    amount_bch_sats.unwrap_or(0)
                } else {
                    total_sats
                };
                let rates = build_seller_shipping_rates();
                match verify_seller_organizer_fee_for_asset(
                    order_asset,
                    commerce_total_minor,
                    &roster,
                    c_rec.created_at,
                    claimed_organizer_fee_sats,
                    claimed_organizer_fee_proof.as_deref(),
                    &rates,
                ) {
                    SellerOrganizerFeeCheck::NotRequired => {
                        if claimed_organizer_fee_sats.is_some()
                            || claimed_organizer_fee_proof.is_some()
                        {
                            record_seller_organizer_fee(
                                &order_composite_key,
                                SellerOrganizerFeeRecord {
                                    expected_sats: 0,
                                    reported_sats: claimed_organizer_fee_sats,
                                    proof: claimed_organizer_fee_proof.clone(),
                                    verified: true,
                                    warning: None,
                                },
                            );
                        }
                    }
                    SellerOrganizerFeeCheck::Verified {
                        expected_sats,
                        reported_sats,
                        proof,
                    } => {
                        record_seller_organizer_fee(
                            &order_composite_key,
                            SellerOrganizerFeeRecord {
                                expected_sats,
                                reported_sats: Some(reported_sats),
                                proof: Some(proof.clone()),
                                verified: true,
                                warning: None,
                            },
                        );
                        organizer_fee_timeline_summary = Some(format!(
                            "Organizer fee verified ({reported_sats} sats; expected {expected_sats} sats)"
                        ));
                    }
                    SellerOrganizerFeeCheck::Unverified {
                        expected_sats,
                        reason,
                    } => {
                        price_unverified = true;
                        record_seller_organizer_fee(
                            &order_composite_key,
                            SellerOrganizerFeeRecord {
                                expected_sats,
                                reported_sats: claimed_organizer_fee_sats,
                                proof: claimed_organizer_fee_proof.clone(),
                                verified: false,
                                warning: Some(reason.clone()),
                            },
                        );
                        let warning = format!(
                            "Organizer fee unverified ({reason}); manual merchant review required."
                        );
                        organizer_fee_timeline_summary = Some(warning.clone());
                        note = Some(match note {
                            Some(existing) if !existing.trim().is_empty() => {
                                format!("{existing}\n{warning}")
                            }
                            _ => warning,
                        });
                    }
                }
            } else if claimed_organizer_fee_sats.is_some() || claimed_organizer_fee_proof.is_some()
            {
                let proof_ok = claimed_organizer_fee_proof
                    .as_deref()
                    .is_some_and(is_valid_organizer_fee_proof_format);
                record_seller_organizer_fee(
                    &order_composite_key,
                    SellerOrganizerFeeRecord {
                        expected_sats: claimed_organizer_fee_sats.unwrap_or(0),
                        reported_sats: claimed_organizer_fee_sats,
                        proof: claimed_organizer_fee_proof.clone(),
                        verified: proof_ok,
                        warning: (!proof_ok)
                            .then(|| "Organizer fee proof format unverified".to_string()),
                    },
                );
                if let Some(sats) = claimed_organizer_fee_sats {
                    organizer_fee_timeline_summary = Some(if proof_ok {
                        format!("Organizer fee reported ({sats} sats with settlement proof)")
                    } else {
                        format!("Organizer fee reported ({sats} sats; proof unverified)")
                    });
                }
            }
        }

        let mut fresh = ShopOrder {
            order_id: msg.order_id.clone(),
            buyer_pubkey,
            merchant_pubkey,
            items,
            amount_sats: total_sats,
            currency,
            amount_grains,
            amount_bch_sats,
            status: OrderStatus::Pending,
            shipping_option,
            shipping_address,
            shipping_cost_minor: msg
                .payload
                .get("shipping_cost_minor")
                .and_then(|v| v.as_u64()),
            shipping_currency: msg
                .payload
                .get("shipping_currency")
                .and_then(|v| v.as_str())
                .map(String::from),
            shipping_quote_json,
            email: msg
                .payload
                .get("email")
                .and_then(|v| v.as_str())
                .map(String::from),
            phone: msg
                .payload
                .get("phone")
                .and_then(|v| v.as_str())
                .map(String::from),
            created_at: c_rec.created_at,
            updated_at: c_rec.created_at,
            note,
            price_unverified,
            event_market_coord,
            event_occurrence_coord,
            fulfillment_mode,
            pickup_claim_code: msg
                .payload
                .get("pickup_claim_code")
                .and_then(|v| v.as_str())
                .map(String::from),
            pickup_claim_ref: msg
                .payload
                .get("pickup_claim_ref")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase()),
            pickup_receipt_commitment: msg
                .payload
                .get("pickup_receipt_commitment")
                .and_then(|v| v.as_str())
                .map(String::from),
            ..Default::default()
        };
        push_timeline_entry(
            &mut fresh,
            OrderTimelineEntry {
                event_id: c_rec.rumor_id.clone(),
                timestamp: c_rec.created_at,
                actor_pubkey: c_rec.sender_pubkey.clone(),
                kind: OrderMessageKind::Order,
                status: Some("pending".into()),
                summary: match organizer_fee_timeline_summary {
                    Some(fee_note) => format!("Order placed ({fee_note})"),
                    None => "Order placed".into(),
                },
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            },
        );
        transitions.push(StatusTransitionRecord {
            event_id: c_rec.rumor_id.clone(),
            timestamp: c_rec.created_at,
            status: "pending".into(),
            reopens_event_id: None,
        });
        fresh
    };

    let organizer_pubkey = order
        .event_market_coord
        .as_deref()
        .and_then(parse_coord_parts)
        .map(|(_, pk, _)| pk);
    let mut active_ready_event_id: Option<String> = active_future_market_ready_event_id(&order);
    let mut pending_seller_proofs: Vec<PendingSellerPaymentProof> = Vec::new();
    let mut projected_encrypted_files: Vec<OrderEncryptedFileDelivery> = Vec::new();
    let mut projected_return_request: Option<OrderReturnRequestRecord> = None;

    for (idx, rec) in decoded.iter().enumerate() {
        if Some(idx) == creation_idx {
            continue;
        }
        let sender = rec.sender_pubkey.as_str();
        let ts = rec.created_at;
        let rid = rec.rumor_id.as_str();
        let kind_num = rec.rumor.kind.as_u16();

        // 1. Open Markets v2 Merchant↔Organizer `future_market_*` handoff rumors (`P1-152`, `P1-153`).
        if kind_num == KIND_ORDER_MESSAGE {
            match parse_future_market_handoff_rumor(&rec.rumor) {
                Ok(Some(handoff)) => {
                    // Verify claim_ref matches this order when known.
                    if let Some(ref expected_cref) = order.pickup_claim_ref
                        && !expected_cref.eq_ignore_ascii_case(&handoff.claim_ref)
                    {
                        continue;
                    }
                    let sender_authorized = sender_is_merchant(&order.merchant_pubkey, Some(sender))
                        || organizer_pubkey
                            .as_deref()
                            .is_some_and(|org| org.eq_ignore_ascii_case(sender));
                    if !sender_authorized {
                        continue;
                    }
                    let cur_res = resolve_causal_order_status_detailed(&transitions);
                    let cur_status = cur_res
                        .as_ref()
                        .map(|r| map_causal_status_to_enum(&r.effective_status))
                        .unwrap_or(order.status);
                    let is_terminal =
                        matches!(cur_status, OrderStatus::Cancelled | OrderStatus::Completed);
                    let is_paid = order.paid_at.is_some()
                        || order.payment_verified_at.is_some()
                        || matches!(cur_status, OrderStatus::Confirmed | OrderStatus::Processing);

                    match handoff.kind {
                        FutureMarketHandoffKind::FutureMarketReady => {
                            if is_terminal || !is_paid {
                                log::warn!(
                                    "Ignoring future_market_ready on unpaid/terminal order {}",
                                    order.order_id
                                );
                                continue;
                            }
                            active_ready_event_id = Some(rid.to_string());
                            push_timeline_entry(
                                &mut order,
                                OrderTimelineEntry {
                                    event_id: rid.to_string(),
                                    timestamp: ts,
                                    actor_pubkey: sender.to_string(),
                                    kind: OrderMessageKind::FutureMarketReady,
                                    status: None,
                                    summary: handoff
                                        .note
                                        .unwrap_or_else(|| "Order ready for Event Market pickup".into()),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                        }
                        FutureMarketHandoffKind::FutureMarketRevoked => {
                            if is_terminal {
                                continue;
                            }
                            if let (Some(active_id), Some(target_id)) =
                                (&active_ready_event_id, &handoff.ready_event_id)
                                && !active_id.eq_ignore_ascii_case(target_id)
                            {
                                continue;
                            }
                            active_ready_event_id = None;
                            push_timeline_entry(
                                &mut order,
                                OrderTimelineEntry {
                                    event_id: rid.to_string(),
                                    timestamp: ts,
                                    actor_pubkey: sender.to_string(),
                                    kind: OrderMessageKind::FutureMarketRevoked,
                                    status: None,
                                    summary: handoff
                                        .note
                                        .unwrap_or_else(|| "Event Market handoff rescheduled".into()),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                        }
                        FutureMarketHandoffKind::FutureMarketHandedOut => {
                            if is_terminal || !is_paid {
                                log::warn!(
                                    "Ignoring future_market_handed_out on unpaid/terminal order {}",
                                    order.order_id
                                );
                                continue;
                            }
                            if let (Some(active_id), Some(target_id)) =
                                (&active_ready_event_id, &handoff.ready_event_id)
                                && !active_id.eq_ignore_ascii_case(target_id)
                            {
                                continue;
                            }
                            active_ready_event_id = None;
                            order.delivered_at = Some(ts);
                            order.shipping_status = Some(ShippingStatus::Delivered);
                            transitions.push(StatusTransitionRecord {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                status: "completed".into(),
                                reopens_event_id: None,
                            });
                            push_timeline_entry(
                                &mut order,
                                OrderTimelineEntry {
                                    event_id: rid.to_string(),
                                    timestamp: ts,
                                    actor_pubkey: sender.to_string(),
                                    kind: OrderMessageKind::FutureMarketHandedOut,
                                    status: Some("completed".into()),
                                    summary: handoff
                                        .note
                                        .unwrap_or_else(|| "Order handed out at Event Market".into()),
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                        }
                    }
                    order.updated_at = order.updated_at.max(ts);
                    continue;
                }
                Err(e) => {
                    log::warn!("Rejected malformed/leaking future_market_* rumor {rid}: {e}");
                    continue;
                }
                Ok(None) => {}
            }
        }

        // 2. Standard market-spec Kind-14 order chat (`["subject", order_id]`, `P1-152`).
        if kind_num == KIND_COMMERCE_CHAT {
            let Some(subj) = parse_kind14_order_chat_subject(&rec.rumor) else {
                continue;
            };
            if subj != order.order_id {
                continue;
            }
            let is_participant = sender_is_buyer(&order.buyer_pubkey, Some(sender))
                || sender_is_merchant(&order.merchant_pubkey, Some(sender));
            if !is_participant {
                continue;
            }
            let body = rec.rumor.content.trim();
            if body.is_empty() {
                continue;
            }
            push_chat_entry(
                &mut order,
                OrderChatEntry {
                    event_id: rid.to_string(),
                    sender_pubkey: sender.to_string(),
                    timestamp: ts,
                    body: body.to_string(),
                },
            );
            push_timeline_entry(
                &mut order,
                OrderTimelineEntry {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    actor_pubkey: sender.to_string(),
                    kind: OrderMessageKind::Message,
                    status: None,
                    summary: body.to_string(),
                    reopens_event_id: None,
                    tracking_number: None,
                    carrier: None,
                },
            );
            order.updated_at = order.updated_at.max(ts);
            continue;
        }

        // 2b. NIP-17 Kind-15 AES-GCM Encrypted Digital-Goods File Delivery (`3.14e`).
        if kind_num == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE {
            let Some((parsed_oid, delivery)) = parse_order_encrypted_file_rumor(&rec.rumor) else {
                continue;
            };
            if parsed_oid != order.order_id {
                continue;
            }
            // Only the merchant can deliver encrypted digital files for this order.
            if !sender_is_merchant(&order.merchant_pubkey, Some(sender)) {
                continue;
            }
            let cur_res = resolve_causal_order_status_detailed(&transitions);
            let cur_st = cur_res
                .as_ref()
                .map(|r| map_causal_status_to_enum(&r.effective_status))
                .unwrap_or(order.status);
            if cur_st == OrderStatus::Cancelled {
                continue;
            }
            if !projected_encrypted_files
                .iter()
                .any(|existing| existing.rumor_id == delivery.rumor_id)
            {
                projected_encrypted_files.push(delivery.clone());
            }
            order.digital_content_hash = Some(delivery.plaintext_sha256.clone());
            order.shipping_status = Some(ShippingStatus::Delivered);
            order.delivered_at = Some(order.delivered_at.unwrap_or(ts));
            if cur_st != OrderStatus::Completed {
                transitions.push(StatusTransitionRecord {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    status: "completed".into(),
                    reopens_event_id: None,
                });
            }
            let fname = delivery
                .filename
                .as_deref()
                .unwrap_or("encrypted-file");
            push_timeline_entry(
                &mut order,
                OrderTimelineEntry {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    actor_pubkey: sender.to_string(),
                    kind: OrderMessageKind::ShippingUpdate,
                    status: Some("delivered".into()),
                    summary: format!("Encrypted digital file delivered ({fname})"),
                    reopens_event_id: None,
                    tracking_number: None,
                    carrier: None,
                },
            );
            order.updated_at = order.updated_at.max(ts);
            continue;
        }

        // 3. Kind-17 PaymentReceipt (`CM-ORD-11`).
        if kind_num == KIND_PAYMENT_RECEIPT {
            let oid = first_tag_value(&rec.rumor.tags, "order").unwrap_or_default();
            if oid != order.order_id {
                continue;
            }
            // Enforce strict `p`-tag counterparty binding against `{buyer, merchant}` so
            // receipts addressed to/from an unrelated pubkey can never attach to the order.
            if !verify_kind17_counterparty(&rec.rumor, &order.buyer_pubkey, &order.merchant_pubkey) {
                log::warn!(
                    "Ignoring Kind-17 receipt {} on order {}: counterparty p-tag mismatch",
                    rid,
                    order.order_id
                );
                continue;
            }
            // Validate positive integer `["amount", ...]` tag & currency against order total.
            if let Err(reason) = validate_kind17_amount_tag(&rec.rumor, &order) {
                log::warn!(
                    "Ignoring invalid Kind-17 receipt {} on order {}: {}",
                    rid,
                    order.order_id,
                    reason
                );
                continue;
            }

            // Inspect ALL `["payment", ...]` tags — never drop secondary proofs!
            let payments = parse_commerce_payment_tags(&rec.rumor);
            let mut extracted_payments: Vec<(String, String)> = Vec::new();
            for p in &payments {
                let norm_m = if p.medium == "scruple" && p.reference.eq_ignore_ascii_case("ecash") {
                    "scruple_ecash".to_string()
                } else if p.medium == "scruple" && p.reference.eq_ignore_ascii_case("onchain") {
                    "scruple_onchain".to_string()
                } else {
                    canonical_payment_medium(&p.medium)
                };
                let proof_opt = p
                    .proof
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        let r = p.reference.trim();
                        (!r.is_empty() && !is_placeholder_payment_reference(r)).then_some(r)
                    })
                    .map(str::to_string);
                if let Some(pf) = proof_opt {
                    let pair = (norm_m, pf);
                    if !extracted_payments.contains(&pair) {
                        extracted_payments.push(pair);
                    }
                }
            }
            let primary_method = extracted_payments.first().map(|(m, _)| m.clone());
            let primary_proof = extracted_payments.first().map(|(_, p)| p.clone());
            let receipt_note: Option<String> = {
                let trimmed = rec.rumor.content.trim();
                (!trimmed.is_empty()).then(|| trimmed.chars().take(500).collect())
            };

            if sender_is_buyer(&order.buyer_pubkey, Some(sender)) {
                if let Some(ref m) = primary_method {
                    order.payment_method = Some(m.clone());
                }
                if let Some(ref p) = primary_proof {
                    order.payment_proof = Some(p.clone());
                }
                if !is_seller_side {
                    order.paid_at = order.paid_at.or(Some(ts));
                    push_timeline_entry(
                        &mut order,
                        OrderTimelineEntry {
                            event_id: rid.to_string(),
                            timestamp: ts,
                            actor_pubkey: sender.to_string(),
                            kind: OrderMessageKind::PaymentReceipt,
                            status: None,
                            summary: append_receipt_note(
                                "Payment receipt sent",
                                receipt_note.as_deref(),
                            ),
                            reopens_event_id: None,
                            tracking_number: None,
                            carrier: None,
                        },
                    );
                } else {
                    let already_verified = order.payment_verified_at.is_some();
                    let all_scruplepay = !extracted_payments.is_empty()
                        && extracted_payments
                            .iter()
                            .all(|(_, p)| is_valid_scruplepay_settled_proof(p));
                    if all_scruplepay {
                        // Hosted ScruplePay settlement — DO NOT queue raw bearer token swap (`P1-27`).
                        let base_summary = if already_verified {
                            "ScruplePay hosted settlement confirmed"
                        } else {
                            "ScruplePay hosted settlement received (confirm in ScruplePay store)"
                        };
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentReceipt,
                                status: already_verified.then(|| "confirmed".into()),
                                summary: append_receipt_note(
                                    base_summary,
                                    receipt_note.as_deref(),
                                ),
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                    } else {
                        if !already_verified {
                            for (m, p) in &extracted_payments {
                                if !p.trim().is_empty() && !is_valid_scruplepay_settled_proof(p) {
                                    pending_seller_proofs.push(PendingSellerPaymentProof {
                                        rumor_id: rid.to_string(),
                                        timestamp: ts,
                                        actor_pubkey: sender.to_string(),
                                        method: Some(m.clone()),
                                        proof: p.clone(),
                                        is_kind17: true,
                                        receipt_note: receipt_note.clone(),
                                    });
                                }
                            }
                        }
                        let base_summary = if already_verified {
                            "Kind-17 payment receipt verified"
                        } else {
                            "Kind-17 payment receipt received (needs verification)"
                        };
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentReceipt,
                                status: already_verified.then(|| "confirmed".into()),
                                summary: append_receipt_note(
                                    base_summary,
                                    receipt_note.as_deref(),
                                ),
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                    }
                    if already_verified {
                        transitions.push(StatusTransitionRecord {
                            event_id: rid.to_string(),
                            timestamp: ts,
                            status: "confirmed".into(),
                            reopens_event_id: None,
                        });
                    }
                }
                order.updated_at = order.updated_at.max(ts);
            } else if sender_is_merchant(&order.merchant_pubkey, Some(sender)) && !is_seller_side {
                order.paid_at = order.paid_at.or(Some(ts));
                order.payment_verified_at = order.payment_verified_at.or(Some(ts));
                if let Some(ref m) = primary_method {
                    order.payment_method = Some(m.clone());
                }
                if let Some(ref p) = primary_proof {
                    order.payment_proof = Some(p.clone());
                }
                transitions.push(StatusTransitionRecord {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    status: "confirmed".into(),
                    reopens_event_id: None,
                });
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: rid.to_string(),
                        timestamp: ts,
                        actor_pubkey: sender.to_string(),
                        kind: OrderMessageKind::PaymentReceipt,
                        status: Some("confirmed".into()),
                        summary: append_receipt_note(
                            "Merchant confirmed payment receipt",
                            receipt_note.as_deref(),
                        ),
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                order.updated_at = order.updated_at.max(ts);
            }
            continue;
        }

        // 4. Kind-16 Order Messages (Types 1..4 & Chat Message).
        let Some(msg) = decode_validated_kind16_rumor(&rec.rumor) else {
            continue;
        };
        if msg.order_id != order.order_id {
            continue;
        }

        match msg.get_type() {
            Some(OrderMessageType::OrderCreation) => {
                // Immutable first-order semantics: do not overwrite items/totals.
            }
            Some(OrderMessageType::PaymentRequest) => {
                let proof_or_req = msg
                    .payload
                    .get("proof")
                    .or_else(|| msg.payload.get("reference"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let method = msg
                    .payload
                    .get("method")
                    .and_then(|v| v.as_str())
                    .map(canonical_payment_medium)
                    .filter(|s| !s.is_empty());
                let is_explicit_buyer_proof = msg.message_type.eq_ignore_ascii_case("payment_proof");
                let parsed_options: Vec<OrderPaymentOption> = msg
                    .payload
                    .get("payment_options")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();

                if sender_is_merchant(&order.merchant_pubkey, Some(sender))
                    && !is_explicit_buyer_proof
                {
                    // NEVER mark OrderStatus::Confirmed on Type-2 PaymentRequest (`P1-114`)!
                    // Reject Type-2 requests on `Completed`, already-paid, or un-reopened
                    // `Cancelled` orders (`P0-20`).
                    let cur_causal = resolve_causal_order_status_detailed(&transitions);
                    let cur_status = cur_causal
                        .as_ref()
                        .map(|r| map_causal_status_to_enum(&r.effective_status))
                        .unwrap_or(order.status);
                    let is_actively_cancelled = cur_causal
                        .as_ref()
                        .is_some_and(|r| r.active_cancellation.is_some())
                        || cur_status == OrderStatus::Cancelled;
                    let is_already_paid_or_completed = cur_status == OrderStatus::Completed
                        || order.paid_at.is_some()
                        || order.payment_verified_at.is_some();
                    if is_actively_cancelled || is_already_paid_or_completed {
                        let reason = if is_actively_cancelled {
                            "Cannot apply payment request to a cancelled order"
                        } else {
                            "Cannot apply payment request to an already paid or completed order"
                        };
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentRequest,
                                status: Some("rejected_invoice".into()),
                                summary: format!("Rejected invalid merchant invoice ({reason})"),
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                        order.updated_at = order.updated_at.max(ts);
                        continue;
                    }

                    // Enforce Type-2 `["expiration", "<unix_ts>"]` across ALL payment rails (`P0-20`).
                    let type2_expires_at = msg
                        .payload
                        .get("expiration")
                        .and_then(|v| v.as_u64())
                        .filter(|&exp| exp > 0);
                    if let Some(exp_ts) = type2_expires_at
                        && now_secs_val >= exp_ts
                    {
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentRequest,
                                status: Some("rejected_invoice".into()),
                                summary: "Rejected invalid merchant invoice (Payment request has expired)"
                                    .to_string(),
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                        order.updated_at = order.updated_at.max(ts);
                        continue;
                    }

                    let order_asset = if order.is_scruple() {
                        crate::services::payments::asset::PaymentAsset::ScrupleGrains
                    } else if order.is_bch() {
                        crate::services::payments::asset::PaymentAsset::BchSats
                    } else {
                        crate::services::payments::asset::PaymentAsset::BtcSats
                    };

                    let requested_amount = extract_type2_requested_amount(&order, &msg.payload);
                    let expected_sats_for_invoice = if !order.is_scruple() && !order.is_bch() {
                        requested_amount
                            .map(|(amt, _)| amt)
                            .or_else(|| (order.amount_sats > 0).then_some(order.amount_sats))
                    } else {
                        None
                    };
                    let expected_pay_hash = msg
                        .payload
                        .get("payment_hash")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                    // Validate BOLT11 invoices (BTC-only, mainnet, expiry, amount, payment_hash)
                    // and enforce strict order-asset compatibility across ALL rails (`P0-20`).
                    let mut rejected_reason: Option<String> = None;
                    let mut valid_options: Vec<OrderPaymentOption> = Vec::new();
                    for opt in &parsed_options {
                        let ref_val = opt
                            .detail
                            .as_deref()
                            .filter(|_| is_placeholder_payment_reference(&opt.reference))
                            .unwrap_or(opt.reference.as_str())
                            .trim();
                        if is_bolt11_string(ref_val) {
                            if order_asset != crate::services::payments::asset::PaymentAsset::BtcSats
                            {
                                rejected_reason = Some(
                                    "Cross-asset BOLT11 invoice rejected for non-BTC order"
                                        .to_string(),
                                );
                                continue;
                            }
                            match validate_type2_bolt11_invoice(
                                ref_val,
                                expected_sats_for_invoice,
                                expected_pay_hash,
                                now_secs_val,
                            ) {
                                Ok(_) => valid_options.push(opt.clone()),
                                Err(err) => {
                                    log::warn!(
                                        "Rejected invalid Type-2 BOLT11 on order {}: {}",
                                        order.order_id,
                                        err
                                    );
                                    rejected_reason = Some(err);
                                }
                            }
                        } else {
                            match validate_type2_payment_reference_for_asset(
                                order_asset,
                                Some(&opt.medium),
                                ref_val,
                            ) {
                                Ok(()) => valid_options.push(opt.clone()),
                                Err(err) => {
                                    log::warn!(
                                        "Rejected invalid Type-2 payment option on order {}: {}",
                                        order.order_id,
                                        err
                                    );
                                    rejected_reason = Some(err);
                                }
                            }
                        }
                    }

                    let mut valid_primary_req: Option<String> = None;
                    if let Some(ref raw_req) = proof_or_req {
                        if is_bolt11_string(raw_req) {
                            if order_asset != crate::services::payments::asset::PaymentAsset::BtcSats
                            {
                                rejected_reason = Some(
                                    "Cross-asset BOLT11 invoice rejected for non-BTC order"
                                        .to_string(),
                                );
                            } else {
                                match validate_type2_bolt11_invoice(
                                    raw_req,
                                    expected_sats_for_invoice,
                                    expected_pay_hash,
                                    now_secs_val,
                                ) {
                                    Ok(_) => valid_primary_req = Some(raw_req.clone()),
                                    Err(err) => {
                                        log::warn!(
                                            "Rejected invalid Type-2 primary BOLT11 on order {}: {}",
                                            order.order_id,
                                            err
                                        );
                                        rejected_reason = Some(err);
                                    }
                                }
                            }
                        } else {
                            match validate_type2_payment_reference_for_asset(
                                order_asset,
                                method.as_deref(),
                                raw_req,
                            ) {
                                Ok(()) => valid_primary_req = Some(raw_req.clone()),
                                Err(err) => {
                                    log::warn!(
                                        "Rejected invalid Type-2 primary request on order {}: {}",
                                        order.order_id,
                                        err
                                    );
                                    rejected_reason = Some(err);
                                }
                            }
                        }
                    }

                    if valid_primary_req.is_none()
                        && let Some(first_opt) = valid_options.first()
                    {
                        valid_primary_req = Some(
                            first_opt
                                .detail
                                .clone()
                                .filter(|_| is_placeholder_payment_reference(&first_opt.reference))
                                .unwrap_or_else(|| first_opt.reference.clone()),
                        );
                    }

                    if valid_primary_req.is_some() || !valid_options.is_empty() {
                        order.payment_request = valid_primary_req.clone();
                        if let Some(ref m) = method {
                            order.payment_method = Some(m.clone());
                        } else if let Some(first_opt) = valid_options.first() {
                            order.payment_method = Some(first_opt.medium.clone());
                        }
                        if !valid_options.is_empty() {
                            order.payment_options = valid_options;
                        } else if let (Some(m), Some(r)) = (
                            order.payment_method.clone(),
                            valid_primary_req.clone(),
                        ) {
                            order.payment_options = vec![OrderPaymentOption {
                                medium: m,
                                reference: r,
                                detail: None,
                            }];
                        }

                        let current_minor = order_current_minor_amount(&order);
                        let (entry_status, summary) = match requested_amount {
                            Some((req_amt, unit)) if req_amt != current_minor => (
                                Some(format!("updated_amount:{req_amt}:{unit}")),
                                format!(
                                    "Merchant requested updated total ({req_amt} {unit}) — review required"
                                ),
                            ),
                            _ => (None, "Merchant sent payment request".to_string()),
                        };
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentRequest,
                                status: entry_status,
                                summary,
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                    } else if let Some(reason) = rejected_reason {
                        push_timeline_entry(
                            &mut order,
                            OrderTimelineEntry {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                actor_pubkey: sender.to_string(),
                                kind: OrderMessageKind::PaymentRequest,
                                status: Some("rejected_invoice".into()),
                                summary: format!("Rejected invalid merchant invoice ({reason})"),
                                reopens_event_id: None,
                                tracking_number: None,
                                carrier: None,
                            },
                        );
                    }
                    order.updated_at = order.updated_at.max(ts);
                } else if is_seller_side
                    && sender_is_buyer(&order.buyer_pubkey, Some(sender))
                    && is_explicit_buyer_proof
                {
                    if let Some(ref p) = proof_or_req {
                        order.payment_proof = Some(p.clone());
                    }
                    if let Some(ref m) = method {
                        order.payment_method = Some(m.clone());
                    }
                    let already_verified = order.payment_verified_at.is_some();
                    let is_scruplepay_ref = proof_or_req
                        .as_deref()
                        .is_some_and(is_valid_scruplepay_settled_proof);
                    if !already_verified
                        && !is_scruplepay_ref
                        && let Some(ref p) = proof_or_req
                    {
                        pending_seller_proofs.push(PendingSellerPaymentProof {
                            rumor_id: rid.to_string(),
                            timestamp: ts,
                            actor_pubkey: sender.to_string(),
                            method: method.clone(),
                            proof: p.clone(),
                            is_kind17: false,
                            receipt_note: None,
                        });
                    }
                    push_timeline_entry(
                        &mut order,
                        OrderTimelineEntry {
                            event_id: rid.to_string(),
                            timestamp: ts,
                            actor_pubkey: sender.to_string(),
                            kind: OrderMessageKind::PaymentReceipt,
                            status: already_verified.then(|| "confirmed".into()),
                            summary: if already_verified {
                                "Payment proof cryptographically verified".into()
                            } else if is_scruplepay_ref {
                                "ScruplePay hosted settlement received (confirm in ScruplePay store)"
                                    .into()
                            } else {
                                "Buyer submitted payment proof (pending verification)".into()
                            },
                            reopens_event_id: None,
                            tracking_number: None,
                            carrier: None,
                        },
                    );
                    order.updated_at = order.updated_at.max(ts);
                }
            }
            Some(OrderMessageType::PaymentReceipt) => {
                if !sender_is_merchant(&order.merchant_pubkey, Some(sender)) {
                    continue;
                }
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
                    .map(canonical_payment_medium);
                order.paid_at = order.paid_at.or(Some(ts));
                order.payment_verified_at = order.payment_verified_at.or(Some(ts));
                if let Some(ref p) = proof {
                    order.payment_proof = Some(p.clone());
                }
                if let Some(ref m) = method {
                    order.payment_method = Some(m.clone());
                }
                transitions.push(StatusTransitionRecord {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    status: "confirmed".into(),
                    reopens_event_id: None,
                });
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: rid.to_string(),
                        timestamp: ts,
                        actor_pubkey: sender.to_string(),
                        kind: OrderMessageKind::PaymentReceipt,
                        status: Some("confirmed".into()),
                        summary: "Merchant confirmed payment receipt".into(),
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                order.updated_at = order.updated_at.max(ts);
            }
            Some(OrderMessageType::StatusUpdate) => {
                let reopens_id = msg
                    .payload
                    .get("reopens")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                let Some(raw_status) = msg
                    .payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let raw_lower = raw_status.to_ascii_lowercase();
                if raw_lower == "refund_requested" {
                    let is_buyer = sender_is_buyer(&order.buyer_pubkey, Some(sender));
                    let is_participant =
                        is_buyer || sender_is_merchant(&order.merchant_pubkey, Some(sender));
                    if !is_participant {
                        continue;
                    }
                    let req_kind = msg
                        .payload
                        .get("request_type")
                        .and_then(|v| v.as_str())
                        .and_then(ReturnRequestKind::from_wire)
                        .unwrap_or(ReturnRequestKind::Refund);
                    let req_reason = msg
                        .payload
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    order.refund_requested = true;
                    order.updated_at = order.updated_at.max(ts);
                    projected_return_request = Some(OrderReturnRequestRecord {
                        order_id: order.order_id.clone(),
                        request_rumor_id: rid.to_string(),
                        request_kind: req_kind,
                        reason: req_reason.clone(),
                        requested_by: sender.to_string(),
                        requested_at: ts,
                        resolution: ReturnRequestResolution::PendingReview,
                    });
                    let summary_text = if req_reason.is_empty() {
                        format!("Buyer requested {}", req_kind.label())
                    } else {
                        format!("Buyer requested {}: {}", req_kind.label(), req_reason)
                    };
                    push_timeline_entry(
                        &mut order,
                        OrderTimelineEntry {
                            event_id: rid.to_string(),
                            timestamp: ts,
                            actor_pubkey: sender.to_string(),
                            kind: OrderMessageKind::StatusUpdate,
                            status: Some("refund_requested".into()),
                            summary: summary_text,
                            reopens_event_id: None,
                            tracking_number: None,
                            carrier: None,
                        },
                    );
                    continue;
                }
                if matches!(raw_lower.as_str(), "refund_accepted" | "refund_declined") {
                    // Strictly merchant-only: buyers may never self-accept a return/refund/exchange!
                    if !sender_is_merchant(&order.merchant_pubkey, Some(sender)) {
                        continue;
                    }
                    if projected_return_request.is_none() && !order.refund_requested {
                        continue;
                    }
                    let accepted = raw_lower == "refund_accepted";
                    let res_note = msg
                        .payload
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let resolution = if accepted {
                        ReturnRequestResolution::Accepted {
                            note: res_note.clone(),
                            resolved_at: ts,
                            rumor_id: rid.to_string(),
                        }
                    } else {
                        ReturnRequestResolution::Declined {
                            note: res_note.clone(),
                            resolved_at: ts,
                            rumor_id: rid.to_string(),
                        }
                    };
                    let kind_label = projected_return_request
                        .as_ref()
                        .map(|r| r.request_kind.label())
                        .unwrap_or("Refund");
                    if let Some(ref mut existing) = projected_return_request {
                        existing.resolution = resolution;
                    } else {
                        projected_return_request = Some(OrderReturnRequestRecord {
                            order_id: order.order_id.clone(),
                            request_rumor_id: rid.to_string(),
                            request_kind: ReturnRequestKind::Refund,
                            reason: String::new(),
                            requested_by: order.buyer_pubkey.clone(),
                            requested_at: order.created_at,
                            resolution,
                        });
                    }
                    order.refund_requested = false;
                    order.updated_at = order.updated_at.max(ts);
                    let verb = if accepted { "accepted" } else { "declined" };
                    let summary = match res_note {
                        Some(ref n) => format!("Merchant {verb} {kind_label} request: {n}"),
                        None => format!("Merchant {verb} {kind_label} request"),
                    };
                    push_timeline_entry(
                        &mut order,
                        OrderTimelineEntry {
                            event_id: rid.to_string(),
                            timestamp: ts,
                            actor_pubkey: sender.to_string(),
                            kind: OrderMessageKind::StatusUpdate,
                            status: Some(raw_lower),
                            summary,
                            reopens_event_id: None,
                            tracking_number: None,
                            carrier: None,
                        },
                    );
                    continue;
                }

                let is_merchant_actor = sender_is_merchant(&order.merchant_pubkey, Some(sender));
                let is_buyer_actor = sender_is_buyer(&order.buyer_pubkey, Some(sender));
                if !is_merchant_actor {
                    // Buyers may ONLY cancel their own unpaid, non-terminal order.
                    if is_buyer_actor
                        && matches!(raw_lower.as_str(), "cancelled" | "canceled")
                        && order.paid_at.is_none()
                        && order.payment_verified_at.is_none()
                    {
                        let cur_res = resolve_causal_order_status_detailed(&transitions);
                        let cur_st = cur_res
                            .as_ref()
                            .map(|r| map_causal_status_to_enum(&r.effective_status))
                            .unwrap_or(order.status);
                        if !matches!(cur_st, OrderStatus::Cancelled | OrderStatus::Completed) {
                            transitions.push(StatusTransitionRecord {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                status: "cancelled".into(),
                                reopens_event_id: None,
                            });
                            let cancel_reason = msg
                                .payload
                                .get("message")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let cancel_summary = match cancel_reason {
                                Some(r) => format!("Buyer cancelled unpaid pending order ({r})"),
                                None => "Buyer cancelled unpaid pending order".into(),
                            };
                            push_timeline_entry(
                                &mut order,
                                OrderTimelineEntry {
                                    event_id: rid.to_string(),
                                    timestamp: ts,
                                    actor_pubkey: sender.to_string(),
                                    kind: OrderMessageKind::StatusUpdate,
                                    status: Some("cancelled".into()),
                                    summary: cancel_summary,
                                    reopens_event_id: None,
                                    tracking_number: None,
                                    carrier: None,
                                },
                            );
                            order.updated_at = order.updated_at.max(ts);
                        }
                    }
                    continue;
                }

                let Some(parsed_status) = OrderStatus::from_str(raw_status) else {
                    continue;
                };
                // Enforce unpaid reopen guard (`P1-153`): never reopen an unpaid order directly
                // into `Confirmed`/`Paid` — restore `Pending` instead.
                let mut effective_wire_status = if raw_lower == "accepted" {
                    "accepted".to_string()
                } else if raw_lower == "shipped" {
                    "shipped".to_string()
                } else {
                    parsed_status.as_str().to_string()
                };
                if let Some(ref ro_id) = reopens_id {
                    let cur_res = resolve_causal_order_status_detailed(&transitions);
                    let active_pre = cur_res
                        .as_ref()
                        .and_then(|r| r.active_cancellation.as_ref())
                        .map(|c| c.pre_cancel_status.as_str());
                    if order.paid_at.is_none()
                        && order.payment_verified_at.is_none()
                        && active_pre.is_some_and(|p| p == "pending" || p == "accepted" || p == "invoiced")
                        && matches!(
                            effective_wire_status.as_str(),
                            "confirmed" | "paid"
                        )
                    {
                        log::warn!(
                            "Clamping unpaid reopen {} on order {} from '{}' to pre-cancel 'pending'",
                            ro_id,
                            order.order_id,
                            effective_wire_status
                        );
                        effective_wire_status = "pending".to_string();
                    }
                }

                // Check causal resolution BEFORE/AFTER so side-effects (like `shipped_at` or
                // `payment_verified_at`) only apply if the transition actually took effect!
                let before_res = resolve_causal_order_status_detailed(&transitions);
                transitions.push(StatusTransitionRecord {
                    event_id: rid.to_string(),
                    timestamp: ts,
                    status: effective_wire_status.clone(),
                    reopens_event_id: reopens_id.clone(),
                });
                let after_res = resolve_causal_order_status_detailed(&transitions);
                let transition_effective = after_res.as_ref().is_some_and(|after| {
                    after.active_cancellation.is_none()
                        || matches!(effective_wire_status.as_str(), "cancelled" | "canceled")
                });
                if transition_effective {
                    if raw_lower == "shipped" {
                        order.shipping_status = Some(ShippingStatus::Shipped);
                        order.shipped_at = order.shipped_at.or(Some(ts));
                    }
                    if matches!(
                        effective_wire_status.as_str(),
                        "confirmed" | "paid" | "processing"
                    ) && (order.paid_at.is_some()
                        || (matches!(effective_wire_status.as_str(), "confirmed" | "paid")
                            && order.payment_proof.is_some()))
                    {
                        order.paid_at = order.paid_at.or(Some(ts));
                        order.payment_verified_at = order.payment_verified_at.or(Some(ts));
                    }
                }
                let reopened_applied = before_res
                    .as_ref()
                    .and_then(|r| r.active_cancellation.as_ref())
                    .is_some()
                    && after_res
                        .as_ref()
                        .and_then(|r| r.active_cancellation.as_ref())
                        .is_none();

                let note_msg = msg
                    .payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .filter(|m| !m.trim().is_empty());
                let summary = if reopened_applied {
                    format!("Order reopened ({})", effective_wire_status)
                } else if reopens_id.is_some() {
                    format!("Ignored invalid reopen ({})", effective_wire_status)
                } else if raw_lower == "accepted" {
                    match note_msg {
                        Some(note) => format!("Merchant accepted order ({note})"),
                        None => "Merchant accepted order".to_string(),
                    }
                } else if let Some(note) = note_msg {
                    format!("Status → {} ({note})", effective_wire_status)
                } else {
                    format!("Status updated to {}", effective_wire_status)
                };
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: rid.to_string(),
                        timestamp: ts,
                        actor_pubkey: sender.to_string(),
                        kind: OrderMessageKind::StatusUpdate,
                        status: Some(effective_wire_status),
                        summary,
                        reopens_event_id: reopens_id,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                order.updated_at = order.updated_at.max(ts);
            }
            Some(OrderMessageType::ShippingUpdate) => {
                if !sender_is_merchant(&order.merchant_pubkey, Some(sender)) {
                    continue;
                }
                // CRITICAL (`P1-153`): A `ShippingUpdate` MUST NOT bypass an active `Cancelled`
                // order state! Only a valid causal `reopens` status update may exit `Cancelled`.
                let cur_res = resolve_causal_order_status_detailed(&transitions);
                if cur_res
                    .as_ref()
                    .and_then(|r| r.active_cancellation.as_ref())
                    .is_some()
                {
                    log::warn!(
                        "Ignoring ShippingUpdate {} on cancelled order {} (cannot bypass Cancelled)",
                        rid,
                        order.order_id
                    );
                    continue;
                }

                let tracking = msg.payload.get("tracking_number").and_then(|v| v.as_str());
                let carrier = msg.payload.get("carrier").and_then(|v| v.as_str());
                let tracking_url = msg
                    .payload
                    .get("tracking_url")
                    .and_then(|v| v.as_str())
                    .and_then(sanitize_commerce_http_url);
                let status_str = msg.payload.get("status").and_then(|v| v.as_str());
                let download_url = msg
                    .payload
                    .get("download_url")
                    .and_then(|v| v.as_str())
                    .and_then(sanitize_commerce_http_url);
                let license_key = msg.payload.get("license_key").and_then(|v| v.as_str());
                let content_hash = msg.payload.get("content_hash").and_then(|v| v.as_str());

                if let Some(t) = tracking.filter(|s| !s.trim().is_empty()) {
                    order.tracking_number = Some(t.trim().to_string());
                }
                if let Some(c) = carrier.filter(|s| !s.trim().is_empty()) {
                    order.carrier = Some(c.trim().to_string());
                }
                if let Some(ref tu) = tracking_url {
                    order.tracking_url = Some(tu.clone());
                }
                if let Some(ref du) = download_url {
                    order.download_url = Some(du.clone());
                }
                if let Some(k) = license_key.filter(|s| !s.trim().is_empty()) {
                    order.license_key = Some(k.trim().to_string());
                }
                if let Some(h) = content_hash.filter(|s| !s.trim().is_empty()) {
                    order.digital_content_hash = Some(h.trim().to_string());
                }
                let effective_ship_status = status_str
                    .and_then(ShippingStatus::from_str)
                    .or_else(|| {
                        (tracking.is_some_and(|s| !s.trim().is_empty())
                            || carrier.is_some_and(|s| !s.trim().is_empty())
                            || tracking_url.is_some())
                        .then_some(ShippingStatus::Shipped)
                    });
                if let Some(ship_status) = effective_ship_status {
                    order.shipping_status = Some(ship_status);
                    if ship_status == ShippingStatus::Shipped {
                        order.shipped_at = order.shipped_at.or(Some(ts));
                    } else if ship_status == ShippingStatus::Delivered {
                        order.delivered_at = Some(ts);
                        if order.download_url.is_some() || order.license_key.is_some() {
                            transitions.push(StatusTransitionRecord {
                                event_id: rid.to_string(),
                                timestamp: ts,
                                status: "completed".into(),
                                reopens_event_id: None,
                            });
                        }
                    }
                }
                let eta_str = msg
                    .payload
                    .get("eta")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut summary = if download_url.is_some() || license_key.is_some() {
                    "Digital delivery details received".to_string()
                } else if let Some(trk) = tracking.filter(|s| !s.trim().is_empty()) {
                    format!(
                        "Shipped via {} (tracking: {})",
                        carrier.unwrap_or("carrier"),
                        trk.trim()
                    )
                } else {
                    format!(
                        "Fulfillment updated: {}",
                        status_str.unwrap_or("in progress")
                    )
                };
                if let Some(eta) = eta_str {
                    summary.push_str(&format!(" (ETA: {eta})"));
                }
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: rid.to_string(),
                        timestamp: ts,
                        actor_pubkey: sender.to_string(),
                        kind: OrderMessageKind::ShippingUpdate,
                        status: status_str.map(str::to_string),
                        summary,
                        reopens_event_id: None,
                        tracking_number: tracking.map(|s| s.trim().to_string()),
                        carrier: carrier.map(|s| s.trim().to_string()),
                    },
                );
                order.updated_at = order.updated_at.max(ts);
            }
            Some(OrderMessageType::Message) => {
                let is_participant = sender_is_buyer(&order.buyer_pubkey, Some(sender))
                    || sender_is_merchant(&order.merchant_pubkey, Some(sender));
                if !is_participant {
                    continue;
                }
                let text = msg
                    .payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let is_refund = msg
                    .payload
                    .get("refund_request")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !text.is_empty() {
                    push_chat_entry(
                        &mut order,
                        OrderChatEntry {
                            event_id: rid.to_string(),
                            sender_pubkey: sender.to_string(),
                            timestamp: ts,
                            body: text.to_string(),
                        },
                    );
                }
                if is_refund && sender_is_buyer(&order.buyer_pubkey, Some(sender)) {
                    order.refund_requested = true;
                    if projected_return_request.is_none() {
                        projected_return_request = Some(OrderReturnRequestRecord {
                            order_id: order.order_id.clone(),
                            request_rumor_id: rid.to_string(),
                            request_kind: ReturnRequestKind::Refund,
                            reason: text.to_string(),
                            requested_by: sender.to_string(),
                            requested_at: ts,
                            resolution: ReturnRequestResolution::PendingReview,
                        });
                    }
                }
                push_timeline_entry(
                    &mut order,
                    OrderTimelineEntry {
                        event_id: rid.to_string(),
                        timestamp: ts,
                        actor_pubkey: sender.to_string(),
                        kind: OrderMessageKind::Message,
                        status: None,
                        summary: if is_refund {
                            format!("Refund requested: {text}")
                        } else {
                            text.to_string()
                        },
                        reopens_event_id: None,
                        tracking_number: None,
                        carrier: None,
                    },
                );
                order.updated_at = order.updated_at.max(ts);
            }
            None => {}
        }
    }

    // Apply final deterministic causal status resolution.
    if let Some(res) = resolve_causal_order_status_detailed(&transitions) {
        order.status = map_causal_status_to_enum(&res.effective_status);
        order.reopened_from = res.last_reopened_event_id;
    }

    let proj_order_key = composite_order_key_for_order(&order);
    if !projected_encrypted_files.is_empty() {
        set_order_encrypted_files(&proj_order_key, projected_encrypted_files);
    }
    if let Some(ret_rec) = projected_return_request {
        record_order_return_request(&proj_order_key, ret_rec);
    }

    Some(ProjectedOrderOutcome {
        order,
        pending_seller_proofs,
    })
}

/// Reproject one scoped order from `ShopDatabase`'s durable rumor log, run serialized
/// seller payment verification under `order_verify_mutex(&order_key)` when applicable
/// (never claiming proofs on `Cancelled` orders!), and upsert into DB + reactive signal.
async fn reproject_and_persist_order(
    db: &ShopDatabase,
    order_key: &str,
    my_pubkey: &str,
    is_seller_side: bool,
) -> Result<()> {
    let mutex = order_verify_mutex(order_key);
    let _guard = mutex.lock().await;

    let rumors = db.load_order_rumors_for_key(order_key).await?;
    if rumors.is_empty() {
        return Ok(());
    }
    let existing_base = if dioxus::core::Runtime::try_current().is_some() {
        let list = if is_seller_side {
            SELLER_ORDERS.peek()
        } else {
            BUYER_ORDERS.peek()
        };
        list.iter()
            .find(|o| composite_order_key_for_order(o) == order_key)
            .cloned()
    } else {
        None
    };
    let existing_base = match existing_base {
        Some(o) => Some(o),
        None => {
            if let Some(first) = rumors.first()
                && !first.buyer_pubkey.is_empty()
                && !first.merchant_pubkey.is_empty()
            {
                db.get_order_scoped(
                    &first.order_id,
                    &first.buyer_pubkey,
                    &first.merchant_pubkey,
                )
                .await
                .ok()
                .flatten()
            } else {
                None
            }
        }
    };

    let Some(mut outcome) = project_order_from_rumors(
        existing_base.as_ref(),
        &rumors,
        my_pubkey,
        is_seller_side,
        now_secs(),
        compute_authoritative_seller_total,
    ) else {
        return Ok(());
    };

    // Serialized seller-side payment verification (never claim proofs on Cancelled orders!).
    let mut auto_confirmed_buyer: Option<(String, String)> = None;
    if is_seller_side
        && outcome.order.status != OrderStatus::Cancelled
        && outcome.order.payment_verified_at.is_none()
        && !outcome.order.price_unverified
    {
        for pending in &outcome.pending_seller_proofs {
            if outcome.order.status == OrderStatus::Cancelled
                || outcome.order.payment_verified_at.is_some()
            {
                break;
            }
            if verify_incoming_seller_payment(
                &outcome.order,
                pending.method.as_deref(),
                &pending.proof,
            )
            .await
            {
                outcome.order.paid_at = Some(pending.timestamp);
                outcome.order.payment_verified_at = Some(pending.timestamp);
                if let Some(ref verified_method) = pending.method {
                    outcome.order.payment_method = Some(verified_method.clone());
                }
                outcome.order.payment_proof = Some(pending.proof.clone());
                if outcome.order.status == OrderStatus::Pending {
                    outcome.order.status = OrderStatus::Confirmed;
                    auto_confirmed_buyer = Some((
                        outcome.order.buyer_pubkey.clone(),
                        outcome.order.order_id.clone(),
                    ));
                }
                if let Some(entry) = outcome
                    .order
                    .timeline
                    .iter_mut()
                    .find(|e| e.event_id.eq_ignore_ascii_case(&pending.rumor_id))
                {
                    entry.status = Some("confirmed".into());
                    let base = if pending.is_kind17 {
                        "Kind-17 payment receipt verified"
                    } else {
                        "Payment proof cryptographically verified"
                    };
                    entry.summary = append_receipt_note(base, pending.receipt_note.as_deref());
                }
                outcome.order.updated_at = outcome.order.updated_at.max(pending.timestamp);
                break;
            }
        }
    }

    upsert_projected_order(outcome.order, is_seller_side).await?;

    if let Some((buyer_pk, oid_notify)) = auto_confirmed_buyer {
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

    Ok(())
}

/// Migrate any staged `pending:...` or `claim:...` out-of-order rumors into a newly
/// resolved canonical `composite_order_key` (`v2:...`).
async fn migrate_staged_rumors_to_order(
    db: &ShopDatabase,
    staging_key: &str,
    target_order_key: &str,
    order_id: &str,
    buyer_pubkey: &str,
    merchant_pubkey: &str,
) -> Result<usize> {
    let staged = db.load_order_rumors_for_key(staging_key).await?;
    if staged.is_empty() {
        return Ok(0);
    }
    let count = staged.len();
    for mut rec in staged {
        rec.order_key = target_order_key.to_string();
        rec.order_id = order_id.to_string();
        rec.buyer_pubkey = buyer_pubkey.to_ascii_lowercase();
        rec.merchant_pubkey = merchant_pubkey.to_ascii_lowercase();
        db.save_order_rumor(&rec).await?;
    }
    let _ = db.delete_order_rumors(staging_key).await;
    Ok(count)
}

/// Replay any durably stored order rumors on startup/account restore so out-of-order
/// receipts, reopens, and Event Market handoffs converge deterministically across restarts.
pub(super) async fn reconcile_persisted_order_rumors(
    db: &ShopDatabase,
    my_pubkey: &str,
) -> Result<()> {
    let my_pk = my_pubkey.trim().to_ascii_lowercase();
    let all_rumors = db.load_all_order_rumors().await?;
    if all_rumors.is_empty() {
        return Ok(());
    }

    // Collect known composite keys & claim_ref index from restored orders and rumors.
    let mut claim_to_scope: HashMap<String, (String, String, String, String)> = HashMap::new();
    let mut pair_oid_to_scope: HashMap<String, (String, String, String, String)> = HashMap::new();
    let mut order_keys_to_replay: HashMap<String, bool> = HashMap::new();

    if dioxus::core::Runtime::try_current().is_some() {
        for o in BUYER_ORDERS.peek().iter() {
            let key = composite_order_key_for_order(o);
            order_keys_to_replay.entry(key.clone()).or_insert(false);
            pair_oid_to_scope.insert(
                pending_order_key(&o.order_id, &o.buyer_pubkey, &o.merchant_pubkey),
                (
                    key.clone(),
                    o.order_id.clone(),
                    o.buyer_pubkey.clone(),
                    o.merchant_pubkey.clone(),
                ),
            );
            if let Some(ref cref) = o.pickup_claim_ref {
                claim_to_scope.insert(
                    claim_staging_key(cref),
                    (
                        key,
                        o.order_id.clone(),
                        o.buyer_pubkey.clone(),
                        o.merchant_pubkey.clone(),
                    ),
                );
            }
        }
        for o in SELLER_ORDERS.peek().iter() {
            let key = composite_order_key_for_order(o);
            order_keys_to_replay.insert(key.clone(), true);
            pair_oid_to_scope.insert(
                pending_order_key(&o.order_id, &o.buyer_pubkey, &o.merchant_pubkey),
                (
                    key.clone(),
                    o.order_id.clone(),
                    o.buyer_pubkey.clone(),
                    o.merchant_pubkey.clone(),
                ),
            );
            if let Some(ref cref) = o.pickup_claim_ref {
                claim_to_scope.insert(
                    claim_staging_key(cref),
                    (
                        key,
                        o.order_id.clone(),
                        o.buyer_pubkey.clone(),
                        o.merchant_pubkey.clone(),
                    ),
                );
            }
        }
    }

    for rec in &all_rumors {
        if rec.order_key.starts_with("v2:") && !rec.buyer_pubkey.is_empty() && !rec.merchant_pubkey.is_empty() {
            let is_seller = rec.merchant_pubkey.eq_ignore_ascii_case(&my_pk);
            order_keys_to_replay.entry(rec.order_key.clone()).or_insert(is_seller);
            pair_oid_to_scope
                .entry(pending_order_key(
                    &rec.order_id,
                    &rec.buyer_pubkey,
                    &rec.merchant_pubkey,
                ))
                .or_insert_with(|| {
                    (
                        rec.order_key.clone(),
                        rec.order_id.clone(),
                        rec.buyer_pubkey.clone(),
                        rec.merchant_pubkey.clone(),
                    )
                });
        }
    }

    // Migrate any staged `pending:` or `claim:` rumors whose target order is now known.
    let staged_keys: HashSet<String> = all_rumors
        .iter()
        .filter(|r| r.order_key.starts_with("pending:") || r.order_key.starts_with("claim:"))
        .map(|r| r.order_key.clone())
        .collect();
    for sk in staged_keys {
        let target = pair_oid_to_scope
            .get(&sk)
            .or_else(|| claim_to_scope.get(&sk));
        if let Some((okey, oid, buyer, merchant)) = target {
            let _ = migrate_staged_rumors_to_order(db, &sk, okey, oid, buyer, merchant).await;
            let is_seller = merchant.eq_ignore_ascii_case(&my_pk);
            order_keys_to_replay.entry(okey.clone()).or_insert(is_seller);
        }
    }

    for (order_key, is_seller_side) in order_keys_to_replay {
        if let Err(e) = reproject_and_persist_order(db, &order_key, &my_pk, is_seller_side).await {
            log::warn!("Reproject failed for persisted order {order_key}: {e}");
        }
    }
    Ok(())
}

/// Find an existing order matching `(order_id, my_pubkey, counterparty)` in either buyer or
/// seller role (checking both reactive signals and `ShopDatabase`).
async fn lookup_existing_scoped_order(
    db: &ShopDatabase,
    order_id: &str,
    my_pubkey: &str,
    counterparty: &str,
) -> Option<(ShopOrder, bool)> {
    if dioxus::core::Runtime::try_current().is_some() {
        if let Some(o) = find_order_by_scope(&BUYER_ORDERS.peek(), order_id, my_pubkey, counterparty)
        {
            return Some((o.clone(), false));
        }
        if let Some(o) =
            find_order_by_scope(&SELLER_ORDERS.peek(), order_id, counterparty, my_pubkey)
        {
            return Some((o.clone(), true));
        }
    }
    if let Ok(Some(o)) = db.get_order_scoped(order_id, my_pubkey, counterparty).await {
        return Some((o, false));
    }
    if let Ok(Some(o)) = db.get_order_scoped(order_id, counterparty, my_pubkey).await {
        return Some((o, true));
    }
    None
}

/// Find an existing order carrying a matching Event Market `pickup_claim_ref`.
fn lookup_existing_order_by_claim_ref(claim_ref: &str) -> Option<(ShopOrder, bool)> {
    let target = claim_ref.trim();
    if target.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return None;
    }
    if let Some(o) = SELLER_ORDERS.peek().iter().find(|o| {
        o.pickup_claim_ref
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(target))
    }) {
        return Some((o.clone(), true));
    }
    if let Some(o) = BUYER_ORDERS.peek().iter().find(|o| {
        o.pickup_claim_ref
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(target))
    }) {
        return Some((o.clone(), false));
    }
    None
}

/// Direct compatibility entry point for processing a decoded `OrderMessageContent` with its
/// authenticated `sender_pubkey` and real 64-hex `rumor_event_id`.
///
/// Synthesizes a validated Kind-16 rumor and delegates into the same deterministic causal
/// projection + scoped persistence path so legacy/direct callers observe identical invariants.
pub async fn process_order_message_with_id(
    msg: &OrderMessageContent,
    sender_pubkey: Option<&str>,
    rumor_event_id: Option<&str>,
) -> Result<()> {
    let my_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Not authenticated - order message will be reprocessed".to_string())?;
    let Some(sender_hex) = sender_pubkey.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let sender_pk = PublicKey::parse(sender_hex)
        .map_err(|e| format!("Invalid sender pubkey '{sender_hex}': {e}"))?;
    let my_pk = PublicKey::parse(&my_pubkey)
        .map_err(|e| format!("Invalid local pubkey: {e}"))?;
    let (mut tags, content) = build_order_message_wire_parts(msg);
    if !tags.iter().any(|t| t.kind() == "p") {
        // If sender is us, resolve counterparty from existing scoped order.
        let p_target = if sender_hex.eq_ignore_ascii_case(&my_pubkey) {
            let cp = BUYER_ORDERS
                .peek()
                .iter()
                .find(|o| o.order_id == msg.order_id)
                .map(|o| o.merchant_pubkey.clone())
                .or_else(|| {
                    SELLER_ORDERS
                        .peek()
                        .iter()
                        .find(|o| o.order_id == msg.order_id)
                        .map(|o| o.buyer_pubkey.clone())
                });
            match cp.and_then(|hex| PublicKey::parse(&hex).ok()) {
                Some(pk) => pk,
                None => return Ok(()),
            }
        } else {
            my_pk
        };
        tags.push(Tag::public_key(p_target));
    }
    let mut rumor = nostr::event::UnsignedEvent::new(
        sender_pk,
        Timestamp::from(msg.timestamp),
        Kind::Custom(KIND_ORDER_MESSAGE),
        tags,
        content,
    );
    if let Some(id_hex) = rumor_event_id.filter(|id| is_valid_nostr_event_id_hex(id))
        && let Ok(eid) = EventId::from_hex(id_hex)
    {
        rumor.id = Some(eid);
    } else {
        rumor.ensure_id();
    }
    apply_commerce_rumor(&rumor).await
}

/// Live ingestion entry point called by `dms/sync.rs` whenever a NIP-17 `kind 1059`
/// gift wrap unwraps to a commerce rumor (`kind 16`, `kind 17`, or order-scoped `kind 14`).
///
/// NEVER inserts `gift_wrap_id` into `PROCESSED_ORDER_EVENTS` until durable rumor persistence
/// and deterministic projection succeed (`P1-25`).
pub fn ingest_unwrapped_commerce_rumor(
    gift_wrap_id: String,
    unwrapped: &nostr::nips::nip59::UnwrappedGift,
) {
    {
        let seen = PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if seen.contains(&gift_wrap_id) {
            return;
        }
    }
    {
        let mut inflight = IN_FLIGHT_ORDER_WRAPS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !inflight.insert(gift_wrap_id.clone()) {
            return;
        }
    }

    let rumor = unwrapped.rumor.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("commerce_rumor_ingest", async move {
        let outcome = apply_commerce_rumor(&rumor).await;
        IN_FLIGHT_ORDER_WRAPS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&gift_wrap_id);
        match outcome {
            Ok(()) => {
                PROCESSED_ORDER_EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(gift_wrap_id, ());
            }
            Err(e) => {
                log::warn!(
                    "Commerce rumor ingest deferred (will retry, not marking wrap processed): {e}"
                );
            }
        }
    });
}

/// Validate, durably persist, and deterministically project a single unwrapped NIP-17
/// commerce rumor (`kind 16`, `kind 17`, or order-scoped `kind 14`).
pub(super) async fn apply_commerce_rumor(rumor: &nostr::event::UnsignedEvent) -> Result<()> {
    let my_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Not authenticated".to_string())?;
    let db = super::ensure_shop_db_for_current_account().await?;

    let mut owned_rumor = rumor.clone();
    owned_rumor.ensure_id();
    let Some(rumor_id) = owned_rumor.id.map(|id| id.to_hex().to_ascii_lowercase()) else {
        return Err("Commerce rumor lacks deterministic ID".to_string());
    };

    // Strict two-party participant validation (`P1-154`): rejects multi-p, missing p,
    // self-addressed, or unrelated rumors before touching DB or state.
    let participants = match validate_commerce_participants(&owned_rumor, &my_pubkey) {
        Ok(p) => p,
        Err(reason) => {
            log::warn!("Rejecting commerce rumor {rumor_id}: {reason}");
            return Ok(());
        }
    };

    let kind_num = owned_rumor.kind.as_u16();
    let rumor_json = serde_json::to_string(&owned_rumor)
        .map_err(|e| format!("Failed to serialize commerce rumor: {e}"))?;
    let ts = owned_rumor.created_at.as_secs();

    // 1. Handle Open Markets v2 Merchant↔Organizer `future_market_*` rumors (keyed by `claim_ref`,
    //    never carrying `order_id` or buyer pubkey!).
    if kind_num == KIND_ORDER_MESSAGE {
        match parse_future_market_handoff_rumor(&owned_rumor) {
            Ok(Some(handoff)) => {
                if let Some((order, is_seller_side)) =
                    lookup_existing_order_by_claim_ref(&handoff.claim_ref)
                {
                    let order_key = composite_order_key_for_order(&order);
                    let rec = PersistedOrderRumor {
                        order_key: order_key.clone(),
                        order_id: order.order_id.clone(),
                        buyer_pubkey: order.buyer_pubkey.to_ascii_lowercase(),
                        merchant_pubkey: order.merchant_pubkey.to_ascii_lowercase(),
                        rumor_id,
                        created_at: ts,
                        sender_pubkey: participants.sender_pubkey,
                        kind: kind_num,
                        rumor_json,
                    };
                    db.save_order_rumor(&rec).await?;
                    reproject_and_persist_order(&db, &order_key, &my_pubkey, is_seller_side)
                        .await?;
                } else {
                    // Out-of-order handoff arrived before order creation — stage under `claim:<ref>`.
                    let stage_key = claim_staging_key(&handoff.claim_ref);
                    let rec = PersistedOrderRumor {
                        order_key: stage_key,
                        order_id: String::new(),
                        buyer_pubkey: String::new(),
                        merchant_pubkey: String::new(),
                        rumor_id,
                        created_at: ts,
                        sender_pubkey: participants.sender_pubkey,
                        kind: kind_num,
                        rumor_json,
                    };
                    db.save_order_rumor(&rec).await?;
                }
                return Ok(());
            }
            Err(e) => {
                log::warn!("Rejecting invalid future_market_* rumor {rumor_id}: {e}");
                return Ok(());
            }
            Ok(None) => {}
        }
    }

    // 2. Extract `order_id` and validate Kind-16 / Kind-17 / Kind-14 structure.
    let (order_id, is_order_creation, parsed_claim_ref): (String, bool, Option<String>) =
        if kind_num == KIND_PAYMENT_RECEIPT {
            let oid = first_tag_value(&owned_rumor.tags, "order").unwrap_or_default();
            if oid.trim().is_empty() {
                return Ok(());
            }
            (oid.trim().to_string(), false, None)
        } else if kind_num == KIND_COMMERCE_CHAT {
            let Some(subj) = parse_kind14_order_chat_subject(&owned_rumor) else {
                return Ok(());
            };
            (subj, false, None)
        } else if kind_num == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE {
            let Some((oid, _)) = parse_order_encrypted_file_rumor(&owned_rumor) else {
                return Ok(());
            };
            (oid, false, None)
        } else if kind_num == KIND_ORDER_MESSAGE {
            let Some(msg) = decode_validated_kind16_rumor(&owned_rumor) else {
                return Ok(());
            };
            if msg.order_id.trim().is_empty() {
                return Ok(());
            }
            let is_creation = msg.get_type() == Some(OrderMessageType::OrderCreation);
            let claim_ref = msg
                .payload
                .get("pickup_claim_ref")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            (msg.order_id.trim().to_string(), is_creation, claim_ref)
        } else {
            return Ok(());
        };

    // 3. Resolve exact composite `(order_id, buyer_pubkey, merchant_pubkey)` scope, OR stage
    //    out-of-order rumor until Type-1 `OrderCreation` arrives (`P1-25`, `P1-154`).
    let existing = lookup_existing_scoped_order(
        &db,
        &order_id,
        &my_pubkey,
        &participants.counterparty_pubkey,
    )
    .await;

    let (buyer_pubkey, merchant_pubkey, is_seller_side) = if let Some((ord, is_seller)) = existing {
        (
            ord.buyer_pubkey.to_ascii_lowercase(),
            ord.merchant_pubkey.to_ascii_lowercase(),
            is_seller,
        )
    } else if is_order_creation {
        if participants.is_self_copy {
            (
                my_pubkey.clone(),
                participants.counterparty_pubkey.clone(),
                false,
            )
        } else {
            (
                participants.sender_pubkey.clone(),
                my_pubkey.clone(),
                true,
            )
        }
    } else {
        // Out-of-order receipt, status/reopen, shipping update, or chat arrived before Type-1!
        // Persist durably under the pair-scoped staging key so it replays when Type-1 arrives.
        let stage_key = pending_order_key(&order_id, &my_pubkey, &participants.counterparty_pubkey);
        let rec = PersistedOrderRumor {
            order_key: stage_key,
            order_id,
            buyer_pubkey: String::new(),
            merchant_pubkey: String::new(),
            rumor_id,
            created_at: ts,
            sender_pubkey: participants.sender_pubkey,
            kind: kind_num,
            rumor_json,
        };
        db.save_order_rumor(&rec).await?;
        return Ok(());
    };

    let order_key = composite_order_key(&order_id, &buyer_pubkey, &merchant_pubkey);
    let rec = PersistedOrderRumor {
        order_key: order_key.clone(),
        order_id: order_id.clone(),
        buyer_pubkey: buyer_pubkey.clone(),
        merchant_pubkey: merchant_pubkey.clone(),
        rumor_id,
        created_at: ts,
        sender_pubkey: participants.sender_pubkey,
        kind: kind_num,
        rumor_json,
    };
    // Persist durably BEFORE any projection or marking `PROCESSED_ORDER_EVENTS`.
    db.save_order_rumor(&rec).await?;

    // Migrate any earlier out-of-order staged rumors for this `(order_id, pair)` or `claim_ref`.
    let pending_key = pending_order_key(&order_id, &buyer_pubkey, &merchant_pubkey);
    let _ = migrate_staged_rumors_to_order(
        &db,
        &pending_key,
        &order_key,
        &order_id,
        &buyer_pubkey,
        &merchant_pubkey,
    )
    .await;
    if let Some(ref cref) = parsed_claim_ref {
        let ckey = claim_staging_key(cref);
        let _ = migrate_staged_rumors_to_order(
            &db,
            &ckey,
            &order_key,
            &order_id,
            &buyer_pubkey,
            &merchant_pubkey,
        )
        .await;
    }

    reproject_and_persist_order(&db, &order_key, &my_pubkey, is_seller_side).await
}

/// Paginated NIP-17 gift wrap catch-up sync for marketplace orders (`P1-25`, `P1-156`).
///
/// Walks backwards via `until` pages (removing the hard `.limit(100)` truncation cap),
/// unwraps all new gift wraps, sorts commerce rumors chronologically by `(created_at, rumor_id)`,
/// and ONLY inserts wrap IDs into `PROCESSED_ORDER_EVENTS` after durable persistence succeeds.
pub async fn listen_for_order_updates() -> Result<()> {
    const PAGE_SIZE: usize = 250;
    const MAX_PAGES: usize = 20;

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

    let mut all_wraps: Vec<NostrEvent> = Vec::new();
    let mut seen_wrap_ids: HashSet<String> = HashSet::new();
    let mut cursor_until: Option<u64> = None;

    for _page in 0..MAX_PAGES {
        let mut filter = Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(my_pubkey)
            .limit(PAGE_SIZE);
        if let Some(until_ts) = cursor_until {
            filter = filter.until(Timestamp::from(until_ts));
        }
        let page_events = crate::stores::relay::connection::fetch_events_from_relays(
            &client,
            filter,
            dm_relays.clone(),
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("Failed to fetch gift wraps: {}", e))?;

        let raw_count = page_events.len();
        let mut oldest_ts: Option<u64> = None;
        let mut added_any = false;
        for ev in page_events.into_iter() {
            let ts = ev.created_at.as_secs();
            oldest_ts = Some(oldest_ts.map_or(ts, |prev| prev.min(ts)));
            if seen_wrap_ids.insert(ev.id.to_hex()) {
                all_wraps.push(ev);
                added_any = true;
            }
        }
        if raw_count < PAGE_SIZE || !added_any {
            break;
        }
        let Some(next_oldest) = oldest_ts else {
            break;
        };
        let next_cursor = next_oldest.saturating_sub(1);
        if next_cursor == 0 || cursor_until.is_some_and(|prev| next_cursor >= prev) {
            break;
        }
        cursor_until = Some(next_cursor);
    }

    let Some(signer) = crate::stores::signer::get_signer().map(|s| s.as_nostr_signer()) else {
        return Ok(());
    };
    let is_local = crate::stores::signer::is_active_signer_local();

    let mut unwrapped_batch: Vec<(String, nostr::event::UnsignedEvent)> = Vec::new();
    let mut non_commerce_wraps: Vec<String> = Vec::new();

    for event in &all_wraps {
        let event_id = event.id.to_hex();
        if PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&event_id)
        {
            continue;
        }
        if let Ok(unwrapped) =
            crate::stores::signer::unwrap_gift_wrap_typed(&*signer, event, is_local).await
        {
            let is_commerce = nostrblue_protocol::nip99_commerce::is_commerce_rumor(
                &unwrapped.rumor,
            ) || parse_kind14_order_chat_subject(&unwrapped.rumor).is_some()
                || parse_order_encrypted_file_rumor(&unwrapped.rumor).is_some();
            if is_commerce {
                unwrapped_batch.push((event_id, unwrapped.rumor));
            } else {
                non_commerce_wraps.push(event_id);
            }
        }
    }

    // Sort commerce rumors chronologically by `(created_at, rumor_id)` before ingestion.
    unwrapped_batch.sort_compact_by(|(_, a), (_, b)| {
        let a_id = a.id.map(|i| i.to_hex()).unwrap_or_default();
        let b_id = b.id.map(|i| i.to_hex()).unwrap_or_default();
        a.created_at
            .as_secs()
            .cmp(&b.created_at.as_secs())
            .then_with(|| a_id.cmp(&b_id))
    });

    for (wrap_id, rumor) in unwrapped_batch {
        match apply_commerce_rumor(&rumor).await {
            Ok(()) => {
                PROCESSED_ORDER_EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(wrap_id, ());
            }
            Err(e) => {
                log::warn!("Failed to apply commerce rumor (will retry next sync): {e}");
            }
        }
    }
    for wrap_id in non_commerce_wraps {
        PROCESSED_ORDER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(wrap_id, ());
    }
    Ok(())
}

#[cfg(test)]
mod order_sync_tests {
    use super::*;
    use nostr::event::FinalizeUnsignedEvent;
    use nostr::key::Keys;
    use nostrblue_protocol::nip99_commerce::{
        build_future_market_handoff_rumor_parts, build_kind14_order_chat_tags,
        derive_pickup_claim_bundle, FutureMarketHandoffRumor,
    };

    fn persisted_from_rumor(
        order_key: &str,
        order_id: &str,
        buyer: &str,
        merchant: &str,
        rumor: &nostr::event::UnsignedEvent,
    ) -> PersistedOrderRumor {
        let mut owned = rumor.clone();
        owned.ensure_id();
        PersistedOrderRumor {
            order_key: order_key.to_string(),
            order_id: order_id.to_string(),
            buyer_pubkey: buyer.to_ascii_lowercase(),
            merchant_pubkey: merchant.to_ascii_lowercase(),
            rumor_id: owned.id.unwrap().to_hex().to_ascii_lowercase(),
            created_at: owned.created_at.as_secs(),
            sender_pubkey: owned.pubkey.to_hex().to_ascii_lowercase(),
            kind: owned.kind.as_u16(),
            rumor_json: serde_json::to_string(&owned).unwrap(),
        }
    }

    fn make_kind16(
        sender: &Keys,
        recipient: PublicKey,
        ts: u64,
        msg: &OrderMessageContent,
    ) -> nostr::event::UnsignedEvent {
        let (mut tags, content) = build_order_message_wire_parts(msg);
        tags.push(Tag::public_key(recipient));
        let mut r = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize_unsigned(sender.public_key());
        r.ensure_id();
        r
    }

    fn exact_total_eval(total: u64) -> impl Fn(&SellerTotalContext<'_>) -> std::result::Result<SellerTotalBreakdown, SellerPriceError> {
        move |_| {
            Ok(SellerTotalBreakdown {
                total_minor: total,
                native_minor: total,
                fiat_converted_minor: 0,
            })
        }
    }

    #[test]
    fn out_of_order_reopen_and_receipt_converge_deterministically() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-ooo-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:coffee"),
            quantity: 1,
        };
        let mut create_msg = OrderMessageContent::new_order(oid, vec![item], None, 15_000, None);
        create_msg.timestamp = 100;
        let r_create = make_kind16(&buyer, merchant.public_key(), 100, &create_msg);

        // Kind-17 receipt at t=110
        let mut r_receipt = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), "paid")
            .tags([
                Tag::public_key(merchant.public_key()),
                Tag::custom("order", [oid]),
                Tag::custom("payment", ["scruple", "ecash", "scruplepay_settled:inv_1:req_1"]),
                Tag::custom("amount", ["15000"]),
            ])
            .custom_created_at(Timestamp::from(110))
            .finalize_unsigned(buyer.public_key());
        r_receipt.ensure_id();

        // Merchant confirms at t=120, cancels at t=200, reopens at t=300 referencing cancel's 64-hex ID.
        let mut confirm_msg = OrderMessageContent::new_status(oid, "confirmed", None);
        confirm_msg.timestamp = 120;
        let r_confirm = make_kind16(&merchant, buyer.public_key(), 120, &confirm_msg);

        let mut cancel_msg = OrderMessageContent::new_status(oid, "cancelled", Some("oops"));
        cancel_msg.timestamp = 200;
        let r_cancel = make_kind16(&merchant, buyer.public_key(), 200, &cancel_msg);
        let cancel_id = r_cancel.id.unwrap().to_hex();

        let mut reopen_msg =
            OrderMessageContent::new_reopen_status(oid, "processing", &cancel_id, None);
        reopen_msg.timestamp = 300;
        let r_reopen = make_kind16(&merchant, buyer.public_key(), 300, &reopen_msg);

        // Feed in COMPLETELY REVERSED arrival order!
        let scrambled = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_reopen),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cancel),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_receipt),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_confirm),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
        ];
        let proj = project_order_from_rumors(
            None,
            &scrambled,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(15_000),
        )
        .expect("buyer projection succeeds");
        assert_eq!(proj.order.status, OrderStatus::Processing);
        assert_eq!(
            proj.order.reopened_from.as_deref(),
            Some(cancel_id.as_str())
        );

        // Seller projection also succeeds and does NOT queue scruplepay_settled: for raw token swap
        let seller_proj = project_order_from_rumors(
            None,
            &scrambled,
            &merch_hex,
            true,
            1_700_000_000,
            exact_total_eval(15_000),
        )
        .expect("seller projection succeeds");
        assert_eq!(seller_proj.order.status, OrderStatus::Processing);
        assert!(seller_proj.pending_seller_proofs.is_empty());
    }

    #[test]
    fn shipping_update_cannot_bypass_cancelled_and_unpaid_reopen_never_confirms() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-guard-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:ebook"),
            quantity: 1,
        };
        let r_create = make_kind16(
            &buyer,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(oid, vec![item], None, 5_000, None),
        );
        let r_cancel = make_kind16(
            &merchant,
            buyer.public_key(),
            200,
            &OrderMessageContent::new_status(oid, "cancelled", None),
        );
        let cancel_id = r_cancel.id.unwrap().to_hex();
        // Merchant sends digital ShippingUpdate while order is Cancelled — MUST NOT complete!
        let r_ship = make_kind16(
            &merchant,
            buyer.public_key(),
            250,
            &OrderMessageContent::new_digital_delivery(
                oid,
                Some("https://files.example/ebook.pdf".into()),
                Some("LIC-1".into()),
                None,
                None,
            ),
        );
        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cancel),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_ship),
        ];
        let proj = project_order_from_rumors(
            None,
            &logs,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(5_000),
        )
        .unwrap();
        assert_eq!(proj.order.status, OrderStatus::Cancelled);
        assert!(proj.order.download_url.is_none());

        // Now merchant reopens unpaid order asking for "confirmed" -> clamped to Pending!
        let r_reopen_unpaid = make_kind16(
            &merchant,
            buyer.public_key(),
            300,
            &OrderMessageContent::new_reopen_status(oid, "confirmed", &cancel_id, None),
        );
        let mut logs_reopen = logs;
        logs_reopen.push(persisted_from_rumor(
            &okey,
            oid,
            &buyer_hex,
            &merch_hex,
            &r_reopen_unpaid,
        ));
        let proj_reopened = project_order_from_rumors(
            None,
            &logs_reopen,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(5_000),
        )
        .unwrap();
        assert_eq!(proj_reopened.order.status, OrderStatus::Pending);
    }

    #[test]
    fn type2_payment_request_never_confirms_and_surfaces_updated_amount() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-type2-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:hat"),
            quantity: 1,
        };
        let r_create = make_kind16(
            &buyer,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(oid, vec![item], None, 10_000, None),
        );
        // Merchant replies with BTC on-chain address + revised total of 12_500 sats
        let pr_msg = OrderMessageContent::new_payment_request_with_amount(
            oid,
            "bitcoin",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            Some("sat"),
            Some(12_500),
        );
        let r_pr = make_kind16(&merchant, buyer.public_key(), 150, &pr_msg);

        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_pr),
        ];
        let proj = project_order_from_rumors(
            None,
            &logs,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(10_000),
        )
        .unwrap();
        // NEVER confirmed on Type-2!
        assert_eq!(proj.order.status, OrderStatus::Pending);
        assert_eq!(
            proj.order.payment_request.as_deref(),
            Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4")
        );
        // Original order amount NOT silently overwritten; surfaced for explicit review!
        assert_eq!(proj.order.amount_sats, 10_000);
        assert_eq!(
            pending_type2_amount_update(&proj.order),
            Some((12_500, "sat".to_string()))
        );
    }

    #[test]
    fn self_copy_merge_preserves_pickup_claim_secret_and_rejects_spoofed_participants() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let attacker = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-pickup-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let mkt = format!("30409:{}:fair", attacker.public_key().to_hex());
        let occ = format!("31923:{}:fair-sat", attacker.public_key().to_hex());
        let bundle =
            derive_pickup_claim_bundle("0123456789abcdef0123456789abcdef", &mkt, &occ, &merch_hex)
                .unwrap();

        let existing_local_buyer_order = ShopOrder {
            order_id: oid.into(),
            buyer_pubkey: buyer_hex.clone(),
            merchant_pubkey: merch_hex.clone(),
            amount_sats: 20_000,
            status: OrderStatus::Pending,
            created_at: 100,
            updated_at: 100,
            event_market_coord: Some(mkt.clone()),
            event_occurrence_coord: Some(occ.clone()),
            fulfillment_mode: Some("pickup".into()),
            pickup_claim_secret: Some(bundle.claim_secret.clone()),
            pickup_claim_ref: Some(bundle.claim_ref.clone()),
            pickup_receipt_commitment: Some(bundle.commitment.clone()),
            pickup_claim_code: Some(bundle.display_code.clone()),
            ..Default::default()
        };

        // Wire self-copy does NOT carry claim_secret, plus an attacker tries a multi-p spoofed cancel.
        let r_self_create = make_kind16(
            &buyer,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(
                oid,
                vec![OrderItem {
                    product_coordinate: format!("30402:{merch_hex}:pie"),
                    quantity: 1,
                }],
                None,
                20_000,
                None,
            ),
        );
        let mut spoofed_cancel = EventBuilder::new(
            Kind::Custom(KIND_ORDER_MESSAGE),
            r#"{"status":"cancelled"}"#,
        )
        .tags([
            Tag::custom("type", ["3"]),
            Tag::custom("order", [oid]),
            Tag::custom("status", ["cancelled"]),
            Tag::public_key(buyer.public_key()),
            Tag::public_key(attacker.public_key()), // multi-p spoof!
        ])
        .custom_created_at(Timestamp::from(150))
        .finalize_unsigned(merchant.public_key());
        spoofed_cancel.ensure_id();

        // Standard Kind-14 order chat from merchant
        let mut k14_chat = EventBuilder::new(Kind::Custom(KIND_COMMERCE_CHAT), "See you at tent B!")
            .tags(build_kind14_order_chat_tags(oid, &buyer_hex))
            .custom_created_at(Timestamp::from(160))
            .finalize_unsigned(merchant.public_key());
        k14_chat.ensure_id();

        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_self_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &spoofed_cancel),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &k14_chat),
        ];
        let proj = project_order_from_rumors(
            Some(&existing_local_buyer_order),
            &logs,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(20_000),
        )
        .unwrap();
        // Buyer-local secret & commitment preserved!
        assert_eq!(
            proj.order.pickup_claim_secret.as_deref(),
            Some(bundle.claim_secret.as_str())
        );
        assert_eq!(
            proj.order.pickup_receipt_commitment.as_deref(),
            Some(bundle.commitment.as_str())
        );
        // Multi-p spoofed cancel rejected!
        assert_eq!(proj.order.status, OrderStatus::Pending);
        // Kind-14 order chat applied cleanly!
        assert_eq!(proj.order.chat_messages.len(), 1);
        assert_eq!(proj.order.chat_messages[0].body, "See you at tent B!");
    }

    #[test]
    fn future_market_handoff_requires_verified_payment_and_matches_ready_id() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let organizer = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let org_hex = organizer.public_key().to_hex();
        let oid = "ord-evt-handoff";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);
        let mkt = format!("30409:{org_hex}:spring");
        let occ = format!("31923:{org_hex}:spring-1");
        let bundle =
            derive_pickup_claim_bundle("secretpreimage0123456789abcdef", &mkt, &occ, &merch_hex)
                .unwrap();

        let unpaid_order = ShopOrder {
            order_id: oid.into(),
            buyer_pubkey: buyer_hex.clone(),
            merchant_pubkey: merch_hex.clone(),
            amount_sats: 10_000,
            status: OrderStatus::Pending,
            created_at: 100,
            updated_at: 100,
            event_market_coord: Some(mkt.clone()),
            event_occurrence_coord: Some(occ.clone()),
            fulfillment_mode: Some("pickup".into()),
            pickup_claim_ref: Some(bundle.claim_ref.clone()),
            pickup_receipt_commitment: Some(bundle.commitment.clone()),
            ..Default::default()
        };

        let (ready_tags, ready_json) = build_future_market_handoff_rumor_parts(
            &org_hex,
            &FutureMarketHandoffRumor {
                kind: FutureMarketHandoffKind::FutureMarketReady,
                claim_ref: bundle.claim_ref.clone(),
                ready_event_id: None,
                market_coordinate: Some(mkt.clone()),
                occurrence_coordinate: Some(occ.clone()),
                note: Some("Packed".into()),
            },
        )
        .unwrap();
        let mut r_ready = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), ready_json)
            .tags(ready_tags)
            .custom_created_at(Timestamp::from(200))
            .finalize_unsigned(merchant.public_key());
        r_ready.ensure_id();
        let ready_id = r_ready.id.unwrap().to_hex();

        let (hand_tags, hand_json) = build_future_market_handoff_rumor_parts(
            &merch_hex,
            &FutureMarketHandoffRumor {
                kind: FutureMarketHandoffKind::FutureMarketHandedOut,
                claim_ref: bundle.claim_ref.clone(),
                ready_event_id: Some(ready_id.clone()),
                market_coordinate: Some(mkt),
                occurrence_coordinate: Some(occ),
                note: None,
            },
        )
        .unwrap();
        let mut r_hand = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), hand_json)
            .tags(hand_tags)
            .custom_created_at(Timestamp::from(300))
            .finalize_unsigned(organizer.public_key());
        r_hand.ensure_id();

        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_hand), // out of order!
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_ready),
        ];

        // Unpaid order MUST NOT transition on handoff!
        let unpaid_proj = project_order_from_rumors(
            Some(&unpaid_order),
            &logs,
            &merch_hex,
            true,
            1_700_000_000,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(unpaid_proj.order.status, OrderStatus::Pending);

        // Paid order transitions cleanly to Completed + Delivered even when rumors arrived out of order!
        let mut paid_order = unpaid_order;
        paid_order.paid_at = Some(150);
        paid_order.payment_verified_at = Some(150);
        paid_order.status = OrderStatus::Confirmed;
        let paid_proj = project_order_from_rumors(
            Some(&paid_order),
            &logs,
            &merch_hex,
            true,
            1_700_000_000,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(paid_proj.order.status, OrderStatus::Completed);
        assert_eq!(paid_proj.order.shipping_status, Some(ShippingStatus::Delivered));
    }

    #[test]
    fn composite_order_keys_isolate_distinct_buyers_sharing_order_id() {
        let buyer_a = Keys::generate();
        let buyer_b = Keys::generate();
        let merchant = Keys::generate();
        let a_hex = buyer_a.public_key().to_hex();
        let b_hex = buyer_b.public_key().to_hex();
        let m_hex = merchant.public_key().to_hex();
        let shared_oid = "ord-collision-1";

        let key_a = composite_order_key(shared_oid, &a_hex, &m_hex);
        let key_b = composite_order_key(shared_oid, &b_hex, &m_hex);
        assert_ne!(key_a, key_b);

        let item = OrderItem {
            product_coordinate: format!("30402:{m_hex}:tea"),
            quantity: 1,
        };
        let r_a = make_kind16(
            &buyer_a,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(shared_oid, vec![item.clone()], None, 5_000, None),
        );
        let r_b = make_kind16(
            &buyer_b,
            merchant.public_key(),
            105,
            &OrderMessageContent::new_order(shared_oid, vec![item], None, 5_000, None),
        );
        let proj_a = project_order_from_rumors(
            None,
            &[persisted_from_rumor(&key_a, shared_oid, &a_hex, &m_hex, &r_a)],
            &m_hex,
            true,
            1_700_000_000,
            exact_total_eval(5_000),
        )
        .unwrap();
        let proj_b = project_order_from_rumors(
            None,
            &[persisted_from_rumor(&key_b, shared_oid, &b_hex, &m_hex, &r_b)],
            &m_hex,
            true,
            1_700_000_000,
            exact_total_eval(5_000),
        )
        .unwrap();
        assert_eq!(proj_a.order.buyer_pubkey, a_hex);
        assert_eq!(proj_b.order.buyer_pubkey, b_hex);
        assert_ne!(
            composite_order_key_for_order(&proj_a.order),
            composite_order_key_for_order(&proj_b.order)
        );
    }

    #[test]
    fn type2_rejects_regtest_and_malformed_bolt11_invoices() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-bad-bolt11";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:mug"),
            quantity: 1,
        };
        let r_create = make_kind16(
            &buyer,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(oid, vec![item], None, 10_000, None),
        );
        let bad_pr = OrderMessageContent::new_payment_request_with_amount(
            oid,
            "lightning",
            "lnbcrt100n1p0invalidregtestinvoice00000",
            Some("sat"),
            Some(10_000),
        );
        let r_bad_pr = make_kind16(&merchant, buyer.public_key(), 120, &bad_pr);

        let proj = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_bad_pr),
            ],
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(proj.order.status, OrderStatus::Pending);
        assert!(proj.order.payment_request.is_none());
        assert!(proj
            .order
            .timeline
            .iter()
            .any(|e| e.status.as_deref() == Some("rejected_invoice")));
    }

    #[test]
    fn synthetic_local_ids_reconcile_and_self_copy_preserves_quote_contact_digital_and_cancel() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-multidevice-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:ebook-bundle"),
            quantity: 1,
        };
        let mut create_msg = OrderMessageContent::new_order(
            oid,
            vec![item.clone()],
            Some("42 Elm St".into()),
            12_000,
            Some(format!("30406:{merch_hex}:std")),
        )
        .with_order_extras(None, None, None, None, None, Some("Ring bell"))
        .with_contact(Some("alice@example.com"), Some("+1-555-0199"));
        if let Some(obj) = create_msg.payload.as_object_mut() {
            obj.insert("shipping_cost_minor".into(), 750u64.into());
            obj.insert("shipping_currency".into(), "USD".into());
            obj.insert("shipping_quote_json".into(), r#"{"zone":"US","minor":750}"#.into());
        }
        let r_create = make_kind16(&buyer, merchant.public_key(), 1_000, &create_msg);

        let chat_msg = OrderMessageContent::new_chat_message(oid, "When does it ship?", false);
        let r_chat = make_kind16(&buyer, merchant.public_key(), 1_010, &chat_msg);

        let cancel_msg =
            OrderMessageContent::new_status(oid, "cancelled", Some("Changed my mind"));
        let r_cancel = make_kind16(&buyer, merchant.public_key(), 1_020, &cancel_msg);

        // Legacy local order with synthetic IDs ("created:...", "chat:...", "status:...").
        let mut legacy_base = ShopOrder {
            order_id: oid.into(),
            buyer_pubkey: buyer_hex.clone(),
            merchant_pubkey: merch_hex.clone(),
            items: vec![item],
            amount_sats: 12_000,
            created_at: 1_000,
            updated_at: 1_020,
            ..Default::default()
        };
        legacy_base.timeline.push(OrderTimelineEntry {
            event_id: format!("created:{oid}"),
            timestamp: 1_000,
            actor_pubkey: buyer_hex.clone(),
            kind: OrderMessageKind::Order,
            status: Some("pending".into()),
            summary: "Order placed".into(),
            reopens_event_id: None,
            tracking_number: None,
            carrier: None,
        });
        legacy_base.timeline.push(OrderTimelineEntry {
            event_id: format!("chat:{oid}:1010"),
            timestamp: 1_010,
            actor_pubkey: buyer_hex.clone(),
            kind: OrderMessageKind::Message,
            status: None,
            summary: "When does it ship?".into(),
            reopens_event_id: None,
            tracking_number: None,
            carrier: None,
        });
        legacy_base.chat_messages.push(OrderChatEntry {
            event_id: format!("chat:{oid}:1010"),
            sender_pubkey: buyer_hex.clone(),
            timestamp: 1_010,
            body: "When does it ship?".into(),
        });
        legacy_base.timeline.push(OrderTimelineEntry {
            event_id: format!("status:{oid}:cancelled"),
            timestamp: 1_020,
            actor_pubkey: buyer_hex.clone(),
            kind: OrderMessageKind::StatusUpdate,
            status: Some("cancelled".into()),
            summary: "Cancelled".into(),
            reopens_event_id: None,
            tracking_number: None,
            carrier: None,
        });

        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_chat),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cancel),
        ];

        // 1. Re-sync against legacy synthetic base: ZERO duplicate timeline/chat entries,
        //    all backfilled contact & shipping quote metadata preserved!
        let merged = project_order_from_rumors(
            Some(&legacy_base),
            &logs,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(12_000),
        )
        .expect("merged projection succeeds");
        assert_eq!(merged.order.chat_messages.len(), 1);
        assert_eq!(
            merged.order.chat_messages[0].event_id,
            r_chat.id.unwrap().to_hex()
        );
        assert_eq!(merged.order.timeline.len(), 3);
        assert!(merged
            .order
            .timeline
            .iter()
            .all(|e| is_valid_nostr_event_id_hex(&e.event_id)));
        assert_eq!(merged.order.email.as_deref(), Some("alice@example.com"));
        assert_eq!(merged.order.phone.as_deref(), Some("+1-555-0199"));
        assert_eq!(merged.order.shipping_cost_minor, Some(750));
        assert_eq!(merged.order.shipping_currency.as_deref(), Some("USD"));
        assert_eq!(
            merged.order.shipping_quote_json.as_deref(),
            Some(r#"{"zone":"US","minor":750}"#)
        );
        assert_eq!(merged.order.status, OrderStatus::Cancelled);
        assert!(merged
            .order
            .timeline
            .iter()
            .any(|e| e.summary.contains("Changed my mind")));

        // 2. Fresh second-device projection (no local base) with digital delivery preserves
        //    email, phone, shipping quote, AND digital delivery payloads!
        let r_digital = make_kind16(
            &merchant,
            buyer.public_key(),
            1_050,
            &OrderMessageContent::new_digital_delivery(
                oid,
                Some("https://files.example/bundle.zip".into()),
                Some("KEY-9876".into()),
                Some("cc".repeat(32)),
                Some("Enjoy!".into()),
            ),
        );
        let device2_logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_digital),
        ];
        let dev2 = project_order_from_rumors(
            None,
            &device2_logs,
            &buyer_hex,
            false,
            1_700_000_000,
            exact_total_eval(12_000),
        )
        .expect("second device projection succeeds");
        assert_eq!(dev2.order.email.as_deref(), Some("alice@example.com"));
        assert_eq!(dev2.order.phone.as_deref(), Some("+1-555-0199"));
        assert_eq!(
            dev2.order.shipping_quote_json.as_deref(),
            Some(r#"{"zone":"US","minor":750}"#)
        );
        assert_eq!(
            dev2.order.download_url.as_deref(),
            Some("https://files.example/bundle.zip")
        );
        assert_eq!(dev2.order.license_key.as_deref(), Some("KEY-9876"));
        assert_eq!(
            dev2.order.digital_content_hash.as_deref(),
            Some("cc".repeat(32).as_str())
        );
    }

    #[test]
    fn kind17_receipt_inspects_all_payments_validates_amount_counterparty_and_preserves_content() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let unrelated = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-k17-1";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);

        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:tea"),
            quantity: 1,
        };
        let r_create = make_kind16(
            &buyer,
            merchant.public_key(),
            100,
            &OrderMessageContent::new_order(oid, vec![item], None, 20_000, None),
        );

        let p1 = "11".repeat(32);
        let p2 = "22".repeat(32);
        let p3 = "33".repeat(32);
        let p4 = "44".repeat(32);
        let paa = "aa".repeat(32);

        // 1. Receipt with mismatched `p`-tag counterparty MUST be ignored.
        let mut wrong_p = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), "wrong recipient")
            .tags([
                Tag::public_key(unrelated.public_key()),
                Tag::custom("order", [oid]),
                Tag::custom("payment", ["lightning", "lnbc", p1.as_str()]),
                Tag::custom("amount", ["20000"]),
            ])
            .custom_created_at(Timestamp::from(110))
            .finalize_unsigned(buyer.public_key());
        wrong_p.ensure_id();

        // 2. Receipt with mismatched / zero / malformed `amount` tag MUST be ignored.
        let mut bad_amt = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), "underpaid")
            .tags([
                Tag::public_key(merchant.public_key()),
                Tag::custom("order", [oid]),
                Tag::custom("payment", ["lightning", "lnbc", p2.as_str()]),
                Tag::custom("amount", ["5000"]),
            ])
            .custom_created_at(Timestamp::from(115))
            .finalize_unsigned(buyer.public_key());
        bad_amt.ensure_id();

        let mut zero_amt = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), "zero")
            .tags([
                Tag::public_key(merchant.public_key()),
                Tag::custom("order", [oid]),
                Tag::custom("payment", ["lightning", "lnbc", p3.as_str()]),
                Tag::custom("amount", ["0"]),
            ])
            .custom_created_at(Timestamp::from(116))
            .finalize_unsigned(buyer.public_key());
        zero_amt.ensure_id();

        let mut non_numeric_amt = EventBuilder::new(Kind::Custom(KIND_PAYMENT_RECEIPT), "nan")
            .tags([
                Tag::public_key(merchant.public_key()),
                Tag::custom("order", [oid]),
                Tag::custom("payment", ["lightning", "lnbc", p4.as_str()]),
                Tag::custom("amount", ["not-a-number"]),
            ])
            .custom_created_at(Timestamp::from(117))
            .finalize_unsigned(buyer.public_key());
        non_numeric_amt.ensure_id();

        // 3. Valid receipt with TWO payment tags + receipt note preserves BOTH proofs & content!
        let mut valid_multi = EventBuilder::new(
            Kind::Custom(KIND_PAYMENT_RECEIPT),
            "Paid via Lightning backup + Cashu",
        )
        .tags([
            Tag::public_key(merchant.public_key()),
            Tag::custom("order", [oid]),
            Tag::custom("payment", ["lightning", "lnbc", paa.as_str()]),
            Tag::custom("payment", ["ecash", "https://mint.example", "cashuBsecondary"]),
            Tag::custom("amount", ["20000"]),
        ])
        .custom_created_at(Timestamp::from(120))
        .finalize_unsigned(buyer.public_key());
        valid_multi.ensure_id();

        let logs = vec![
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &wrong_p),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &bad_amt),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &zero_amt),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &non_numeric_amt),
            persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &valid_multi),
        ];

        let seller_proj = project_order_from_rumors(
            None,
            &logs,
            &merch_hex,
            true,
            1_700_000_000,
            exact_total_eval(20_000),
        )
        .expect("seller projection succeeds");

        // Only the valid receipt's TWO proofs were queued; all 4 invalid receipts were rejected!
        assert_eq!(seller_proj.pending_seller_proofs.len(), 2);
        assert_eq!(seller_proj.pending_seller_proofs[0].proof, "aa".repeat(32));
        assert_eq!(
            seller_proj.pending_seller_proofs[1].proof,
            "cashuBsecondary"
        );
        assert_eq!(
            seller_proj.pending_seller_proofs[1].method.as_deref(),
            Some("ecash")
        );
        // Receipt `rumor.content` note is preserved in timeline!
        let rcpt_entries: Vec<&OrderTimelineEntry> = seller_proj
            .order
            .timeline
            .iter()
            .filter(|e| e.kind == OrderMessageKind::PaymentReceipt)
            .collect();
        assert_eq!(rcpt_entries.len(), 1);
        assert!(rcpt_entries[0]
            .summary
            .contains("Paid via Lightning backup + Cashu"));
    }

    #[test]
    fn seller_sync_verifies_organizer_fee_sats_and_proof_and_rejects_malformed_event_order_tags() {
        use nostrblue_protocol::nip99_commerce::{
            EventMarketOrganizerFee, EventMarketRoster, EventMarketStatus,
        };

        let org_pk = "a".repeat(64);
        let roster = EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "fair".into(),
            coordinate: format!("30409:{org_pk}:fair"),
            naddr: String::new(),
            organizer_pubkey: org_pk.clone(),
            schedule_coordinate: Some(format!("31923:{org_pk}:sched")),
            status: EventMarketStatus::Open,
            title: "Fair".into(),
            summary: None,
            description: None,
            banner: None,
            location: None,
            geohash: None,
            pickup_instructions: None,
            merchant_pubkeys: Vec::new(),
            merchants: Vec::new(),
            tags: Vec::new(),
            protocol_version: 2,
            prev_event_id: None,
            organizer_fee: Some(EventMarketOrganizerFee {
                state: "active".into(),
                fee_bps: Some(250),
                min_fee_sats: Some(500),
                lightning_address: Some("host@example.com".into()),
                expires_at: Some(1_900_000_000),
            }),
            organizer_fee_malformed: false,
            created_at: 1_700_000_000,
        };

        let valid_preimage = "ab".repeat(32);
        assert_eq!(
            verify_seller_organizer_fee(
                100_000,
                &roster,
                1_750_000_000,
                Some(2_500),
                Some(&valid_preimage),
            ),
            SellerOrganizerFeeCheck::Verified {
                expected_sats: 2_500,
                reported_sats: 2_500,
                proof: valid_preimage.clone(),
            }
        );

        // Underpaid organizer fee fails closed
        assert!(matches!(
            verify_seller_organizer_fee(
                100_000,
                &roster,
                1_750_000_000,
                Some(1_000),
                Some(&valid_preimage),
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));

        // Missing or unstructured proof fails closed
        assert!(matches!(
            verify_seller_organizer_fee(
                100_000,
                &roster,
                1_750_000_000,
                Some(2_500),
                Some("manual_payment"),
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));

        // Future-dated roster fails closed
        assert!(matches!(
            verify_seller_organizer_fee(
                100_000,
                &roster,
                1_699_999_999,
                Some(2_500),
                Some(&valid_preimage),
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));

        // `event_auth` / `event_assignment` tags without valid v2 envelope MUST be rejected
        // by `decode_validated_kind16_rumor` (parity between codec.rs and sync.rs, `P1-38`).
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let malformed_v2 = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), "")
            .tags([
                Tag::public_key(merchant.public_key()),
                Tag::custom("type", ["1"]),
                Tag::custom("order", ["ord-bad-v2"]),
                Tag::custom("event_auth", ["cc".repeat(32)]),
            ])
            .finalize_unsigned(buyer.public_key());
        assert!(decode_validated_kind16_rumor(&malformed_v2).is_none());
    }

    #[test]
    fn type2_payment_request_rejects_cross_asset_expired_completed_paid_and_cancelled_until_reopened() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_hex = buyer.public_key().to_hex();
        let merch_hex = merchant.public_key().to_hex();
        let oid = "ord-p020-hardening";
        let okey = composite_order_key(oid, &buyer_hex, &merch_hex);
        let item = OrderItem {
            product_coordinate: format!("30402:{merch_hex}:hat"),
            quantity: 1,
        };
        let r_create = make_kind16(
            &buyer,
            merchant.public_key(),
            1_700_000_000,
            &OrderMessageContent::new_order(oid, vec![item], None, 10_000, None),
        );

        // 1. Cross-asset ScruplePay URL on BTC order MUST be rejected (`P0-20`)
        let mut cross_pr = OrderMessageContent::new_payment_request_with_amount(
            oid,
            "scruple",
            "https://pay.example.com/i/inv_hijack",
            Some("sat"),
            Some(10_000),
        );
        cross_pr
            .payload
            .as_object_mut()
            .unwrap()
            .insert("expiration".into(), 1_700_010_000u64.into());
        let r_cross = make_kind16(&merchant, buyer.public_key(), 1_700_000_100, &cross_pr);
        let proj_cross = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cross),
            ],
            &buyer_hex,
            false,
            1_700_000_500,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert!(proj_cross.order.payment_request.is_none());
        assert!(proj_cross
            .order
            .timeline
            .iter()
            .any(|e| e.status.as_deref() == Some("rejected_invoice")));

        // 2. Expired non-BOLT11 Type-2 request (BTC on-chain past `expiration`) MUST be rejected (`P0-20`)
        let mut exp_pr = OrderMessageContent::new_payment_request_with_amount(
            oid,
            "bitcoin",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            Some("sat"),
            Some(10_000),
        );
        exp_pr
            .payload
            .as_object_mut()
            .unwrap()
            .insert("expiration".into(), 1_700_000_400u64.into());
        let r_exp = make_kind16(&merchant, buyer.public_key(), 1_700_000_100, &exp_pr);
        let proj_exp = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_exp),
            ],
            &buyer_hex,
            false,
            1_700_000_500,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert!(proj_exp.order.payment_request.is_none());
        assert!(proj_exp
            .order
            .timeline
            .iter()
            .any(|e| e.status.as_deref() == Some("rejected_invoice")));

        // 3. Cancelled order MUST reject Type-2 request; causal `reopens` restores eligibility (`P0-20`)
        let r_cancel = make_kind16(
            &merchant,
            buyer.public_key(),
            1_700_000_150,
            &OrderMessageContent::new_status(oid, "cancelled", None),
        );
        let cancel_id = r_cancel.id.unwrap().to_hex();
        let mut valid_pr = OrderMessageContent::new_payment_request_with_amount(
            oid,
            "bitcoin",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            Some("sat"),
            Some(10_000),
        );
        valid_pr
            .payload
            .as_object_mut()
            .unwrap()
            .insert("expiration".into(), 1_700_010_000u64.into());
        let r_pr_while_cancelled =
            make_kind16(&merchant, buyer.public_key(), 1_700_000_200, &valid_pr);
        let proj_cancelled = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cancel),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_pr_while_cancelled),
            ],
            &buyer_hex,
            false,
            1_700_000_500,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(proj_cancelled.order.status, OrderStatus::Cancelled);
        assert!(proj_cancelled.order.payment_request.is_none());

        // Causal reopen followed by fresh valid Type-2 request IS admitted
        let r_reopen = make_kind16(
            &merchant,
            buyer.public_key(),
            1_700_000_250,
            &OrderMessageContent::new_reopen_status(oid, "pending", &cancel_id, None),
        );
        let r_pr_after_reopen =
            make_kind16(&merchant, buyer.public_key(), 1_700_000_300, &valid_pr);
        let proj_reopened = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_cancel),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_reopen),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_pr_after_reopen),
            ],
            &buyer_hex,
            false,
            1_700_000_500,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(proj_reopened.order.status, OrderStatus::Pending);
        assert_eq!(
            proj_reopened.order.payment_request.as_deref(),
            Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4")
        );

        // 4. Completed / already-paid order MUST reject subsequent Type-2 payment requests (`P0-20`)
        let r_complete = make_kind16(
            &merchant,
            buyer.public_key(),
            1_700_000_200,
            &OrderMessageContent::new_status(oid, "completed", None),
        );
        let r_pr_after_complete =
            make_kind16(&merchant, buyer.public_key(), 1_700_000_250, &valid_pr);
        let proj_done = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_complete),
                persisted_from_rumor(&okey, oid, &buyer_hex, &merch_hex, &r_pr_after_complete),
            ],
            &buyer_hex,
            false,
            1_700_000_500,
            exact_total_eval(10_000),
        )
        .unwrap();
        assert_eq!(proj_done.order.status, OrderStatus::Completed);
        assert!(proj_done.order.payment_request.is_none());
    }

    #[test]
    fn seller_organizer_fee_converts_bch_fails_closed_without_fx_and_uses_embedded_evidence_on_cold_cache() {
        use crate::services::payments::asset::PaymentAsset;
        use nostr::event::FinalizeEvent;
        use nostrblue_protocol::nip99_commerce::{
            build_event_order_tags_v2, compute_event_assignment_d_tag, EventMarketOrganizerFee,
            EventMarketRoster, EventMarketStatus, EventOrderAssignmentRef, EventOrderTagsInput,
            ShippingPricingRates, KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT,
            KIND_EVENT_MARKET_AUTH, WIRE_TAG_EVENT_FEE, WIRE_TAG_OPENMARKETS,
        };

        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let buyer = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let buyer_pk = buyer.public_key().to_hex();

        let rates = ShippingPricingRates {
            btc_usd: Some(100_000.0),
            bch_usd: Some(500.0),
            fiat_usd_rates: std::collections::BTreeMap::from([("USD".to_string(), 1.0)]),
        };
        let valid_preimage = "ab".repeat(32);

        let roster = EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "fair".into(),
            coordinate: format!("30409:{org_pk}:fair"),
            naddr: String::new(),
            organizer_pubkey: org_pk.clone(),
            schedule_coordinate: Some(format!("31923:{org_pk}:sched")),
            status: EventMarketStatus::Open,
            title: "Fair".into(),
            summary: None,
            description: None,
            banner: None,
            location: None,
            geohash: None,
            pickup_instructions: None,
            merchant_pubkeys: vec![merch_pk.clone()],
            merchants: Vec::new(),
            tags: Vec::new(),
            protocol_version: 2,
            prev_event_id: None,
            organizer_fee: Some(EventMarketOrganizerFee {
                state: "active".into(),
                fee_bps: Some(250),
                min_fee_sats: Some(0),
                lightning_address: Some("host@example.com".into()),
                expires_at: Some(1_900_000_000),
            }),
            organizer_fee_malformed: false,
            created_at: 1_700_000_000,
        };

        // 1. BCH order ($100 = 20,000,000 BCH sats -> 100,000 BTC sats @ $100k/$500 -> 2,500 sats fee)
        assert_eq!(
            verify_seller_organizer_fee_for_asset(
                PaymentAsset::BchSats,
                20_000_000,
                &roster,
                1_750_000_000,
                Some(2_500),
                Some(&valid_preimage),
                &rates,
            ),
            SellerOrganizerFeeCheck::Verified {
                expected_sats: 2_500,
                reported_sats: 2_500,
                proof: valid_preimage.clone(),
            }
        );
        // Missing FX for BCH/Scruple on active-fee market MUST fail closed (`Unverified`, NEVER `NotRequired`!)
        let empty_rates = ShippingPricingRates::default();
        assert!(matches!(
            verify_seller_organizer_fee_for_asset(
                PaymentAsset::BchSats,
                20_000_000,
                &roster,
                1_750_000_000,
                Some(2_500),
                Some(&valid_preimage),
                &empty_rates,
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));
        assert!(matches!(
            verify_seller_organizer_fee_for_asset(
                PaymentAsset::ScrupleGrains,
                1_000_000,
                &roster,
                1_750_000_000,
                None,
                None,
                &empty_rates,
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));
        // Expired active fee MUST fail closed (`Unverified`)
        assert!(matches!(
            verify_seller_organizer_fee_for_asset(
                PaymentAsset::BtcSats,
                100_000,
                &roster,
                1_900_000_000,
                Some(2_500),
                Some(&valid_preimage),
                &rates,
            ),
            SellerOrganizerFeeCheck::Unverified { .. }
        ));

        // 2. Cold-cache seller projection MUST parse organizer fee directly from embedded
        //    signed `kind:30409` evidence and flag missing fee as `price_unverified = true`!
        let mkt_coord = format!("{KIND_EVENT_MARKET}:{org_pk}:cold-fair");
        let occ_coord = format!("31923:{org_pk}:cold-day1");
        let prod_coord = format!("{KIND_PRODUCT}:{merch_pk}:jam");
        let asg_d = compute_event_assignment_d_tag(&mkt_coord, &occ_coord, &prod_coord);
        let asg_coord = format!("{KIND_EVENT_MARKET_ASSIGNMENT}:{merch_pk}:{asg_d}");
        let roster_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("cold-fair"),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom("a", [occ_coord.clone()]),
                Tag::custom("merchant", [merch_pk.as_str(), "merchant_present", "Booth 3"]),
                Tag::custom(
                    WIRE_TAG_EVENT_FEE,
                    ["1", "active", "250", "500", "host@example.com"],
                ),
            ])
            .finalize(&organizer)
            .unwrap();
        let occ_ev = EventBuilder::new(Kind::Custom(31923), "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("cold-day1"),
                Tag::custom("start", ["1700001000"]),
                Tag::custom("end", ["1700010000"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let auth_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags([
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-auth", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("p", [merch_pk.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("seq", ["0"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let prod_ev = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "Jam")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("jam"),
                Tag::custom("title", ["Berry Jam"]),
                Tag::custom("price", ["100000", "SATS"]),
                Tag::custom("type", ["simple", "physical"]),
            ])
            .finalize(&merchant)
            .unwrap();
        let asg_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier(asg_d),
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-assignment", "1"]),
                Tag::custom("a", [mkt_coord.clone()]),
                Tag::custom("a", [occ_coord.clone()]),
                Tag::custom("a", [prod_coord.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("inventory", ["tracked", "5"]),
                Tag::custom("fulfillment", ["pickup"]),
            ])
            .finalize(&merchant)
            .unwrap();

        let evt_tags = build_event_order_tags_v2(&EventOrderTagsInput {
            market_coordinate: mkt_coord.clone(),
            market_event_id: roster_ev.id.to_hex(),
            occurrence_coordinate: occ_coord.clone(),
            occurrence_event_id: occ_ev.id.to_hex(),
            schedule_coordinate: None,
            schedule_event_id: None,
            auth_grant_event_id: Some(auth_ev.id.to_hex()),
            assignments: vec![EventOrderAssignmentRef {
                product_coordinate: prod_coord.clone(),
                assignment_coordinate: asg_coord,
                assignment_event_id: asg_ev.id.to_hex(),
            }],
            fulfillment_mode: "pickup".into(),
            claim_ref: None,
            evidence_events: vec![roster_ev, occ_ev, auth_ev, asg_ev, prod_ev],
        })
        .unwrap();

        let oid_cold = "ord-cold-fee-1";
        let okey_cold = composite_order_key(oid_cold, &buyer_pk, &merch_pk);
        let mut order_tags = vec![
            Tag::public_key(merchant.public_key()),
            Tag::custom("type", ["1"]),
            Tag::custom("order", [oid_cold]),
            Tag::custom("amount", ["100000"]),
            Tag::custom("item", [prod_coord.as_str(), "1"]),
        ];
        order_tags.extend(evt_tags);
        let mut r_cold_order = EventBuilder::new(Kind::Custom(KIND_ORDER_MESSAGE), "")
            .custom_created_at(Timestamp::from(1_700_000_500))
            .tags(order_tags)
            .finalize_unsigned(buyer.public_key());
        r_cold_order.ensure_id();

        let proj_cold = project_order_from_rumors(
            None,
            &[persisted_from_rumor(
                &okey_cold,
                oid_cold,
                &buyer_pk,
                &merch_pk,
                &r_cold_order,
            )],
            &merch_pk,
            true,
            1_700_000_600,
            exact_total_eval(100_000),
        )
        .expect("cold-cache seller projection succeeds");
        assert!(proj_cold.order.price_unverified);
        let fee_rec = get_order_organizer_fee_record(&proj_cold.order)
            .expect("organizer fee record derived from embedded 30409 evidence");
        assert!(!fee_rec.verified);
        assert_eq!(fee_rec.expected_sats, 2_500);
    }

    #[test]
    fn project_order_kind15_encrypted_file_and_rejects_buyer_spoof() {
        use super::codec::build_order_encrypted_file_rumor;
        use nostrblue_protocol::nip17_media::encrypt_nip17_file;

        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_pk = buyer.public_key().to_hex().to_ascii_lowercase();
        let merch_pk = merchant.public_key().to_hex().to_ascii_lowercase();
        let oid = "ord-k15-1";
        let okey = composite_order_key(oid, &buyer_pk, &merch_pk);

        let create_msg = OrderMessageContent::new_order(
            oid,
            vec![OrderItem {
                product_coordinate: format!("30402:{merch_pk}:ebook-1"),
                quantity: 1,
            }],
            None,
            10_000,
            None,
        );
        let r_create = make_kind16(&buyer, merchant.public_key(), 1_750_000_000, &create_msg);

        // Buyer spoofed kind:15 MUST be ignored!
        let enc_spoof = encrypt_nip17_file(b"spoofed").unwrap();
        let r_spoof = build_order_encrypted_file_rumor(
            buyer.public_key(),
            merchant.public_key(),
            oid,
            "https://blossom.example.com/spoof.bin",
            "application/pdf",
            &enc_spoof,
            Some("spoof.pdf"),
            None,
        )
        .unwrap();

        let proj_spoof = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_spoof),
            ],
            &buyer_pk,
            false,
            1_750_000_200,
            exact_total_eval(10_000),
        )
        .expect("projection succeeds");
        assert!(get_order_encrypted_files(&proj_spoof.order).is_empty());
        assert_ne!(proj_spoof.order.status, OrderStatus::Completed);

        // Authentic merchant kind:15 projects delivery, marks Delivered/Completed, and stores metadata.
        let enc_real = encrypt_nip17_file(b"authentic pdf bytes").unwrap();
        let r_real = build_order_encrypted_file_rumor(
            merchant.public_key(),
            buyer.public_key(),
            oid,
            "https://blossom.example.com/real.bin",
            "application/pdf",
            &enc_real,
            Some("guide.pdf"),
            Some("Enjoy!"),
        )
        .unwrap();
        let proj_real = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_real),
            ],
            &buyer_pk,
            false,
            1_750_000_300,
            exact_total_eval(10_000),
        )
        .expect("projection with merchant kind:15 succeeds");
        assert_eq!(proj_real.order.status, OrderStatus::Completed);
        assert_eq!(proj_real.order.shipping_status, Some(ShippingStatus::Delivered));
        assert_eq!(
            proj_real.order.digital_content_hash.as_deref(),
            Some(enc_real.plaintext_sha256_hex.as_str())
        );
        let files = get_order_encrypted_files(&proj_real.order);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename.as_deref(), Some("guide.pdf"));
    }

    #[test]
    fn project_order_return_request_and_merchant_accept_decline_transitions() {
        let buyer = Keys::generate();
        let merchant = Keys::generate();
        let buyer_pk = buyer.public_key().to_hex().to_ascii_lowercase();
        let merch_pk = merchant.public_key().to_hex().to_ascii_lowercase();
        let oid = "ord-return-flow-1";
        let okey = composite_order_key(oid, &buyer_pk, &merch_pk);

        let create_msg = OrderMessageContent::new_order(
            oid,
            vec![OrderItem {
                product_coordinate: format!("30402:{merch_pk}:shirt-1"),
                quantity: 1,
            }],
            None,
            25_000,
            None,
        );
        let r_create = make_kind16(&buyer, merchant.public_key(), 1_750_001_000, &create_msg);

        let ret_msg = OrderMessageContent::new_return_request(
            oid,
            ReturnRequestKind::Return,
            "Item arrived damaged",
        );
        let r_ret = make_kind16(&buyer, merchant.public_key(), 1_750_001_100, &ret_msg);

        // Buyer self-approval MUST be ignored!
        let buyer_self_accept = OrderMessageContent::new_return_resolution(oid, true, Some("self"));
        let r_self_accept =
            make_kind16(&buyer, merchant.public_key(), 1_750_001_150, &buyer_self_accept);

        let proj_pending = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_ret),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_self_accept),
            ],
            &buyer_pk,
            false,
            1_750_001_200,
            exact_total_eval(25_000),
        )
        .expect("pending return projection");
        assert!(proj_pending.order.refund_requested);
        let rec = get_order_return_request(&proj_pending.order).expect("return record present");
        assert_eq!(rec.request_kind, ReturnRequestKind::Return);
        assert_eq!(rec.reason, "Item arrived damaged");
        assert_eq!(rec.resolution, ReturnRequestResolution::PendingReview);

        // Merchant Accept transitions cleanly to Accepted and clears refund_requested flag.
        let merch_accept = OrderMessageContent::new_return_resolution(
            oid,
            true,
            Some("Return approved; sending return label"),
        );
        let r_accept = make_kind16(&merchant, buyer.public_key(), 1_750_001_300, &merch_accept);
        let proj_accepted = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_ret),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_accept),
            ],
            &buyer_pk,
            false,
            1_750_001_400,
            exact_total_eval(25_000),
        )
        .expect("accepted return projection");
        assert!(!proj_accepted.order.refund_requested);
        let acc_rec = get_order_return_request(&proj_accepted.order).expect("accepted record");
        assert!(matches!(
            acc_rec.resolution,
            ReturnRequestResolution::Accepted { .. }
        ));

        // Merchant Decline transitions cleanly to Declined.
        let merch_decline =
            OrderMessageContent::new_return_resolution(oid, false, Some("Outside return window"));
        let r_decline = make_kind16(&merchant, buyer.public_key(), 1_750_001_300, &merch_decline);
        let proj_declined = project_order_from_rumors(
            None,
            &[
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_create),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_ret),
                persisted_from_rumor(&okey, oid, &buyer_pk, &merch_pk, &r_decline),
            ],
            &buyer_pk,
            false,
            1_750_001_400,
            exact_total_eval(25_000),
        )
        .expect("declined return projection");
        assert!(!proj_declined.order.refund_requested);
        let dec_rec = get_order_return_request(&proj_declined.order).expect("declined record");
        assert!(matches!(
            dec_rec.resolution,
            ReturnRequestResolution::Declined { .. }
        ));
    }
}
