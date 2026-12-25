//! Open Markets / NIP-99 Commerce Protocol Extensions (Pure Rust).
//!
//! Pure parsing, formatting, grouping, verification, and event-tag builders for:
//! - Exact currency-aware price formatting (sats, BTC up to 8 decimals, zero-decimal & 2-decimal fiat)
//! - Round-robin merchant diversity interleaving
//! - Product family & variation axis resolution
//! - Collection mutual-acknowledgment verification (kind 30405 ↔ 30402)
//! - Geohash proximity matching with 8-neighbor cell coverage
//! - Event Markets (kind 30409 roster, kind 3841 authorization, kind 30410 occurrence assignment)
//! - NIP-17 commerce order / payment receipt wire helpers (kinds 16 & 17)

use crate::event::{build_naddr, first_tag_value, tag_value, tag_values};
use crate::validation::is_valid_http_url;
use nostr::event::{Event, Tag, UnsignedEvent};
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Event Market Roster (addressable, organizer-authored).
pub const KIND_EVENT_MARKET: u16 = 30409;
/// Event Market Merchant Authorization (regular/addressable merchant participation proof).
pub const KIND_EVENT_MARKET_AUTH: u16 = 3841;
/// Event Market Occurrence Product Assignment (addressable, deterministic d-tag).
pub const KIND_EVENT_MARKET_ASSIGNMENT: u16 = 30410;

/// NIP-17 Commerce Order Message rumor kind.
pub const KIND_COMMERCE_ORDER_MESSAGE: u16 = 16;
/// NIP-17 Commerce Payment Receipt rumor kind.
pub const KIND_COMMERCE_PAYMENT_RECEIPT: u16 = 17;

// ============================================================================
// Exact Currency & Price Formatting
// ============================================================================

/// Format an unsigned integer with comma thousands separators (e.g. `45000` -> `"45,000"`).
pub fn format_int_commas(value: u64) -> String {
    let s = value.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Format an integer satoshi amount with comma separators and `"sats"` suffix.
pub fn format_sats_exact(sats: u64) -> String {
    if sats == 1 {
        "1 sat".to_string()
    } else {
        format!("{} sats", format_int_commas(sats))
    }
}

/// Optional unambiguous currency symbol prefix for compact price presentation.
pub fn currency_symbol(currency: &str) -> Option<&'static str> {
    match currency.trim().to_ascii_uppercase().as_str() {
        "USD" => Some("$"),
        "EUR" => Some("€"),
        "GBP" => Some("£"),
        "JPY" => Some("¥"),
        "BRL" => Some("R$"),
        "CAD" => Some("CA$"),
        "AUD" => Some("A$"),
        "CHF" => Some("CHF "),
        "MXN" => Some("MX$"),
        "KRW" => Some("₩"),
        "INR" => Some("₹"),
        "TRY" => Some("₺"),
        "XSL" => Some("℈"),
        _ => None,
    }
}

/// Zero-decimal fiat currencies (ISO 4217 minor unit = 0).
fn is_zero_decimal_currency(code: &str) -> bool {
    matches!(
        code,
        "JPY" | "KRW" | "VND" | "CLP" | "IDR" | "HUF" | "ISK" | "PYG" | "UGX" | "RWF"
    )
}

/// Format a listing price accurately in its native currency without rounding
/// sub-cent BTC values to `"0.00 BTC"`.
///
/// Examples:
/// - `(45000.0, "sats")` -> `"45,000 sats"`
/// - `(0.001, "BTC")` -> `"0.001 BTC"`
/// - `(29.0, "USD")` -> `"$29.00 USD"`
/// - `(15.5, "EUR")` -> `"€15.50 EUR"`
/// - `(1500.0, "JPY")` -> `"¥1,500 JPY"`
pub fn format_market_price(amount: f64, currency: &str) -> String {
    if !amount.is_finite() || amount < 0.0 {
        return format!("0 {}", currency.trim().to_ascii_uppercase());
    }
    let code = currency.trim().to_ascii_uppercase();
    if code == "SATS" || code == "SAT" {
        return format_sats_exact(amount.round() as u64);
    }
    if code == "BTC" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} BTC");
    }
    if code == "BCH-SAT" || code == "BCH_SAT" {
        let bch_sats = amount.round() as u64;
        return if bch_sats == 1 {
            "1 BCH sat".to_string()
        } else {
            format!("{} BCH sats", format_int_commas(bch_sats))
        };
    }
    if code == "BCH" {
        let bch_sats = (amount * 100_000_000.0).round() as u64;
        return format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats));
    }
    if code == "GRAINS" || code == "GRAIN" {
        let grains = amount.round() as u64;
        return if grains == 1 {
            "1 grain".to_string()
        } else {
            format!("{} grains", format_int_commas(grains))
        };
    }
    if code == "XSL" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("℈{trimmed} XSL");
    }
    if is_zero_decimal_currency(&code) {
        let whole = format_int_commas(amount.round() as u64);
        return match currency_symbol(&code) {
            Some(sym) => format!("{sym}{whole} {code}"),
            None => format!("{whole} {code}"),
        };
    }

    let cents = (amount * 100.0).round() as u64;
    let whole = format_int_commas(cents / 100);
    let frac = cents % 100;
    let number = format!("{whole}.{frac:02}");
    match currency_symbol(&code) {
        Some(sym) => format!("{sym}{number} {code}"),
        None => format!("{number} {code}"),
    }
}

/// Compact price label for dense cards (e.g. `"$29.00"`, `"45,000 sats"`, `"0.001 BTC"`).
pub fn format_market_price_compact(amount: f64, currency: &str) -> String {
    if !amount.is_finite() || amount < 0.0 {
        return "0".to_string();
    }
    let code = currency.trim().to_ascii_uppercase();
    if code == "SATS" || code == "SAT" {
        return format_sats_exact(amount.round() as u64);
    }
    if code == "BTC" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("{trimmed} BTC");
    }
    if code == "BCH-SAT" || code == "BCH_SAT" {
        let bch_sats = amount.round() as u64;
        return if bch_sats >= crate::bch_tips::BCH_SATS_PER_BCH / 1000 {
            format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats))
        } else if bch_sats == 1 {
            "1 BCH sat".to_string()
        } else {
            format!("{} BCH sats", format_int_commas(bch_sats))
        };
    }
    if code == "BCH" {
        let bch_sats = (amount * 100_000_000.0).round() as u64;
        return format!("{} BCH", crate::bch_tips::format_bch_number(bch_sats));
    }
    if code == "GRAINS" || code == "GRAIN" {
        let grains = amount.round() as u64;
        return if grains == 1 {
            "1 grain".to_string()
        } else {
            format!("{} grains", format_int_commas(grains))
        };
    }
    if code == "XSL" {
        let formatted = format!("{amount:.8}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        return format!("℈{trimmed}");
    }
    if is_zero_decimal_currency(&code) {
        let whole = format_int_commas(amount.round() as u64);
        return match currency_symbol(&code) {
            Some(sym) => format!("{sym}{whole}"),
            None => format!("{whole} {code}"),
        };
    }
    let cents = (amount * 100.0).round() as u64;
    let whole = format_int_commas(cents / 100);
    let frac = cents % 100;
    let number = format!("{whole}.{frac:02}");
    match currency_symbol(&code) {
        Some(sym) => format!("{sym}{number}"),
        None => format!("{number} {code}"),
    }
}

// ============================================================================
// Round-Robin Merchant Diversity Ordering
// ============================================================================

/// Interleave items across merchants in round-robin passes so no single prolific
/// seller floods the top of a discovery grid, while preserving each merchant's
/// internal priority order.
pub fn interleave_by_merchant<T, F>(items: Vec<T>, max_per_round: usize, merchant_key: F) -> Vec<T>
where
    F: Fn(&T) -> String,
{
    let per_round = max_per_round.max(1);
    let mut merchant_order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, VecDeque<T>> = HashMap::new();

    for item in items {
        let key = merchant_key(&item);
        if !buckets.contains_key(&key) {
            merchant_order.push(key.clone());
        }
        buckets.entry(key).or_default().push_back(item);
    }

    let mut out = Vec::new();
    let mut remaining = true;
    while remaining {
        remaining = false;
        for merchant in &merchant_order {
            if let Some(queue) = buckets.get_mut(merchant) {
                for _ in 0..per_round {
                    if let Some(item) = queue.pop_front() {
                        out.push(item);
                    } else {
                        break;
                    }
                }
                if !queue.is_empty() {
                    remaining = true;
                }
            }
        }
    }
    out
}

// ============================================================================
// Product Families & Variation Axes
// ============================================================================

/// Spec keys commonly used to denote product variations across NIP-99 clients.
const VARIATION_AXIS_KEYS: &[&str] = &[
    "size",
    "color",
    "colour",
    "material",
    "edition",
    "style",
    "flavor",
    "flavour",
    "capacity",
    "storage",
    "finish",
    "variant",
    "option",
    "pack",
    "model",
];

/// Extract the family key for a product if it participates in a multi-variation family.
///
/// Resolution order:
/// 1. Explicit `parent_product` coordinate (`a` tag referencing `30402:<merchant>:<parent-d>`)
///    when authored by the same merchant.
/// 2. Explicit `spec` tag with key `"family"` or `"product_family"` (scoped to merchant).
/// 3. For `variation` / `variable` products without an explicit parent, its own coordinate.
pub fn resolve_family_key(
    merchant_pubkey: &str,
    coordinate: &str,
    parent_product: Option<&str>,
    specs: &[(String, String)],
    is_variable_or_variation: bool,
) -> Option<String> {
    if let Some(parent) = parent_product {
        // Only group with a parent owned by the same merchant.
        if let Some(rest) = parent.strip_prefix("30402:")
            && rest.starts_with(merchant_pubkey)
        {
            return Some(parent.to_string());
        }
    }
    for (k, v) in specs {
        let kl = k.trim().to_ascii_lowercase();
        let vt = v.trim();
        if (kl == "family" || kl == "product_family") && !vt.is_empty() {
            return Some(format!("family:{merchant_pubkey}:{}", vt.to_ascii_lowercase()));
        }
    }
    if is_variable_or_variation {
        return Some(coordinate.to_string());
    }
    None
}

/// Extract variation key-value attributes (e.g. `Size -> Large`, `Color -> Black`)
/// from a product's `spec` pairs.
pub fn extract_variation_attributes(specs: &[(String, String)]) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    for (k, v) in specs {
        let key_clean = k.trim();
        let val_clean = v.trim();
        if key_clean.is_empty() || val_clean.is_empty() {
            continue;
        }
        let lower = key_clean.to_ascii_lowercase();
        if lower == "family" || lower == "product_family" || lower == "sku" {
            continue;
        }
        if let Some(stripped) = lower.strip_prefix("variation:") {
            let label = title_case_axis(stripped);
            attrs.insert(label, val_clean.to_string());
        } else if VARIATION_AXIS_KEYS.contains(&lower.as_str()) {
            attrs.insert(title_case_axis(&lower), val_clean.to_string());
        }
    }
    attrs
}

fn title_case_axis(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// A single variation axis (e.g. `Size` with values `["S", "M", "L"]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariationAxis {
    pub name: String,
    pub values: Vec<String>,
}

/// Build the ordered list of variation axes across a family's member attribute maps.
pub fn compute_variation_axes(members: &[BTreeMap<String, String>]) -> Vec<VariationAxis> {
    let mut by_axis: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for member in members {
        for (k, v) in member {
            let entry = by_axis.entry(k.clone()).or_default();
            if !entry.contains(v) {
                entry.push(v.clone());
            }
        }
    }
    by_axis
        .into_iter()
        .filter(|(_, vals)| !vals.is_empty())
        .map(|(name, values)| VariationAxis { name, values })
        .collect()
}

// ============================================================================
// Collection Mutual-Acknowledgment Verification
// ============================================================================

/// Result of verifying a `kind 30405` collection's product list against the
/// mutual-acknowledgment rule (same-author products are auto-verified; third-party
/// products require a back-reference `a` tag to the collection coordinate).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCollectionSplit {
    pub verified_coordinates: Vec<String>,
    pub unverified_coordinates: Vec<String>,
}

/// Partition a collection's product coordinates into mutually verified vs unverified.
pub fn verify_collection_products<F>(
    collection_coordinate: &str,
    collection_author: &str,
    product_coordinates: &[String],
    lookup_product_backrefs: F,
) -> VerifiedCollectionSplit
where
    F: Fn(&str) -> Option<(String, Vec<String>)>,
{
    let mut verified = Vec::new();
    let mut unverified = Vec::new();
    for coord in product_coordinates {
        let Some((author_pk, collections)) = lookup_product_backrefs(coord) else {
            // Check coordinate pubkey when product isn't loaded yet: same author is verified.
            let same_author = coord
                .split(':')
                .nth(1)
                .map(|pk| pk == collection_author)
                .unwrap_or(false);
            if same_author {
                verified.push(coord.clone());
            } else {
                unverified.push(coord.clone());
            }
            continue;
        };
        if author_pk == collection_author
            || collections.iter().any(|c| c == collection_coordinate)
        {
            verified.push(coord.clone());
        } else {
            unverified.push(coord.clone());
        }
    }
    VerifiedCollectionSplit {
        verified_coordinates: verified,
        unverified_coordinates: unverified,
    }
}

// ============================================================================
// Geohash Proximity Matching (Center + 8 Neighbor Cells)
// ============================================================================

/// Expand a geohash prefix (e.g. `"9q8y"`) into the center cell plus its 8
/// surrounding neighbor cells so proximity filters don't drop listings across
/// geohash boundaries.
pub fn geohash_search_cells(center_prefix: &str, precision: usize) -> Vec<String> {
    let clean: String = center_prefix
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(precision.clamp(1, 9))
        .collect();
    if clean.is_empty() {
        return Vec::new();
    }
    let mut cells = vec![clean.clone()];
    if let Ok(nb) = geohash::neighbors(&clean) {
        for cell in [nb.n, nb.ne, nb.e, nb.se, nb.s, nb.sw, nb.w, nb.nw] {
            if !cell.is_empty() && !cells.contains(&cell) {
                cells.push(cell);
            }
        }
    }
    cells
}

/// Returns true if `item_geohash` falls inside `center_prefix` or any of its 8 neighbors.
pub fn geohash_matches_with_neighbors(
    item_geohash: Option<&str>,
    center_prefix: &str,
    precision: usize,
) -> bool {
    let Some(gh) = item_geohash.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    if gh.is_empty() {
        return false;
    }
    let cells = geohash_search_cells(center_prefix, precision);
    cells.iter().any(|cell| gh.starts_with(cell) || cell.starts_with(&gh))
}

// ============================================================================
// Event Markets Protocol (Kinds 30409, 3841, 30410 + NIP-52 Calendar)
// ============================================================================

/// Ordering status on an Event Market Roster (`kind 30409`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EventMarketStatus {
    #[default]
    Open,
    Closed,
    Cancelled,
}

impl EventMarketStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "closed" => Self::Closed,
            "cancelled" | "canceled" => Self::Cancelled,
            _ => Self::Open,
        }
    }
}

/// Parsed Event Market Roster (`kind 30409`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketRoster {
    pub d_tag: String,
    pub event_id: String,
    pub organizer_pubkey: String,
    pub coordinate: String,
    pub naddr: String,
    pub created_at: u64,
    pub title: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub banner: Option<String>,
    /// NIP-52 schedule coordinate (`31922:<org>:<d>`, `31923:<org>:<d>`, or `31924:<org>:<d>`).
    pub schedule_coordinate: Option<String>,
    /// Participating / invited merchant pubkeys (hex, deduplicated).
    pub merchant_pubkeys: Vec<String>,
    pub pickup_instructions: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub status: EventMarketStatus,
    pub tags: Vec<String>,
}

/// Merchant authorization state for an Event Market (`kind 3841`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventMarketAuthState {
    Active,
    Revoked,
}

/// Parsed Event Market Merchant Authorization (`kind 3841`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketAuth {
    pub event_id: String,
    pub merchant_pubkey: String,
    pub market_coordinate: String,
    pub state: EventMarketAuthState,
    pub created_at: u64,
}

/// Occurrence product assignment state (`kind 30410`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventAssignmentState {
    Active,
    Removed,
}

/// Occurrence fulfillment method (`kind 30410`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventFulfillmentMethod {
    Pickup,
    Shipping,
    Digital,
}

impl EventFulfillmentMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pickup => "pickup",
            Self::Shipping => "shipping",
            Self::Digital => "digital",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pickup" => Some(Self::Pickup),
            "shipping" => Some(Self::Shipping),
            "digital" => Some(Self::Digital),
            _ => None,
        }
    }
}

/// Occurrence inventory mode (`kind 30410`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventAssignmentInventory {
    Untracked,
    Tracked(u32),
}

/// Parsed Event Market Occurrence Product Assignment (`kind 30410`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketAssignment {
    pub d_tag: String,
    pub event_id: String,
    pub coordinate: String,
    pub created_at: u64,
    pub author_pubkey: String,
    pub merchant_pubkey: String,
    pub market_coordinate: String,
    pub occurrence_coordinate: String,
    pub product_coordinate: String,
    pub state: EventAssignmentState,
    pub inventory: EventAssignmentInventory,
    pub fulfillment_methods: Vec<EventFulfillmentMethod>,
}

/// Compute the deterministic `d`-tag for a `kind 30410` occurrence product
/// assignment: `sha256(compact_json([market_coord, occurrence_coord, product_coord]))`.
pub fn compute_event_assignment_d_tag(
    market_coordinate: &str,
    occurrence_coordinate: &str,
    product_coordinate: &str,
) -> String {
    let serialized = serde_json::to_string(&[
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
    ])
    .unwrap_or_default();
    let digest = Sha256::digest(serialized.as_bytes());
    hex::encode(digest)
}

fn coordinate_parts(coord: &str) -> Option<(u16, &str, &str)> {
    let mut parts = coord.splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    let pubkey = parts.next()?;
    let d_tag = parts.next()?;
    if pubkey.len() != 64 || !pubkey.chars().all(|c| c.is_ascii_hexdigit()) || d_tag.is_empty() {
        return None;
    }
    Some((kind, pubkey, d_tag))
}

/// Parse an Event Market Roster (`kind 30409`).
pub fn parse_event_market_roster(event: &Event) -> Result<EventMarketRoster, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET}, got {}",
            event.kind.as_u16()
        ));
    }
    let organizer_pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let title = tag_value(event, "title")
        .or_else(|| tag_value(event, "name"))
        .filter(|s| !s.trim().is_empty())
        .ok_or("Missing required 'title' tag")?;

    // Validate schedule coordinate belongs to the same organizer (31922 / 31923 / 31924).
    let schedule_coordinate = tag_values(event, "a").into_iter().find(|coord| {
        coordinate_parts(coord)
            .map(|(k, pk, _)| matches!(k, 31922..=31924) && pk == organizer_pubkey)
            .unwrap_or(false)
    });

    let mut merchant_pubkeys = Vec::new();
    for pk in tag_values(event, "p") {
        let norm = pk.trim().to_ascii_lowercase();
        if norm.len() == 64
            && norm.chars().all(|c| c.is_ascii_hexdigit())
            && !merchant_pubkeys.contains(&norm)
        {
            merchant_pubkeys.push(norm);
        }
    }

    let banner = tag_value(event, "image")
        .or_else(|| tag_value(event, "banner"))
        .filter(|u| is_valid_http_url(u.trim()));

    let status = tag_value(event, "status")
        .map(|s| EventMarketStatus::from_str_lossy(&s))
        .unwrap_or_default();

    let coordinate = format!("{KIND_EVENT_MARKET}:{organizer_pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_EVENT_MARKET, &organizer_pubkey, &d_tag).unwrap_or_default();

    Ok(EventMarketRoster {
        d_tag,
        event_id: event.id.to_hex(),
        organizer_pubkey,
        coordinate,
        naddr,
        created_at: event.created_at.as_secs(),
        title,
        summary: tag_value(event, "summary").filter(|s| !s.trim().is_empty()),
        description: Some(event.content.clone()).filter(|s| !s.trim().is_empty()),
        banner,
        schedule_coordinate,
        merchant_pubkeys,
        pickup_instructions: tag_value(event, "pickup")
            .or_else(|| tag_value(event, "pickup_instructions"))
            .filter(|s| !s.trim().is_empty()),
        location: tag_value(event, "location").filter(|s| !s.trim().is_empty()),
        geohash: tag_value(event, "g").filter(|s| !s.trim().is_empty()),
        status,
        tags: tag_values(event, "t"),
    })
}

/// Parse an Event Market Merchant Authorization (`kind 3841`).
pub fn parse_event_market_auth(event: &Event) -> Result<EventMarketAuth, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_AUTH {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET_AUTH}, got {}",
            event.kind.as_u16()
        ));
    }
    let market_coordinate = tag_values(event, "a")
        .into_iter()
        .find(|c| {
            coordinate_parts(c)
                .map(|(k, _, _)| k == KIND_EVENT_MARKET)
                .unwrap_or(false)
        })
        .ok_or("Missing valid 30409 market coordinate 'a' tag")?;
    let state = match tag_value(event, "state")
        .or_else(|| tag_value(event, "status"))
        .as_deref()
        .map(str::trim)
    {
        Some("revoked") | Some("inactive") | Some("declined") => EventMarketAuthState::Revoked,
        _ => EventMarketAuthState::Active,
    };

    Ok(EventMarketAuth {
        event_id: event.id.to_hex(),
        merchant_pubkey: event.pubkey.to_hex(),
        market_coordinate,
        state,
        created_at: event.created_at.as_secs(),
    })
}

/// Resolve the set of merchants that are both listed on `roster` AND hold an
/// active (non-revoked) latest `kind 3841` authorization for that market.
/// The organizer themselves is automatically authorized if listed as a merchant.
pub fn resolve_authorized_merchants(
    roster: &EventMarketRoster,
    auths: &[EventMarketAuth],
) -> HashSet<String> {
    let mut latest_by_merchant: HashMap<&str, &EventMarketAuth> = HashMap::new();
    for auth in auths {
        if auth.market_coordinate != roster.coordinate {
            continue;
        }
        latest_by_merchant
            .entry(auth.merchant_pubkey.as_str())
            .and_modify(|prev| {
                if auth.created_at >= prev.created_at {
                    *prev = auth;
                }
            })
            .or_insert(auth);
    }

    let mut authorized = HashSet::new();
    for pk in &roster.merchant_pubkeys {
        if pk == &roster.organizer_pubkey {
            authorized.insert(pk.clone());
            continue;
        }
        if let Some(auth) = latest_by_merchant.get(pk.as_str())
            && auth.state == EventMarketAuthState::Active
        {
            authorized.insert(pk.clone());
        }
    }
    authorized
}

/// Parse an Event Market Occurrence Product Assignment (`kind 30410`).
pub fn parse_event_market_assignment(event: &Event) -> Result<EventMarketAssignment, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_ASSIGNMENT {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET_ASSIGNMENT}, got {}",
            event.kind.as_u16()
        ));
    }
    let d_tag = tag_value(event, "d").ok_or("Missing 'd' tag")?;
    let a_tags = tag_values(event, "a");

    let market_coordinate = a_tags
        .iter()
        .find(|c| matches!(coordinate_parts(c), Some((KIND_EVENT_MARKET, _, _))))
        .cloned()
        .ok_or("Missing 30409 market coordinate")?;
    let occurrence_coordinate = a_tags
        .iter()
        .find(|c| matches!(coordinate_parts(c), Some((31922 | 31923, _, _))))
        .cloned()
        .ok_or("Missing NIP-52 occurrence coordinate")?;
    let product_coordinate = a_tags
        .iter()
        .find(|c| matches!(coordinate_parts(c), Some((30402, _, _))))
        .cloned()
        .ok_or("Missing 30402 product coordinate")?;

    let (_, market_org, _) = coordinate_parts(&market_coordinate).ok_or("Invalid market coord")?;
    let (_, occ_org, _) =
        coordinate_parts(&occurrence_coordinate).ok_or("Invalid occurrence coord")?;
    let (_, product_merchant, _) =
        coordinate_parts(&product_coordinate).ok_or("Invalid product coord")?;
    if market_org != occ_org {
        return Err("Occurrence organizer does not match market organizer".to_string());
    }

    let author_pubkey = event.pubkey.to_hex();
    if author_pubkey != market_org && author_pubkey != product_merchant {
        return Err("Assignment author must be either market organizer or product merchant".into());
    }

    let state = match tag_value(event, "state").as_deref() {
        Some("removed") => EventAssignmentState::Removed,
        _ => EventAssignmentState::Active,
    };

    let inventory = match tag_value(event, "inventory").as_deref() {
        Some("tracked") => {
            let qty = tag_value(event, "quantity")
                .or_else(|| tag_value(event, "stock"))
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            EventAssignmentInventory::Tracked(qty)
        }
        _ => {
            if let Some(qty) = tag_value(event, "quantity").and_then(|v| v.parse::<u32>().ok()) {
                EventAssignmentInventory::Tracked(qty)
            } else {
                EventAssignmentInventory::Untracked
            }
        }
    };

    let mut fulfillment_methods: Vec<EventFulfillmentMethod> = Vec::new();
    for raw in tag_values(event, "fulfillment") {
        if let Some(m) = EventFulfillmentMethod::from_str_lossy(&raw)
            && !fulfillment_methods.contains(&m)
        {
            fulfillment_methods.push(m);
        }
    }
    if fulfillment_methods.is_empty() && state == EventAssignmentState::Active {
        fulfillment_methods.push(EventFulfillmentMethod::Pickup);
    }

    let coordinate = format!("{KIND_EVENT_MARKET_ASSIGNMENT}:{author_pubkey}:{d_tag}");
    Ok(EventMarketAssignment {
        d_tag,
        event_id: event.id.to_hex(),
        coordinate,
        created_at: event.created_at.as_secs(),
        author_pubkey,
        merchant_pubkey: product_merchant.to_string(),
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        state,
        inventory,
        fulfillment_methods,
    })
}

/// Build open-standard tags for publishing an Event Market Roster (`kind 30409`).
#[allow(clippy::too_many_arguments)]
pub fn build_event_market_roster_tags(
    d_tag: &str,
    title: &str,
    summary: Option<&str>,
    banner: Option<&str>,
    schedule_coordinate: &str,
    merchant_pubkeys: &[String],
    location: Option<&str>,
    geohash: Option<&str>,
    pickup_instructions: Option<&str>,
    status: EventMarketStatus,
    topics: &[String],
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![title.to_string()]),
        Tag::custom("a", vec![schedule_coordinate.to_string()]),
        Tag::custom("status", vec![status.as_str().to_string()]),
        Tag::custom("alt", vec![format!("Event market: {title}")]),
    ];
    if let Some(s) = summary.filter(|v| !v.trim().is_empty()) {
        tags.push(Tag::custom("summary", vec![s.trim().to_string()]));
    }
    if let Some(img) = banner.filter(|v| is_valid_http_url(v.trim())) {
        tags.push(Tag::custom("image", vec![img.trim().to_string()]));
    }
    if let Some(loc) = location.filter(|v| !v.trim().is_empty()) {
        tags.push(Tag::custom("location", vec![loc.trim().to_string()]));
    }
    if let Some(gh) = geohash.filter(|v| !v.trim().is_empty()) {
        tags.push(Tag::custom("g", vec![gh.trim().to_ascii_lowercase()]));
    }
    if let Some(pickup) = pickup_instructions.filter(|v| !v.trim().is_empty()) {
        tags.push(Tag::custom("pickup", vec![pickup.trim().to_string()]));
    }
    for pk in merchant_pubkeys {
        if let Ok(pubkey) = PublicKey::from_hex(pk.trim()) {
            tags.push(Tag::public_key(pubkey));
        }
    }
    for t in topics {
        let clean = t.trim().to_ascii_lowercase();
        if !clean.is_empty() {
            tags.push(Tag::hashtag(clean));
        }
    }
    tags
}

/// Build open-standard tags for a merchant's Event Market Authorization (`kind 3841`).
pub fn build_event_market_auth_tags(
    market_coordinate: &str,
    organizer_pubkey: &str,
    state: EventMarketAuthState,
) -> Vec<Tag> {
    let state_str = match state {
        EventMarketAuthState::Active => "active",
        EventMarketAuthState::Revoked => "revoked",
    };
    let mut tags = vec![
        Tag::custom("a", vec![market_coordinate.to_string()]),
        Tag::custom("state", vec![state_str.to_string()]),
        Tag::custom("alt", vec!["Event market merchant authorization".to_string()]),
    ];
    if let Ok(pk) = PublicKey::from_hex(organizer_pubkey) {
        tags.push(Tag::public_key(pk));
    }
    tags
}

/// Build open-standard tags for an Event Market Occurrence Product Assignment (`kind 30410`).
pub fn build_event_market_assignment_tags(
    market_coordinate: &str,
    occurrence_coordinate: &str,
    product_coordinate: &str,
    merchant_pubkey: &str,
    state: EventAssignmentState,
    inventory: EventAssignmentInventory,
    fulfillment_methods: &[EventFulfillmentMethod],
) -> Vec<Tag> {
    let d_tag = compute_event_assignment_d_tag(
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
    );
    let state_str = match state {
        EventAssignmentState::Active => "active",
        EventAssignmentState::Removed => "removed",
    };
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![market_coordinate.to_string()]),
        Tag::custom("a", vec![occurrence_coordinate.to_string()]),
        Tag::custom("a", vec![product_coordinate.to_string()]),
        Tag::custom("state", vec![state_str.to_string()]),
        Tag::custom(
            "alt",
            vec!["Open Markets occurrence product assignment".to_string()],
        ),
    ];
    if let Ok(pk) = PublicKey::from_hex(merchant_pubkey) {
        tags.push(Tag::public_key(pk));
    }
    match inventory {
        EventAssignmentInventory::Untracked => {
            tags.push(Tag::custom("inventory", vec!["untracked".to_string()]));
        }
        EventAssignmentInventory::Tracked(qty) => {
            tags.push(Tag::custom("inventory", vec!["tracked".to_string()]));
            tags.push(Tag::custom("quantity", vec![qty.to_string()]));
        }
    }
    for method in fulfillment_methods {
        tags.push(Tag::custom("fulfillment", vec![method.as_str().to_string()]));
    }
    tags
}

// ============================================================================
// NIP-17 Kind-16 / Kind-17 Commerce Rumor Inspection
// ============================================================================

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

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind};

    #[test]
    fn test_exact_price_formatting() {
        assert_eq!(format_market_price(45000.0, "sats"), "45,000 sats");
        assert_eq!(format_market_price(1.0, "sat"), "1 sat");
        assert_eq!(format_market_price(0.001, "BTC"), "0.001 BTC");
        assert_eq!(format_market_price(0.00000125, "BTC"), "0.00000125 BTC");
        assert_eq!(format_market_price(29.0, "USD"), "$29.00 USD");
        assert_eq!(format_market_price(15.5, "EUR"), "€15.50 EUR");
        assert_eq!(format_market_price(1500.0, "JPY"), "¥1,500 JPY");
        assert_eq!(format_market_price_compact(29.95, "USD"), "$29.95");
    }

    #[test]
    fn test_interleave_by_merchant() {
        let items = vec![
            ("A", 1),
            ("A", 2),
            ("A", 3),
            ("B", 1),
            ("B", 2),
            ("C", 1),
        ];
        let mixed = interleave_by_merchant(items, 1, |(m, _)| m.to_string());
        assert_eq!(
            mixed,
            vec![("A", 1), ("B", 1), ("C", 1), ("A", 2), ("B", 2), ("A", 3)]
        );
    }

    #[test]
    fn test_product_family_and_axes() {
        let merchant = "a".repeat(64);
        let parent = format!("30402:{merchant}:tee");
        let k1 = resolve_family_key(
            &merchant,
            &format!("30402:{merchant}:tee-s-blk"),
            Some(&parent),
            &[("size".into(), "S".into()), ("color".into(), "Black".into())],
            true,
        );
        assert_eq!(k1.as_deref(), Some(parent.as_str()));

        let attrs1 = extract_variation_attributes(&[
            ("size".into(), "S".into()),
            ("color".into(), "Black".into()),
            ("sku".into(), "TEE-S-BLK".into()),
        ]);
        let attrs2 = extract_variation_attributes(&[
            ("size".into(), "L".into()),
            ("color".into(), "Sand".into()),
        ]);
        let axes = compute_variation_axes(&[attrs1, attrs2]);
        assert_eq!(axes.len(), 2);
        assert_eq!(axes[0].name, "Color");
        assert_eq!(axes[0].values, vec!["Black", "Sand"]);
        assert_eq!(axes[1].name, "Size");
        assert_eq!(axes[1].values, vec!["S", "L"]);
    }

    #[test]
    fn test_collection_mutual_ack() {
        let col_author = "1".repeat(64);
        let other = "2".repeat(64);
        let col_coord = format!("30405:{col_author}:summer");
        let own_prod = format!("30402:{col_author}:hat");
        let acked_prod = format!("30402:{other}:mug");
        let unacked_prod = format!("30402:{other}:book");

        let split = verify_collection_products(
            &col_coord,
            &col_author,
            &[own_prod.clone(), acked_prod.clone(), unacked_prod.clone()],
            |coord| {
                if coord == own_prod {
                    Some((col_author.clone(), vec![]))
                } else if coord == acked_prod {
                    Some((other.clone(), vec![col_coord.clone()]))
                } else {
                    Some((other.clone(), vec![]))
                }
            },
        );
        assert_eq!(split.verified_coordinates, vec![own_prod, acked_prod]);
        assert_eq!(split.unverified_coordinates, vec![unacked_prod]);
    }

    #[test]
    fn test_geohash_neighbors_matching() {
        assert!(geohash_matches_with_neighbors(Some("9q8yyk8"), "9q8y", 4));
        let cells = geohash_search_cells("9q8y", 4);
        assert!(cells.len() >= 9);
        assert!(geohash_matches_with_neighbors(Some(&cells[1]), "9q8y", 4));
        assert!(!geohash_matches_with_neighbors(Some("u4pruyd"), "9q8y", 4));
    }

    #[test]
    fn test_event_market_roster_auth_and_assignment() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let schedule_coord = format!("31923:{org_pk}:btc-popup-2026");

        let roster_tags = build_event_market_roster_tags(
            "btc-popup",
            "Bitcoin Farmers Market",
            Some("Local artisans & coffee"),
            Some("https://example.com/banner.jpg"),
            &schedule_coord,
            std::slice::from_ref(&merch_pk),
            Some("Austin, TX"),
            Some("9v6k"),
            Some("Pickup at Booth 4"),
            EventMarketStatus::Open,
            &["local".to_string()],
        );
        let roster_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "Come visit!")
            .tags(roster_tags)
            .finalize(&organizer)
            .unwrap();
        let roster = parse_event_market_roster(&roster_ev).expect("parse roster");
        assert_eq!(roster.title, "Bitcoin Farmers Market");
        assert_eq!(
            roster.schedule_coordinate.as_deref(),
            Some(schedule_coord.as_str())
        );

        let auth_tags =
            build_event_market_auth_tags(&roster.coordinate, &org_pk, EventMarketAuthState::Active);
        let auth_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(auth_tags)
            .finalize(&merchant)
            .unwrap();
        let auth = parse_event_market_auth(&auth_ev).expect("parse auth");
        let authorized = resolve_authorized_merchants(&roster, &[auth]);
        assert!(authorized.contains(&merch_pk));

        let prod_coord = format!("30402:{merch_pk}:espresso-bag");
        let assign_tags = build_event_market_assignment_tags(
            &roster.coordinate,
            &schedule_coord,
            &prod_coord,
            &merch_pk,
            EventAssignmentState::Active,
            EventAssignmentInventory::Tracked(15),
            &[EventFulfillmentMethod::Pickup],
        );
        let assign_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .tags(assign_tags)
            .finalize(&merchant)
            .unwrap();
        let assignment = parse_event_market_assignment(&assign_ev).expect("parse assignment");
        assert_eq!(
            assignment.d_tag,
            compute_event_assignment_d_tag(&roster.coordinate, &schedule_coord, &prod_coord)
        );
        assert_eq!(assignment.inventory, EventAssignmentInventory::Tracked(15));
        assert_eq!(
            assignment.fulfillment_methods,
            vec![EventFulfillmentMethod::Pickup]
        );
    }

    #[test]
    fn test_scruple_market_price_formatting() {
        assert_eq!(currency_symbol("XSL"), Some("℈"));
        assert_eq!(format_market_price(1.25, "XSL"), "℈1.25 XSL");
        assert_eq!(format_market_price_compact(1.25, "XSL"), "℈1.25");
        assert_eq!(format_market_price(0.0005, "xsl"), "℈0.0005 XSL");
        assert_eq!(format_market_price(50_000.0, "grains"), "50,000 grains");
        assert_eq!(format_market_price(1.0, "grains"), "1 grain");
        assert_eq!(format_market_price_compact(5_000.0, "GRAINS"), "5,000 grains");
    }

    #[test]
    fn test_bch_market_price_formatting() {
        assert_eq!(format_market_price(0.001, "BCH"), "0.001 BCH");
        assert_eq!(format_market_price_compact(0.001, "bch"), "0.001 BCH");
        assert_eq!(format_market_price(1.25, "BCH"), "1.25 BCH");
        assert_eq!(format_market_price(50_000.0, "bch-sat"), "50,000 BCH sats");
        assert_eq!(format_market_price(1.0, "bch-sat"), "1 BCH sat");
        assert_eq!(format_market_price_compact(50_000.0, "bch-sat"), "50,000 BCH sats");
    }
}
