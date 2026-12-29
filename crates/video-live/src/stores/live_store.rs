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

/// Reset account-scoped live stream & live audio room state on logout.
pub fn reset_account_state() {
    *FOLLOWING_LIVE_STREAMS.write() = Vec::new();
    *FOLLOWING_LIVE_LOADED.write() = false;
    *FOLLOWING_LIVE_NESTS.write() = Vec::new();
    *FOLLOWING_LIVE_NESTS_LOADED.write() = false;
    *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.write() = false;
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
    let store = LIVE_MINI_PLAYER.resolve();
    store.active().set(false);
    store.stream_url().set(String::new());
    store.coordinate().set(String::new());
    store.naddr().set(String::new());
    *nostrblue_core::lifecycle::LIVE_MINI_PLAYER_ACTIVE.write() = false;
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

/// Index observed kind-30311 events into `LIVE_NOW_BY_HOST` and `event_cache::ADDRESSABLES`.
pub fn record_observed_live_streams(events: &[Event]) {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let now = crate::platform::timestamp::now_secs();
    let mut host_map = LIVE_NOW_BY_HOST.resolve();
    for ev in events {
        crate::stores::event_cache::ingest_event(ev);
        let Some(parsed) = parse_live_stream(ev) else {
            continue;
        };
        record_parsed_host_presence(&mut host_map, &parsed, now);
    }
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
    let Some(pubkey_str) = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone() else {
        *FOLLOWING_LIVE_NESTS.write() = Vec::new();
        *FOLLOWING_LIVE_NESTS_LOADED.write() = true;
        return;
    };

    let contacts = match crate::stores::nostr_client::fetch_contacts(pubkey_str).await {
        Ok(c) if !c.is_empty() => c,
        _ => {
            *FOLLOWING_LIVE_NESTS.write() = Vec::new();
            *FOLLOWING_LIVE_NESTS_LOADED.write() = true;
            return;
        }
    };

    let author_pks: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if author_pks.is_empty() {
        *FOLLOWING_LIVE_NESTS.write() = Vec::new();
        *FOLLOWING_LIVE_NESTS_LOADED.write() = true;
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

    *FOLLOWING_LIVE_NESTS.write() = active;
    *FOLLOWING_LIVE_NESTS_LOADED.write() = true;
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
    {
        let mut inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
        if inflight.len() >= 12 || !inflight.insert(trimmed.clone()) {
            return;
        }
    }
    let is_hls = trimmed.to_ascii_lowercase().contains(".m3u8");
    spawn(async move {
        let verdict = run_liveness_probe(&trimmed, is_hls).await;
        let checked_at = crate::platform::timestamp::now_secs();
        STREAM_LIVENESS.resolve().insert_entry(
            trimmed.clone(),
            StreamLivenessEntry {
                verdict,
                checked_at_secs: checked_at,
            },
        );
        let mut inflight = IN_FLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
        inflight.remove(&trimmed);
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
}
