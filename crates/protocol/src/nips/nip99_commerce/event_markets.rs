//! Event Markets v1 & v2 Protocol (`kind 30409` rosters, `kind 3841`
//! organizer-signed `seq = 0` authorization DAG, `kind 30410` per-occurrence
//! product assignments, and in-person pickup claim code commitments).

use crate::sort::CompactSortExt;
use crate::event::{build_naddr, tag_lists, tag_value, tag_values};
use crate::validation::is_valid_http_url;
use nostr::event::{Event, Tag};
use nostr::key::PublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

use super::{
    normalize_coordinate, parse_coord_parts, KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT,
    KIND_EVENT_MARKET_AUTH, WIRE_EVENT_RECEIPT_DOMAIN, WIRE_TAG_EVENT_FEE, WIRE_TAG_OPENMARKETS,
    WIRE_TAG_STOCK_POOL,
};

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

/// Optional organizer fee terms declared on an Event Market roster (`kind 30409`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMarketOrganizerFee {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flat_sats: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Calculate organizer fee in satoshis for an Event Market order subtotal.
pub fn calculate_organizer_fee_sats(subtotal_sats: u64, fee: &EventMarketOrganizerFee) -> u64 {
    if !fee.state.eq_ignore_ascii_case("active") {
        return 0;
    }
    let bps_fee = fee
        .fee_bps
        .map(|bps| ((subtotal_sats as u128) * (bps as u128) + 5_000) / 10_000)
        .unwrap_or(0) as u64;
    bps_fee.saturating_add(fee.flat_sats.unwrap_or(0))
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
    pub repair: Option<EventAuthRepairRef>,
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
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_organizer_fee_tag(event: &Event) -> Option<EventMarketOrganizerFee> {
    let values = tag_lists(event, WIRE_TAG_EVENT_FEE).into_iter().next()?;
    let version = values.first()?.trim();
    if version != "1" {
        return None;
    }
    let state = values.get(1)?.trim().to_ascii_lowercase();
    if state.is_empty() {
        return None;
    }
    let fee_bps = values.get(2).and_then(|s| s.trim().parse::<u32>().ok());
    let flat_sats = values.get(3).and_then(|s| s.trim().parse::<u64>().ok());
    let currency = values
        .get(4)
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let note = values
        .get(5)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(EventMarketOrganizerFee {
        state,
        fee_bps,
        flat_sats,
        currency,
        note,
    })
}

/// Parse an Event Market Roster (`kind 30409`), accepting both v2
/// (`["event_market", "2", status]` + NIP-52 linked metadata) and legacy v1.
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

    // v2 structured merchant tags: ["merchant", pubkey, handoff_mode, assignment_label?]
    for vals in tag_lists(event, "merchant") {
        let Some(raw_pk) = vals.first() else {
            continue;
        };
        let norm = raw_pk.trim().to_ascii_lowercase();
        if !is_hex_64(&norm) || !seen_merchants.insert(norm.clone()) {
            continue;
        }
        let handoff_mode = vals
            .get(1)
            .map(|s| EventPickupHandoffMode::from_str_lossy(s))
            .unwrap_or_default();
        let assignment_label = vals
            .get(2)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        merchants.push(EventRosterMerchant {
            pubkey: norm,
            handoff_mode,
            assignment_label,
        });
    }

    // Legacy v1 `p` tags (additive fallback)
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

    let merchant_pubkeys: Vec<String> = merchants.iter().map(|m| m.pubkey.clone()).collect();

    let banner = tag_value(event, "image")
        .or_else(|| tag_value(event, "banner"))
        .filter(|u| is_valid_http_url(u.trim()));

    let status = v2_marker
        .as_ref()
        .and_then(|vals| vals.get(1))
        .map(|s| EventMarketStatus::from_str_lossy(s))
        .or_else(|| tag_value(event, "status").map(|s| EventMarketStatus::from_str_lossy(&s)))
        .unwrap_or_default();

    let prev_event_id = tag_value(event, "prev")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_hex_64(s));

    let organizer_fee = parse_organizer_fee_tag(event);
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
        description: Some(event.content.clone()).filter(|s| !s.trim().is_empty()),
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
    })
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

    let state = match tag_value(event, "state")
        .or_else(|| tag_value(event, "status"))
        .as_deref()
        .map(str::trim)
    {
        Some("revoked") | Some("inactive") | Some("declined") => EventMarketAuthState::Revoked,
        Some("active") => EventMarketAuthState::Active,
        None => EventMarketAuthState::Active,
        Some(other) => return Err(format!("Unsupported event market auth state '{other}'")),
    };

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
        _ => None,
    };

    let author_pubkey = event.pubkey.to_hex().to_ascii_lowercase();
    let is_v2 = has_v2_marker || seq.is_some() || !tag_values(event, "auth_parent").is_empty();

    let merchant_pubkey = if is_v2 {
        tag_value(event, "p")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| is_hex_64(s))
            .ok_or("Missing required merchant 'p' tag on v2 kind 3841 authorization")?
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

    let repair = if let Some(vals) = tag_lists(event, "repair").into_iter().next() {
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
        Some(EventAuthRepairRef {
            deletion_event_id: del_id,
            target_event_id: target_id,
        })
    } else {
        None
    };

    Ok(EventMarketAuthTransition {
        event_id: event.id.to_hex().to_ascii_lowercase(),
        author_pubkey,
        market_coordinate,
        market_organizer_pubkey,
        merchant_pubkey,
        state,
        seq,
        parents,
        repair,
        created_at: event.created_at.as_secs(),
        is_v2,
    })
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

/// Fork-safe 8-state reducer for organizer-signed v2 `kind 3841` authorization DAGs.
///
/// Exact invariants enforced:
/// - Only transitions signed by `organizer_pubkey` for `(market_coordinate, merchant_pubkey)` are admitted.
/// - Root grants (`parents.is_empty()`) MUST have **`seq == 0`**.
/// - Child transitions MUST satisfy **`seq == 1 + max(parent.seq)`**.
/// - Valid `repair` requires `transition.event_id != repair.target_event_id` AND
///   `descends_from(transition, repair.target_event_id)`.
/// - Conflicting active tips return `EventAuthReductionState::Conflicting` — never
///   resolved by timestamp alone.
pub fn reduce_event_market_auth_dag(
    market_coordinate: &str,
    organizer_pubkey: &str,
    merchant_pubkey: &str,
    transitions: &[EventMarketAuthTransition],
    deleted_event_ids: &HashSet<String>,
) -> EventAuthReductionState {
    let norm_market = match normalize_coordinate(market_coordinate) {
        Some(c) => c,
        None => return EventAuthReductionState::Malformed {
            reason: "Invalid market coordinate".to_string(),
        },
    };
    let org_lower = organizer_pubkey.trim().to_ascii_lowercase();
    let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();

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
        if let Some(rep) = &t.repair
            && (rep.target_event_id == t.event_id
                || !descends_from(&t.event_id, &rep.target_event_id, &by_id))
        {
            return EventAuthReductionState::Malformed {
                reason: format!(
                    "Repair transition {} does not strictly descend from target {}",
                    t.event_id, rep.target_event_id
                ),
            };
        }
    }

    // Collect deleted tips vs live tips (nodes with no outgoing children)
    let mut tips: Vec<&EventMarketAuthTransition> = relevant
        .iter()
        .copied()
        .filter(|t| !children_by_parent.contains_key(t.event_id.as_str()))
        .collect();
    tips.sort_compact_by(|a, b| a.event_id.cmp(&b.event_id));

    let deleted_tips: Vec<String> = tips
        .iter()
        .filter(|t| deleted_event_ids.contains(&t.event_id))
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

    // Also check if a deleted ancestor lacks a valid repair descendant
    let repaired_targets: HashSet<&str> = relevant
        .iter()
        .filter_map(|t| t.repair.as_ref().map(|r| r.target_event_id.as_str()))
        .collect();
    for t in &relevant {
        if deleted_event_ids.contains(&t.event_id) && !repaired_targets.contains(t.event_id.as_str())
        {
            return EventAuthReductionState::Deleted {
                tip_ids: vec![t.event_id.clone()],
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

fn parse_stock_pool_tag(event: &Event) -> Option<EventStockPool> {
    let vals = tag_lists(event, WIRE_TAG_STOCK_POOL).into_iter().next()?;
    if vals.first()?.trim() != "1" {
        return None;
    }
    let state = vals.get(1)?.trim().to_ascii_lowercase();
    let pool_id = vals.get(2)?.trim().to_string();
    let organizer_pubkey = vals.get(3)?.trim().to_ascii_lowercase();
    if pool_id.is_empty() || !is_hex_64(&organizer_pubkey) {
        return None;
    }
    let quantity = vals.get(4)?.trim().parse::<u32>().ok()?;
    let imported_quantity = vals
        .get(5)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    Some(EventStockPool {
        state,
        pool_id,
        organizer_pubkey,
        quantity,
        imported_quantity,
    })
}

/// Parse an Event Market Occurrence Product Assignment (`kind 30410`), supporting
/// both v2 (`["inventory", "tracked", qty]` + `openmarkets` marker) and v1.
pub fn parse_event_market_assignment(event: &Event) -> Result<EventMarketAssignment, String> {
    if event.kind.as_u16() != KIND_EVENT_MARKET_ASSIGNMENT {
        return Err(format!(
            "Expected kind {KIND_EVENT_MARKET_ASSIGNMENT}, got {}",
            event.kind.as_u16()
        ));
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
    if author_pubkey != market_org && author_pubkey != product_merchant {
        return Err("Assignment author must be either market organizer or product merchant".into());
    }

    let is_v2 = tag_lists(event, WIRE_TAG_OPENMARKETS).iter().any(|vals| {
        vals.first().map(|s| s.trim()) == Some("event-market-assignment")
            && vals.get(1).map(|s| s.trim()) == Some("1")
    });

    let state = match tag_value(event, "state").as_deref() {
        Some("removed") => EventAssignmentState::Removed,
        _ => EventAssignmentState::Active,
    };

    // v2 shape: ["inventory", "tracked", "<qty>"] or ["inventory", "untracked"]
    // v1 fallback: ["inventory", "tracked"] + ["quantity", "<qty>"]
    let inventory = if let Some(inv_vals) = tag_lists(event, "inventory").into_iter().next() {
        match inv_vals.first().map(|s| s.trim()) {
            Some("tracked") => {
                let qty = inv_vals
                    .get(1)
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .or_else(|| {
                        tag_value(event, "quantity")
                            .or_else(|| tag_value(event, "stock"))
                            .and_then(|v| v.trim().parse::<u32>().ok())
                    })
                    .unwrap_or(0);
                EventAssignmentInventory::Tracked(qty)
            }
            Some("untracked") => EventAssignmentInventory::Untracked,
            _ => EventAssignmentInventory::Untracked,
        }
    } else if let Some(qty) = tag_value(event, "quantity").and_then(|v| v.parse::<u32>().ok()) {
        EventAssignmentInventory::Tracked(qty)
    } else {
        EventAssignmentInventory::Untracked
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

    let stock_pool = parse_stock_pool_tag(event);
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

    match inventory {
        EventAssignmentInventory::Tracked(qty) => match product_stock {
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
        },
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

/// Build Open Markets v2 tags for publishing an Event Market Roster (`kind 30409`).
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
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![schedule_coordinate.to_string()]),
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
    if let Some(fee) = organizer_fee {
        tags.push(Tag::custom(
            WIRE_TAG_EVENT_FEE,
            vec![
                "1".to_string(),
                fee.state.clone(),
                fee.fee_bps.map(|v| v.to_string()).unwrap_or_default(),
                fee.flat_sats.map(|v| v.to_string()).unwrap_or_default(),
                fee.currency.clone().unwrap_or_default(),
                fee.note.clone().unwrap_or_default(),
            ],
        ));
    }

    let mut seen = HashSet::new();
    for m in merchants {
        let norm = m.pubkey.trim().to_ascii_lowercase();
        if is_hex_64(&norm) && seen.insert(norm.clone()) {
            let mut vals = vec![norm.clone(), m.handoff_mode.as_str().to_string()];
            if let Some(label) = m
                .assignment_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                vals.push(label.to_string());
            }
            tags.push(Tag::custom("merchant", vals));
            if let Ok(pubkey) = PublicKey::from_hex(&norm) {
                tags.push(Tag::public_key(pubkey));
            }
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

/// Build organizer-signed v2 `kind 3841` Event Market Authorization DAG tags.
pub fn build_event_market_auth_v2_tags(
    market_coordinate: &str,
    merchant_pubkey: &str,
    state: EventMarketAuthState,
    seq: u64,
    parents: &[String],
    repair: Option<&EventAuthRepairRef>,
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
    if let Some(rep) = repair {
        tags.push(Tag::custom(
            "repair",
            vec![
                rep.deletion_event_id.trim().to_ascii_lowercase(),
                rep.target_event_id.trim().to_ascii_lowercase(),
            ],
        ));
    }
    tags.push(Tag::custom(
        "alt",
        vec!["Open Markets event merchant authorization".to_string()],
    ));
    tags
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
            vec!["Open Markets event occurrence product assignment".to_string()],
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

/// Compute the deterministic SHA-256 commitment for an in-person Event Market
/// pickup receipt QR payload:
/// `sha256(compact_json([WIRE_EVENT_RECEIPT_DOMAIN, 1, order_id, merchant_pk_lower, claim_secret]))`.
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

/// Verify an in-person Event Market pickup receipt commitment.
pub fn verify_event_receipt_commitment(
    commitment_hex: &str,
    order_id: &str,
    merchant_pubkey: &str,
    claim_secret: &str,
) -> bool {
    let expected = compute_event_receipt_commitment(order_id, merchant_pubkey, claim_secret);
    commitment_hex.trim().eq_ignore_ascii_case(&expected)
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
                flat_sats: Some(500),
                currency: Some("SATS".into()),
                note: Some("2.5% + 500 sats".into()),
            }),
            &["farmers".into()],
        );
        let ev = EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "")
            .tags(tags)
            .finalize(&organizer)
            .unwrap();
        let roster = parse_event_market_roster(&ev).expect("parse v2 roster");
        assert_eq!(roster.protocol_version, 2);
        assert_eq!(roster.title, "");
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
        assert_eq!(calculate_organizer_fee_sats(100_000, fee), 3_000);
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
    }
}
