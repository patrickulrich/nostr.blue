//! Event Markets Store (`kind 30409`, `3841` v1/v2 DAG, `30410` v1/v2 assignments + NIP-52 Calendar).
//!
//! Fetches and publishes Open Markets v2 Event Market rosters, organizer-signed
//! `seq = 0` merchant authorization DAGs, and per-occurrence product assignments,
//! resolving NIP-52 schedules (`31922`, `31923`, `31924`) in batched queries via
//! existing `nip52` parsers (zero N+1 relay round-trips).

use nostrblue_protocol::CompactSortExt;
use super::*;
use nostrblue_protocol::nip52::{
    parse_calendar, parse_calendar_event, Calendar, CalendarEvent, KIND_CALENDAR,
    KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use nostrblue_protocol::nip99_commerce::{
    build_event_market_assignment_v2_tags, build_event_market_auth_tags,
    build_event_market_auth_v2_tags, build_event_market_roster_v2_tags,
    is_assignment_product_suitable, parse_event_market_assignment, parse_event_market_auth,
    parse_event_market_auth_v2, parse_event_market_roster, resolve_authorized_merchants_v2,
    EventAssignmentInventory, EventAssignmentState, EventAuthReductionState,
    EventFulfillmentMethod, EventMarketAssignment, EventMarketAuth, EventMarketAuthState,
    EventMarketAuthTransition, EventMarketOrganizerFee, EventMarketRoster, EventMarketStatus,
    EventPickupHandoffMode, EventRosterMerchant, KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT,
    KIND_EVENT_MARKET_AUTH,
};

/// Resolved Event Market occurrence paired with its NIP-52 calendar event.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMarketOccurrence {
    pub coordinate: String,
    pub event: CalendarEvent,
    pub start_secs: u64,
    pub end_secs: u64,
}

/// Complete resolved Event Market bundle for detail views, timelines, and organizer management.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMarketBundle {
    pub roster: EventMarketRoster,
    pub calendar_series: Option<Calendar>,
    pub occurrences: Vec<EventMarketOccurrence>,
    pub authorized_merchants: HashSet<String>,
    pub authorizations: Vec<EventMarketAuth>,
    pub auth_transitions: Vec<EventMarketAuthTransition>,
    pub auth_states: HashMap<String, EventAuthReductionState>,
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

    /// Display title falling back from inline `30409` title to linked NIP-52 calendar/occurrence.
    pub fn display_title(&self) -> String {
        if !self.roster.title.trim().is_empty() {
            return self.roster.title.clone();
        }
        if let Some(ref cal) = self.calendar_series
            && !cal.title.trim().is_empty()
        {
            return cal.title.clone();
        }
        if let Some(occ) = self.occurrences.first()
            && !occ.event.title.trim().is_empty()
        {
            return occ.event.title.clone();
        }
        format!("Event Market ({})", self.roster.d_tag)
    }

    /// Next `seq` and `parents` for an organizer publishing a new v2 `kind 3841`
    /// transition for `merchant_pubkey`.
    pub fn next_auth_dag_cursor(&self, merchant_pubkey: &str) -> (u64, Vec<String>) {
        let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();
        let org_lower = self.roster.organizer_pubkey.to_ascii_lowercase();
        let relevant: Vec<&EventMarketAuthTransition> = self
            .auth_transitions
            .iter()
            .filter(|t| {
                t.is_v2
                    && t.market_coordinate == self.roster.coordinate
                    && t.author_pubkey == org_lower
                    && t.merchant_pubkey == merch_lower
            })
            .collect();
        if relevant.is_empty() {
            return (0, Vec::new());
        }
        let referenced_parents: HashSet<&str> = relevant
            .iter()
            .flat_map(|t| t.parents.iter().map(String::as_str))
            .collect();
        let mut tips: Vec<&EventMarketAuthTransition> = relevant
            .iter()
            .copied()
            .filter(|t| !referenced_parents.contains(t.event_id.as_str()))
            .collect();
        tips.sort_compact_by(|a, b| a.event_id.cmp(&b.event_id));
        let max_seq = tips.iter().filter_map(|t| t.seq).max().unwrap_or(0);
        let parent_ids: Vec<String> = tips.into_iter().map(|t| t.event_id.clone()).collect();
        (max_seq.saturating_add(1), parent_ids)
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

fn apply_calendar_metadata_fallbacks(
    roster: &mut EventMarketRoster,
    calendar_series: &Option<Calendar>,
    occurrences: &[EventMarketOccurrence],
) {
    if roster.title.trim().is_empty() {
        if let Some(cal) = calendar_series
            && !cal.title.trim().is_empty()
        {
            roster.title = cal.title.clone();
        } else if let Some(occ) = occurrences.first()
            && !occ.event.title.trim().is_empty()
        {
            roster.title = occ.event.title.clone();
        }
    }
    if let Some(occ) = occurrences.first() {
        if roster.summary.is_none()
            && let Some(ref s) = occ.event.summary
            && !s.trim().is_empty()
        {
            roster.summary = Some(s.clone());
        }
        if roster.banner.is_none()
            && let Some(ref img) = occ.event.image
            && !img.trim().is_empty()
        {
            roster.banner = Some(img.clone());
        }
        if roster.location.is_none()
            && let Some(loc) = occ.event.locations.first()
            && !loc.trim().is_empty()
        {
            roster.location = Some(loc.clone());
        }
        if roster.geohash.is_none()
            && let Some(ref gh) = occ.event.geohash
            && !gh.trim().is_empty()
        {
            roster.geohash = Some(gh.clone());
        }
    }
}

/// Fetch all discoverable Event Market rosters (`kind 30409`) and hydrate their
/// NIP-52 schedules & `kind 3841` authorizations in batched relay queries (zero N+1).
pub async fn fetch_event_markets() -> Result<Vec<EventMarketBundle>> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let now = now_secs();

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET))
        .limit(120);

    let commerce_relays =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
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
            if !super::feeds::is_event_live_commerce(&ev, now) {
                continue;
            }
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
            nostr_client::FetchProfile::Discovery,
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
    if rosters.is_empty() {
        *EVENT_MARKETS.write() = Vec::new();
        return Ok(Vec::new());
    }

    // Batched phase 1: fetch all referenced NIP-52 schedules + all kind-3841 auths in parallel
    let mut sched_filters: Vec<Filter> = Vec::new();
    let mut market_coords: Vec<String> = Vec::with_capacity(rosters.len());
    for r in &rosters {
        market_coords.push(r.coordinate.clone());
        if let Some(ref sc) = r.schedule_coordinate
            && let Some((k, pk, d)) = parse_coord(sc)
        {
            sched_filters.push(
                Filter::new()
                    .kind(Kind::Custom(k))
                    .author(pk)
                    .identifier(&d)
                    .limit(1),
            );
        }
    }
    let auth_filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
        .custom_tags(SingleLetterTag::from_char('a').unwrap(), market_coords)
        .limit(400);

    let (sched_events_res, auth_events_res) = futures::future::join(
        async {
            if sched_filters.is_empty() {
                Ok(Vec::new())
            } else {
                nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Auto(sched_filters),
                    nostr_client::FetchProfile::Ui,
                )
                .await
            }
        },
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![auth_filter]),
            nostr_client::FetchProfile::Ui,
        ),
    )
    .await;

    let mut calendar_by_coord: HashMap<String, Calendar> = HashMap::new();
    let mut cal_event_by_coord: HashMap<String, CalendarEvent> = HashMap::new();
    let mut child_occ_filters: Vec<Filter> = Vec::new();

    for ev in sched_events_res.unwrap_or_default() {
        let kind_u16 = ev.kind.as_u16();
        if kind_u16 == KIND_CALENDAR {
            if let Ok(cal) = parse_calendar(&ev) {
                for ref_coord in &cal.event_refs {
                    if let Some((okind, opk, od)) = parse_coord(ref_coord)
                        && opk.to_hex().eq_ignore_ascii_case(&cal.pubkey)
                        && matches!(okind, KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT)
                    {
                        child_occ_filters.push(
                            Filter::new()
                                .kind(Kind::Custom(okind))
                                .author(opk)
                                .identifier(&od)
                                .limit(1),
                        );
                    }
                }
                calendar_by_coord.insert(cal.coordinate.to_ascii_lowercase(), cal);
            }
        } else if let Ok(cal_ev) = parse_calendar_event(&ev) {
            cal_event_by_coord.insert(cal_ev.coordinate.to_ascii_lowercase(), cal_ev);
        }
    }

    // Batched phase 2: fetch all child occurrences referenced by `kind 31924` calendar series
    if !child_occ_filters.is_empty()
        && let Ok(child_events) = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(child_occ_filters),
            nostr_client::FetchProfile::Ui,
        )
        .await
    {
        for oev in child_events {
            if let Ok(cal_ev) = parse_calendar_event(&oev) {
                cal_event_by_coord.insert(cal_ev.coordinate.to_ascii_lowercase(), cal_ev);
            }
        }
    }

    // Group auth transitions & deleted IDs
    let mut transitions_by_market: HashMap<String, Vec<EventMarketAuthTransition>> = HashMap::new();
    let mut auths_by_market: HashMap<String, Vec<EventMarketAuth>> = HashMap::new();
    let mut deleted_auth_ids: HashSet<String> = HashSet::new();

    for ev in auth_events_res.unwrap_or_default() {
        let eid = ev.id.to_hex().to_ascii_lowercase();
        if crate::stores::event_cache::is_event_deleted_peek(&ev.id, &ev.pubkey) {
            deleted_auth_ids.insert(eid);
        }
        if let Ok(t) = parse_event_market_auth_v2(&ev) {
            let market_key = t.market_coordinate.to_ascii_lowercase();
            transitions_by_market
                .entry(market_key.clone())
                .or_default()
                .push(t);
            if let Ok(legacy) = parse_event_market_auth(&ev) {
                auths_by_market.entry(market_key).or_default().push(legacy);
            }
        }
    }

    let mut bundles = Vec::with_capacity(rosters.len());
    for mut roster in rosters {
        let market_key = roster.coordinate.to_ascii_lowercase();
        let mut calendar_series: Option<Calendar> = None;
        let mut occurrences: Vec<EventMarketOccurrence> = Vec::new();

        if let Some(ref sc) = roster.schedule_coordinate {
            let sc_lower = sc.to_ascii_lowercase();
            if let Some(cal) = calendar_by_coord.get(&sc_lower) {
                for ref_coord in &cal.event_refs {
                    if let Some(cal_ev) = cal_event_by_coord.get(&ref_coord.to_ascii_lowercase()) {
                        let (start_secs, end_secs) = calendar_event_window(cal_ev);
                        occurrences.push(EventMarketOccurrence {
                            coordinate: cal_ev.coordinate.clone(),
                            event: cal_ev.clone(),
                            start_secs,
                            end_secs,
                        });
                    }
                }
                calendar_series = Some(cal.clone());
            } else if let Some(cal_ev) = cal_event_by_coord.get(&sc_lower) {
                let (start_secs, end_secs) = calendar_event_window(cal_ev);
                occurrences.push(EventMarketOccurrence {
                    coordinate: cal_ev.coordinate.clone(),
                    event: cal_ev.clone(),
                    start_secs,
                    end_secs,
                });
            }
        }
        occurrences.sort_compact_by_key(|o| o.start_secs);
        apply_calendar_metadata_fallbacks(&mut roster, &calendar_series, &occurrences);

        let transitions = transitions_by_market
            .remove(&market_key)
            .unwrap_or_default();
        let authorizations = auths_by_market.remove(&market_key).unwrap_or_default();
        let auth_states =
            resolve_authorized_merchants_v2(&roster, &transitions, &deleted_auth_ids);
        let authorized_merchants: HashSet<String> = auth_states
            .iter()
            .filter(|(_, st)| st.is_active())
            .map(|(pk, _)| pk.clone())
            .collect();

        let bundle = EventMarketBundle {
            roster,
            calendar_series,
            occurrences,
            authorized_merchants,
            authorizations,
            auth_transitions: transitions,
            auth_states,
            assignments: Vec::new(),
        };
        cache_event_market_bundle(bundle.clone());
        bundles.push(bundle);
    }

    bundles.sort_compact_by_key(|b| {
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
    Ok(bundles)
}

/// Fetch a single Event Market bundle by `naddr` or `30409:<pk>:<d>`, including
/// full `kind 3841` DAG transitions and `kind 30410` product assignments.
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
    cache_event_market_bundle(bundle.clone());
    Ok(Some(bundle))
}

async fn hydrate_event_market_bundle(
    client: &nostr_sdk::client::Client,
    mut roster: EventMarketRoster,
    include_assignments: bool,
) -> EventMarketBundle {
    let sched_fut = async {
        let mut cal_ser = None;
        let mut occs = Vec::new();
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
                        let occ_filters: Vec<Filter> = cal
                            .event_refs
                            .iter()
                            .filter_map(|ref_coord| {
                                let (okind, opk, od) = parse_coord(ref_coord)?;
                                if opk == org_pk
                                    && matches!(
                                        okind,
                                        KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT
                                    )
                                {
                                    Some(
                                        Filter::new()
                                            .kind(Kind::Custom(okind))
                                            .author(opk)
                                            .identifier(&od)
                                            .limit(1),
                                    )
                                } else {
                                    None
                                }
                            })
                            .collect();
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
                                    occs.push(EventMarketOccurrence {
                                        coordinate: cal_ev.coordinate.clone(),
                                        event: cal_ev,
                                        start_secs,
                                        end_secs,
                                    });
                                }
                            }
                        }
                        cal_ser = Some(cal);
                    }
                } else if let Ok(cal_ev) = parse_calendar_event(&ev) {
                    let (start_secs, end_secs) = calendar_event_window(&cal_ev);
                    occs.push(EventMarketOccurrence {
                        coordinate: cal_ev.coordinate.clone(),
                        event: cal_ev,
                        start_secs,
                        end_secs,
                    });
                }
            }
        }
        (cal_ser, occs)
    };

    let auth_filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
        .limit(300);
    let assign_filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
        .limit(400);

    let ((cal_ser, occs), auth_res, assign_res) = futures::join!(
        sched_fut,
        nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Auto(vec![auth_filter]),
            nostr_client::FetchProfile::Ui,
        ),
        async {
            if include_assignments {
                nostr_client::fetch_with_client(
                    client,
                    nostr_client::FetchTarget::Auto(vec![assign_filter]),
                    nostr_client::FetchProfile::Ui,
                )
                .await
            } else {
                Ok(Vec::new())
            }
        },
    );

    let calendar_series = cal_ser;
    let mut occurrences = occs;
    occurrences.sort_compact_by_key(|o| o.start_secs);
    apply_calendar_metadata_fallbacks(&mut roster, &calendar_series, &occurrences);

    let mut authorizations = Vec::new();
    let mut auth_transitions = Vec::new();
    let mut deleted_auth_ids = HashSet::new();
    for ev in auth_res.unwrap_or_default() {
        if crate::stores::event_cache::is_event_deleted_peek(&ev.id, &ev.pubkey) {
            deleted_auth_ids.insert(ev.id.to_hex().to_ascii_lowercase());
        }
        if let Ok(t) = parse_event_market_auth_v2(&ev) {
            auth_transitions.push(t);
        }
        if let Ok(auth) = parse_event_market_auth(&ev) {
            authorizations.push(auth);
        }
    }
    let auth_states =
        resolve_authorized_merchants_v2(&roster, &auth_transitions, &deleted_auth_ids);
    let authorized_merchants: HashSet<String> = auth_states
        .iter()
        .filter(|(_, st)| st.is_active())
        .map(|(pk, _)| pk.clone())
        .collect();

    let mut assignments = Vec::new();
    if include_assignments {
        let mut latest: HashMap<String, EventMarketAssignment> = HashMap::new();
        for ev in assign_res.unwrap_or_default() {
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

    EventMarketBundle {
        roster,
        calendar_series,
        occurrences,
        authorized_merchants,
        authorizations,
        auth_transitions,
        auth_states,
        assignments,
    }
}

/// Form input for publishing a new Event Market (creates NIP-52 event + kind-30409 v2 roster).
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
    pub merchant_handoff_modes: HashMap<String, EventPickupHandoffMode>,
    pub merchant_booth_labels: HashMap<String, String>,
    pub organizer_fee: Option<EventMarketOrganizerFee>,
    pub topics: Vec<String>,
}

/// Publish a NIP-52 time-based event (`kind 31923`) paired with an Open Markets v2
/// Event Market Roster (`kind 30409`) via commerce relay fanout.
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
    publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_TIME_CALENDAR_EVENT), data.description.clone())
            .tags(cal_tags),
    )
    .await
    .map_err(|e| format!("Failed to publish event schedule: {e}"))?;

    // 2. Build v2 merchant roster entries
    let mut raw_merchants = data.merchant_pubkeys.clone();
    if !raw_merchants.iter().any(|m| m.eq_ignore_ascii_case(&pubkey)) {
        raw_merchants.insert(0, pubkey.clone());
    }
    let merchants: Vec<EventRosterMerchant> = raw_merchants
        .into_iter()
        .map(|pk| {
            let lower = pk.trim().to_ascii_lowercase();
            let mode = data
                .merchant_handoff_modes
                .get(&lower)
                .copied()
                .unwrap_or_default();
            let label = data
                .merchant_booth_labels
                .get(&lower)
                .cloned()
                .filter(|s| !s.trim().is_empty());
            EventRosterMerchant {
                pubkey: lower,
                handoff_mode: mode,
                assignment_label: label,
            }
        })
        .collect();

    let roster_tags = build_event_market_roster_v2_tags(
        &d_tag,
        &schedule_coord,
        EventMarketStatus::Open,
        &merchants,
        Some(data.title.trim()),
        Some(data.summary.as_str()),
        data.banner.as_deref(),
        Some(data.location.as_str()),
        data.geohash.as_deref(),
        Some(data.pickup_instructions.as_str()),
        None,
        data.organizer_fee.as_ref(),
        &data.topics,
    );
    publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), data.description.clone())
            .tags(roster_tags),
    )
    .await
    .map_err(|e| format!("Failed to publish event market roster: {e}"))?;

    // 3. Publish a real organizer-signed `seq = 0` Active Kind-3841 grant for the
    //    self-selling organizer so v2 clients and subsequent revocations have a valid root.
    let market_coord = format!("{KIND_EVENT_MARKET}:{pubkey}:{d_tag}");
    if merchants
        .iter()
        .any(|m| m.pubkey.eq_ignore_ascii_case(&pubkey))
    {
        let auth_tags = build_event_market_auth_v2_tags(
            &market_coord,
            &pubkey,
            EventMarketAuthState::Active,
            0,
            &[],
            None,
        );
        publish_commerce_builder(
            EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "").tags(auth_tags),
        )
        .await
        .map_err(|e| format!("Failed to publish organizer self-authorization: {e}"))?;
    }

    let naddr = nostrblue_protocol::event::build_naddr(KIND_EVENT_MARKET, &pubkey, &d_tag)
        .unwrap_or_default();
    Ok(naddr)
}

/// Organizer action (Event Markets v2): publish a sequenced `kind 3841` merchant
/// authorization grant or revocation (`seq = 0` for root, `1 + max(parent.seq)` for child).
pub async fn publish_event_market_authorization_v2(
    bundle: &EventMarketBundle,
    merchant_pubkey: &str,
    state: EventMarketAuthState,
) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to authorize event merchants".to_string());
    }
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    if !my_pk.eq_ignore_ascii_case(&bundle.roster.organizer_pubkey) {
        return Err("Only the Event Market organizer can sign v2 kind 3841 authorizations".into());
    }
    let (seq, parents) = bundle.next_auth_dag_cursor(merchant_pubkey);
    let tags = build_event_market_auth_v2_tags(
        &bundle.roster.coordinate,
        merchant_pubkey,
        state,
        seq,
        &parents,
        None,
    );
    publish_commerce_builder(EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "").tags(tags))
        .await
        .map_err(|e| format!("Failed to publish v2 event authorization: {e}"))?;
    Ok(())
}

/// Legacy merchant-signed participation authorization (`kind 3841`).
pub async fn publish_event_market_authorization(
    market_coordinate: &str,
    organizer_pubkey: &str,
    state: EventMarketAuthState,
) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to authorize event participation".to_string());
    }
    let tags = build_event_market_auth_tags(market_coordinate, organizer_pubkey, state);
    publish_commerce_builder(EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "").tags(tags))
        .await
        .map_err(|e| format!("Failed to publish event authorization: {e}"))?;
    Ok(())
}

/// Assign (or remove) one of a merchant's products for an Event Market occurrence (`kind 30410`),
/// enforcing Open Markets v2 suitability invariants (`content == ""`, deterministic `d`-tag).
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

    // Validate suitability when the listing is known in local cache
    if active && let Some(prod) = get_cached_product_by_coord(product_coordinate) {
        let parent_is_variable = prod
            .parent_product
            .as_deref()
            .and_then(get_cached_product_by_coord)
            .is_some_and(|p| p.product_type == ProductType::Variable);
        is_assignment_product_suitable(
            prod.product_type.as_str(),
            prod.format.is_digital(),
            prod.stock,
            parent_is_variable,
            inventory,
            &methods,
        )?;
    }

    let tags = build_event_market_assignment_v2_tags(
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        merchant_pubkey,
        state,
        inventory,
        &methods,
        None,
    );
    publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT), "").tags(tags),
    )
    .await
    .map_err(|e| format!("Failed to publish event product assignment: {e}"))?;
    Ok(())
}
