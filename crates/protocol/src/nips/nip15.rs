//! NIP-15 Nostr Marketplace (Read-Only) Protocol Parsing Utilities.
//!
//! Parses legacy NIP-15 marketplace events for read-only display, quote embeds,
//! `naddr` resolution, and the dedicated legacy stalls view:
//! - Kind 30017: Stall (merchant shop definition & shipping zones)
//! - Kind 30018: Product (stall item listing)
//! - Kind 30019: Marketplace UI / Curation (merchant directory)
//! - Kind 30020: Auction (timed stall auction)
//! - Kind 1021: Auction Bid
//! - Kind 1022: Auction Bid Status Confirmation

use crate::event::{build_naddr, tag_value, tag_values};
use crate::validation::is_valid_http_url;
use nostr::event::Event;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const KIND_STALL: u16 = 30017;
pub const KIND_PRODUCT: u16 = 30018;
pub const KIND_MARKETPLACE: u16 = 30019;
pub const KIND_AUCTION: u16 = 30020;
pub const KIND_AUCTION_BID: u16 = 1021;
pub const KIND_AUCTION_BID_STATUS: u16 = 1022;

/// A shipping zone declared on a NIP-15 stall (kind 30017).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15ShippingZone {
    pub id: String,
    pub name: Option<String>,
    pub cost: Option<f64>,
    pub regions: Vec<String>,
}

/// Parsed NIP-15 Stall (kind 30017).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15Stall {
    pub d_tag: String,
    pub id: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub name: String,
    pub description: Option<String>,
    pub currency: String,
    pub shipping: Vec<Nip15ShippingZone>,
}

/// Product-level extra shipping cost referencing a stall shipping zone ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15ProductShipping {
    pub id: String,
    pub cost: f64,
}

/// Parsed NIP-15 Product (kind 30018).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15Product {
    pub d_tag: String,
    pub id: String,
    pub stall_id: String,
    pub stall_coordinate: String,
    pub stall_naddr: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub name: String,
    pub description: Option<String>,
    pub images: Vec<String>,
    pub currency: String,
    pub price: f64,
    pub quantity: Option<i64>,
    pub specs: Vec<(String, String)>,
    pub shipping: Vec<Nip15ProductShipping>,
    pub categories: Vec<String>,
}

impl Nip15Product {
    pub fn is_in_stock(&self) -> bool {
        self.quantity.map(|q| q > 0).unwrap_or(true)
    }
}

/// Parsed NIP-15 Marketplace curation event (kind 30019).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15Marketplace {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub name: String,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub banner: Option<String>,
    pub merchants: Vec<String>,
}

/// Parsed NIP-15 Auction (kind 30020).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Nip15Auction {
    pub d_tag: String,
    pub id: String,
    pub stall_id: String,
    pub stall_coordinate: String,
    pub stall_naddr: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub name: String,
    pub description: Option<String>,
    pub images: Vec<String>,
    pub currency: String,
    pub starting_bid: f64,
    pub start_date: Option<u64>,
    pub duration: Option<u64>,
    pub specs: Vec<(String, String)>,
    pub shipping: Vec<Nip15ProductShipping>,
    pub categories: Vec<String>,
}

/// Parsed NIP-15 Auction Bid (kind 1021).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nip15Bid {
    pub event_id: String,
    pub bidder_pubkey: String,
    pub auction_event_id: String,
    pub amount_sats: u64,
    pub created_at: u64,
}

/// Merchant bid confirmation status (kind 1022).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Nip15BidStatusKind {
    Accepted,
    Rejected,
    Pending,
    Winner,
}

impl Nip15BidStatusKind {
    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "accepted" => Some(Self::Accepted),
            "rejected" => Some(Self::Rejected),
            "pending" => Some(Self::Pending),
            "winner" => Some(Self::Winner),
            _ => None,
        }
    }
}

/// Parsed NIP-15 Auction Bid Status event (kind 1022).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nip15BidStatus {
    pub event_id: String,
    pub merchant_pubkey: String,
    pub bid_event_id: String,
    pub auction_event_id: Option<String>,
    pub status: Nip15BidStatusKind,
    pub message: Option<String>,
    pub duration_extended: Option<u64>,
    pub created_at: u64,
}

/// Computed phase of a NIP-15 auction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Nip15AuctionPhase {
    Upcoming,
    Live,
    Ended,
    Unscheduled,
}

/// Computed summary for a NIP-15 auction given its bids, merchant confirmations, and current time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nip15AuctionSummary {
    pub phase: Nip15AuctionPhase,
    pub ends_at: Option<u64>,
    pub bid_count: usize,
    pub highest_confirmed_bid: Option<u64>,
    pub highest_unconfirmed_bid: Option<u64>,
    pub winner_pubkey: Option<String>,
}

// --- Raw JSON wire shapes ---

#[derive(Deserialize)]
struct RawStallShipping {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    cost: Option<f64>,
    #[serde(default)]
    regions: Vec<String>,
    #[serde(default)]
    countries: Vec<String>,
}

#[derive(Deserialize)]
struct RawStallContent {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    shipping: Vec<RawStallShipping>,
}

#[derive(Deserialize)]
struct RawProductShipping {
    #[serde(default)]
    id: String,
    #[serde(default)]
    cost: Option<f64>,
}

#[derive(Deserialize)]
struct RawProductContent {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    stall_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    price: Option<f64>,
    #[serde(default)]
    quantity: Option<i64>,
    #[serde(default)]
    specs: Vec<Vec<String>>,
    #[serde(default)]
    shipping: Vec<RawProductShipping>,
}

#[derive(Deserialize)]
struct RawMarketplaceUi {
    #[serde(default)]
    picture: Option<String>,
    #[serde(default)]
    banner: Option<String>,
}

#[derive(Deserialize)]
struct RawMarketplaceContent {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    ui: Option<RawMarketplaceUi>,
    #[serde(default)]
    merchants: Vec<String>,
}

#[derive(Deserialize)]
struct RawAuctionContent {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    stall_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    starting_bid: Option<f64>,
    #[serde(default)]
    start_date: Option<u64>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default)]
    specs: Vec<Vec<String>>,
    #[serde(default)]
    shipping: Vec<RawProductShipping>,
}

#[derive(Deserialize)]
struct RawBidStatusContent {
    #[serde(default)]
    status: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    duration_extended: Option<u64>,
}

fn clean_opt(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn clean_url(s: Option<String>) -> Option<String> {
    clean_opt(s).filter(|u| is_valid_http_url(u))
}

fn parse_specs(raw: Vec<Vec<String>>) -> Vec<(String, String)> {
    raw.into_iter()
        .filter_map(|pair| {
            let k = pair.first()?.trim().to_string();
            let v = pair.get(1)?.trim().to_string();
            if k.is_empty() || v.is_empty() {
                None
            } else {
                Some((k, v))
            }
        })
        .collect()
}

fn parse_product_shipping(raw: Vec<RawProductShipping>) -> Vec<Nip15ProductShipping> {
    raw.into_iter()
        .filter_map(|s| {
            let id = s.id.trim().to_string();
            let cost = s.cost?;
            if id.is_empty() || !cost.is_finite() || cost < 0.0 {
                None
            } else {
                Some(Nip15ProductShipping { id, cost })
            }
        })
        .collect()
}

/// Parse a NIP-15 Stall event (kind 30017).
pub fn parse_stall(event: &Event) -> Result<Nip15Stall, String> {
    if event.kind.as_u16() != KIND_STALL {
        return Err(format!(
            "Expected kind {KIND_STALL}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 stall event signature: {e}"))?;
    let raw: RawStallContent = serde_json::from_str(&event.content)
        .map_err(|e| format!("Invalid NIP-15 stall JSON: {e}"))?;
    let d_tag = tag_value(event, "d")
        .or_else(|| clean_opt(raw.id.clone()))
        .ok_or("Missing stall d-tag / id")?;
    let id = clean_opt(raw.id).unwrap_or_else(|| d_tag.clone());
    let name = clean_opt(raw.name).ok_or("Missing stall name")?;
    let pubkey = event.pubkey.to_hex();
    let coordinate = format!("{KIND_STALL}:{pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_STALL, &pubkey, &d_tag).unwrap_or_default();
    let currency = clean_opt(raw.currency)
        .unwrap_or_else(|| "sat".to_string())
        .to_ascii_uppercase();
    let shipping = raw
        .shipping
        .into_iter()
        .filter_map(|z| {
            let zid = z.id.trim().to_string();
            if zid.is_empty() && z.name.as_deref().unwrap_or("").trim().is_empty() {
                return None;
            }
            let mut regions = z.regions;
            for c in z.countries {
                if !regions.contains(&c) {
                    regions.push(c);
                }
            }
            let cost = z.cost.filter(|c| c.is_finite() && *c >= 0.0);
            Some(Nip15ShippingZone {
                id: zid,
                name: clean_opt(z.name),
                cost,
                regions,
            })
        })
        .collect();

    Ok(Nip15Stall {
        d_tag,
        id,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        name,
        description: clean_opt(raw.description),
        currency,
        shipping,
    })
}

/// Parse a NIP-15 Product event (kind 30018).
pub fn parse_product(event: &Event) -> Result<Nip15Product, String> {
    if event.kind.as_u16() != KIND_PRODUCT {
        return Err(format!(
            "Expected kind {KIND_PRODUCT}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 product event signature: {e}"))?;
    let raw: RawProductContent = serde_json::from_str(&event.content)
        .map_err(|e| format!("Invalid NIP-15 product JSON: {e}"))?;
    let d_tag = tag_value(event, "d")
        .or_else(|| clean_opt(raw.id.clone()))
        .ok_or("Missing product d-tag / id")?;
    let id = clean_opt(raw.id).unwrap_or_else(|| d_tag.clone());
    let name = clean_opt(raw.name).ok_or("Missing product name")?;
    let price = raw
        .price
        .filter(|p| p.is_finite() && *p >= 0.0)
        .ok_or("Missing or invalid product price")?;
    let stall_id = clean_opt(raw.stall_id).unwrap_or_default();
    let pubkey = event.pubkey.to_hex();
    let coordinate = format!("{KIND_PRODUCT}:{pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_PRODUCT, &pubkey, &d_tag).unwrap_or_default();
    let stall_coordinate = if stall_id.is_empty() {
        String::new()
    } else {
        format!("{KIND_STALL}:{pubkey}:{stall_id}")
    };
    let stall_naddr = if stall_id.is_empty() {
        String::new()
    } else {
        build_naddr(KIND_STALL, &pubkey, &stall_id).unwrap_or_default()
    };
    let images = raw
        .images
        .into_iter()
        .filter(|u| is_valid_http_url(u.trim()))
        .map(|u| u.trim().to_string())
        .collect();
    let currency = clean_opt(raw.currency)
        .unwrap_or_else(|| "sat".to_string())
        .to_ascii_uppercase();

    Ok(Nip15Product {
        d_tag,
        id,
        stall_id,
        stall_coordinate,
        stall_naddr,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        name,
        description: clean_opt(raw.description),
        images,
        currency,
        price,
        quantity: raw.quantity,
        specs: parse_specs(raw.specs),
        shipping: parse_product_shipping(raw.shipping),
        categories: tag_values(event, "t"),
    })
}

/// Parse a NIP-15 Marketplace curation event (kind 30019).
pub fn parse_marketplace(event: &Event) -> Result<Nip15Marketplace, String> {
    if event.kind.as_u16() != KIND_MARKETPLACE {
        return Err(format!(
            "Expected kind {KIND_MARKETPLACE}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 marketplace event signature: {e}"))?;
    let raw: RawMarketplaceContent = serde_json::from_str(&event.content)
        .map_err(|e| format!("Invalid NIP-15 marketplace JSON: {e}"))?;
    let d_tag = tag_value(event, "d").unwrap_or_default();
    let name = clean_opt(raw.name).ok_or("Missing marketplace name")?;
    let pubkey = event.pubkey.to_hex();
    let coordinate = format!("{KIND_MARKETPLACE}:{pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_MARKETPLACE, &pubkey, &d_tag).unwrap_or_default();
    let (picture, banner) = match raw.ui {
        Some(ui) => (clean_url(ui.picture), clean_url(ui.banner)),
        None => (None, None),
    };
    let mut merchants: Vec<String> = Vec::new();
    for m in raw.merchants {
        let trimmed = m.trim().to_ascii_lowercase();
        if trimmed.len() == 64
            && trimmed.chars().all(|c| c.is_ascii_hexdigit())
            && !merchants.contains(&trimmed)
        {
            merchants.push(trimmed);
        }
    }

    Ok(Nip15Marketplace {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        name,
        about: clean_opt(raw.about),
        picture,
        banner,
        merchants,
    })
}

/// Parse a NIP-15 Auction event (kind 30020).
pub fn parse_auction(event: &Event) -> Result<Nip15Auction, String> {
    if event.kind.as_u16() != KIND_AUCTION {
        return Err(format!(
            "Expected kind {KIND_AUCTION}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 auction event signature: {e}"))?;
    let raw: RawAuctionContent = serde_json::from_str(&event.content)
        .map_err(|e| format!("Invalid NIP-15 auction JSON: {e}"))?;
    let d_tag = tag_value(event, "d")
        .or_else(|| clean_opt(raw.id.clone()))
        .ok_or("Missing auction d-tag / id")?;
    let id = clean_opt(raw.id).unwrap_or_else(|| d_tag.clone());
    let name = clean_opt(raw.name).ok_or("Missing auction name")?;
    let starting_bid = raw
        .starting_bid
        .filter(|b| b.is_finite() && *b >= 0.0)
        .unwrap_or(0.0);
    let stall_id = clean_opt(raw.stall_id).unwrap_or_default();
    let pubkey = event.pubkey.to_hex();
    let coordinate = format!("{KIND_AUCTION}:{pubkey}:{d_tag}");
    let naddr = build_naddr(KIND_AUCTION, &pubkey, &d_tag).unwrap_or_default();
    let stall_coordinate = if stall_id.is_empty() {
        String::new()
    } else {
        format!("{KIND_STALL}:{pubkey}:{stall_id}")
    };
    let stall_naddr = if stall_id.is_empty() {
        String::new()
    } else {
        build_naddr(KIND_STALL, &pubkey, &stall_id).unwrap_or_default()
    };
    let images = raw
        .images
        .into_iter()
        .filter(|u| is_valid_http_url(u.trim()))
        .map(|u| u.trim().to_string())
        .collect();
    let currency = clean_opt(raw.currency)
        .unwrap_or_else(|| "sats".to_string())
        .to_ascii_uppercase();

    Ok(Nip15Auction {
        d_tag,
        id,
        stall_id,
        stall_coordinate,
        stall_naddr,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        name,
        description: clean_opt(raw.description),
        images,
        currency,
        starting_bid,
        start_date: raw.start_date,
        duration: raw.duration,
        specs: parse_specs(raw.specs),
        shipping: parse_product_shipping(raw.shipping),
        categories: tag_values(event, "t"),
    })
}

/// Parse a NIP-15 Auction Bid (kind 1021).
pub fn parse_bid(event: &Event) -> Result<Nip15Bid, String> {
    if event.kind.as_u16() != KIND_AUCTION_BID {
        return Err(format!(
            "Expected kind {KIND_AUCTION_BID}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 bid event signature: {e}"))?;
    let auction_event_id = tag_value(event, "e").ok_or("Missing auction 'e' tag on bid")?;
    let amount_sats = event
        .content
        .trim()
        .parse::<u64>()
        .map_err(|_| "Invalid numeric bid amount")?;
    Ok(Nip15Bid {
        event_id: event.id.to_hex(),
        bidder_pubkey: event.pubkey.to_hex(),
        auction_event_id,
        amount_sats,
        created_at: event.created_at.as_secs(),
    })
}

/// Parse a NIP-15 Auction Bid Status confirmation (kind 1022).
pub fn parse_bid_status(event: &Event) -> Result<Nip15BidStatus, String> {
    if event.kind.as_u16() != KIND_AUCTION_BID_STATUS {
        return Err(format!(
            "Expected kind {KIND_AUCTION_BID_STATUS}, got {}",
            event.kind.as_u16()
        ));
    }
    event
        .verify()
        .map_err(|e| format!("Invalid NIP-15 bid status event signature: {e}"))?;
    let e_tags = tag_values(event, "e");
    let bid_event_id = e_tags
        .first()
        .cloned()
        .ok_or("Missing bid 'e' tag on bid status")?;
    let auction_event_id = e_tags.get(1).cloned();
    let raw: RawBidStatusContent = serde_json::from_str(&event.content)
        .map_err(|e| format!("Invalid NIP-15 bid status JSON: {e}"))?;
    let status = Nip15BidStatusKind::from_str_lossy(&raw.status)
        .ok_or_else(|| format!("Unknown bid status '{}'", raw.status))?;

    Ok(Nip15BidStatus {
        event_id: event.id.to_hex(),
        merchant_pubkey: event.pubkey.to_hex(),
        bid_event_id,
        auction_event_id,
        status,
        message: clean_opt(raw.message),
        duration_extended: raw.duration_extended,
        created_at: event.created_at.as_secs(),
    })
}

/// Resolve the authoritative latest merchant-signed `kind 1022` bid status for each
/// valid `kind 1021` bid on `auction`, enforcing:
/// - `status.merchant_pubkey == auction.pubkey` (case-insensitive)
/// - `status.auction_event_id == Some(auction.event_id)` (bound to this auction)
/// - `status.bid_event_id` matches a valid `kind 1021` bid bound to `auction.event_id`
/// - Deterministic tie-breaking by `(created_at, event_id)` (highest wins).
pub fn latest_verified_bid_statuses<'a>(
    auction: &Nip15Auction,
    bids: &[Nip15Bid],
    statuses: &'a [Nip15BidStatus],
) -> HashMap<String, &'a Nip15BidStatus> {
    let valid_bid_ids: std::collections::HashSet<String> = bids
        .iter()
        .filter(|b| b.auction_event_id.eq_ignore_ascii_case(&auction.event_id))
        .map(|b| b.event_id.to_ascii_lowercase())
        .collect();

    let mut latest_by_bid: HashMap<String, &'a Nip15BidStatus> = HashMap::new();
    let mut seen_status_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    for st in statuses {
        if !st.merchant_pubkey.eq_ignore_ascii_case(&auction.pubkey) {
            continue;
        }
        if !st
            .auction_event_id
            .as_deref()
            .is_some_and(|aid| aid.eq_ignore_ascii_case(&auction.event_id))
        {
            continue;
        }
        let bid_key = st.bid_event_id.to_ascii_lowercase();
        if !valid_bid_ids.contains(&bid_key) {
            continue;
        }
        if !seen_status_ids.insert(st.event_id.to_ascii_lowercase()) {
            continue;
        }
        latest_by_bid
            .entry(bid_key)
            .and_modify(|prev| {
                let cand_key = (st.created_at, st.event_id.to_ascii_lowercase());
                let prev_key = (prev.created_at, prev.event_id.to_ascii_lowercase());
                if cand_key > prev_key {
                    *prev = st;
                }
            })
            .or_insert(st);
    }

    latest_by_bid
}

/// Compute an auction's current phase, end time (including merchant extensions),
/// and highest confirmed / unconfirmed bids.
pub fn summarize_auction(
    auction: &Nip15Auction,
    bids: &[Nip15Bid],
    statuses: &[Nip15BidStatus],
    now_secs: u64,
) -> Nip15AuctionSummary {
    // Deduplicate valid bids bound to this auction by event_id.
    let mut seen_bid_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut valid_bids: Vec<&Nip15Bid> = Vec::new();
    for bid in bids {
        if !bid.auction_event_id.eq_ignore_ascii_case(&auction.event_id) {
            continue;
        }
        if seen_bid_ids.insert(bid.event_id.to_ascii_lowercase()) {
            valid_bids.push(bid);
        }
    }

    let latest_status_by_bid = latest_verified_bid_statuses(auction, bids, statuses);

    // Sum `duration_extended` only from deduplicated, author-verified, auction-bound,
    // valid-bid-bound `kind 1022` statuses (deduplicated per status event ID AND per bid
    // using the latest authoritative status for each bid to prevent replay inflation).
    let mut total_extension: u64 = 0;
    let mut seen_status_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for st in statuses {
        if !st.merchant_pubkey.eq_ignore_ascii_case(&auction.pubkey) {
            continue;
        }
        if !st
            .auction_event_id
            .as_deref()
            .is_some_and(|aid| aid.eq_ignore_ascii_case(&auction.event_id))
        {
            continue;
        }
        let bid_key = st.bid_event_id.to_ascii_lowercase();
        if !seen_bid_ids.contains(&bid_key) {
            continue;
        }
        if !seen_status_ids.insert(st.event_id.to_ascii_lowercase()) {
            continue;
        }
        if latest_status_by_bid
            .get(&bid_key)
            .is_some_and(|latest| latest.event_id.eq_ignore_ascii_case(&st.event_id))
            && let Some(ext) = st.duration_extended
        {
            total_extension = total_extension.saturating_add(ext);
        }
    }

    let mut bid_count = 0usize;
    let mut highest_confirmed: Option<u64> = None;
    let mut highest_unconfirmed: Option<u64> = None;
    let mut winner_pubkey: Option<String> = None;

    for bid in valid_bids {
        let bid_key = bid.event_id.to_ascii_lowercase();
        match latest_status_by_bid.get(&bid_key) {
            Some(st) if st.status == Nip15BidStatusKind::Rejected => continue,
            Some(st) if st.status == Nip15BidStatusKind::Winner => {
                bid_count += 1;
                highest_confirmed = Some(
                    highest_confirmed
                        .map(|h| h.max(bid.amount_sats))
                        .unwrap_or(bid.amount_sats),
                );
                winner_pubkey = Some(bid.bidder_pubkey.clone());
            }
            Some(st) if st.status == Nip15BidStatusKind::Accepted => {
                bid_count += 1;
                highest_confirmed = Some(
                    highest_confirmed
                        .map(|h| h.max(bid.amount_sats))
                        .unwrap_or(bid.amount_sats),
                );
            }
            _ => {
                bid_count += 1;
                highest_unconfirmed = Some(
                    highest_unconfirmed
                        .map(|h| h.max(bid.amount_sats))
                        .unwrap_or(bid.amount_sats),
                );
            }
        }
    }

    let ends_at = match (auction.start_date, auction.duration) {
        (Some(start), Some(dur)) => Some(start.saturating_add(dur).saturating_add(total_extension)),
        _ => None,
    };

    let phase = if winner_pubkey.is_some() {
        Nip15AuctionPhase::Ended
    } else {
        match (auction.start_date, ends_at) {
            (Some(start), _) if now_secs < start => Nip15AuctionPhase::Upcoming,
            (_, Some(end)) if now_secs >= end => Nip15AuctionPhase::Ended,
            (Some(_), Some(_)) => Nip15AuctionPhase::Live,
            _ => Nip15AuctionPhase::Unscheduled,
        }
    };

    Nip15AuctionSummary {
        phase,
        ends_at,
        bid_count,
        highest_confirmed_bid: highest_confirmed,
        highest_unconfirmed_bid: highest_unconfirmed,
        winner_pubkey,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind, Tag};

    fn sign(keys: &Keys, kind: u16, content: &str, tags: Vec<Tag>) -> Event {
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(tags)
            .finalize(keys)
            .expect("sign test event")
    }

    #[test]
    fn test_parse_stall_and_product() {
        let keys = Keys::generate();
        let stall_json = r#"{
            "id": "coffee-roasters",
            "name": "Nostr Roasters",
            "description": "Small batch beans",
            "currency": "USD",
            "shipping": [
                {"id": "us", "name": "US Domestic", "cost": 5.0, "regions": ["US"]},
                {"id": "world", "name": "Worldwide", "cost": 18.5, "countries": ["CA", "EU"]}
            ]
        }"#;
        let stall_ev = sign(
            &keys,
            KIND_STALL,
            stall_json,
            vec![Tag::identifier("coffee-roasters")],
        );
        let stall = parse_stall(&stall_ev).expect("parse stall");
        assert_eq!(stall.name, "Nostr Roasters");
        assert_eq!(stall.currency, "USD");
        assert_eq!(stall.shipping.len(), 2);
        assert_eq!(stall.shipping[1].regions, vec!["CA", "EU"]);

        let prod_json = r#"{
            "id": "ethiopia-1lb",
            "stall_id": "coffee-roasters",
            "name": "Ethiopia Yirgacheffe",
            "description": "Washed light roast",
            "images": ["https://example.com/beans.jpg", "javascript:alert(1)"],
            "currency": "USD",
            "price": 19.5,
            "quantity": 12,
            "specs": [["Weight", "340g"], ["Roast", "Light"]],
            "shipping": [{"id": "us", "cost": 1.0}]
        }"#;
        let prod_ev = sign(
            &keys,
            KIND_PRODUCT,
            prod_json,
            vec![Tag::identifier("ethiopia-1lb"), Tag::hashtag("coffee")],
        );
        let product = parse_product(&prod_ev).expect("parse product");
        assert_eq!(product.name, "Ethiopia Yirgacheffe");
        assert_eq!(product.images, vec!["https://example.com/beans.jpg"]);
        assert_eq!(product.specs.len(), 2);
        assert_eq!(product.stall_coordinate, stall.coordinate);
        assert!(product.is_in_stock());
    }

    #[test]
    fn test_auction_summary_and_extensions() {
        let merchant = Keys::generate();
        let bidder_a = Keys::generate();
        let bidder_b = Keys::generate();

        let auction_json = r#"{
            "id": "signed-print",
            "stall_id": "art",
            "name": "Original Woodblock Print",
            "starting_bid": 50000,
            "start_date": 1700000000,
            "duration": 3600
        }"#;
        let auction_ev = sign(
            &merchant,
            KIND_AUCTION,
            auction_json,
            vec![Tag::identifier("signed-print")],
        );
        let auction = parse_auction(&auction_ev).expect("parse auction");

        let bid_a_ev = sign(
            &bidder_a,
            KIND_AUCTION_BID,
            "60000",
            vec![Tag::parse(["e", &auction.event_id]).unwrap()],
        );
        let bid_b_ev = sign(
            &bidder_b,
            KIND_AUCTION_BID,
            "85000",
            vec![Tag::parse(["e", &auction.event_id]).unwrap()],
        );
        let bid_a = parse_bid(&bid_a_ev).unwrap();
        let bid_b = parse_bid(&bid_b_ev).unwrap();

        let status_a_ev = sign(
            &merchant,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"accepted","duration_extended":300}"#,
            vec![
                Tag::parse(["e", &bid_a.event_id]).unwrap(),
                Tag::parse(["e", &auction.event_id]).unwrap(),
            ],
        );
        let status_b_ev = sign(
            &merchant,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"rejected","message":"spam"}"#,
            vec![
                Tag::parse(["e", &bid_b.event_id]).unwrap(),
                Tag::parse(["e", &auction.event_id]).unwrap(),
            ],
        );
        let st_a = parse_bid_status(&status_a_ev).unwrap();
        let st_b = parse_bid_status(&status_b_ev).unwrap();

        // Live with 300s extension (ends at 1700003900)
        let summary = summarize_auction(&auction, &[bid_a, bid_b], &[st_a, st_b], 1_700_003_700);
        assert_eq!(summary.phase, Nip15AuctionPhase::Live);
        assert_eq!(summary.ends_at, Some(1_700_003_900));
        assert_eq!(summary.bid_count, 1);
        assert_eq!(summary.highest_confirmed_bid, Some(60_000));
        assert_eq!(summary.highest_unconfirmed_bid, None);
    }

    #[test]
    fn test_nip15_signature_verification_and_bid_status_integrity() {
        let merchant = Keys::generate();
        let attacker = Keys::generate();
        let bidder = Keys::generate();

        // Tampered event content fails signature verification across NIP-15 parsers
        let stall_ev = sign(
            &merchant,
            KIND_STALL,
            r#"{"id":"s1","name":"Legit Stall","currency":"USD","shipping":[]}"#,
            vec![Tag::identifier("s1")],
        );
        let mut forged_stall_val = serde_json::to_value(&stall_ev).unwrap();
        forged_stall_val["content"] =
            serde_json::Value::String(r#"{"id":"s1","name":"Hacked Stall"}"#.to_string());
        let forged_stall: Event = serde_json::from_value(forged_stall_val).unwrap();
        assert!(parse_stall(&forged_stall).is_err());

        let auction_ev = sign(
            &merchant,
            KIND_AUCTION,
            r#"{"id":"a1","stall_id":"s1","name":"Print","starting_bid":1000,"start_date":1700000000,"duration":3600}"#,
            vec![Tag::identifier("a1")],
        );
        let auction = parse_auction(&auction_ev).unwrap();
        let mut forged_auction_val = serde_json::to_value(&auction_ev).unwrap();
        forged_auction_val["content"] =
            serde_json::Value::String(r#"{"id":"a1","name":"Fake"}"#.to_string());
        let forged_auction: Event = serde_json::from_value(forged_auction_val).unwrap();
        assert!(parse_auction(&forged_auction).is_err());

        let bid_ev = sign(
            &bidder,
            KIND_AUCTION_BID,
            "5000",
            vec![Tag::parse(["e", &auction.event_id]).unwrap()],
        );
        let bid = parse_bid(&bid_ev).unwrap();

        // 1) Spoofed status from attacker MUST be ignored
        let spoof_st_ev = sign(
            &attacker,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"rejected","duration_extended":99999}"#,
            vec![
                Tag::parse(["e", &bid.event_id]).unwrap(),
                Tag::parse(["e", &auction.event_id]).unwrap(),
            ],
        );
        let spoof_st = parse_bid_status(&spoof_st_ev).unwrap();

        // 2) Status missing/wrong auction_event_id MUST be ignored
        let wrong_auction_st_ev = sign(
            &merchant,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"accepted","duration_extended":999}"#,
            vec![
                Tag::parse(["e", &bid.event_id]).unwrap(),
                Tag::parse(["e", &"f".repeat(64)]).unwrap(),
            ],
        );
        let wrong_auction_st = parse_bid_status(&wrong_auction_st_ev).unwrap();

        // 3) Status targeting nonexistent bid MUST be ignored (no fake extension!)
        let ghost_bid_st_ev = sign(
            &merchant,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"accepted","duration_extended":888}"#,
            vec![
                Tag::parse(["e", &"a".repeat(64)]).unwrap(),
                Tag::parse(["e", &auction.event_id]).unwrap(),
            ],
        );
        let ghost_bid_st = parse_bid_status(&ghost_bid_st_ev).unwrap();

        // 4) Valid status delivered twice MUST NOT double-count duration_extended
        let valid_st_ev = sign(
            &merchant,
            KIND_AUCTION_BID_STATUS,
            r#"{"status":"accepted","duration_extended":300}"#,
            vec![
                Tag::parse(["e", &bid.event_id]).unwrap(),
                Tag::parse(["e", &auction.event_id]).unwrap(),
            ],
        );
        let valid_st = parse_bid_status(&valid_st_ev).unwrap();

        let summary = summarize_auction(
            &auction,
            &[bid.clone(), bid.clone()],
            &[
                spoof_st,
                wrong_auction_st,
                ghost_bid_st,
                valid_st.clone(),
                valid_st.clone(),
            ],
            1_700_003_700,
        );
        assert_eq!(summary.bid_count, 1);
        assert_eq!(summary.ends_at, Some(1_700_003_900));
        assert_eq!(summary.highest_confirmed_bid, Some(5_000));

        // 5) Same-timestamp tie-break MUST be deterministic by event_id regardless of input order
        let tie_low = Nip15BidStatus {
            event_id: "1".repeat(64),
            merchant_pubkey: auction.pubkey.clone(),
            bid_event_id: bid.event_id.clone(),
            auction_event_id: Some(auction.event_id.clone()),
            status: Nip15BidStatusKind::Accepted,
            message: None,
            duration_extended: None,
            created_at: 1_700_000_500,
        };
        let tie_high = Nip15BidStatus {
            event_id: "f".repeat(64),
            merchant_pubkey: auction.pubkey.clone(),
            bid_event_id: bid.event_id.clone(),
            auction_event_id: Some(auction.event_id.clone()),
            status: Nip15BidStatusKind::Rejected,
            message: None,
            duration_extended: None,
            created_at: 1_700_000_500,
        };
        let ab_statuses = [tie_low.clone(), tie_high.clone()];
        let map_ab = latest_verified_bid_statuses(
            &auction,
            std::slice::from_ref(&bid),
            &ab_statuses,
        );
        let ba_statuses = [tie_high, tie_low];
        let map_ba = latest_verified_bid_statuses(
            &auction,
            std::slice::from_ref(&bid),
            &ba_statuses,
        );
        assert_eq!(
            map_ab.get(&bid.event_id.to_ascii_lowercase()).unwrap().status,
            Nip15BidStatusKind::Rejected
        );
        assert_eq!(
            map_ba.get(&bid.event_id.to_ascii_lowercase()).unwrap().status,
            Nip15BidStatusKind::Rejected
        );
    }
}
