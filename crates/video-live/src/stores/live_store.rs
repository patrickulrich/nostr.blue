//! Reactive state for NIP-53 live streams:
//! - O(1) HLS liveness probe cache (`STREAM_LIVENESS`, 5-minute TTL, proxy-safe)
//! - O(1) per-host live presence index (`LIVE_NOW_BY_HOST`) for profile LIVE rings
//! - Following live streams snapshot (`FOLLOWING_LIVE_STREAMS`) for the Home live rail
//! - Persistent floating mini-player state (`LIVE_MINI_PLAYER`) mounted in app layout

use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use dioxus_stores::Store;
use nostr::event::{Event, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use nostrblue_protocol::nips::nip53::{
    parse_live_stream, parse_meeting_space, parse_room_presence, LiveStatus, MeetingSpace,
    ParsedLiveStream, RoomStatus, StreamLivenessVerdict,
};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

const LIVENESS_CACHE_CAP: usize = 512;
const LIVE_HOST_INDEX_CAP: usize = 512;
const LIVENESS_TTL_SECS: u64 = 300;
const PROBE_MAX_BYTES: usize = 32 * 1024;
const MAX_IN_FLIGHT_PROBES: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamLivenessEntry {
    pub verdict: StreamLivenessVerdict,
    pub checked_at_secs: u64,
}

/// O(1) per-URL HLS reachability verdict cache (5-minute TTL).
pub static STREAM_LIVENESS: GlobalEntityStore<String, StreamLivenessEntry> =
    Global::new(|| EntityMap::new(LIVENESS_CACHE_CAP));

/// Distinguishes NIP-53 video livestreams (`30311`) from live audio Nests (`30312`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LiveActivityKind {
    #[default]
    VideoStream,
    AudioNest,
}

/// Active live stream or audio room metadata for O(1) per-host LIVE indicator on profiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveHostEntry {
    pub naddr: String,
    pub coordinate: String,
    pub title: Option<String>,
    pub current_participants: Option<u64>,
    pub updated_at_secs: u64,
    pub activity_kind: LiveActivityKind,
}

/// Snapshot item for followed kind-30312 live audio Nests rendered in the Home Live Now rail.
#[derive(Clone, Debug, PartialEq)]
pub struct FollowingLiveNest {
    pub space: MeetingSpace,
    pub participant_count: Option<u64>,
}

/// O(1) per-pubkey live indicator (maps lowercase hex pubkey -> active stream or audio room).
pub static LIVE_NOW_BY_HOST: GlobalEntityStore<String, LiveHostEntry> =
    Global::new(|| EntityMap::new(LIVE_HOST_INDEX_CAP));

/// Currently active kind-30311 streams from followed creators (for the Home live rail).
pub static FOLLOWING_LIVE_STREAMS: GlobalSignal<Vec<Event>> = Signal::global(Vec::new);

/// Whether the followed live streams snapshot has completed at least one load.
pub static FOLLOWING_LIVE_LOADED: GlobalSignal<bool> = Signal::global(|| false);

/// Currently active kind-30312 audio Nests from followed hosts/speakers (for the Home live rail).
pub static FOLLOWING_LIVE_NESTS: GlobalSignal<Vec<FollowingLiveNest>> = Signal::global(Vec::new);

/// Whether the followed live Nests snapshot has completed at least one load.
pub static FOLLOWING_LIVE_NESTS_LOADED: GlobalSignal<bool> = Signal::global(|| false);

/// Persistent floating Picture-in-Picture mini-player state.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct LiveMiniPlayerState {
    pub active: bool,
    pub naddr: String,
    pub coordinate: String,
    pub title: String,
    pub host_name: String,
    pub host_pubkey: String,
    pub host_picture: Option<String>,
    pub stream_url: String,
    pub poster: Option<String>,
    pub is_replay: bool,
    pub muted: bool,
}

/// Global store for the floating live stream mini-player.
pub static LIVE_MINI_PLAYER: GlobalStore<LiveMiniPlayerState> =
    Global::new(LiveMiniPlayerState::default);

static IN_FLIGHT_PROBES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// RAII guard owning one slot in `IN_FLIGHT_PROBES`.
///
/// Unconditionally removes the URL on completion, component-scoped task
/// cancellation/unmount, or panic so the probe cap can never be permanently leaked.
struct InFlightProbeGuard(String);

impl InFlightProbeGuard {
    fn try_acquire(url: String) -> Option<Self> {
        let mut inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
        if inflight.len() >= MAX_IN_FLIGHT_PROBES || !inflight.insert(url.clone()) {
            return None;
        }
        Some(Self(url))
    }

    fn url(&self) -> &str {
        &self.0
    }
}

impl Drop for InFlightProbeGuard {
    fn drop(&mut self) {
        let mut inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
        inflight.remove(&self.0);
    }
}

/// Commit `FOLLOWING_LIVE_STREAMS` / `FOLLOWING_LIVE_LOADED` only if `session_gen`
/// is still the active auth session (prevents cross-account overwrite after logout/switch).
pub(crate) fn commit_following_live_streams_if_current(
    session_gen: u64,
    streams: Vec<Event>,
) -> bool {
    if !crate::stores::auth_store::session_current(session_gen) {
        return false;
    }
    *FOLLOWING_LIVE_STREAMS.write() = streams;
    *FOLLOWING_LIVE_LOADED.write() = true;
    true
}

/// Commit `FOLLOWING_LIVE_NESTS` / `FOLLOWING_LIVE_NESTS_LOADED` only if `session_gen`
/// is still the active auth session (prevents cross-account overwrite after logout/switch).
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
fn commit_following_live_nests_if_current(
    session_gen: u64,
    active: Vec<FollowingLiveNest>,
) -> bool {
    if !crate::stores::auth_store::session_current(session_gen) {
        return false;
    }
    *FOLLOWING_LIVE_NESTS.write() = active;
    *FOLLOWING_LIVE_NESTS_LOADED.write() = true;
    true
}

/// Reset account-scoped live stream & live audio room state on logout.
pub fn reset_account_state() {
    *FOLLOWING_LIVE_STREAMS.write() = Vec::new();
    *FOLLOWING_LIVE_LOADED.write() = false;
    *FOLLOWING_LIVE_NESTS.write() = Vec::new();
    *FOLLOWING_LIVE_NESTS_LOADED.write() = false;
    close_mini_player();
}

/// Open (or update) the floating mini-player for a live stream or replay.
#[allow(clippy::too_many_arguments)]
pub fn open_mini_player(
    naddr: String,
    coordinate: String,
    title: String,
    host_name: String,
    host_pubkey: String,
    host_picture: Option<String>,
    stream_url: String,
    poster: Option<String>,
    is_replay: bool,
) {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let store = LIVE_MINI_PLAYER.resolve();
    store.active().set(true);
    store.naddr().set(naddr);
    store.coordinate().set(coordinate);
    store.title().set(title);
    store.host_name().set(host_name);
    store.host_pubkey().set(host_pubkey);
    store.host_picture().set(host_picture);
    store.stream_url().set(stream_url);
    store.poster().set(poster);
    store.is_replay().set(is_replay);
    store.muted().set(false);
    *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.write() = true;
}

/// Close and tear down the floating mini-player.
pub fn close_mini_player() {
    *LIVE_MINI_PLAYER.write() = LiveMiniPlayerState::default();
    *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.write() = false;
}

/// Returns `true` if `url` uses the Media-over-QUIC (`moq://`) scheme.
pub fn is_moq_stream_url(url: &str) -> bool {
    url.trim()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("moq://"))
}

/// Returns `true` if `url` is a directly playable HTTP(S) live stream URL (HLS/MP4/WebM),
/// excluding `moq://` WebTransport URLs which HTML5 `<video>` cannot decode directly.
pub fn is_http_playable_stream_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || is_moq_stream_url(trimmed) {
        return false;
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) => {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.username().is_empty()
                && parsed.password().is_none()
        }
        Err(_) => false,
    }
}

/// Partition a live stream's `streaming_urls` into preferred HTTP(S) playable URLs
/// (`primary`, `fallbacks`) and an optional `moq://` URL when present.
///
/// Always prefers non-`moq://` HTTP(S) URLs (HLS `.m3u8` first, then direct video)
/// whenever multiple streaming URLs exist so `moq://` is never fed into HTML5 `<video>`.
pub fn select_playable_streaming_urls(
    streaming_urls: &[String],
) -> (Option<String>, Vec<String>, Option<String>) {
    let mut http_hls = Vec::new();
    let mut http_other = Vec::new();
    let mut moq_url: Option<String> = None;

    for raw in streaming_urls {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_moq_stream_url(trimmed) {
            moq_url.get_or_insert_with(|| trimmed.to_string());
        } else if is_http_playable_stream_url(trimmed) {
            if trimmed.to_ascii_lowercase().contains(".m3u8") {
                if !http_hls.iter().any(|u: &String| u == trimmed) {
                    http_hls.push(trimmed.to_string());
                }
            } else if !http_other.iter().any(|u: &String| u == trimmed) {
                http_other.push(trimmed.to_string());
            }
        }
    }

    http_hls.extend(http_other);
    let mut iter = http_hls.into_iter();
    let primary = iter.next();
    let fallbacks: Vec<String> = iter.collect();
    (primary, fallbacks, moq_url)
}

/// O(1) reactive lookup for whether a pubkey currently has an active live stream.
pub fn live_stream_for_host_tracked(pubkey_hex: &str) -> Option<LiveHostEntry> {
    let key = pubkey_hex.to_ascii_lowercase();
    let entry = LIVE_NOW_BY_HOST.resolve().get_tracked(&key)?;
    let now = crate::platform::timestamp::now_secs();
    if now.saturating_sub(entry.updated_at_secs) > nostrblue_protocol::nips::nip53::LIVE_STREAM_STALE_SECS {
        return None;
    }
    Some(entry)
}

/// Index observed kind-30311 events into `LIVE_NOW_BY_HOST` and `event_cache::ADDRESSABLES`,
/// invalidating stale `Offline` liveness verdicts when a newer `status=live` revision arrives.
pub fn record_observed_live_streams(events: &[Event]) {
    record_observed_live_streams_at(events, crate::platform::timestamp::now_secs());
}

fn record_observed_live_streams_at(events: &[Event], now_secs: u64) {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let mut host_map = LIVE_NOW_BY_HOST.resolve();
    for ev in events {
        crate::stores::event_cache::ingest_event(ev);
        let Some(parsed) = parse_live_stream(ev) else {
            continue;
        };
        if parsed.effective_status(now_secs) == LiveStatus::Live {
            for url in &parsed.streaming_urls {
                invalidate_offline_liveness_if_newer(url, parsed.created_at);
            }
        }
        record_parsed_host_presence(&mut host_map, &parsed, now_secs);
    }
}

/// Clear a cached `Offline` verdict when a newer `status=live` `kind:30311`
/// (`event_created_at > entry.checked_at_secs`) arrives, preventing a 5-minute
/// stale-`Offline` trap after a streamer reconnects.
pub fn invalidate_offline_liveness_if_newer(url: &str, event_created_at: u64) -> bool {
    let key = url.trim().to_string();
    if key.is_empty() {
        return false;
    }
    let map = STREAM_LIVENESS.resolve();
    if map.peek_entry(&key).is_some_and(|e| {
        e.verdict == StreamLivenessVerdict::Offline && event_created_at > e.checked_at_secs
    }) {
        map.remove_entry(&key);
        return true;
    }
    false
}

fn record_parsed_host_presence(
    host_map: &mut dioxus_stores::Store<EntityMap<String, LiveHostEntry>>,
    parsed: &ParsedLiveStream,
    now_secs: u64,
) {
    let status = parsed.effective_status(now_secs);
    let primary_pk = parsed.primary_author_pubkey().to_ascii_lowercase();
    if status == LiveStatus::Live && parsed.streaming_url.is_some() {
        let entry = LiveHostEntry {
            naddr: parsed.naddr(),
            coordinate: parsed.coordinate.clone(),
            title: parsed.title.clone(),
            current_participants: parsed.current_participants,
            updated_at_secs: parsed.created_at,
            activity_kind: LiveActivityKind::VideoStream,
        };
        let should_replace = host_map
            .peek_entry(&primary_pk)
            .is_none_or(|prev| {
                prev.activity_kind == LiveActivityKind::AudioNest
                    || parsed.created_at >= prev.updated_at_secs
            });
        if should_replace {
            host_map.insert_entry(primary_pk, entry);
        }
    } else if status == LiveStatus::Ended
        && host_map
            .peek_entry(&primary_pk)
            .is_some_and(|prev| prev.coordinate == parsed.coordinate)
    {
        host_map.remove_entry(&primary_pk);
    }
}

/// Index observed kind-30312 audio Nests into `LIVE_NOW_BY_HOST` for profile LIVE AUDIO rings.
///
/// Active open rooms index both the host (`space.pubkey`) and speak-capable providers
/// (`host`/`admin`/`speaker`). Rooms with verified live presence refresh `updated_at_secs`
/// so long-running sessions keep their LIVE ring active beyond 1 hour.
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub fn record_observed_live_nests(
    spaces: &[MeetingSpace],
    presence_counts: &HashMap<String, usize>,
) {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let now = crate::platform::timestamp::now_secs();
    let stale_limit = nostrblue_protocol::nips::nip53::LIVE_STREAM_STALE_SECS;
    let host_map = LIVE_NOW_BY_HOST.resolve();

    for space in spaces {
        let mut speak_pks: Vec<String> = vec![space.pubkey.to_ascii_lowercase()];
        for p in &space.providers {
            if space.is_speak_capable(&p.pubkey) {
                let pk = p.pubkey.to_ascii_lowercase();
                if !speak_pks.contains(&pk) {
                    speak_pks.push(pk);
                }
            }
        }

        if space.status == RoomStatus::Open && !space.service_url.trim().is_empty() {
            let count = presence_counts.get(&space.coordinate).copied();
            let has_presence = count.unwrap_or(0) > 0;
            // Skip stale unpopulated rooms older than 2 hours
            if !has_presence && now.saturating_sub(space.created_at) > stale_limit * 2 {
                continue;
            }
            let updated_at_secs = if has_presence { now } else { space.created_at };
            let title = if space.room_name.trim().is_empty() {
                None
            } else {
                Some(space.room_name.clone())
            };
            let entry = LiveHostEntry {
                naddr: space.naddr.clone(),
                coordinate: space.coordinate.clone(),
                title,
                current_participants: count.map(|c| c as u64),
                updated_at_secs,
                activity_kind: LiveActivityKind::AudioNest,
            };

            for pk in speak_pks {
                let should_replace = host_map.peek_entry(&pk).is_none_or(|prev| {
                    let prev_stale = now.saturating_sub(prev.updated_at_secs) > stale_limit;
                    if prev_stale {
                        return true;
                    }
                    // Prefer active video stream if present; otherwise replace older/same AudioNest
                    prev.activity_kind == LiveActivityKind::AudioNest
                        && updated_at_secs >= prev.updated_at_secs
                });
                if should_replace {
                    host_map.insert_entry(pk, entry.clone());
                }
            }
        } else if space.status == RoomStatus::Closed {
            for pk in speak_pks {
                if host_map
                    .peek_entry(&pk)
                    .is_some_and(|prev| prev.coordinate == space.coordinate)
                {
                    host_map.remove_entry(&pk);
                }
            }
        }
    }
}

/// Fetch currently active kind-30312 audio Nests hosted or spoken in by followed users.
///
/// Updates `FOLLOWING_LIVE_NESTS`, `FOLLOWING_LIVE_NESTS_LOADED`, and `LIVE_NOW_BY_HOST`.
#[cfg_attr(not(feature = "nests"), allow(dead_code))]
pub async fn load_following_live_nests() {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let session_gen = crate::stores::auth_store::session_generation();
    let Some(pubkey_str) = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone() else {
        commit_following_live_nests_if_current(session_gen, Vec::new());
        return;
    };

    let contacts = match crate::stores::nostr_client::fetch_contacts(pubkey_str).await {
        Ok(c) if !c.is_empty() => c,
        _ => {
            commit_following_live_nests_if_current(session_gen, Vec::new());
            return;
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }

    let author_pks: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if author_pks.is_empty() {
        commit_following_live_nests_if_current(session_gen, Vec::new());
        return;
    }

    let now = crate::platform::timestamp::now_secs();
    let since = Timestamp::from(now.saturating_sub(24 * 3600));
    let by_author = Filter::new()
        .kind(Kind::Custom(30312))
        .authors(author_pks.clone())
        .since(since)
        .limit(80);
    let by_p_tag = Filter::new()
        .kind(Kind::Custom(30312))
        .pubkeys(author_pks)
        .since(since)
        .limit(80);

    let timeout = std::time::Duration::from_secs(8);
    let (res_a, res_p) = futures::future::join(
        crate::stores::nostr_client::fetch_nest_events(by_author, timeout),
        crate::stores::nostr_client::fetch_nest_events(by_p_tag, timeout),
    )
    .await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }

    let mut latest_by_coord: HashMap<String, MeetingSpace> = HashMap::new();
    for ev in res_a
        .unwrap_or_default()
        .into_iter()
        .chain(res_p.unwrap_or_default())
    {
        crate::stores::event_cache::ingest_event(&ev);
        if let Ok(space) = parse_meeting_space(&ev) {
            let replace = latest_by_coord
                .get(&space.coordinate)
                .is_none_or(|prev| space.created_at > prev.created_at);
            if replace {
                latest_by_coord.insert(space.coordinate.clone(), space);
            }
        }
    }

    let open_spaces: Vec<MeetingSpace> = latest_by_coord
        .into_values()
        .filter(|s| s.status == RoomStatus::Open && !s.service_url.trim().is_empty())
        .collect();

    // Lightweight kind-10312 presence probe for active rooms (10-minute window)
    let mut presence_sets: HashMap<String, HashSet<String>> = HashMap::new();
    if !open_spaces.is_empty() {
        let coords: Vec<String> = open_spaces.iter().map(|s| s.coordinate.clone()).collect();
        let presence_filter = Filter::new()
            .kind(Kind::Custom(10312))
            .custom_tags(SingleLetterTag::LOWERCASE_A, coords)
            .since(Timestamp::from(now.saturating_sub(10 * 60)))
            .limit(250);
        if let Ok(p_events) = crate::stores::nostr_client::fetch_nest_events(
            presence_filter,
            std::time::Duration::from_secs(5),
        )
        .await
        {
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            for ev in p_events {
                if let Ok(pres) = parse_room_presence(&ev)
                    && !pres.room_coordinate.is_empty()
                {
                    presence_sets
                        .entry(pres.room_coordinate)
                        .or_default()
                        .insert(pres.pubkey.to_ascii_lowercase());
                }
            }
        }
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
    }

    let presence_counts: HashMap<String, usize> = presence_sets
        .into_iter()
        .map(|(coord, set)| (coord, set.len()))
        .collect();

    record_observed_live_nests(&open_spaces, &presence_counts);

    let stale_limit = nostrblue_protocol::nips::nip53::LIVE_STREAM_STALE_SECS;
    let mut active: Vec<FollowingLiveNest> = open_spaces
        .into_iter()
        .filter_map(|space| {
            let count = presence_counts.get(&space.coordinate).copied().unwrap_or(0);
            if count == 0 && now.saturating_sub(space.created_at) > stale_limit * 2 {
                return None;
            }
            Some(FollowingLiveNest {
                participant_count: if count > 0 { Some(count as u64) } else { None },
                space,
            })
        })
        .collect();

    active.sort_compact_by(|a, b| {
        b.participant_count
            .unwrap_or(0)
            .cmp(&a.participant_count.unwrap_or(0))
            .then_with(|| b.space.created_at.cmp(&a.space.created_at))
    });
    active.truncate(10);

    commit_following_live_nests_if_current(session_gen, active);
}

/// O(1) reactive lookup for a stream URL's cached HLS liveness verdict.
pub fn get_liveness_tracked(url: &str) -> StreamLivenessVerdict {
    let key = url.trim().to_string();
    if key.is_empty() {
        return StreamLivenessVerdict::Unknown;
    }
    let now = crate::platform::timestamp::now_secs();
    STREAM_LIVENESS
        .resolve()
        .get_tracked(&key)
        .filter(|e| now.saturating_sub(e.checked_at_secs) <= LIVENESS_TTL_SECS)
        .map(|e| e.verdict)
        .unwrap_or(StreamLivenessVerdict::Unknown)
}

/// Non-reactive peek for a stream URL's cached HLS liveness verdict (safe for sorting).
pub fn peek_liveness(url: &str) -> StreamLivenessVerdict {
    let key = url.trim();
    if key.is_empty() {
        return StreamLivenessVerdict::Unknown;
    }
    let now = crate::platform::timestamp::now_secs();
    STREAM_LIVENESS
        .resolve()
        .peek_entry(&key.to_string())
        .filter(|e| now.saturating_sub(e.checked_at_secs) <= LIVENESS_TTL_SECS)
        .map(|e| e.verdict)
        .unwrap_or(StreamLivenessVerdict::Unknown)
}

/// Clear a cached `Offline` verdict so reopening a stream retries immediately.
pub fn reset_liveness_if_offline(url: &str) {
    let key = url.trim().to_string();
    if key.is_empty() {
        return;
    }
    let map = STREAM_LIVENESS.resolve();
    if map
        .peek_entry(&key)
        .is_some_and(|e| e.verdict == StreamLivenessVerdict::Offline)
    {
        map.remove_entry(&key);
    }
}

/// Classify an HLS manifest HTTP status + body into a conservative liveness verdict.
pub fn classify_probe_response(status_code: u16, is_hls: bool, body_prefix: &str) -> StreamLivenessVerdict {
    if status_code == 404 || status_code == 410 || status_code >= 500 {
        return StreamLivenessVerdict::Offline;
    }
    if !(200..=299).contains(&status_code) {
        return StreamLivenessVerdict::Unknown;
    }
    if !is_hls {
        return StreamLivenessVerdict::Online;
    }
    let trimmed = body_prefix.trim_start();
    if !trimmed.starts_with("#EXTM3U") {
        // An HTML error page or empty response served as 200 for an .m3u8 URL
        // indicates the live manifest is not currently active.
        return StreamLivenessVerdict::Offline;
    }
    if trimmed.contains("#EXT-X-ENDLIST") {
        return StreamLivenessVerdict::Offline;
    }
    StreamLivenessVerdict::Online
}

/// Spawn a non-blocking, proxy-safe, 5-minute-cached HLS manifest liveness probe.
///
/// Conservative policy:
/// - Skips completely when native SOCKS5/Tor full proxy is active (fail-closed).
/// - Skips SSRF/non-public URLs on native targets.
/// - Treats CORS / transport / timeout errors as `Unknown` (keeps stream as live).
/// - Only marks `Offline` on explicit HTTP 404/410/5xx or an ended/non-manifest `.m3u8` response.
pub fn schedule_liveness_probe(url: String) {
    let trimmed = url.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") {
        // Non-HTTP(S) transports (e.g. `moq://`) are not probeable via HTTP/HLS.
        return;
    }
    if crate::platform::http::is_full_proxy_active() {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    if STREAM_LIVENESS
        .resolve()
        .peek_entry(&trimmed)
        .is_some_and(|e| now.saturating_sub(e.checked_at_secs) <= LIVENESS_TTL_SECS)
    {
        return;
    }
    let Some(guard) = InFlightProbeGuard::try_acquire(trimmed) else {
        return;
    };
    let is_hls = lower.contains(".m3u8");
    spawn(async move {
        let verdict = run_liveness_probe(guard.url(), is_hls).await;
        let checked_at = crate::platform::timestamp::now_secs();
        STREAM_LIVENESS.resolve().insert_entry(
            guard.url().to_string(),
            StreamLivenessEntry {
                verdict,
                checked_at_secs: checked_at,
            },
        );
        drop(guard);
    });
}

async fn run_liveness_probe(url: &str, is_hls: bool) -> StreamLivenessVerdict {
    if crate::platform::http::validate_outbound_url(url, false).is_err() {
        return StreamLivenessVerdict::Unknown;
    }
    let client = match crate::platform::http::http_client() {
        Ok(c) => c,
        Err(_) => return StreamLivenessVerdict::Unknown,
    };
    let req = if is_hls {
        client.get(url)
    } else {
        client.head(url)
    };
    let resp = match crate::platform::http::send_with_timeout(req, "live_liveness_probe").await {
        Ok(r) => r,
        Err(_) => return StreamLivenessVerdict::Unknown,
    };
    let code = resp.status().as_u16();
    if !is_hls || !(200..=299).contains(&code) {
        return classify_probe_response(code, is_hls, "");
    }
    let body = crate::platform::http::read_response_text_bounded(resp, PROBE_MAX_BYTES)
        .await
        .unwrap_or_default();
    classify_probe_response(code, true, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_probe_response_conservative_policy() {
        assert_eq!(
            classify_probe_response(200, true, "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\nseg1.ts"),
            StreamLivenessVerdict::Online
        );
        assert_eq!(
            classify_probe_response(200, true, "#EXTM3U\n#EXTINF:2.0,\nseg1.ts\n#EXT-X-ENDLIST"),
            StreamLivenessVerdict::Offline
        );
        assert_eq!(
            classify_probe_response(200, true, "<html><body>Not Found</body></html>"),
            StreamLivenessVerdict::Offline
        );
        assert_eq!(classify_probe_response(404, true, ""), StreamLivenessVerdict::Offline);
        assert_eq!(classify_probe_response(410, true, ""), StreamLivenessVerdict::Offline);
        assert_eq!(classify_probe_response(503, true, ""), StreamLivenessVerdict::Offline);
        // Auth/rate-limit codes stay Unknown rather than falsely marking Offline
        assert_eq!(classify_probe_response(403, true, ""), StreamLivenessVerdict::Unknown);
        assert_eq!(classify_probe_response(429, true, ""), StreamLivenessVerdict::Unknown);
        assert_eq!(classify_probe_response(200, false, ""), StreamLivenessVerdict::Online);
    }

    #[test]
    fn test_session_generation_guard_blocks_stale_following_nests_and_streams_writes() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        reset_account_state();
        let keys = Keys::generate();
        let nest_ev = EventBuilder::new(Kind::Custom(30312), "")
            .tags(vec![
                Tag::identifier("nest-1"),
                Tag::custom("title", ["Audio Room"]),
                Tag::custom("status", ["open"]),
                Tag::custom("streaming", ["https://moq.example.com:4443"]),
            ])
            .finalize(&keys)
            .unwrap();
        let space = parse_meeting_space(&nest_ev).expect("valid meeting space");
        let sample_nest = FollowingLiveNest {
            space,
            participant_count: Some(3),
        };
        let sample_stream = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("stream-1"),
                Tag::custom("status", ["live"]),
                Tag::custom("streaming", ["https://cdn.example.com/live.m3u8"]),
            ])
            .finalize(&keys)
            .unwrap();

        let current_gen = crate::stores::auth_store::session_generation();
        let stale_gen = current_gen.wrapping_add(1);

        // Stale generation writes must be suppressed (neither data nor *_LOADED mutates).
        assert!(!commit_following_live_nests_if_current(
            stale_gen,
            vec![sample_nest.clone()],
        ));
        assert!(FOLLOWING_LIVE_NESTS.peek().is_empty());
        assert!(!*FOLLOWING_LIVE_NESTS_LOADED.peek());

        assert!(!commit_following_live_streams_if_current(
            stale_gen,
            vec![sample_stream.clone()],
        ));
        assert!(FOLLOWING_LIVE_STREAMS.peek().is_empty());
        assert!(!*FOLLOWING_LIVE_LOADED.peek());

        // Matching generation writes succeed.
        assert!(commit_following_live_nests_if_current(
            current_gen,
            vec![sample_nest],
        ));
        assert_eq!(FOLLOWING_LIVE_NESTS.peek().len(), 1);
        assert!(*FOLLOWING_LIVE_NESTS_LOADED.peek());

        assert!(commit_following_live_streams_if_current(
            current_gen,
            vec![sample_stream],
        ));
        assert_eq!(FOLLOWING_LIVE_STREAMS.peek().len(), 1);
        assert!(*FOLLOWING_LIVE_LOADED.peek());

        reset_account_state();
    }

    #[test]
    fn test_inflight_probe_guard_releases_slots_on_cancel_beyond_cap() {
        use std::future::Future;
        use std::pin::pin;
        use std::task::{Context, Poll, Waker};

        // Simulate 20 component-scoped probe futures cancelled before completion (exceeding cap 12).
        for i in 0..20usize {
            let url = format!("https://stream.example.com/cancel-test-{i}/live.m3u8");
            let guard = InFlightProbeGuard::try_acquire(url.clone())
                .expect("guard should acquire after prior cancelled probes dropped");
            {
                let inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
                assert!(inflight.contains(&url));
            }
            {
                let mut fut = pin!(async move {
                    let _guard = guard;
                    std::future::pending::<()>().await;
                });
                let mut cx = Context::from_waker(Waker::noop());
                assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
            }
            let inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                !inflight.contains(&url),
                "dropped probe future must release IN_FLIGHT_PROBES slot"
            );
        }

        // Cap still holds while probes are active and recovers immediately on drop.
        let mut active_guards = Vec::new();
        for i in 0..MAX_IN_FLIGHT_PROBES {
            let url = format!("https://stream.example.com/cap-test-{i}/live.m3u8");
            active_guards.push(
                InFlightProbeGuard::try_acquire(url)
                    .expect("slot within MAX_IN_FLIGHT_PROBES should succeed"),
            );
        }
        assert!(
            InFlightProbeGuard::try_acquire(
                "https://stream.example.com/cap-overflow/live.m3u8".to_string()
            )
            .is_none()
        );
        active_guards.pop();
        let recovered = InFlightProbeGuard::try_acquire(
            "https://stream.example.com/cap-recovered/live.m3u8".to_string(),
        );
        assert!(recovered.is_some());
        drop(recovered);
        drop(active_guards);
    }

    #[test]
    fn test_newer_live_event_invalidates_offline_liveness_cache_and_indexes_moq() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let keys = Keys::generate();
        let hls_url = "https://cdn.example.com/reconnect/live.m3u8".to_string();
        let checked_at = 10_000u64;
        let now = 10_050u64;

        STREAM_LIVENESS.resolve().insert_entry(
            hls_url.clone(),
            StreamLivenessEntry {
                verdict: StreamLivenessVerdict::Offline,
                checked_at_secs: checked_at,
            },
        );

        let build_stream = |status: &str, url: &str, created_at: u64| {
            EventBuilder::new(Kind::LiveEvent, "")
                .tags(vec![
                    Tag::identifier("reconnect-stream"),
                    Tag::custom("status", [status]),
                    Tag::custom("streaming", [url]),
                ])
                .custom_created_at(Timestamp::from(created_at))
                .finalize(&keys)
                .unwrap()
        };

        // Older or equal `status=live` event must NOT clear the Offline verdict.
        let older_live = build_stream("live", &hls_url, checked_at - 10);
        let equal_live = build_stream("live", &hls_url, checked_at);
        record_observed_live_streams_at(&[older_live, equal_live], now);
        assert_eq!(
            STREAM_LIVENESS
                .resolve()
                .peek_entry(&hls_url)
                .map(|e| e.verdict),
            Some(StreamLivenessVerdict::Offline)
        );

        // Newer `status=ended` event must NOT clear the Offline verdict.
        let newer_ended = build_stream("ended", &hls_url, checked_at + 20);
        record_observed_live_streams_at(&[newer_ended], now);
        assert_eq!(
            STREAM_LIVENESS
                .resolve()
                .peek_entry(&hls_url)
                .map(|e| e.verdict),
            Some(StreamLivenessVerdict::Offline)
        );

        // Newer `status=live` event (`created_at > checked_at_secs`) invalidates stale Offline!
        let reconnected_live = build_stream("live", &hls_url, checked_at + 30);
        record_observed_live_streams_at(&[reconnected_live], now);
        assert!(
            STREAM_LIVENESS.resolve().peek_entry(&hls_url).is_none(),
            "newer status=live event must evict stale Offline liveness entry"
        );

        // Healthy `Online` entries are preserved when newer `status=live` updates arrive.
        STREAM_LIVENESS.resolve().insert_entry(
            hls_url.clone(),
            StreamLivenessEntry {
                verdict: StreamLivenessVerdict::Online,
                checked_at_secs: checked_at,
            },
        );
        let heartbeat_live = build_stream("live", &hls_url, checked_at + 40);
        record_observed_live_streams_at(&[heartbeat_live], now);
        assert_eq!(
            STREAM_LIVENESS
                .resolve()
                .peek_entry(&hls_url)
                .map(|e| e.verdict),
            Some(StreamLivenessVerdict::Online)
        );

        // `moq://`-only live stream is indexed into `LIVE_NOW_BY_HOST`.
        let moq_keys = Keys::generate();
        let moq_ev = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("moq-live"),
                Tag::custom("status", ["live"]),
                Tag::custom("streaming", ["moq://moq.example.com:4443/live/room1"]),
            ])
            .custom_created_at(Timestamp::from(now - 5))
            .finalize(&moq_keys)
            .unwrap();
        record_observed_live_streams_at(&[moq_ev], now);
        let host_entry = LIVE_NOW_BY_HOST
            .resolve()
            .peek_entry(&moq_keys.public_key().to_hex());
        assert!(
            host_entry.is_some(),
            "moq:// live stream must populate LIVE_NOW_BY_HOST"
        );
    }

    #[test]
    fn test_select_playable_streaming_urls_prefers_http_over_moq_and_detects_moq_only() {
        let mixed = vec![
            "moq://moq.example.com:4443/live/room1".to_string(),
            "https://cdn.example.com/stream.mp4".to_string(),
            "https://cdn.example.com/live.m3u8".to_string(),
        ];
        let (primary, fallbacks, moq) = select_playable_streaming_urls(&mixed);
        assert_eq!(
            primary.as_deref(),
            Some("https://cdn.example.com/live.m3u8")
        );
        assert_eq!(fallbacks, vec!["https://cdn.example.com/stream.mp4"]);
        assert_eq!(
            moq.as_deref(),
            Some("moq://moq.example.com:4443/live/room1")
        );

        let moq_only = vec!["moq://moq.example.com:4443/live/only".to_string()];
        let (p2, fb2, moq2) = select_playable_streaming_urls(&moq_only);
        assert!(p2.is_none());
        assert!(fb2.is_empty());
        assert_eq!(
            moq2.as_deref(),
            Some("moq://moq.example.com:4443/live/only")
        );
        assert!(is_moq_stream_url("MOQ://relay.example.com/live"));
        assert!(!is_http_playable_stream_url("moq://relay.example.com/live"));
    }
}
