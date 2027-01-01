//! Live Checkout Authority Pre-Flight Verification (`authority.rs`).
//!
//! Runs before any payment is executed so buyers never pay stale prices,
//! deleted/expired/hidden/variable listings, malformed shipping metadata,
//! revoked DM inboxes, or invalid Event Market grants:
//! 1. Re-fetches live `kind 30402` product revisions (no `.limit(1)`), `kind 5`
//!    deletions (without `#k` blind spots), `kind 30405` collection shipping refs,
//!    and `kind 30406` merchant & third-party shipping options/policies across
//!    marketplace relays, merchant NIP-65 write relays, and the READ pool.
//! 2. Verifies cryptographic signatures (`Event::verify()`), NIP-40 expiration,
//!    NIP-09 tombstones, `ListingStatus::is_purchasable()`, `ProductType::Variable`
//!    rejection, strict price & shipping metadata integrity, and stock availability.
//! 3. Fetches live payout capabilities (`0`/`10019`/`10022`/`10133`) via
//!    `feeds::fetch_merchant_payout_capabilities` (never retaining removed `lud16`
//!    from `PROFILE_CACHE`) and NIP-17 `kind 10050` DM inboxes (honoring
//!    signed-empty revocations without stale fallback).
//! 4. Validates Event Market rosters (`30409`), occurrences (`31922`/`31923`),
//!    v2 merchant authorization DAGs (`3841`), assignments (`30410`), organizer
//!    DM inbox readiness, and organizer fee terms, collecting verified signed
//!    evidence events for `EventOrderTagsInput`.

use super::*;
use crate::stores::nostr_client::RelayPageOutcome;
use crate::utils::nip99::{CartItem, ListingStatus, Product, ProductType, ShippingOption};
use nostrblue_protocol::nip99_commerce::{
    is_assignment_product_suitable_for_handoff, is_valid_fee_lightning_address,
    parse_product_coordinate, DeletionCandidate, EventAssignmentInventory, EventAssignmentState,
    EventAuthReductionState, EventFulfillmentMethod, EventMarketOrganizerFee, EventMarketStatus,
    EventOrderAssignmentRef, EventOrderTagsInput, EventPickupHandoffMode, ProductDeletionIndex,
};
use std::cmp::Reverse;

/// Verified Event Market authority context for one merchant in a checkout batch
/// (`P1-161`, `P1-163`, `P1-165`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MerchantEventMarketAuthority {
    pub market_coordinate: String,
    pub market_title: String,
    pub organizer_pubkey: String,
    pub occurrence_coordinate: String,
    pub roster_created_at: u64,
    pub organizer_fee: Option<EventMarketOrganizerFee>,
    pub organizer_fee_malformed: bool,
    pub order_tags: Option<EventOrderTagsInput>,
}

/// Live payment, messaging, shipping, & Event Market authority summary for one merchant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MerchantCheckoutAuthority {
    pub merchant_pubkey: String,
    pub has_dm_inbox: bool,
    pub dm_inbox_relays: Vec<String>,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    pub lightning_target: Option<String>,
    pub live_profile_name: Option<String>,
    pub has_cashu_mint: bool,
    pub has_bch_config: bool,
    pub has_scruple_config: bool,
    pub shipping_policy: Option<ShippingOption>,
    /// All live weight-banded Kind-30406 policies owned by this merchant or referenced
    /// by this merchant's products / `30405:` collections (`P1-143`, `P1-117`).
    pub shipping_policies: Vec<ShippingOption>,
    /// All live flat Kind-30406 options owned by this merchant or referenced directly
    /// or via `30405:` collections (`P1-117`).
    pub flat_shipping_options: Vec<ShippingOption>,
    /// Resolved `30405:<pk>:<d>` collection coordinate → canonical `30406:<pk>:<d>` coords (`P1-117`).
    pub collection_shipping_map: HashMap<String, Vec<String>>,
    /// Verified Event Market authority & signed evidence when this batch is an Event Market order.
    pub event_market: Option<MerchantEventMarketAuthority>,
}

/// Specific pre-flight blocker detected before checkout payment.
#[derive(Clone, Debug, PartialEq)]
pub enum ProductAuthorityIssue {
    Deleted {
        title: String,
        coordinate: String,
    },
    Expired {
        title: String,
        coordinate: String,
    },
    UnavailableStatus {
        title: String,
        coordinate: String,
        status: ListingStatus,
    },
    VariableParentNotPurchasable {
        title: String,
        coordinate: String,
    },
    PriceMalformed {
        title: String,
        coordinate: String,
    },
    ShippingMetadataMalformed {
        title: String,
        coordinate: String,
    },
    PriceChanged {
        title: String,
        coordinate: String,
        old_display: String,
        new_display: String,
    },
    InsufficientStock {
        title: String,
        coordinate: String,
        requested: u32,
        available: u32,
    },
    EventMarketBlocked {
        reason: String,
    },
    MissingBuyerInbox,
    MissingMerchantInbox {
        merchant_pubkey: String,
    },
    UnverifiedListing {
        title: String,
        coordinate: String,
        reason: String,
    },
    UnavailableAuthority {
        reason: String,
    },
}

impl ProductAuthorityIssue {
    /// True if this issue must block payment until resolved.
    /// Includes `PriceChanged` so buyers explicitly accept refreshed live Kind-30402
    /// listing snapshots before funding checkout (`P1-24`).
    pub fn is_blocking(&self) -> bool {
        true
    }

    pub fn message(&self) -> String {
        match self {
            Self::Deleted { title, .. } => {
                format!("\"{title}\" was deleted by the merchant.")
            }
            Self::Expired { title, .. } => {
                format!("\"{title}\" has expired and is no longer available.")
            }
            Self::UnavailableStatus { title, status, .. } => {
                format!(
                    "\"{title}\" is currently unavailable ({}).",
                    status.badge_label().unwrap_or("Unavailable")
                )
            }
            Self::VariableParentNotPurchasable { title, .. } => {
                format!(
                    "\"{title}\" is a variable product family — select a concrete variation before checking out."
                )
            }
            Self::PriceMalformed { title, .. } => {
                format!("\"{title}\" has malformed or conflicting price metadata.")
            }
            Self::ShippingMetadataMalformed { title, .. } => {
                format!("\"{title}\" has malformed shipping option or shipping adjustment metadata.")
            }
            Self::PriceChanged {
                title,
                old_display,
                new_display,
                ..
            } => {
                format!("\"{title}\" price updated from {old_display} to {new_display}.")
            }
            Self::InsufficientStock {
                title,
                requested,
                available,
                ..
            } => {
                format!("\"{title}\" has only {available} left in stock (requested {requested}).")
            }
            Self::EventMarketBlocked { reason } => reason.clone(),
            Self::MissingBuyerInbox => {
                "Your account has no NIP-17 DM inbox relays (kind 10050). Configure them in Settings → Relays so you can receive order receipts and tracking updates.".to_string()
            }
            Self::MissingMerchantInbox { merchant_pubkey } => {
                format!(
                    "Merchant {} has no NIP-17 DM inbox relays (kind 10050) and cannot receive private orders.",
                    crate::utils::format::format_npub_short(merchant_pubkey)
                )
            }
            Self::UnverifiedListing { title, reason, .. } => {
                format!("\"{title}\" could not be verified live on relays ({reason}).")
            }
            Self::UnavailableAuthority { reason } => reason.clone(),
        }
    }
}

/// Complete checkout pre-flight verification report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckoutPreflightReport {
    pub ok: bool,
    pub refreshed_products: HashMap<String, Product>,
    pub merchant_authorities: HashMap<String, MerchantCheckoutAuthority>,
    pub buyer_has_dm_inbox: bool,
    pub issues: Vec<ProductAuthorityIssue>,
    pub verified_at: u64,
}

impl CheckoutPreflightReport {
    pub fn blocking_issues(&self) -> Vec<&ProductAuthorityIssue> {
        self.issues.iter().filter(|i| i.is_blocking()).collect()
    }

    pub fn warnings(&self) -> Vec<&ProductAuthorityIssue> {
        self.issues.iter().filter(|i| !i.is_blocking()).collect()
    }
}

/// Explicitly verify an embedded signed Nostr event JSON snapshot (e.g. from
/// an order `["evidence", id, json]` tag) before trusting historical quotes or
/// Event Market grants.
#[allow(dead_code)]
pub fn verify_embedded_evidence_event(raw_json: &str) -> Result<NostrEvent> {
    let ev = NostrEvent::from_json(raw_json)
        .map_err(|e| format!("Invalid embedded evidence JSON: {e}"))?;
    ev.verify()
        .map_err(|e| format!("Embedded evidence signature verification failed: {e}"))?;
    Ok(ev)
}

/// Resolve an author's NIP-17 DM inbox relays (`kind 10050`) from verified signed
/// events using strict NIP-01 newest-wins `(created_at, Reverse(event_id))` ordering.
///
/// - Returns `Some(relays)` when at least one verified `kind 10050` event was observed.
///   An empty `Vec` is an explicit signed revocation (`P1-144`) — callers MUST NOT fall
///   back to older or cached inbox relays!
/// - Returns `None` when no verified `kind 10050` event was observed at all.
pub fn resolve_inbox_relays_from_events(
    events: &[NostrEvent],
    author_hex: &str,
) -> Option<Vec<String>> {
    let target = author_hex.trim().to_ascii_lowercase();
    let newest = events
        .iter()
        .filter(|ev| {
            ev.kind == Kind::InboxRelays
                && ev.pubkey.to_hex().eq_ignore_ascii_case(&target)
                && ev.verify().is_ok()
        })
        .max_by_key(|ev| (ev.created_at, Reverse(ev.id)))?;

    let mut relays: Vec<String> = Vec::new();
    for tag in newest.tags.iter() {
        if tag.kind() == "relay"
            && let Some(raw) = tag.content().map(str::trim)
            && let Ok(parsed) = nostr::types::url::RelayUrl::parse(raw)
        {
            let url_str = parsed.to_string();
            if !relays.contains(&url_str) {
                relays.push(url_str);
            }
        }
    }
    Some(relays)
}

/// Evaluate one live `Product` revision against a `CartItem` (`P1-24`, `P1-146`,
/// `P1-147`, `P1-149`), returning all blocking authority issues.
pub fn evaluate_live_product_for_cart_item(
    item: &CartItem,
    live_product: &Product,
    is_deleted: bool,
    is_expired: bool,
) -> Vec<ProductAuthorityIssue> {
    let mut issues = Vec::new();
    if is_deleted {
        issues.push(ProductAuthorityIssue::Deleted {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
        });
        return issues;
    }
    if is_expired {
        issues.push(ProductAuthorityIssue::Expired {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
        });
        return issues;
    }
    if live_product.product_type == ProductType::Variable {
        issues.push(ProductAuthorityIssue::VariableParentNotPurchasable {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
        });
    }
    if live_product.price_evidence_malformed {
        issues.push(ProductAuthorityIssue::PriceMalformed {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
        });
    }
    if live_product.has_malformed_shipping_metadata() {
        issues.push(ProductAuthorityIssue::ShippingMetadataMalformed {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
        });
    }
    let status = live_product.listing_status();
    if !status.is_purchasable() {
        issues.push(ProductAuthorityIssue::UnavailableStatus {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
            status,
        });
    } else if live_product.product_type != ProductType::Variable
        && let Some(avail) = live_product.stock
    {
        if avail == 0 {
            issues.push(ProductAuthorityIssue::UnavailableStatus {
                title: live_product.title.clone(),
                coordinate: live_product.coordinate.clone(),
                status: ListingStatus::OutOfStock,
            });
        } else if item.quantity > avail {
            issues.push(ProductAuthorityIssue::InsufficientStock {
                title: live_product.title.clone(),
                coordinate: live_product.coordinate.clone(),
                requested: item.quantity,
                available: avail,
            });
        }
    }
    if (live_product.price.amount - item.product.price.amount).abs() > 1e-9
        || !live_product
            .price
            .currency
            .eq_ignore_ascii_case(&item.product.price.currency)
    {
        issues.push(ProductAuthorityIssue::PriceChanged {
            title: live_product.title.clone(),
            coordinate: live_product.coordinate.clone(),
            old_display: item.product.price.display_compact(),
            new_display: live_product.price.display_compact(),
        });
    }
    issues
}

fn is_newer_event(candidate: &NostrEvent, existing: &NostrEvent) -> bool {
    super::is_newer_replaceable_event(candidate, existing)
}

fn is_newer_shipping(candidate: &ShippingOption, existing: &ShippingOption) -> bool {
    super::is_newer_replaceable(
        candidate.created_at,
        &candidate.event_id,
        existing.created_at,
        &existing.event_id,
    )
}

/// Outcome of inserting a candidate Kind-30406 shipping option into a coordinate
/// map using canonical NIP-01 `(created_at, Reverse(event_id))` precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShippingDedupOutcome {
    Inserted,
    ReplacedNewer,
    /// Two distinct events shared the exact same `(coordinate, created_at)` —
    /// resolved deterministically by keeping the lowest `event_id` per NIP-01.
    EqualTimestampConflict { candidate_won: bool },
    KeptExisting,
}

/// Upsert a Kind-30406 shipping option into `map` keyed by normalized coordinate
/// using canonical NIP-01 `(created_at, Reverse(event_id))` ordering, explicitly
/// detecting equal-timestamp conflicts between distinct event IDs (`CM-READ-08`).
pub fn upsert_shipping_option_nip01(
    map: &mut HashMap<String, ShippingOption>,
    opt: ShippingOption,
) -> ShippingDedupOutcome {
    let key = normalize_shop_coord(&opt.coordinate);
    match map.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(opt);
            ShippingDedupOutcome::Inserted
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            let prev = slot.get();
            if opt.created_at == prev.created_at
                && !opt.event_id.eq_ignore_ascii_case(&prev.event_id)
            {
                let candidate_won = is_newer_shipping(&opt, prev);
                if candidate_won {
                    log::warn!(
                        "Equal-timestamp Kind-30406 shipping conflict for {}: adopting lower event_id {} over {}",
                        opt.coordinate,
                        opt.event_id,
                        prev.event_id
                    );
                    slot.insert(opt);
                } else {
                    log::warn!(
                        "Equal-timestamp Kind-30406 shipping conflict for {}: keeping lower event_id {} over {}",
                        prev.coordinate,
                        prev.event_id,
                        opt.event_id
                    );
                }
                ShippingDedupOutcome::EqualTimestampConflict { candidate_won }
            } else if is_newer_shipping(&opt, prev) {
                slot.insert(opt);
                ShippingDedupOutcome::ReplacedNewer
            } else {
                ShippingDedupOutcome::KeptExisting
            }
        }
    }
}

/// Deduplicate Kind-30406 shipping options using canonical NIP-01 ordering and
/// return `(deduped_by_coord, conflict_coords)` where `conflict_coords` lists
/// coordinates that experienced an equal-timestamp conflict between distinct event IDs.
pub fn deduplicate_shipping_options_nip01(
    options: impl IntoIterator<Item = ShippingOption>,
) -> (HashMap<String, ShippingOption>, Vec<String>) {
    let mut map: HashMap<String, ShippingOption> = HashMap::new();
    let mut conflicts: Vec<String> = Vec::new();
    for opt in options {
        let coord = normalize_shop_coord(&opt.coordinate);
        if matches!(
            upsert_shipping_option_nip01(&mut map, opt),
            ShippingDedupOutcome::EqualTimestampConflict { .. }
        ) && !conflicts.contains(&coord)
        {
            conflicts.push(coord);
        }
    }
    (map, conflicts)
}

fn extract_30406_ref(raw: &str) -> Option<(String, PublicKey, String)> {
    let norm = normalize_shop_coord(raw);
    let mut parts = norm.splitn(3, ':');
    let kind = parts.next()?;
    let pk_hex = parts.next()?;
    let d_tag = parts.next()?;
    if kind != "30406" || d_tag.is_empty() {
        return None;
    }
    let pk = PublicKey::from_hex(pk_hex).ok()?;
    let d_tag_owned = d_tag.to_string();
    Some((norm, pk, d_tag_owned))
}

/// Fetch signed Nostr events by hex `EventId` from local SDK DB first, falling back
/// to live commerce relays for any missing IDs, verifying every event signature (`P1-163`).
async fn fetch_verified_evidence_events(
    client: &Client,
    target_urls: &[nostr::types::url::RelayUrl],
    event_ids_hex: &[String],
) -> Vec<NostrEvent> {
    let mut unique_ids: Vec<EventId> = Vec::new();
    let mut seen: HashSet<EventId> = HashSet::new();
    for raw in event_ids_hex {
        if let Ok(eid) = EventId::from_hex(raw.trim())
            && seen.insert(eid)
        {
            unique_ids.push(eid);
        }
    }
    if unique_ids.is_empty() {
        return Vec::new();
    }

    let mut found: HashMap<EventId, NostrEvent> = HashMap::new();
    let db_filter = Filter::new().ids(unique_ids.clone());
    if let Ok(db_evs) = nostr_client::query_db_with_client(client, db_filter).await {
        for ev in db_evs {
            if ev.verify().is_ok() {
                found.insert(ev.id, ev);
            }
        }
    }

    let missing: Vec<EventId> = unique_ids
        .iter()
        .copied()
        .filter(|id| !found.contains_key(id))
        .collect();
    if !missing.is_empty() {
        let live_filter = Filter::new().ids(missing).limit(50);
        if let Ok(evs) =
            fetch_commerce_filters_live(client, target_urls, vec![live_filter], Duration::from_secs(5))
                .await
        {
            for ev in evs {
                if ev.verify().is_ok() {
                    found.insert(ev.id, ev);
                }
            }
        }
    }

    unique_ids
        .into_iter()
        .filter_map(|id| found.remove(&id))
        .collect()
}

/// Run live pre-flight checkout authority verification across all items and
/// merchants in `items`.
pub async fn run_checkout_authority_preflight(
    items: &[CartItem],
) -> Result<CheckoutPreflightReport> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();
    let now_ts = Timestamp::from(now);

    let mut merchant_pks: Vec<PublicKey> = Vec::new();
    let mut merchant_hex_set: HashSet<String> = HashSet::new();
    let mut prod_filters: Vec<Filter> = Vec::new();
    let mut seen_prod_coords: HashSet<String> = HashSet::new();

    for item in items {
        let pk_lower = item.product.pubkey.trim().to_ascii_lowercase();
        if let Ok(pk) = PublicKey::from_hex(&pk_lower) {
            if merchant_hex_set.insert(pk_lower.clone()) {
                merchant_pks.push(pk);
            }
            let prod_key = normalize_shop_coord(&item.product.coordinate);
            if seen_prod_coords.insert(prod_key) {
                // No `.limit(1)` so NIP-01 newest revision always wins across relays (`P1-144`).
                prod_filters.push(
                    Filter::new()
                        .kind(Kind::Custom(KIND_PRODUCT))
                        .author(pk)
                        .identifier(&item.product.d_tag)
                        .limit(10),
                );
            }
            // If this is a Variation, also fetch its parent Kind-30402 so Event Market
            // suitability checks can verify `parent_is_variable` against live state.
            if let Some(ref parent_coord) = item.product.parent_product
                && let Some((parent_pk_hex, parent_d)) = parse_product_coordinate(parent_coord)
                && let Ok(parent_pk) = PublicKey::from_hex(&parent_pk_hex)
            {
                let parent_key = format!("{KIND_PRODUCT}:{parent_pk_hex}:{parent_d}");
                if seen_prod_coords.insert(parent_key) {
                    prod_filters.push(
                        Filter::new()
                            .kind(Kind::Custom(KIND_PRODUCT))
                            .author(parent_pk)
                            .identifier(parent_d)
                            .limit(10),
                    );
                }
            }
        }
    }

    let buyer_pk = nostr_client::get_cached_pubkey().ok();
    let mut discovery_authors = merchant_pks.clone();
    if let Some(bpk) = buyer_pk
        && !discovery_authors.contains(&bpk)
    {
        discovery_authors.push(bpk);
    }

    // Resolve merchant NIP-65 write relays so listings, deletions, shipping, and inboxes
    // published to merchant write relays + marketplace relays are all reached (`P1-144`).
    let mut merchant_write_urls: Vec<String> = Vec::new();
    for pk_hex in &merchant_hex_set {
        let urls = crate::stores::relay::coverage::resolve_user_relays(
            pk_hex,
            crate::stores::relay::coverage::RelayPurpose::Write,
        )
        .await;
        for u in urls {
            if !merchant_write_urls.contains(&u) {
                merchant_write_urls.push(u);
            }
        }
    }
    let ephemeral_guard = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
        &client,
        &merchant_write_urls,
    )
    .await;
    let target_urls = collect_commerce_target_urls(&client, &ephemeral_guard.connected).await;

    // 1. Build parallel filters: live products, deletions (NO `#k` filter — `P1-144`),
    //    shipping options (merchant + third-party `30406:` refs without `.limit(1)`),
    //    and `kind 10050` DM inboxes.
    let mut shipping_authors: Vec<PublicKey> = merchant_pks.clone();
    let mut shipping_author_hex: HashSet<String> = merchant_hex_set.clone();
    let mut third_party_shipping_filters: Vec<Filter> = Vec::new();
    let mut seen_tp_coords: HashSet<String> = HashSet::new();
    for item in items {
        for raw_coord in &item.product.shipping_options {
            if let Some((norm, ship_pk, d_tag)) = extract_30406_ref(raw_coord) {
                let ship_pk_hex = ship_pk.to_hex().to_ascii_lowercase();
                if !merchant_hex_set.contains(&ship_pk_hex) && seen_tp_coords.insert(norm) {
                    if shipping_author_hex.insert(ship_pk_hex) {
                        shipping_authors.push(ship_pk);
                    }
                    third_party_shipping_filters.push(
                        Filter::new()
                            .kind(Kind::Custom(KIND_SHIPPING))
                            .author(ship_pk)
                            .identifier(d_tag)
                            .limit(10),
                    );
                }
            }
        }
    }

    // NIP-09 Kind-5 deletions WITHOUT optional `#k` tag (`P1-144`).
    let del_filters: Vec<Filter> = shipping_authors
        .chunks(50)
        .map(|chunk| {
            Filter::new()
                .kind(Kind::EventDeletion)
                .authors(chunk.iter().copied())
                .limit(500)
        })
        .collect();

    let mut shipping_filters = Vec::new();
    if !merchant_pks.is_empty() {
        shipping_filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_SHIPPING))
                .authors(merchant_pks.clone())
                .limit(100),
        );
    }
    shipping_filters.extend(third_party_shipping_filters);

    let inbox_filter = Filter::new()
        .kind(Kind::InboxRelays)
        .authors(discovery_authors.clone())
        .limit(100);

    let prod_targets: Vec<_> = target_urls
        .iter()
        .cloned()
        .map(|u| (u, prod_filters.clone()))
        .collect();
    let del_targets: Vec<_> = target_urls
        .iter()
        .cloned()
        .map(|u| (u, del_filters.clone()))
        .collect();
    let ship_targets: Vec<_> = target_urls
        .iter()
        .cloned()
        .map(|u| (u, shipping_filters.clone()))
        .collect();
    let inbox_targets: Vec<_> = target_urls
        .iter()
        .cloned()
        .map(|u| (u, vec![inbox_filter.clone()]))
        .collect();

    let (
        prod_report_res,
        del_report_res,
        ship_report_res,
        indexer_inbox_res,
        relay_inbox_report,
        db_inbox_res,
        payout_caps_vec,
    ) = futures::join!(
        async {
            if prod_filters.is_empty() || prod_targets.is_empty() {
                None
            } else {
                Some(
                    nostr_client::fetch_events_per_relay_report(
                        &client,
                        prod_targets,
                        Duration::from_secs(7),
                    )
                    .await,
                )
            }
        },
        async {
            if del_filters.is_empty() || del_targets.is_empty() {
                None
            } else {
                Some(
                    nostr_client::fetch_events_per_relay_report(
                        &client,
                        del_targets,
                        Duration::from_secs(6),
                    )
                    .await,
                )
            }
        },
        async {
            if shipping_filters.is_empty() || ship_targets.is_empty() {
                None
            } else {
                Some(
                    nostr_client::fetch_events_per_relay_report(
                        &client,
                        ship_targets,
                        Duration::from_secs(6),
                    )
                    .await,
                )
            }
        },
        crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            inbox_filter.clone(),
            Duration::from_secs(6),
        ),
        async {
            if inbox_targets.is_empty() {
                None
            } else {
                Some(
                    nostr_client::fetch_events_per_relay_report(
                        &client,
                        inbox_targets,
                        Duration::from_secs(5),
                    )
                    .await,
                )
            }
        },
        nostr_client::query_db_with_client(&client, inbox_filter),
        // Shared live payout capability resolver across general READ, merchant NIP-65 write,
        // marketplace relays, indexers, and DB (`P1-144` — never retains removed `lud16`).
        futures::future::join_all(merchant_hex_set.iter().map(|pk_hex| async move {
            let caps = feeds::fetch_merchant_payout_capabilities(pk_hex).await;
            (pk_hex.clone(), caps)
        })),
    );

    let mut transport_issues: Vec<ProductAuthorityIssue> = Vec::new();

    // 2. Collect Kind-5 deletion index (fail closed if relays were configured yet zero answered EOSE)
    let mut del_events_by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    match del_report_res {
        Some(ref report) => {
            let any_eose = report
                .relays
                .iter()
                .any(|r| matches!(r.outcome, RelayPageOutcome::Eose));
            if !report.relays.is_empty() && !any_eose {
                log::warn!("Checkout authority deletion fetch failed across all relays");
                transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
                    reason: "Could not verify merchant deletion status from relays. Retry before paying.".to_string(),
                });
            }
            for ev in report.all_events_deduped() {
                if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                    del_events_by_id.insert(ev.id, ev);
                }
            }
        }
        None if !del_filters.is_empty() => {
            transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
                reason: "No connected relays available to verify deletion status. Connect to a relay and retry.".to_string(),
            });
        }
        None => {}
    }
    for df in &del_filters {
        if let Ok(db_evs) = nostr_client::query_db_with_client(&client, df.clone()).await {
            for ev in db_evs {
                if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                    del_events_by_id.entry(ev.id).or_insert(ev);
                }
            }
        }
    }
    let del_events: Vec<NostrEvent> = del_events_by_id.into_values().collect();
    if !del_events.is_empty() {
        crate::stores::event_cache::warm_events_from_db(&del_events);
    }
    let deletion_index = ProductDeletionIndex::from_events(&del_events);

    // 3. Collect newest verified Kind-30402 product revisions with strict NIP-01 tie-break
    let mut newest_event_by_coord: HashMap<String, NostrEvent> = HashMap::new();
    match prod_report_res {
        Some(ref report) => {
            let any_eose = report
                .relays
                .iter()
                .any(|r| matches!(r.outcome, RelayPageOutcome::Eose));
            if !report.relays.is_empty() && !any_eose {
                transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
                    reason: "Could not fetch live product listings from relays. Check your connection and retry.".to_string(),
                });
            }
            for ev in report.all_events_deduped() {
                if ev.verify().is_err() {
                    continue;
                }
                if let Ok(parsed) = parse_product(&ev) {
                    let key = normalize_shop_coord(&parsed.coordinate);
                    newest_event_by_coord
                        .entry(key)
                        .and_modify(|prev| {
                            if is_newer_event(&ev, prev) {
                                *prev = ev.clone();
                            }
                        })
                        .or_insert(ev);
                }
            }
        }
        None if !prod_filters.is_empty() => {
            transport_issues.push(ProductAuthorityIssue::UnavailableAuthority {
                reason: "No connected relays available to verify live product listings.".to_string(),
            });
        }
        None => {}
    }

    // 4. Parse merchant & third-party Kind-30406 shipping options/policies
    let mut shipping_by_merchant: HashMap<String, HashMap<String, ShippingOption>> = HashMap::new();
    let mut all_live_shipping_by_coord: HashMap<String, ShippingOption> = HashMap::new();
    fn ingest_shipping_event(
        ev: &NostrEvent,
        del_idx: &ProductDeletionIndex,
        now_secs: u64,
        all_live_shipping_by_coord: &mut HashMap<String, ShippingOption>,
        shipping_by_merchant: &mut HashMap<String, HashMap<String, ShippingOption>>,
    ) {
        if nostrblue_protocol::event::is_event_expired_at(ev, now_secs) || ev.verify().is_err() {
            return;
        }
        if let Ok(opt) = parse_shipping(ev) {
            let coord_key = normalize_shop_coord(&opt.coordinate);
            let deleted = del_idx.is_deleted(&DeletionCandidate {
                event_id: opt.event_id.clone(),
                author_pubkey: opt.pubkey.clone(),
                coordinate: Some(coord_key),
                created_at: opt.created_at,
            }) || crate::stores::event_cache::is_event_deleted_peek(
                &ev.id,
                &ev.pubkey,
            );
            if deleted {
                evict_cached_shipping(&opt.naddr, &opt.coordinate);
                return;
            }
            let outcome = upsert_shipping_option_nip01(all_live_shipping_by_coord, opt.clone());
            if matches!(
                outcome,
                ShippingDedupOutcome::Inserted
                    | ShippingDedupOutcome::ReplacedNewer
                    | ShippingDedupOutcome::EqualTimestampConflict {
                        candidate_won: true
                    }
            ) {
                cache_shipping(opt.clone());
            }
            shipping_by_merchant
                .entry(opt.pubkey.to_ascii_lowercase())
                .or_default()
                .entry(opt.d_tag.clone())
                .and_modify(|prev| {
                    if is_newer_shipping(&opt, prev) {
                        *prev = opt.clone();
                    }
                })
                .or_insert(opt);
        }
    }
    if let Some(ref report) = ship_report_res {
        for ev in report.all_events_deduped() {
            ingest_shipping_event(
                &ev,
                &deletion_index,
                now_ts.as_secs(),
                &mut all_live_shipping_by_coord,
                &mut shipping_by_merchant,
            );
        }
    }

    // 4b. Parse live products & resolve `30405:` collection shipping inheritance (`P1-117`)
    //     plus any newly discovered `30406:` shipping coordinates from live revisions or collections!
    let mut parsed_live_products: HashMap<String, Product> = HashMap::new();
    for (coord_key, ev) in &newest_event_by_coord {
        if let Ok(prod) = parse_product(ev) {
            parsed_live_products.insert(coord_key.clone(), prod);
        }
    }

    let mut collection_coords_to_fetch: Vec<String> = Vec::new();
    let mut extra_30406_filters: Vec<Filter> = Vec::new();
    let mut extra_30406_authors: Vec<PublicKey> = Vec::new();
    let mut seen_extra_30406: HashSet<String> = all_live_shipping_by_coord.keys().cloned().collect();

    for prod in parsed_live_products
        .values()
        .chain(items.iter().map(|i| &i.product))
    {
        for col_ref in prod.shipping_collection_refs() {
            let norm = normalize_shop_coord(&col_ref.coordinate);
            if !collection_coords_to_fetch.contains(&norm) {
                collection_coords_to_fetch.push(norm);
            }
        }
        for direct_ref in prod.direct_shipping_option_refs() {
            if let Some((norm, ship_pk, d_tag)) = extract_30406_ref(&direct_ref.coordinate)
                && seen_extra_30406.insert(norm)
            {
                let pk_hex = ship_pk.to_hex().to_ascii_lowercase();
                if !shipping_author_hex.contains(&pk_hex) {
                    shipping_author_hex.insert(pk_hex);
                    extra_30406_authors.push(ship_pk);
                }
                extra_30406_filters.push(
                    Filter::new()
                        .kind(Kind::Custom(KIND_SHIPPING))
                        .author(ship_pk)
                        .identifier(d_tag)
                        .limit(10),
                );
            }
        }
    }

    let mut resolved_collection_shipping: HashMap<String, Vec<String>> = HashMap::new();
    if !collection_coords_to_fetch.is_empty()
        && let Ok(cols) = fetch_collections_by_coordinates(&collection_coords_to_fetch).await
    {
        for col in cols {
            let col_key = normalize_shop_coord(&col.coordinate);
            let mut inherited_coords: Vec<String> = Vec::new();
            for raw_opt in &col.shipping_options {
                if let Some((norm, ship_pk, d_tag)) = extract_30406_ref(raw_opt) {
                    if !inherited_coords.contains(&norm) {
                        inherited_coords.push(norm.clone());
                    }
                    if seen_extra_30406.insert(norm) {
                        let pk_hex = ship_pk.to_hex().to_ascii_lowercase();
                        if !shipping_author_hex.contains(&pk_hex) {
                            shipping_author_hex.insert(pk_hex);
                            extra_30406_authors.push(ship_pk);
                        }
                        extra_30406_filters.push(
                            Filter::new()
                                .kind(Kind::Custom(KIND_SHIPPING))
                                .author(ship_pk)
                                .identifier(d_tag)
                                .limit(10),
                        );
                    }
                }
            }
            resolved_collection_shipping.insert(col_key, inherited_coords);
        }
    }

    if !extra_30406_filters.is_empty() {
        let extra_del_idx = if !extra_30406_authors.is_empty() {
            feeds::fetch_commerce_deletions_for_authors(&client, &target_urls, &extra_30406_authors)
                .await
        } else {
            ProductDeletionIndex::new()
        };
        if let Ok(extra_ship_evs) = fetch_commerce_filters_live(
            &client,
            &target_urls,
            extra_30406_filters,
            Duration::from_secs(5),
        )
        .await
        {
            for ev in &extra_ship_evs {
                let deleted_extra = if let Ok(opt) = parse_shipping(ev) {
                    extra_del_idx.is_deleted(&DeletionCandidate {
                        event_id: opt.event_id,
                        author_pubkey: opt.pubkey,
                        coordinate: Some(normalize_shop_coord(&opt.coordinate)),
                        created_at: opt.created_at,
                    })
                } else {
                    false
                };
                if !deleted_extra {
                    ingest_shipping_event(
                        ev,
                        &deletion_index,
                        now_ts.as_secs(),
                        &mut all_live_shipping_by_coord,
                        &mut shipping_by_merchant,
                    );
                }
            }
        }
    }

    // 5. Build per-merchant authorities from live payout capabilities (`P1-144`) + live shipping
    let payout_caps_map: HashMap<String, feeds::MerchantPayoutCapabilities> =
        payout_caps_vec.into_iter().collect();

    let mut merchant_authorities: HashMap<String, MerchantCheckoutAuthority> = HashMap::new();
    for pk_hex in &merchant_hex_set {
        let caps = payout_caps_map.get(pk_hex).cloned().unwrap_or_default();
        let live_profile_name = crate::stores::profiles::get_profile(pk_hex)
            .and_then(|m| m.display_name.or(m.name))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut auth = MerchantCheckoutAuthority {
            merchant_pubkey: pk_hex.clone(),
            lud16: caps.lud16,
            lud06: caps.lud06,
            lightning_target: caps.lightning_target,
            live_profile_name,
            has_cashu_mint: caps.has_cashu_10019,
            has_bch_config: caps.has_bch,
            has_scruple_config: caps.has_scruple,
            ..Default::default()
        };

        if let Some(opts) = shipping_by_merchant.remove(pk_hex) {
            for opt in opts.into_values() {
                if opt.is_policy_table() {
                    if auth
                        .shipping_policy
                        .as_ref()
                        .is_none_or(|prev| is_newer_shipping(&opt, prev))
                    {
                        auth.shipping_policy = Some(opt.clone());
                    }
                    let coord = normalize_shop_coord(&opt.coordinate);
                    if !auth
                        .shipping_policies
                        .iter()
                        .any(|p| normalize_shop_coord(&p.coordinate) == coord)
                    {
                        auth.shipping_policies.push(opt);
                    }
                } else {
                    auth.flat_shipping_options.push(opt);
                }
            }
        }

        // Attach any verified direct or collection-inherited Kind-30406 flat options AND
        // weight-banded policies referenced by this merchant's live (or cart) products (`P1-117`, `P1-143`).
        for item in items
            .iter()
            .filter(|i| i.product.pubkey.eq_ignore_ascii_case(pk_hex))
        {
            let coord_key = normalize_shop_coord(&item.product.coordinate);
            let prod = parsed_live_products
                .get(&coord_key)
                .unwrap_or(&item.product);

            let mut referenced_30406: Vec<String> = prod
                .direct_shipping_option_refs()
                .into_iter()
                .map(|r| normalize_shop_coord(&r.coordinate))
                .collect();
            for col_ref in prod.shipping_collection_refs() {
                let col_key = normalize_shop_coord(&col_ref.coordinate);
                if let Some(inherited) = resolved_collection_shipping.get(&col_key) {
                    auth.collection_shipping_map
                        .insert(col_key, inherited.clone());
                    for c in inherited {
                        if !referenced_30406.contains(c) {
                            referenced_30406.push(c.clone());
                        }
                    }
                }
            }

            for norm in referenced_30406 {
                if let Some(opt) = all_live_shipping_by_coord.get(&norm) {
                    if opt.is_policy_table() {
                        if !auth
                            .shipping_policies
                            .iter()
                            .any(|existing| normalize_shop_coord(&existing.coordinate) == norm)
                        {
                            auth.shipping_policies.push(opt.clone());
                        }
                    } else if !auth
                        .flat_shipping_options
                        .iter()
                        .any(|existing| normalize_shop_coord(&existing.coordinate) == norm)
                    {
                        auth.flat_shipping_options.push(opt.clone());
                    }
                }
            }
        }
        merchant_authorities.insert(pk_hex.clone(), auth);
    }

    // 5b. Merge verified Kind-10050 inbox relay events & honor signed-empty revocations (`P1-144`).
    let mut inbox_events_by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    if let Ok(evs) = indexer_inbox_res {
        for ev in evs {
            if ev.kind == Kind::InboxRelays && ev.verify().is_ok() {
                inbox_events_by_id.insert(ev.id, ev);
            }
        }
    }
    if let Some(ref report) = relay_inbox_report {
        for ev in report.all_events_deduped() {
            if ev.kind == Kind::InboxRelays && ev.verify().is_ok() {
                inbox_events_by_id.insert(ev.id, ev);
            }
        }
    }
    if let Ok(evs) = db_inbox_res {
        for ev in evs {
            if ev.kind == Kind::InboxRelays && ev.verify().is_ok() {
                inbox_events_by_id.entry(ev.id).or_insert(ev);
            }
        }
    }
    let inbox_events: Vec<NostrEvent> = inbox_events_by_id.into_values().collect();

    let mut buyer_has_dm_inbox = false;
    if let Some(bpk) = buyer_pk {
        let bpk_hex = bpk.to_hex().to_ascii_lowercase();
        match resolve_inbox_relays_from_events(&inbox_events, &bpk_hex) {
            // Explicit signed Kind-10050 (including signed-empty revocation!) — never override with fallback!
            Some(relays) => {
                buyer_has_dm_inbox = !relays.is_empty();
            }
            None => {
                let urls = crate::stores::dms::inbox_relay_urls_for(bpk).await;
                buyer_has_dm_inbox = !urls.is_empty();
            }
        }
    }
    for (pk_hex, auth) in &mut merchant_authorities {
        match resolve_inbox_relays_from_events(&inbox_events, pk_hex) {
            // Explicit signed Kind-10050 (including signed-empty revocation!) — never override with fallback!
            Some(relays) => {
                auth.has_dm_inbox = !relays.is_empty();
                auth.dm_inbox_relays = relays;
            }
            None => {
                if let Ok(pk) = PublicKey::from_hex(pk_hex) {
                    let urls = crate::stores::dms::inbox_relay_urls_for(pk).await;
                    if !urls.is_empty() {
                        auth.has_dm_inbox = true;
                        auth.dm_inbox_relays = urls;
                    }
                }
            }
        }
    }

    // 6. Evaluate every cart item against live revisions, tombstones, expiration,
    //    Variable/Hidden/zero-stock/malformed-shipping, and stock.
    let mut issues: Vec<ProductAuthorityIssue> = transport_issues;
    let mut refreshed_products: HashMap<String, Product> = HashMap::new();

    if buyer_pk.is_some() && !buyer_has_dm_inbox {
        issues.push(ProductAuthorityIssue::MissingBuyerInbox);
    }
    for (pk_hex, auth) in &merchant_authorities {
        if !auth.has_dm_inbox {
            issues.push(ProductAuthorityIssue::MissingMerchantInbox {
                merchant_pubkey: pk_hex.clone(),
            });
        }
    }

    for item in items {
        let coord_key = normalize_shop_coord(&item.product.coordinate);
        let live_ev = newest_event_by_coord.get(&coord_key);

        let cached_deleted = deletion_index.is_deleted(&DeletionCandidate {
            event_id: item.product.event_id.clone(),
            author_pubkey: item.product.pubkey.clone(),
            coordinate: Some(coord_key.clone()),
            created_at: item.product.created_at,
        }) || crate::stores::shop_store::feeds::is_product_deleted_in_cache(&item.product);
        if cached_deleted && live_ev.is_none() {
            issues.push(ProductAuthorityIssue::Deleted {
                title: item.product.title.clone(),
                coordinate: item.product.coordinate.clone(),
            });
            continue;
        }

        let Some(ev) = live_ev else {
            issues.push(ProductAuthorityIssue::UnverifiedListing {
                title: item.product.title.clone(),
                coordinate: item.product.coordinate.clone(),
                reason: "live listing event not found on connected relays".to_string(),
            });
            continue;
        };

        let is_expired = nostrblue_protocol::event::is_event_expired_at(ev, now_ts.as_secs());
        let live_product = match parsed_live_products.get(&coord_key).cloned() {
            Some(p) => {
                cache_product(p.clone());
                p
            }
            None => match parse_product(ev) {
                Ok(p) => {
                    cache_product(p.clone());
                    p
                }
                Err(e) => {
                    issues.push(ProductAuthorityIssue::UnverifiedListing {
                        title: item.product.title.clone(),
                        coordinate: item.product.coordinate.clone(),
                        reason: format!("live listing failed validation: {e}"),
                    });
                    continue;
                }
            },
        };

        let is_deleted = deletion_index.is_deleted(&DeletionCandidate {
            event_id: live_product.event_id.clone(),
            author_pubkey: live_product.pubkey.clone(),
            coordinate: Some(coord_key.clone()),
            created_at: live_product.created_at,
        }) || crate::stores::shop_store::feeds::is_product_deleted_in_cache(&live_product);

        let item_issues =
            evaluate_live_product_for_cart_item(item, &live_product, is_deleted, is_expired);
        issues.extend(item_issues);

        if !is_deleted && !is_expired {
            refreshed_products.insert(coord_key, live_product);
        }
    }

    // 7. Event Market pre-flight validation & v2 signed evidence collection (`P1-161`, `P1-163`, `P1-165`)
    let mut event_items_by_merchant: HashMap<String, Vec<&CartItem>> = HashMap::new();
    for item in items {
        if item.event_market_coord.is_some() || item.event_occurrence_coord.is_some() {
            event_items_by_merchant
                .entry(item.product.pubkey.trim().to_ascii_lowercase())
                .or_default()
                .push(item);
        }
    }

    let mut bundle_cache: HashMap<String, Option<EventMarketBundle>> = HashMap::new();
    for (pk_hex, ev_items) in event_items_by_merchant {
        let mut distinct_markets: HashSet<String> = HashSet::new();
        let mut distinct_occs: HashSet<String> = HashSet::new();
        let mut incomplete_ctx = false;
        for item in &ev_items {
            match (
                item.event_market_coord.as_deref().map(normalize_shop_coord),
                item.event_occurrence_coord.as_deref().map(normalize_shop_coord),
            ) {
                (Some(m), Some(o)) if !m.is_empty() && !o.is_empty() => {
                    distinct_markets.insert(m);
                    distinct_occs.insert(o);
                }
                _ => {
                    incomplete_ctx = true;
                }
            }
        }
        if incomplete_ctx {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: "Event Market cart item is missing its market or occurrence coordinate."
                    .to_string(),
            });
            continue;
        }
        if distinct_markets.len() != 1 || distinct_occs.len() != 1 {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: "Cannot combine items from multiple Event Markets or occurrences in a single merchant order.".to_string(),
            });
            continue;
        }
        let market_coord = distinct_markets.into_iter().next().unwrap_or_default();
        let occ_coord = distinct_occs.into_iter().next().unwrap_or_default();

        if !bundle_cache.contains_key(&market_coord) {
            let fetched = fetch_event_market_bundle(&market_coord).await.ok().flatten();
            bundle_cache.insert(market_coord.clone(), fetched);
        }
        let Some(bundle) = bundle_cache.get(&market_coord).and_then(|o| o.as_ref()) else {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: "Event Market roster could not be verified live on relays.".to_string(),
            });
            continue;
        };

        let market_title = bundle.display_title();
        let mut market_blocked = false;

        if bundle.roster.status != EventMarketStatus::Open {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "Event Market \"{market_title}\" is currently closed and not accepting orders."
                ),
            });
            market_blocked = true;
        }

        if bundle.roster.created_at > now {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "Event Market \"{market_title}\" roster timestamp is in the future and cannot be verified yet."
                ),
            });
            market_blocked = true;
        }

        if bundle.roster.organizer_fee_malformed {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "Event Market \"{market_title}\" has malformed organizer fee metadata and cannot proceed."
                ),
            });
            market_blocked = true;
        } else if let Some(ref fee) = bundle.roster.organizer_fee {
            if let Err(e) = fee.validate() {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Event Market \"{market_title}\" organizer fee terms are invalid: {e}"
                    ),
                });
                market_blocked = true;
            } else if fee.is_active() && fee.is_expired_at(now) {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Event Market \"{market_title}\" organizer fee terms have expired; the organizer must renew fee terms before checkout."
                    ),
                });
                market_blocked = true;
            } else if fee.is_active()
                && fee
                    .lightning_address
                    .as_deref()
                    .is_none_or(|a| !is_valid_fee_lightning_address(a))
            {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Event Market \"{market_title}\" requires an organizer fee but has no valid organizer Lightning address."
                    ),
                });
                market_blocked = true;
            }
        }

        let occ_opt = bundle
            .occurrences
            .iter()
            .find(|o| normalize_shop_coord(&o.coordinate) == occ_coord);
        let Some(occ) = occ_opt else {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "Selected Event Market occurrence is no longer listed on \"{market_title}\"."
                ),
            });
            continue;
        };
        if occ.end_secs <= now {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "The selected occurrence of \"{market_title}\" has already ended."
                ),
            });
            market_blocked = true;
        }

        // Verify organizer-signed `kind 3841` merchant authorization state
        let auth_tip_id = match bundle.auth_states.get(&pk_hex) {
            Some(EventAuthReductionState::Active { tip_id, .. }) => Some(tip_id.clone()),
            Some(EventAuthReductionState::Revoked { .. }) => {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Merchant authorization for \"{market_title}\" has been revoked by the organizer."
                    ),
                });
                market_blocked = true;
                None
            }
            Some(EventAuthReductionState::Conflicting { .. }) => {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Merchant authorization DAG for \"{market_title}\" has conflicting tips."
                    ),
                });
                market_blocked = true;
                None
            }
            _ => {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "Merchant is not currently authorized by the organizer of \"{market_title}\"."
                    ),
                });
                market_blocked = true;
                None
            }
        };

        // Check handoff mode → OrganizerHandoff requires organizer Kind-10050 DM inbox (`P1-161`)
        let handoff_mode = bundle
            .roster
            .merchants
            .iter()
            .find(|m| m.pubkey.eq_ignore_ascii_case(&pk_hex))
            .map(|m| m.handoff_mode)
            .unwrap_or_default();
        if handoff_mode == EventPickupHandoffMode::OrganizerHandoff && !bundle.organizer_has_dm_inbox
        {
            issues.push(ProductAuthorityIssue::EventMarketBlocked {
                reason: format!(
                    "Organizer of \"{market_title}\" has no NIP-17 DM inbox (kind 10050), which is required for organizer handoff."
                ),
            });
            market_blocked = true;
        }

        // Verify Kind-30410 assignments, fulfillment mode, suitability, and tracked event stock.
        // Collect COMPLETE required v2 signed evidence:
        // - 30409 roster, 31922/31923 occurrence, optional 31924 calendar series
        // - ALL 3841 DAG ancestry transitions (`seq=0..tip`) + scoped organizer `kind 5` deletions
        // - Every 30410 assignment + every ordered 30402 product (and variation parent 30402).
        let mut assignment_refs: Vec<EventOrderAssignmentRef> = Vec::new();
        let mut required_evidence_ids: Vec<String> = vec![
            bundle.roster.event_id.clone(),
            occ.event.event_id.clone(),
        ];
        if let Some(ref cal) = bundle.calendar_series {
            required_evidence_ids.push(cal.event_id.clone());
        }
        let mut pre_verified_evidence: Vec<NostrEvent> = Vec::new();
        if let Some(ref tip_id) = auth_tip_id {
            let auth_ancestry_ids = bundle.auth_dag_ancestry_ids(&pk_hex, tip_id);
            for aid in &auth_ancestry_ids {
                required_evidence_ids.push(aid.clone());
            }
            for del_ev in bundle.scoped_auth_deletion_events(&pk_hex, &auth_ancestry_ids) {
                required_evidence_ids.push(del_ev.id.to_hex().to_ascii_lowercase());
                pre_verified_evidence.push(del_ev);
            }
        }

        let mut resolved_fulfillment_mode = "pickup".to_string();
        for item in &ev_items {
            let prod_coord = normalize_shop_coord(&item.product.coordinate);
            let live_prod = refreshed_products
                .get(&prod_coord)
                .unwrap_or(&item.product);

            let requested_method = if live_prod.format.is_digital() {
                EventFulfillmentMethod::Digital
            } else if let Some(m) = item
                .fulfillment_mode
                .as_deref()
                .and_then(EventFulfillmentMethod::from_str_lossy)
            {
                m
            } else {
                EventFulfillmentMethod::Pickup
            };
            resolved_fulfillment_mode = requested_method.as_str().to_string();

            let matching_asg = bundle.assignments.iter().find(|a| {
                a.merchant_pubkey.eq_ignore_ascii_case(&pk_hex)
                    && normalize_shop_coord(&a.market_coordinate) == market_coord
                    && normalize_shop_coord(&a.occurrence_coordinate) == occ_coord
                    && normalize_shop_coord(&a.product_coordinate) == prod_coord
            });
            let Some(asg) = matching_asg else {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "\"{}\" is not assigned to this occurrence of \"{market_title}\".",
                        live_prod.title
                    ),
                });
                market_blocked = true;
                continue;
            };
            if asg.state != EventAssignmentState::Active {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "\"{}\" was removed from this occurrence of \"{market_title}\".",
                        live_prod.title
                    ),
                });
                market_blocked = true;
                continue;
            }
            if !asg.fulfillment_methods.contains(&requested_method) {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!(
                        "\"{}\" does not allow '{}' fulfillment at \"{market_title}\".",
                        live_prod.title,
                        requested_method.as_str()
                    ),
                });
                market_blocked = true;
                continue;
            }

            let parent_is_variable = if live_prod.product_type == ProductType::Variation {
                live_prod
                    .parent_product
                    .as_deref()
                    .map(normalize_shop_coord)
                    .and_then(|parent_key| {
                        parsed_live_products
                            .get(&parent_key)
                            .cloned()
                            .or_else(|| get_cached_product(&parent_key))
                    })
                    .is_some_and(|parent| {
                        parent.product_type == ProductType::Variable
                            && parent.pubkey.eq_ignore_ascii_case(&live_prod.pubkey)
                    })
            } else {
                false
            };

            if let Err(reason) = is_assignment_product_suitable_for_handoff(
                live_prod.product_type.as_str(),
                live_prod.format.is_digital(),
                live_prod.listing_status(),
                live_prod.price_evidence_malformed,
                live_prod.stock,
                parent_is_variable,
                asg.inventory,
                &asg.fulfillment_methods,
                asg.stock_pool.as_ref(),
                Some(handoff_mode),
            ) {
                issues.push(ProductAuthorityIssue::EventMarketBlocked {
                    reason: format!("\"{}\" is not eligible at \"{market_title}\": {reason}", live_prod.title),
                });
                market_blocked = true;
                continue;
            }

            if let EventAssignmentInventory::Tracked(avail) = asg.inventory {
                if avail == 0 {
                    issues.push(ProductAuthorityIssue::EventMarketBlocked {
                        reason: format!(
                            "\"{}\" is sold out for this occurrence of \"{market_title}\".",
                            live_prod.title
                        ),
                    });
                    market_blocked = true;
                    continue;
                }
                if item.quantity > avail {
                    issues.push(ProductAuthorityIssue::InsufficientStock {
                        title: live_prod.title.clone(),
                        coordinate: live_prod.coordinate.clone(),
                        requested: item.quantity,
                        available: avail,
                    });
                    market_blocked = true;
                    continue;
                }
            }
            if let Some(ref pool) = asg.stock_pool
                && pool.state.eq_ignore_ascii_case("active")
            {
                let remaining_pool = pool.quantity.saturating_sub(pool.imported_quantity);
                if item.quantity > remaining_pool {
                    issues.push(ProductAuthorityIssue::InsufficientStock {
                        title: live_prod.title.clone(),
                        coordinate: live_prod.coordinate.clone(),
                        requested: item.quantity,
                        available: remaining_pool,
                    });
                    market_blocked = true;
                    continue;
                }
            }

            required_evidence_ids.push(asg.event_id.clone());
            // Embed signed 30402 product snapshot (and variation parent 30402 when applicable).
            if let Some(prod_ev) = newest_event_by_coord.get(&prod_coord) {
                required_evidence_ids.push(prod_ev.id.to_hex().to_ascii_lowercase());
                pre_verified_evidence.push(prod_ev.clone());
            } else {
                required_evidence_ids.push(live_prod.event_id.clone());
            }
            if live_prod.product_type == ProductType::Variation
                && let Some(parent_raw) = live_prod.parent_product.as_deref()
            {
                let parent_key = normalize_shop_coord(parent_raw);
                if let Some(parent_ev) = newest_event_by_coord.get(&parent_key) {
                    required_evidence_ids.push(parent_ev.id.to_hex().to_ascii_lowercase());
                    pre_verified_evidence.push(parent_ev.clone());
                } else if let Some(parent_prod) = parsed_live_products
                    .get(&parent_key)
                    .cloned()
                    .or_else(|| get_cached_product(&parent_key))
                {
                    required_evidence_ids.push(parent_prod.event_id.clone());
                } else {
                    issues.push(ProductAuthorityIssue::EventMarketBlocked {
                        reason: format!(
                            "Variation parent listing for \"{}\" could not be verified for Event Market evidence.",
                            live_prod.title
                        ),
                    });
                    market_blocked = true;
                    continue;
                }
            }
            assignment_refs.push(EventOrderAssignmentRef {
                product_coordinate: prod_coord,
                assignment_coordinate: normalize_shop_coord(&asg.coordinate),
                assignment_event_id: asg.event_id.clone(),
            });
        }

        let order_tags = if !market_blocked && !assignment_refs.is_empty() {
            let pre_ids: HashSet<String> = pre_verified_evidence
                .iter()
                .map(|e| e.id.to_hex().to_ascii_lowercase())
                .collect();
            let ids_to_fetch: Vec<String> = required_evidence_ids
                .iter()
                .map(|id| id.trim().to_ascii_lowercase())
                .filter(|id| !id.is_empty() && !pre_ids.contains(id))
                .collect();
            let mut combined_evidence = pre_verified_evidence;
            if !ids_to_fetch.is_empty() {
                combined_evidence.extend(
                    fetch_verified_evidence_events(&client, &target_urls, &ids_to_fetch).await,
                );
            }
            match verify_complete_evidence_bundle(&required_evidence_ids, &combined_evidence) {
                Ok(evidence_events) => {
                    let (schedule_coordinate, schedule_event_id) =
                        if let Some(ref cal) = bundle.calendar_series {
                            (Some(cal.coordinate.clone()), Some(cal.event_id.clone()))
                        } else {
                            (None, None)
                        };
                    Some(EventOrderTagsInput {
                        market_coordinate: bundle.roster.coordinate.clone(),
                        market_event_id: bundle.roster.event_id.clone(),
                        occurrence_coordinate: occ.coordinate.clone(),
                        occurrence_event_id: occ.event.event_id.clone(),
                        schedule_coordinate,
                        schedule_event_id,
                        auth_grant_event_id: auth_tip_id,
                        assignments: assignment_refs,
                        fulfillment_mode: resolved_fulfillment_mode,
                        claim_ref: None,
                        evidence_events,
                    })
                }
                Err(missing_ids) => {
                    issues.push(ProductAuthorityIssue::EventMarketBlocked {
                        reason: format!(
                            "Could not fetch complete signed Event Market evidence ({} required event(s) missing); checkout blocked fail-closed.",
                            missing_ids.len()
                        ),
                    });
                    None
                }
            }
        } else {
            None
        };

        if let Some(auth) = merchant_authorities.get_mut(&pk_hex) {
            auth.event_market = Some(MerchantEventMarketAuthority {
                market_coordinate: bundle.roster.coordinate.clone(),
                market_title,
                organizer_pubkey: bundle.roster.organizer_pubkey.clone(),
                occurrence_coordinate: occ.coordinate.clone(),
                roster_created_at: bundle.roster.created_at,
                organizer_fee: bundle.roster.organizer_fee.clone(),
                organizer_fee_malformed: bundle.roster.organizer_fee_malformed,
                order_tags,
            });
        }
    }

    ephemeral_guard.cleanup().await;

    let ok = !issues.iter().any(ProductAuthorityIssue::is_blocking);
    Ok(CheckoutPreflightReport {
        ok,
        refreshed_products,
        merchant_authorities,
        buyer_has_dm_inbox,
        issues,
        verified_at: now,
    })
}

/// Verify that every required Event Market evidence event ID is present in
/// `candidate_events` with a valid cryptographic signature. Fails closed with the
/// sorted list of missing/unverified IDs on any partial fetch.
pub(crate) fn verify_complete_evidence_bundle(
    required_ids: &[String],
    candidate_events: &[NostrEvent],
) -> std::result::Result<Vec<NostrEvent>, Vec<String>> {
    let mut verified_by_id: HashMap<String, NostrEvent> = HashMap::new();
    for ev in candidate_events {
        if ev.verify().is_ok() {
            verified_by_id
                .entry(ev.id.to_hex().to_ascii_lowercase())
                .or_insert_with(|| ev.clone());
        }
    }
    let mut ordered: Vec<NostrEvent> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut seen_req: HashSet<String> = HashSet::new();
    for raw_id in required_ids {
        let norm = raw_id.trim().to_ascii_lowercase();
        if norm.is_empty() || !seen_req.insert(norm.clone()) {
            continue;
        }
        if let Some(ev) = verified_by_id.get(&norm) {
            ordered.push(ev.clone());
        } else {
            missing.push(norm);
        }
    }
    if !missing.is_empty() {
        missing.sort();
        return Err(missing);
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::{ProductFormat, ProductPrice, ProductVisibility};
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use nostrblue_protocol::nip99_commerce::ProductShippingOptionRef;

    fn sample_cart_item(product: Product, quantity: u32) -> CartItem {
        CartItem {
            product,
            quantity,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }
    }

    fn base_product(pubkey: &str, d_tag: &str) -> Product {
        let coord = format!("30402:{pubkey}:{d_tag}");
        Product {
            event_id: format!("ev-{d_tag}"),
            pubkey: pubkey.to_string(),
            d_tag: d_tag.to_string(),
            naddr: coord.clone(),
            coordinate: coord,
            title: format!("Item {d_tag}"),
            price: ProductPrice {
                amount: 10_000.0,
                currency: "sats".to_string(),
                frequency: None,
            },
            stock: Some(5),
            visibility: ProductVisibility::OnSale,
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            ..Default::default()
        }
    }

    #[test]
    fn signed_empty_kind_10050_revokes_older_inbox_relays() {
        let keys = Keys::generate();
        let author_hex = keys.public_key().to_hex();

        let older = EventBuilder::new(Kind::InboxRelays, "")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .tag(Tag::parse(["relay", "wss://relay.example.com"]).unwrap())
            .finalize(&keys)
            .unwrap();
        let newer_revocation = EventBuilder::new(Kind::InboxRelays, "")
            .custom_created_at(Timestamp::from(1_700_000_100))
            .finalize(&keys)
            .unwrap();

        let resolved = resolve_inbox_relays_from_events(&[older, newer_revocation], &author_hex);
        assert_eq!(
            resolved,
            Some(Vec::new()),
            "Signed-empty Kind-10050 must be honored as explicit revocation, not ignored"
        );
    }

    #[test]
    fn missing_kind_10050_returns_none_while_valid_returns_relays() {
        let keys = Keys::generate();
        let author_hex = keys.public_key().to_hex();
        assert_eq!(resolve_inbox_relays_from_events(&[], &author_hex), None);

        let valid = EventBuilder::new(Kind::InboxRelays, "")
            .custom_created_at(Timestamp::from(1_700_000_200))
            .tag(Tag::parse(["relay", "wss://inbox.example.com"]).unwrap())
            .finalize(&keys)
            .unwrap();
        let resolved = resolve_inbox_relays_from_events(&[valid], &author_hex).unwrap();
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].starts_with("wss://inbox.example.com"));
    }

    #[test]
    fn live_product_evaluation_blocks_variable_hidden_zero_stock_and_malformed_shipping() {
        let pk = "a".repeat(64);
        let base = base_product(&pk, "item1");
        let item = sample_cart_item(base.clone(), 2);

        // Variable parent blocked (`P1-147`)
        let mut var_parent = base.clone();
        var_parent.product_type = ProductType::Variable;
        let issues = evaluate_live_product_for_cart_item(&item, &var_parent, false, false);
        assert!(issues
            .iter()
            .any(|i| matches!(i, ProductAuthorityIssue::VariableParentNotPurchasable { .. })));

        // Hidden listing blocked (`P1-147`)
        let mut hidden = base.clone();
        hidden.visibility = ProductVisibility::Hidden;
        let issues = evaluate_live_product_for_cart_item(&item, &hidden, false, false);
        assert!(issues.iter().any(|i| matches!(
            i,
            ProductAuthorityIssue::UnavailableStatus {
                status: ListingStatus::Unlisted,
                ..
            }
        )));

        // Zero stock blocked (`P1-149`)
        let mut zero_stock = base.clone();
        zero_stock.stock = Some(0);
        let issues = evaluate_live_product_for_cart_item(&item, &zero_stock, false, false);
        assert!(issues.iter().any(|i| matches!(
            i,
            ProductAuthorityIssue::UnavailableStatus {
                status: ListingStatus::OutOfStock,
                ..
            }
        )));

        // Malformed shipping metadata blocked (`P1-146`)
        let mut bad_ship = base.clone();
        bad_ship.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: format!("30406:{pk}:std"),
            d_tag: Some("std".into()),
            extra_cost: None,
            extra_cost_malformed: true,
        });
        let issues = evaluate_live_product_for_cart_item(&item, &bad_ship, false, false);
        assert!(issues
            .iter()
            .any(|i| matches!(i, ProductAuthorityIssue::ShippingMetadataMalformed { .. })));

        // Insufficient stock (available > 0) returns actionable coordinate + available count (`P1-24`)
        let mut low_stock = base.clone();
        low_stock.stock = Some(1);
        let issues = evaluate_live_product_for_cart_item(&item, &low_stock, false, false);
        assert!(issues.iter().any(|i| matches!(
            i,
            ProductAuthorityIssue::InsufficientStock {
                requested: 2,
                available: 1,
                ..
            }
        )));

        // Price changed returns actionable coordinate (`P1-24`)
        let mut repriced = base;
        repriced.price.amount = 12_500.0;
        let issues = evaluate_live_product_for_cart_item(&item, &repriced, false, false);
        assert!(issues
            .iter()
            .any(|i| matches!(i, ProductAuthorityIssue::PriceChanged { .. })));
    }

    #[test]
    fn deduplicate_shipping_options_nip01_detects_equal_timestamp_conflict_and_picks_lowest_id() {
        let pk = "a".repeat(64);
        let coord = format!("30406:{pk}:std");
        let mk = |event_id: &str, created_at: u64, base_price: f64| ShippingOption {
            d_tag: "std".into(),
            event_id: event_id.into(),
            pubkey: pk.clone(),
            naddr: String::new(),
            coordinate: coord.clone(),
            created_at,
            title: "Standard".into(),
            base_price,
            currency: "USD".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            ..Default::default()
        };

        // Higher event_id arrives first, lower event_id arrives second at identical created_at.
        let high = mk("ffff", 1_700_000_100, 25.0);
        let low = mk("0001", 1_700_000_100, 10.0);
        let (deduped, conflicts) = deduplicate_shipping_options_nip01([high.clone(), low.clone()]);
        assert_eq!(conflicts, vec![coord.clone()]);
        assert_eq!(deduped.get(&coord).unwrap().event_id, "0001");
        assert_eq!(deduped.get(&coord).unwrap().base_price, 10.0);

        // Reverse arrival order must yield the exact same deterministic winner.
        let (deduped_rev, conflicts_rev) = deduplicate_shipping_options_nip01([low, high]);
        assert_eq!(conflicts_rev, vec![coord.clone()]);
        assert_eq!(deduped_rev.get(&coord).unwrap().event_id, "0001");

        // Strictly newer created_at beats a lower event_id without flagging a conflict.
        let older_low = mk("0001", 1_700_000_100, 10.0);
        let newer_high = mk("ffff", 1_700_000_200, 15.0);
        let (deduped_new, conflicts_new) =
            deduplicate_shipping_options_nip01([older_low, newer_high]);
        assert!(conflicts_new.is_empty());
        assert_eq!(deduped_new.get(&coord).unwrap().event_id, "ffff");
        assert_eq!(deduped_new.get(&coord).unwrap().base_price, 15.0);
    }

    #[test]
    fn verify_complete_evidence_bundle_fails_closed_on_partial_or_forged_evidence() {
        let keys = Keys::generate();
        let ev1 = EventBuilder::new(Kind::Custom(30402), "prod")
            .tags([Tag::identifier("p1")])
            .finalize(&keys)
            .unwrap();
        let ev2 = EventBuilder::new(Kind::Custom(3841), "")
            .tags([Tag::custom("seq", ["0"])])
            .finalize(&keys)
            .unwrap();
        let id1 = ev1.id.to_hex();
        let id2 = ev2.id.to_hex();

        // Complete verified bundle succeeds
        let ok = verify_complete_evidence_bundle(
            &[id1.clone(), id2.clone(), id1.clone()],
            &[ev1.clone(), ev2.clone()],
        )
        .expect("complete bundle succeeds");
        assert_eq!(ok.len(), 2);

        // Partial fetch missing ev2 fails closed with missing ID
        let missing = verify_complete_evidence_bundle(&[id1.clone(), id2.clone()], &[ev1.clone()])
            .expect_err("partial evidence must fail closed");
        assert_eq!(missing, vec![id2.clone()]);

        // Tampered signature event fails closed
        let mut bad_val = serde_json::to_value(&ev2).unwrap();
        bad_val["content"] = serde_json::Value::String("tampered".into());
        let bad_ev2: NostrEvent = serde_json::from_value(bad_val).unwrap();
        let forged = verify_complete_evidence_bundle(&[id1, id2.clone()], &[ev1, bad_ev2])
            .expect_err("forged evidence must fail closed");
        assert_eq!(forged, vec![id2]);
    }
}
