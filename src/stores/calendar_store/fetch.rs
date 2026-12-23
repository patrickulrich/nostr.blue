use super::*;
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay::specialty;
use crate::stores::settings_store::{AppSettingsStoreExt, ExternalIcsFeedPref, SETTINGS};
use nostrblue_protocol::nip52::{fold_mls_calendar_events, MlsRawAppEvent};

/// Tracks last fetch Unix timestamp per external `.ics` feed ID for 30-min TTL.
static ICS_FEED_FETCHED_AT: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const ICS_FEED_TTL_SECS: u64 = 30 * 60;
const MAX_ICS_FEED_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn clear_ics_fetch_timestamps() {
    ICS_FEED_FETCHED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Relay routing choice for `/events` discovery fetches.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum EventRelaySource {
    /// User's NIP-65 READ pool (or `DEFAULT_RELAYS` when signed out), plus any
    /// enabled GOSSIP-only community / saved event relays from `CalendarSettings`.
    #[default]
    AutoWithCommunity,
    /// Strictly the user's READ pool (`FetchTarget::Auto`) without specialty relays.
    MyRelaysOnly,
    /// Query a single custom relay URL (e.g., `?relay=wss://...` conference relay).
    CustomRelay(String),
}

/// Parse raw Nostr events into [`UnifiedEvent`]s, caching calendar and live
/// activities into their O(1) reactive registries along the way.
fn parse_and_cache_unified_events(events: &[NostrEvent]) -> Vec<UnifiedEvent> {
    let mut cal_raw = Vec::new();
    let mut live_raw = Vec::new();
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        match ev.kind.as_u16() {
            KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT => {
                if let Ok(cal) = parse_calendar_event(ev) {
                    out.push(UnifiedEvent::Calendar(cal));
                    cal_raw.push(ev.clone());
                }
            }
            KIND_MEETING_ROOM => {
                if let Ok(m) = parse_meeting_room_event(ev) {
                    out.push(UnifiedEvent::Live(LiveActivityEvent::Meeting(m)));
                    live_raw.push(ev.clone());
                }
            }
            KIND_MEETING_SPACE => {
                if let Ok(s) = parse_meeting_space(ev) {
                    out.push(UnifiedEvent::Live(LiveActivityEvent::Space(s)));
                    live_raw.push(ev.clone());
                }
            }
            _ => {}
        }
    }
    if !cal_raw.is_empty() {
        cache_calendar_events(&cal_raw);
    }
    if !live_raw.is_empty() {
        cache_live_events(&live_raw);
    }
    dedupe_events_by_coordinate(out)
}

/// Resolve enabled GOSSIP-only specialty / custom event relay URLs to query in
/// parallel with the user's READ pool.
async fn connect_extra_event_relays(
    client: &Client,
    source: &EventRelaySource,
) -> Vec<RelayUrl> {
    let urls: Vec<String> = match source {
        EventRelaySource::MyRelaysOnly => return Vec::new(),
        EventRelaySource::CustomRelay(url) => vec![url.clone()],
        EventRelaySource::AutoWithCommunity => {
            let cal_cfg = SETTINGS.resolve().calendar().peek().clone();
            let mut list = Vec::new();
            if cal_cfg.use_community_event_relays {
                list.push(specialty::urls::EVENTS_COMMUNITY.to_string());
            }
            for custom in cal_cfg.custom_event_relays {
                if !custom.trim().is_empty() && !list.iter().any(|u| u == &custom) {
                    list.push(custom);
                }
            }
            list
        }
    };
    if urls.is_empty() {
        return Vec::new();
    }
    let futs = urls.iter().map(|url| {
        specialty::ensure_event_relay_connected_bounded(client, url, Duration::from_secs(3))
    });
    futures::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// Run a discovery filter across the requested [`EventRelaySource`] using the
/// unified `nostr_client::fetch` facade (never stopping early on stale DB hits).
async fn fetch_with_event_source(
    filter: Filter,
    source: &EventRelaySource,
    profile: FetchProfile,
) -> StdResult<Vec<NostrEvent>, String> {
    match source {
        EventRelaySource::CustomRelay(_) => {
            let client = nostr_client::get_client().ok_or("Client not initialized")?;
            let relays = connect_extra_event_relays(&client, source).await;
            if relays.is_empty() {
                return Err("Could not connect to custom event relay".to_string());
            }
            let targets: Vec<(RelayUrl, Vec<Filter>)> = relays
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            nostr_client::fetch_with_client(&client, FetchTarget::Targeted(targets), profile)
                .await
                .map_err(|e| e.to_string())
        }
        EventRelaySource::MyRelaysOnly => nostr_client::fetch(filter, profile)
            .await
            .map_err(|e| e.to_string()),
        EventRelaySource::AutoWithCommunity => {
            let auto_fut = nostr_client::fetch(filter.clone(), profile);
            let extra_fut = async {
                let Some(client) = nostr_client::get_client() else {
                    return Ok(Vec::new());
                };
                let extra_relays = connect_extra_event_relays(&client, source).await;
                if extra_relays.is_empty() {
                    return Ok(Vec::new());
                }
                let targets: Vec<(RelayUrl, Vec<Filter>)> = extra_relays
                    .into_iter()
                    .map(|url| (url, vec![filter.clone()]))
                    .collect();
                nostr_client::fetch_with_client(&client, FetchTarget::Targeted(targets), profile)
                    .await
            };
            let (auto_res, extra_res) = futures::join!(auto_fut, extra_fut);
            let mut combined = Vec::new();
            let mut had_ok = false;
            if let Ok(events) = auto_res {
                had_ok = true;
                combined.extend(events);
            }
            if let Ok(events) = extra_res {
                had_ok = true;
                combined.extend(events);
            }
            if !had_ok {
                return Err("Failed to fetch events from relays".to_string());
            }
            Ok(combined)
        }
    }
}

/// Query local database cache immediately for instant first-paint before relay
/// results arrive (`Paint` pattern).
pub async fn query_cached_events_from_db(limit: usize) -> Vec<UnifiedEvent> {
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let filter = all_events_filter(limit, None);
    let Ok(events) = client.database().query(filter).await else {
        return Vec::new();
    };
    let raw: Vec<NostrEvent> = events.into_iter().collect();
    parse_and_cache_unified_events(&raw)
}

/// RAII guard for [`LOADING_EVENTS`].
///
/// Uses a single mutable borrow (`try_write_unchecked`) on entry and drop so a
/// concurrent `peek()` and `write()` can never overlap in one statement, and
/// guarantees the counter decrements if the fetch future is dropped mid-await.
pub(super) struct LoadingEventsGuard {
    active: bool,
}

impl LoadingEventsGuard {
    pub(super) fn enter() -> Self {
        let active = if dioxus_core::Runtime::try_current().is_some()
            && let Ok(mut count) = LOADING_EVENTS.try_write_unchecked()
        {
            *count = count.saturating_add(1);
            true
        } else {
            false
        };
        Self { active }
    }
}

impl Drop for LoadingEventsGuard {
    fn drop(&mut self) {
        if self.active
            && dioxus_core::Runtime::try_current().is_some()
            && let Ok(mut count) = LOADING_EVENTS.try_write_unchecked()
        {
            *count = count.saturating_sub(1);
        }
    }
}

/// Fetch calendar events (`31922`/`31923`).
pub async fn fetch_calendar_events(limit: usize) -> StdResult<Vec<CalendarEvent>, String> {
    let loading_guard = LoadingEventsGuard::enter();
    let filter = calendar_events_filter(limit);
    let result = nostr_client::fetch(filter, FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string());
    drop(loading_guard);
    match result {
        Ok(events) => {
            cache_calendar_events(&events);
            Ok(events
                .iter()
                .filter_map(|e| parse_calendar_event(e).ok())
                .collect())
        }
        Err(e) => Err(e),
    }
}

/// Fetch meetings (spaces `30312` and rooms `30313`).
pub async fn fetch_meetings(limit: usize) -> StdResult<Vec<LiveActivityEvent>, String> {
    let filter = meetings_filter(limit);
    let events = nostr_client::fetch(filter, FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string())?;
    cache_live_events(&events);
    Ok(events
        .iter()
        .filter_map(|e| match e.kind.as_u16() {
            KIND_MEETING_ROOM => parse_meeting_room_event(e).ok().map(LiveActivityEvent::Meeting),
            KIND_MEETING_SPACE => parse_meeting_space(e).ok().map(LiveActivityEvent::Space),
            _ => None,
        })
        .collect())
}

/// Fetch all events (calendar + meetings) in a single multi-kind REQ.
pub async fn fetch_all_events(limit: usize) -> StdResult<Vec<UnifiedEvent>, String> {
    let (events, _) = fetch_all_events_paginated(limit, None).await?;
    Ok(events)
}

/// Fetch all events (calendar + meetings) with cursor pagination using the
/// default [`EventRelaySource::AutoWithCommunity`].
pub async fn fetch_all_events_paginated(
    limit: usize,
    until: Option<u64>,
) -> StdResult<(Vec<UnifiedEvent>, Option<u64>), String> {
    fetch_events_paginated_with_source(limit, until, &EventRelaySource::AutoWithCommunity).await
}

/// Fetch all events (calendar + meetings) with cursor pagination and an
/// explicit [`EventRelaySource`].
pub async fn fetch_events_paginated_with_source(
    limit: usize,
    until: Option<u64>,
    source: &EventRelaySource,
) -> StdResult<(Vec<UnifiedEvent>, Option<u64>), String> {
    let loading_guard = LoadingEventsGuard::enter();
    let filter = all_events_filter(limit, until);
    let res = fetch_with_event_source(filter, source, FetchProfile::Discovery).await;
    drop(loading_guard);
    let raw = res?;
    let oldest_ts = raw.iter().map(|e| e.created_at.as_secs()).min();
    let unified = parse_and_cache_unified_events(&raw);
    Ok((unified, oldest_ts))
}

/// Fetch NIP-52 calendar events matching any geohash prefix in `cells` (e.g.,
/// from `nostrblue_protocol::places::visible_geohash_cells`).
pub async fn fetch_events_by_geohash_cells(
    cells: &[String],
    limit: usize,
    source: &EventRelaySource,
) -> StdResult<Vec<UnifiedEvent>, String> {
    if cells.is_empty() {
        return Ok(Vec::new());
    }
    let filter = Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ])
        .custom_tags(
            SingleLetterTag::from_char('g').unwrap(),
            cells.iter().cloned(),
        )
        .limit(limit);
    let raw = fetch_with_event_source(filter, source, FetchProfile::Discovery).await?;
    Ok(parse_and_cache_unified_events(&raw))
}

/// Fetch events matching a hashtag (`#t` relay-side filter).
pub async fn fetch_events_by_hashtag(
    tag: &str,
    limit: usize,
    source: &EventRelaySource,
) -> StdResult<Vec<UnifiedEvent>, String> {
    let cleaned = tag.trim().trim_start_matches('#').to_lowercase();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    let filter = all_events_filter(limit, None).hashtag(cleaned);
    let raw = fetch_with_event_source(filter, source, FetchProfile::Discovery).await?;
    Ok(parse_and_cache_unified_events(&raw))
}

/// Fetch events authored by a set of followed pubkeys (chunked to stay well
/// within relay filter limits).
pub async fn fetch_events_from_follows(
    follows: &[PublicKey],
    limit: usize,
) -> StdResult<Vec<UnifiedEvent>, String> {
    if follows.is_empty() {
        return Ok(Vec::new());
    }
    let filters: Vec<Filter> = follows
        .chunks(150)
        .map(|chunk| all_events_filter(limit, None).authors(chunk.iter().copied()))
        .collect();
    let raw = nostr_client::fetch(filters, FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string())?;
    Ok(parse_and_cache_unified_events(&raw))
}

/// Fetch kind-31925 RSVPs authored by `follows`, fold into [`FollowsGoingEntry`]s,
/// and batch-resolve any target event coordinates not yet cached.
pub async fn fetch_follows_going(
    follows: &[PublicKey],
    limit: usize,
) -> StdResult<(Vec<UnifiedEvent>, Vec<FollowsGoingEntry>), String> {
    if follows.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let filters: Vec<Filter> = follows
        .chunks(150)
        .map(|chunk| {
            Filter::new()
                .kind(Kind::Custom(KIND_CALENDAR_RSVP))
                .authors(chunk.iter().copied())
                .limit(limit)
        })
        .collect();
    let raw = nostr_client::fetch(filters, FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string())?;

    let mut by_coord: HashMap<String, Vec<CalendarRsvp>> = HashMap::new();
    let mut parsed_rsvps = Vec::new();
    for ev in &raw {
        if let Ok(rsvp) = parse_calendar_rsvp(ev) {
            by_coord
                .entry(rsvp.event_coordinate.clone())
                .or_default()
                .push(rsvp.clone());
            parsed_rsvps.push(rsvp);
        }
    }
    for (coord, list) in by_coord {
        cache_rsvps(&coord, list);
    }

    let follow_hex_set: HashSet<String> = follows.iter().map(|pk| pk.to_hex()).collect();
    let mut known_starts: HashMap<String, u64> = HashMap::new();
    for ev in get_all_cached_events() {
        known_starts.insert(ev.coordinate.clone(), ev.start_timestamp());
    }
    let now_secs = crate::platform::timestamp::now_secs();
    let initial_entries =
        compute_follows_going(&parsed_rsvps, &follow_hex_set, &known_starts, now_secs);

    let missing_coords: Vec<String> = initial_entries
        .iter()
        .filter(|entry| get_cached_event(&entry.event_coordinate).is_none())
        .map(|entry| entry.event_coordinate.clone())
        .take(80)
        .collect();
    if !missing_coords.is_empty() {
        let _ = fetch_events_by_coordinates_batch(&missing_coords).await;
    }

    let mut resolved = Vec::new();
    let mut refreshed_starts = known_starts;
    for entry in &initial_entries {
        if let Some(cal) = get_cached_event(&entry.event_coordinate) {
            refreshed_starts.insert(cal.coordinate.clone(), cal.start_timestamp());
            if !cal.is_cancelled() && cal.end_timestamp().unwrap_or(cal.start_timestamp() + 86_400) >= now_secs {
                resolved.push(UnifiedEvent::Calendar(cal));
            }
        }
    }
    let final_entries =
        compute_follows_going(&parsed_rsvps, &follow_hex_set, &refreshed_starts, now_secs);
    Ok((dedupe_events_by_coordinate(resolved), final_entries))
}

/// Batch-fetch events by a list of `kind:pubkey:d` coordinates (replaces N+1
/// individual fetches with chunked multi-filter REQs).
pub async fn fetch_events_by_coordinates_batch(
    coords: &[String],
) -> StdResult<Vec<UnifiedEvent>, String> {
    if coords.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for c in coords {
        if !c.is_empty() && seen.insert(c.clone()) {
            unique.push(c.clone());
        }
    }
    let mut filters: Vec<Filter> = Vec::new();
    for coord_str in &unique {
        let parts: Vec<&str> = coord_str.split(':').collect();
        if parts.len() < 3 {
            continue;
        }
        let Ok(kind_num) = parts[0].parse::<u16>() else {
            continue;
        };
        let Ok(pk) = PublicKey::from_hex(parts[1]) else {
            continue;
        };
        let d_tag = parts[2..].join(":");
        filters.push(
            Filter::new()
                .kind(Kind::Custom(kind_num))
                .author(pk)
                .identifier(d_tag)
                .limit(1),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let mut all_raw = Vec::new();
    for chunk in filters.chunks(40) {
        if let Ok(events) = nostr_client::fetch(chunk.to_vec(), FetchProfile::Std).await {
            all_raw.extend(events);
        }
    }
    Ok(parse_and_cache_unified_events(&all_raw))
}

/// Batch-hydrate `EVENT_RSVPS_REGISTRY` for a page of event coordinates in a
/// single `#a` REQ (fixes always-0 RSVP counts on `/events`).
pub async fn fetch_rsvps_batch(coords: &[String]) -> StdResult<(), String> {
    let unique: Vec<String> = coords
        .iter()
        .filter(|c| c.starts_with("31922:") || c.starts_with("31923:"))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Ok(());
    }
    for chunk in unique.chunks(50) {
        let filter = Filter::new()
            .kind(Kind::Custom(KIND_CALENDAR_RSVP))
            .custom_tags(
                SingleLetterTag::from_char('a').unwrap(),
                chunk.iter().cloned(),
            )
            .limit(500);
        if let Ok(events) = nostr_client::fetch(filter, FetchProfile::Ui).await {
            let mut by_coord: HashMap<String, Vec<CalendarRsvp>> = HashMap::new();
            for ev in &events {
                if let Ok(rsvp) = parse_calendar_rsvp(ev) {
                    by_coord
                        .entry(rsvp.event_coordinate.clone())
                        .or_default()
                        .push(rsvp);
                }
            }
            for (coord, list) in by_coord {
                cache_rsvps(&coord, list);
            }
        }
    }
    Ok(())
}

/// Fetch personal calendar events for the signed-in user:
/// - Authored (`31922`/`31923`)
/// - Invited (`#p` `31922`/`31923`)
/// - RSVP'd (`Accepted` AND `Tentative`)
/// - Bookmarked (`10003` private + public calendar event coordinates)
/// - User's own Kind-31924 calendars + subscribed Kind-31924 calendars
pub async fn fetch_personal_calendar_events() -> StdResult<Vec<UnifiedEvent>, String> {
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pk = PublicKey::from_hex(&pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;

    let authored_and_calendars = Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
            Kind::Custom(KIND_CALENDAR),
            Kind::Custom(KIND_CALENDAR_RSVP),
        ])
        .author(pk)
        .limit(400);
    let invited_filter = Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ])
        .pubkey(pk)
        .limit(200);

    let (own_res, invited_res) = futures::join!(
        nostr_client::fetch(authored_and_calendars, FetchProfile::Std),
        nostr_client::fetch(invited_filter, FetchProfile::Std),
    );

    let mut all_events = Vec::new();
    let mut seen_coords = HashSet::new();
    let mut rsvp_raw = Vec::new();
    let mut extra_coords_to_resolve: Vec<String> = Vec::new();

    if let Ok(events) = own_res {
        let mut cal_events_raw = Vec::new();
        for ev in events {
            match ev.kind.as_u16() {
                KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT => {
                    if let Ok(cal) = parse_calendar_event(&ev) {
                        seen_coords.insert(cal.coordinate.clone());
                        all_events.push(UnifiedEvent::Calendar(cal));
                        cal_events_raw.push(ev);
                    }
                }
                KIND_CALENDAR => {
                    if let Ok(calendar) = parse_calendar(&ev) {
                        for ref_coord in &calendar.event_refs {
                            extra_coords_to_resolve.push(ref_coord.clone());
                        }
                        cache_calendar(calendar);
                    }
                }
                KIND_CALENDAR_RSVP => {
                    if let Ok(rsvp) = parse_calendar_rsvp(&ev) {
                        rsvp_raw.push(rsvp);
                    }
                }
                _ => {}
            }
        }
        if !cal_events_raw.is_empty() {
            cache_calendar_events(&cal_events_raw);
        }
    }

    if let Ok(events) = invited_res {
        cache_calendar_events(&events);
        for ev in events {
            if let Ok(cal) = parse_calendar_event(&ev) {
                seen_coords.insert(cal.coordinate.clone());
                all_events.push(UnifiedEvent::Calendar(cal));
            }
        }
    }

    // Resolve newest RSVP per coordinate; include BOTH Accepted and Tentative.
    let latest_rsvps = dedupe_rsvps_by_coordinate(rsvp_raw);
    for rsvp in &latest_rsvps {
        cache_my_rsvp(rsvp.clone());
        if matches!(rsvp.status, RsvpStatus::Accepted | RsvpStatus::Tentative)
            && !rsvp.event_coordinate.is_empty()
        {
            extra_coords_to_resolve.push(rsvp.event_coordinate.clone());
        }
    }

    // Include privately & publicly bookmarked NIP-52 calendar coordinates.
    for coord in crate::stores::bookmarks::get_bookmarked_calendar_event_coords() {
        extra_coords_to_resolve.push(coord);
    }

    // Fetch subscribed Kind-31924 calendars and collect their event refs.
    let subscribed_coords: Vec<String> = SETTINGS
        .resolve()
        .calendar()
        .peek()
        .subscribed_calendars
        .iter()
        .filter(|s| s.visible && !s.coordinate.is_empty())
        .map(|s| s.coordinate.clone())
        .collect();
    if !subscribed_coords.is_empty() {
        let _ = fetch_calendars_by_coordinates(&subscribed_coords).await;
        for c_coord in &subscribed_coords {
            if let Some(cal) = get_cached_calendar(c_coord) {
                extra_coords_to_resolve.extend(cal.event_refs);
            }
        }
    }

    let missing: Vec<String> = extra_coords_to_resolve
        .into_iter()
        .filter(|c| !seen_coords.contains(c))
        .collect();
    if !missing.is_empty()
        && let Ok(resolved) = fetch_events_by_coordinates_batch(&missing).await
    {
        for ev in resolved {
            seen_coords.insert(ev.coordinate().to_string());
            all_events.push(ev);
        }
    }

    Ok(dedupe_events_by_coordinate(all_events))
}

/// Fetch NIP-29 group-scoped calendar events (`31922`/`31923` with `#h` tag)
/// from all groups the user has joined (optional `/calendar` source layer).
pub async fn fetch_nip29_group_events() -> StdResult<Vec<UnifiedEvent>, String> {
    let groups = crate::stores::social::group_store::fetch_user_groups().await?;
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut by_relay: HashMap<String, Vec<String>> = HashMap::new();
    for g in &groups {
        by_relay
            .entry(g.relay_url.clone())
            .or_default()
            .push(g.id.clone());
    }

    let mut targets: Vec<(RelayUrl, Vec<Filter>)> = Vec::new();
    for (relay_url, group_ids) in &by_relay {
        if let Some(url) =
            specialty::ensure_event_relay_connected_bounded(&client, relay_url, Duration::from_secs(3))
                .await
        {
            let filter = Filter::new()
                .kinds([
                    Kind::Custom(KIND_DATE_CALENDAR_EVENT),
                    Kind::Custom(KIND_TIME_CALENDAR_EVENT),
                ])
                .custom_tags(
                    SingleLetterTag::from_char('h').unwrap(),
                    group_ids.iter().cloned(),
                )
                .limit(100);
            targets.push((url, vec![filter]));
        }
    }
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch_with_client(&client, FetchTarget::Targeted(targets), FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;

    let relay_by_gid: HashMap<&str, &str> = groups
        .iter()
        .map(|g| (g.id.as_str(), g.relay_url.as_str()))
        .collect();
    let mut out = Vec::new();
    for ev in &events {
        if let Ok(mut cal) = parse_calendar_event(ev) {
            if let Some(gid) = cal.group_ref.clone() {
                let r_url = relay_by_gid
                    .get(gid.as_str())
                    .copied()
                    .unwrap_or_default()
                    .to_string();
                cal.source = EventSource::Nip29Group {
                    relay_url: r_url,
                    group_id: gid,
                };
            }
            cache_event(cal.clone());
            out.push(UnifiedEvent::Calendar(cal));
        }
    }
    Ok(dedupe_events_by_coordinate(out))
}

/// Collect and fold E2EE NIP-52 calendar events (`31922`/`31923`/`31925`) from
/// locally decrypted Marmot MLS groups (`MARMOT_MESSAGES`) — strictly local,
/// zero network traffic, never published to public relays.
pub fn collect_marmot_group_events() -> (Vec<UnifiedEvent>, HashMap<String, Vec<CalendarRsvp>>) {
    use crate::stores::social::marmot_store;
    if dioxus_core::Runtime::try_current().is_none() {
        return (Vec::new(), HashMap::new());
    }
    let groups = marmot_store::MARMOT_GROUPS.read().clone();
    let mut out_events = Vec::new();
    let mut out_rsvps: HashMap<String, Vec<CalendarRsvp>> = HashMap::new();
    for group in groups {
        let msgs = marmot_store::get_group_messages_tracked(&group.mls_group_id_hex);
        if msgs.is_empty() {
            continue;
        }
        let raw: Vec<MlsRawAppEvent> = msgs
            .into_iter()
            .filter(|m| {
                matches!(
                    m.kind,
                    KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT | KIND_CALENDAR_RSVP | 5
                )
            })
            .map(|m| MlsRawAppEvent {
                event_id: m.event_id,
                sender_pubkey_hex: m.sender_pubkey_hex,
                kind: m.kind,
                created_at: m.created_at,
                content: m.content,
                tags: m.tags,
            })
            .collect();
        if raw.is_empty() {
            continue;
        }
        let folded = fold_mls_calendar_events(&group.mls_group_id_hex, &group.name, &raw);
        for item in folded {
            out_rsvps.insert(item.event.coordinate.clone(), item.rsvps);
            out_events.push(UnifiedEvent::Calendar(item.event));
        }
    }
    (out_events, out_rsvps)
}

/// Fetch and expand enabled external `.ics` calendar URL feeds via
/// `platform::http` (honoring native SOCKS5/Tor proxy + SSRF validation + 30-min TTL).
pub async fn fetch_external_ics_feeds(
    feeds: &[ExternalIcsFeedPref],
    window_start: i64,
    window_end: i64,
    force_refresh: bool,
) -> Vec<(String, Result<usize, String>)> {
    let now_secs = crate::platform::timestamp::now_secs();
    let mut statuses = Vec::new();
    for feed in feeds.iter().filter(|f| f.enabled && !f.url.trim().is_empty()) {
        if !force_refresh {
            let fresh = ICS_FEED_FETCHED_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&feed.id)
                .is_some_and(|&ts| now_secs.saturating_sub(ts) < ICS_FEED_TTL_SECS);
            if fresh {
                let count = EXTERNAL_ICS_EVENTS_REGISTRY
                    .resolve()
                    .peek_entry(feed.id.as_str())
                    .map(|v| v.len())
                    .unwrap_or(0);
                statuses.push((feed.id.clone(), Ok(count)));
                continue;
            }
        }
        let res = fetch_single_ics_feed(feed, window_start, window_end).await;
        match &res {
            Ok(events) => {
                cache_external_ics_events(&feed.id, events.clone());
                ICS_FEED_FETCHED_AT
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(feed.id.clone(), now_secs);
                statuses.push((feed.id.clone(), Ok(events.len())));
            }
            Err(e) => {
                statuses.push((feed.id.clone(), Err(e.clone())));
            }
        }
    }
    statuses
}

async fn fetch_single_ics_feed(
    feed: &ExternalIcsFeedPref,
    window_start: i64,
    window_end: i64,
) -> StdResult<Vec<CalendarEvent>, String> {
    let validated = crate::platform::http::validate_outbound_url(&feed.url, false)?;
    let client = crate::platform::http::redirect_following_http_client()?;
    let req_res = crate::platform::http::send_with_timeout(
        client.get(validated.as_str()),
        "External ICS feed",
    )
    .await;
    #[cfg(target_arch = "wasm32")]
    let resp = req_res.map_err(|e| {
        format!(
            "{e} (Note: browser CORS may block third-party .ics feeds; download and import .ics instead)"
        )
    })?;
    #[cfg(not(target_arch = "wasm32"))]
    let resp = req_res?;
    if !resp.status().is_success() {
        return Err(format!("ICS feed returned HTTP {}", resp.status()));
    }
    let body = crate::platform::http::read_response_text_bounded(resp, MAX_ICS_FEED_BYTES).await?;
    let parsed = crate::utils::ics::parse_ics(&body);
    let expanded = crate::utils::ics::expand_ics_feed_to_calendar_events(
        &feed.id,
        &feed.name,
        Some(&feed.color),
        &parsed,
        window_start,
        window_end,
    );
    Ok(expanded)
}

/// Fetch RSVPs for a specific event coordinate.
pub async fn fetch_event_rsvps(event_coordinate: &str) -> StdResult<Vec<CalendarRsvp>, String> {
    let filter = rsvps_filter(event_coordinate);
    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    let rsvps = dedupe_rsvps_by_pubkey(
        events
            .iter()
            .filter_map(|e| parse_calendar_rsvp(e).ok())
            .collect(),
    );
    cache_rsvps(event_coordinate, rsvps.clone());
    Ok(rsvps)
}

/// Fetch Kind-31924 calendar collections that reference `event_coordinate`.
pub async fn fetch_calendars_containing_event(
    event_coordinate: &str,
) -> StdResult<Vec<Calendar>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_CALENDAR))
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            event_coordinate.to_string(),
        )
        .limit(50);
    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    let mut by_coord: HashMap<String, Calendar> = HashMap::new();
    for ev in &events {
        if let Ok(cal) = parse_calendar(ev) {
            match by_coord.entry(cal.coordinate.clone()) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if cal.created_at > e.get().created_at {
                        e.insert(cal);
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(cal);
                }
            }
        }
    }
    let out: Vec<Calendar> = by_coord.into_values().collect();
    for cal in &out {
        cache_calendar(cal.clone());
    }
    Ok(out)
}

/// Fetch public Kind-31924 calendar collections for `/events` Calendars lens.
pub async fn fetch_public_calendars(
    limit: usize,
    source: &EventRelaySource,
) -> StdResult<Vec<Calendar>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_CALENDAR))
        .limit(limit);
    let events = fetch_with_event_source(filter, source, FetchProfile::Discovery).await?;
    let mut by_coord: HashMap<String, Calendar> = HashMap::new();
    for ev in &events {
        if let Ok(cal) = parse_calendar(ev)
            && !cal.event_refs.is_empty()
        {
            match by_coord.entry(cal.coordinate.clone()) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if cal.created_at > e.get().created_at {
                        e.insert(cal);
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(cal);
                }
            }
        }
    }
    let mut out: Vec<Calendar> = by_coord.into_values().collect();
    out.sort_by(|a, b| {
        b.event_refs
            .len()
            .cmp(&a.event_refs.len())
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    for cal in &out {
        cache_calendar(cal.clone());
    }
    Ok(out)
}

/// Batch-fetch Kind-31924 calendars by coordinate strings.
pub async fn fetch_calendars_by_coordinates(coords: &[String]) -> StdResult<Vec<Calendar>, String> {
    let mut filters = Vec::new();
    for coord in coords {
        let parts: Vec<&str> = coord.split(':').collect();
        if parts.len() < 3 {
            continue;
        }
        let Ok(pk) = PublicKey::from_hex(parts[1]) else {
            continue;
        };
        let d_tag = parts[2..].join(":");
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_CALENDAR))
                .author(pk)
                .identifier(d_tag)
                .limit(1),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch(filters, FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for ev in &events {
        if let Ok(cal) = parse_calendar(ev) {
            cache_calendar(cal.clone());
            out.push(cal);
        }
    }
    Ok(out)
}

/// Fetch a single Kind-31924 calendar collection by `naddr`.
pub async fn fetch_calendar_by_naddr(naddr: &str) -> StdResult<Option<Calendar>, String> {
    let target_coord = crate::utils::nips::nip19::parse_naddr(naddr)
        .ok()
        .map(|p| format!("{}:{}:{}", p.kind, p.pubkey, p.identifier));
    if let Some(found) = get_all_cached_calendars().into_iter().find(|c| {
        c.naddr == naddr
            || target_coord
                .as_deref()
                .is_some_and(|coord| c.coordinate == coord)
    }) {
        return Ok(Some(found));
    }
    let located = nostr_client::fetch_event_by_id(naddr, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(loc) = located
        && let Ok(cal) = parse_calendar(&loc.event)
    {
        cache_calendar(cal.clone());
        return Ok(Some(cal));
    }
    Ok(None)
}

/// A comment on a calendar event (legacy type kept for compatibility until
/// Phase 5 migrates `CalendarEventViewer` onto `CommentThreadSection`).
#[derive(Clone, Debug)]
pub struct CalendarEventComment {
    pub event_id: String,
    pub pubkey: String,
    pub content: String,
    pub created_at: u64,
    pub is_organizer_update: bool,
}

/// Fetch comments for a calendar event by coordinate (NIP-22 `A` tag).
pub async fn fetch_event_comments(
    coordinate: &str,
) -> StdResult<Vec<CalendarEventComment>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(1111))
        .custom_tag(
            SingleLetterTag::from_char('A').unwrap(),
            coordinate.to_string(),
        )
        .limit(100);
    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    let mut comments: Vec<CalendarEventComment> = events
        .iter()
        .map(|e| {
            let is_org = e.tags.iter().any(|t| {
                t.kind() == "t"
                    && t.content()
                        .is_some_and(|v| v.eq_ignore_ascii_case("organizer-update"))
            });
            CalendarEventComment {
                event_id: e.id.to_hex(),
                pubkey: e.pubkey.to_hex(),
                content: e.content.clone(),
                created_at: e.created_at.as_secs(),
                is_organizer_update: is_org,
            }
        })
        .collect();
    comments.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(comments)
}

/// Fetch Kind-1 notes and Kind-20 photos referencing an event (`#a` coordinate
/// or its primary hashtag) for the event detail "Photos & Notes" recap tab.
pub async fn fetch_event_recap_notes(
    coordinate: &str,
    primary_hashtag: Option<&str>,
    limit: usize,
) -> StdResult<Vec<NostrEvent>, String> {
    let mut filters = vec![
        Filter::new()
            .kinds([Kind::TextNote, Kind::Custom(20)])
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), coordinate)
            .limit(limit),
    ];
    if let Some(tag) = primary_hashtag
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty())
    {
        filters.push(
            Filter::new()
                .kinds([Kind::TextNote, Kind::Custom(20)])
                .hashtag(tag)
                .limit(limit),
        );
    }
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for filter in filters {
        if let Ok(evs) = nostr_client::fetch(filter, FetchProfile::Ui).await {
            for ev in evs {
                if seen.insert(ev.id) {
                    all.push(ev);
                }
            }
        }
    }
    all.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    all.truncate(limit);
    Ok(all)
}

/// Fetch upcoming calendar events linked to a venue (`#a` Kind-37515 place
/// coordinate) or located in its local `#g` geohash cell.
pub async fn fetch_events_for_place(
    place_coordinate: Option<&str>,
    geohash_cell: Option<&str>,
) -> StdResult<Vec<UnifiedEvent>, String> {
    let mut filters = Vec::new();
    if let Some(coord) = place_coordinate.filter(|s| !s.is_empty()) {
        filters.push(
            Filter::new()
                .kinds([
                    Kind::Custom(KIND_DATE_CALENDAR_EVENT),
                    Kind::Custom(KIND_TIME_CALENDAR_EVENT),
                ])
                .custom_tag(SingleLetterTag::from_char('a').unwrap(), coord)
                .limit(50),
        );
    }
    if let Some(cell) = geohash_cell.filter(|s| !s.is_empty()) {
        filters.push(
            Filter::new()
                .kinds([
                    Kind::Custom(KIND_DATE_CALENDAR_EVENT),
                    Kind::Custom(KIND_TIME_CALENDAR_EVENT),
                ])
                .custom_tag(SingleLetterTag::from_char('g').unwrap(), cell)
                .limit(50),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let mut raw = Vec::new();
    for filter in filters {
        if let Ok(evs) = nostr_client::fetch(filter, FetchProfile::Ui).await {
            raw.extend(evs);
        }
    }
    let now = crate::platform::timestamp::now_secs();
    let mut parsed = parse_and_cache_unified_events(&raw);
    parsed.retain(|e| !e.is_cancelled() && e.effective_end_timestamp() >= now);
    parsed.sort_by_key(|e| e.start_timestamp());
    Ok(parsed)
}

/// Maximum search result limit to prevent excessive relay load.
const MAX_SEARCH_LIMIT: usize = 500;
/// Maximum query length to prevent abuse.
const MAX_QUERY_LEN: usize = 256;

/// Search calendar events (`31922`/`31923`) using NIP-50 search relays +
/// multi-field local fallback.
pub async fn search_calendar_events(
    query: &str,
    limit: usize,
) -> StdResult<Vec<UnifiedEvent>, String> {
    search_events_with_kinds(
        query,
        limit,
        &[
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ],
    )
    .await
}

/// Search all events (calendar + meetings) using connected NIP-50 / Brainstorm
/// search relays (`services::search::search_relays`), merged with multi-field
/// local fallback across cached events.
pub async fn search_all_events(query: &str, limit: usize) -> StdResult<Vec<UnifiedEvent>, String> {
    search_events_with_kinds(
        query,
        limit,
        &[
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
            Kind::Custom(KIND_MEETING_SPACE),
            Kind::Custom(KIND_MEETING_ROOM),
        ],
    )
    .await
}

async fn search_events_with_kinds(
    query: &str,
    limit: usize,
    kinds: &[Kind],
) -> StdResult<Vec<UnifiedEvent>, String> {
    use crate::services::search::query_parser::{self, SearchRelayDialect};
    use crate::services::search::search_relays::get_connected_search_relays;

    let query: String = query.trim().chars().take(MAX_QUERY_LEN).collect();
    let limit = limit.min(MAX_SEARCH_LIMIT);
    if query.is_empty() {
        return Ok(Vec::new());
    }

    let mut results: Vec<UnifiedEvent> = Vec::new();
    let parsed = query_parser::parse_query(&query);

    if let Some(client) = nostr_client::get_client() {
        let search_urls = get_connected_search_relays(&client).await;
        if !search_urls.is_empty() {
            let filters = query_parser::build_search_filters_for_dialect(
                &parsed,
                limit,
                Some(kinds.to_vec()),
                &SearchRelayDialect::StandardNip50,
            );
            let targets: Vec<(RelayUrl, Vec<Filter>)> = search_urls
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .map(|url| (url, filters.clone()))
                .collect();
            if !targets.is_empty()
                && let Ok(events) = nostr_client::fetch_with_client(
                    &client,
                    FetchTarget::Targeted(targets),
                    FetchProfile::Search,
                )
                .await
            {
                results.extend(parse_and_cache_unified_events(&events));
            }
        }
    }

    // Merge multi-field local matches across cached events so searching by
    // city, venue, hashtag, or host always returns instant hits even if a
    // NIP-50 search relay is offline or misses newer events.
    let term_lower = query.to_lowercase();
    let kind_nums: HashSet<u16> = kinds.iter().map(|k| k.as_u16()).collect();
    for cached in get_all_events_combined() {
        let ev_kind = match &cached {
            UnifiedEvent::Calendar(c) => c.kind,
            UnifiedEvent::Live(LiveActivityEvent::Meeting(_)) => KIND_MEETING_ROOM,
            UnifiedEvent::Live(LiveActivityEvent::Space(_)) => KIND_MEETING_SPACE,
        };
        if kind_nums.contains(&ev_kind) && event_matches_search_term(&cached, &term_lower) {
            results.push(cached);
        }
    }

    results = dedupe_events_by_coordinate(results);
    sort_events_for_display(&mut results);
    results.truncate(limit);
    Ok(results)
}

/// Fetch user's RSVPs (`kind 31925`).
pub async fn fetch_my_rsvps(pubkey: &str) -> StdResult<Vec<CalendarRsvp>, String> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = my_rsvps_filter(pk);
    let events = nostr_client::fetch(filter, FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;
    let rsvps = dedupe_rsvps_by_coordinate(
        events
            .iter()
            .filter_map(|e| parse_calendar_rsvp(e).ok())
            .collect(),
    );
    for rsvp in &rsvps {
        cache_my_rsvp(rsvp.clone());
    }
    Ok(rsvps)
}

/// Fetch a single calendar event by its `kind:pubkey:d` coordinate string (cache-first).
pub async fn fetch_event_by_coordinate(coordinate: &str) -> StdResult<Option<CalendarEvent>, String> {
    if let Some(ev) = get_cached_event(coordinate) {
        return Ok(Some(ev));
    }
    let batch = fetch_events_by_coordinates_batch(&[coordinate.to_string()]).await?;
    Ok(batch.into_iter().find_map(|u| match u {
        UnifiedEvent::Calendar(c) if c.coordinate == coordinate => Some(c),
        _ => None,
    }))
}

/// Fetch specific calendar event by `naddr` (honors relay hints via
/// `nostr_client::fetch_event_by_id`).
pub async fn fetch_event_by_naddr(naddr: &str) -> StdResult<Option<CalendarEvent>, String> {
    if let Some(cached) = get_cached_event_by_naddr(naddr) {
        return Ok(Some(cached));
    }
    let located = nostr_client::fetch_event_by_id(naddr, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(loc) = located
        && let Ok(cal_event) = parse_calendar_event(&loc.event)
    {
        cache_event(cal_event.clone());
        return Ok(Some(cal_event));
    }
    Ok(None)
}

/// Fetch unified event (calendar or meeting) by `naddr` (honors relay hints +
/// outbox ladder via `nostr_client::fetch_event_by_id`).
pub async fn fetch_unified_event_by_naddr(naddr: &str) -> StdResult<Option<UnifiedEvent>, String> {
    if let Some(cached) = get_cached_event_by_naddr(naddr) {
        return Ok(Some(UnifiedEvent::Calendar(cached)));
    }
    if let Some(cached_live) = get_cached_live_event_by_naddr(naddr) {
        return Ok(Some(UnifiedEvent::Live(cached_live)));
    }
    let located = nostr_client::fetch_event_by_id(naddr, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(loc) = located {
        let ev = loc.event;
        match ev.kind.as_u16() {
            KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT => {
                if let Ok(cal_event) = parse_calendar_event(&ev) {
                    cache_event(cal_event.clone());
                    return Ok(Some(UnifiedEvent::Calendar(cal_event)));
                }
            }
            KIND_MEETING_SPACE => {
                if let Ok(space) = parse_meeting_space(&ev) {
                    let activity = LiveActivityEvent::Space(space);
                    cache_live_events(&[ev]);
                    return Ok(Some(UnifiedEvent::Live(activity)));
                }
            }
            KIND_MEETING_ROOM => {
                if let Ok(meeting) = parse_meeting_room_event(&ev) {
                    let activity = LiveActivityEvent::Meeting(meeting);
                    cache_live_events(&[ev]);
                    return Ok(Some(UnifiedEvent::Live(activity)));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Initialize calendar store.
pub async fn init_calendar_store() -> StdResult<(), String> {
    if *CALENDAR_INITIALIZED.read() {
        return Ok(());
    }
    *CALENDAR_INITIALIZED.write() = true;
    if let Err(e) = fetch_all_events(200).await {
        *CALENDAR_INITIALIZED.write() = false;
        return Err(e);
    }
    if let Some(pubkey) = crate::stores::auth_store::get_pubkey()
        && let Err(e) = fetch_my_rsvps(&pubkey).await
    {
        log::warn!("Failed to fetch user RSVPs: {}", e);
    }
    Ok(())
}

/// Fetch availability templates for a user (kind 31926).
pub async fn fetch_availability_templates(
    pubkey: &str,
) -> StdResult<Vec<AvailabilityTemplate>, String> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = availability_templates_filter(pk);
    let events = nostr_client::fetch(filter, FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;
    let mut by_coord: HashMap<String, AvailabilityTemplate> = HashMap::new();
    for ev in &events {
        if let Ok(template) = parse_availability_template(ev) {
            by_coord
                .entry(template.coordinate.clone())
                .and_modify(|existing| {
                    if template.created_at > existing.created_at {
                        *existing = template.clone();
                    }
                })
                .or_insert(template);
        }
    }
    let mut templates: Vec<AvailabilityTemplate> = by_coord.into_values().collect();
    templates.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    for template in &templates {
        cache_availability_template(template.clone());
    }
    Ok(templates)
}

/// Fetch a single Kind-31926 availability template by `naddr1...` (with relay hints).
pub async fn fetch_availability_template_by_naddr(
    naddr: &str,
) -> StdResult<Option<AvailabilityTemplate>, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    if parsed.kind != KIND_AVAILABILITY_TEMPLATE {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_AVAILABILITY_TEMPLATE, parsed.kind
        ));
    }
    let coord = format!(
        "{}:{}:{}",
        KIND_AVAILABILITY_TEMPLATE, parsed.pubkey, parsed.identifier
    );
    if let Some(cached) = get_cached_availability_template(&coord) {
        return Ok(Some(cached));
    }
    let ev = nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey,
        parsed.identifier,
        parsed.relay_hints,
    )
    .await?;
    let Some(event) = ev else {
        return Ok(None);
    };
    let template = parse_availability_template(&event)?;
    cache_availability_template(template.clone());
    Ok(Some(template))
}

/// Fetch availability blocks for a user (kind 31927).
pub async fn fetch_availability_blocks(pubkey: &str) -> StdResult<Vec<AvailabilityBlock>, String> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = availability_blocks_filter(pk);
    let events = nostr_client::fetch(filter, FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;
    let mut by_coord: HashMap<String, AvailabilityBlock> = HashMap::new();
    for ev in &events {
        if let Ok(block) = parse_availability_block(ev) {
            by_coord
                .entry(block.coordinate.clone())
                .and_modify(|existing| {
                    if block.created_at > existing.created_at {
                        *existing = block.clone();
                    }
                })
                .or_insert(block);
        }
    }
    let mut blocks: Vec<AvailabilityBlock> = by_coord.into_values().collect();
    blocks.sort_by_key(|b| b.start);
    for block in &blocks {
        cache_availability_block(block.clone());
    }
    Ok(blocks)
}

/// Collect a host's busy intervals `(start_ts, end_ts)` from their Kind `31927`
/// availability blocks AND their upcoming non-cancelled Kind `31923` hosted
/// events so the booking viewer accurately excludes blocked/occupied times.
pub async fn fetch_host_busy_intervals(pubkey: &str) -> Vec<(u64, u64)> {
    let Ok(pk) = PublicKey::from_hex(pubkey).or_else(|_| PublicKey::from_bech32(pubkey)) else {
        return Vec::new();
    };
    let hosted_filter = Filter::new()
        .author(pk)
        .kind(Kind::Custom(KIND_TIME_CALENDAR_EVENT))
        .limit(100);
    let (blocks_res, hosted_res) = futures::join!(
        fetch_availability_blocks(pubkey),
        nostr_client::fetch(hosted_filter, FetchProfile::Std),
    );
    let mut intervals: Vec<(u64, u64)> = Vec::new();
    if let Ok(blocks) = blocks_res {
        for b in blocks {
            if b.end > b.start {
                intervals.push((b.start, b.end));
            }
        }
    }
    if let Ok(events) = hosted_res {
        for ev in &events {
            if let Ok(cal) = parse_calendar_event(ev)
                && !cal.is_cancelled()
            {
                let start = cal.start_timestamp();
                let end = cal
                    .end_timestamp()
                    .filter(|&e| e > start)
                    .unwrap_or_else(|| start.saturating_add(3600));
                if start > 0 && end > start {
                    intervals.push((start, end));
                }
            }
        }
    }
    intervals.sort_by_key(|&(s, _)| s);
    intervals.dedup();
    intervals
}

/// Fetch all booking data (templates + blocks) for a user.
pub async fn fetch_booking_data(
    pubkey: &str,
) -> StdResult<(Vec<AvailabilityTemplate>, Vec<AvailabilityBlock>), String> {
    let (templates, blocks) = futures::join!(
        fetch_availability_templates(pubkey),
        fetch_availability_blocks(pubkey)
    );
    Ok((templates?, blocks?))
}

/// Fetch calendars for a user (kind 31924).
pub async fn fetch_calendars(pubkey: &str) -> StdResult<Vec<Calendar>, String> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = calendars_filter(pk);
    let events = nostr_client::fetch(filter, FetchProfile::Std)
        .await
        .map_err(|e| e.to_string())?;
    let mut by_coord: HashMap<String, Calendar> = HashMap::new();
    for ev in &events {
        if let Ok(cal) = parse_calendar(ev) {
            match by_coord.entry(cal.coordinate.clone()) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if cal.created_at > e.get().created_at {
                        e.insert(cal);
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(cal);
                }
            }
        }
    }
    let calendars: Vec<Calendar> = by_coord.into_values().collect();
    for calendar in &calendars {
        cache_calendar(calendar.clone());
    }
    Ok(calendars)
}

/// Fetch the signed-in user's NIP-51 Kind-10015 interest hashtags (`t` tags).
pub async fn fetch_user_interests() -> Vec<String> {
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return Vec::new();
    };
    let Ok(pk) = PublicKey::from_hex(&pubkey_hex) else {
        return Vec::new();
    };
    let filter = Filter::new().kind(Kind::Interests).author(pk).limit(1);
    let Ok(events) = nostr_client::fetch(filter, FetchProfile::Ui).await else {
        return Vec::new();
    };
    let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    for tag in latest.tags.iter() {
        if tag.kind() == "t"
            && let Some(val) = tag.content()
        {
            let norm = val.trim().trim_start_matches('#').to_ascii_lowercase();
            if !norm.is_empty() && seen.insert(norm.clone()) {
                tags.push(norm);
            }
        }
    }
    tags
}

/// Fetch room presence for a meeting space (kind 10312).
pub async fn fetch_room_presence(
    space_coordinate: &str,
    max_age_secs: u64,
) -> StdResult<Vec<RoomPresence>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_ROOM_PRESENCE))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), space_coordinate)
        .limit(100);
    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    let now = crate::platform::timestamp::now_secs();
    Ok(events
        .iter()
        .filter_map(|e| parse_room_presence(e).ok())
        .filter(|p| max_age_secs == 0 || now.saturating_sub(p.created_at) <= max_age_secs)
        .collect())
}

/// Fetch parent meeting space by coordinate (kind 30312).
pub async fn fetch_meeting_space_by_coordinate(
    coordinate: &str,
) -> StdResult<Option<crate::utils::nip53::MeetingSpace>, String> {
    let parts: Vec<&str> = coordinate.split(':').collect();
    if parts.len() < 3 {
        return Ok(None);
    }
    let pk = PublicKey::from_hex(parts[1]).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let d_tag = parts[2..].join(":");
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_MEETING_SPACE))
        .author(pk)
        .identifier(d_tag)
        .limit(1);
    let events = nostr_client::fetch(filter, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
        && let Ok(space) = parse_meeting_space(&ev)
    {
        return Ok(Some(space));
    }
    Ok(None)
}
