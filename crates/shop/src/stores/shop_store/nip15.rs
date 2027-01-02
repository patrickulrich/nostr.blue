//! Lazy Read-Only NIP-15 Legacy Marketplace Store (`30017`–`30020`, `1021`/`1022`).
//!
//! Fetches legacy NIP-15 stalls, products, curated marketplaces, and auctions
//! strictly on demand (never eagerly on primary NIP-99 marketplace tabs).

use nostrblue_protocol::CompactSortExt;
use super::*;
use nostrblue_protocol::nip15::{
    parse_auction, parse_bid, parse_bid_status, parse_marketplace, parse_product as parse_nip15_product,
    parse_stall, summarize_auction, Nip15Auction, Nip15AuctionSummary, Nip15Bid, Nip15BidStatus,
    Nip15Marketplace, Nip15Product, Nip15Stall, KIND_AUCTION, KIND_AUCTION_BID,
    KIND_AUCTION_BID_STATUS, KIND_MARKETPLACE, KIND_PRODUCT as KIND_NIP15_PRODUCT, KIND_STALL,
};

/// Bundle returned when viewing a single NIP-15 stall and its items.
#[derive(Clone, Debug, PartialEq)]
pub struct Nip15StallBundle {
    pub stall: Nip15Stall,
    pub products: Vec<Nip15Product>,
    pub auctions: Vec<Nip15Auction>,
}

/// Snapshot of legacy NIP-15 data loaded for `/marketplace/legacy`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nip15LegacyCatalog {
    pub stalls: Vec<Nip15Stall>,
    pub products: Vec<Nip15Product>,
    pub auctions: Vec<Nip15Auction>,
    pub marketplaces: Vec<Nip15Marketplace>,
}

/// Fetch a snapshot of recent NIP-15 stalls, products, auctions, and curated
/// marketplaces from relays on demand.
pub async fn fetch_legacy_nip15_catalog(limit_per_kind: usize) -> Result<Nip15LegacyCatalog> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let limit = limit_per_kind.clamp(20, 200);
    let filters = vec![
        Filter::new().kind(Kind::Custom(KIND_STALL)).limit(limit),
        Filter::new()
            .kind(Kind::Custom(KIND_NIP15_PRODUCT))
            .limit(limit),
        Filter::new().kind(Kind::Custom(KIND_AUCTION)).limit(limit),
        Filter::new()
            .kind(Kind::Custom(KIND_MARKETPLACE))
            .limit(limit / 2),
    ];

    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch legacy NIP-15 listings: {e}"))?;

    let mut stalls_map: HashMap<String, Nip15Stall> = HashMap::new();
    let mut products_map: HashMap<String, Nip15Product> = HashMap::new();
    let mut auctions_map: HashMap<String, Nip15Auction> = HashMap::new();
    let mut markets_map: HashMap<String, Nip15Marketplace> = HashMap::new();

    for ev in events {
        if ev.verify().is_err() {
            continue;
        }
        match ev.kind.as_u16() {
            KIND_STALL => {
                if let Ok(s) = parse_stall(&ev) {
                    stalls_map
                        .entry(super::normalize_shop_coord(&s.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                s.created_at,
                                &s.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = s.clone();
                            }
                        })
                        .or_insert(s);
                }
            }
            KIND_NIP15_PRODUCT => {
                if let Ok(p) = parse_nip15_product(&ev) {
                    products_map
                        .entry(super::normalize_shop_coord(&p.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                p.created_at,
                                &p.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = p.clone();
                            }
                        })
                        .or_insert(p);
                }
            }
            KIND_AUCTION => {
                if let Ok(a) = parse_auction(&ev) {
                    auctions_map
                        .entry(super::normalize_shop_coord(&a.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                a.created_at,
                                &a.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = a.clone();
                            }
                        })
                        .or_insert(a);
                }
            }
            KIND_MARKETPLACE => {
                if let Ok(m) = parse_marketplace(&ev) {
                    markets_map
                        .entry(super::normalize_shop_coord(&m.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                m.created_at,
                                &m.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = m.clone();
                            }
                        })
                        .or_insert(m);
                }
            }
            _ => {}
        }
    }

    let mut stalls: Vec<Nip15Stall> = stalls_map.into_values().collect();
    stalls.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    let mut products: Vec<Nip15Product> = products_map.into_values().collect();
    products.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    let mut auctions: Vec<Nip15Auction> = auctions_map.into_values().collect();
    auctions.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
    let mut marketplaces: Vec<Nip15Marketplace> = markets_map.into_values().collect();
    marketplaces.sort_compact_by_key(|m| std::cmp::Reverse(m.created_at));

    Ok(Nip15LegacyCatalog {
        stalls,
        products,
        auctions,
        marketplaces,
    })
}

/// Fetch a single NIP-15 stall by `naddr` (or `30017:<pk>:<d>`) along with its
/// merchant's `kind 30018` products and `kind 30020` auctions referencing that stall.
pub async fn fetch_legacy_stall_bundle(naddr_or_coord: &str) -> Result<Option<Nip15StallBundle>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let (pubkey, d_tag) = if naddr_or_coord.starts_with("30017:") {
        let mut parts = naddr_or_coord.splitn(3, ':');
        let _ = parts.next();
        let pk = PublicKey::from_hex(parts.next().ok_or("Invalid stall coord")?)
            .map_err(|e| format!("Invalid pubkey: {e}"))?;
        let d = parts.next().ok_or("Missing stall d-tag")?.to_string();
        (pk, d)
    } else {
        let parsed = nostr::nips::nip19::Nip19::from_bech32(naddr_or_coord)
            .map_err(|e| format!("Invalid stall naddr: {e}"))?;
        match parsed {
            nostr::nips::nip19::Nip19::Coordinate(c) => (c.public_key, c.identifier.clone()),
            _ => return Err("Expected NIP-15 stall naddr".to_string()),
        }
    };

    let filters = vec![
        Filter::new()
            .kind(Kind::Custom(KIND_STALL))
            .author(pubkey)
            .identifier(&d_tag)
            .limit(20),
        Filter::new()
            .kind(Kind::Custom(KIND_NIP15_PRODUCT))
            .author(pubkey)
            .limit(120),
        Filter::new()
            .kind(Kind::Custom(KIND_AUCTION))
            .author(pubkey)
            .limit(50),
    ];

    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch stall: {e}"))?;

    let mut stall: Option<Nip15Stall> = None;
    let mut products_map: HashMap<String, Nip15Product> = HashMap::new();
    let mut auctions_map: HashMap<String, Nip15Auction> = HashMap::new();

    for ev in events {
        if ev.verify().is_err() {
            continue;
        }
        match ev.kind.as_u16() {
            KIND_STALL => {
                if let Ok(s) = parse_stall(&ev)
                    && stall.as_ref().is_none_or(|prev| {
                        super::is_newer_replaceable(
                            s.created_at,
                            &s.event_id,
                            prev.created_at,
                            &prev.event_id,
                        )
                    })
                {
                    stall = Some(s);
                }
            }
            KIND_NIP15_PRODUCT => {
                if let Ok(p) = parse_nip15_product(&ev) {
                    products_map
                        .entry(super::normalize_shop_coord(&p.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                p.created_at,
                                &p.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = p.clone();
                            }
                        })
                        .or_insert(p);
                }
            }
            KIND_AUCTION => {
                if let Ok(a) = parse_auction(&ev) {
                    auctions_map
                        .entry(super::normalize_shop_coord(&a.coordinate))
                        .and_modify(|prev| {
                            if super::is_newer_replaceable(
                                a.created_at,
                                &a.event_id,
                                prev.created_at,
                                &prev.event_id,
                            ) {
                                *prev = a.clone();
                            }
                        })
                        .or_insert(a);
                }
            }
            _ => {}
        }
    }

    let Some(stall) = stall else {
        return Ok(None);
    };
    let mut products: Vec<Nip15Product> = products_map.into_values().collect();
    let mut auctions: Vec<Nip15Auction> = auctions_map.into_values().collect();

    // Keep items belonging to this stall (matching stall.id or stall.d_tag).
    products.retain(|p| p.stall_id == stall.id || p.stall_id == stall.d_tag || p.stall_id.is_empty());
    products.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    auctions.retain(|a| a.stall_id == stall.id || a.stall_id == stall.d_tag || a.stall_id.is_empty());
    auctions.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    Ok(Some(Nip15StallBundle {
        stall,
        products,
        auctions,
    }))
}

/// Fetch bids (`kind 1021`) and merchant bid status events (`kind 1022`) for an
/// auction and return the computed read-only summary.
pub async fn fetch_legacy_auction_summary(
    auction: &Nip15Auction,
) -> Result<(Vec<Nip15Bid>, Vec<Nip15BidStatus>, Nip15AuctionSummary)> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let Ok(auction_ev_id) = EventId::from_hex(&auction.event_id) else {
        let empty = summarize_auction(auction, &[], &[], now_secs());
        return Ok((Vec::new(), Vec::new(), empty));
    };

    let Ok(auction_author_pk) = PublicKey::from_hex(&auction.pubkey) else {
        let empty = summarize_auction(auction, &[], &[], now_secs());
        return Ok((Vec::new(), Vec::new(), empty));
    };

    let filters = vec![
        Filter::new()
            .kind(Kind::Custom(KIND_AUCTION_BID))
            .event(auction_ev_id)
            .limit(100),
        Filter::new()
            .kind(Kind::Custom(KIND_AUCTION_BID_STATUS))
            .author(auction_author_pk)
            .event(auction_ev_id)
            .limit(100),
    ];

    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch auction bids: {e}"))?;

    let mut seen_bid_ids = HashSet::new();
    let mut seen_status_ids = HashSet::new();
    let mut bids = Vec::new();
    let mut raw_statuses = Vec::new();
    for ev in events {
        if ev.verify().is_err() {
            continue;
        }
        match ev.kind.as_u16() {
            KIND_AUCTION_BID => {
                if let Ok(b) = parse_bid(&ev)
                    && b.auction_event_id.eq_ignore_ascii_case(&auction.event_id)
                    && seen_bid_ids.insert(b.event_id.to_ascii_lowercase())
                {
                    bids.push(b);
                }
            }
            KIND_AUCTION_BID_STATUS => {
                if let Ok(s) = parse_bid_status(&ev)
                    && s.merchant_pubkey.eq_ignore_ascii_case(&auction.pubkey)
                    && s.auction_event_id
                        .as_deref()
                        .is_some_and(|aid| aid.eq_ignore_ascii_case(&auction.event_id))
                    && seen_status_ids.insert(s.event_id.to_ascii_lowercase())
                {
                    raw_statuses.push(s);
                }
            }
            _ => {}
        }
    }
    let statuses: Vec<Nip15BidStatus> = raw_statuses
        .into_iter()
        .filter(|s| seen_bid_ids.contains(&s.bid_event_id.to_ascii_lowercase()))
        .collect();
    bids.sort_compact_by_key(|b| std::cmp::Reverse(b.amount_sats));
    let summary = summarize_auction(auction, &bids, &statuses, now_secs());
    Ok((bids, statuses, summary))
}
