use super::*;

// ─── Phase 3: Curated Lists, Observer Rankings, Health & NIP-45 COUNT ────────

/// A curated staff/featured station list resolved from `kind 30078`.
#[derive(Clone, Debug, PartialEq)]
pub struct FeaturedStationList {
    pub coordinate: String,
    pub d_tag: String,
    pub name: String,
    pub description: Option<String>,
    pub stations: Vec<RadioStation>,
}

/// One entry in an observer `kind 31240` ranking snapshot.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationRankingEntry {
    #[serde(rename = "stationAddress")]
    pub station_address: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default, rename = "observedAt")]
    pub observed_at: Option<u64>,
}

/// Parsed observer `kind 31240` ranking snapshot.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationRankingSnapshot {
    pub metric: String,
    pub window: String,
    #[serde(default, rename = "generatedAt")]
    pub generated_at: u64,
    #[serde(default)]
    pub entries: Vec<StationRankingEntry>,
}

/// Resolved ranking chart combining snapshot entries with full station objects.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedStationChart {
    pub metric: String,
    pub window: String,
    pub title: String,
    pub stations: Vec<(RadioStation, StationRankingEntry)>,
}

/// Advisory observer health summary (`kind 31238`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationHealthSummary {
    #[serde(rename = "stationAddress")]
    pub station_address: String,
    pub status: String,
    #[serde(default)]
    pub score: f64,
    #[serde(default, rename = "checkedAt")]
    pub checked_at: u64,
    #[serde(default, rename = "latencyMs")]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub insecure: bool,
}

/// Advisory observer live track (`kind 31239`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StationObservedTrack {
    #[serde(rename = "stationAddress")]
    pub station_address: String,
    #[serde(default, rename = "observedAt")]
    pub observed_at: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub song: Option<String>,
}

impl StationObservedTrack {
    pub fn display_string(&self) -> Option<String> {
        match (
            self.artist.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(t)) => Some(format!("{a} - {t}")),
            (None, Some(t)) => Some(t.to_string()),
            (Some(a), None) => Some(a.to_string()),
            (None, None) => self
                .song
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

fn event_is_expired(event: &Event, now_secs: u64) -> bool {
    tag_value(event, "expiration")
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|exp| exp <= now_secs)
}

/// Parse an observer `kind 31240` ranking snapshot event (pure; testable).
pub fn parse_station_ranking_event(event: &Event, now_secs: u64) -> Option<StationRankingSnapshot> {
    if event.kind.as_u16() != KIND_STATION_RANKING || event_is_expired(event, now_secs) {
        return None;
    }
    let identifier = tag_value(event, "d")?;
    let snapshot: StationRankingSnapshot = serde_json::from_str(&event.content).ok()?;
    if format!("{}:{}", snapshot.metric, snapshot.window) != identifier {
        return None;
    }
    Some(snapshot)
}

/// Parse an observer `kind 31238` health summary event (pure; testable).
pub fn parse_station_health_event(event: &Event, now_secs: u64) -> Option<StationHealthSummary> {
    if event.kind.as_u16() != KIND_STATION_HEALTH || event_is_expired(event, now_secs) {
        return None;
    }
    let target = tag_value(event, "a")?;
    let identifier = tag_value(event, "d")?;
    if identifier != target {
        return None;
    }
    let summary: StationHealthSummary = serde_json::from_str(&event.content).ok()?;
    if summary.station_address != target {
        return None;
    }
    Some(summary)
}

/// Parse an observer `kind 31239` now-playing event (pure; testable).
pub fn parse_station_observed_track_event(
    event: &Event,
    now_secs: u64,
) -> Option<StationObservedTrack> {
    if event.kind.as_u16() != KIND_STATION_NOW_PLAYING || event_is_expired(event, now_secs) {
        return None;
    }
    let target = tag_value(event, "a")?;
    let identifier = tag_value(event, "d")?;
    if identifier != target {
        return None;
    }
    let track: StationObservedTrack = serde_json::from_str(&event.content).ok()?;
    if track.station_address != target {
        return None;
    }
    Some(track)
}

/// Parse a `31237:pubkey:d` or `30078:pubkey:d` coordinate string.
fn parse_address_parts(addr: &str, expected_kind: u16) -> Option<(String, String)> {
    let mut parts = addr.splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    if kind != expected_kind {
        return None;
    }
    let pk = parts.next()?.trim();
    let d = parts.next()?.trim();
    if pk.is_empty() || d.is_empty() {
        return None;
    }
    Some((pk.to_string(), d.to_string()))
}

/// Build one coalesced `kind 30078` filter for featured station list references
/// (avoiding multi-filter REQs that trip rate limits on `wss://relay.wavefunc.live`).
pub(super) fn featured_list_coordinate_filter(list_refs: &[(String, String)]) -> Option<Filter> {
    let mut authors: Vec<PublicKey> = Vec::new();
    let mut seen_authors: HashSet<PublicKey> = HashSet::new();
    let mut d_tags: Vec<String> = Vec::new();
    let mut seen_d_tags: HashSet<String> = HashSet::new();
    for (pk_hex, d_tag) in list_refs {
        if let Ok(pk) = PublicKey::from_hex(pk_hex) {
            if seen_authors.insert(pk) {
                authors.push(pk);
            }
            if seen_d_tags.insert(d_tag.clone()) {
                d_tags.push(d_tag.clone());
            }
        }
    }
    if authors.is_empty() || d_tags.is_empty() {
        return None;
    }
    Some(
        Filter::new()
            .kind(Kind::Custom(30078))
            .authors(authors)
            .identifiers(d_tags)
            .custom_tag(
                SingleLetterTag::from_char('l').unwrap(),
                crate::stores::audio::radio_favorites::FAVORITES_LIST_LABEL,
            )
            .limit(list_refs.len().saturating_mul(2).max(1)),
    )
}

/// Fetch curated featured collections (`kind 30078` `#l: wavefunc:featured:lists`
/// by [`RADIO_CURATOR_PUBKEY`]) and resolve their stations in 2 targeted trips.
pub async fn fetch_featured_station_lists() -> Result<Vec<FeaturedStationList>, String> {
    let curator = PublicKey::from_hex(RADIO_CURATOR_PUBKEY)
        .map_err(|e| format!("Invalid curator pubkey: {e}"))?;
    let index_filter = Filter::new()
        .kind(Kind::Custom(30078))
        .author(curator)
        .custom_tag(SingleLetterTag::from_char('l').unwrap(), FEATURED_LISTS_LABEL)
        .limit(10);
    let index_events =
        fetch_radio_events_targeted_only(vec![index_filter], FetchProfile::Ui).await?;
    let Some(newest_index) = index_events.into_iter().max_by_key(|e| e.created_at) else {
        return Ok(Vec::new());
    };

    let mut list_refs: Vec<(String, String)> = Vec::new();
    let mut list_order: Vec<String> = Vec::new();
    for tag in newest_index.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("a")
            && let Some(coord) = slice.get(1)
            && let Some((pk, d)) = parse_address_parts(coord, 30078)
        {
            list_order.push(coord.clone());
            list_refs.push((pk, d));
        }
    }
    let Some(list_filter) = featured_list_coordinate_filter(&list_refs) else {
        return Ok(Vec::new());
    };
    let list_events =
        fetch_radio_events_targeted_only(vec![list_filter], FetchProfile::Ui).await?;

    let mut newest_lists: HashMap<String, Event> = HashMap::new();
    for ev in list_events {
        if let Some(d) = ev.tags.identifier() {
            let coord = format!("30078:{}:{}", ev.pubkey.to_hex(), d);
            newest_lists
                .entry(coord)
                .and_modify(|existing| {
                    if ev.created_at > existing.created_at {
                        *existing = ev.clone();
                    }
                })
                .or_insert(ev);
        }
    }

    struct RawFeaturedList {
        coordinate: String,
        d_tag: String,
        name: String,
        description: Option<String>,
        station_addrs: Vec<String>,
    }

    let mut all_station_coords: Vec<(String, String)> = Vec::new();
    let mut seen_station_coords: HashSet<String> = HashSet::new();
    let mut parsed_lists_raw: Vec<RawFeaturedList> = Vec::new();
    for coord in list_order {
        let Some(ev) = newest_lists.get(&coord) else {
            continue;
        };
        let d_tag = ev.tags.identifier().unwrap_or_default().to_string();
        let content_json: Option<serde_json::Value> = serde_json::from_str(&ev.content).ok();
        let name = tag_value(ev, "name")
            .or_else(|| {
                content_json
                    .as_ref()
                    .and_then(|v| v.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| d_tag.clone());
        let description = tag_value(ev, "description").or_else(|| {
            content_json
                .as_ref()
                .and_then(|v| v.get("description"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
        let mut station_addrs = Vec::new();
        for tag in ev.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("a")
                && let Some(st_coord) = slice.get(1)
                && let Some((pk, d)) = parse_address_parts(st_coord, KIND_RADIO_STATION)
            {
                station_addrs.push(st_coord.clone());
                if seen_station_coords.insert(st_coord.clone()) {
                    all_station_coords.push((pk, d));
                }
            }
        }
        if !station_addrs.is_empty() {
            parsed_lists_raw.push(RawFeaturedList {
                coordinate: coord,
                d_tag,
                name,
                description,
                station_addrs,
            });
        }
    }

    let resolved_stations = if all_station_coords.is_empty() {
        Vec::new()
    } else {
        fetch_stations_by_coordinates(&all_station_coords, Duration::from_secs(8))
            .await
            .unwrap_or_default()
    };
    let station_map: HashMap<String, RadioStation> = resolved_stations
        .into_iter()
        .map(|s| (s.coordinate.clone(), s))
        .collect();

    let mut out = Vec::new();
    for raw in parsed_lists_raw {
        let stations: Vec<RadioStation> = raw
            .station_addrs
            .into_iter()
            .filter_map(|addr| station_map.get(&addr).cloned())
            .collect();
        if !stations.is_empty() {
            out.push(FeaturedStationList {
                coordinate: raw.coordinate,
                d_tag: raw.d_tag,
                name: raw.name,
                description: raw.description,
                stations,
            });
        }
    }
    Ok(out)
}

/// Fetch observer `kind 31240` ranking charts (`best-signal:latest`,
/// `most-listened:24h`, `most-liked:7d`, `has-now-playing:24h`) and batch-resolve
/// their referenced stations.
pub async fn fetch_station_ranking_charts() -> Result<Vec<ResolvedStationChart>, String> {
    let observer = PublicKey::from_hex(RADIO_OBSERVER_PUBKEY)
        .map_err(|e| format!("Invalid observer pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_STATION_RANKING))
        .author(observer)
        .limit(20);
    let events = fetch_radio_events_targeted_only(vec![filter], FetchProfile::Ui).await?;
    let now_secs = crate::platform::timestamp::now_secs();

    let mut newest_by_d: HashMap<String, (u64, StationRankingSnapshot)> = HashMap::new();
    for ev in &events {
        if let Some(snap) = parse_station_ranking_event(ev, now_secs) {
            if snap.entries.is_empty() {
                continue;
            }
            let key = format!("{}:{}", snap.metric, snap.window);
            let ts = ev.created_at.as_secs();
            newest_by_d
                .entry(key)
                .and_modify(|existing| {
                    if ts > existing.0 {
                        *existing = (ts, snap.clone());
                    }
                })
                .or_insert((ts, snap));
        }
    }

    let ordered_keys: &[(&str, &str)] = &[
        ("best-signal:latest", "Best Signal"),
        ("most-listened:24h", "Most Listened (24h)"),
        ("has-now-playing:24h", "Live Track Info"),
        ("most-liked:7d", "Most Liked (7d)"),
        ("most-zapped:7d", "Most Zapped (7d)"),
    ];
    let mut selected: Vec<(&str, StationRankingSnapshot)> = Vec::new();
    let mut coords: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for &(key, title) in ordered_keys {
        if let Some((_, snap)) = newest_by_d.remove(key) {
            for entry in &snap.entries {
                if let Some((pk, d)) =
                    parse_address_parts(&entry.station_address, KIND_RADIO_STATION)
                    && seen.insert(entry.station_address.clone())
                {
                    coords.push((pk, d));
                }
            }
            selected.push((title, snap));
        }
    }
    if coords.is_empty() {
        return Ok(Vec::new());
    }

    let resolved = fetch_stations_by_coordinates(&coords, Duration::from_secs(8))
        .await
        .unwrap_or_default();
    let by_coord: HashMap<String, RadioStation> = resolved
        .into_iter()
        .map(|s| (s.coordinate.clone(), s))
        .collect();

    let mut charts = Vec::new();
    for (title, snap) in selected {
        let stations: Vec<(RadioStation, StationRankingEntry)> = snap
            .entries
            .into_iter()
            .filter_map(|entry| {
                by_coord
                    .get(&entry.station_address)
                    .cloned()
                    .map(|station| (station, entry))
            })
            .collect();
        if !stations.is_empty() {
            charts.push(ResolvedStationChart {
                metric: snap.metric,
                window: snap.window,
                title: title.to_string(),
                stations,
            });
        }
    }
    Ok(charts)
}

/// Fetch advisory observer health (`kind 31238`) and now-playing (`kind 31239`)
/// events for a single station coordinate.
pub async fn fetch_station_observation(
    station_coordinate: &str,
) -> (Option<StationHealthSummary>, Option<StationObservedTrack>) {
    let Ok(observer) = PublicKey::from_hex(RADIO_OBSERVER_PUBKEY) else {
        return (None, None);
    };
    let filter = Filter::new()
        .kinds([
            Kind::Custom(KIND_STATION_HEALTH),
            Kind::Custom(KIND_STATION_NOW_PLAYING),
        ])
        .author(observer)
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            station_coordinate.to_string(),
        )
        .limit(4);
    let Ok(events) = fetch_radio_events_targeted_only(vec![filter], FetchProfile::Fast).await
    else {
        return (None, None);
    };
    let now_secs = crate::platform::timestamp::now_secs();
    let mut best_health: Option<(u64, StationHealthSummary)> = None;
    let mut best_track: Option<(u64, StationObservedTrack)> = None;
    for ev in &events {
        let ts = ev.created_at.as_secs();
        if let Some(h) = parse_station_health_event(ev, now_secs)
            && best_health.as_ref().is_none_or(|(prev, _)| ts > *prev)
        {
            best_health = Some((ts, h));
        }
        if let Some(t) = parse_station_observed_track_event(ev, now_secs)
            && best_track.as_ref().is_none_or(|(prev, _)| ts > *prev)
        {
            best_track = Some((ts, t));
        }
    }
    (best_health.map(|(_, h)| h), best_track.map(|(_, t)| t))
}

/// Fetch total radio station count via NIP-45 `COUNT` on the dedicated radio relay.
pub async fn fetch_radio_station_count() -> Result<usize, String> {
    let client =
        crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::relay::count_radio_stations(&client, Duration::from_secs(4)).await
}


