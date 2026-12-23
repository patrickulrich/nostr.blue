//! Event Markets Store (`kind 30409`, `3841`, `30410` + NIP-52 Calendar).
//!
//! Fetches and publishes Open Markets Event Market rosters, merchant
//! authorizations, and occurrence product assignments, resolving each market's
//! NIP-52 schedule (`31922`, `31923`, `31924`) via existing `nip52` parsers.

use super::*;
use nostrblue_protocol::nip52::{
    parse_calendar, parse_calendar_event, Calendar, CalendarEvent, KIND_CALENDAR,
    KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use nostrblue_protocol::nip99_commerce::{
    build_event_market_assignment_tags, build_event_market_auth_tags,
    build_event_market_roster_tags, parse_event_market_assignment, parse_event_market_auth,
    parse_event_market_roster, resolve_authorized_merchants, EventAssignmentInventory,
    EventAssignmentState, EventFulfillmentMethod, EventMarketAssignment, EventMarketAuth,
    EventMarketAuthState, EventMarketRoster, EventMarketStatus, KIND_EVENT_MARKET,
    KIND_EVENT_MARKET_ASSIGNMENT, KIND_EVENT_MARKET_AUTH,
};

/// Resolved Event Market occurrence paired with its NIP-52 calendar event.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMarketOccurrence {
    pub coordinate: String,
    pub event: CalendarEvent,
    pub start_secs: u64,
    pub end_secs: u64,
}

/// Complete resolved Event Market bundle for detail views and timelines.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMarketBundle {
    pub roster: EventMarketRoster,
    pub calendar_series: Option<Calendar>,
    pub occurrences: Vec<EventMarketOccurrence>,
    pub authorized_merchants: HashSet<String>,
    pub authorizations: Vec<EventMarketAuth>,
    pub assignments: Vec<EventMarketAssignment>,
}

impl EventMarketBundle {
    /// Earliest upcoming/live occurrence, or the most recent past occurrence.
    pub fn primary_occurrence(&self, now_secs: u64) -> Option<&EventMarketOccurrence> {
        self.occurrences
            .iter()
            .find(|occ| occ.end_secs >= now_secs)
            .or_else(|| self.occurrences.last())
    }

    /// True if any occurrence is live right now.
    pub fn is_live(&self, now_secs: u64) -> bool {
        self.occurrences
            .iter()
            .any(|occ| occ.start_secs <= now_secs && occ.end_secs >= now_secs)
    }

    /// True if any occurrence starts in the future.
    pub fn is_upcoming(&self, now_secs: u64) -> bool {
        !self.is_live(now_secs) && self.occurrences.iter().any(|occ| occ.start_secs > now_secs)
    }
}

fn calendar_event_window(ev: &CalendarEvent) -> (u64, u64) {
    let start = ev.start_timestamp();
    let end = ev
        .end_timestamp()
        .filter(|&e| e >= start)
        .unwrap_or_else(|| start.saturating_add(4 * 3600));
    (start, end)
}

fn parse_coord(coord: &str) -> Option<(u16, PublicKey, String)> {
    let mut parts = coord.splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    let pk = PublicKey::from_hex(parts.next()?).ok()?;
    let d_tag = parts.next()?.to_string();
    if d_tag.is_empty() {
        return None;
    }
    Some((kind, pk, d_tag))
}

/// Fetch all discoverable Event Market rosters (`kind 30409`) and resolve
/// their NIP-52 schedules.
pub async fn fetch_event_markets() -> Result<Vec<EventMarketBundle>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    *LOADING_EVENT_MARKETS.write() = true;

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET))
        .limit(120);

    let commerce_relays = crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let pool_fut = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter.clone()]),
        nostr_client::FetchProfile::Std,
    );
    let commerce_targets: Vec<_> = commerce_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();

    let mut by_coord: HashMap<String, EventMarketRoster> = HashMap::new();
    let ingest = |events: Vec<NostrEvent>, map: &mut HashMap<String, EventMarketRoster>| {
        for ev in events {
            if let Ok(roster) = parse_event_market_roster(&ev) {
                map.entry(roster.coordinate.clone())
                    .and_modify(|existing| {
                        if roster.created_at > existing.created_at {
                            *existing = roster.clone();
                        }
                    })
                    .or_insert(roster);
            }
        }
    };

    if commerce_targets.is_empty() {
        if let Ok(events) = pool_fut.await {
            ingest(events.into_iter().collect(), &mut by_coord);
        }
    } else {
        let commerce_fut = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(commerce_targets),
            nostr_client::FetchProfile::Std,
        );
        let (r1, r2) = futures::future::join(pool_fut, commerce_fut).await;
        if let Ok(events) = r1 {
            ingest(events.into_iter().collect(), &mut by_coord);
        }
        if let Ok(events) = r2 {
            ingest(events.into_iter().collect(), &mut by_coord);
        }
    }

    let rosters: Vec<EventMarketRoster> = by_coord.into_values().collect();
    let mut bundles = Vec::with_capacity(rosters.len());
    for roster in rosters {
        let bundle = hydrate_event_market_bundle(&client, roster, false).await;
        bundles.push(bundle);
    }

    let now = now_secs();
    bundles.sort_by_key(|b| {
        let live_rank = if b.is_live(now) {
            0u8
        } else if b.is_upcoming(now) {
            1u8
        } else {
            2u8
        };
        let ts = b
            .primary_occurrence(now)
            .map(|o| o.start_secs)
            .unwrap_or(b.roster.created_at);
        (live_rank, ts)
    });

    *EVENT_MARKETS.write() = bundles.clone();
    *LOADING_EVENT_MARKETS.write() = false;
    Ok(bundles)
}

/// Fetch a single Event Market bundle by `naddr` (or raw `30409:<pk>:<d>` coordinate),
/// including full `kind 3841` authorizations and `kind 30410` product assignments.
pub async fn fetch_event_market_bundle(naddr_or_coord: &str) -> Result<Option<EventMarketBundle>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let (pubkey, d_tag) = if naddr_or_coord.starts_with("30409:") {
        let (_, pk, d) = parse_coord(naddr_or_coord).ok_or("Invalid event market coordinate")?;
        (pk, d)
    } else {
        let parsed = nostr::nips::nip19::Nip19::from_bech32(naddr_or_coord)
            .map_err(|e| format!("Invalid event market naddr: {e}"))?;
        match parsed {
            nostr::nips::nip19::Nip19::Coordinate(c) => (c.public_key, c.identifier.clone()),
            _ => return Err("Expected addressable Event Market naddr".to_string()),
        }
    };

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET))
        .author(pubkey)
        .identifier(&d_tag)
        .limit(1);

    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch event market: {e}"))?;

    let Some(roster) = events
        .into_iter()
        .filter_map(|e| parse_event_market_roster(&e).ok())
        .max_by_key(|r| r.created_at)
    else {
        return Ok(None);
    };

    let bundle = hydrate_event_market_bundle(&client, roster, true).await;
    Ok(Some(bundle))
}

async fn hydrate_event_market_bundle(
    client: &nostr_sdk::client::Client,
    roster: EventMarketRoster,
    include_assignments: bool,
) -> EventMarketBundle {
    let mut calendar_series: Option<Calendar> = None;
    let mut occurrences: Vec<EventMarketOccurrence> = Vec::new();

    if let Some(ref sched_coord) = roster.schedule_coordinate
        && let Some((kind, org_pk, d_tag)) = parse_coord(sched_coord)
    {
        let sched_filter = Filter::new()
            .kind(Kind::Custom(kind))
            .author(org_pk)
            .identifier(&d_tag)
            .limit(1);
        if let Ok(events) = nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Auto(vec![sched_filter]),
            nostr_client::FetchProfile::Ui,
        )
        .await
            && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
        {
            if kind == KIND_CALENDAR {
                if let Ok(cal) = parse_calendar(&ev) {
                    let mut occ_filters = Vec::new();
                    for ref_coord in &cal.event_refs {
                        if let Some((okind, opk, od)) = parse_coord(ref_coord)
                            && opk == org_pk
                            && matches!(okind, KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT)
                        {
                            occ_filters.push(
                                Filter::new()
                                    .kind(Kind::Custom(okind))
                                    .author(opk)
                                    .identifier(&od)
                                    .limit(1),
                            );
                        }
                    }
                    if !occ_filters.is_empty()
                        && let Ok(occ_events) = nostr_client::fetch_with_client(
                            client,
                            nostr_client::FetchTarget::Auto(occ_filters),
                            nostr_client::FetchProfile::Ui,
                        )
                        .await
                    {
                        for oev in occ_events {
                            if let Ok(cal_ev) = parse_calendar_event(&oev) {
                                let (start_secs, end_secs) = calendar_event_window(&cal_ev);
                                occurrences.push(EventMarketOccurrence {
                                    coordinate: cal_ev.coordinate.clone(),
                                    event: cal_ev,
                                    start_secs,
                                    end_secs,
                                });
                            }
                        }
                    }
                    calendar_series = Some(cal);
                }
            } else if let Ok(cal_ev) = parse_calendar_event(&ev) {
                let (start_secs, end_secs) = calendar_event_window(&cal_ev);
                occurrences.push(EventMarketOccurrence {
                    coordinate: cal_ev.coordinate.clone(),
                    event: cal_ev,
                    start_secs,
                    end_secs,
                });
            }
        }
    }

    occurrences.sort_by_key(|o| o.start_secs);

    // Fetch kind-3841 merchant authorizations for this roster.
    let mut authorizations = Vec::new();
    let auth_filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
        .limit(200);
    if let Ok(auth_events) = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![auth_filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    {
        for ev in auth_events {
            if let Ok(auth) = parse_event_market_auth(&ev) {
                authorizations.push(auth);
            }
        }
    }
    let authorized_merchants = resolve_authorized_merchants(&roster, &authorizations);

    // Fetch kind-30410 occurrence product assignments when requested.
    let mut assignments = Vec::new();
    if include_assignments {
        let assign_filter = Filter::new()
            .kind(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT))
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
            .limit(300);
        if let Ok(assign_events) = nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Auto(vec![assign_filter]),
            nostr_client::FetchProfile::Ui,
        )
        .await
        {
            let mut latest: HashMap<String, EventMarketAssignment> = HashMap::new();
            for ev in assign_events {
                if let Ok(a) = parse_event_market_assignment(&ev) {
                    latest
                        .entry(a.d_tag.clone())
                        .and_modify(|prev| {
                            if a.created_at > prev.created_at {
                                *prev = a.clone();
                            }
                        })
                        .or_insert(a);
                }
            }
            assignments = latest
                .into_values()
                .filter(|a| a.state == EventAssignmentState::Active)
                .collect();
        }
    }

    EventMarketBundle {
        roster,
        calendar_series,
        occurrences,
        authorized_merchants,
        authorizations,
        assignments,
    }
}

/// Form input for publishing a new Event Market (creates NIP-52 event + kind-30409 roster).
#[derive(Clone, Debug, Default)]
pub struct EventMarketFormData {
    pub title: String,
    pub summary: String,
    pub description: String,
    pub banner: Option<String>,
    pub location: String,
    pub geohash: Option<String>,
    pub pickup_instructions: String,
    pub start_timestamp: u64,
    pub end_timestamp: u64,
    pub merchant_pubkeys: Vec<String>,
    pub topics: Vec<String>,
}

/// Publish a NIP-52 time-based event (`kind 31923`) paired with an Event Market
/// Roster (`kind 30409`) via `publish_queue`. Returns the Event Market `naddr`.
pub async fn publish_event_market(data: EventMarketFormData) -> Result<String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to host an Event Market".to_string());
    }
    if data.title.trim().is_empty() {
        return Err("Event title is required".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;

    let slug = nostrblue_protocol::slugify(&data.title);
    let uid = crate::utils::format::generate_unique_id();
    let suffix = &uid[..uid.len().min(6)];
    let d_tag = if slug.is_empty() {
        format!("market-{suffix}")
    } else {
        format!("{slug}-{suffix}")
    };
    let schedule_d_tag = format!("{d_tag}-schedule");
    let schedule_coord = format!("{KIND_TIME_CALENDAR_EVENT}:{pubkey}:{schedule_d_tag}");

    // 1. Publish NIP-52 time-based calendar event (`kind 31923`)
    let mut cal_tags = vec![
        Tag::identifier(&schedule_d_tag),
        Tag::custom("title", vec![data.title.trim().to_string()]),
        Tag::custom("start", vec![data.start_timestamp.to_string()]),
        Tag::custom("end", vec![data.end_timestamp.to_string()]),
        Tag::custom("status", vec!["active".to_string()]),
    ];
    if !data.summary.trim().is_empty() {
        cal_tags.push(Tag::custom("summary", vec![data.summary.trim().to_string()]));
    }
    if !data.location.trim().is_empty() {
        cal_tags.push(Tag::custom("location", vec![data.location.trim().to_string()]));
    }
    if let Some(ref gh) = data.geohash
        && !gh.trim().is_empty()
    {
        cal_tags.push(Tag::custom("g", vec![gh.trim().to_ascii_lowercase()]));
    }
    if let Some(ref img) = data.banner
        && !img.trim().is_empty()
    {
        cal_tags.push(Tag::custom("image", vec![img.trim().to_string()]));
    }
    for t in &data.topics {
        if !t.trim().is_empty() {
            cal_tags.push(Tag::hashtag(t.trim().to_ascii_lowercase()));
        }
    }
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_TIME_CALENDAR_EVENT), data.description.clone())
            .tags(cal_tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish event schedule: {e}"))?;

    // 2. Ensure organizer is included in merchants list if desired, plus invited merchants.
    let mut merchants = data.merchant_pubkeys.clone();
    if !merchants.iter().any(|m| m.eq_ignore_ascii_case(&pubkey)) {
        merchants.insert(0, pubkey.clone());
    }

    let roster_tags = build_event_market_roster_tags(
        &d_tag,
        data.title.trim(),
        Some(data.summary.as_str()),
        data.banner.as_deref(),
        &schedule_coord,
        &merchants,
        Some(data.location.as_str()),
        data.geohash.as_deref(),
        Some(data.pickup_instructions.as_str()),
        EventMarketStatus::Open,
        &data.topics,
    );
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), data.description.clone())
            .tags(roster_tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish event market roster: {e}"))?;

    let naddr = nostrblue_protocol::event::build_naddr(KIND_EVENT_MARKET, &pubkey, &d_tag)
        .unwrap_or_default();
    Ok(naddr)
}

/// Publish a merchant's participation authorization (`kind 3841`) for an Event Market.
pub async fn publish_event_market_authorization(
    market_coordinate: &str,
    organizer_pubkey: &str,
    state: EventMarketAuthState,
) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to authorize event participation".to_string());
    }
    let tags = build_event_market_auth_tags(market_coordinate, organizer_pubkey, state);
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "").tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish event authorization: {e}"))?;
    Ok(())
}

/// Assign (or remove) one of a merchant's products for an Event Market occurrence (`kind 30410`).
pub async fn publish_event_market_product_assignment(
    market_coordinate: &str,
    occurrence_coordinate: &str,
    product_coordinate: &str,
    merchant_pubkey: &str,
    active: bool,
    tracked_qty: Option<u32>,
    fulfillment_methods: Vec<EventFulfillmentMethod>,
) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to assign products to an event".to_string());
    }
    let state = if active {
        EventAssignmentState::Active
    } else {
        EventAssignmentState::Removed
    };
    let inventory = match tracked_qty {
        Some(qty) => EventAssignmentInventory::Tracked(qty),
        None => EventAssignmentInventory::Untracked,
    };
    let methods = if !active {
        Vec::new()
    } else if fulfillment_methods.is_empty() {
        vec![EventFulfillmentMethod::Pickup]
    } else {
        fulfillment_methods
    };
    let tags = build_event_market_assignment_tags(
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        merchant_pubkey,
        state,
        inventory,
        &methods,
    );
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "").tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish event product assignment: {e}"))?;
    Ok(())
}
