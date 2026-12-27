//! Radio Station Event Parsing Utilities (Kind 31237)
//!
//! Handles parsing and creation of internet radio station events:
//! - Kind 31237: Radio Station Definition (addressable)
//!
//! Radio stations contain stream URLs, metadata, and genre tags
//! for live internet radio playback.
use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::{
    fetch_radio_events, fetch_radio_events_split, fetch_radio_events_targeted_only,
    fetch_radio_search_events, FetchProfile,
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
    matched.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    matched.dedup_by(|a, b| a.coordinate == b.coordinate);
    Ok(matched)
}

/// Independent per-source pagination cursors for `/radio` browse tabs.
///
/// Keeping `wss://relay.wavefunc.live` and the general `READ` pool on separate
/// `until` cursors prevents a sparse general relay's older events (e.g. 2023)
/// from dragging WaveFunc's cursor backward and skipping tens of thousands of
/// newer stations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RadioBrowseCursor {
    pub radio_relay_until: Option<u64>,
    pub radio_relay_exhausted: bool,
    pub pool_until: Option<u64>,
    pub pool_exhausted: bool,
}

impl RadioBrowseCursor {
    /// True while at least one source may still have older pages.
    pub fn has_more(&self) -> bool {
        !self.radio_relay_exhausted || !self.pool_exhausted
    }
}

/// Paginated radio browse response carrying deduplicated, sorted stations and
/// the updated per-source cursor.
#[derive(Clone, Debug)]
pub struct RadioStationPage {
    pub stations: Vec<RadioStation>,
    pub next_cursor: RadioBrowseCursor,
    pub has_more: bool,
}

/// Deduplicate addressable kind-31237 stations by `coordinate` (keeping the
/// newest `created_at`, tie-breaking on lowest `event_id` per NIP-01) and sort
/// deterministically newest-first so Dioxus `key: "{station.coordinate}"` is
/// always unique and list order is stable.
pub(crate) fn dedupe_and_sort_stations(
    stations: impl IntoIterator<Item = RadioStation>,
) -> Vec<RadioStation> {
    let mut by_coord: HashMap<String, RadioStation> = HashMap::new();
    for station in stations {
        by_coord
            .entry(station.coordinate.clone())
            .and_modify(|existing| {
                if station.created_at > existing.created_at
                    || (station.created_at == existing.created_at
                        && station.event_id < existing.event_id)
                {
                    *existing = station.clone();
                }
            })
            .or_insert(station);
    }
    let mut merged: Vec<RadioStation> = by_coord.into_values().collect();
    merged.sort_compact_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.coordinate.cmp(&b.coordinate))
    });
    merged
}

/// Advance one radio source's pagination cursor using **raw relay event count**
/// (never parsed count, so non-station squatters cannot prematurely terminate
/// pagination).
pub(crate) fn advance_source_cursor(
    raw_events: Option<&[Event]>,
    prev_until: Option<u64>,
    limit: usize,
    had_new_unique_stations: bool,
    was_attempted: bool,
) -> (Option<u64>, bool) {
    if !was_attempted {
        return (prev_until, true);
    }
    let Some(raw) = raw_events else {
        // Transient error on this source while the other source succeeded:
        // keep this source retryable without losing its cursor.
        return (prev_until, false);
    };
    let exhausted = raw.len() < limit;
    let min_ts = raw.iter().map(|e| e.created_at.as_secs()).min();
    if exhausted {
        return (min_ts.or(prev_until), true);
    }
    match min_ts {
        None => (prev_until, true),
        Some(ts) => {
            if !had_new_unique_stations && prev_until == Some(ts) {
                if ts == 0 {
                    (Some(0), true)
                } else {
                    (Some(ts.saturating_sub(1)), false)
                }
            } else {
                (Some(ts), false)
            }
        }
    }
}

/// Parse and merge one split fetch window from the dedicated radio relay and
/// general `READ` pool while updating each source's cursor independently.
#[allow(clippy::too_many_arguments)]
pub(crate) fn process_split_station_window(
    radio_events: Option<&[Event]>,
    pool_events: Option<&[Event]>,
    prev_cursor: &RadioBrowseCursor,
    limit: usize,
    existing_coords: &HashSet<String>,
    genre_filter: Option<&str>,
    radio_attempted: bool,
    pool_attempted: bool,
) -> (Vec<RadioStation>, RadioBrowseCursor) {
    let filter_genre = |stations: Vec<RadioStation>| -> Vec<RadioStation> {
        match genre_filter {
            Some(g) => stations
                .into_iter()
                .filter(|s| s.genres.iter().any(|sg| sg == g))
                .collect(),
            None => stations,
        }
    };

    let radio_parsed = radio_events
        .map(|evs| filter_genre(parse_station_events(evs)))
        .unwrap_or_default();
    let pool_parsed = pool_events
        .map(|evs| filter_genre(parse_station_events(evs)))
        .unwrap_or_default();

    let radio_has_new = radio_parsed
        .iter()
        .any(|s| !existing_coords.contains(&s.coordinate));
    let pool_has_new = pool_parsed
        .iter()
        .any(|s| !existing_coords.contains(&s.coordinate));

    let (next_radio_until, next_radio_exhausted) = if prev_cursor.radio_relay_exhausted {
        (prev_cursor.radio_relay_until, true)
    } else {
        advance_source_cursor(
            radio_events,
            prev_cursor.radio_relay_until,
            limit,
            radio_has_new,
            radio_attempted,
        )
    };
    let (next_pool_until, next_pool_exhausted) = if prev_cursor.pool_exhausted {
        (prev_cursor.pool_until, true)
    } else {
        advance_source_cursor(
            pool_events,
            prev_cursor.pool_until,
            limit,
            pool_has_new,
            pool_attempted,
        )
    };

    let stations = dedupe_and_sort_stations(radio_parsed.into_iter().chain(pool_parsed));
    let next_cursor = RadioBrowseCursor {
        radio_relay_until: next_radio_until,
        radio_relay_exhausted: next_radio_exhausted,
        pool_until: next_pool_until,
        pool_exhausted: next_pool_exhausted,
    };
    (stations, next_cursor)
}

/// Paginated radio browse fetch with independent per-source cursors, raw-count
/// EOF semantics, addressable coordinate deduplication, and bounded collision
/// stepping (up to 3 windows when a non-exhausted window yields zero new unique
/// stations).
pub async fn fetch_radio_stations_page(
    genre: Option<&str>,
    limit: usize,
    cursor: Option<&RadioBrowseCursor>,
    existing_coords: &HashSet<String>,
) -> Result<RadioStationPage, String> {
    let genre_lower = genre
        .map(|g| g.trim().to_lowercase())
        .filter(|g| !g.is_empty());
    let build_filter = |genre_filter: Option<&str>, until_secs: Option<u64>| {
        let mut filter = Filter::new()
            .kind(Kind::Custom(KIND_RADIO_STATION))
            .limit(limit);
        if let Some(g) = genre_filter {
            // WaveFunc publishes genres as `c` tags (["c", genre, "genre"]);
            // relays index the single-letter tag, so filter on #c.
            filter = filter.custom_tag(SingleLetterTag::from_char('c').unwrap(), g.to_string());
        }
        if let Some(ts) = until_secs {
            filter = filter.until(Timestamp::from_secs(ts));
        }
        filter
    };

    if let Some(g) = genre_lower.as_deref()
        && genre_fallback_active(g)
    {
        let fallback_until = cursor
            .and_then(|c| c.radio_relay_until.or(c.pool_until))
            .map(Timestamp::from_secs);
        let stations = dedupe_and_sort_stations(fetch_genre_via_fallback(g, limit, fallback_until).await?);
        let oldest = stations.iter().map(|s| s.created_at).min();
        let has_more = stations.len() >= limit && oldest.is_some();
        let next_until = match (oldest, fallback_until.map(|t| t.as_secs())) {
            (Some(ts), Some(prev)) if ts >= prev => Some(ts.saturating_sub(1)),
            (Some(ts), _) => Some(ts),
            (None, prev) => prev,
        };
        let next_cursor = RadioBrowseCursor {
            radio_relay_until: next_until,
            radio_relay_exhausted: !has_more,
            pool_until: next_until,
            pool_exhausted: true,
        };
        return Ok(RadioStationPage {
            stations,
            next_cursor,
            has_more,
        });
    }

    let mut cur = cursor.cloned().unwrap_or_default();
    let mut accumulated: Vec<RadioStation> = Vec::new();
    let mut seen_coords = existing_coords.clone();

    for _window in 0..3 {
        if !cur.has_more() {
            break;
        }
        let radio_filter = (!cur.radio_relay_exhausted)
            .then(|| build_filter(genre_lower.as_deref(), cur.radio_relay_until));
        let pool_filter =
            (!cur.pool_exhausted).then(|| build_filter(genre_lower.as_deref(), cur.pool_until));

        let split = fetch_radio_events_split(radio_filter, pool_filter, Duration::from_secs(10)).await?;
        let (window_stations, next_cur) = process_split_station_window(
            split.radio_relay.as_deref(),
            split.pool.as_deref(),
            &cur,
            limit,
            &seen_coords,
            genre_lower.as_deref(),
            split.radio_relay_attempted,
            split.pool_attempted,
        );
        let newly_unique_count = window_stations
            .iter()
            .filter(|s| !seen_coords.contains(&s.coordinate))
            .count();
        for s in &window_stations {
            seen_coords.insert(s.coordinate.clone());
        }
        accumulated.extend(window_stations);
        cur = next_cur;

        if newly_unique_count > 0 || !cur.has_more() {
            break;
        }
    }

    let stations = dedupe_and_sort_stations(accumulated);

    // Genre `#c` fallback: if page 1 of a genre comes back completely empty,
    // remember for the session and fall back to unfiltered walk.
    if let Some(g) = genre_lower.as_deref()
        && stations.is_empty()
        && cursor.is_none()
    {
        log::info!("Genre '#c:{g}' page empty; falling back to unfiltered walk");
        mark_genre_fallback(g);
        let fallback_stations = dedupe_and_sort_stations(fetch_genre_via_fallback(g, limit, None).await?);
        let oldest = fallback_stations.iter().map(|s| s.created_at).min();
        let has_more = fallback_stations.len() >= limit && oldest.is_some();
        let next_cursor = RadioBrowseCursor {
            radio_relay_until: oldest,
            radio_relay_exhausted: !has_more,
            pool_until: oldest,
            pool_exhausted: true,
        };
        return Ok(RadioStationPage {
            stations: fallback_stations,
            next_cursor,
            has_more,
        });
    }

    if stations.is_empty()
        && genre_lower.is_none()
        && cursor.is_none()
        && let Some(cached) = fetch_radio_stations_from_db(None, limit).await
    {
        let cached_sorted = dedupe_and_sort_stations(cached);
        let oldest = cached_sorted.iter().map(|s| s.created_at).min();
        let fallback_cursor = RadioBrowseCursor {
            radio_relay_until: oldest,
            radio_relay_exhausted: cached_sorted.len() < limit,
            pool_until: oldest,
            pool_exhausted: cached_sorted.len() < limit,
        };
        let has_more = fallback_cursor.has_more();
        return Ok(RadioStationPage {
            stations: cached_sorted,
            next_cursor: fallback_cursor,
            has_more,
        });
    }

    let has_more = cur.has_more();
    Ok(RadioStationPage {
        stations,
        next_cursor: cur,
        has_more,
    })
}

/// Fetch radio stations with optional genre filter
///
/// Compatibility wrapper over [`fetch_radio_stations_page`] for callers that
/// only need a flat station list from a single timestamp.
#[allow(dead_code)]
pub async fn fetch_radio_stations(
    genre: Option<&str>,
    limit: usize,
    until: Option<Timestamp>,
) -> Result<Vec<RadioStation>, String> {
    let cursor = until.map(|ts| RadioBrowseCursor {
        radio_relay_until: Some(ts.as_secs()),
        radio_relay_exhausted: false,
        pool_until: Some(ts.as_secs()),
        pool_exhausted: false,
    });
    let page = fetch_radio_stations_page(genre, limit, cursor.as_ref(), &HashSet::new()).await?;
    Ok(page.stations)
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
        stations.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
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
    stations.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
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
    stations.sort_compact_by(|a, b| {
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
    indexed.sort_compact_by_key(|b| std::cmp::Reverse(b.1));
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


mod charts;
pub use charts::*;
#[cfg(test)]
use charts::featured_list_coordinate_filter;

#[cfg(test)]
mod tests;
