//! Event Markets v1 & v2 Protocol (`kind 30409` rosters, `kind 3841`
//! organizer-signed `seq = 0` authorization DAG, `kind 30410` per-occurrence
//! product assignments, and in-person pickup claim code commitments).

use crate::event::{build_naddr, is_event_expired_at, tag_lists, tag_value, tag_values};
use crate::sort::CompactSortExt;
use crate::validation::{is_valid_http_url, validate_public_domain};
use nostr::event::{Event, Tag};
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

use super::{
    collect_event_deletion_ids_by_target, is_valid_hex_64, normalize_coordinate,
    parse_coord_parts, DeletionCandidate, ListingStatus, ProductDeletionIndex, KIND_EVENT_MARKET,
    KIND_EVENT_MARKET_ASSIGNMENT, KIND_EVENT_MARKET_AUTH, WIRE_EVENT_RECEIPT_DOMAIN,
    WIRE_TAG_EVENT_FEE, WIRE_TAG_OPENMARKETS, WIRE_TAG_STOCK_POOL,
};

/// Ordering status on an Event Market Roster (`kind 30409`).
///
/// Per Open Markets v2, Kind-30409 roster status is strictly `"open"` or `"closed"`
/// (individual occurrences are cancelled on their NIP-52 schedule events or deleted
/// via NIP-09 Kind-5; `"cancelled"` is never emitted on Kind-30409).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EventMarketStatus {
    #[default]
    Open,
    Closed,
}

impl EventMarketStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }

    /// Strict Open Markets v2 status parser (`"open"` or `"closed"` only).
    pub fn from_str_v2(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    /// Lossy legacy parser mapping `"closed"` / legacy `"cancelled"` to `Closed`.
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "closed" | "cancelled" | "canceled" => Self::Closed,
            _ => Self::Open,
        }
    }
}

/// Pickup handoff responsibility declared for a participating merchant on a v2
/// Event Market roster (`["merchant", pubkey, handoff_mode, assignment_label?]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EventPickupHandoffMode {
    #[default]
    MerchantPresent,
    OrganizerHandoff,
}

impl EventPickupHandoffMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MerchantPresent => "merchant_present",
            Self::OrganizerHandoff => "organizer_handoff",
        }
    }

    pub fn from_str_strict(s: &str) -> Option<Self> {
        match s.trim() {
            "merchant_present" => Some(Self::MerchantPresent),
            "organizer_handoff" => Some(Self::OrganizerHandoff),
            _ => None,
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "organizer_handoff" | "organizer-handoff" => Self::OrganizerHandoff,
            _ => Self::MerchantPresent,
        }
    }
}

/// Structured merchant entry on an Event Market roster (`kind 30409`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRosterMerchant {
    pub pubkey: String,
    #[serde(default)]
    pub handoff_mode: EventPickupHandoffMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_label: Option<String>,
}

/// Maximum safe millisatoshi amount (`MAX_SAFE_MINOR_UNITS * 1_000`),
/// preventing `u64` msat multiplication overflows on untrusted fee/subtotal inputs.
pub const MAX_SAFE_MSAT: u64 = super::MAX_SAFE_MINOR_UNITS * 1_000;

/// Validate a Lightning address (`user@domain`) placed in slot 5 of `WIRE_TAG_EVENT_FEE`.
pub fn is_valid_fee_lightning_address(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 320 || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || domain.contains('@')
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return false;
    }
    validate_public_domain(domain).is_ok()
}

/// Optional organizer fee terms declared on an Event Market roster (`kind 30409`)
/// via `WIRE_TAG_EVENT_FEE`:
/// - Disabled / revoked (3 elements): `[WIRE_TAG_EVENT_FEE, "1", "disabled"|"revoked"]`
/// - Active (7 elements): `[WIRE_TAG_EVENT_FEE, "1", "active", "<fee_bps>", "<min_fee_sats>", "<lightning_address>", "<expires_at>"]`
///
/// Fee formula: `max(ceil(subtotal_sats * fee_bps / 10_000), min_fee_sats)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketOrganizerFee {
    /// `"active"`, `"disabled"`, or `"revoked"`.
    pub state: String,
    /// Basis points (`0..=10_000`, e.g. `250` = 2.50%).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_bps: Option<u32>,
    /// Minimum fee floor in satoshis (`max(ceil(subtotal * bps / 10_000), min_fee_sats)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_fee_sats: Option<u64>,
    /// Organizer Lightning payout address (`user@domain`) carried in wire slot 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lightning_address: Option<String>,
    /// Optional fee terms expiry timestamp (Unix seconds) carried in wire slot 6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl EventMarketOrganizerFee {
    /// Normalize state and collapse `(fee_bps = 0, min_fee_sats = 0)` cleanly to `"disabled"`.
    pub fn normalized(&self) -> Self {
        let state = self.state.trim().to_ascii_lowercase();
        let bps = self.fee_bps.unwrap_or(0);
        let min_sats = self.min_fee_sats.unwrap_or(0);
        if state == "disabled" || state == "revoked" || (state == "active" && bps == 0 && min_sats == 0)
        {
            return Self {
                state: if state == "revoked" {
                    "revoked".to_string()
                } else {
                    "disabled".to_string()
                },
                fee_bps: None,
                min_fee_sats: None,
                lightning_address: None,
                expires_at: None,
            };
        }
        Self {
            state,
            fee_bps: Some(bps),
            min_fee_sats: Some(min_sats),
            lightning_address: self
                .lightning_address
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
            expires_at: self.expires_at,
        }
    }

    /// Validate and normalize fee terms before publishing or charging.
    pub fn validate(&self) -> Result<Self, String> {
        let norm = self.normalized();
        match norm.state.as_str() {
            "disabled" | "revoked" => Ok(norm),
            "active" => {
                let bps = norm.fee_bps.unwrap_or(0);
                if bps > 10_000 {
                    return Err(format!(
                        "Organizer fee basis points ({bps}) cannot exceed 10,000 (100%)"
                    ));
                }
                let min_sats = norm.min_fee_sats.unwrap_or(0);
                if min_sats > super::MAX_SAFE_MINOR_UNITS {
                    return Err(format!(
                        "Organizer min_fee_sats ({min_sats}) exceeds safe satoshi bound ({})",
                        super::MAX_SAFE_MINOR_UNITS
                    ));
                }
                let Some(ref addr) = norm.lightning_address else {
                    return Err(
                        "Active organizer fee requires a Lightning address (user@domain) in slot 5"
                            .to_string(),
                    );
                };
                if !is_valid_fee_lightning_address(addr) {
                    return Err(format!(
                        "Invalid organizer fee Lightning address '{addr}'"
                    ));
                }
                if norm.expires_at == Some(0) {
                    return Err("Organizer fee expires_at must be a positive Unix timestamp".into());
                }
                Ok(norm)
            }
            other => Err(format!("Unsupported organizer fee state '{other}'")),
        }
    }

    /// True if fee terms declare a non-zero active fee (ignoring expiry).
    pub fn is_active(&self) -> bool {
        self.state.eq_ignore_ascii_case("active")
            && (self.fee_bps.unwrap_or(0) > 0 || self.min_fee_sats.unwrap_or(0) > 0)
    }

    /// True if `expires_at` is set and `now_secs >= expires_at`.
    pub fn is_expired_at(&self, now_secs: u64) -> bool {
        self.expires_at.is_some_and(|exp| now_secs >= exp)
    }

    /// True if fee terms are active AND not expired at `now_secs`.
    pub fn is_effective_at(&self, now_secs: u64) -> bool {
        self.is_active() && !self.is_expired_at(now_secs)
    }
}

/// Build the spec-compliant `WIRE_TAG_EVENT_FEE` tag:
/// - 3 elements on `"disabled"` / `"revoked"` (`[tag, "1", state]`)
/// - 6 elements on `"active"` without expiry (`[tag, "1", "active", bps, min_fee_sats, lightning_address]`)
/// - 7 elements on `"active"` with expiry (`[tag, "1", "active", bps, min_fee_sats, lightning_address, expires_at]`)
pub fn build_organizer_fee_tag(fee: &EventMarketOrganizerFee) -> Result<Tag, String> {
    let norm = fee.validate()?;
    if norm.state == "disabled" || norm.state == "revoked" {
        return Ok(Tag::custom(
            WIRE_TAG_EVENT_FEE,
            vec!["1".to_string(), norm.state],
        ));
    }
    let mut vals = vec![
        "1".to_string(),
        "active".to_string(),
        norm.fee_bps.unwrap_or(0).to_string(),
        norm.min_fee_sats.unwrap_or(0).to_string(),
        norm.lightning_address.unwrap_or_default(),
    ];
    if let Some(exp) = norm.expires_at {
        vals.push(exp.to_string());
    }
    Ok(Tag::custom(WIRE_TAG_EVENT_FEE, vals))
}

/// Calculate organizer fee in satoshis for an Event Market order subtotal using
/// `max(ceil(subtotal_sats * fee_bps / 10_000), min_fee_sats)`.
///
/// Uses checked `u128` ceiling division bounded by `MAX_SAFE_MINOR_UNITS` /
/// `MAX_SAFE_MSAT` so large untrusted inputs can never overflow or truncate a
/// non-zero fee to `0`. Honors `min_fee_sats` even when `subtotal_sats == 0`.
pub fn calculate_organizer_fee_sats(subtotal_sats: u64, fee: &EventMarketOrganizerFee) -> u64 {
    if !fee.is_active() {
        return 0;
    }
    let bounded_subtotal = subtotal_sats.min(super::MAX_SAFE_MINOR_UNITS);
    let bps = fee.fee_bps.unwrap_or(0).min(10_000) as u128;
    let bps_fee = (bounded_subtotal as u128)
        .saturating_mul(bps)
        .div_ceil(10_000);
    let bps_u64 = u64::try_from(bps_fee)
        .unwrap_or(super::MAX_SAFE_MINOR_UNITS)
        .min(super::MAX_SAFE_MINOR_UNITS);
    let min_floor = fee
        .min_fee_sats
        .unwrap_or(0)
        .min(super::MAX_SAFE_MINOR_UNITS);
    bps_u64.max(min_floor)
}

/// Convert a bounded organizer fee in satoshis to millisatoshis without overflow,
/// clamped to [`MAX_SAFE_MSAT`].
pub fn calculate_organizer_fee_msats(subtotal_sats: u64, fee: &EventMarketOrganizerFee) -> u64 {
    calculate_organizer_fee_sats(subtotal_sats, fee)
        .saturating_mul(1_000)
        .min(MAX_SAFE_MSAT)
}

/// Calculate organizer fee in satoshis at wall-clock timestamp `now_secs`,
/// returning `0` if fee terms have expired (`now_secs >= expires_at`).
pub fn calculate_organizer_fee_sats_at(
    subtotal_sats: u64,
    fee: &EventMarketOrganizerFee,
    now_secs: u64,
) -> u64 {
    if !fee.is_effective_at(now_secs) {
        return 0;
    }
    calculate_organizer_fee_sats(subtotal_sats, fee)
}

/// Calculate organizer fee in satoshis for a parsed roster at `now_secs`,
/// failing closed on malformed fee tags, future-dated `roster.created_at > now_secs`,
/// or expired active organizer fee terms (`now_secs >= expires_at`).
pub fn calculate_organizer_fee_sats_for_roster_at(
    subtotal_sats: u64,
    roster: &EventMarketRoster,
    now_secs: u64,
) -> Result<u64, String> {
    if roster.organizer_fee_malformed {
        return Err("Event market declares malformed organizer fee terms".to_string());
    }
    if roster.created_at > now_secs {
        return Err(format!(
            "Event market roster created_at ({}) is in the future (now={now_secs})",
            roster.created_at
        ));
    }
    if let Some(ref fee) = roster.organizer_fee {
        if fee.is_active() && fee.is_expired_at(now_secs) {
            return Err("Event market organizer fee terms have expired".to_string());
        }
        return Ok(calculate_organizer_fee_sats_at(subtotal_sats, fee, now_secs));
    }
    Ok(0)
}

/// Compute mandatory NIP-52 `["D", "<utc_day>"]` day-bucket numbers covering
/// `[start_ts, end_ts)` (exclusive `end_ts`), capped defensively to 367 days.
pub fn compute_nip52_day_buckets(start_ts: u64, end_ts: u64) -> Vec<u64> {
    const SECS_PER_DAY: u64 = 86_400;
    const MAX_SPAN_DAYS: u64 = 366;
    let start_day = start_ts / SECS_PER_DAY;
    let end_day = if end_ts > start_ts {
        (end_ts - 1) / SECS_PER_DAY
    } else {
        start_day
    };
    let capped_end = end_day.min(start_day.saturating_add(MAX_SPAN_DAYS));
    (start_day..=capped_end).collect()
}

/// Parsed Event Market Roster (`kind 30409`, supporting both v1 and v2 wire shapes).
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
    /// Detailed merchant roster entries with handoff mode and booth/table labels.
    #[serde(default)]
    pub merchants: Vec<EventRosterMerchant>,
    pub pickup_instructions: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub status: EventMarketStatus,
    pub tags: Vec<String>,
    /// Wire protocol version (`1` for legacy inline rosters, `2` for `event_market` v2).
    #[serde(default = "default_v1")]
    pub protocol_version: u8,
    /// Optional previous roster event ID for lineage tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_event_id: Option<String>,
    /// Optional organizer fee terms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organizer_fee: Option<EventMarketOrganizerFee>,
    /// True if the roster carries a malformed or duplicate `WIRE_TAG_EVENT_FEE` tag
    /// (checkout / UI MUST fail closed instead of bypassing fees).
    #[serde(default)]
    pub organizer_fee_malformed: bool,
}

/// Outcome of reducing all fetched `kind 30409` revisions for one Event Market
/// coordinate (`30409:<organizer>:<d>`) BEFORE parsing, applying signature checks,
/// NIP-40 expiration, NIP-09 `kind 5` deletions, and `prev`-lineage fork detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventMarketRosterReduction {
    Live(Box<EventMarketRoster>),
    Deleted,
    Conflicting { tip_ids: Vec<String> },
    Malformed { reason: String },
    Missing,
}

fn default_v1() -> u8 {
    1
}

/// Merchant authorization state for an Event Market (`kind 3841`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventMarketAuthState {
    Active,
    Revoked,
}

impl EventMarketAuthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Revoked => "revoked",
        }
    }
}

/// Parsed legacy/simple Event Market Merchant Authorization (`kind 3841`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketAuth {
    pub event_id: String,
    pub merchant_pubkey: String,
    pub market_coordinate: String,
    pub state: EventMarketAuthState,
    pub created_at: u64,
}

/// Repair metadata on a v2 `kind 3841` transition (`["repair", deletion_id, target_id]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAuthRepairRef {
    pub deletion_event_id: String,
    pub target_event_id: String,
}

/// Parsed v2 (or v1-compatible) `kind 3841` authorization DAG transition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketAuthTransition {
    pub event_id: String,
    pub author_pubkey: String,
    pub market_coordinate: String,
    pub market_organizer_pubkey: String,
    pub merchant_pubkey: String,
    pub state: EventMarketAuthState,
    pub seq: Option<u64>,
    pub parents: Vec<String>,
    #[serde(default)]
    pub repairs: Vec<EventAuthRepairRef>,
    pub created_at: u64,
    pub is_v2: bool,
}

/// Fork-safe 8-state reduction result for a merchant's `kind 3841` DAG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventAuthReductionState {
    Active { tip_id: String, seq: u64 },
    Revoked { tip_id: String, seq: u64 },
    Missing,
    MissingParent { missing_parent_ids: Vec<String> },
    Malformed { reason: String },
    Conflicting { tip_ids: Vec<String> },
    Deleted { tip_ids: Vec<String> },
    DeletedUnknown,
}

impl EventAuthReductionState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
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

/// Optional organizer-managed shared stock pool tag on `kind 30410`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventStockPool {
    pub state: String,
    pub pool_id: String,
    pub organizer_pubkey: String,
    pub quantity: u32,
    pub imported_quantity: u32,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_pool: Option<EventStockPool>,
    #[serde(default)]
    pub is_v2: bool,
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

fn is_hex_64(s: &str) -> bool {
    is_valid_hex_64(s)
}

fn parse_organizer_fee_tag(event: &Event) -> Result<Option<EventMarketOrganizerFee>, String> {
    let matching: Vec<&[String]> = event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .filter(|s| s.first().map(String::as_str) == Some(WIRE_TAG_EVENT_FEE))
        .collect();
    if matching.is_empty() {
        return Ok(None);
    }
    if matching.len() > 1 {
        return Err("Duplicate organizer fee tags on event market roster".to_string());
    }
    let slice = matching[0];
    if slice.get(1).map(|s| s.trim()) != Some("1") {
        return Err("Unsupported organizer fee tag version".to_string());
    }
    let state = slice
        .get(2)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or("Missing organizer fee state")?;

    match state.as_str() {
        "disabled" | "revoked" => {
            if slice.len() != 3 {
                return Err(format!(
                    "Disabled/revoked organizer fee tag must have exactly 3 elements, found {}",
                    slice.len()
                ));
            }
            Ok(Some(EventMarketOrganizerFee {
                state,
                fee_bps: None,
                min_fee_sats: None,
                lightning_address: None,
                expires_at: None,
            }))
        }
        "active" => {
            if slice.len() != 6 && slice.len() != 7 {
                return Err(format!(
                    "Active organizer fee tag must have 7 elements (6 when expiry omitted), found {}",
                    slice.len()
                ));
            }
            let fee_bps = slice
                .get(3)
                .map(|s| s.trim())
                .ok_or("Missing organizer fee_bps in slot 3")?
                .parse::<u32>()
                .map_err(|_| "Invalid organizer fee_bps integer in slot 3".to_string())?;
            let min_fee_sats = slice
                .get(4)
                .map(|s| s.trim())
                .ok_or("Missing organizer min_fee_sats in slot 4")?
                .parse::<u64>()
                .map_err(|_| "Invalid organizer min_fee_sats integer in slot 4".to_string())?;
            let raw_addr = slice
                .get(5)
                .map(|s| s.trim())
                .unwrap_or("");
            let expires_at = if slice.len() == 7 {
                let raw_exp = slice[6].trim();
                if raw_exp.is_empty() {
                    return Err(
                        "Active organizer fee tag with 7 elements requires a non-empty expires_at timestamp"
                            .to_string(),
                    );
                }
                let ts = raw_exp
                    .parse::<u64>()
                    .map_err(|_| format!("Invalid organizer fee expires_at '{raw_exp}'"))?;
                if ts <= event.created_at.as_secs() {
                    return Err(format!(
                        "Organizer fee expires_at ({ts}) must be strictly greater than event created_at ({})",
                        event.created_at.as_secs()
                    ));
                }
                Some(ts)
            } else {
                None
            };
            let candidate = EventMarketOrganizerFee {
                state,
                fee_bps: Some(fee_bps),
                min_fee_sats: Some(min_fee_sats),
                lightning_address: (!raw_addr.is_empty()).then(|| raw_addr.to_string()),
                expires_at,
            };
            // Normalize (0, 0) cleanly to disabled; otherwise enforce valid bps <= 10_000 and
            // a valid Lightning address in slot 5 (rejecting bogus values like "sats").
            let validated = candidate.validate()?;
            Ok(Some(validated))
        }
        other => Err(format!("Unsupported organizer fee state '{other}'")),
    }
}

/// Parse an Event Market Roster (`kind 30409`), accepting both v2
/// (`["event_market", "2", status]` + NIP-52 linked metadata) and legacy v1.
///
/// Enforces Open Markets v2 invariants:
/// - `event.content` MUST be empty or a structured JSON object (never prose description)
/// - `status` MUST be `"open"` or `"closed"` (never `"cancelled"`)
/// - Preserves 4th merchant tag element (booth label) on `["merchant", pk, handoff_mode, booth_label?]`
/// - Disallows self-selling `organizer_handoff` (`merchant_pubkey == organizer_pubkey`)
/// - Records `organizer_fee_malformed = true` on malformed fee tags so checkout fails closed.
pub fn parse_event_market_roster(event: &Event) -> Result<EventMarketRoster, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET}, got {}",
            event.kind.as_u16()
        ));
    }
    let organizer_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;

    let v2_marker = tag_lists(event, "event_market")
        .into_iter()
        .find(|vals| vals.first().map(|v| v.trim()) == Some("2"));
    let protocol_version = if v2_marker.is_some() { 2 } else { 1 };

    // On v2 rosters, `event.content` MUST be empty (`""`), and `shipping_option` / `p` tags
    // are strictly forbidden (merchants must be declared via 4-element `merchant` tags).
    let description = if protocol_version >= 2 {
        if !event.content.is_empty() {
            return Err("Open Markets v2 kind 30409 content must be empty".to_string());
        }
        if event.tags.iter().any(|t| t.kind() == "shipping_option") {
            return Err(
                "Open Markets v2 kind 30409 roster must not contain 'shipping_option' tags"
                    .to_string(),
            );
        }
        if event.tags.iter().any(|t| t.kind() == "p") {
            return Err(
                "Open Markets v2 kind 30409 roster must use 4-element 'merchant' tags instead of 'p' tags"
                    .to_string(),
            );
        }
        None
    } else {
        Some(event.content.clone()).filter(|s| !s.trim().is_empty())
    };

    // Validate schedule coordinate belongs to the same organizer (31922 / 31923 / 31924).
    let schedule_coordinate = tag_values(event, "a").into_iter().find_map(|coord| {
        let (k, pk, d) = parse_coord_parts(&coord)?;
        if matches!(k, 31922..=31924) && pk == organizer_pubkey {
            Some(format!("{k}:{pk}:{d}"))
        } else {
            None
        }
    });

    let inline_title = tag_value(event, "title")
        .or_else(|| tag_value(event, "name"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let title = match inline_title {
        Some(t) => t,
        None if protocol_version >= 2 && schedule_coordinate.is_some() => String::new(),
        None => return Err("Missing required 'title' tag".to_string()),
    };

    let mut merchants: Vec<EventRosterMerchant> = Vec::new();
    let mut seen_merchants: HashSet<String> = HashSet::new();

    if protocol_version >= 2 {
        // Strictly enforce v2 4-element merchant tags:
        // `["merchant", 64-hex pubkey, "merchant_present"|"organizer_handoff", non_empty_assignment]`
        for tag in event.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) != Some("merchant") {
                continue;
            }
            if slice.len() != 4 {
                return Err(format!(
                    "Open Markets v2 kind 30409 'merchant' tag must have exactly 4 elements [\"merchant\", pubkey, mode, assignment], found {}",
                    slice.len()
                ));
            }
            let norm = slice[1].trim().to_ascii_lowercase();
            if !is_hex_64(&norm) {
                return Err(format!(
                    "Malformed 64-hex merchant pubkey '{}' in v2 kind 30409 roster",
                    slice[1]
                ));
            }
            if !seen_merchants.insert(norm.clone()) {
                return Err(format!(
                    "Duplicate merchant pubkey '{norm}' in v2 kind 30409 roster"
                ));
            }
            let handoff_mode = EventPickupHandoffMode::from_str_strict(&slice[2]).ok_or_else(|| {
                format!(
                    "Invalid v2 kind 30409 merchant handoff mode '{}' (expected 'merchant_present' or 'organizer_handoff')",
                    slice[2]
                )
            })?;
            if norm == organizer_pubkey && handoff_mode == EventPickupHandoffMode::OrganizerHandoff
            {
                return Err(
                    "Self-selling organizer cannot use organizer_handoff mode (must be merchant_present)"
                        .to_string(),
                );
            }
            let assignment = slice[3].trim();
            if assignment.is_empty()
                || assignment.len() > 120
                || assignment.chars().any(|c| c.is_control())
            {
                return Err(
                    "Open Markets v2 kind 30409 'merchant' tag requires a non-empty assignment label (<= 120 bytes, no control chars)"
                        .to_string(),
                );
            }
            merchants.push(EventRosterMerchant {
                pubkey: norm,
                handoff_mode,
                assignment_label: Some(assignment.to_string()),
            });
        }
    } else {
        // Legacy v1 structured merchant tags + `p` fallback.
        for vals in tag_lists(event, "merchant") {
            let Some(raw_pk) = vals.first() else {
                continue;
            };
            let norm = raw_pk.trim().to_ascii_lowercase();
            if !is_hex_64(&norm) || !seen_merchants.insert(norm.clone()) {
                continue;
            }
            let (mode_str, label_slot) = match vals.get(1).map(|s| s.trim()) {
                Some(s) if s.starts_with("wss://") || s.starts_with("ws://") => {
                    (vals.get(2).map(|v| v.trim()), vals.get(3))
                }
                other => (other, vals.get(2)),
            };
            let handoff_mode = mode_str
                .map(EventPickupHandoffMode::from_str_lossy)
                .unwrap_or_default();
            let assignment_label = label_slot
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            merchants.push(EventRosterMerchant {
                pubkey: norm,
                handoff_mode,
                assignment_label,
            });
        }

        // Legacy v1 `p` tags (additive fallback ONLY on v1 rosters)
        for pk in tag_values(event, "p") {
            let norm = pk.trim().to_ascii_lowercase();
            if is_hex_64(&norm) && seen_merchants.insert(norm.clone()) {
                merchants.push(EventRosterMerchant {
                    pubkey: norm,
                    handoff_mode: EventPickupHandoffMode::MerchantPresent,
                    assignment_label: None,
                });
            }
        }
    }

    let merchant_pubkeys: Vec<String> = merchants.iter().map(|m| m.pubkey.clone()).collect();

    let banner = tag_value(event, "image")
        .or_else(|| tag_value(event, "banner"))
        .filter(|u| is_valid_http_url(u.trim()));

    let status = if protocol_version >= 2 {
        let raw_v2 = v2_marker
            .as_ref()
            .and_then(|vals| vals.get(1))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let raw_status_tag = tag_value(event, "status");
        let parsed_v2 = match raw_v2 {
            Some(s) => Some(EventMarketStatus::from_str_v2(s).ok_or_else(|| {
                format!("Invalid Open Markets v2 kind 30409 status '{s}' (expected 'open' or 'closed')")
            })?),
            None => None,
        };
        if let Some(ref st) = raw_status_tag {
            let parsed_tag = EventMarketStatus::from_str_v2(st).ok_or_else(|| {
                format!("Invalid kind 30409 status tag '{st}' (expected 'open' or 'closed')")
            })?;
            if let Some(v2_st) = parsed_v2
                && v2_st != parsed_tag
            {
                return Err(format!(
                    "Conflicting event_market status ('{}') and status tag ('{}')",
                    v2_st.as_str(),
                    parsed_tag.as_str()
                ));
            }
            parsed_tag
        } else {
            parsed_v2.unwrap_or_default()
        }
    } else {
        tag_value(event, "status")
            .map(|s| EventMarketStatus::from_str_lossy(&s))
            .unwrap_or_default()
    };

    let prev_event_id = tag_value(event, "prev")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_hex_64(s));

    let (organizer_fee, organizer_fee_malformed) = match parse_organizer_fee_tag(event) {
        Ok(fee) => (fee, false),
        Err(_) => (None, true),
    };
    let coordinate = format!("{KIND_EVENT_MARKET}:{organizer_pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_EVENT_MARKET, &organizer_pubkey, &d_tag).unwrap_or_default();

    Ok(EventMarketRoster {
        d_tag,
        event_id: event.id.to_hex().to_ascii_lowercase(),
        organizer_pubkey,
        coordinate,
        naddr,
        created_at: event.created_at.as_secs(),
        title,
        summary: tag_value(event, "summary").filter(|s| !s.trim().is_empty()),
        description,
        banner,
        schedule_coordinate,
        merchant_pubkeys,
        merchants,
        pickup_instructions: tag_value(event, "pickup")
            .or_else(|| tag_value(event, "pickup_instructions"))
            .filter(|s| !s.trim().is_empty()),
        location: tag_value(event, "location").filter(|s| !s.trim().is_empty()),
        geohash: tag_value(event, "g").filter(|s| !s.trim().is_empty()),
        status,
        tags: tag_values(event, "t"),
        protocol_version,
        prev_event_id,
        organizer_fee,
        organizer_fee_malformed,
    })
}

fn roster_prev_has_cycle<'a>(
    start_id: &'a str,
    prev_by_id: &HashMap<&'a str, Option<String>>,
) -> bool {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut cur = start_id;
    while let Some(Some(prev)) = prev_by_id.get(cur) {
        if prev == start_id || !visited.insert(cur) {
            return true;
        }
        if let Some((&next_key, _)) = prev_by_id.get_key_value(prev.as_str()) {
            cur = next_key;
        } else {
            break;
        }
    }
    false
}

/// Reduce ALL fetched `kind 30409` revisions for a single Event Market coordinate
/// BEFORE parsing:
/// 1. Deduplicates by `event.id` and verifies Schnorr signatures (`event.verify()`).
/// 2. Drops NIP-40 expired revisions.
/// 3. Applies same-author NIP-09 `kind 5` deletions (`deletion_index`).
/// 4. Detects `prev`-lineage self-references, cycles (`Malformed`), and concurrent
///    live `prev` forks (`Conflicting { tip_ids }`).
/// 5. Parses ONLY the single winning revision via [`parse_event_market_roster`].
pub fn reduce_event_market_roster_revisions(
    raw_events: &[Event],
    deletion_index: &ProductDeletionIndex,
    now_secs: u64,
) -> EventMarketRosterReduction {
    let mut unique: HashMap<String, &Event> = HashMap::new();
    let mut had_any_valid = false;
    let mut had_deleted = false;

    for ev in raw_events {
        if ev.kind.as_u16() != KIND_EVENT_MARKET {
            continue;
        }
        if ev.verify().is_err() || is_event_expired_at(ev, now_secs) {
            continue;
        }
        let Some(d_tag) = tag_value(ev, "d").filter(|s| !s.is_empty()) else {
            continue;
        };
        let author = ev.pubkey.to_hex().to_ascii_lowercase();
        let coord = format!("{KIND_EVENT_MARKET}:{author}:{d_tag}");
        let eid = ev.id.to_hex().to_ascii_lowercase();
        had_any_valid = true;
        if deletion_index.is_deleted(&DeletionCandidate {
            event_id: eid.clone(),
            author_pubkey: author,
            coordinate: Some(coord),
            created_at: ev.created_at.as_secs(),
        }) {
            had_deleted = true;
            continue;
        }
        unique.entry(eid).or_insert(ev);
    }

    if unique.is_empty() {
        return if had_any_valid && had_deleted {
            EventMarketRosterReduction::Deleted
        } else {
            EventMarketRosterReduction::Missing
        };
    }

    let mut live: Vec<(String, &Event)> = unique.into_iter().collect();
    live.sort_compact_by(|(a_id, a_ev), (b_id, b_ev)| {
        (b_ev.created_at.as_secs(), a_id.as_str()).cmp(&(a_ev.created_at.as_secs(), b_id.as_str()))
    });

    let mut prev_by_id: HashMap<&str, Option<String>> = HashMap::with_capacity(live.len());
    let mut any_prev = false;
    for (eid, ev) in &live {
        let prev = match tag_value(ev, "prev") {
            Some(raw) if !raw.trim().is_empty() => {
                let norm = raw.trim().to_ascii_lowercase();
                if !is_hex_64(&norm) {
                    return EventMarketRosterReduction::Malformed {
                        reason: format!("Roster revision {eid} carries malformed prev tag '{raw}'"),
                    };
                }
                if norm == *eid {
                    return EventMarketRosterReduction::Malformed {
                        reason: format!("Roster revision {eid} references itself in prev tag"),
                    };
                }
                any_prev = true;
                Some(norm)
            }
            _ => None,
        };
        prev_by_id.insert(eid.as_str(), prev);
    }

    let winner = if any_prev {
        for (eid, _) in &live {
            if roster_prev_has_cycle(eid.as_str(), &prev_by_id) {
                return EventMarketRosterReduction::Malformed {
                    reason: format!("Cycle detected in kind 30409 prev lineage at {eid}"),
                };
            }
        }
        let superseded: HashSet<&str> = prev_by_id
            .values()
            .filter_map(|p| p.as_deref())
            .collect();
        let mut tips: Vec<(&str, &Event)> = live
            .iter()
            .filter(|(eid, _)| !superseded.contains(eid.as_str()))
            .map(|(eid, ev)| (eid.as_str(), *ev))
            .collect();
        tips.sort_compact_by(|(a, _), (b, _)| a.cmp(b));
        if tips.len() > 1 {
            return EventMarketRosterReduction::Conflicting {
                tip_ids: tips.into_iter().map(|(id, _)| id.to_string()).collect(),
            };
        }
        tips.into_iter().next().map(|(_, ev)| ev)
    } else {
        // Pure NIP-01 addressable replacement without prev tags: newest `(created_at, Reverse(id))`.
        live.first().map(|(_, ev)| *ev)
    };

    let Some(win_ev) = winner else {
        return EventMarketRosterReduction::Missing;
    };
    match parse_event_market_roster(win_ev) {
        Ok(roster) => EventMarketRosterReduction::Live(Box::new(roster)),
        Err(reason) => EventMarketRosterReduction::Malformed { reason },
    }
}

/// Group fetched `kind 30409` events by canonical coordinate and reduce every
/// coordinate's revision history BEFORE parsing.
pub fn reduce_event_market_rosters_by_coord(
    raw_events: &[Event],
    deletion_index: &ProductDeletionIndex,
    now_secs: u64,
) -> HashMap<String, EventMarketRosterReduction> {
    let mut grouped: HashMap<String, Vec<Event>> = HashMap::new();
    for ev in raw_events {
        if ev.kind.as_u16() != KIND_EVENT_MARKET {
            continue;
        }
        let Some(d_tag) = tag_value(ev, "d").filter(|s| !s.is_empty()) else {
            continue;
        };
        let coord = format!(
            "{KIND_EVENT_MARKET}:{}:{d_tag}",
            ev.pubkey.to_hex().to_ascii_lowercase()
        );
        grouped.entry(coord).or_default().push(ev.clone());
    }
    grouped
        .into_iter()
        .map(|(coord, evs)| {
            (
                coord,
                reduce_event_market_roster_revisions(&evs, deletion_index, now_secs),
            )
        })
        .collect()
}

/// Record of a malformed organizer-authored `kind 3841` event targeting a market
/// (and optionally a specific merchant), preserved so DAG reduction fails closed
/// with [`EventAuthReductionState::Malformed`] instead of silently dropping it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MalformedEventAuthNotice {
    pub event_id: String,
    pub author_pubkey: String,
    pub market_coordinate: String,
    pub merchant_pubkey: Option<String>,
    pub reason: String,
}

/// Parse an Event Market Merchant Authorization (`kind 3841`) into a full v2/v1
/// [`EventMarketAuthTransition`].
pub fn parse_event_market_auth_v2(event: &Event) -> Result<EventMarketAuthTransition, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_AUTH {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET_AUTH}, got {}",
            event.kind.as_u16()
        ));
    }

    let (market_coordinate, market_organizer_pubkey) = tag_values(event, "a")
        .into_iter()
        .find_map(|c| {
            let (k, pk, d) = parse_coord_parts(&c)?;
            if k == KIND_EVENT_MARKET {
                Some((format!("{k}:{pk}:{d}"), pk))
            } else {
                None
            }
        })
        .ok_or("Missing valid 30409 market coordinate 'a' tag")?;

    let has_v2_marker = tag_lists(event, WIRE_TAG_OPENMARKETS).iter().any(|vals| {
        vals.first().map(|s| s.trim()) == Some("event-market-auth")
            && vals.get(1).map(|s| s.trim()) == Some("1")
    });
    let seq_raw = tag_value(event, "seq");
    let seq = match seq_raw.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(
            s.parse::<u64>()
                .map_err(|_| format!("Invalid seq integer '{s}'"))?,
        ),
        Some(_) => return Err("Empty seq tag on kind 3841 authorization".to_string()),
        None => None,
    };

    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let is_v2 = has_v2_marker
        || seq.is_some()
        || !tag_values(event, "auth_parent").is_empty()
        || !tag_lists(event, "repair").is_empty();

    let state = if is_v2 {
        match tag_value(event, "state").as_deref().map(str::trim) {
            Some("active") => EventMarketAuthState::Active,
            Some("revoked") => EventMarketAuthState::Revoked,
            Some(other) => {
                return Err(format!(
                    "Unsupported v2 event market auth state '{other}' (expected 'active' or 'revoked')"
                ));
            }
            None => return Err("Missing required 'state' tag on v2 kind 3841 authorization".into()),
        }
    } else {
        match tag_value(event, "state")
            .or_else(|| tag_value(event, "status"))
            .as_deref()
            .map(str::trim)
        {
            Some("revoked") | Some("inactive") | Some("declined") => EventMarketAuthState::Revoked,
            Some("active") | None => EventMarketAuthState::Active,
            Some(other) => return Err(format!("Unsupported event market auth state '{other}'")),
        }
    };

    if is_v2 && seq.is_none() {
        return Err("Missing required 'seq' tag on v2 kind 3841 authorization".to_string());
    }

    let merchant_pubkey = if is_v2 {
        let p_vals: Vec<String> = tag_values(event, "p")
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        if p_vals.len() != 1 || !is_hex_64(&p_vals[0]) {
            return Err(format!(
                "v2 kind 3841 authorization must have exactly 1 valid 64-hex merchant 'p' tag (found {})",
                p_vals.len()
            ));
        }
        p_vals.into_iter().next().unwrap()
    } else {
        author_pubkey.clone()
    };

    let mut parents = Vec::new();
    for raw_parent in tag_values(event, "auth_parent") {
        let norm = raw_parent.trim().to_ascii_lowercase();
        if !is_hex_64(&norm) {
            return Err(format!("Invalid auth_parent event id '{raw_parent}'"));
        }
        if !parents.contains(&norm) {
            parents.push(norm);
        }
    }

    let mut repairs = Vec::new();
    let mut seen_repair_pairs: HashSet<(String, String)> = HashSet::new();
    for vals in tag_lists(event, "repair") {
        if vals.len() != 2 {
            return Err(format!(
                "repair tag must have 3 elements [\"repair\", deletion_id, target_id], found {}",
                vals.len() + 1
            ));
        }
        let del_id = vals
            .first()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| is_hex_64(s))
            .ok_or("Malformed repair tag deletion event id")?;
        let target_id = vals
            .get(1)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| is_hex_64(s))
            .ok_or("Malformed repair tag target event id")?;
        if del_id == target_id {
            return Err("repair deletion_event_id and target_event_id cannot be equal".to_string());
        }
        if !seen_repair_pairs.insert((del_id.clone(), target_id.clone())) {
            return Err("Duplicate 'repair' (deletion_id, target_id) pair on kind 3841 authorization".to_string());
        }
        repairs.push(EventAuthRepairRef {
            deletion_event_id: del_id,
            target_event_id: target_id,
        });
    }

    Ok(EventMarketAuthTransition {
        event_id: event.id.to_hex().to_ascii_lowercase(),
        author_pubkey,
        market_coordinate,
        market_organizer_pubkey,
        merchant_pubkey,
        state,
        seq,
        parents,
        repairs,
        created_at: event.created_at.as_secs(),
        is_v2,
    })
}

/// Classify a verified `kind 3841` event into either a valid [`EventMarketAuthTransition`]
/// or a [`MalformedEventAuthNotice`] so callers never silently drop malformed organizer
/// transitions. Returns `None` if the event is not kind 3841 or lacks any valid 30409
/// `a` tag.
pub fn classify_event_market_auth_event(
    event: &Event,
) -> Option<Result<EventMarketAuthTransition, MalformedEventAuthNotice>> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_AUTH {
        return None;
    }
    match parse_event_market_auth_v2(event) {
        Ok(t) => Some(Ok(t)),
        Err(reason) => {
            let market_coordinate = tag_values(event, "a").into_iter().find_map(|c| {
                let (k, pk, d) = parse_coord_parts(&c)?;
                (k == KIND_EVENT_MARKET).then(|| format!("{k}:{pk}:{d}"))
            })?;
            let merchant_pubkey = tag_value(event, "p")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| is_hex_64(s));
            Some(Err(MalformedEventAuthNotice {
                event_id: event.id.to_hex().to_ascii_lowercase(),
                author_pubkey: event.pubkey.to_hex().to_ascii_lowercase(),
                market_coordinate,
                merchant_pubkey,
                reason,
            }))
        }
    }
}

/// Legacy single-record parser for `kind 3841` merchant authorizations.
pub fn parse_event_market_auth(event: &Event) -> Result<EventMarketAuth, String> {
    let transition = parse_event_market_auth_v2(event)?;
    Ok(EventMarketAuth {
        event_id: transition.event_id,
        merchant_pubkey: transition.merchant_pubkey,
        market_coordinate: transition.market_coordinate,
        state: transition.state,
        created_at: transition.created_at,
    })
}

fn descends_from(
    start_id: &str,
    target_id: &str,
    by_id: &HashMap<&str, &EventMarketAuthTransition>,
) -> bool {
    let mut stack = vec![start_id];
    let mut visited = HashSet::new();
    while let Some(curr) = stack.pop() {
        if !visited.insert(curr) {
            continue;
        }
        let Some(node) = by_id.get(curr) else {
            continue;
        };
        for parent in &node.parents {
            if parent == target_id {
                return true;
            }
            stack.push(parent.as_str());
        }
    }
    false
}

/// Collect verified organizer-authored NIP-09 `kind 5` deletion IDs explicitly
/// scoped to `(market_coordinate, merchant_pubkey)` via `["a", market]` + `["p", merchant]`
/// + valid 64-hex `["e", target_id]` tags (respecting `k` tag filtering when present).
pub fn collect_scoped_auth_deletion_ids_by_target(
    events: &[Event],
    organizer_pubkey: &str,
    market_coordinate: &str,
    merchant_pubkey: &str,
) -> HashMap<String, HashSet<String>> {
    let org_norm = organizer_pubkey.trim().to_ascii_lowercase();
    let merch_norm = merchant_pubkey.trim().to_ascii_lowercase();
    let Some(norm_market) = normalize_coordinate(market_coordinate) else {
        return HashMap::new();
    };
    let mut by_target: HashMap<String, HashSet<String>> = HashMap::new();
    for event in events {
        if event.kind.as_u16() != 5 || event.verify().is_err() {
            continue;
        }
        if event.pubkey.to_hex().to_ascii_lowercase() != org_norm {
            continue;
        }
        let Some(evidence) = super::parse_commerce_deletion(event) else {
            continue;
        };
        if !evidence.targeted_kinds.is_empty()
            && !evidence.targeted_kinds.contains(&KIND_EVENT_MARKET_AUTH)
        {
            continue;
        }
        let has_market = tag_values(event, "a")
            .into_iter()
            .filter_map(|c| normalize_coordinate(&c))
            .any(|c| c == norm_market);
        let has_merchant = tag_values(event, "p")
            .into_iter()
            .any(|p| p.trim().eq_ignore_ascii_case(&merch_norm));
        if !has_market || !has_merchant {
            continue;
        }
        for target_id in evidence.targeted_event_ids {
            by_target
                .entry(target_id)
                .or_default()
                .insert(evidence.deletion_event_id.clone());
        }
    }
    by_target
}

/// Fork-safe 8-state reducer for organizer-signed v2 `kind 3841` authorization DAGs
/// with full Kind-5 `deletion_event_id` verification, scoped `(market, merchant)`
/// deletion detection (`DeletedUnknown`), and fail-closed malformed notices.
#[allow(clippy::too_many_arguments)]
pub fn reduce_event_market_auth_dag_with_scoped_deletions(
    market_coordinate: &str,
    organizer_pubkey: &str,
    merchant_pubkey: &str,
    transitions: &[EventMarketAuthTransition],
    deleted_by_target_id: &HashMap<String, HashSet<String>>,
    scoped_deleted_by_target_id: &HashMap<String, HashSet<String>>,
    malformed_notices: &[MalformedEventAuthNotice],
) -> EventAuthReductionState {
    let norm_market = match normalize_coordinate(market_coordinate) {
        Some(c) => c,
        None => {
            return EventAuthReductionState::Malformed {
                reason: "Invalid market coordinate".to_string(),
            };
        }
    };
    let org_lower = organizer_pubkey.trim().to_ascii_lowercase();
    let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();

    // Fail closed if the organizer published any live malformed transition for this
    // merchant (or an ambiguous market-scoped malformed transition lacking a valid `p` tag).
    for notice in malformed_notices {
        if notice.author_pubkey == org_lower
            && notice.market_coordinate == norm_market
            && !deleted_by_target_id.contains_key(&notice.event_id)
            && notice
                .merchant_pubkey
                .as_deref()
                .is_none_or(|m| m == merch_lower)
        {
            return EventAuthReductionState::Malformed {
                reason: format!(
                    "Malformed organizer auth transition {}: {}",
                    notice.event_id, notice.reason
                ),
            };
        }
    }

    let relevant: Vec<&EventMarketAuthTransition> = transitions
        .iter()
        .filter(|t| {
            t.is_v2
                && t.market_coordinate == norm_market
                && t.author_pubkey == org_lower
                && t.merchant_pubkey == merch_lower
        })
        .collect();

    if relevant.is_empty() {
        if !scoped_deleted_by_target_id.is_empty() {
            return EventAuthReductionState::DeletedUnknown;
        }
        return EventAuthReductionState::Missing;
    }

    let mut by_id: HashMap<&str, &EventMarketAuthTransition> = HashMap::new();
    for t in &relevant {
        by_id.insert(t.event_id.as_str(), *t);
    }

    let mut missing_parents: Vec<String> = Vec::new();
    let mut children_by_parent: HashMap<&str, Vec<&str>> = HashMap::new();

    for t in &relevant {
        let Some(seq) = t.seq else {
            return EventAuthReductionState::Malformed {
                reason: format!("Transition {} is missing required seq tag", t.event_id),
            };
        };

        if t.parents.is_empty() {
            if seq != 0 {
                return EventAuthReductionState::Malformed {
                    reason: format!("Root authorization {} must have seq=0 (got {seq})", t.event_id),
                };
            }
        } else {
            let mut max_parent_seq: Option<u64> = None;
            for parent_id in &t.parents {
                if parent_id == &t.event_id {
                    return EventAuthReductionState::Malformed {
                        reason: format!("Transition {} references itself as auth_parent", t.event_id),
                    };
                }
                if let Some(parent) = by_id.get(parent_id.as_str()) {
                    let Some(p_seq) = parent.seq else {
                        return EventAuthReductionState::Malformed {
                            reason: format!("Parent {} missing seq tag", parent.event_id),
                        };
                    };
                    max_parent_seq = Some(max_parent_seq.map_or(p_seq, |m| m.max(p_seq)));
                    children_by_parent
                        .entry(parent_id.as_str())
                        .or_default()
                        .push(t.event_id.as_str());
                } else if !missing_parents.contains(parent_id) {
                    missing_parents.push(parent_id.clone());
                }
            }
            if let Some(max_p) = max_parent_seq
                && missing_parents.is_empty()
                && seq != max_p.saturating_add(1)
            {
                return EventAuthReductionState::Malformed {
                    reason: format!(
                        "Transition {} has seq={seq}, expected 1 + max(parent.seq) = {}",
                        t.event_id,
                        max_p.saturating_add(1)
                    ),
                };
            }
        }
    }

    if !missing_parents.is_empty() {
        let deleted_missing: Vec<String> = missing_parents
            .iter()
            .filter(|id| deleted_by_target_id.contains_key(*id))
            .cloned()
            .collect();
        if !deleted_missing.is_empty() {
            return EventAuthReductionState::Deleted {
                tip_ids: deleted_missing,
            };
        }
        missing_parents.sort();
        return EventAuthReductionState::MissingParent {
            missing_parent_ids: missing_parents,
        };
    }

    // Cycle check and repair descent validation
    for t in &relevant {
        if descends_from(&t.event_id, &t.event_id, &by_id) {
            return EventAuthReductionState::Malformed {
                reason: format!("Cycle detected involving transition {}", t.event_id),
            };
        }
        for rep in &t.repairs {
            if rep.target_event_id == t.event_id
                || !descends_from(&t.event_id, &rep.target_event_id, &by_id)
            {
                return EventAuthReductionState::Malformed {
                    reason: format!(
                        "Repair transition {} does not strictly descend from target {}",
                        t.event_id, rep.target_event_id
                    ),
                };
            }
        }
    }

    // Collect tips (nodes with no outgoing children)
    let mut tips: Vec<&EventMarketAuthTransition> = relevant
        .iter()
        .copied()
        .filter(|t| !children_by_parent.contains_key(t.event_id.as_str()))
        .collect();
    tips.sort_compact_by(|a, b| a.event_id.cmp(&b.event_id));

    let deleted_tips: Vec<String> = tips
        .iter()
        .filter(|t| deleted_by_target_id.contains_key(&t.event_id))
        .map(|t| t.event_id.clone())
        .collect();

    if !deleted_tips.is_empty() {
        if deleted_tips.len() == relevant.len() {
            return EventAuthReductionState::DeletedUnknown;
        }
        return EventAuthReductionState::Deleted {
            tip_ids: deleted_tips,
        };
    }

    // Check EVERY deleted ancestor against live descending repair transitions.
    let live_repairs: Vec<&EventAuthRepairRef> = relevant
        .iter()
        .filter(|t| !deleted_by_target_id.contains_key(&t.event_id))
        .flat_map(|t| t.repairs.iter())
        .collect();

    for t in &relevant {
        if let Some(actual_del_ids) = deleted_by_target_id.get(&t.event_id) {
            let is_repaired = if actual_del_ids.is_empty() {
                live_repairs.iter().any(|r| r.target_event_id == t.event_id)
            } else {
                actual_del_ids.iter().all(|del_id| {
                    live_repairs.iter().any(|r| {
                        r.target_event_id == t.event_id
                            && r.deletion_event_id.eq_ignore_ascii_case(del_id)
                    })
                })
            };
            if !is_repaired {
                return EventAuthReductionState::Deleted {
                    tip_ids: vec![t.event_id.clone()],
                };
            }
        }
    }

    // Any scoped deletion targeting an event ID missing from the observed DAG
    // cannot be repaired by a live descending transition and fails closed as Deleted.
    for target_id in scoped_deleted_by_target_id.keys() {
        if !by_id.contains_key(target_id.as_str()) {
            return EventAuthReductionState::Deleted {
                tip_ids: tips.iter().map(|t| t.event_id.clone()).collect(),
            };
        }
    }

    if tips.is_empty() {
        return EventAuthReductionState::DeletedUnknown;
    }

    if tips.len() > 1 {
        return EventAuthReductionState::Conflicting {
            tip_ids: tips.into_iter().map(|t| t.event_id.clone()).collect(),
        };
    }

    let tip = tips[0];
    let seq = tip.seq.unwrap_or(0);
    match tip.state {
        EventMarketAuthState::Active => EventAuthReductionState::Active {
            tip_id: tip.event_id.clone(),
            seq,
        },
        EventMarketAuthState::Revoked => EventAuthReductionState::Revoked {
            tip_id: tip.event_id.clone(),
            seq,
        },
    }
}

/// Fork-safe 8-state reducer for organizer-signed v2 `kind 3841` authorization DAGs
/// with full Kind-5 `deletion_event_id` verification and fail-closed malformed notices.
pub fn reduce_event_market_auth_dag_with_deletions(
    market_coordinate: &str,
    organizer_pubkey: &str,
    merchant_pubkey: &str,
    transitions: &[EventMarketAuthTransition],
    deleted_by_target_id: &HashMap<String, HashSet<String>>,
    malformed_notices: &[MalformedEventAuthNotice],
) -> EventAuthReductionState {
    let empty_scoped = HashMap::new();
    reduce_event_market_auth_dag_with_scoped_deletions(
        market_coordinate,
        organizer_pubkey,
        merchant_pubkey,
        transitions,
        deleted_by_target_id,
        &empty_scoped,
        malformed_notices,
    )
}

/// Fork-safe 8-state reducer for organizer-signed v2 `kind 3841` authorization DAGs.
/// For full `repair.deletion_event_id` matching and fail-closed malformed organizer
/// transitions, prefer [`reduce_event_market_auth_dag_with_deletions`] or
/// [`resolve_authorized_merchants_v2_from_events`].
pub fn reduce_event_market_auth_dag(
    market_coordinate: &str,
    organizer_pubkey: &str,
    merchant_pubkey: &str,
    transitions: &[EventMarketAuthTransition],
    deleted_event_ids: &HashSet<String>,
) -> EventAuthReductionState {
    let deleted_map: HashMap<String, HashSet<String>> = deleted_event_ids
        .iter()
        .map(|id| (id.trim().to_ascii_lowercase(), HashSet::new()))
        .collect();
    reduce_event_market_auth_dag_with_deletions(
        market_coordinate,
        organizer_pubkey,
        merchant_pubkey,
        transitions,
        &deleted_map,
        &[],
    )
}

/// Resolve all roster merchant authorizations directly from raw fetched `kind 3841`
/// and `kind 5` deletion events:
/// - Verifies event signatures (`event.verify()`), rejecting unauthenticated spam.
/// - Preserves malformed organizer-authored transitions as `EventAuthReductionState::Malformed`
///   instead of silently dropping them.
/// - Verifies `repair.deletion_event_id` strictly against real same-author Kind-5 deletions.
///
/// Returns `(valid_transitions, states_by_merchant_pubkey)`.
pub fn resolve_authorized_merchants_v2_from_events(
    roster: &EventMarketRoster,
    raw_auth_events: &[Event],
    raw_deletion_events: &[Event],
) -> (
    Vec<EventMarketAuthTransition>,
    HashMap<String, EventAuthReductionState>,
) {
    let deleted_by_target = collect_event_deletion_ids_by_target(
        raw_deletion_events,
        &roster.organizer_pubkey,
        Some(KIND_EVENT_MARKET_AUTH),
    );
    let mut seen_ids = HashSet::new();
    let mut transitions = Vec::new();
    let mut malformed_notices = Vec::new();
    let mut v1_deleted_ids = HashSet::new();

    if roster.protocol_version < 2 {
        for del_ev in raw_deletion_events {
            if del_ev.kind.as_u16() == 5
                && del_ev.verify().is_ok()
                && let Some(evid) = super::parse_commerce_deletion(del_ev)
            {
                for tid in evid.targeted_event_ids {
                    v1_deleted_ids.insert((evid.author_pubkey.clone(), tid));
                }
            }
        }
    }

    for ev in raw_auth_events {
        if ev.kind.as_u16() != KIND_EVENT_MARKET_AUTH || ev.verify().is_err() {
            continue;
        }
        let eid = ev.id.to_hex().to_ascii_lowercase();
        if !seen_ids.insert(eid) {
            continue;
        }
        match classify_event_market_auth_event(ev) {
            Some(Ok(t)) => transitions.push(t),
            Some(Err(notice)) => malformed_notices.push(notice),
            None => {}
        }
    }

    let mut results = HashMap::new();
    for pk in &roster.merchant_pubkeys {
        let scoped_deleted = collect_scoped_auth_deletion_ids_by_target(
            raw_deletion_events,
            &roster.organizer_pubkey,
            &roster.coordinate,
            pk,
        );
        let state = reduce_event_market_auth_dag_with_scoped_deletions(
            &roster.coordinate,
            &roster.organizer_pubkey,
            pk,
            &transitions,
            &deleted_by_target,
            &scoped_deleted,
            &malformed_notices,
        );
        if roster.protocol_version < 2 && matches!(state, EventAuthReductionState::Missing) {
            let latest_v1 = transitions
                .iter()
                .filter(|t| {
                    !t.is_v2
                        && t.market_coordinate == roster.coordinate
                        && t.merchant_pubkey == *pk
                        && !v1_deleted_ids.contains(&(t.author_pubkey.clone(), t.event_id.clone()))
                })
                .max_by_key(|t| (t.created_at, std::cmp::Reverse(t.event_id.clone())));
            if let Some(v1) = latest_v1 {
                let mapped = match v1.state {
                    EventMarketAuthState::Active => EventAuthReductionState::Active {
                        tip_id: v1.event_id.clone(),
                        seq: 0,
                    },
                    EventMarketAuthState::Revoked => EventAuthReductionState::Revoked {
                        tip_id: v1.event_id.clone(),
                        seq: 0,
                    },
                };
                results.insert(pk.clone(), mapped);
                continue;
            }
        }
        results.insert(pk.clone(), state);
    }
    (transitions, results)
}

/// Resolve the set of merchants authorized via v2 organizer-signed `kind 3841`
/// DAG transitions. Legacy v1 merchant-signed `3841` fallback is strictly
/// restricted to v1 rosters (`roster.protocol_version < 2`); v2 rosters require
/// real organizer-signed `seq=0` DAG grants for EVERY merchant (including a
/// self-selling organizer).
pub fn resolve_authorized_merchants_v2(
    roster: &EventMarketRoster,
    transitions: &[EventMarketAuthTransition],
    deleted_event_ids: &HashSet<String>,
) -> HashMap<String, EventAuthReductionState> {
    let mut results = HashMap::new();
    for pk in &roster.merchant_pubkeys {
        let state = reduce_event_market_auth_dag(
            &roster.coordinate,
            &roster.organizer_pubkey,
            pk,
            transitions,
            deleted_event_ids,
        );
        if roster.protocol_version < 2 && matches!(state, EventAuthReductionState::Missing) {
            // Legacy v1 fallback ONLY on v1 rosters: latest merchant-signed 3841 for this market
            let latest_v1 = transitions
                .iter()
                .filter(|t| {
                    !t.is_v2
                        && t.market_coordinate == roster.coordinate
                        && t.merchant_pubkey == *pk
                        && !deleted_event_ids.contains(&t.event_id)
                })
                .max_by_key(|t| t.created_at);
            if let Some(v1) = latest_v1 {
                let mapped = match v1.state {
                    EventMarketAuthState::Active => EventAuthReductionState::Active {
                        tip_id: v1.event_id.clone(),
                        seq: 0,
                    },
                    EventMarketAuthState::Revoked => EventAuthReductionState::Revoked {
                        tip_id: v1.event_id.clone(),
                        seq: 0,
                    },
                };
                results.insert(pk.clone(), mapped);
                continue;
            }
        }
        results.insert(pk.clone(), state);
    }
    results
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

fn parse_stock_pool_tag(
    event: &Event,
    expected_organizer_pubkey: &str,
) -> Result<Option<EventStockPool>, String> {
    let tags = tag_lists(event, WIRE_TAG_STOCK_POOL);
    if tags.is_empty() {
        return Ok(None);
    }
    if tags.len() > 1 {
        return Err("Duplicate stock_pool tags on kind 30410 assignment".to_string());
    }
    let vals = &tags[0];
    if vals.len() != 5 && vals.len() != 6 {
        return Err(format!(
            "Invalid stock_pool tag element count (expected 6 or 7, got {})",
            vals.len() + 1
        ));
    }
    if vals.first().map(|s| s.trim()) != Some("1") {
        return Err("Unsupported stock_pool tag version".to_string());
    }
    let state = vals
        .get(1)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "active" | "disabled" | "closed" | "removed"))
        .ok_or("Invalid stock_pool state")?;
    let pool_id = vals
        .get(2)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("Missing stock_pool pool_id")?;
    let organizer_pubkey = vals
        .get(3)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_hex_64(s))
        .ok_or("Malformed stock_pool organizer_pubkey")?;
    if organizer_pubkey != expected_organizer_pubkey {
        return Err("stock_pool organizer_pubkey does not match market organizer".to_string());
    }
    let quantity = vals
        .get(4)
        .ok_or("Missing stock_pool quantity")?
        .trim()
        .parse::<u32>()
        .map_err(|_| "Invalid stock_pool quantity".to_string())?;
    let imported_quantity = match vals.get(5).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| "Invalid stock_pool imported_quantity".to_string())?,
        None => 0,
    };
    if imported_quantity > quantity && state == "active" {
        return Err("stock_pool imported_quantity cannot exceed pool quantity".to_string());
    }
    Ok(Some(EventStockPool {
        state,
        pool_id,
        organizer_pubkey,
        quantity,
        imported_quantity,
    }))
}

/// Parse an Event Market Occurrence Product Assignment (`kind 30410`), enforcing
/// Open Markets v2 security & integrity invariants:
/// - Strict merchant authorship (`event.pubkey == product_merchant`; prevents organizer spoofing!)
/// - Deterministic `d`-tag hash (`sha256(compact_json([market, occurrence, product]))`)
/// - Empty `event.content` (`""`)
/// - Strict `state`, `inventory`, and optional `stock_pool` validation.
pub fn parse_event_market_assignment(event: &Event) -> Result<EventMarketAssignment, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_ASSIGNMENT {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET_ASSIGNMENT}, got {}",
            event.kind.as_u16()
        ));
    }
    if !event.content.is_empty() {
        return Err("kind 30410 assignment content must be empty".to_string());
    }
    let d_tag = tag_value(event, "d").ok_or("Missing 'd' tag")?;
    let a_tags = tag_values(event, "a");

    let (market_coordinate, market_org) = a_tags
        .iter()
        .find_map(|c| {
            let (k, pk, d) = parse_coord_parts(c)?;
            (k == KIND_EVENT_MARKET).then(|| (format!("{k}:{pk}:{d}"), pk))
        })
        .ok_or("Missing 30409 market coordinate")?;
    let (occurrence_coordinate, occ_org) = a_tags
        .iter()
        .find_map(|c| {
            let (k, pk, d) = parse_coord_parts(c)?;
            matches!(k, 31922 | 31923).then(|| (format!("{k}:{pk}:{d}"), pk))
        })
        .ok_or("Missing NIP-52 occurrence coordinate")?;
    let (product_coordinate, product_merchant) = a_tags
        .iter()
        .find_map(|c| {
            let (k, pk, d) = parse_coord_parts(c)?;
            (k == 30402).then(|| (format!("{k}:{pk}:{d}"), pk))
        })
        .ok_or("Missing 30402 product coordinate")?;

    if market_org != occ_org {
        return Err("Occurrence organizer does not match market organizer".to_string());
    }

    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    if author_pubkey != product_merchant {
        return Err(
            "kind 30410 assignment must be authored by the product merchant (organizer spoofing disallowed)"
                .to_string(),
        );
    }

    let expected_d_tag = compute_event_assignment_d_tag(
        &market_coordinate,
        &occurrence_coordinate,
        &product_coordinate,
    );
    if d_tag != expected_d_tag {
        return Err(format!(
            "kind 30410 d-tag mismatch: expected deterministic hash '{expected_d_tag}', got '{d_tag}'"
        ));
    }

    let is_v2 = tag_lists(event, WIRE_TAG_OPENMARKETS).iter().any(|vals| {
        vals.first().map(|s| s.trim()) == Some("event-market-assignment")
            && vals.get(1).map(|s| s.trim()) == Some("1")
    });

    let state = match tag_value(event, "state").as_deref().map(str::trim) {
        Some("active") => EventAssignmentState::Active,
        Some("removed") => EventAssignmentState::Removed,
        None if !is_v2 => EventAssignmentState::Active,
        other => {
            return Err(format!(
                "Invalid kind 30410 assignment state {:?} (expected 'active' or 'removed')",
                other
            ));
        }
    };

    // v2 shape: ["inventory", "tracked", "<qty>"] or ["inventory", "untracked"]
    // v1 fallback: ["inventory", "tracked"] + ["quantity", "<qty>"]
    let inventory = if let Some(inv_vals) = tag_lists(event, "inventory").into_iter().next() {
        match inv_vals.first().map(|s| s.trim()) {
            Some("tracked") => {
                let qty_opt = inv_vals
                    .get(1)
                    .map(|v| v.trim().parse::<u32>())
                    .transpose()
                    .map_err(|_| "Invalid tracked inventory quantity on kind 30410".to_string())?
                    .or_else(|| {
                        tag_value(event, "quantity")
                            .or_else(|| tag_value(event, "stock"))
                            .and_then(|v| v.trim().parse::<u32>().ok())
                    });
                let qty = match qty_opt {
                    Some(q) => q,
                    None if state == EventAssignmentState::Removed => 0,
                    None => {
                        return Err(
                            "Tracked kind 30410 inventory requires an integer quantity".to_string(),
                        );
                    }
                };
                EventAssignmentInventory::Tracked(qty)
            }
            Some("untracked") => EventAssignmentInventory::Untracked,
            other => {
                return Err(format!(
                    "Invalid kind 30410 inventory mode {:?}",
                    other
                ));
            }
        }
    } else if let Some(raw_qty) = tag_value(event, "quantity") {
        let qty = raw_qty
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("Invalid kind 30410 quantity '{raw_qty}'"))?;
        EventAssignmentInventory::Tracked(qty)
    } else {
        EventAssignmentInventory::Untracked
    };

    let mut fulfillment_methods: Vec<EventFulfillmentMethod> = Vec::new();
    for raw in tag_values(event, "fulfillment") {
        if let Some(m) = EventFulfillmentMethod::from_str_lossy(&raw) {
            if !fulfillment_methods.contains(&m) {
                fulfillment_methods.push(m);
            }
        } else if is_v2 {
            return Err(format!("Unknown kind 30410 fulfillment method '{raw}'"));
        }
    }
    match state {
        EventAssignmentState::Active => {
            if fulfillment_methods.is_empty() {
                return Err(
                    "Active kind 30410 assignment must declare at least one 'fulfillment' tag"
                        .to_string(),
                );
            }
        }
        EventAssignmentState::Removed => {
            if !fulfillment_methods.is_empty() {
                return Err(
                    "Removed kind 30410 assignment must not declare 'fulfillment' tags".to_string(),
                );
            }
            if let EventAssignmentInventory::Tracked(qty) = inventory
                && qty > 0
            {
                return Err(format!(
                    "Removed kind 30410 assignment must declare tracked quantity 0 (got {qty})"
                ));
            }
        }
    }

    let stock_pool = parse_stock_pool_tag(event, &market_org)?;
    let coordinate = format!("{KIND_EVENT_MARKET_ASSIGNMENT}:{author_pubkey}:{d_tag}");
    Ok(EventMarketAssignment {
        d_tag,
        event_id: event.id.to_hex().to_ascii_lowercase(),
        coordinate,
        created_at: event.created_at.as_secs(),
        author_pubkey,
        merchant_pubkey: product_merchant,
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        state,
        inventory,
        fulfillment_methods,
        stock_pool,
        is_v2,
    })
}

/// Full Open Markets v2 product-assignment eligibility validator including listing
/// visibility/status, price integrity, stock bounds, optional stock-pool rules,
/// and merchant roster handoff mode (`OrganizerHandoff` vs `MerchantPresent`).
#[allow(clippy::too_many_arguments)]
pub fn is_assignment_product_suitable_for_handoff(
    product_type: &str,
    is_digital: bool,
    listing_status: ListingStatus,
    price_evidence_malformed: bool,
    product_stock: Option<u32>,
    parent_is_variable: bool,
    inventory: EventAssignmentInventory,
    fulfillment_methods: &[EventFulfillmentMethod],
    stock_pool: Option<&EventStockPool>,
    handoff_mode: Option<EventPickupHandoffMode>,
) -> Result<(), String> {
    is_assignment_product_suitable_full(
        product_type,
        is_digital,
        listing_status,
        price_evidence_malformed,
        product_stock,
        parent_is_variable,
        inventory,
        fulfillment_methods,
        stock_pool,
    )?;
    let active_pool = stock_pool.filter(|p| p.state.eq_ignore_ascii_case("active"));
    match handoff_mode {
        Some(EventPickupHandoffMode::OrganizerHandoff) => {
            if !is_digital {
                let Some(pool) = active_pool else {
                    return Err(
                        "Organizer-handoff assignments require an active organizer stock pool."
                            .to_string(),
                    );
                };
                if pool.quantity.saturating_sub(pool.imported_quantity) == 0 {
                    return Err(
                        "Organizer-handoff stock pool has no remaining capacity.".to_string(),
                    );
                }
                if !matches!(inventory, EventAssignmentInventory::Tracked(_)) {
                    return Err(
                        "Organizer-handoff assignments require tracked event inventory."
                            .to_string(),
                    );
                }
            }
        }
        Some(EventPickupHandoffMode::MerchantPresent) if active_pool.is_some() => {
            return Err(
                "Merchant-present assignments cannot declare an active organizer stock pool."
                    .to_string(),
            );
        }
        Some(EventPickupHandoffMode::MerchantPresent) | None => {}
    }
    Ok(())
}

/// Full Open Markets v2 product-assignment eligibility validator including listing
/// visibility/status, price integrity, stock bounds, and optional stock-pool rules.
#[allow(clippy::too_many_arguments)]
pub fn is_assignment_product_suitable_full(
    product_type: &str,
    is_digital: bool,
    listing_status: ListingStatus,
    price_evidence_malformed: bool,
    product_stock: Option<u32>,
    parent_is_variable: bool,
    inventory: EventAssignmentInventory,
    fulfillment_methods: &[EventFulfillmentMethod],
    stock_pool: Option<&EventStockPool>,
) -> Result<(), String> {
    if price_evidence_malformed {
        return Err("Listings with malformed price metadata cannot be assigned to an event.".into());
    }
    if !listing_status.is_purchasable() {
        return Err(format!(
            "Listing status '{}' is not eligible for event assignment (must be active or pre-order, not hidden/sold/out-of-stock).",
            listing_status.badge_label().unwrap_or("unavailable")
        ));
    }
    is_assignment_product_suitable(
        product_type,
        is_digital,
        product_stock,
        parent_is_variable,
        inventory,
        fulfillment_methods,
    )?;
    if let Some(pool) = stock_pool
        && pool.state.eq_ignore_ascii_case("active")
    {
        if is_digital {
            return Err("Digital listings cannot use a physical event stock pool.".to_string());
        }
        if pool.quantity == 0 {
            return Err("Active event stock pool must declare positive quantity.".to_string());
        }
        if pool.quantity.saturating_sub(pool.imported_quantity) == 0 {
            return Err("Active event stock pool has no remaining capacity.".to_string());
        }
        if let EventAssignmentInventory::Tracked(qty) = inventory
            && qty > pool.quantity
        {
            return Err(format!(
                "Assigned tracked quantity ({qty}) exceeds stock pool quantity ({}).",
                pool.quantity
            ));
        }
    }
    Ok(())
}

/// Validate Open Markets v2 product-assignment eligibility invariants before
/// publishing or admitting a `kind 30410` assignment.
pub fn is_assignment_product_suitable(
    product_type: &str,
    is_digital: bool,
    product_stock: Option<u32>,
    parent_is_variable: bool,
    inventory: EventAssignmentInventory,
    fulfillment_methods: &[EventFulfillmentMethod],
) -> Result<(), String> {
    let ptype = product_type.trim().to_ascii_lowercase();
    if ptype == "variable" {
        return Err(
            "Variable parent listings cannot be assigned directly; assign individual child variations."
                .to_string(),
        );
    }
    if ptype == "variation" && !parent_is_variable {
        return Err(
            "Variation listing must belong to a same-author variable parent listing.".to_string(),
        );
    }
    if product_stock == Some(0) {
        return Err("Out-of-stock listings (stock = 0) cannot be assigned to an event.".to_string());
    }

    match inventory {
        EventAssignmentInventory::Tracked(qty) => {
            if qty == 0 {
                return Err(
                    "Tracked event inventory must be at least 1 for active assignments."
                        .to_string(),
                );
            }
            match product_stock {
                Some(stock) if stock >= qty => {}
                Some(stock) => {
                    return Err(format!(
                        "Assigned tracked quantity ({qty}) exceeds product stock ({stock})."
                    ));
                }
                None => {
                    return Err(
                        "Tracked event inventory requires the listing to declare finite stock."
                            .to_string(),
                    );
                }
            }
        }
        EventAssignmentInventory::Untracked => {
            if product_stock.is_some() {
                return Err(
                    "Untracked event inventory is only valid for listings without finite stock."
                        .to_string(),
                );
            }
        }
    }

    if is_digital {
        if fulfillment_methods != [EventFulfillmentMethod::Digital] {
            return Err("Digital listings must use only 'digital' fulfillment.".to_string());
        }
    } else {
        if fulfillment_methods.is_empty() {
            return Err("Physical listings must declare at least one fulfillment method.".to_string());
        }
        if fulfillment_methods.contains(&EventFulfillmentMethod::Digital) {
            return Err("Physical listings cannot declare 'digital' fulfillment.".to_string());
        }
    }

    Ok(())
}

/// Checked builder for Open Markets v2 Event Market Roster (`kind 30409`) tags.
///
/// Enforces:
/// - Valid `schedule_coordinate` (`31922`/`31923`/`31924`)
/// - Disallows self-selling `organizer_handoff` (`merchant.pubkey == organizer_pubkey`)
/// - Validates & encodes `WIRE_TAG_EVENT_FEE` (3 elements disabled/revoked, 7 elements active)
/// - Emits 4th merchant tag element (booth label) whenever provided
/// - Emits only spec-valid `"open"` / `"closed"` status values.
#[allow(clippy::too_many_arguments)]
pub fn try_build_event_market_roster_v2_tags(
    d_tag: &str,
    schedule_coordinate: &str,
    status: EventMarketStatus,
    merchants: &[EventRosterMerchant],
    title_fallback: Option<&str>,
    summary: Option<&str>,
    banner: Option<&str>,
    location: Option<&str>,
    geohash: Option<&str>,
    pickup_instructions: Option<&str>,
    prev_event_id: Option<&str>,
    organizer_fee: Option<&EventMarketOrganizerFee>,
    topics: &[String],
) -> Result<Vec<Tag>, String> {
    let (sched_k, org_pk, sched_d) = parse_coord_parts(schedule_coordinate)
        .filter(|(k, _, _)| matches!(*k, 31922..=31924))
        .ok_or("Invalid NIP-52 schedule coordinate (expected 31922, 31923, or 31924)")?;
    let norm_sched = format!("{sched_k}:{org_pk}:{sched_d}");

    for m in merchants {
        let norm = m.pubkey.trim().to_ascii_lowercase();
        if norm == org_pk && m.handoff_mode == EventPickupHandoffMode::OrganizerHandoff {
            return Err(
                "Self-selling organizer cannot use organizer_handoff mode (use merchant_present)"
                    .to_string(),
            );
        }
    }

    let fee_tag = organizer_fee.map(build_organizer_fee_tag).transpose()?;

    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![norm_sched]),
        Tag::custom(
            "event_market",
            vec!["2".to_string(), status.as_str().to_string()],
        ),
        Tag::custom("status", vec![status.as_str().to_string()]),
    ];

    if let Some(title) = title_fallback.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![title.to_string()]));
        tags.push(Tag::custom("alt", vec![format!("Event market: {title}")]));
    } else {
        tags.push(Tag::custom(
            "alt",
            vec!["Open Markets event market roster".to_string()],
        ));
    }

    if let Some(s) = summary.map(str::trim).filter(|v| !v.is_empty()) {
        tags.push(Tag::custom("summary", vec![s.to_string()]));
    }
    if let Some(img) = banner.map(str::trim).filter(|v| is_valid_http_url(v)) {
        tags.push(Tag::custom("image", vec![img.to_string()]));
    }
    if let Some(loc) = location.map(str::trim).filter(|v| !v.is_empty()) {
        tags.push(Tag::custom("location", vec![loc.to_string()]));
    }
    if let Some(gh) = geohash.map(str::trim).filter(|v| !v.is_empty()) {
        tags.push(Tag::custom("g", vec![gh.to_ascii_lowercase()]));
    }
    if let Some(pickup) = pickup_instructions.map(str::trim).filter(|v| !v.is_empty()) {
        tags.push(Tag::custom("pickup", vec![pickup.to_string()]));
    }
    if let Some(prev) = prev_event_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_hex_64(s))
    {
        tags.push(Tag::custom("prev", vec![prev]));
    }
    if let Some(ftag) = fee_tag {
        tags.push(ftag);
    }

    let mut seen = HashSet::new();
    for m in merchants {
        let norm = m.pubkey.trim().to_ascii_lowercase();
        if !is_hex_64(&norm) {
            return Err(format!("Malformed merchant pubkey '{}'", m.pubkey));
        }
        if !seen.insert(norm.clone()) {
            return Err(format!("Duplicate merchant pubkey '{norm}'"));
        }
        let label = m
            .assignment_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 120 && !s.chars().any(|c| c.is_control()))
            .ok_or_else(|| {
                format!(
                    "Open Markets v2 roster merchant '{norm}' requires a non-empty assignment label (<= 120 bytes)"
                )
            })?;
        tags.push(Tag::custom(
            "merchant",
            vec![
                norm,
                m.handoff_mode.as_str().to_string(),
                label.to_string(),
            ],
        ));
    }

    for t in topics {
        let clean = t.trim().to_ascii_lowercase();
        if !clean.is_empty() {
            tags.push(Tag::hashtag(clean));
        }
    }
    Ok(tags)
}

/// Build Open Markets v2 tags for publishing an Event Market Roster (`kind 30409`).
/// Clamps self-selling `organizer_handoff` to `merchant_present`; for explicit
/// validation errors, prefer [`try_build_event_market_roster_v2_tags`].
#[allow(clippy::too_many_arguments)]
pub fn build_event_market_roster_v2_tags(
    d_tag: &str,
    schedule_coordinate: &str,
    status: EventMarketStatus,
    merchants: &[EventRosterMerchant],
    title_fallback: Option<&str>,
    summary: Option<&str>,
    banner: Option<&str>,
    location: Option<&str>,
    geohash: Option<&str>,
    pickup_instructions: Option<&str>,
    prev_event_id: Option<&str>,
    organizer_fee: Option<&EventMarketOrganizerFee>,
    topics: &[String],
) -> Vec<Tag> {
    let org_pk = parse_coord_parts(schedule_coordinate).map(|(_, pk, _)| pk);
    let sanitized_merchants: Vec<EventRosterMerchant> = merchants
        .iter()
        .map(|m| {
            let norm = m.pubkey.trim().to_ascii_lowercase();
            let mode = if org_pk.as_deref() == Some(norm.as_str())
                && m.handoff_mode == EventPickupHandoffMode::OrganizerHandoff
            {
                EventPickupHandoffMode::MerchantPresent
            } else {
                m.handoff_mode
            };
            let assignment_label = m
                .assignment_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 120 && !s.chars().any(|c| c.is_control()))
                .map(str::to_string)
                .or_else(|| Some("Booth".to_string()));
            EventRosterMerchant {
                pubkey: norm,
                handoff_mode: mode,
                assignment_label,
            }
        })
        .collect();
    let valid_fee = organizer_fee.and_then(|f| f.validate().ok());
    if let Ok(tags) = try_build_event_market_roster_v2_tags(
        d_tag,
        schedule_coordinate,
        status,
        &sanitized_merchants,
        title_fallback,
        summary,
        banner,
        location,
        geohash,
        pickup_instructions,
        prev_event_id,
        valid_fee.as_ref(),
        topics,
    ) {
        return tags;
    }

    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![schedule_coordinate.to_string()]),
        Tag::custom(
            "event_market",
            vec!["2".to_string(), status.as_str().to_string()],
        ),
        Tag::custom("status", vec![status.as_str().to_string()]),
        Tag::custom(
            "alt",
            vec!["Open Markets event market roster".to_string()],
        ),
    ];
    if let Some(ref fee) = valid_fee
        && let Ok(ftag) = build_organizer_fee_tag(fee)
    {
        tags.push(ftag);
    }
    tags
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
    let merchants: Vec<EventRosterMerchant> = merchant_pubkeys
        .iter()
        .map(|pk| EventRosterMerchant {
            pubkey: pk.clone(),
            handoff_mode: EventPickupHandoffMode::MerchantPresent,
            assignment_label: None,
        })
        .collect();
    build_event_market_roster_v2_tags(
        d_tag,
        schedule_coordinate,
        status,
        &merchants,
        Some(title),
        summary,
        banner,
        location,
        geohash,
        pickup_instructions,
        None,
        None,
        topics,
    )
}

/// Build organizer-signed v2 `kind 3841` Event Market Authorization DAG tags
/// with zero, one, or multiple `["repair", deletion_id, target_id]` tags.
pub fn build_event_market_auth_v2_tags_with_repairs(
    market_coordinate: &str,
    merchant_pubkey: &str,
    state: EventMarketAuthState,
    seq: u64,
    parents: &[String],
    repairs: &[EventAuthRepairRef],
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom(
            WIRE_TAG_OPENMARKETS,
            vec!["event-market-auth".to_string(), "1".to_string()],
        ),
        Tag::custom("a", vec![market_coordinate.to_string()]),
        Tag::custom("state", vec![state.as_str().to_string()]),
        Tag::custom("seq", vec![seq.to_string()]),
    ];
    if let Ok(pk) = PublicKey::from_hex(merchant_pubkey.trim()) {
        tags.push(Tag::public_key(pk));
    }
    for parent in parents {
        let norm = parent.trim().to_ascii_lowercase();
        if is_hex_64(&norm) {
            tags.push(Tag::custom("auth_parent", vec![norm]));
        }
    }
    let mut seen_repairs = HashSet::new();
    for rep in repairs {
        let del_id = rep.deletion_event_id.trim().to_ascii_lowercase();
        let target_id = rep.target_event_id.trim().to_ascii_lowercase();
        if is_hex_64(&del_id)
            && is_hex_64(&target_id)
            && del_id != target_id
            && seen_repairs.insert((del_id.clone(), target_id.clone()))
        {
            tags.push(Tag::custom("repair", vec![del_id, target_id]));
        }
    }
    tags.push(Tag::custom(
        "alt",
        vec!["Open Markets event merchant authorization".to_string()],
    ));
    tags
}

/// Build organizer-signed v2 `kind 3841` Event Market Authorization DAG tags.
pub fn build_event_market_auth_v2_tags(
    market_coordinate: &str,
    merchant_pubkey: &str,
    state: EventMarketAuthState,
    seq: u64,
    parents: &[String],
    repair: Option<&EventAuthRepairRef>,
) -> Vec<Tag> {
    let repairs: Vec<EventAuthRepairRef> = repair.into_iter().cloned().collect();
    build_event_market_auth_v2_tags_with_repairs(
        market_coordinate,
        merchant_pubkey,
        state,
        seq,
        parents,
        &repairs,
    )
}

/// Build legacy tags for a merchant's Event Market Authorization (`kind 3841`).
pub fn build_event_market_auth_tags(
    market_coordinate: &str,
    organizer_pubkey: &str,
    state: EventMarketAuthState,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("a", vec![market_coordinate.to_string()]),
        Tag::custom("state", vec![state.as_str().to_string()]),
        Tag::custom("alt", vec!["Event market merchant authorization".to_string()]),
    ];
    if let Ok(pk) = PublicKey::from_hex(organizer_pubkey) {
        tags.push(Tag::public_key(pk));
    }
    tags
}

/// Build Open Markets v2 tags for an Event Market Occurrence Product Assignment (`kind 30410`).
#[allow(clippy::too_many_arguments)]
pub fn build_event_market_assignment_v2_tags(
    market_coordinate: &str,
    occurrence_coordinate: &str,
    product_coordinate: &str,
    merchant_pubkey: &str,
    state: EventAssignmentState,
    inventory: EventAssignmentInventory,
    fulfillment_methods: &[EventFulfillmentMethod],
    stock_pool: Option<&EventStockPool>,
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
        Tag::custom(
            WIRE_TAG_OPENMARKETS,
            vec!["event-market-assignment".to_string(), "1".to_string()],
        ),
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
    match state {
        EventAssignmentState::Removed => {
            // Emit 0 (or untracked) and omit active fulfillment/stock_pool tags on removal.
            match inventory {
                EventAssignmentInventory::Tracked(_) => {
                    tags.push(Tag::custom(
                        "inventory",
                        vec!["tracked".to_string(), "0".to_string()],
                    ));
                }
                EventAssignmentInventory::Untracked => {
                    tags.push(Tag::custom("inventory", vec!["untracked".to_string()]));
                }
            }
        }
        EventAssignmentState::Active => {
            match inventory {
                EventAssignmentInventory::Untracked => {
                    tags.push(Tag::custom("inventory", vec!["untracked".to_string()]));
                }
                EventAssignmentInventory::Tracked(qty) => {
                    tags.push(Tag::custom(
                        "inventory",
                        vec!["tracked".to_string(), qty.to_string()],
                    ));
                }
            }
            for method in fulfillment_methods {
                tags.push(Tag::custom("fulfillment", vec![method.as_str().to_string()]));
            }
            if let Some(pool) = stock_pool {
                tags.push(Tag::custom(
                    WIRE_TAG_STOCK_POOL,
                    vec![
                        "1".to_string(),
                        pool.state.clone(),
                        pool.pool_id.clone(),
                        pool.organizer_pubkey.to_ascii_lowercase(),
                        pool.quantity.to_string(),
                        pool.imported_quantity.to_string(),
                    ],
                ));
            }
        }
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
    build_event_market_assignment_v2_tags(
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        merchant_pubkey,
        state,
        inventory,
        fulfillment_methods,
        None,
    )
}

/// Format the first 12 hex/alphanumeric characters of a pickup claim reference
/// into a human-readable `XXXX-XXXX-XXXX` pickup claim code.
pub fn format_pickup_claim_code(claim_ref: &str) -> String {
    let chars: String = claim_ref
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let padded = format!("{chars:0<12}");
    format!("{}-{}-{}", &padded[0..4], &padded[4..8], &padded[8..12])
}

/// Complete Open Markets v2 in-person pickup claim derivation from a buyer's
/// `claim_secret` preimage:
/// - `claim_secret`: kept private on buyer device & encoded in the buyer's pickup QR
///   (NEVER transmitted in the order or to the organizer!)
/// - `commitment`: `sha256(compact_json([WIRE_EVENT_RECEIPT_DOMAIN, 2, "commitment", claim_secret]))`
///   transmitted in the order so merchant/organizer can verify the preimage at handout
/// - `claim_ref`: `sha256(compact_json([WIRE_EVENT_RECEIPT_DOMAIN, 2, "claim-ref", market_coord, occurrence_coord, merchant_pk, commitment]))`
///   used in Merchant↔Organizer `future_market_*` rumors without leaking `order_id` or buyer pubkey
/// - `display_code`: `XXXX-XXXX-XXXX` human lookup code derived from `claim_ref`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickupClaimBundle {
    pub claim_secret: String,
    pub commitment: String,
    pub claim_ref: String,
    pub display_code: String,
}

fn ct_eq_hex_64(a: &str, b: &str) -> bool {
    let ab = a.trim().to_ascii_lowercase();
    let bb = b.trim().to_ascii_lowercase();
    if ab.len() != 64 || bb.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.bytes().zip(bb.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Derive the Open Markets v2 commitment hash from a buyer's private `claim_secret` preimage.
/// Requires a non-trivial secret (at least 16 non-whitespace characters).
pub fn compute_pickup_claim_commitment(claim_secret: &str) -> Result<String, String> {
    let secret = claim_secret.trim();
    if secret.len() < 16 || secret.chars().any(|c| c.is_control()) {
        return Err(
            "Pickup claim_secret must be at least 16 printable characters".to_string(),
        );
    }
    let payload = serde_json::json!([WIRE_EVENT_RECEIPT_DOMAIN, 2u8, "commitment", secret]);
    let compact = serde_json::to_string(&payload).unwrap_or_default();
    Ok(hex::encode(Sha256::digest(compact.as_bytes())))
}

/// Derive the Open Markets v2 Event Market `claimRef` from `(market_coordinate,
/// occurrence_coordinate, merchant_pubkey, commitment_hex)` WITHOUT binding
/// `order_id` or `buyer_pubkey` so organizers can verify handoffs privately.
pub fn derive_pickup_claim_ref(
    market_coordinate: &str,
    occurrence_coordinate: &str,
    merchant_pubkey: &str,
    commitment_hex: &str,
) -> Result<String, String> {
    let mkt = normalize_coordinate(market_coordinate)
        .ok_or("Invalid market_coordinate for claimRef derivation")?;
    let occ = normalize_coordinate(occurrence_coordinate)
        .ok_or("Invalid occurrence_coordinate for claimRef derivation")?;
    let merch = merchant_pubkey.trim().to_ascii_lowercase();
    if !is_hex_64(&merch) {
        return Err("Invalid merchant_pubkey for claimRef derivation".to_string());
    }
    let comm = commitment_hex.trim().to_ascii_lowercase();
    if !is_hex_64(&comm) {
        return Err("Invalid 64-hex commitment for claimRef derivation".to_string());
    }
    let payload = serde_json::json!([
        WIRE_EVENT_RECEIPT_DOMAIN,
        2u8,
        "claim-ref",
        mkt,
        occ,
        merch,
        comm,
    ]);
    let compact = serde_json::to_string(&payload).unwrap_or_default();
    Ok(hex::encode(Sha256::digest(compact.as_bytes())))
}

/// Derive a full Open Markets v2 [`PickupClaimBundle`] from `claim_secret`.
pub fn derive_pickup_claim_bundle(
    claim_secret: &str,
    market_coordinate: &str,
    occurrence_coordinate: &str,
    merchant_pubkey: &str,
) -> Result<PickupClaimBundle, String> {
    let commitment = compute_pickup_claim_commitment(claim_secret)?;
    let claim_ref = derive_pickup_claim_ref(
        market_coordinate,
        occurrence_coordinate,
        merchant_pubkey,
        &commitment,
    )?;
    let display_code = format_pickup_claim_code(&claim_ref);
    Ok(PickupClaimBundle {
        claim_secret: claim_secret.trim().to_string(),
        commitment,
        claim_ref,
        display_code,
    })
}

/// Verify a buyer's presented `claim_secret` preimage against a stored v2
/// `expected_commitment_hex` (constant-time equality).
pub fn verify_pickup_claim_preimage(claim_secret: &str, expected_commitment_hex: &str) -> bool {
    let Ok(computed) = compute_pickup_claim_commitment(claim_secret) else {
        return false;
    };
    ct_eq_hex_64(&computed, expected_commitment_hex)
}

/// Verify a buyer's presented `claim_secret` preimage directly against an
/// Event Market `claimRef` (`["claim", claim_ref]` on `future_market_ready`),
/// allowing an organizer to verify handout without knowing `order_id` or buyer pubkey.
pub fn verify_pickup_claim_preimage_for_market(
    claim_secret: &str,
    expected_claim_ref_hex: &str,
    market_coordinate: &str,
    occurrence_coordinate: &str,
    merchant_pubkey: &str,
) -> bool {
    let Ok(commitment) = compute_pickup_claim_commitment(claim_secret) else {
        return false;
    };
    let Ok(claim_ref) = derive_pickup_claim_ref(
        market_coordinate,
        occurrence_coordinate,
        merchant_pubkey,
        &commitment,
    ) else {
        return false;
    };
    ct_eq_hex_64(&claim_ref, expected_claim_ref_hex)
}

/// Encode the buyer's in-person pickup QR payload carrying `claim_secret` (the
/// preimage — NEVER just the already-transmitted commitment hash!) and optional
/// `claim_ref` lookup index.
pub fn encode_pickup_claim_qr_payload(
    claim_secret: &str,
    claim_ref: Option<&str>,
) -> Result<String, String> {
    let _ = compute_pickup_claim_commitment(claim_secret)?;
    let mut obj = serde_json::Map::new();
    obj.insert("v".into(), serde_json::Value::from(2u8));
    obj.insert(
        "domain".into(),
        serde_json::Value::String(WIRE_EVENT_RECEIPT_DOMAIN.to_string()),
    );
    obj.insert(
        "claimSecret".into(),
        serde_json::Value::String(claim_secret.trim().to_string()),
    );
    if let Some(cref) = claim_ref
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_hex_64(s))
    {
        obj.insert("claimRef".into(), serde_json::Value::String(cref));
    }
    Ok(serde_json::Value::Object(obj).to_string())
}

/// Decode a scanned pickup QR payload (v2 JSON or raw `claim_secret` preimage)
/// into `(claim_secret, optional_claim_ref)`.
pub fn decode_pickup_claim_qr_payload(raw: &str) -> Result<(String, Option<String>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty pickup QR payload".to_string());
    }
    if trimmed.starts_with('{') {
        let val: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid pickup QR JSON: {e}"))?;
        let obj = val
            .as_object()
            .ok_or("Pickup QR JSON payload must be an object")?;
        if let Some(dom) = obj.get("domain").and_then(|v| v.as_str())
            && dom.trim() != WIRE_EVENT_RECEIPT_DOMAIN
        {
            return Err(format!("Unexpected pickup QR domain '{dom}'"));
        }
        let secret = obj
            .get("claimSecret")
            .or_else(|| obj.get("claim_secret"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Pickup QR JSON is missing claimSecret preimage")?;
        let _ = compute_pickup_claim_commitment(secret)?;
        let cref = obj
            .get("claimRef")
            .or_else(|| obj.get("claim_ref"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| is_hex_64(s));
        return Ok((secret.to_string(), cref));
    }
    let _ = compute_pickup_claim_commitment(trimmed)?;
    Ok((trimmed.to_string(), None))
}

/// Legacy v1 commitment helper (order-bound). For Open Markets v2 preimage-based
/// pickup claims, use [`derive_pickup_claim_bundle`] and [`verify_pickup_claim_preimage`].
pub fn compute_event_receipt_commitment(
    order_id: &str,
    merchant_pubkey: &str,
    claim_secret: &str,
) -> String {
    let payload = serde_json::json!([
        WIRE_EVENT_RECEIPT_DOMAIN,
        1u8,
        order_id.trim(),
        merchant_pubkey.trim().to_ascii_lowercase(),
        claim_secret.trim(),
    ]);
    let compact = serde_json::to_string(&payload).unwrap_or_default();
    hex::encode(Sha256::digest(compact.as_bytes()))
}

/// Verify a legacy v1 in-person Event Market pickup receipt commitment.
pub fn verify_event_receipt_commitment(
    commitment_hex: &str,
    order_id: &str,
    merchant_pubkey: &str,
    claim_secret: &str,
) -> bool {
    let expected = compute_event_receipt_commitment(order_id, merchant_pubkey, claim_secret);
    ct_eq_hex_64(commitment_hex, &expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind};

    #[test]
    fn test_v2_roster_without_inline_title_and_handoff_modes() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let schedule_coord = format!("31924:{org_pk}:spring-series");

        let tags = build_event_market_roster_v2_tags(
            "spring-market",
            &schedule_coord,
            EventMarketStatus::Open,
            &[EventRosterMerchant {
                pubkey: merch_pk.clone(),
                handoff_mode: EventPickupHandoffMode::OrganizerHandoff,
                assignment_label: Some("Booth B12".into()),
            }],
            None,
            None,
            None,
            None,
            None,
            Some("Check in at info tent"),
            None,
            Some(&EventMarketOrganizerFee {
                state: "active".into(),
                fee_bps: Some(250),
                min_fee_sats: Some(500),
                lightning_address: Some("host@example.com".into()),
                expires_at: Some(2_000_000_000),
            }),
            &["farmers".into()],
        );
        // Active fee tag must have 7 elements with Lightning address in slot 5
        let fee_tag = tags
            .iter()
            .find(|t| t.kind() == WIRE_TAG_EVENT_FEE)
            .expect("fee tag");
        assert_eq!(fee_tag.as_slice().len(), 7);
        assert_eq!(fee_tag.as_slice()[5], "host@example.com");

        let ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags(tags)
            .finalize(&organizer)
            .unwrap();
        let roster = parse_event_market_roster(&ev).expect("parse v2 roster");
        assert_eq!(roster.protocol_version, 2);
        assert_eq!(roster.title, "");
        assert!(!roster.organizer_fee_malformed);
        assert_eq!(roster.merchants.len(), 1);
        assert_eq!(
            roster.merchants[0].handoff_mode,
            EventPickupHandoffMode::OrganizerHandoff
        );
        assert_eq!(
            roster.merchants[0].assignment_label.as_deref(),
            Some("Booth B12")
        );
        let fee = roster.organizer_fee.as_ref().unwrap();
        // max(ceil(100_000 * 250 / 10_000), 500) = max(2_500, 500) = 2_500 (NOT 3_000!)
        assert_eq!(calculate_organizer_fee_sats(100_000, fee), 2_500);
        // Floor applies on small order: max(ceil(10_000 * 250 / 10_000), 500) = 500
        assert_eq!(calculate_organizer_fee_sats(10_000, fee), 500);
        // Ceiling rounding on 1 sat @ 1 bps -> 1 sat
        let tiny_fee = EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(1),
            min_fee_sats: Some(0),
            lightning_address: Some("host@example.com".into()),
            expires_at: None,
        };
        assert_eq!(calculate_organizer_fee_sats(1, &tiny_fee), 1);
        // Expired fee yields 0
        assert_eq!(calculate_organizer_fee_sats_at(100_000, fee, 2_000_000_000), 0);
        assert_eq!(calculate_organizer_fee_sats_at(100_000, fee, 1_999_999_999), 2_500);

        // Huge untrusted subtotal never overflows or wraps to 0, and stays within MAX_SAFE_MSAT
        assert_eq!(
            calculate_organizer_fee_sats(u64::MAX, &tiny_fee),
            crate::nip99_commerce::MAX_SAFE_MINOR_UNITS.div_ceil(10_000)
        );
        assert!(calculate_organizer_fee_msats(u64::MAX, fee) <= MAX_SAFE_MSAT);

        // Untrusted min_fee_sats exceeding MAX_SAFE_MINOR_UNITS fails validation
        assert!(EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(100),
            min_fee_sats: Some(crate::nip99_commerce::MAX_SAFE_MINOR_UNITS + 1),
            lightning_address: Some("host@example.com".into()),
            expires_at: None,
        }
        .validate()
        .is_err());

        // Disabled/revoked & (0, 0) normalize to 3-element tag
        let zero_tag = build_organizer_fee_tag(&EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(0),
            min_fee_sats: Some(0),
            lightning_address: None,
            expires_at: None,
        })
        .unwrap();
        assert_eq!(zero_tag.as_slice(), &[WIRE_TAG_EVENT_FEE, "1", "disabled"]);

        // Self-selling organizer_handoff is rejected
        assert!(try_build_event_market_roster_v2_tags(
            "self-bad",
            &schedule_coord,
            EventMarketStatus::Open,
            &[EventRosterMerchant {
                pubkey: org_pk.clone(),
                handoff_mode: EventPickupHandoffMode::OrganizerHandoff,
                assignment_label: Some("Booth A1".into()),
            }],
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .is_err());

        // Prose content on v2 kind-30409 is rejected
        let prose_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "Prose description")
            .tags(build_event_market_roster_v2_tags(
                "prose-bad",
                &schedule_coord,
                EventMarketStatus::Open,
                &[],
                Some("Test"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                &[],
            ))
            .finalize(&organizer)
            .unwrap();
        assert!(parse_event_market_roster(&prose_ev).is_err());

        // Invalid slot 5 ("sats" instead of Lightning address) flags organizer_fee_malformed
        let bad_fee_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags([
                Tag::identifier("bad-fee"),
                Tag::custom("a", vec![schedule_coord]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom(
                    WIRE_TAG_EVENT_FEE,
                    ["1", "active", "250", "500", "sats", ""],
                ),
            ])
            .finalize(&organizer)
            .unwrap();
        let bad_fee_roster = parse_event_market_roster(&bad_fee_ev).unwrap();
        assert!(bad_fee_roster.organizer_fee_malformed);
        assert!(bad_fee_roster.organizer_fee.is_none());
    }

    #[test]
    fn test_v2_auth_dag_seq_zero_revoke_fork_and_repair() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let market_coord = format!("30409:{org_pk}:btc-popup");

        // Root with seq = 0 (Active)
        let root_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                0,
                &[],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let root = parse_event_market_auth_v2(&root_ev).unwrap();
        let state = reduce_event_market_auth_dag(
            &market_coord,
            &org_pk,
            &merch_pk,
            std::slice::from_ref(&root),
            &HashSet::new(),
        );
        assert!(matches!(state, EventAuthReductionState::Active { seq: 0, .. }));

        // Bad root with seq = 1 -> Malformed
        let bad_root_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                1,
                &[],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let bad_root = parse_event_market_auth_v2(&bad_root_ev).unwrap();
        assert!(matches!(
            reduce_event_market_auth_dag(
                &market_coord,
                &org_pk,
                &merch_pk,
                &[bad_root],
                &HashSet::new()
            ),
            EventAuthReductionState::Malformed { .. }
        ));

        // Two conflicting children of root (seq = 1) -> Conflicting
        let child_a_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "a")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Revoked,
                1,
                std::slice::from_ref(&root.event_id),
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let child_b_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "b")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                1,
                std::slice::from_ref(&root.event_id),
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let child_a = parse_event_market_auth_v2(&child_a_ev).unwrap();
        let child_b = parse_event_market_auth_v2(&child_b_ev).unwrap();
        let fork_state = reduce_event_market_auth_dag(
            &market_coord,
            &org_pk,
            &merch_pk,
            &[root.clone(), child_a.clone(), child_b.clone()],
            &HashSet::new(),
        );
        assert!(matches!(
            fork_state,
            EventAuthReductionState::Conflicting { .. }
        ));

        // Merge transition (seq = 2) with both parents resolves fork cleanly
        let merge_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Revoked,
                2,
                &[child_a.event_id.clone(), child_b.event_id.clone()],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let merge = parse_event_market_auth_v2(&merge_ev).unwrap();
        let merged_state = reduce_event_market_auth_dag(
            &market_coord,
            &org_pk,
            &merch_pk,
            &[root.clone(), child_a.clone(), child_b, merge],
            &HashSet::new(),
        );
        assert!(matches!(
            merged_state,
            EventAuthReductionState::Revoked { seq: 2, .. }
        ));

        // Deleted ancestor without repair -> Deleted; with valid descending repair -> Active
        let deleted_set = HashSet::from([child_a.event_id.clone()]);
        let repair_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                2,
                std::slice::from_ref(&child_a.event_id),
                Some(&EventAuthRepairRef {
                    deletion_event_id: "9".repeat(64),
                    target_event_id: child_a.event_id.clone(),
                }),
            ))
            .finalize(&organizer)
            .unwrap();
        let repair = parse_event_market_auth_v2(&repair_ev).unwrap();
        let repaired = reduce_event_market_auth_dag(
            &market_coord,
            &org_pk,
            &merch_pk,
            &[root, child_a, repair],
            &deleted_set,
        );
        assert!(matches!(
            repaired,
            EventAuthReductionState::Active { seq: 2, .. }
        ));

        // P0-29: v2 roster MUST reject merchant self-signed v1 Kind-3841 fallback
        // AND must require a real seq=0 Kind-3841 for a self-selling organizer.
        let v1_self_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_tags(
                &market_coord,
                &org_pk,
                EventMarketAuthState::Active,
            ))
            .finalize(&merchant)
            .unwrap();
        let v1_self_transition = parse_event_market_auth_v2(&v1_self_ev).unwrap();
        assert!(!v1_self_transition.is_v2);

        let v2_roster = EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "mkt".into(),
            coordinate: market_coord.clone(),
            naddr: "naddr1mkt".into(),
            organizer_pubkey: org_pk.clone(),
            schedule_coordinate: Some(format!("31923:{org_pk}:sched")),
            status: EventMarketStatus::Open,
            title: "Test Market".into(),
            summary: None,
            description: None,
            banner: None,
            location: None,
            geohash: None,
            pickup_instructions: None,
            merchant_pubkeys: vec![org_pk.clone(), merch_pk.clone()],
            merchants: Vec::new(),
            tags: Vec::new(),
            protocol_version: 2,
            prev_event_id: None,
            organizer_fee: None,
            organizer_fee_malformed: false,
            created_at: 100,
        };
        let v2_states = resolve_authorized_merchants_v2(
            &v2_roster,
            std::slice::from_ref(&v1_self_transition),
            &HashSet::new(),
        );
        assert_eq!(v2_states.get(&merch_pk), Some(&EventAuthReductionState::Missing));
        assert_eq!(v2_states.get(&org_pk), Some(&EventAuthReductionState::Missing));

        // v1 roster still allows legacy v1 merchant-signed fallback
        let mut v1_roster = v2_roster.clone();
        v1_roster.protocol_version = 1;
        let v1_states = resolve_authorized_merchants_v2(
            &v1_roster,
            std::slice::from_ref(&v1_self_transition),
            &HashSet::new(),
        );
        assert!(v1_states.get(&merch_pk).is_some_and(EventAuthReductionState::is_active));
    }

    #[test]
    fn test_assignment_suitability_and_pickup_commitments() {
        assert!(is_assignment_product_suitable(
            "variable",
            false,
            Some(5),
            false,
            EventAssignmentInventory::Tracked(2),
            &[EventFulfillmentMethod::Pickup]
        )
        .is_err());

        assert!(is_assignment_product_suitable(
            "simple",
            false,
            Some(5),
            false,
            EventAssignmentInventory::Tracked(3),
            &[EventFulfillmentMethod::Pickup]
        )
        .is_ok());

        assert!(is_assignment_product_suitable(
            "simple",
            true,
            None,
            false,
            EventAssignmentInventory::Untracked,
            &[EventFulfillmentMethod::Digital]
        )
        .is_ok());

        assert_eq!(
            format_pickup_claim_code("a1b2c3d4e5f69999"),
            "A1B2-C3D4-E5F6"
        );
        let pk = "c".repeat(64);
        let commitment = compute_event_receipt_commitment("ord-42", &pk, "secret-xyz");
        assert!(verify_event_receipt_commitment(
            &commitment,
            "ord-42",
            &pk,
            "secret-xyz"
        ));
        assert!(!verify_event_receipt_commitment(
            &commitment,
            "ord-42",
            &pk,
            "wrong"
        ));

        // Open Markets v2 preimage -> commitment -> claimRef derivation & verification
        let org = Keys::generate();
        let org_hex = org.public_key().to_hex();
        let mkt_coord = format!("30409:{org_hex}:spring");
        let occ_coord = format!("31923:{org_hex}:spring-day1");
        let secret = "0123456789abcdef0123456789abcdef";
        let bundle = derive_pickup_claim_bundle(secret, &mkt_coord, &occ_coord, &pk).unwrap();
        assert!(verify_pickup_claim_preimage(secret, &bundle.commitment));
        assert!(!verify_pickup_claim_preimage("wrong-secret-value-1234", &bundle.commitment));
        // Commitment itself MUST NOT satisfy preimage verification
        assert!(!verify_pickup_claim_preimage(&bundle.commitment, &bundle.commitment));
        assert!(verify_pickup_claim_preimage_for_market(
            secret,
            &bundle.claim_ref,
            &mkt_coord,
            &occ_coord,
            &pk
        ));
        let qr = encode_pickup_claim_qr_payload(secret, Some(&bundle.claim_ref)).unwrap();
        let (decoded_secret, decoded_ref) = decode_pickup_claim_qr_payload(&qr).unwrap();
        assert_eq!(decoded_secret, secret);
        assert_eq!(decoded_ref.as_deref(), Some(bundle.claim_ref.as_str()));
    }

    #[test]
    fn test_roster_prev_lineage_fork_and_deletion_reduction() {
        let organizer = Keys::generate();
        let org_hex = organizer.public_key().to_hex();
        let sched = format!("31923:{org_hex}:s1");

        let rev0 = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags(build_event_market_roster_v2_tags(
                "mkt-1",
                &sched,
                EventMarketStatus::Open,
                &[],
                Some("Mkt"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                &[],
            ))
            .finalize(&organizer)
            .unwrap();
        let rev1a = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags(build_event_market_roster_v2_tags(
                "mkt-1",
                &sched,
                EventMarketStatus::Open,
                &[],
                Some("Mkt A"),
                None,
                None,
                None,
                None,
                None,
                Some(&rev0.id.to_hex()),
                None,
                &[],
            ))
            .finalize(&organizer)
            .unwrap();
        let rev1b = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags(build_event_market_roster_v2_tags(
                "mkt-1",
                &sched,
                EventMarketStatus::Closed,
                &[],
                Some("Mkt B"),
                None,
                None,
                None,
                None,
                None,
                Some(&rev0.id.to_hex()),
                None,
                &[],
            ))
            .finalize(&organizer)
            .unwrap();

        let empty_del = ProductDeletionIndex::new();
        // Linear rev0 -> rev1a yields Live(rev1a)
        match reduce_event_market_roster_revisions(&[rev0.clone(), rev1a.clone()], &empty_del, 100) {
            EventMarketRosterReduction::Live(r) => assert_eq!(r.event_id, rev1a.id.to_hex()),
            other => panic!("expected Live(rev1a), got {other:?}"),
        }
        // Concurrent rev1a & rev1b both pointing to rev0 -> Conflicting
        assert!(matches!(
            reduce_event_market_roster_revisions(
                &[rev0.clone(), rev1a.clone(), rev1b],
                &empty_del,
                100
            ),
            EventMarketRosterReduction::Conflicting { .. }
        ));
        // NIP-09 deletion of rev0 & rev1a -> Deleted
        let del_ev = EventBuilder::new(Kind::EventDeletion, "")
            .tags(super::super::build_commerce_deletion_tags(&[
                super::super::CommerceDeletionTarget {
                    event_id: Some(rev0.id.to_hex()),
                    coordinate: Some(format!("30409:{org_hex}:mkt-1")),
                    kind: KIND_EVENT_MARKET,
                },
            ]))
            .custom_created_at(nostr::types::Timestamp::from(u64::MAX / 2))
            .finalize(&organizer)
            .unwrap();
        let del_idx = ProductDeletionIndex::from_events(&[del_ev]);
        assert_eq!(
            reduce_event_market_roster_revisions(&[rev0, rev1a], &del_idx, 100),
            EventMarketRosterReduction::Deleted
        );
    }

    #[test]
    fn test_auth_dag_mismatched_repair_and_malformed_organizer_transition_fail_closed() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let market_coord = format!("30409:{org_pk}:mkt");

        let root_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                0,
                &[],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let child_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Revoked,
                1,
                &[root_ev.id.to_hex()],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let real_del = EventBuilder::new(Kind::EventDeletion, "")
            .tags(super::super::build_commerce_deletion_tags(&[
                super::super::CommerceDeletionTarget {
                    event_id: Some(child_ev.id.to_hex()),
                    coordinate: None,
                    kind: KIND_EVENT_MARKET_AUTH,
                },
            ]))
            .finalize(&organizer)
            .unwrap();

        // Repair with MISMATCHED deletion_event_id MUST NOT suppress real deletion
        let bad_repair = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                2,
                &[child_ev.id.to_hex()],
                Some(&EventAuthRepairRef {
                    deletion_event_id: "f".repeat(64),
                    target_event_id: child_ev.id.to_hex(),
                }),
            ))
            .finalize(&organizer)
            .unwrap();
        let roster = EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "mkt".into(),
            coordinate: market_coord.clone(),
            naddr: "naddr1mkt".into(),
            organizer_pubkey: org_pk.clone(),
            schedule_coordinate: Some(format!("31923:{org_pk}:s")),
            status: EventMarketStatus::Open,
            title: "M".into(),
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
            organizer_fee: None,
            organizer_fee_malformed: false,
            created_at: 100,
        };
        let (_, states_bad) = resolve_authorized_merchants_v2_from_events(
            &roster,
            &[root_ev.clone(), child_ev.clone(), bad_repair],
            std::slice::from_ref(&real_del),
        );
        assert!(matches!(
            states_bad.get(&merch_pk),
            Some(EventAuthReductionState::Deleted { .. })
        ));

        // Repair citing EXACT real_del.id succeeds
        let good_repair = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                2,
                &[child_ev.id.to_hex()],
                Some(&EventAuthRepairRef {
                    deletion_event_id: real_del.id.to_hex(),
                    target_event_id: child_ev.id.to_hex(),
                }),
            ))
            .finalize(&organizer)
            .unwrap();
        let (_, states_good) = resolve_authorized_merchants_v2_from_events(
            &roster,
            &[root_ev.clone(), child_ev, good_repair],
            std::slice::from_ref(&real_del),
        );
        assert!(matches!(
            states_good.get(&merch_pk),
            Some(EventAuthReductionState::Active { seq: 2, .. })
        ));

        // Malformed organizer-authored transition MUST fail closed to Malformed (never silently dropped)
        let malformed_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags([
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-auth", "1"]),
                Tag::custom("a", [market_coord]),
                Tag::public_key(merchant.public_key()),
                Tag::custom("state", ["bogus_state"]),
                Tag::custom("seq", ["1"]),
            ])
            .finalize(&organizer)
            .unwrap();
        let (_, states_mal) =
            resolve_authorized_merchants_v2_from_events(&roster, &[root_ev, malformed_ev], &[]);
        assert!(matches!(
            states_mal.get(&merch_pk),
            Some(EventAuthReductionState::Malformed { .. })
        ));
    }

    #[test]
    fn test_assignment_merchant_authorship_d_tag_alt_and_removed_zero() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let mkt = format!("30409:{org_pk}:mkt");
        let occ = format!("31923:{org_pk}:occ");
        let prod = format!("30402:{merch_pk}:coffee");

        let tags = build_event_market_assignment_v2_tags(
            &mkt,
            &occ,
            &prod,
            &merch_pk,
            EventAssignmentState::Active,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            None,
        );
        assert!(tags
            .iter()
            .any(|t| t.as_slice() == ["alt", "Open Markets occurrence product assignment"]));

        // Organizer spoofing merchant's product MUST be rejected
        let spoofed = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .tags(tags.clone())
            .finalize(&organizer)
            .unwrap();
        assert!(parse_event_market_assignment(&spoofed).is_err());

        // Merchant authoring own product succeeds
        let legit = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .tags(tags)
            .finalize(&merchant)
            .unwrap();
        assert!(parse_event_market_assignment(&legit).is_ok());

        // Non-empty content rejected
        let non_empty = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "oops")
            .tags(build_event_market_assignment_v2_tags(
                &mkt,
                &occ,
                &prod,
                &merch_pk,
                EventAssignmentState::Active,
                EventAssignmentInventory::Tracked(5),
                &[EventFulfillmentMethod::Pickup],
                None,
            ))
            .finalize(&merchant)
            .unwrap();
        assert!(parse_event_market_assignment(&non_empty).is_err());

        // Removed state emits 0 tracked stock and omits fulfillment tags
        let rem_tags = build_event_market_assignment_v2_tags(
            &mkt,
            &occ,
            &prod,
            &merch_pk,
            EventAssignmentState::Removed,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            None,
        );
        assert!(rem_tags
            .iter()
            .any(|t| t.as_slice() == ["inventory", "tracked", "0"]));
        assert!(!rem_tags.iter().any(|t| t.kind() == "fulfillment"));

        // NIP-52 UTC day buckets
        assert_eq!(compute_nip52_day_buckets(86_400 * 10, 86_400 * 11), vec![10]);
        assert_eq!(
            compute_nip52_day_buckets(86_400 * 10 + 79_200, 86_400 * 11 + 7_200),
            vec![10, 11]
        );
    }

    #[test]
    fn test_v2_roster_strict_merchant_tags_and_forbidden_fields() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let sched = format!("31923:{org_pk}:sched");

        // 3-element merchant tag (missing assignment) rejected on v2
        let three_elem = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags([
                Tag::identifier("mkt-3"),
                Tag::custom("a", [sched.clone()]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom("merchant", [merch_pk.clone(), "merchant_present".into()]),
            ])
            .finalize(&organizer)
            .unwrap();
        assert!(parse_event_market_roster(&three_elem).is_err());

        // `shipping_option` tag rejected on v2
        let with_shipping = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags([
                Tag::identifier("mkt-ship"),
                Tag::custom("a", [sched.clone()]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom("shipping_option", [format!("30406:{org_pk}:pickup")]),
            ])
            .finalize(&organizer)
            .unwrap();
        assert!(parse_event_market_roster(&with_shipping).is_err());

        // `p` tag rejected on v2
        let with_p = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags([
                Tag::identifier("mkt-p"),
                Tag::custom("a", [sched.clone()]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::public_key(merchant.public_key()),
            ])
            .finalize(&organizer)
            .unwrap();
        assert!(parse_event_market_roster(&with_p).is_err());

        // JSON object content rejected on v2 (must be strictly empty)
        let with_json_content = EventBuilder::new(
            Kind::Custom(KIND_EVENT_MARKET),
            r#"{"description":"not allowed on v2"}"#,
        )
        .tags([
            Tag::identifier("mkt-json"),
            Tag::custom("a", [sched.clone()]),
            Tag::custom("event_market", ["2", "open"]),
        ])
        .finalize(&organizer)
        .unwrap();
        assert!(parse_event_market_roster(&with_json_content).is_err());

        // Built v2 tags emit strictly 4-element merchant tags and NO `p` tags
        let built = try_build_event_market_roster_v2_tags(
            "mkt-ok",
            &sched,
            EventMarketStatus::Open,
            &[EventRosterMerchant {
                pubkey: merch_pk.clone(),
                handoff_mode: EventPickupHandoffMode::MerchantPresent,
                assignment_label: Some("Booth A2".into()),
            }],
            Some("Farmers Market"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .unwrap();
        assert!(!built.iter().any(|t| t.kind() == "p"));
        let m_tag = built.iter().find(|t| t.kind() == "merchant").unwrap();
        assert_eq!(
            m_tag.as_slice(),
            &["merchant", merch_pk.as_str(), "merchant_present", "Booth A2"]
        );
    }

    #[test]
    fn test_auth_multiple_repairs_and_scoped_deletion_deleted_unknown() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let market_coord = format!("30409:{org_pk}:mkt-rep");

        let root_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                0,
                &[],
                None,
            ))
            .finalize(&organizer)
            .unwrap();
        let child_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Revoked,
                1,
                &[root_ev.id.to_hex()],
                None,
            ))
            .finalize(&organizer)
            .unwrap();

        let del1 = EventBuilder::new(Kind::EventDeletion, "d1")
            .tags([
                Tag::custom("e", [root_ev.id.to_hex()]),
                Tag::custom("k", [KIND_EVENT_MARKET_AUTH.to_string()]),
                Tag::custom("a", [market_coord.clone()]),
                Tag::public_key(merchant.public_key()),
            ])
            .finalize(&organizer)
            .unwrap();
        let del2 = EventBuilder::new(Kind::EventDeletion, "d2")
            .tags([
                Tag::custom("e", [child_ev.id.to_hex()]),
                Tag::custom("k", [KIND_EVENT_MARKET_AUTH.to_string()]),
                Tag::custom("a", [market_coord.clone()]),
                Tag::public_key(merchant.public_key()),
            ])
            .finalize(&organizer)
            .unwrap();

        // Single transition carrying TWO repair tags clears both deletions
        let multi_repair_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "")
            .tags(build_event_market_auth_v2_tags_with_repairs(
                &market_coord,
                &merch_pk,
                EventMarketAuthState::Active,
                2,
                &[child_ev.id.to_hex()],
                &[
                    EventAuthRepairRef {
                        deletion_event_id: del1.id.to_hex(),
                        target_event_id: root_ev.id.to_hex(),
                    },
                    EventAuthRepairRef {
                        deletion_event_id: del2.id.to_hex(),
                        target_event_id: child_ev.id.to_hex(),
                    },
                ],
            ))
            .finalize(&organizer)
            .unwrap();
        let parsed_rep = parse_event_market_auth_v2(&multi_repair_ev).unwrap();
        assert_eq!(parsed_rep.repairs.len(), 2);

        let roster = EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "mkt-rep".into(),
            coordinate: market_coord.clone(),
            naddr: "naddr1mkt".into(),
            organizer_pubkey: org_pk.clone(),
            schedule_coordinate: Some(format!("31923:{org_pk}:s")),
            status: EventMarketStatus::Open,
            title: "M".into(),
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
            organizer_fee: None,
            organizer_fee_malformed: false,
            created_at: 100,
        };

        let (_, states_repaired) = resolve_authorized_merchants_v2_from_events(
            &roster,
            &[root_ev, child_ev, multi_repair_ev],
            &[del1.clone(), del2],
        );
        assert!(matches!(
            states_repaired.get(&merch_pk),
            Some(EventAuthReductionState::Active { seq: 2, .. })
        ));

        // No 3841 transitions observed, but scoped kind:5 exists -> DeletedUnknown (NOT Missing)
        let (_, states_purged) =
            resolve_authorized_merchants_v2_from_events(&roster, &[], &[del1]);
        assert_eq!(
            states_purged.get(&merch_pk),
            Some(&EventAuthReductionState::DeletedUnknown)
        );
    }

    #[test]
    fn test_assignment_fulfillment_and_handoff_stock_pool_strictness() {
        let organizer = Keys::generate();
        let merchant = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let merch_pk = merchant.public_key().to_hex();
        let mkt = format!("30409:{org_pk}:mkt");
        let occ = format!("31923:{org_pk}:occ");
        let prod = format!("30402:{merch_pk}:coffee");
        let d_tag = compute_event_assignment_d_tag(&mkt, &occ, &prod);

        // Active 30410 without fulfillment tag MUST fail
        let active_no_fulfill = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
            .tags([
                Tag::identifier(d_tag.clone()),
                Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-assignment", "1"]),
                Tag::custom("a", [mkt.clone()]),
                Tag::custom("a", [occ.clone()]),
                Tag::custom("a", [prod.clone()]),
                Tag::custom("state", ["active"]),
                Tag::custom("inventory", ["tracked", "5"]),
            ])
            .finalize(&merchant)
            .unwrap();
        assert!(parse_event_market_assignment(&active_no_fulfill).is_err());

        // Removed 30410 WITH fulfillment tag MUST fail
        let removed_with_fulfill =
            EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "")
                .tags([
                    Tag::identifier(d_tag),
                    Tag::custom(WIRE_TAG_OPENMARKETS, ["event-market-assignment", "1"]),
                    Tag::custom("a", [mkt]),
                    Tag::custom("a", [occ]),
                    Tag::custom("a", [prod]),
                    Tag::custom("state", ["removed"]),
                    Tag::custom("inventory", ["tracked", "0"]),
                    Tag::custom("fulfillment", ["pickup"]),
                ])
                .finalize(&merchant)
                .unwrap();
        assert!(parse_event_market_assignment(&removed_with_fulfill).is_err());

        // OrganizerHandoff requires active stock_pool + tracked + remaining capacity > 0
        let pool_active = EventStockPool {
            state: "active".into(),
            pool_id: "pool-1".into(),
            organizer_pubkey: org_pk.clone(),
            quantity: 5,
            imported_quantity: 2,
        };
        let pool_exhausted = EventStockPool {
            state: "active".into(),
            pool_id: "pool-1".into(),
            organizer_pubkey: org_pk,
            quantity: 5,
            imported_quantity: 5,
        };
        assert!(is_assignment_product_suitable_for_handoff(
            "simple",
            false,
            ListingStatus::Active,
            false,
            Some(10),
            false,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            None,
            Some(EventPickupHandoffMode::OrganizerHandoff),
        )
        .is_err());
        assert!(is_assignment_product_suitable_for_handoff(
            "simple",
            false,
            ListingStatus::Active,
            false,
            None,
            false,
            EventAssignmentInventory::Untracked,
            &[EventFulfillmentMethod::Pickup],
            Some(&pool_active),
            Some(EventPickupHandoffMode::OrganizerHandoff),
        )
        .is_err());
        assert!(is_assignment_product_suitable_for_handoff(
            "simple",
            false,
            ListingStatus::Active,
            false,
            Some(10),
            false,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            Some(&pool_exhausted),
            Some(EventPickupHandoffMode::OrganizerHandoff),
        )
        .is_err());
        assert!(is_assignment_product_suitable_for_handoff(
            "simple",
            false,
            ListingStatus::Active,
            false,
            Some(10),
            false,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            Some(&pool_active),
            Some(EventPickupHandoffMode::OrganizerHandoff),
        )
        .is_ok());

        // MerchantPresent MUST NOT have an active stock pool
        assert!(is_assignment_product_suitable_for_handoff(
            "simple",
            false,
            ListingStatus::Active,
            false,
            Some(10),
            false,
            EventAssignmentInventory::Tracked(5),
            &[EventFulfillmentMethod::Pickup],
            Some(&pool_active),
            Some(EventPickupHandoffMode::MerchantPresent),
        )
        .is_err());
    }

    #[test]
    fn test_organizer_fee_six_vs_seven_elements_min_floor_and_future_roster() {
        let organizer = Keys::generate();
        let org_pk = organizer.public_key().to_hex();
        let sched = format!("31923:{org_pk}:sched");

        // expires_at == None emits 6 elements (NO trailing empty string)
        let fee_no_exp = EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(250),
            min_fee_sats: Some(500),
            lightning_address: Some("host@example.com".into()),
            expires_at: None,
        };
        let tag_6 = build_organizer_fee_tag(&fee_no_exp).unwrap();
        assert_eq!(tag_6.as_slice().len(), 6);
        assert_eq!(
            tag_6.as_slice(),
            &[WIRE_TAG_EVENT_FEE, "1", "active", "250", "500", "host@example.com"]
        );

        // min_fee_sats is honored even when subtotal_sats == 0
        assert_eq!(calculate_organizer_fee_sats(0, &fee_no_exp), 500);

        // expires_at <= event.created_at flags organizer_fee_malformed
        let bad_exp_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(nostr::types::Timestamp::from(1_800_000_000))
            .tags([
                Tag::identifier("mkt-bad-exp"),
                Tag::custom("a", [sched.clone()]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom(
                    WIRE_TAG_EVENT_FEE,
                    ["1", "active", "250", "500", "host@example.com", "1800000000"],
                ),
            ])
            .finalize(&organizer)
            .unwrap();
        let parsed_bad = parse_event_market_roster(&bad_exp_ev).unwrap();
        assert!(parsed_bad.organizer_fee_malformed);
        assert!(parsed_bad.organizer_fee.is_none());

        // Future roster.created_at > now fails closed in calculate_organizer_fee_sats_for_roster_at
        let future_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(nostr::types::Timestamp::from(1_900_000_000))
            .tags([
                Tag::identifier("mkt-future"),
                Tag::custom("a", [sched]),
                Tag::custom("event_market", ["2", "open"]),
                tag_6,
            ])
            .finalize(&organizer)
            .unwrap();
        let parsed_future = parse_event_market_roster(&future_ev).unwrap();
        assert!(!parsed_future.organizer_fee_malformed);
        assert!(calculate_organizer_fee_sats_for_roster_at(10_000, &parsed_future, 1_800_000_000).is_err());
        assert_eq!(
            calculate_organizer_fee_sats_for_roster_at(10_000, &parsed_future, 1_900_000_000)
                .unwrap(),
            500
        );

        // Active organizer fee that has expired (`now_secs >= expires_at`) MUST fail closed (`Err`)
        let exp_ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .custom_created_at(nostr::types::Timestamp::from(1_700_000_000))
            .tags([
                Tag::identifier("mkt-expiring"),
                Tag::custom("a", [format!("31923:{org_pk}:sched-exp")]),
                Tag::custom("event_market", ["2", "open"]),
                Tag::custom(
                    WIRE_TAG_EVENT_FEE,
                    ["1", "active", "250", "500", "host@example.com", "1800000000"],
                ),
            ])
            .finalize(&organizer)
            .unwrap();
        let parsed_exp = parse_event_market_roster(&exp_ev).unwrap();
        assert_eq!(
            calculate_organizer_fee_sats_for_roster_at(100_000, &parsed_exp, 1_799_999_999)
                .unwrap(),
            2_500
        );
        assert!(
            calculate_organizer_fee_sats_for_roster_at(100_000, &parsed_exp, 1_800_000_000)
                .is_err()
        );
        assert!(
            calculate_organizer_fee_sats_for_roster_at(100_000, &parsed_exp, 1_800_000_001)
                .is_err()
        );
    }
}
