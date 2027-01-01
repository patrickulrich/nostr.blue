//! Event Markets Store (`kind 30409`, `3841` v1/v2 DAG, `30410` v1/v2 assignments + NIP-52 Calendar).
//!
//! Fetches and publishes Open Markets v2 Event Market rosters, organizer-signed
//! `seq = 0` merchant authorization DAGs, and per-occurrence product assignments,
//! resolving NIP-52 schedules (`31922`, `31923`, `31924`) in batched queries via
//! existing `nip52` parsers (zero N+1 relay round-trips).

use nostrblue_protocol::CompactSortExt;
use super::*;
use nostrblue_protocol::event::is_event_expired_at;
use nostrblue_protocol::nip52::{
    parse_calendar, parse_calendar_event, Calendar, CalendarEvent, KIND_CALENDAR,
    KIND_DATE_CALENDAR_EVENT, KIND_TIME_CALENDAR_EVENT,
};
use nostrblue_protocol::nip99_commerce::{
    build_event_market_assignment_v2_tags, build_event_market_auth_tags,
    build_event_market_auth_v2_tags, compute_nip52_day_buckets,
    is_assignment_product_suitable_for_handoff, parse_event_market_assignment,
    parse_event_market_auth, parse_product_coordinate, reduce_event_market_roster_revisions,
    reduce_event_market_rosters_by_coord, resolve_authorized_merchants_v2_from_events,
    try_build_event_market_roster_v2_tags, DeletionCandidate, EventAssignmentInventory,
    EventAssignmentState, EventAuthReductionState, EventFulfillmentMethod, EventMarketAssignment,
    EventMarketAuth, EventMarketAuthState, EventMarketAuthTransition, EventMarketOrganizerFee,
    EventMarketRoster, EventMarketRosterReduction, EventMarketStatus, EventPickupHandoffMode,
    EventRosterMerchant, ProductDeletionIndex, KIND_EVENT_MARKET, KIND_EVENT_MARKET_ASSIGNMENT,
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
    /// Verified organizer-authored `kind 5` deletion events observed for this market
    /// (needed to embed complete scoped deletion evidence in v2 Event Market orders).
    pub auth_deletion_events: Vec<NostrEvent>,
    pub assignments: Vec<EventMarketAssignment>,
    /// True if the Event Market organizer has published at least one NIP-17 DM
    /// inbox relay (`kind 10050`), required for `organizer_handoff` fulfillment.
    pub organizer_has_dm_inbox: bool,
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

    /// Walk ALL `kind 3841` DAG ancestry event IDs (`seq=0..tip`) for `merchant_pubkey`
    /// starting at `tip_id` (ordered root-to-tip, deduplicated).
    pub fn auth_dag_ancestry_ids(&self, merchant_pubkey: &str, tip_id: &str) -> Vec<String> {
        let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();
        let org_lower = self.roster.organizer_pubkey.to_ascii_lowercase();
        let norm_tip = tip_id.trim().to_ascii_lowercase();
        let roster_coord = super::normalize_shop_coord(&self.roster.coordinate);
        let by_id: HashMap<&str, &EventMarketAuthTransition> = self
            .auth_transitions
            .iter()
            .filter(|t| {
                super::normalize_shop_coord(&t.market_coordinate) == roster_coord
                    && t.merchant_pubkey == merch_lower
                    && (!t.is_v2 || t.author_pubkey == org_lower)
            })
            .map(|t| (t.event_id.as_str(), t))
            .collect();

        let mut visited: HashSet<String> = HashSet::new();
        let mut ordered: Vec<String> = Vec::new();
        fn visit(
            id: &str,
            by_id: &HashMap<&str, &EventMarketAuthTransition>,
            visited: &mut HashSet<String>,
            ordered: &mut Vec<String>,
        ) {
            if !visited.insert(id.to_string()) {
                return;
            }
            if let Some(node) = by_id.get(id) {
                for parent_id in &node.parents {
                    visit(parent_id.as_str(), by_id, visited, ordered);
                }
            }
            ordered.push(id.to_string());
        }
        visit(&norm_tip, &by_id, &mut visited, &mut ordered);
        ordered
    }

    /// Return verified organizer-authored `kind 5` deletion events scoped to
    /// `(roster.coordinate, merchant_pubkey)` or targeting any ID in `ancestry_ids`.
    pub fn scoped_auth_deletion_events(
        &self,
        merchant_pubkey: &str,
        ancestry_ids: &[String],
    ) -> Vec<NostrEvent> {
        let org_lower = self.roster.organizer_pubkey.to_ascii_lowercase();
        let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();
        let norm_market = normalize_shop_coord(&self.roster.coordinate);
        let ancestry_set: HashSet<String> = ancestry_ids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .collect();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ev in &self.auth_deletion_events {
            if ev.kind.as_u16() != 5 || ev.verify().is_err() {
                continue;
            }
            if ev.pubkey.to_hex().to_ascii_lowercase() != org_lower {
                continue;
            }
            let Some(del) = nostrblue_protocol::nip99_commerce::parse_commerce_deletion(ev) else {
                continue;
            };
            if !del.targeted_kinds.is_empty()
                && !del.targeted_kinds.contains(&KIND_EVENT_MARKET_AUTH)
            {
                continue;
            }
            let targets_ancestry = del
                .targeted_event_ids
                .iter()
                .any(|id| ancestry_set.contains(id));
            let has_market = ev.tags.iter().any(|t| {
                let s = t.as_slice();
                s.first().map(String::as_str) == Some("a")
                    && s.get(1)
                        .is_some_and(|c| normalize_shop_coord(c) == norm_market)
            });
            let has_merchant = ev.tags.iter().any(|t| {
                let s = t.as_slice();
                s.first().map(String::as_str) == Some("p")
                    && s.get(1)
                        .is_some_and(|p| p.trim().eq_ignore_ascii_case(&merch_lower))
            });
            if (targets_ancestry || (has_market && has_merchant))
                && seen.insert(ev.id.to_hex().to_ascii_lowercase())
            {
                out.push(ev.clone());
            }
        }
        out
    }
}

fn calendar_event_window(ev: &CalendarEvent) -> (u64, u64) {
    let start = ev.start_timestamp();
    if ev.kind == KIND_DATE_CALENDAR_EVENT || ev.is_all_day() {
        // Per NIP-52, kind 31922 `end` is exclusive; a single-day event with
        // omitted `end` (or `end == start`) spans the full 24-hour day.
        let end = ev
            .end_timestamp()
            .filter(|&e| e > start)
            .unwrap_or_else(|| start.saturating_add(86_400));
        return (start, end);
    }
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
    // Open Markets v2 Kind-30409 keeps event.content empty; prose description lives
    // on the linked NIP-52 calendar series / occurrence.
    if roster.description.is_none() {
        if let Some(cal) = calendar_series
            && !cal.content.trim().is_empty()
        {
            roster.description = Some(cal.content.clone());
        } else if let Some(occ) = occurrences.first()
            && !occ.event.content.trim().is_empty()
        {
            roster.description = Some(occ.event.content.clone());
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

async fn fetch_pool_and_commerce(
    client: &nostr_sdk::client::Client,
    filters: Vec<Filter>,
    commerce_urls: &[nostr::types::url::RelayUrl],
    profile: nostr_client::FetchProfile,
) -> Result<Vec<NostrEvent>> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let pool_fut = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(filters.clone()),
        profile,
    );
    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    let mut any_ok = false;
    let mut last_err = String::new();

    if commerce_urls.is_empty() {
        match pool_fut.await {
            Ok(evs) => {
                any_ok = true;
                for ev in evs {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
            Err(e) => last_err = e.to_string(),
        }
    } else {
        let targets: Vec<_> = commerce_urls
            .iter()
            .cloned()
            .map(|u| (u, filters.clone()))
            .collect();
        let commerce_fut = nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Discovery,
        );
        let (r1, r2) = futures::future::join(pool_fut, commerce_fut).await;
        match r1 {
            Ok(evs) => {
                any_ok = true;
                for ev in evs {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
            Err(e) => last_err = e.to_string(),
        }
        match r2 {
            Ok(evs) => {
                any_ok = true;
                for ev in evs {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
            Err(e) => {
                if last_err.is_empty() {
                    last_err = e.to_string();
                }
            }
        }
    }

    if any_ok {
        Ok(by_id.into_values().collect())
    } else {
        Err(last_err)
    }
}

async fn fetch_raw_deletions_for_authors(
    client: &nostr_sdk::client::Client,
    commerce_urls: &[nostr::types::url::RelayUrl],
    authors: &[PublicKey],
) -> (Vec<NostrEvent>, ProductDeletionIndex) {
    if authors.is_empty() {
        return (Vec::new(), ProductDeletionIndex::new());
    }
    let mut unique_authors: Vec<PublicKey> = Vec::with_capacity(authors.len());
    let mut seen: HashSet<PublicKey> = HashSet::with_capacity(authors.len());
    for pk in authors {
        if seen.insert(*pk) {
            unique_authors.push(*pk);
        }
    }
    let filters: Vec<Filter> = unique_authors
        .chunks(50)
        .map(|chunk| {
            Filter::new()
                .kind(Kind::EventDeletion)
                .authors(chunk.iter().copied())
                .limit(500)
        })
        .collect();

    let mut by_id: HashMap<EventId, NostrEvent> = HashMap::new();
    if let Ok(net_events) = fetch_pool_and_commerce(
        client,
        filters.clone(),
        commerce_urls,
        nostr_client::FetchProfile::Ui,
    )
    .await
    {
        for ev in net_events {
            if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                by_id.entry(ev.id).or_insert(ev);
            }
        }
    }
    for db_filter in filters {
        if let Ok(db_events) = nostr_client::query_db_with_client(client, db_filter).await {
            for ev in db_events {
                if ev.kind == Kind::EventDeletion && ev.verify().is_ok() {
                    by_id.entry(ev.id).or_insert(ev);
                }
            }
        }
    }
    let del_events: Vec<NostrEvent> = by_id.into_values().collect();
    if !del_events.is_empty() {
        crate::stores::event_cache::warm_events_from_db(&del_events);
    }
    let index = ProductDeletionIndex::from_events(&del_events);
    (del_events, index)
}

/// Fold raw addressable events (`kind:author:d`) down to the single newest
/// verified, non-expired, non-deleted revision per canonical coordinate BEFORE
/// parsing or filtering status (ensuring newer `cancelled`/`removed` revisions
/// always supersede older active ones and NIP-09 tombstones remove them).
fn fold_newest_addressable_events(
    events: Vec<NostrEvent>,
    deletion_index: &ProductDeletionIndex,
    now: u64,
) -> HashMap<String, NostrEvent> {
    let mut latest: HashMap<String, NostrEvent> = HashMap::new();
    for ev in events {
        if ev.verify().is_err() || is_event_expired_at(&ev, now) {
            continue;
        }
        if !super::feeds::is_event_live_commerce(&ev, now) {
            continue;
        }
        let Some(d_tag) = ev
            .tags
            .iter()
            .find(|t| t.kind() == "d")
            .and_then(|t| t.content())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let author = ev.pubkey.to_hex().to_ascii_lowercase();
        let coord = format!("{}:{author}:{d_tag}", ev.kind.as_u16());
        let eid = ev.id.to_hex().to_ascii_lowercase();
        if deletion_index.is_deleted(&DeletionCandidate {
            event_id: eid,
            author_pubkey: author,
            coordinate: Some(coord.clone()),
            created_at: ev.created_at.as_secs(),
        }) {
            continue;
        }
        let key = super::normalize_shop_coord(&coord);
        latest
            .entry(key)
            .and_modify(|prev| {
                if super::is_newer_replaceable_event(&ev, prev) {
                    *prev = ev.clone();
                }
            })
            .or_insert(ev);
    }
    latest
}

fn inbox_event_has_relay(ev: &NostrEvent) -> bool {
    ev.tags.iter().any(|t| {
        t.kind() == "relay"
            && t.content()
                .map(str::trim)
                .is_some_and(|u| u.starts_with("wss://") || u.starts_with("ws://"))
    })
}

async fn check_organizers_dm_inbox_batch(
    client: &nostr_sdk::client::Client,
    organizers: &[PublicKey],
) -> HashSet<String> {
    let mut ready: HashSet<String> = HashSet::new();
    if organizers.is_empty() {
        return ready;
    }
    let filter = Filter::new()
        .kind(Kind::InboxRelays)
        .authors(organizers.iter().copied())
        .limit((organizers.len() * 3).max(10));
    if let Ok(events) = crate::stores::relay::nip65::fetch_events_from_indexers(
        client,
        filter,
        Duration::from_secs(4),
    )
    .await
    {
        let mut latest_by_author: HashMap<String, NostrEvent> = HashMap::new();
        for ev in events {
            if ev.kind != Kind::InboxRelays || ev.verify().is_err() {
                continue;
            }
            let author = ev.pubkey.to_hex().to_ascii_lowercase();
            latest_by_author
                .entry(author)
                .and_modify(|prev| {
                    if super::is_newer_replaceable_event(&ev, prev) {
                        *prev = ev.clone();
                    }
                })
                .or_insert(ev);
        }
        for (author, ev) in latest_by_author {
            if inbox_event_has_relay(&ev) {
                ready.insert(author);
            }
        }
    }
    for pk in organizers {
        let hex = pk.to_hex().to_ascii_lowercase();
        if !ready.contains(&hex) {
            let urls = crate::stores::dms::inbox_relay_urls_for(*pk).await;
            if !urls.is_empty() {
                ready.insert(hex);
            }
        }
    }
    ready
}

async fn check_organizer_has_dm_inbox(
    client: &nostr_sdk::client::Client,
    org_pk: PublicKey,
) -> bool {
    let hex = org_pk.to_hex().to_ascii_lowercase();
    check_organizers_dm_inbox_batch(client, &[org_pk])
        .await
        .contains(&hex)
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
    let commerce_urls: Vec<nostr::types::url::RelayUrl> = commerce_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .collect();

    let raw_roster_events = fetch_pool_and_commerce(
        &client,
        vec![filter],
        &commerce_urls,
        nostr_client::FetchProfile::Std,
    )
    .await
    .unwrap_or_default();

    let org_pubkeys: Vec<PublicKey> = {
        let mut seen = HashSet::new();
        raw_roster_events
            .iter()
            .filter_map(|ev| seen.insert(ev.pubkey).then_some(ev.pubkey))
            .collect()
    };
    let (raw_del_events, del_index) =
        fetch_raw_deletions_for_authors(&client, &commerce_urls, &org_pubkeys).await;

    // Reduce ALL fetched kind-30409 revisions BEFORE parsing (verifying signatures,
    // NIP-40 expiration, NIP-09 deletions, and `prev`-lineage fork detection).
    let reduced = reduce_event_market_rosters_by_coord(&raw_roster_events, &del_index, now);
    let rosters: Vec<EventMarketRoster> = reduced
        .into_values()
        .filter_map(|outcome| match outcome {
            EventMarketRosterReduction::Live(roster) => Some(*roster),
            _ => None,
        })
        .collect();

    if rosters.is_empty() {
        *EVENT_MARKETS.write() = Vec::new();
        return Ok(Vec::new());
    }

    // Batched phase 1: fetch all referenced NIP-52 schedules (limit > 1 so revisions
    // fold cleanly before status filtering), organizer-scoped v2 kind-3841 auth DAGs,
    // and organizer NIP-17 Kind-10050 inbox readiness in parallel.
    let mut sched_filters: Vec<Filter> = Vec::new();
    let mut v2_market_coords: Vec<String> = Vec::new();
    let mut v1_market_coords: Vec<String> = Vec::new();
    let mut live_org_pks: Vec<PublicKey> = Vec::new();
    let mut seen_org = HashSet::new();
    for r in &rosters {
        if r.protocol_version >= 2 {
            v2_market_coords.push(r.coordinate.clone());
        } else {
            v1_market_coords.push(r.coordinate.clone());
        }
        if let Ok(pk) = PublicKey::from_hex(&r.organizer_pubkey)
            && seen_org.insert(pk)
        {
            live_org_pks.push(pk);
        }
        if let Some(ref sc) = r.schedule_coordinate
            && let Some((k, pk, d)) = parse_coord(sc)
        {
            sched_filters.push(
                Filter::new()
                    .kind(Kind::Custom(k))
                    .author(pk)
                    .identifier(&d)
                    .limit(20),
            );
        }
    }
    let mut auth_filters: Vec<Filter> = Vec::new();
    if !v2_market_coords.is_empty() && !live_org_pks.is_empty() {
        // Scope v2 kind-3841 fetch to organizer authors so unauthenticated spam
        // cannot evict real organizer DAG transitions.
        auth_filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
                .authors(live_org_pks.clone())
                .custom_tags(SingleLetterTag::from_char('a').unwrap(), v2_market_coords)
                .limit(400),
        );
    }
    if !v1_market_coords.is_empty() {
        auth_filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
                .custom_tags(SingleLetterTag::from_char('a').unwrap(), v1_market_coords)
                .limit(200),
        );
    }

    let mut all_market_coords: Vec<String> = Vec::new();
    for r in &rosters {
        if !all_market_coords.contains(&r.coordinate) {
            all_market_coords.push(r.coordinate.clone());
        }
    }
    let mut assign_filters: Vec<Filter> = Vec::new();
    if !all_market_coords.is_empty() {
        assign_filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT))
                .custom_tags(SingleLetterTag::from_char('a').unwrap(), all_market_coords)
                .limit(500),
        );
    }
    let mut merchant_pks: Vec<PublicKey> = Vec::new();
    let mut seen_merch_pk: HashSet<String> = HashSet::new();
    for r in &rosters {
        for pk_hex in &r.merchant_pubkeys {
            let norm = pk_hex.trim().to_ascii_lowercase();
            if seen_merch_pk.insert(norm)
                && let Ok(pk) = PublicKey::from_hex(pk_hex)
            {
                merchant_pks.push(pk);
            }
        }
    }
    let merchant_del_filters: Vec<Filter> = if merchant_pks.is_empty() {
        Vec::new()
    } else {
        vec![Filter::new().kind(Kind::EventDeletion).authors(merchant_pks).limit(400)]
    };

    let (sched_events_res, auth_events_res, assign_events_res, merch_del_res, ready_organizers) =
        futures::join!(
            fetch_pool_and_commerce(
                &client,
                sched_filters,
                &commerce_urls,
                nostr_client::FetchProfile::Ui,
            ),
            fetch_pool_and_commerce(
                &client,
                auth_filters,
                &commerce_urls,
                nostr_client::FetchProfile::Ui,
            ),
            fetch_pool_and_commerce(
                &client,
                assign_filters,
                &commerce_urls,
                nostr_client::FetchProfile::Ui,
            ),
            fetch_pool_and_commerce(
                &client,
                merchant_del_filters,
                &commerce_urls,
                nostr_client::FetchProfile::Ui,
            ),
            check_organizers_dm_inbox_batch(&client, &live_org_pks),
        );

    let folded_sched =
        fold_newest_addressable_events(sched_events_res.unwrap_or_default(), &del_index, now);
    let mut calendar_by_coord: HashMap<String, Calendar> = HashMap::new();
    let mut cal_event_by_coord: HashMap<String, CalendarEvent> = HashMap::new();
    let mut child_occ_filters: Vec<Filter> = Vec::new();

    for ev in folded_sched.into_values() {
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
                                .limit(20),
                        );
                    }
                }
                calendar_by_coord.insert(super::normalize_shop_coord(&cal.coordinate), cal);
            }
        } else if let Ok(cal_ev) = parse_calendar_event(&ev)
            && !cal_ev.is_cancelled()
        {
            cal_event_by_coord.insert(super::normalize_shop_coord(&cal_ev.coordinate), cal_ev);
        }
    }

    // Batched phase 2: fetch all child occurrences referenced by `kind 31924` calendar series
    // and filter out NIP-09 deleted and cancelled occurrences AFTER folding newest revision.
    if !child_occ_filters.is_empty()
        && let Ok(child_events) = fetch_pool_and_commerce(
            &client,
            child_occ_filters,
            &commerce_urls,
            nostr_client::FetchProfile::Ui,
        )
        .await
    {
        for oev in fold_newest_addressable_events(child_events, &del_index, now).into_values() {
            if let Ok(cal_ev) = parse_calendar_event(&oev)
                && !cal_ev.is_cancelled()
            {
                cal_event_by_coord.insert(super::normalize_shop_coord(&cal_ev.coordinate), cal_ev);
            }
        }
    }

    let raw_auth_events = auth_events_res.unwrap_or_default();
    let raw_assign_events = assign_events_res.unwrap_or_default();
    let mut all_deletions = raw_del_events.clone();
    all_deletions.extend(merch_del_res.unwrap_or_default());
    let combined_del_index = ProductDeletionIndex::from_events(&all_deletions);

    let mut bundles = Vec::with_capacity(rosters.len());
    for mut roster in rosters {
        let roster_coord = super::normalize_shop_coord(&roster.coordinate);
        let mut calendar_series: Option<Calendar> = None;
        let mut occurrences: Vec<EventMarketOccurrence> = Vec::new();

        if let Some(ref sc) = roster.schedule_coordinate {
            let sc_norm = super::normalize_shop_coord(sc);
            if let Some(cal) = calendar_by_coord.get(&sc_norm) {
                for ref_coord in &cal.event_refs {
                    if let Some(cal_ev) = cal_event_by_coord.get(&super::normalize_shop_coord(ref_coord)) {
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
            } else if let Some(cal_ev) = cal_event_by_coord.get(&sc_norm) {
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

        // Reduce raw verified kind-3841 + kind-5 deletion events directly so malformed
        // organizer transitions fail closed and mismatched repairs never clear deletions.
        let (transitions, auth_states) =
            resolve_authorized_merchants_v2_from_events(&roster, &raw_auth_events, &raw_del_events);
        let authorizations: Vec<EventMarketAuth> = transitions
            .iter()
            .filter(|t| super::normalize_shop_coord(&t.market_coordinate) == roster_coord)
            .map(|t| EventMarketAuth {
                event_id: t.event_id.clone(),
                merchant_pubkey: t.merchant_pubkey.clone(),
                market_coordinate: t.market_coordinate.clone(),
                state: t.state,
                created_at: t.created_at,
            })
            .collect();
        let authorized_merchants: HashSet<String> = auth_states
            .iter()
            .filter(|(_, st)| st.is_active())
            .map(|(pk, _)| pk.clone())
            .collect();
        let organizer_has_dm_inbox =
            ready_organizers.contains(&roster.organizer_pubkey.to_ascii_lowercase());
        let auth_deletion_events: Vec<NostrEvent> = raw_del_events
            .iter()
            .filter(|ev| {
                ev.kind.as_u16() == 5
                    && ev.verify().is_ok()
                    && ev
                        .pubkey
                        .to_hex()
                        .eq_ignore_ascii_case(&roster.organizer_pubkey)
            })
            .cloned()
            .collect();

        // Fold newest verified, non-expired, non-deleted `kind 30410` assignments per
        // `(author, d_tag)` BEFORE filtering `Removed`, matching `fetch_event_market_bundle`.
        let mut latest_assign: HashMap<(String, String), EventMarketAssignment> = HashMap::new();
        for ev in &raw_assign_events {
            if ev.verify().is_err() || is_event_expired_at(ev, now) {
                continue;
            }
            if !super::feeds::is_event_live_commerce(ev, now) {
                continue;
            }
            let Ok(a) = parse_event_market_assignment(ev) else {
                continue;
            };
            if super::normalize_shop_coord(&a.market_coordinate)
                != super::normalize_shop_coord(&roster.coordinate)
            {
                continue;
            }
            if !authorized_merchants.contains(&a.merchant_pubkey) {
                continue;
            }
            if combined_del_index.is_deleted(&DeletionCandidate {
                event_id: a.event_id.clone(),
                author_pubkey: a.author_pubkey.clone(),
                coordinate: Some(a.coordinate.clone()),
                created_at: a.created_at,
            }) {
                continue;
            }
            let key = (a.author_pubkey.clone(), a.d_tag.clone());
            latest_assign
                .entry(key)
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
        let assignments: Vec<EventMarketAssignment> = latest_assign
            .into_values()
            .filter(|a| a.state == EventAssignmentState::Active)
            .collect();

        let bundle = EventMarketBundle {
            roster,
            calendar_series,
            occurrences,
            authorized_merchants,
            authorizations,
            auth_transitions: transitions,
            auth_states,
            auth_deletion_events,
            assignments,
            organizer_has_dm_inbox,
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

    let now = now_secs();
    let commerce_relays =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let commerce_urls: Vec<nostr::types::url::RelayUrl> = commerce_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .collect();

    // Fetch ALL kind-30409 revisions (no `.limit(1)`!) alongside organizer NIP-09 deletions
    // so `prev`-lineage forks and deletions are reduced BEFORE parsing.
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET))
        .author(pubkey)
        .identifier(&d_tag)
        .limit(50);

    let org_authors = [pubkey];
    let (events_res, (raw_org_deletions, org_del_index)) = futures::join!(
        fetch_pool_and_commerce(
            &client,
            vec![filter],
            &commerce_urls,
            nostr_client::FetchProfile::Std,
        ),
        fetch_raw_deletions_for_authors(&client, &commerce_urls, &org_authors),
    );
    let events = events_res.map_err(|e| format!("Failed to fetch event market: {e}"))?;

    let roster = match reduce_event_market_roster_revisions(&events, &org_del_index, now) {
        EventMarketRosterReduction::Live(r) => *r,
        EventMarketRosterReduction::Deleted | EventMarketRosterReduction::Missing => {
            return Ok(None);
        }
        EventMarketRosterReduction::Conflicting { tip_ids } => {
            return Err(format!(
                "Event Market roster has conflicting revisions ({} concurrent tips); refusing to load ambiguous state.",
                tip_ids.len()
            ));
        }
        EventMarketRosterReduction::Malformed { reason } => {
            return Err(format!("Malformed Event Market roster: {reason}"));
        }
    };

    let bundle = hydrate_event_market_bundle(
        &client,
        &commerce_urls,
        roster,
        raw_org_deletions,
        org_del_index,
        true,
    )
    .await;
    cache_event_market_bundle(bundle.clone());
    Ok(Some(bundle))
}

async fn hydrate_event_market_bundle(
    client: &nostr_sdk::client::Client,
    commerce_urls: &[nostr::types::url::RelayUrl],
    mut roster: EventMarketRoster,
    raw_org_deletions: Vec<NostrEvent>,
    org_del_index: ProductDeletionIndex,
    include_assignments: bool,
) -> EventMarketBundle {
    let now = now_secs();
    let org_pk_parsed = PublicKey::from_hex(&roster.organizer_pubkey).ok();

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
                .limit(20);
            if let Ok(events) = fetch_pool_and_commerce(
                client,
                vec![sched_filter],
                commerce_urls,
                nostr_client::FetchProfile::Ui,
            )
            .await
            {
                let folded = fold_newest_addressable_events(events, &org_del_index, now);
                if let Some(ev) = folded.into_values().next() {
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
                                                .limit(20),
                                        )
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            if !occ_filters.is_empty()
                                && let Ok(occ_events) = fetch_pool_and_commerce(
                                    client,
                                    occ_filters,
                                    commerce_urls,
                                    nostr_client::FetchProfile::Ui,
                                )
                                .await
                            {
                                for oev in
                                    fold_newest_addressable_events(occ_events, &org_del_index, now)
                                        .into_values()
                                {
                                    if let Ok(cal_ev) = parse_calendar_event(&oev)
                                        && !cal_ev.is_cancelled()
                                    {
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
                    } else if let Ok(cal_ev) = parse_calendar_event(&ev)
                        && !cal_ev.is_cancelled()
                    {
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
        }
        (cal_ser, occs)
    };

    // Scope v2 kind-3841 fetch to the market organizer so third-party spam cannot
    // pollute or evict real DAG transitions.
    let auth_filter = if roster.protocol_version >= 2
        && let Some(org_pk) = org_pk_parsed
    {
        Filter::new()
            .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
            .author(org_pk)
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
            .limit(300)
    } else {
        Filter::new()
            .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
            .limit(300)
    };

    let merchant_pks: Vec<PublicKey> = roster
        .merchant_pubkeys
        .iter()
        .filter_map(|pk| PublicKey::from_hex(pk).ok())
        .collect();
    let assign_filter = if !merchant_pks.is_empty() {
        Filter::new()
            .kind(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT))
            .authors(merchant_pks.clone())
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
            .limit(400)
    } else {
        Filter::new()
            .kind(Kind::Custom(KIND_EVENT_MARKET_ASSIGNMENT))
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), &roster.coordinate)
            .limit(400)
    };

    let ((cal_ser, occs), auth_res, assign_res, merchant_del_res, organizer_has_dm_inbox) = futures::join!(
        sched_fut,
        fetch_pool_and_commerce(
            client,
            vec![auth_filter],
            commerce_urls,
            nostr_client::FetchProfile::Ui,
        ),
        async {
            if include_assignments {
                fetch_pool_and_commerce(
                    client,
                    vec![assign_filter],
                    commerce_urls,
                    nostr_client::FetchProfile::Ui,
                )
                .await
            } else {
                Ok(Vec::new())
            }
        },
        async {
            if include_assignments && !merchant_pks.is_empty() {
                fetch_raw_deletions_for_authors(client, commerce_urls, &merchant_pks).await
            } else {
                (Vec::new(), ProductDeletionIndex::new())
            }
        },
        async {
            match org_pk_parsed {
                Some(pk) => check_organizer_has_dm_inbox(client, pk).await,
                None => false,
            }
        },
    );

    let calendar_series = cal_ser;
    let mut occurrences = occs;
    occurrences.sort_compact_by_key(|o| o.start_secs);
    apply_calendar_metadata_fallbacks(&mut roster, &calendar_series, &occurrences);

    let mut all_deletions = raw_org_deletions;
    all_deletions.extend(merchant_del_res.0);
    let combined_del_index = ProductDeletionIndex::from_events(&all_deletions);

    let raw_auth_events = auth_res.unwrap_or_default();
    let (auth_transitions, auth_states) =
        resolve_authorized_merchants_v2_from_events(&roster, &raw_auth_events, &all_deletions);
    let authorizations: Vec<EventMarketAuth> = raw_auth_events
        .iter()
        .filter(|ev| ev.verify().is_ok())
        .filter_map(|ev| parse_event_market_auth(ev).ok())
        .collect();
    let authorized_merchants: HashSet<String> = auth_states
        .iter()
        .filter(|(_, st)| st.is_active())
        .map(|(pk, _)| pk.clone())
        .collect();

    let mut assignments = Vec::new();
    if include_assignments {
        // Fold newest verified, non-expired, non-deleted assignment per `(author, d_tag)`
        // BEFORE filtering out `Removed` so removals cannot be eclipsed by older active revisions.
        let mut latest: HashMap<(String, String), EventMarketAssignment> = HashMap::new();
        for ev in assign_res.unwrap_or_default() {
            if ev.verify().is_err() || is_event_expired_at(&ev, now) {
                continue;
            }
            if !super::feeds::is_event_live_commerce(&ev, now) {
                continue;
            }
            let Ok(a) = parse_event_market_assignment(&ev) else {
                continue;
            };
            if super::normalize_shop_coord(&a.market_coordinate)
                != super::normalize_shop_coord(&roster.coordinate)
            {
                continue;
            }
            if !authorized_merchants.contains(&a.merchant_pubkey) {
                continue;
            }
            if combined_del_index.is_deleted(&DeletionCandidate {
                event_id: a.event_id.clone(),
                author_pubkey: a.author_pubkey.clone(),
                coordinate: Some(a.coordinate.clone()),
                created_at: a.created_at,
            }) {
                continue;
            }
            let key = (a.author_pubkey.clone(), a.d_tag.clone());
            latest
                .entry(key)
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
        assignments = latest
            .into_values()
            .filter(|a| a.state == EventAssignmentState::Active)
            .collect();
    }

    let auth_deletion_events: Vec<NostrEvent> = all_deletions
        .iter()
        .filter(|ev| {
            ev.kind.as_u16() == 5
                && ev.verify().is_ok()
                && ev
                    .pubkey
                    .to_hex()
                    .eq_ignore_ascii_case(&roster.organizer_pubkey)
        })
        .cloned()
        .collect();

    EventMarketBundle {
        roster,
        calendar_series,
        occurrences,
        authorized_merchants,
        authorizations,
        auth_transitions,
        auth_states,
        auth_deletion_events,
        assignments,
        organizer_has_dm_inbox,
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
    if data.end_timestamp <= data.start_timestamp {
        return Err("Event end time must be after start time".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|e| format!("Not authenticated: {e}"))?;

    // Validate organizer fee terms and v2 merchant roster BEFORE publishing anything.
    let validated_fee = data
        .organizer_fee
        .as_ref()
        .map(EventMarketOrganizerFee::validate)
        .transpose()?;
    if let Some(ref fee) = validated_fee
        && fee.is_active()
        && let Some(exp) = fee.expires_at
        && exp <= now_secs()
    {
        return Err("Organizer fee expiry timestamp must be in the future".to_string());
    }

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
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    Some(if lower == pubkey {
                        "Host Booth".to_string()
                    } else {
                        "Vendor Booth".to_string()
                    })
                });
            EventRosterMerchant {
                pubkey: lower,
                handoff_mode: mode,
                assignment_label: label,
            }
        })
        .collect();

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

    // Validate all v2 kind-30409 tags up front (disallows self-selling organizer_handoff,
    // preserves booth label in 4th merchant slot, validates fee wire layout).
    let roster_tags = try_build_event_market_roster_v2_tags(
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
        validated_fee.as_ref(),
        &data.topics,
    )?;

    // 1. Publish NIP-52 time-based calendar event (`kind 31923`) with mandatory
    //    `["D", "<utc_day>"]` day-bucket tags covering the full schedule window.
    let mut cal_tags = vec![
        Tag::identifier(&schedule_d_tag),
        Tag::custom("title", vec![data.title.trim().to_string()]),
        Tag::custom("start", vec![data.start_timestamp.to_string()]),
        Tag::custom("end", vec![data.end_timestamp.to_string()]),
        Tag::custom("status", vec!["active".to_string()]),
    ];
    for utc_day in compute_nip52_day_buckets(data.start_timestamp, data.end_timestamp) {
        cal_tags.push(Tag::custom("D", vec![utc_day.to_string()]));
    }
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

    // 2. Publish Open Markets v2 Event Market Roster (`kind 30409`) with empty
    //    `event.content` per spec (prose description lives on the NIP-52 schedule event).
    publish_commerce_builder(
        EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "").tags(roster_tags),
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

/// Organizer action (Event Markets v2): ALWAYS fetches fresh organizer-authored
/// `kind 3841` DAG tips and `kind 5` deletions from relays before signing and
/// publishing a sequenced grant or revocation (`seq = 0` for root,
/// `1 + max(parent.seq)` for child/merge). Returns the published `seq`.
pub async fn publish_event_market_authorization_v2(
    bundle: &EventMarketBundle,
    merchant_pubkey: &str,
    state: EventMarketAuthState,
) -> Result<u64> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to authorize event merchants".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    if !my_pk.eq_ignore_ascii_case(&bundle.roster.organizer_pubkey) {
        return Err("Only the Event Market organizer can sign v2 kind 3841 authorizations".into());
    }
    let org_pk = PublicKey::from_hex(&bundle.roster.organizer_pubkey)
        .map_err(|e| format!("Invalid organizer pubkey: {e}"))?;
    let merch_lower = merchant_pubkey.trim().to_ascii_lowercase();

    // Always fetch fresh organizer-authored kind-3841 transitions + kind-5 deletions
    // from pool + commerce relays before computing (seq, parents) — never sign from
    // stale in-memory tips!
    let commerce_relays =
        crate::stores::relay::specialty::ensure_marketplace_relays_connected(&client).await;
    let commerce_urls: Vec<nostr::types::url::RelayUrl> = commerce_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .collect();
    let fresh_auth_filter = Filter::new()
        .kind(Kind::Custom(KIND_EVENT_MARKET_AUTH))
        .author(org_pk)
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            &bundle.roster.coordinate,
        )
        .limit(300);

    let org_authors = [org_pk];
    let (fresh_auth_res, (fresh_dels, _)) = futures::join!(
        fetch_pool_and_commerce(
            &client,
            vec![fresh_auth_filter],
            &commerce_urls,
            nostr_client::FetchProfile::Std,
        ),
        fetch_raw_deletions_for_authors(&client, &commerce_urls, &org_authors),
    );
    let fresh_auth_events = fresh_auth_res.map_err(|e| {
        format!("Failed to refresh live authorization DAG tips before signing: {e}")
    })?;

    let mut check_roster = bundle.roster.clone();
    if !check_roster
        .merchant_pubkeys
        .iter()
        .any(|m| m.eq_ignore_ascii_case(&merch_lower))
    {
        check_roster.merchant_pubkeys.push(merch_lower.clone());
    }
    let (fresh_transitions, fresh_states) =
        resolve_authorized_merchants_v2_from_events(&check_roster, &fresh_auth_events, &fresh_dels);

    let (seq, parents) = match fresh_states.get(&merch_lower) {
        Some(EventAuthReductionState::Missing) | None => (0u64, Vec::new()),
        Some(
            EventAuthReductionState::Active { tip_id, seq }
            | EventAuthReductionState::Revoked { tip_id, seq },
        ) => (seq.saturating_add(1), vec![tip_id.clone()]),
        Some(EventAuthReductionState::Conflicting { tip_ids }) => {
            // Merge all live conflicting tips so the organizer resolves the fork cleanly.
            let max_seq = tip_ids
                .iter()
                .filter_map(|id| {
                    fresh_transitions
                        .iter()
                        .find(|t| t.event_id == *id)
                        .and_then(|t| t.seq)
                })
                .max()
                .unwrap_or(0);
            (max_seq.saturating_add(1), tip_ids.clone())
        }
        Some(EventAuthReductionState::Malformed { reason }) => {
            return Err(format!(
                "Cannot sign authorization transition: live DAG is malformed ({reason})"
            ));
        }
        Some(EventAuthReductionState::MissingParent { missing_parent_ids }) => {
            return Err(format!(
                "Cannot sign authorization transition: {} parent transition(s) missing from relays",
                missing_parent_ids.len()
            ));
        }
        Some(EventAuthReductionState::Deleted { .. } | EventAuthReductionState::DeletedUnknown) => {
            return Err(
                "Cannot append to an authorization DAG with an unrepaired NIP-09 deletion"
                    .to_string(),
            );
        }
    };

    let tags = build_event_market_auth_v2_tags(
        &bundle.roster.coordinate,
        &merch_lower,
        state,
        seq,
        &parents,
        None,
    );
    publish_commerce_builder(EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET_AUTH), "").tags(tags))
        .await
        .map_err(|e| format!("Failed to publish v2 event authorization: {e}"))?;
    Ok(seq)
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
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    let (prod_merchant_pk, _) = parse_product_coordinate(product_coordinate)
        .ok_or("Invalid 30402 product coordinate for event assignment")?;
    if !my_pk.eq_ignore_ascii_case(&prod_merchant_pk)
        || !my_pk.eq_ignore_ascii_case(merchant_pubkey.trim())
    {
        return Err("Only the product's own merchant can publish kind 30410 assignments".to_string());
    }

    let state = if active {
        EventAssignmentState::Active
    } else {
        EventAssignmentState::Removed
    };
    let inventory = if !active {
        match tracked_qty {
            Some(_) => EventAssignmentInventory::Tracked(0),
            None => EventAssignmentInventory::Untracked,
        }
    } else {
        match tracked_qty {
            Some(qty) => EventAssignmentInventory::Tracked(qty),
            None => EventAssignmentInventory::Untracked,
        }
    };
    let methods = if !active {
        Vec::new()
    } else if fulfillment_methods.is_empty() {
        vec![EventFulfillmentMethod::Pickup]
    } else {
        fulfillment_methods
    };

    // Enforce full suitability (visibility/status, price evidence, non-Variable-parent,
    // tracked stock <= product stock, digital/physical fulfillment compatibility, and roster handoff mode).
    let roster_handoff_mode = if dioxus::core::Runtime::try_current().is_some() {
        let mkt_key = normalize_shop_coord(market_coordinate);
        EVENT_MARKETS_STORE
            .resolve()
            .peek_entry(&mkt_key)
            .and_then(|b| {
                b.roster
                    .merchants
                    .iter()
                    .find(|m| m.pubkey.eq_ignore_ascii_case(&my_pk))
                    .map(|m| m.handoff_mode)
            })
    } else {
        None
    };
    if active && let Some(prod) = get_cached_product_by_coord(product_coordinate) {
        let parent_is_variable = prod
            .parent_product
            .as_deref()
            .and_then(get_cached_product_by_coord)
            .is_some_and(|p| p.product_type == ProductType::Variable);
        is_assignment_product_suitable_for_handoff(
            prod.product_type.as_str(),
            prod.format.is_digital(),
            prod.listing_status(),
            prod.price_evidence_malformed,
            prod.stock,
            parent_is_variable,
            inventory,
            &methods,
            None,
            roster_handoff_mode,
        )?;
    }

    let tags = build_event_market_assignment_v2_tags(
        market_coordinate,
        occurrence_coordinate,
        product_coordinate,
        &my_pk,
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

/// Publish a new v2 `kind 30409` roster revision updating/disabling/renewing the
/// organizer fee terms (`prev` chained to `bundle.roster.event_id`).
pub async fn publish_event_market_fee_update(
    bundle: &EventMarketBundle,
    organizer_fee: Option<EventMarketOrganizerFee>,
) -> Result<()> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in as the event organizer to update fee terms".to_string());
    }
    let my_pk = nostr_client::get_cached_pubkey()
        .map(|p| p.to_hex().to_ascii_lowercase())
        .map_err(|e| format!("Not authenticated: {e}"))?;
    if !my_pk.eq_ignore_ascii_case(&bundle.roster.organizer_pubkey) {
        return Err("Only the Event Market organizer can update organizer fee terms".to_string());
    }
    let schedule_coord = bundle
        .roster
        .schedule_coordinate
        .as_deref()
        .ok_or("Event Market roster is missing its NIP-52 schedule coordinate")?;
    let validated_fee = organizer_fee
        .as_ref()
        .map(EventMarketOrganizerFee::validate)
        .transpose()?;
    if let Some(ref fee) = validated_fee
        && fee.is_active()
        && let Some(exp) = fee.expires_at
        && exp <= now_secs()
    {
        return Err("Organizer fee expiry timestamp must be in the future".to_string());
    }
    let merchants: Vec<EventRosterMerchant> = bundle
        .roster
        .merchants
        .iter()
        .map(|m| {
            let label = m
                .assignment_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    Some(if m.pubkey.eq_ignore_ascii_case(&my_pk) {
                        "Host Booth".to_string()
                    } else {
                        "Vendor Booth".to_string()
                    })
                });
            EventRosterMerchant {
                pubkey: m.pubkey.clone(),
                handoff_mode: m.handoff_mode,
                assignment_label: label,
            }
        })
        .collect();
    let tags = try_build_event_market_roster_v2_tags(
        &bundle.roster.d_tag,
        schedule_coord,
        bundle.roster.status,
        &merchants,
        (!bundle.roster.title.trim().is_empty()).then_some(bundle.roster.title.as_str()),
        bundle.roster.summary.as_deref(),
        bundle.roster.banner.as_deref(),
        bundle.roster.location.as_deref(),
        bundle.roster.geohash.as_deref(),
        bundle.roster.pickup_instructions.as_deref(),
        Some(&bundle.roster.event_id),
        validated_fee.as_ref(),
        &bundle.roster.tags,
    )?;
    publish_commerce_builder(EventBuilder::new(Kind::Custom(KIND_EVENT_MARKET), "").tags(tags))
        .await
        .map_err(|e| format!("Failed to publish updated Event Market roster fee terms: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod p2_36_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn fold_newest_addressable_events_preserves_mixed_case_d_tags() {
        let keys = Keys::generate();
        let ev_upper = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "upper")
            .tag(Tag::identifier("WidgetA"))
            .finalize(&keys)
            .unwrap();
        let ev_lower = EventBuilder::new(Kind::Custom(KIND_PRODUCT), "lower")
            .tag(Tag::identifier("widgeta"))
            .finalize(&keys)
            .unwrap();

        let folded = fold_newest_addressable_events(
            vec![ev_upper, ev_lower],
            &ProductDeletionIndex::new(),
            now_secs(),
        );
        assert_eq!(folded.len(), 2, "distinct-case d-tags must not collapse");
        let pk = keys.public_key().to_hex();
        assert!(folded.contains_key(&format!("{KIND_PRODUCT}:{pk}:WidgetA")));
        assert!(folded.contains_key(&format!("{KIND_PRODUCT}:{pk}:widgeta")));
    }
}
