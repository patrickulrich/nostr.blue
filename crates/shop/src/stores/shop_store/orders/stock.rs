//! Seller order stock adjustment CAS helper, oversell shortfall calculation,
//! Event Market tracked-allocation reservation checks, and persisted per-item
//! stock decision management (`3.14e`).

use super::*;
use crate::stores::shop_database::{
    composite_order_key_for_order, StockAdjustmentDecision, StockDecisionRecord,
};
use nostrblue_protocol::nip99_commerce::{
    parse_coord_parts, EventAssignmentInventory, EventAssignmentState,
};

/// Compare-And-Swap (CAS) snapshot of a `kind:30402` product listing revision
/// captured before a seller applies a stock decrement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockCasSnapshot {
    pub event_id: String,
    pub created_at: u64,
    pub current_stock: Option<u32>,
}

impl StockCasSnapshot {
    pub fn from_product(product: &Product) -> Self {
        Self {
            event_id: product.event_id.trim().to_ascii_lowercase(),
            created_at: product.created_at,
            current_stock: product.stock,
        }
    }
}

/// Reason a listing CAS check rejected an automated stock decrement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StockCasError {
    ListingMissing,
    UnlimitedStock,
    EventIdChanged { expected: String, actual: String },
    CreatedAtChanged { expected: u64, actual: u64 },
    StockChanged {
        expected: Option<u32>,
        actual: Option<u32>,
    },
}

impl std::fmt::Display for StockCasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ListingMissing => write!(
                f,
                "Listing could not be loaded from relays (deleted or unpublished)."
            ),
            Self::UnlimitedStock => write!(
                f,
                "Listing has unlimited stock (no stock tag) — manual stock update not required."
            ),
            Self::EventIdChanged { expected, actual } => write!(
                f,
                "Listing revision changed concurrently (expected event {}…, live {}…). Refresh before applying.",
                &expected[..expected.len().min(8)],
                &actual[..actual.len().min(8)]
            ),
            Self::CreatedAtChanged { expected, actual } => write!(
                f,
                "Listing timestamp changed concurrently (expected {expected}, live {actual}). Refresh before applying."
            ),
            Self::StockChanged { expected, actual } => write!(
                f,
                "Listing stock changed concurrently (expected {expected:?}, live {actual:?}). Refresh before applying."
            ),
        }
    }
}

/// Pure CAS check validating `(event_id, created_at, current_stock)` against a live
/// listing snapshot before republishing a decremented `kind:30402` product.
pub fn verify_stock_cas(
    expected: &StockCasSnapshot,
    live: Option<&StockCasSnapshot>,
) -> std::result::Result<u32, StockCasError> {
    let Some(live_snap) = live else {
        return Err(StockCasError::ListingMissing);
    };
    if !live_snap
        .event_id
        .trim()
        .eq_ignore_ascii_case(expected.event_id.trim())
    {
        return Err(StockCasError::EventIdChanged {
            expected: expected.event_id.trim().to_ascii_lowercase(),
            actual: live_snap.event_id.trim().to_ascii_lowercase(),
        });
    }
    if live_snap.created_at != expected.created_at {
        return Err(StockCasError::CreatedAtChanged {
            expected: expected.created_at,
            actual: live_snap.created_at,
        });
    }
    if live_snap.current_stock != expected.current_stock {
        return Err(StockCasError::StockChanged {
            expected: expected.current_stock,
            actual: live_snap.current_stock,
        });
    }
    match live_snap.current_stock {
        Some(stock) => Ok(stock),
        None => Err(StockCasError::UnlimitedStock),
    }
}

/// Calculated stock decrement plan for one order line item, including explicit oversell
/// shortfall and Event Market tracked-allocation reservation awareness (`3.14e`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StockAdjustmentPlan {
    pub product_coord: String,
    pub ordered_quantity: u32,
    pub current_stock: Option<u32>,
    pub next_stock: Option<u32>,
    /// Explicit oversell count: `ordered_quantity.saturating_sub(current_stock)`.
    pub shortfall: u32,
    /// Sum of active Event Market tracked allocations reserving units of this product.
    pub active_event_allocations: u32,
    /// Stock available for ordinary (non-Event Market) orders:
    /// `current_stock.saturating_sub(active_event_allocations)`.
    pub ordinary_available: Option<u32>,
    /// Shortfall against ordinary unreserved stock when this is not an Event Market order.
    pub ordinary_shortfall: u32,
    /// True when decrementing for an ordinary order dips below active Event Market reservations.
    pub breaches_event_reservation: bool,
    pub is_event_market_order: bool,
}

/// Pure calculation of stock decrement, oversell shortfall, and Event Market reservation impact.
pub fn compute_stock_adjustment_plan(
    product_coord: &str,
    ordered_quantity: u32,
    current_stock: Option<u32>,
    active_event_allocations: u32,
    is_event_market_order: bool,
) -> StockAdjustmentPlan {
    match current_stock {
        None => StockAdjustmentPlan {
            product_coord: product_coord.to_string(),
            ordered_quantity,
            current_stock: None,
            next_stock: None,
            shortfall: 0,
            active_event_allocations,
            ordinary_available: None,
            ordinary_shortfall: 0,
            breaches_event_reservation: false,
            is_event_market_order,
        },
        Some(stock) => {
            let shortfall = ordered_quantity.saturating_sub(stock);
            let next_stock = stock.saturating_sub(ordered_quantity);
            let ordinary_available = stock.saturating_sub(active_event_allocations);
            let ordinary_shortfall = if is_event_market_order {
                shortfall
            } else {
                ordered_quantity.saturating_sub(ordinary_available)
            };
            let breaches_event_reservation = !is_event_market_order
                && active_event_allocations > 0
                && next_stock < active_event_allocations;
            StockAdjustmentPlan {
                product_coord: product_coord.to_string(),
                ordered_quantity,
                current_stock: Some(stock),
                next_stock: Some(next_stock),
                shortfall,
                active_event_allocations,
                ordinary_available: Some(ordinary_available),
                ordinary_shortfall,
                breaches_event_reservation,
                is_event_market_order,
            }
        }
    }
}

fn canonical_coord_for_compare(raw: &str) -> String {
    if let Some((kind, pk, d)) = parse_coord_parts(raw) {
        format!("{kind}:{}:{d}", pk.to_ascii_lowercase())
    } else {
        raw.trim().to_ascii_lowercase()
    }
}

/// Sum active Event Market tracked-inventory allocations reserving units of `product_coord`
/// for `merchant_pubkey` across upcoming/live occurrences (`end_secs >= now_ts`).
pub fn compute_active_event_allocations_for_product(
    bundles: &[EventMarketBundle],
    product_coord: &str,
    merchant_pubkey: &str,
    now_ts: u64,
) -> u32 {
    let target_prod = canonical_coord_for_compare(product_coord);
    let target_merch = merchant_pubkey.trim().to_ascii_lowercase();
    let mut seen_assignments: HashSet<String> = HashSet::new();
    let mut total: u32 = 0;

    for bundle in bundles {
        for asg in &bundle.assignments {
            if asg.state != EventAssignmentState::Active {
                continue;
            }
            if !asg
                .merchant_pubkey
                .trim()
                .eq_ignore_ascii_case(&target_merch)
            {
                continue;
            }
            if canonical_coord_for_compare(&asg.product_coordinate) != target_prod {
                continue;
            }
            let EventAssignmentInventory::Tracked(qty) = asg.inventory else {
                continue;
            };
            if qty == 0 {
                continue;
            }
            let occ_norm = canonical_coord_for_compare(&asg.occurrence_coordinate);
            let occ_active = if let Some(occ) = bundle
                .occurrences
                .iter()
                .find(|o| canonical_coord_for_compare(&o.coordinate) == occ_norm)
            {
                occ.end_secs >= now_ts
            } else {
                bundle.is_live(now_ts) || bundle.is_upcoming(now_ts)
            };
            if !occ_active {
                continue;
            }
            let dedup_key = canonical_coord_for_compare(&asg.coordinate);
            if seen_assignments.insert(dedup_key) {
                total = total.saturating_add(qty);
            }
        }
    }
    total
}

/// Inspect cached Event Market bundles to compute active tracked reservations for `product_coord`.
pub fn get_cached_active_event_allocations(product_coord: &str, merchant_pubkey: &str) -> u32 {
    let bundles = EVENT_MARKETS.peek().clone();
    compute_active_event_allocations_for_product(
        &bundles,
        product_coord,
        merchant_pubkey,
        now_secs(),
    )
}

/// Fetch the live `kind:30402` product revision from relays for a canonical `"30402:<pk>:<d>"`
/// coordinate (bypassing stale local cache so CAS checks evaluate authoritative relay state).
pub async fn fetch_live_product_for_stock(product_coord: &str) -> Result<Option<Product>> {
    let Some((kind, pk_hex, d_tag)) = parse_coord_parts(product_coord) else {
        return Err(format!("Invalid product coordinate: {product_coord}"));
    };
    if kind != KIND_PRODUCT {
        return Err(format!("Expected kind {KIND_PRODUCT} product coordinate"));
    }
    let pk = PublicKey::from_hex(&pk_hex).map_err(|e| format!("Invalid product pubkey: {e}"))?;
    let coord = Coordinate::new(Kind::Custom(KIND_PRODUCT), pk).identifier(d_tag);
    let naddr = Nip19Coordinate::new(coord, Vec::new())
        .to_bech32()
        .map_err(|e| format!("Failed to encode product naddr: {e}"))?;
    fetch_product_by_naddr(&naddr).await
}

/// Load all persisted per-item stock decisions for `order` from `ShopDatabase`.
pub async fn load_order_stock_decisions(order: &ShopOrder) -> Result<Vec<StockDecisionRecord>> {
    let db = super::ensure_shop_db_for_current_account().await?;
    let order_key = composite_order_key_for_order(order);
    db.get_stock_decisions_for_order(&order_key).await
}

/// Persist an explicit per-item stock decision (`Declined` / `Unpublished` / `Applied`) for `order`.
#[allow(clippy::too_many_arguments)]
pub async fn record_order_stock_decision(
    order: &ShopOrder,
    product_coord: &str,
    ordered_quantity: u32,
    decision: StockAdjustmentDecision,
    previous_stock: Option<u32>,
    new_stock: Option<u32>,
    shortfall: u32,
    listing_event_id: Option<String>,
    note: Option<String>,
) -> Result<StockDecisionRecord> {
    let db = super::ensure_shop_db_for_current_account().await?;
    let order_key = composite_order_key_for_order(order);
    let record = StockDecisionRecord {
        order_key,
        order_id: order.order_id.clone(),
        product_coord: product_coord.trim().to_string(),
        decision,
        ordered_quantity,
        previous_stock,
        new_stock,
        shortfall,
        listing_event_id,
        note: note.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        decided_at: now_secs(),
    };
    db.save_stock_decision(&record).await?;
    Ok(record)
}

/// Verify CAS `(event_id, created_at, current_stock)` against the live `kind:30402` listing,
/// decrement stock cleanly (clamping at 0 and recording any oversell `shortfall`), republish
/// the product preserving all metadata, and persist the `Applied` decision in `ShopDatabase`.
pub async fn apply_order_item_stock_decrement(
    order: &ShopOrder,
    product_coord: &str,
    ordered_quantity: u32,
    expected_cas: StockCasSnapshot,
) -> Result<StockDecisionRecord> {
    let db = super::ensure_shop_db_for_current_account().await?;
    let order_key = composite_order_key_for_order(order);

    // Prevent cross-tab / double-click duplicate decrements for the same `(order, product_coord)`.
    if let Some(existing) = db.get_stock_decision(&order_key, product_coord).await?
        && existing.decision == StockAdjustmentDecision::Applied
    {
        return Err("Stock decrement was already applied for this item.".to_string());
    }

    let live_product = fetch_live_product_for_stock(product_coord).await?;
    let live_snap = live_product.as_ref().map(StockCasSnapshot::from_product);
    let verified_current_stock =
        verify_stock_cas(&expected_cas, live_snap.as_ref()).map_err(|e| e.to_string())?;
    let product = live_product.ok_or_else(|| StockCasError::ListingMissing.to_string())?;

    let active_allocs = get_cached_active_event_allocations(product_coord, &order.merchant_pubkey);
    let is_event_order = order.event_market_coord.is_some();
    let plan = compute_stock_adjustment_plan(
        product_coord,
        ordered_quantity,
        Some(verified_current_stock),
        active_allocs,
        is_event_order,
    );
    let next_stock = plan.next_stock.unwrap_or(0);

    let republished = set_product_stock(product, next_stock).await?;

    let note = if plan.shortfall > 0 {
        Some(format!(
            "Oversell shortfall of {} unit(s) detected (ordered {}, had {})",
            plan.shortfall, ordered_quantity, verified_current_stock
        ))
    } else if plan.breaches_event_reservation {
        Some(format!(
            "Stock dropped below {} Event Market reserved unit(s)",
            plan.active_event_allocations
        ))
    } else {
        None
    };

    let record = StockDecisionRecord {
        order_key,
        order_id: order.order_id.clone(),
        product_coord: product_coord.trim().to_string(),
        decision: StockAdjustmentDecision::Applied,
        ordered_quantity,
        previous_stock: Some(verified_current_stock),
        new_stock: Some(next_stock),
        shortfall: plan.shortfall,
        listing_event_id: Some(republished.event_id),
        note,
        decided_at: now_secs(),
    };
    db.save_stock_decision(&record).await?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostrblue_protocol::nip52::{parse_calendar_event, KIND_TIME_CALENDAR_EVENT};
    use nostrblue_protocol::nip99_commerce::{
        EventFulfillmentMethod, EventMarketAssignment, EventMarketRoster, EventMarketStatus,
    };

    #[test]
    fn verify_stock_cas_detects_all_revision_mismatches() {
        let expected = StockCasSnapshot {
            event_id: "aa".repeat(32),
            created_at: 1_750_000_100,
            current_stock: Some(5),
        };

        assert_eq!(verify_stock_cas(&expected, Some(&expected)), Ok(5));
        assert_eq!(
            verify_stock_cas(&expected, None),
            Err(StockCasError::ListingMissing)
        );

        let wrong_id = StockCasSnapshot {
            event_id: "bb".repeat(32),
            ..expected.clone()
        };
        assert!(matches!(
            verify_stock_cas(&expected, Some(&wrong_id)),
            Err(StockCasError::EventIdChanged { .. })
        ));

        let wrong_ts = StockCasSnapshot {
            created_at: 1_750_000_200,
            ..expected.clone()
        };
        assert_eq!(
            verify_stock_cas(&expected, Some(&wrong_ts)),
            Err(StockCasError::CreatedAtChanged {
                expected: 1_750_000_100,
                actual: 1_750_000_200,
            })
        );

        let wrong_stock = StockCasSnapshot {
            current_stock: Some(4),
            ..expected.clone()
        };
        assert_eq!(
            verify_stock_cas(&expected, Some(&wrong_stock)),
            Err(StockCasError::StockChanged {
                expected: Some(5),
                actual: Some(4),
            })
        );

        let unlimited = StockCasSnapshot {
            current_stock: None,
            ..expected.clone()
        };
        assert_eq!(
            verify_stock_cas(&unlimited, Some(&unlimited)),
            Err(StockCasError::UnlimitedStock)
        );
    }

    #[test]
    fn compute_stock_adjustment_plan_handles_shortfall_and_event_reservations() {
        let coord = "30402:aaaa:honey-jar";

        // 1. Clean decrement with no shortfall and no Event Market reservations.
        let clean = compute_stock_adjustment_plan(coord, 2, Some(10), 0, false);
        assert_eq!(clean.next_stock, Some(8));
        assert_eq!(clean.shortfall, 0);
        assert_eq!(clean.ordinary_available, Some(10));
        assert!(!clean.breaches_event_reservation);

        // 2. Oversell shortfall (`ordered > current_stock`) clamps next_stock at 0 and reports shortfall.
        let oversell = compute_stock_adjustment_plan(coord, 5, Some(3), 0, false);
        assert_eq!(oversell.next_stock, Some(0));
        assert_eq!(oversell.shortfall, 2);

        // 3. Ordinary order dipping into Event Market reservation (`stock = 6, reserved = 4 -> ordinary_available = 2`).
        let reserved_breach = compute_stock_adjustment_plan(coord, 3, Some(6), 4, false);
        assert_eq!(reserved_breach.next_stock, Some(3));
        assert_eq!(reserved_breach.shortfall, 0);
        assert_eq!(reserved_breach.ordinary_available, Some(2));
        assert_eq!(reserved_breach.ordinary_shortfall, 1);
        assert!(reserved_breach.breaches_event_reservation);

        // 4. Event Market order itself does NOT trigger an ordinary-order reservation breach.
        let event_order = compute_stock_adjustment_plan(coord, 3, Some(6), 4, true);
        assert_eq!(event_order.next_stock, Some(3));
        assert_eq!(event_order.shortfall, 0);
        assert!(!event_order.breaches_event_reservation);
    }

    #[test]
    fn active_event_allocations_sums_only_live_active_tracked_assignments() {
        let org_keys = Keys::generate();
        let org_pk = org_keys.public_key().to_hex().to_ascii_lowercase();
        const MERCH: &str = "1111111111111111111111111111111111111111111111111111111111111111";
        let prod_coord = format!("30402:{MERCH}:jam-jar");
        let mkt_coord = format!("30409:{org_pk}:sat-mkt");
        let live_occ_coord = format!("31923:{org_pk}:occ-live");
        let ended_occ_coord = format!("31923:{org_pk}:occ-ended");
        let now = 1_750_005_000;

        let make_occ = |d_tag: &str, coord: &str, start: u64, end: u64| {
            let ev = EventBuilder::new(Kind::Custom(KIND_TIME_CALENDAR_EVENT), "")
                .tags([
                    Tag::identifier(d_tag),
                    Tag::custom("title", ["Saturday Market"]),
                    Tag::custom("start", [start.to_string()]),
                    Tag::custom("end", [end.to_string()]),
                ])
                .finalize(&org_keys)
                .unwrap();
            let cal_ev = parse_calendar_event(&ev).expect("valid calendar occurrence");
            EventMarketOccurrence {
                coordinate: coord.to_string(),
                event: cal_ev,
                start_secs: start,
                end_secs: end,
            }
        };

        let bundle = EventMarketBundle {
            roster: EventMarketRoster {
                event_id: "01".repeat(32),
                d_tag: "sat-mkt".into(),
                coordinate: mkt_coord.clone(),
                naddr: String::new(),
                organizer_pubkey: org_pk.clone(),
                schedule_coordinate: Some(live_occ_coord.clone()),
                status: EventMarketStatus::Open,
                title: "Saturday Market".into(),
                summary: None,
                description: None,
                banner: None,
                location: None,
                geohash: None,
                pickup_instructions: None,
                merchant_pubkeys: vec![MERCH.into()],
                merchants: Vec::new(),
                tags: Vec::new(),
                protocol_version: 2,
                prev_event_id: None,
                organizer_fee: None,
                organizer_fee_malformed: false,
                created_at: now - 10_000,
            },
            calendar_series: None,
            occurrences: vec![
                make_occ("occ-live", &live_occ_coord, now - 1_000, now + 3_600),
                make_occ("occ-ended", &ended_occ_coord, now - 7_200, now - 1_000),
            ],
            authorized_merchants: HashSet::from([MERCH.to_string()]),
            authorizations: Vec::new(),
            auth_transitions: Vec::new(),
            auth_states: HashMap::new(),
            auth_deletion_events: Vec::new(),
            assignments: vec![
                // Counted: active + live occurrence + Tracked(4)
                EventMarketAssignment {
                    d_tag: "asg-live".into(),
                    event_id: "11".repeat(32),
                    coordinate: format!("30410:{MERCH}:asg-live"),
                    created_at: now - 500,
                    author_pubkey: MERCH.into(),
                    merchant_pubkey: MERCH.into(),
                    market_coordinate: mkt_coord.clone(),
                    occurrence_coordinate: live_occ_coord.clone(),
                    product_coordinate: prod_coord.clone(),
                    state: EventAssignmentState::Active,
                    inventory: EventAssignmentInventory::Tracked(4),
                    fulfillment_methods: vec![EventFulfillmentMethod::Pickup],
                    stock_pool: None,
                    is_v2: true,
                },
                // Ignored: ended occurrence
                EventMarketAssignment {
                    d_tag: "asg-ended".into(),
                    event_id: "22".repeat(32),
                    coordinate: format!("30410:{MERCH}:asg-ended"),
                    created_at: now - 500,
                    author_pubkey: MERCH.into(),
                    merchant_pubkey: MERCH.into(),
                    market_coordinate: mkt_coord.clone(),
                    occurrence_coordinate: ended_occ_coord,
                    product_coordinate: prod_coord.clone(),
                    state: EventAssignmentState::Active,
                    inventory: EventAssignmentInventory::Tracked(9),
                    fulfillment_methods: vec![EventFulfillmentMethod::Pickup],
                    stock_pool: None,
                    is_v2: true,
                },
                // Ignored: removed state
                EventMarketAssignment {
                    d_tag: "asg-removed".into(),
                    event_id: "33".repeat(32),
                    coordinate: format!("30410:{MERCH}:asg-removed"),
                    created_at: now - 500,
                    author_pubkey: MERCH.into(),
                    merchant_pubkey: MERCH.into(),
                    market_coordinate: mkt_coord,
                    occurrence_coordinate: live_occ_coord,
                    product_coordinate: prod_coord.clone(),
                    state: EventAssignmentState::Removed,
                    inventory: EventAssignmentInventory::Tracked(7),
                    fulfillment_methods: vec![EventFulfillmentMethod::Pickup],
                    stock_pool: None,
                    is_v2: true,
                },
            ],
            organizer_has_dm_inbox: true,
        };

        let active =
            compute_active_event_allocations_for_product(&[bundle], &prod_coord, MERCH, now);
        assert_eq!(active, 4);
    }
}
