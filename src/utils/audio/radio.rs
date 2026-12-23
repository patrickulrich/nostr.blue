//! Radio Station Event Parsing Utilities (Kind 31237)
//!
//! Handles parsing and creation of internet radio station events:
//! - Kind 31237: Radio Station Definition (addressable)
//!
//! Radio stations contain stream URLs, metadata, and genre tags
//! for live internet radio playback.
use crate::stores::nostr_client::{
    fetch_radio_events, fetch_radio_events_targeted_only, fetch_radio_search_events, FetchProfile,
};
use crate::utils::event::{build_naddr, tag_value};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
/// Radio station definition event kind (addressable)
pub const KIND_RADIO_STATION: u16 = 31237;
/// Station observer health snapshot event kind (addressable, NIP-40 expiry)
pub const KIND_STATION_HEALTH: u16 = 31238;
/// Station observer live now-playing track event kind (addressable, NIP-40 expiry)
pub const KIND_STATION_NOW_PLAYING: u16 = 31239;
/// Station observer ranking chart snapshot event kind (addressable)
pub const KIND_STATION_RANKING: u16 = 31240;
/// Admin label for curated featured station list collections (`kind 30078`)
pub const FEATURED_LISTS_LABEL: &str = "wavefunc:featured:lists";
/// Curator pubkey publishing featured station collections on `wss://relay.wavefunc.live`
pub const RADIO_CURATOR_PUBKEY: &str =
    "210f31b6019f5ae13c995c8d83faa41a129f1296842e4c3313ab8a4abb09d1a2";
/// Observer pubkey publishing health (`31238`), now-playing (`31239`), and rankings (`31240`)
pub const RADIO_OBSERVER_PUBKEY: &str =
    "bb0707242a17a4be881919b3dcfea63f42aacedc3ff898a66be30af195ff32b2";
/// Stream format/codec for radio streams
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub enum StreamFormat {
    /// HTTP Live Streaming (.m3u8)
    Hls,
    /// MP3 audio stream
    Mp3,
    /// AAC/AAC+ audio stream
    Aac,
    /// Ogg Vorbis stream
    Ogg,
    /// Unknown or undetected format
    #[default]
    Unknown,
}
impl StreamFormat {
    /// Parse format from MIME type or short codec name
    pub fn from_mime(mime: &str) -> Self {
        let normalized = mime
            .split(';')
            .next()
            .unwrap_or(mime)
            .trim()
            .to_lowercase();
        match normalized.as_str() {
            "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
            | "hls"
            | "m3u8" => Self::Hls,
            "audio/mpeg" | "audio/mp3" | "mp3" => Self::Mp3,
            "audio/aac" | "audio/aacp" | "audio/x-aac" | "audio/mp4" | "aac" | "aacp"
            | "aac+" => Self::Aac,
            "audio/ogg" | "application/ogg" | "audio/vorbis" | "audio/opus" | "ogg"
            | "vorbis" | "opus" => Self::Ogg,
            _ => Self::Unknown,
        }
    }
    /// Detect format from URL extension
    pub fn from_url(url: &str) -> Self {
        // Inspect only the URL's path (after the last `/`), not query/fragment,
        // and match the file extension. A bare `.contains(".mp3")` would
        // misclassify URLs whose path contains a directory like `/mp3-archive/`.
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .to_lowercase();
        let last_segment = path.rsplit('/').next().unwrap_or("");
        if last_segment.ends_with(".m3u8") {
            Self::Hls
        } else if last_segment.ends_with(".mp3") {
            Self::Mp3
        } else if last_segment.ends_with(".aac") {
            Self::Aac
        } else if last_segment.ends_with(".ogg") || last_segment.ends_with(".oga") {
            Self::Ogg
        } else {
            Self::Unknown
        }
    }
    /// Check if this is an HLS stream (requires special handling)
    pub fn is_hls(&self) -> bool {
        matches!(self, Self::Hls)
    }
    /// Get display name for this format
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Hls => "HLS",
            Self::Mp3 => "MP3",
            Self::Aac => "AAC",
            Self::Ogg => "OGG",
            Self::Unknown => "Audio",
        }
    }
}
/// Normalize raw stream bitrate values into kbps.
///
/// Historical migrated station events store bitrates in bps (`128000`) while
/// newer submissions store kbps (`128`). Values `>= 1000` are treated as bps
/// and rounded to the nearest kbps.
pub fn normalize_bitrate_kbps(raw: u32) -> u32 {
    if raw >= 1000 {
        (raw + 500) / 1000
    } else {
        raw
    }
}
/// Stream quality metadata (wavefunc-compatible JSON format)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct StreamQuality {
    /// Bitrate in kbps (normalized on parse)
    #[serde(default)]
    pub bitrate: u32,
    /// Codec name (e.g., "mp3", "aac", "opus")
    #[serde(default)]
    pub codec: String,
    /// Sample rate in Hz (e.g., 44100, 48000)
    #[serde(default, rename = "sampleRate")]
    pub sample_rate: u32,
}
/// Stream definition in event content JSON (wavefunc format)
#[derive(Clone, Debug, Deserialize)]
struct ContentStream {
    url: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    quality: StreamQuality,
    #[serde(default)]
    primary: bool,
}
/// Event content JSON format (wavefunc format)
/// Holds description and fallback streams array.
#[derive(Clone, Debug, Deserialize, Default)]
struct StationContent {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    streams: Vec<ContentStream>,
    #[serde(default, rename = "streamingServerUrl")]
    #[allow(dead_code)]
    streaming_server_url: Option<String>,
}
/// Individual stream URL with format and quality info
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadioStream {
    /// Stream URL
    pub url: String,
    /// Detected or specified format
    pub format: StreamFormat,
    /// Quality metadata (wavefunc-compatible, bitrate normalized to kbps)
    pub quality: StreamQuality,
    /// Whether this is the primary/preferred stream
    pub is_primary: bool,
}
impl RadioStream {
    /// Normalize a URL by trimming whitespace and removing backticks
    fn normalize_url(url: &str) -> String {
        url.trim().trim_matches('`').to_string()
    }
    /// Create a new stream from URL, format, and quality
    pub fn new(
        url: String,
        format_str: Option<&str>,
        mut quality: StreamQuality,
        is_primary: bool,
    ) -> Self {
        let normalized_url = Self::normalize_url(&url);
        quality.bitrate = normalize_bitrate_kbps(quality.bitrate);
        let format = format_str
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(StreamFormat::from_mime)
            .filter(|f| *f != StreamFormat::Unknown)
            .or_else(|| {
                let codec = quality.codec.trim();
                (!codec.is_empty())
                    .then(|| StreamFormat::from_mime(codec))
                    .filter(|f| *f != StreamFormat::Unknown)
            })
            .unwrap_or_else(|| StreamFormat::from_url(&normalized_url));
        Self {
            url: normalized_url,
            format,
            quality,
            is_primary,
        }
    }
    /// Get bitrate (convenience accessor)
    pub fn bitrate(&self) -> Option<u32> {
        if self.quality.bitrate > 0 {
            Some(self.quality.bitrate)
        } else {
            None
        }
    }
    /// Create a stream with a specific bitrate (for testing)
    #[cfg(test)]
    pub fn with_bitrate(
        url: String,
        mime: Option<&str>,
        bitrate: Option<u32>,
        is_primary: bool,
    ) -> Self {
        let quality = StreamQuality {
            bitrate: bitrate.unwrap_or(0),
            codec: mime
                .map(|m| m.split('/').next_back().unwrap_or("unknown").to_string())
                .unwrap_or_default(),
            sample_rate: 0,
        };
        Self::new(url, mime, quality, is_primary)
    }
}
/// "Now Playing" metadata from stream
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct NowPlaying {
    /// Current song/track title
    pub title: Option<String>,
    /// Current artist name
    pub artist: Option<String>,
    /// Album artwork URL
    pub album_art: Option<String>,
}
impl NowPlaying {
    /// Check if any metadata is available
    pub fn has_data(&self) -> bool {
        self.title.is_some() || self.artist.is_some()
    }
    /// Get display string (Artist - Title or just Title)
    pub fn display_string(&self) -> Option<String> {
        match (&self.artist, &self.title) {
            (Some(artist), Some(title)) => Some(format!("{} - {}", artist, title)),
            (None, Some(title)) => Some(title.clone()),
            (Some(artist), None) => Some(artist.clone()),
            (None, None) => None,
        }
    }
}
/// Radio station parsed from a Kind 31237 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadioStation {
    /// Event ID (hex)
    pub event_id: String,
    /// Station owner pubkey (hex)
    pub pubkey: String,
    /// Unique identifier (d-tag)
    pub d_tag: String,
    /// Event coordinate: "31237:pubkey:d-tag"
    pub coordinate: String,
    /// NIP-19 naddr for this station
    pub naddr: Option<String>,
    /// Station name
    pub name: String,
    /// Station description/bio
    pub description: Option<String>,
    /// Station logo/thumbnail URL
    pub thumbnail: Option<String>,
    /// Station website URL
    pub website: Option<String>,
    /// Station location (city, country)
    pub location: Option<String>,
    /// ISO country code (e.g., "US", "DE")
    pub country_code: Option<String>,
    /// Genre tags
    pub genres: Vec<String>,
    /// Language codes (e.g., "en", "de")
    pub languages: Vec<String>,
    /// Available streams
    pub streams: Vec<RadioStream>,
    /// Created timestamp
    pub created_at: u64,
}
impl RadioStation {
    /// Parse a radio station from a Kind 31237 event.
    ///
    /// Strict WaveFunc SPEC.md shape: required tags `d` + `name`, and at
    /// least one stream (a `stream` tag or an entry in the content-JSON
    /// `streams` array) with a non-empty URL. Kind 31237 is not covered by
    /// any NIP and other apps squat it on general relays (e.g. a
    /// "disco-vault" Discogs-collection publisher whose `d`+`title` events
    /// must not render as stations), so strict shape validation is the only
    /// gate — WaveFunc routes station reads to its own curated relay, but
    /// we browse the whole pool. Aliases like `title`/`streaming`/`image`
    /// are deliberately NOT accepted (spec deviation, admitted squatters).
    pub fn from_event(event: &Event) -> Result<Self, String> {
        if event.kind.as_u16() != KIND_RADIO_STATION {
            return Err(format!(
                "Expected kind {}, got {}",
                KIND_RADIO_STATION,
                event.kind.as_u16(),
            ));
        }
        let pubkey = event.pubkey.to_hex();
        let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag (station ID)")?;
        let name =
            tag_value(event, "name").ok_or("Missing required 'name' tag (station name)")?;
        let coordinate = format!("{}:{}:{}", KIND_RADIO_STATION, pubkey, d_tag);
        let naddr = build_station_naddr(&pubkey, &d_tag);
        let parsed_content: Option<StationContent> = if event.content.trim().is_empty() {
            None
        } else {
            serde_json::from_str::<StationContent>(&event.content).ok()
        };
        let mut streams: Vec<RadioStream> = event
            .tags
            .iter()
            .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("stream"))
            .filter_map(|t| {
                let slice = t.as_slice();
                let url = slice.get(1)?.to_string();
                let format_str = slice.get(2).map(|s| s.as_str());
                let is_primary = slice.iter().any(|s| s == "primary");
                let quality = slice
                    .get(3)
                    .and_then(|quality_str| serde_json::from_str::<StreamQuality>(quality_str).ok())
                    .unwrap_or_default();
                Some(RadioStream::new(url, format_str, quality, is_primary))
            })
            .collect();
        if streams.is_empty()
            && let Some(content) = parsed_content.as_ref()
            && !content.streams.is_empty()
        {
            streams = content
                .streams
                .iter()
                .map(|s| {
                    RadioStream::new(
                        s.url.clone(),
                        Some(s.format.as_str()),
                        s.quality.clone(),
                        s.primary,
                    )
                })
                .collect();
            log::debug!(
                "Parsed {} streams from event content for station {}",
                streams.len(),
                name
            );
        }
        // SPEC.md: the streams array requires "at least one". A kind-31237
        // event with no playable stream is not a station (Discogs entries,
        // test events) — reject instead of rendering a dead card.
        if !streams.iter().any(|s| !s.url.trim().is_empty()) {
            return Err(format!("Station '{name}' has no stream in tags or content"));
        }
        let genres = parse_genre_tags(&event.tags);
        let languages = parse_language_tags(&event.tags);
        let description = tag_value(event, "description")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                parsed_content
                    .as_ref()
                    .and_then(|c| c.description.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let country_code = tag_value(event, "country")
            .or_else(|| tag_value(event, "countryCode"))
            .or_else(|| parse_iso3166_country_tag(&event.tags))
            .map(|s| s.trim().to_uppercase())
            .filter(|s| !s.is_empty());
        Ok(RadioStation {
            event_id: event.id.to_hex(),
            pubkey,
            d_tag,
            coordinate,
            naddr,
            name,
            description,
            thumbnail: tag_value(event, "thumbnail"),
            website: tag_value(event, "website"),
            location: tag_value(event, "location"),
            country_code,
            genres,
            languages,
            streams,
            created_at: event.created_at.as_secs(),
        })
    }
    /// Get display location (location or country code)
    pub fn display_location(&self) -> Option<&str> {
        self.location.as_deref().or(self.country_code.as_deref())
    }
}
/// Genres whose `#c` relay filter came back empty this session. Later pages
/// for those genres skip the (10s-timeout) `#c` fetch entirely and go
/// straight to the unfiltered fallback — otherwise every page on a relay
/// that indexes `t` but not `c` pays double fetches.
fn genre_fallback_set() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn genre_fallback_active(genre: &str) -> bool {
    genre_fallback_set()
        .lock()
        .map(|set| set.contains(genre))
        .unwrap_or(false)
}

fn mark_genre_fallback(genre: &str) {
    if let Ok(mut set) = genre_fallback_set().lock() {
        set.insert(genre.to_string());
    }
}

/// Maximum unfiltered windows the genre fallback will walk per page to
/// accumulate matching stations (sparse genres on relays without `#c`
/// indexing would otherwise dead-end pagination early).
const GENRE_FALLBACK_MAX_WINDOWS: usize = 4;

/// Whether the genre-fallback walk should fetch another window after this
/// one. A window shorter than `limit` means the feed is exhausted. Pure so
/// the pagination policy is unit-testable.
fn fallback_walk_continues(matched: usize, limit: usize, window_len: usize) -> bool {
    window_len >= limit && matched < limit
}

/// Genre pages when the relay-side `#c` filter yields nothing: walk
/// unfiltered windows (cursor = oldest event of the previous window − 1)
/// until a full matching page accumulates, the feed ends, or the window
/// budget is exhausted.
async fn fetch_genre_via_fallback(
    genre: &str,
    limit: usize,
    until: Option<Timestamp>,
) -> Result<Vec<RadioStation>, String> {
    let mut matched: Vec<RadioStation> = Vec::new();
    let mut cursor = until;
    for _ in 0..GENRE_FALLBACK_MAX_WINDOWS {
        let mut filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .limit(limit);
        if let Some(ts) = cursor {
            filter = filter.until(ts);
        }
        let events = fetch_radio_events(filter, Duration::from_secs(10)).await?;
        let window_len = events.len();
        let stations = parse_station_events(&events);
        let oldest = stations.iter().map(|s| s.created_at).min();
        matched.extend(
            stations
                .into_iter()
                .filter(|s| s.genres.iter().any(|g| g == genre)),
        );
        if !fallback_walk_continues(matched.len(), limit, window_len) {
            break;
        }
        match oldest {
            // Advance strictly past the window's oldest event; a missing
            // oldest (window of unparseable events) can't move the cursor,
            // so stop rather than refetch the same window.
            Some(ts) => cursor = Some(Timestamp::from_secs(ts.saturating_sub(1))),
            None => break,
        }
    }
    // Untrusted relays may return out-of-range events, making window
    // overlap possible — dedupe defensively.
    matched.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    matched.dedup_by(|a, b| a.coordinate == b.coordinate);
    Ok(matched)
}

/// Fetch radio stations with optional genre filter
///
/// Genres are matched via a relay-side `#c` filter (WaveFunc's `c`-tag
/// convention) with a client-side verification pass (relays are untrusted).
/// If a `#c` page comes back empty — e.g. a relay that indexes `t` but not
/// `c` — the genre is remembered for the session and later pages go
/// straight to [`fetch_genre_via_fallback`] (unfiltered windows +
/// client-side genre filtering), so genre pages never dead-end.
///
/// Pass `until = Some(ts)` to page backwards in time (events older than `ts`).
pub async fn fetch_radio_stations(
    genre: Option<&str>,
    limit: usize,
    until: Option<Timestamp>,
) -> Result<Vec<RadioStation>, String> {
    let genre_lower = genre
        .map(|g| g.trim().to_lowercase())
        .filter(|g| !g.is_empty());
    let base_filter = |genre_filter: Option<&str>| {
        let mut filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .limit(limit);
        if let Some(g) = genre_filter {
            // WaveFunc publishes genres as `c` tags (["c", genre, "genre"]);
            // relays index the single-letter tag, so filter on #c.
            filter = filter.custom_tag(SingleLetterTag::from_char('c').unwrap(), g.to_string());
        }
        if let Some(ts) = until {
            filter = filter.until(ts);
        }
        filter
    };

    if let Some(g) = genre_lower.as_deref() {
        let verified: Vec<RadioStation> = if genre_fallback_active(g) {
            Vec::new()
        } else {
            let events =
                fetch_radio_events(base_filter(Some(g)), Duration::from_secs(10)).await?;
            parse_station_events(&events)
                .into_iter()
                .filter(|s| s.genres.iter().any(|genre| genre == g))
                .collect()
        };
        if !verified.is_empty() {
            return Ok(verified);
        }
        // Empty `#c` page: remember for the session, then fall back to
        // unfiltered windows + client-side filter (picks up legacy `t`-tag
        // genres and relays that don't index `c`).
        log::info!("Genre '#c:{g}' page empty; falling back to unfiltered walk");
        mark_genre_fallback(g);
        return fetch_genre_via_fallback(g, limit, until).await;
    }

    let mut cursor = until;
    let mut best_stations = Vec::new();
    for _window in 0..3 {
        let mut filter = base_filter(None);
        if let Some(ts) = cursor {
            filter = filter.until(ts);
        }
        let events = fetch_radio_events(filter, Duration::from_secs(10)).await?;
        if events.is_empty() {
            break;
        }
        let parsed = parse_station_events(&events);
        if !parsed.is_empty() {
            best_stations = parsed;
            break;
        }
        // Every event in this window was a non-station kind-31237 squatter
        // (e.g., general relays while the dedicated radio relay was down):
        // step strictly past the oldest timestamp and try an older window.
        match events.iter().map(|e| e.created_at.as_secs()).min() {
            Some(ts) if ts > 0 => cursor = Some(Timestamp::from_secs(ts - 1)),
            _ => break,
        }
    }
    if best_stations.is_empty() && until.is_none()
        && let Some(cached) = fetch_radio_stations_from_db(None, limit).await
    {
        return Ok(cached);
    }
    Ok(best_stations)
}
/// Classify a `RadioStation::from_event` rejection into a stable shape
/// key for [`note_rejection`]. Pure; testable without a relay.
fn rejection_class(err: &str) -> &'static str {
    if err.contains("'d' tag") {
        "missing-d-tag"
    } else if err.contains("'name' tag") {
        "missing-name-tag"
    } else if err.contains("no stream") {
        "no-playable-stream"
    } else {
        "other"
    }
}

/// Per-session rejection counters by shape class. Kind 31237 has no NIP
/// and other apps squat it on general relays (a Discogs-collection
/// publisher; alternate `title`/`streaming` tag conventions), so parse
/// misses are expected noise — but a live publisher class disappearing
/// from /radio must be visible, not silent. The per-event debug log above
/// is easy to miss; this surfaces each shape class at info level once per
/// session (and again at every 250th occurrence) so the log answers
/// "which convention is being rejected, and how often" without per-event
/// spam.
fn note_rejection(err: &str) {
    let class = rejection_class(err);
    let mut counts = rejection_counts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let count = counts.entry(class).or_insert(0);
    *count += 1;
    if *count == 1 || (*count).is_multiple_of(250) {
        log::info!(
            "[radio] {count} kind-31237 events rejected with shape '{class}' this session (non-station squatters or alternate tag conventions)"
        );
    }
}

fn rejection_counts() -> &'static Mutex<HashMap<&'static str, u32>> {
    static COUNTS: OnceLock<Mutex<HashMap<&'static str, u32>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Parse a list of station events, skipping malformed ones.
///
/// Debug-level: kind 31237 is unstandardized and other apps squat it on
/// general relays (notably a "disco-vault" Discogs publisher whose events
/// the strict spec-shape parse rejects), so parse misses are expected
/// noise when browsing the wide pool — not errors worth a warn. Aggregate
/// shape counts surface at info via [`note_rejection`].
fn parse_station_events(events: &[Event]) -> Vec<RadioStation> {
    events
        .iter()
        .filter_map(|e| match RadioStation::from_event(e) {
            Ok(station) => Some(station),
            Err(err) => {
                log::debug!("Skipping non-station event {}: {}", e.id.to_hex(), err);
                note_rejection(&err);
                None
            }
        })
        .collect()
}
/// Newest stations from the local SDK database — the instant-paint source
/// for /radio's list pages.
///
/// The SDK auto-persists every event the pool receives, so stations from
/// previous fetches (and previous sessions — SQLite/IndexedDB persists)
/// are already here. nostr-sqlite orders queries `created_at DESC` with
/// `LIMIT`, so this is the true newest page, not an arbitrary subset.
/// Kind-31237 squatter events (disco-vault) in the DB are rejected by the
/// strict parser. `None` means "no client / query failed / nothing stored"
/// — callers fall through to the network path.
pub async fn fetch_radio_stations_from_db(
    genre: Option<&str>,
    limit: usize,
) -> Option<Vec<RadioStation>> {
    let client = crate::stores::nostr_client::get_client()?;
    let genre_lower = genre
        .map(|g| g.trim().to_lowercase())
        .filter(|g| !g.is_empty());
    if let Some(g) = genre_lower.as_deref() {
        let mut by_coord: HashMap<String, RadioStation> = HashMap::new();
        for tag_char in ['c', 't'] {
            let filter = Filter::new()
                .kind(Kind::Custom(KIND_RADIO_STATION))
                .custom_tag(SingleLetterTag::from_char(tag_char).unwrap(), g.to_string())
                .limit(limit);
            if let Ok(events) = client.database().query(filter).await {
                let raw: Vec<Event> = events.into_iter().collect();
                for station in parse_station_events(&raw)
                    .into_iter()
                    .filter(|s| s.genres.iter().any(|sg| sg == g))
                {
                    by_coord
                        .entry(station.coordinate.clone())
                        .and_modify(|existing| {
                            if station.created_at > existing.created_at {
                                *existing = station.clone();
                            }
                        })
                        .or_insert(station);
                }
            }
        }
        let mut stations: Vec<RadioStation> = by_coord.into_values().collect();
        stations.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        stations.truncate(limit);
        return (!stations.is_empty()).then_some(stations);
    }

    // Kind-31237 squatter events from general relays can outnumber `limit` at
    // the top of the local DB; walk a few wider windows so cached valid radio
    // stations (such as stations loaded on Featured or genre tabs) are never
    // shadowed by squatters.
    let window_size = limit.saturating_mul(4).max(100);
    let mut cursor: Option<Timestamp> = None;
    let mut by_coord: HashMap<String, RadioStation> = HashMap::new();
    for _ in 0..4 {
        let mut filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .limit(window_size);
        if let Some(ts) = cursor {
            filter = filter.until(ts);
        }
        let events: Vec<Event> = client
            .database()
            .query(filter)
            .await
            .ok()?
            .into_iter()
            .collect();
        if events.is_empty() {
            break;
        }
        for station in parse_station_events(&events) {
            by_coord
                .entry(station.coordinate.clone())
                .and_modify(|existing| {
                    if station.created_at > existing.created_at {
                        *existing = station.clone();
                    }
                })
                .or_insert(station);
        }
        if by_coord.len() >= limit || events.len() < window_size {
            break;
        }
        match events.iter().map(|e| e.created_at.as_secs()).min() {
            Some(ts) if ts > 0 => cursor = Some(Timestamp::from_secs(ts - 1)),
            _ => break,
        }
    }
    let mut stations: Vec<RadioStation> = by_coord.into_values().collect();
    stations.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    stations.truncate(limit);
    (!stations.is_empty()).then_some(stations)
}
/// Build one coalesced `Filter` per chunk of `(pubkey, d_tag)` coordinates for
/// [`fetch_stations_by_coordinates`].
///
/// Coalescing avoids multi-filter `REQ` arrays (`["REQ", id, f1, ..., f20]`),
/// which `wss://relay.wavefunc.live` immediately rejects with
/// `CLOSED "rate-limited"`, poisoning subsequent queries on that connection.
/// Callers must filter returned stations against the requested `(pubkey, d_tag)`
/// set to exclude cross-product matches across multiple authors.
fn station_coordinate_filters(
    coords: &[(String, String)],
    chunk_size: usize,
) -> Result<Vec<Filter>, String> {
    let chunk_size = chunk_size.max(1);
    let mut filters = Vec::new();
    for chunk in coords.chunks(chunk_size) {
        let mut authors: Vec<PublicKey> = Vec::new();
        let mut seen_authors: HashSet<PublicKey> = HashSet::new();
        let mut d_tags: Vec<String> = Vec::new();
        let mut seen_d_tags: HashSet<String> = HashSet::new();
        for (pubkey, d_tag) in chunk {
            let pk =
                PublicKey::parse(pubkey).map_err(|e| format!("Invalid pubkey {pubkey}: {e}"))?;
            if seen_authors.insert(pk) {
                authors.push(pk);
            }
            if seen_d_tags.insert(d_tag.clone()) {
                d_tags.push(d_tag.clone());
            }
        }
        filters.push(
            Filter::new()
                .kind(Kind::Custom(KIND_RADIO_STATION))
                .authors(authors)
                .identifiers(d_tags)
                .limit(chunk.len().saturating_mul(2).max(1)),
        );
    }
    Ok(filters)
}

/// Normalize `(pubkey, d_tag)` coordinate pairs to `(canonical_hex, d_tag)` for
/// exact client-side verification of coalesced `(authors, #d)` responses.
fn requested_coordinate_set(coords: &[(String, String)]) -> Result<HashSet<(String, String)>, String> {
    let mut set = HashSet::with_capacity(coords.len());
    for (pubkey, d_tag) in coords {
        let pk = PublicKey::parse(pubkey).map_err(|e| format!("Invalid pubkey {pubkey}: {e}"))?;
        set.insert((pk.to_hex(), d_tag.clone()));
    }
    Ok(set)
}

/// Resolve several stations by `(pubkey, d-tag)` coordinate using one coalesced
/// single-filter `REQ` per chunk of up to 50 coordinates.
///
/// Newest version per coordinate wins (addressable semantics). Cross-product
/// `(authorA, dTagB)` matches from the coalesced filter are dropped client-side.
/// Unknown coordinates are simply absent from the result.
pub async fn fetch_stations_by_coordinates(
    coords: &[(String, String)],
    timeout: Duration,
) -> Result<Vec<RadioStation>, String> {
    let requested = requested_coordinate_set(coords)?;
    let mut newest_by_coord: std::collections::HashMap<String, RadioStation> =
        std::collections::HashMap::new();
    for filter in station_coordinate_filters(coords, 50)? {
        let events = fetch_radio_events(filter, timeout)
            .await
            .map_err(|e| {
                log::warn!("Batch station coordinate fetch failed: {e}");
                e
            })?;
        for station in parse_station_events(&events) {
            if !requested.contains(&(station.pubkey.to_lowercase(), station.d_tag.clone())) {
                continue;
            }
            match newest_by_coord.get(&station.coordinate) {
                Some(existing) if existing.created_at >= station.created_at => {}
                _ => {
                    newest_by_coord.insert(station.coordinate.clone(), station);
                }
            }
        }
    }
    Ok(newest_by_coord.into_values().collect())
}
/// Fetch a single station by naddr (preserving NIP-19 relay hints).
///
/// Uses the multi-phase coordinate resolver: instant DB lookup → dedicated
/// radio relay (`wss://relay.wavefunc.live`) → connected READ pool → `naddr`
/// relay hints → author NIP-65 write relays → gossip fallback.
pub async fn fetch_station_by_naddr(naddr: &str) -> Result<RadioStation, String> {
    let (pubkey, d_tag, relay_hints) = parse_station_naddr_with_hints(naddr)?;

    let event = crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
        KIND_RADIO_STATION,
        pubkey,
        d_tag,
        relay_hints,
    )
    .await
    .map_err(|e| format!("Failed to fetch station: {}", e))?
    .ok_or_else(|| "Station not found".to_string())?;

    RadioStation::from_event(&event)
}

/// Tokenized client-side station search matcher (pure; testable without relays).
///
/// Every whitespace-separated query token must match (case-insensitive substring)
/// across the station's name, description, genres, location, country code, or
/// languages.
pub fn matches_station_search(station: &RadioStation, query: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let name = station.name.to_lowercase();
    let desc = station
        .description
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    let location = station
        .location
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    let country = station
        .country_code
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    tokens.iter().all(|tok| {
        name.contains(tok)
            || desc.contains(tok)
            || location.contains(tok)
            || country.contains(tok)
            || station.genres.iter().any(|g| g.to_lowercase().contains(tok))
            || station
                .languages
                .iter()
                .any(|l| l.to_lowercase().contains(tok))
    })
}

/// Rank matched search stations: exact/prefix name matches first, then name
/// substring matches, then newest `created_at`.
fn sort_search_results(stations: &mut [RadioStation], query: &str) {
    let query_lower = query.trim().to_lowercase();
    stations.sort_by(|a, b| {
        let a_name = a.name.to_lowercase();
        let b_name = b.name.to_lowercase();
        let rank = |name: &str| -> u8 {
            if name == query_lower {
                0
            } else if name.starts_with(&query_lower) {
                1
            } else if name.contains(&query_lower) {
                2
            } else {
                3
            }
        };
        rank(&a_name)
            .cmp(&rank(&b_name))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
}

/// Deduplicate stations by coordinate, keeping the newest event per coordinate.
fn dedup_stations_newest(stations: Vec<RadioStation>) -> Vec<RadioStation> {
    let mut newest: HashMap<String, RadioStation> = HashMap::new();
    for station in stations {
        newest
            .entry(station.coordinate.clone())
            .and_modify(|existing| {
                if station.created_at > existing.created_at {
                    *existing = station.clone();
                }
            })
            .or_insert(station);
    }
    newest.into_values().collect()
}

/// Sanitize a query for NIP-50 search on the dedicated radio relay (`2..=80`
/// chars). Returns `None` when the trimmed query is shorter than 2 chars
/// (caller must filter locally instead of sending a 1-char NIP-50 REQ).
pub(crate) fn sanitize_nip50_radio_query(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.chars().count() < 2 {
        return None;
    }
    let clamped: String = trimmed.chars().take(80).collect();
    Some(clamped)
}

/// Search radio stations using NIP-50 full-text search on the dedicated radio
/// relay, with local DB + unfiltered fallback.
///
/// - Queries shorter than 2 characters never send a NIP-50 REQ (avoiding
///   strict relay rejections) and filter local DB stations instead.
/// - Queries `>= 2` characters target ONLY the dedicated radio relay (never
///   broadcasting `search` to non-NIP-50 `READ` relays) with `limit(100)`.
/// - Falls back to local DB + unfiltered browse scan on BOTH network error
///   AND empty network results (since `nostr-sdk` swallows per-relay `CLOSED`
///   into `Ok(empty)`).
pub async fn search_radio_stations(
    query: &str,
    limit: usize,
    _until: Option<Timestamp>,
) -> Result<Vec<RadioStation>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    log::debug!("Searching radio stations for: {}", trimmed);

    // Try NIP-50 only when the query satisfies the relay's 2..=80 char rule.
    if let Some(nip50_query) = sanitize_nip50_radio_query(trimmed) {
        let filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .search(nip50_query);
        match fetch_radio_search_events(filter).await {
            Ok(events) if !events.is_empty() => {
                log::debug!("NIP-50 search returned {} raw station events", events.len());
                let parsed = parse_station_events(&events);
                let mut verified: Vec<RadioStation> = dedup_stations_newest(
                    parsed
                        .into_iter()
                        .filter(|s| matches_station_search(s, trimmed))
                        .collect(),
                );
                if !verified.is_empty() {
                    sort_search_results(&mut verified, trimmed);
                    verified.truncate(limit.max(100));
                    return Ok(verified);
                }
            }
            Ok(_) => {
                log::debug!("NIP-50 search returned 0 events for '{}'; trying fallback", trimmed);
            }
            Err(e) => {
                log::warn!("NIP-50 search failed for '{}': {}; trying fallback", trimmed, e);
            }
        }
    }

    // Fallback: scan local DB first, and if still sparse scan a fresh 200-station page.
    let mut combined: Vec<RadioStation> = Vec::new();
    if let Some(db_stations) = fetch_radio_stations_from_db(None, 500).await {
        combined.extend(
            db_stations
                .into_iter()
                .filter(|s| matches_station_search(s, trimmed)),
        );
    }
    if combined.is_empty() {
        let fallback_filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .limit(200);
        if let Ok(events) = fetch_radio_events(fallback_filter, Duration::from_secs(10)).await {
            combined.extend(
                parse_station_events(&events)
                    .into_iter()
                    .filter(|s| matches_station_search(s, trimmed)),
            );
        }
    }
    let mut deduped = dedup_stations_newest(combined);
    sort_search_results(&mut deduped, trimmed);
    deduped.truncate(limit);
    Ok(deduped)
}
/// Extract genres from station tags.
///
/// WaveFunc shape: `["c", <genre>, "genre"]` — the third element marks the
/// taxonomy, so bare `c` tags carrying other classifications are ignored.
/// Legacy `t` hashtag tags are still accepted. Genres are trimmed,
/// lowercased, and deduplicated (order-preserving).
fn parse_genre_tags(tags: &Tags) -> Vec<String> {
    let mut genres: Vec<String> = Vec::new();
    for tag in tags.iter() {
        let slice = tag.as_slice();
        let is_genre_tag = matches!(
            (slice.first().map(|s| s.as_str()), slice.get(2).map(|s| s.as_str())),
            (Some("c"), Some("genre")) | (Some("t"), _)
        );
        if is_genre_tag
            && let Some(genre) = slice.get(1) {
                let genre = genre.trim().to_lowercase();
                if !genre.is_empty() && !genres.contains(&genre) {
                    genres.push(genre);
                }
            }
    }
    genres
}
/// Extract language tags from `l` and legacy `language` tags (order-preserving,
/// trimmed, lowercased, deduped).
fn parse_language_tags(tags: &Tags) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    for tag in tags.iter() {
        let slice = tag.as_slice();
        let is_lang_tag = matches!(
            slice.first().map(String::as_str),
            Some("l") | Some("language")
        );
        if is_lang_tag
            && let Some(lang) = slice.get(1)
        {
            let lang = lang.trim().to_lowercase();
            if !lang.is_empty() && !languages.contains(&lang) {
                languages.push(lang);
            }
        }
    }
    languages
}

/// Extract an ISO 3166-1 country code from `["c", CC, "ISO 3166-1"]` tags.
fn parse_iso3166_country_tag(tags: &Tags) -> Option<String> {
    for tag in tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("c")
            && slice
                .get(2)
                .is_some_and(|m| m.eq_ignore_ascii_case("ISO 3166-1"))
            && let Some(code) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
        {
            return Some(code.to_string());
        }
    }
    None
}

/// Build a NIP-19 naddr for a radio station, embedding `wss://relay.wavefunc.live`
/// as a relay hint so shared links resolve reliably across Nostr clients.
pub fn build_station_naddr(pubkey: &str, d_tag: &str) -> Option<String> {
    let pk = PublicKey::from_hex(pubkey).ok()?;
    let coord = Coordinate::new(Kind::Custom(KIND_RADIO_STATION), pk).identifier(d_tag);
    if let Ok(radio_relay) = RelayUrl::parse(crate::stores::relay::specialty_urls::RADIO)
        && let Ok(encoded) = Nip19Coordinate::new(coord, [radio_relay]).to_bech32()
    {
        return Some(encoded);
    }
    build_naddr(KIND_RADIO_STATION, pubkey, d_tag)
}

/// Best shareable naddr for a parsed station: the stored naddr when
/// present, otherwise rebuilt from the station's `31237:pubkey:d`
/// coordinate (d-tags may contain colons, hence `splitn(3, ..)`). Only
/// falls back to the raw input when even the rebuild fails — a raw
/// coordinate makes downstream `parse_station_naddr` fail and produces a
/// dead share link.
pub fn station_share_naddr(station: &RadioStation, raw_fallback: &str) -> String {
    station
        .naddr
        .clone()
        .or_else(|| {
            let mut parts = station.coordinate.splitn(3, ':');
            let _kind = parts.next()?;
            let pubkey = parts.next()?;
            let d_tag = parts.next()?;
            build_station_naddr(pubkey, d_tag)
        })
        .unwrap_or_else(|| raw_fallback.to_string())
}
/// Parse a station naddr back to `(pubkey, d_tag, relay_hints)`.
pub fn parse_station_naddr_with_hints(
    naddr: &str,
) -> Result<(String, String, Vec<String>), String> {
    let nip19 =
        Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    if nip19.coordinate.kind.as_u16() != KIND_RADIO_STATION {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_RADIO_STATION,
            nip19.coordinate.kind.as_u16(),
        ));
    }
    let pubkey = nip19.coordinate.public_key.to_hex();
    let d_tag = nip19.coordinate.identifier.clone();
    let relays = nip19.relays.into_iter().map(|r| r.to_string()).collect();
    Ok((pubkey, d_tag, relays))
}
/// Parse a station naddr back to `(pubkey, d_tag)`.
#[cfg(test)]
pub fn parse_station_naddr(naddr: &str) -> Result<(String, String), String> {
    let (pubkey, d_tag, _) = parse_station_naddr_with_hints(naddr)?;
    Ok((pubkey, d_tag))
}
/// Select the best stream from a list using the unified [`rank_streams`] score.
pub fn select_best_stream(streams: &[RadioStream]) -> Option<&RadioStream> {
    rank_streams(streams)
        .first()
        .and_then(|&idx| streams.get(idx))
}
const SCORE_PRIMARY: u32 = 1000;
const SCORE_HTTPS: u32 = 500;
const SCORE_HLS: u32 = 100;
const SCORE_AAC: u32 = 90;
const SCORE_MP3: u32 = 80;
const SCORE_OGG: u32 = 70;
const SCORE_UNKNOWN: u32 = 50;
/// Calculate unified stream priority score for ranking.
///
/// Priority: `primary` (+1000) > `https://` (+500) > format (`HLS` > `AAC` >
/// `MP3` > `OGG` > `Unknown`) > normalized bitrate (up to +53).
pub fn stream_score(stream: &RadioStream) -> u32 {
    let mut score = 0;
    if stream.is_primary {
        score += SCORE_PRIMARY;
    }
    if stream.url.trim().to_lowercase().starts_with("https://") {
        score += SCORE_HTTPS;
    }
    score += match stream.format {
        StreamFormat::Hls => SCORE_HLS,
        StreamFormat::Aac => SCORE_AAC,
        StreamFormat::Mp3 => SCORE_MP3,
        StreamFormat::Ogg => SCORE_OGG,
        StreamFormat::Unknown => SCORE_UNKNOWN,
    };
    score += normalize_bitrate_kbps(stream.quality.bitrate).min(320) / 6;
    score
}
/// Rank streams by priority score (returns indices in descending score order)
pub fn rank_streams(streams: &[RadioStream]) -> Vec<usize> {
    let mut indexed: Vec<(usize, u32)> = streams
        .iter()
        .enumerate()
        .map(|(i, s)| (i, stream_score(s)))
        .collect();
    indexed.sort_by_key(|b| std::cmp::Reverse(b.1));
    indexed.into_iter().map(|(i, _)| i).collect()
}

/// One resolved playback stream candidate carried into `MUSIC_PLAYER`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackStreamCandidate {
    pub url: String,
    #[serde(default)]
    pub is_hls: bool,
    #[serde(default)]
    pub was_http_upgraded: bool,
}

/// Whether the current platform blocks cleartext `http://` media streams.
///
/// - Web (`wasm32`): true when served over `https:` (browser mixed-content).
/// - Android (`mobile_platform`): true (`network_security_config.xml` sets
///   `cleartextTrafficPermitted="false"` for non-localhost hosts).
/// - Desktop (`dioxus://`) & host tests: false.
pub fn is_cleartext_stream_blocked() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|w| w.location().protocol().ok())
            .is_some_and(|p| p.eq_ignore_ascii_case("https:"))
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "mobile_platform"))]
    {
        true
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "mobile_platform")))]
    {
        false
    }
}

fn is_localhost_http_url(url: &str) -> bool {
    let lower = url.trim().to_lowercase();
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Build an ordered list of playback candidates for a station.
///
/// - Starts with `preferred_idx` (when valid), followed by remaining streams in
///   unified [`rank_streams`] order.
/// - When `cleartext_blocked` is true, non-localhost `http://` streams are
///   optimistically upgraded to `https://` (`was_http_upgraded = true`).
/// - Returns `(candidates, all_streams_http_only)` so the player can surface a
///   clear cleartext-blocked error if every stream is unencrypted and fails.
pub fn build_playback_candidates(
    streams: &[RadioStream],
    preferred_idx: Option<usize>,
    cleartext_blocked: bool,
) -> (Vec<PlaybackStreamCandidate>, bool) {
    let mut order = rank_streams(streams);
    if let Some(pref) = preferred_idx
        && pref < streams.len()
    {
        order.retain(|&i| i != pref);
        order.insert(0, pref);
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut candidates: Vec<PlaybackStreamCandidate> = Vec::new();
    let mut saw_any_valid = false;
    let mut all_http_only = true;

    for idx in order {
        let Some(stream) = streams.get(idx) else {
            continue;
        };
        let url = stream.url.trim();
        if !crate::utils::validation::is_valid_http_url(url) {
            continue;
        }
        saw_any_valid = true;
        let is_hls = stream.format.is_hls() || StreamFormat::from_url(url).is_hls();
        let lower = url.to_lowercase();
        if lower.starts_with("https://") || is_localhost_http_url(url) {
            all_http_only = false;
            if seen.insert(url.to_string()) {
                candidates.push(PlaybackStreamCandidate {
                    url: url.to_string(),
                    is_hls,
                    was_http_upgraded: false,
                });
            }
        } else if lower.starts_with("http://") {
            if cleartext_blocked {
                let upgraded = format!("https://{}", &url[7..]);
                if seen.insert(upgraded.clone()) {
                    candidates.push(PlaybackStreamCandidate {
                        url: upgraded,
                        is_hls,
                        was_http_upgraded: true,
                    });
                }
            } else if seen.insert(url.to_string()) {
                candidates.push(PlaybackStreamCandidate {
                    url: url.to_string(),
                    is_hls,
                    was_http_upgraded: false,
                });
            }
        }
    }

    (candidates, saw_any_valid && all_http_only)
}

/// Delete a radio station by publishing a NIP-09 deletion request, optionally
/// attaching the latest known `event_id` alongside the coordinate (`a`, `k`,
/// `p` tags) and delivering to both user write relays and the dedicated radio
/// relay.
pub async fn delete_radio_station_with_event_id(
    coordinate: &str,
    event_id_hex: Option<&str>,
) -> Result<String, String> {
    let client =
        crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip09::EventDeletionRequest;
    let coord = Coordinate::parse(coordinate)
        .map_err(|e| format!("Invalid coordinate '{}': {}", coordinate, e))?;
    // Defense-in-depth ownership check: only the coordinate's owner may
    // delete it.
    let owner_hex = coord.public_key.to_hex();
    let user_pk = crate::stores::auth_store::get_pubkey();
    if user_pk.as_deref() != Some(owner_hex.as_str()) {
        return Err("You can only delete your own radio stations".to_string());
    }
    let mut deletion_request = EventDeletionRequest::new()
        .coordinate(coord.clone())
        .reason("Deleted radio station");
    if let Some(eid_str) = event_id_hex
        && let Ok(eid) = EventId::from_hex(eid_str)
    {
        deletion_request = deletion_request.id(eid);
    }
    let builder = deletion_request
        .into_event_builder()
        .tag(Tag::custom("k", vec![KIND_RADIO_STATION.to_string()]))
        .tag(Tag::public_key(coord.public_key));
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign deletion: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::relay::ensure_radio_relay_connected(&client).await;
    let targets = crate::stores::relay::radio_publish_target_relays();
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
        Some(targets),
        metadata,
    )
    .await?;
    crate::stores::audio::radio_cache::clear_all();
    Ok(event_id)
}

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
fn featured_list_coordinate_filter(list_refs: &[(String, String)]) -> Option<Filter> {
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


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_stream_format_from_mime() {
        assert_eq!(
            StreamFormat::from_mime("application/vnd.apple.mpegurl"),
            StreamFormat::Hls,
        );
        assert_eq!(StreamFormat::from_mime("audio/mpeg"), StreamFormat::Mp3);
        assert_eq!(StreamFormat::from_mime("audio/aac"), StreamFormat::Aac);
        assert_eq!(StreamFormat::from_mime("audio/ogg"), StreamFormat::Ogg);
        assert_eq!(
            StreamFormat::from_mime("unknown/type"),
            StreamFormat::Unknown
        );
    }
    #[test]
    fn test_stream_format_from_url() {
        assert_eq!(
            StreamFormat::from_url("https://example.com/stream.m3u8"),
            StreamFormat::Hls,
        );
        assert_eq!(
            StreamFormat::from_url("https://example.com/stream.mp3"),
            StreamFormat::Mp3,
        );
        assert_eq!(
            StreamFormat::from_url("https://example.com/stream.aac"),
            StreamFormat::Aac,
        );
        assert_eq!(
            StreamFormat::from_url("https://example.com/stream.ogg"),
            StreamFormat::Ogg,
        );
    }
    #[test]
    fn test_select_best_stream() {
        let streams = vec![
            RadioStream::with_bitrate(
                "https://example.com/low.mp3".to_string(),
                Some("audio/mpeg"),
                Some(64),
                false,
            ),
            RadioStream::with_bitrate(
                "https://example.com/high.mp3".to_string(),
                Some("audio/mpeg"),
                Some(320),
                false,
            ),
        ];
        let best = select_best_stream(&streams);
        assert!(best.is_some());
        assert_eq!(best.unwrap().quality.bitrate, 320);
    }
    #[test]
    fn test_select_best_stream_prefers_primary() {
        let streams = vec![
            RadioStream::with_bitrate(
                "https://example.com/high.mp3".to_string(),
                Some("audio/mpeg"),
                Some(320),
                false,
            ),
            RadioStream::with_bitrate(
                "https://example.com/primary.mp3".to_string(),
                Some("audio/mpeg"),
                Some(128),
                true,
            ),
        ];
        let best = select_best_stream(&streams);
        assert!(best.is_some());
        assert!(best.unwrap().is_primary);
    }
    #[test]
    fn test_stream_quality_json_parsing() {
        let json = r#"{"bitrate":320,"codec":"mp3","sampleRate":44100}"#;
        let quality: StreamQuality = serde_json::from_str(json).unwrap();
        assert_eq!(quality.bitrate, 320);
        assert_eq!(quality.codec, "mp3");
        assert_eq!(quality.sample_rate, 44100);
    }
    #[test]
    fn test_stream_quality_json_serialization() {
        let quality = StreamQuality {
            bitrate: 256,
            codec: "aac".to_string(),
            sample_rate: 48000,
        };
        let json = serde_json::to_string(&quality).unwrap();
        assert!(json.contains("256"));
        assert!(json.contains("aac"));
        assert!(json.contains("48000"));
    }
    #[test]
    fn test_now_playing_display() {
        let np = NowPlaying {
            artist: Some("Artist".to_string()),
            title: Some("Song".to_string()),
            album_art: None,
        };
        assert_eq!(np.display_string(), Some("Artist - Song".to_string()));
        let np_title_only = NowPlaying {
            artist: None,
            title: Some("Song".to_string()),
            album_art: None,
        };
        assert_eq!(np_title_only.display_string(), Some("Song".to_string()));
    }
    #[test]
    fn test_build_station_naddr() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let d_tag = "my-radio-station";
        let naddr = build_station_naddr(pubkey, d_tag);
        assert!(naddr.is_some());
        assert!(naddr.unwrap().starts_with("naddr1"));
    }
    #[test]
    fn test_parse_station_naddr() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let d_tag = "my-radio-station";
        let naddr = build_station_naddr(pubkey, d_tag).unwrap();
        let (parsed_pubkey, parsed_d_tag) = parse_station_naddr(&naddr).unwrap();
        assert_eq!(parsed_pubkey, pubkey);
        assert_eq!(parsed_d_tag, d_tag);
    }

    fn station_tags(extra: Vec<Tag>) -> Tags {
        let mut tags = vec![
            Tag::custom("d", vec!["st-1".to_string()]),
            Tag::custom("name", vec!["Test FM".to_string()]),
        ];
        tags.extend(extra);
        Tags::from_list(tags)
    }

    /// WaveFunc genre shape: `["c", genre, "genre"]` parses; a bare `c` tag
    /// without the marker is ignored.
    #[test]
    fn test_genre_parse_c_marker() {
        let tags = station_tags(vec![
            Tag::custom("c", vec!["Jazz".to_string(), "genre".to_string()]),
            Tag::custom("c", vec!["world".to_string(), "genre".to_string()]),
            Tag::custom("c", vec!["france".to_string(), "country".to_string()]),
            Tag::custom("c", vec!["music".to_string()]),
        ]);
        assert_eq!(parse_genre_tags(&tags), vec!["jazz", "world"]);
    }

    /// Legacy `t` hashtag genres still parse and merge with `c` tags,
    /// lowercased and deduplicated.
    #[test]
    fn test_genre_merge_t_legacy_dedupe_lowercase() {
        let tags = station_tags(vec![
            Tag::custom("c", vec!["Jazz".to_string(), "genre".to_string()]),
            Tag::custom("t", vec!["jazz".to_string()]),
            Tag::custom("t", vec!["Rock".to_string()]),
        ]);
        assert_eq!(parse_genre_tags(&tags), vec!["jazz", "rock"]);
    }

    /// The exact FIP example tag shape from wavefunc/SPEC.md (c genre tags)
    /// yields the expected genre list via `from_event`.
    #[test]
    fn test_from_event_fip_spec_genres() {
        let keys = nostr::key::Keys::generate();
        let tags = station_tags(vec![
            Tag::custom("c", vec!["jazz".to_string(), "genre".to_string()]),
            Tag::custom("c", vec!["world".to_string(), "genre".to_string()]),
            Tag::custom("c",
                vec!["electronic".to_string(), "genre".to_string()],
            ),
            Tag::custom("stream",
                vec!["https://example.com/live.aac".to_string(), "audio/aac".to_string()],
            ),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let station = RadioStation::from_event(&event).unwrap();
        assert_eq!(station.genres, vec!["jazz", "world", "electronic"]);
    }

    /// Strict WaveFunc SPEC.md shape: `title` is not an alias for `name`.
    /// The "disco-vault" Discogs-collection squatter on kind 31237
    /// (`d` + `title` + `artist`/`label`/`year`, no stream) must NOT parse
    /// as a station.
    #[test]
    fn test_from_event_rejects_title_without_name() {
        let keys = nostr::key::Keys::generate();
        let tags = Tags::from_list(vec![
            Tag::custom("d", vec!["disco-vault:23".to_string()]),
            Tag::custom(
                "title",
                vec!["Moonshine Recordings Presents Steppin' Forward".to_string()],
            ),
            Tag::custom("artist", vec!["Various Artists".to_string()]),
            Tag::custom("type", vec!["music".to_string()]),
            Tag::custom("year", vec!["2014".to_string()]),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "http://discogs.com/release")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let err = RadioStation::from_event(&event).unwrap_err();
        assert!(err.contains("'name' tag"), "unexpected error: {err}");
    }

    /// `streaming`/`image` (alternate convention) are ignored: only the
    /// spec's `stream` tag counts as a stream, and `name` is the only name.
    #[test]
    fn test_from_event_ignores_streaming_and_image_tags() {
        let keys = nostr::key::Keys::generate();
        let tags = Tags::from_list(vec![
            Tag::custom("d", vec!["st-9".to_string()]),
            Tag::custom("name", vec!["WaveFunc Name".to_string()]),
            Tag::custom("streaming", vec!["https://alt.example/a.mp3".to_string()]),
            Tag::custom("image", vec!["https://alt.example/logo.jpg".to_string()]),
            Tag::custom(
                "stream",
                vec!["https://wavefunc.example/b.mp3".to_string()],
            ),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let station = RadioStation::from_event(&event).unwrap();
        assert_eq!(station.name, "WaveFunc Name");
        assert_eq!(station.thumbnail, None); // `image` is not `thumbnail`
        assert_eq!(station.streams.len(), 1); // `streaming` does not count
        assert_eq!(station.streams[0].url, "https://wavefunc.example/b.mp3");
    }

    /// SPEC.md requires "at least one" stream: `d` + `name` with no
    /// `stream` tag and no content-JSON streams is not a station.
    #[test]
    fn test_from_event_rejects_missing_streams() {
        let keys = nostr::key::Keys::generate();
        let tags = Tags::from_list(vec![
            Tag::custom("d", vec!["st-10".to_string()]),
            Tag::custom("name", vec!["No Streams FM".to_string()]),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let err = RadioStation::from_event(&event).unwrap_err();
        assert!(err.contains("no stream"), "unexpected error: {err}");
    }

    /// Kind 31237 without a `d` tag is malformed for an addressable kind —
    /// no coordinate can be built, so it stays rejected (the alternate
    /// convention sometimes omits it).
    #[test]
    fn test_from_event_rejects_missing_d_tag() {
        let keys = nostr::key::Keys::generate();
        let tags = Tags::from_list(vec![
            Tag::custom("name", vec!["No D Tag".to_string()]),
            Tag::custom("stream", vec!["https://example.com/x.mp3".to_string()]),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let err = RadioStation::from_event(&event).unwrap_err();
        assert!(err.contains("'d' tag"), "unexpected error: {err}");
    }

    /// Coalesced coordinate-filter chunker: emits ONE single `Filter` per chunk
    /// (avoiding multi-filter REQs rejected as rate-limited by
    /// `wss://relay.wavefunc.live`), deduplicating authors and `#d` identifiers.
    #[test]
    fn test_station_coordinate_filters_chunks() {
        let pk1 = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let pk2 = "c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
        let coords: Vec<(String, String)> = (0..115)
            .map(|i| {
                let pk = if i % 2 == 0 { pk1 } else { pk2 };
                (pk.to_string(), format!("st-{i}"))
            })
            .collect();
        let filters = station_coordinate_filters(&coords, 50).unwrap();
        assert_eq!(filters.len(), 3); // 50 + 50 + 15 -> 3 single-filter REQs
        let first = &filters[0];
        assert_eq!(first.kinds.as_ref().map(|k| k.len()), Some(1));
        assert_eq!(
            first.authors.as_ref().map(|a| a.len()),
            Some(2),
            "coalesced filter deduplicates authors within a chunk"
        );
        assert_eq!(
            first
                .generic_tags
                .get(&SingleLetterTag::from_char('d').unwrap())
                .map(|ds| ds.len()),
            Some(50),
            "coalesced filter batches all d-tags of the chunk into one REQ"
        );
        assert_eq!(
            filters[2]
                .generic_tags
                .get(&SingleLetterTag::from_char('d').unwrap())
                .map(|ds| ds.len()),
            Some(15)
        );
        // Cross-product verification set matches exact (author, d_tag) pairs only.
        let req_set = requested_coordinate_set(&[
            (pk1.to_string(), "alpha".to_string()),
            (pk2.to_string(), "beta".to_string()),
        ])
        .unwrap();
        assert!(req_set.contains(&(pk1.to_string(), "alpha".to_string())));
        assert!(req_set.contains(&(pk2.to_string(), "beta".to_string())));
        assert!(!req_set.contains(&(pk1.to_string(), "beta".to_string())));
        assert!(!req_set.contains(&(pk2.to_string(), "alpha".to_string())));

        // Featured lists also coalesce into one filter.
        let list_filter = featured_list_coordinate_filter(&[
            (pk1.to_string(), "list-a".to_string()),
            (pk1.to_string(), "list-b".to_string()),
            (pk2.to_string(), "list-c".to_string()),
        ])
        .expect("featured list filter");
        assert_eq!(list_filter.authors.as_ref().map(|a| a.len()), Some(2));
        assert_eq!(
            list_filter
                .generic_tags
                .get(&SingleLetterTag::from_char('d').unwrap())
                .map(|ds| ds.len()),
            Some(3)
        );

        // Invalid pubkey rejects the whole batch (fail closed).
        assert!(station_coordinate_filters(&[("not-a-pubkey".to_string(), "d".to_string())], 50)
            .is_err());
    }

    #[test]
    fn test_fallback_walk_continues_policy() {
        // Full matching page accumulated -> stop.
        assert!(!fallback_walk_continues(25, 25, 50));
        // Sparse window but feed not exhausted and page incomplete -> continue.
        assert!(fallback_walk_continues(3, 25, 50));
        // Short window means end of feed -> stop even with an incomplete page.
        assert!(!fallback_walk_continues(3, 25, 10));
        // Empty window (end of feed) -> stop.
        assert!(!fallback_walk_continues(0, 25, 0));
    }

    #[test]
    fn test_genre_fallback_memo() {
        const GENRE: &str = "memo-test-genre";
        mark_genre_fallback(GENRE);
        assert!(genre_fallback_active(GENRE));
        assert!(!genre_fallback_active("never-marked-genre"));
    }

    /// Rejection classification matches the `from_event` error strings
    /// (which other tests pin), so telemetry buckets stay stable.
    #[test]
    fn test_rejection_class_mapping() {
        assert_eq!(rejection_class("Missing required 'd' tag (station ID)"), "missing-d-tag");
        assert_eq!(
            rejection_class("Missing required 'name' tag (station name)"),
            "missing-name-tag"
        );
        assert_eq!(
            rejection_class("Station 'X' has no stream in tags or content"),
            "no-playable-stream"
        );
        assert_eq!(rejection_class("Expected kind 31237, got 1"), "other");
        assert_eq!(rejection_class("anything else"), "other");
    }

    /// Telemetry counts per class; the disco-vault shape (the live
    /// squatter) lands in missing-name-tag, never in no-playable-stream
    /// confusion.
    #[test]
    fn test_note_rejection_counts_by_class() {
        let before = *rejection_counts()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get("missing-name-tag")
            .unwrap_or(&0);
        note_rejection("Missing required 'name' tag (station name)");
        note_rejection("Missing required 'name' tag (station name)");
        let after = *rejection_counts()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get("missing-name-tag")
            .unwrap_or(&0);
        assert_eq!(after, before + 2);
    }

    #[test]
    fn test_station_share_naddr_rebuilds_from_coordinate() {
        let keys = nostr::key::Keys::generate();
        let tags = station_tags(vec![Tag::custom("stream",
            vec!["https://example.com/live.mp3".to_string(), "audio/mpeg".to_string()],
        )]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let mut station = RadioStation::from_event(&event).unwrap();

        // Stored naddr wins when present.
        station.naddr = Some("naddr1stored".to_string());
        assert_eq!(station_share_naddr(&station, "raw"), "naddr1stored");

        // Missing naddr: rebuilt from the coordinate as a valid bech32
        // naddr — never the raw `31237:pubkey:d` coordinate.
        station.naddr = None;
        let rebuilt = station_share_naddr(&station, "raw");
        assert!(rebuilt.starts_with("naddr1"));
        assert_ne!(rebuilt, station.coordinate);
        let (pubkey, d_tag) = parse_station_naddr(&rebuilt).unwrap();
        assert_eq!(pubkey, keys.public_key().to_hex());
        assert_eq!(d_tag, "st-1");
    }

    #[test]
    fn test_from_event_content_description_country_code_and_legacy_language() {
        let keys = nostr::key::Keys::generate();
        let content = serde_json::json!({
            "description": "Late night ambient broadcasts",
            "streams": [
                {
                    "url": "https://stream.example/ambient.mp3",
                    "format": "audio/mpeg",
                    "quality": { "bitrate": 128000, "codec": "mp3", "sampleRate": 44100 },
                    "primary": true
                }
            ]
        })
        .to_string();
        let tags = station_tags(vec![
            Tag::custom("countryCode", vec!["us".to_string()]),
            Tag::custom("language", vec!["EN".to_string()]),
            Tag::custom("l", vec!["de".to_string()]),
            Tag::custom("l", vec!["en".to_string()]),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), content)
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let station = RadioStation::from_event(&event).unwrap();
        assert_eq!(
            station.description.as_deref(),
            Some("Late night ambient broadcasts")
        );
        assert_eq!(station.country_code.as_deref(), Some("US"));
        assert_eq!(station.languages, vec!["en", "de"]);
        assert_eq!(station.streams.len(), 1);
        assert_eq!(station.streams[0].bitrate(), Some(128));
        assert_eq!(station.streams[0].format, StreamFormat::Mp3);
    }

    #[test]
    fn test_from_event_iso3166_country_and_empty_mime_codec_fallback() {
        let keys = nostr::key::Keys::generate();
        let tags = station_tags(vec![
            Tag::custom("c", vec!["de".to_string(), "ISO 3166-1".to_string()]),
            Tag::custom(
                "stream",
                vec![
                    "https://stream.example/live".to_string(),
                    "".to_string(),
                    r#"{"bitrate":192000,"codec":"audio/aac","sampleRate":48000}"#.to_string(),
                    "primary".to_string(),
                ],
            ),
        ]);
        let event = EventBuilder::new(Kind::Custom(KIND_RADIO_STATION), "")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let station = RadioStation::from_event(&event).unwrap();
        assert_eq!(station.country_code.as_deref(), Some("DE"));
        assert_eq!(station.streams[0].format, StreamFormat::Aac);
        assert_eq!(station.streams[0].bitrate(), Some(192));
    }

    #[test]
    fn test_unified_stream_ranking_prefers_https_and_matches_select_best() {
        let streams = vec![
            RadioStream::with_bitrate(
                "http://example.com/high.mp3".to_string(),
                Some("audio/mpeg"),
                Some(320),
                false,
            ),
            RadioStream::with_bitrate(
                "https://example.com/hls.m3u8".to_string(),
                Some("application/vnd.apple.mpegurl"),
                Some(128),
                false,
            ),
            RadioStream::with_bitrate(
                "https://example.com/med.mp3".to_string(),
                Some("audio/mpeg"),
                Some(128),
                false,
            ),
        ];
        let ranked = rank_streams(&streams);
        assert_eq!(ranked[0], 1, "HTTPS HLS should outrank HTTPS MP3 and HTTP MP3");
        assert_eq!(ranked[1], 2, "HTTPS MP3 should outrank HTTP MP3");
        assert_eq!(ranked[2], 0, "HTTP MP3 ranks last");
        assert_eq!(select_best_stream(&streams), Some(&streams[ranked[0]]));
    }

    #[test]
    fn test_build_playback_candidates_cleartext_upgrade_and_preferred_rotation() {
        let streams = vec![
            RadioStream::new(
                "http://radio.example/stream.mp3".to_string(),
                Some("audio/mpeg"),
                StreamQuality {
                    bitrate: 128,
                    codec: "mp3".to_string(),
                    sample_rate: 44100,
                },
                true,
            ),
            RadioStream::new(
                "http://radio.example/live".to_string(),
                Some("application/vnd.apple.mpegurl"),
                StreamQuality {
                    bitrate: 96,
                    codec: "aac".to_string(),
                    sample_rate: 44100,
                },
                false,
            ),
            RadioStream::new(
                "javascript:alert(1)".to_string(),
                Some("audio/mpeg"),
                StreamQuality::default(),
                false,
            ),
        ];

        // On HTTPS Web / Android (`cleartext_blocked = true`), HTTP upgrades to HTTPS
        // and MIME-declared HLS preserves `is_hls = true` even without `.m3u8` in URL.
        let (upgraded, all_http_only) = build_playback_candidates(&streams, Some(1), true);
        assert!(all_http_only);
        assert_eq!(upgraded.len(), 2);
        assert_eq!(upgraded[0].url, "https://radio.example/live");
        assert!(upgraded[0].is_hls);
        assert!(upgraded[0].was_http_upgraded);
        assert_eq!(upgraded[1].url, "https://radio.example/stream.mp3");
        assert!(!upgraded[1].is_hls);
        assert!(upgraded[1].was_http_upgraded);

        // On Desktop (`cleartext_blocked = false`), raw HTTP is preserved untouched.
        let (desktop, desktop_all_http) = build_playback_candidates(&streams, None, false);
        assert!(desktop_all_http);
        assert_eq!(desktop[0].url, "http://radio.example/stream.mp3");
        assert!(!desktop[0].was_http_upgraded);
    }

    #[test]
    fn test_build_station_naddr_includes_radio_relay_hint() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let naddr = build_station_naddr(pubkey, "my-station").unwrap();
        let (parsed_pk, parsed_d, hints) = parse_station_naddr_with_hints(&naddr).unwrap();
        assert_eq!(parsed_pk, pubkey);
        assert_eq!(parsed_d, "my-station");
        assert!(
            hints
                .iter()
                .any(|h| h.trim_end_matches('/') == crate::stores::relay::specialty_urls::RADIO),
            "expected radio relay hint in {hints:?}"
        );
    }

    #[test]
    fn test_sanitize_nip50_query_and_tokenized_search_matcher() {
        assert_eq!(sanitize_nip50_radio_query(""), None);
        assert_eq!(sanitize_nip50_radio_query("a"), None);
        assert_eq!(sanitize_nip50_radio_query(" a "), None);
        assert_eq!(sanitize_nip50_radio_query("fm"), Some("fm".to_string()));
        let long = "x".repeat(120);
        assert_eq!(sanitize_nip50_radio_query(&long).unwrap().len(), 80);

        let station = RadioStation {
            event_id: "ev".to_string(),
            pubkey: "aa".repeat(32),
            d_tag: "flux".to_string(),
            coordinate: format!("31237:{}:flux", "aa".repeat(32)),
            naddr: None,
            name: "FLUX FM-KlubRadio".to_string(),
            description: Some("Berlin indie and electronic".to_string()),
            thumbnail: None,
            website: None,
            location: Some("Berlin".to_string()),
            country_code: Some("DE".to_string()),
            genres: vec!["electronic".to_string(), "indie".to_string()],
            languages: vec!["de".to_string()],
            streams: Vec::new(),
            created_at: 100,
        };
        assert!(matches_station_search(&station, "flux fm"));
        assert!(matches_station_search(&station, "berlin indie"));
        assert!(matches_station_search(&station, "de electronic"));
        assert!(!matches_station_search(&station, "flux jazz"));
    }

    #[test]
    fn test_parse_observer_ranking_health_and_track_events() {
        let keys = nostr::key::Keys::generate();
        let now = 2_000_000_000u64;
        let coord = format!("31237:{}:soma", keys.public_key().to_hex());

        let ranking_ev = EventBuilder::new(
            Kind::Custom(KIND_STATION_RANKING),
            serde_json::json!({
                "metric": "best-signal",
                "window": "latest",
                "generatedAt": now,
                "entries": [{ "stationAddress": coord, "value": 98.5 }]
            })
            .to_string(),
        )
        .tags([
            Tag::custom("d", vec!["best-signal:latest"]),
            Tag::custom("expiration", vec![(now + 3600).to_string()]),
        ])
        .finalize(&keys)
        .unwrap();
        let parsed = parse_station_ranking_event(&ranking_ev, now).unwrap();
        assert_eq!(parsed.metric, "best-signal");
        assert_eq!(parsed.entries.len(), 1);
        // Expired snapshot must be dropped.
        assert!(parse_station_ranking_event(&ranking_ev, now + 4000).is_none());

        let health_ev = EventBuilder::new(
            Kind::Custom(KIND_STATION_HEALTH),
            serde_json::json!({
                "stationAddress": coord,
                "status": "up",
                "score": 96,
                "checkedAt": now,
                "latencyMs": 140,
                "insecure": false
            })
            .to_string(),
        )
        .tags([
            Tag::custom("d", vec![coord.clone()]),
            Tag::custom("a", vec![coord.clone()]),
        ])
        .finalize(&keys)
        .unwrap();
        let health = parse_station_health_event(&health_ev, now).unwrap();
        assert_eq!(health.status, "up");
        assert_eq!(health.latency_ms, Some(140));

        let track_ev = EventBuilder::new(
            Kind::Custom(KIND_STATION_NOW_PLAYING),
            serde_json::json!({
                "stationAddress": coord,
                "observedAt": now,
                "artist": "Boards of Canada",
                "title": "Roygbiv"
            })
            .to_string(),
        )
        .tags([
            Tag::custom("d", vec![coord.clone()]),
            Tag::custom("a", vec![coord]),
        ])
        .finalize(&keys)
        .unwrap();
        let track = parse_station_observed_track_event(&track_ev, now).unwrap();
        assert_eq!(
            track.display_string().as_deref(),
            Some("Boards of Canada - Roygbiv")
        );
    }
}
