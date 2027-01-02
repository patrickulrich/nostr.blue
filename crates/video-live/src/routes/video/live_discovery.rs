//! Coordinated NIP-53 live-stream discovery engine.
//!
//! - Single-pass concurrent fetch across connected READ relays, the persistent
//!   GOSSIP-only Livelier specialty bridge relay, and followed-author outbox
//!   (`authors` + `#p` hosted streams + recent kind-1311 friend chat activity).
//! - Applies effective NIP-53 status filtering (1hr stale-live & 8hr stale-planned),
//!   proxy-safe HLS liveness ranking, and O(1) `event_cache` + `live_store` ingestion.

use nostrblue_protocol::CompactSortExt;
use crate::stores::{auth_store, live_store, nostr_client};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag, Timestamp};
use nostrblue_protocol::nips::nip53::{
    live_stream_rank_tier, parse_live_stream, LiveStatus,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const FOLLOWING_FETCH_LIMIT: usize = 100;
const GLOBAL_FETCH_LIMIT: usize = 60;
const TAG_FETCH_LIMIT: usize = 50;
/// Lookback window on the general pool for the "Live" tab so old ended events
/// do not starve active broadcasts during pagination.
const POOL_LIVE_WINDOW_SECS: u64 = 6 * 3600;
/// Lookback window for recent kind-1311 messages from followed users to compute
/// "friends chatting/watching" social proof.
const FRIEND_CHAT_WINDOW_SECS: u64 = 6 * 3600;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LiveStreamStatusFilter {
    #[default]
    Live,
    Upcoming,
    Replays,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LiveStreamSortOrder {
    #[default]
    Recommended,
    MostViewers,
    RecentlyStarted,
}

/// Result of one coordinated `/videos/live` directory page fetch.
#[derive(Clone, Debug)]
pub struct LiveDirectoryPage {
    pub global_events: Vec<Event>,
    pub following_events: Vec<Event>,
    pub friends_by_coord: HashMap<String, Vec<String>>,
    pub next_until: Option<u64>,
    pub hit_limit: bool,
    pub has_following_section: bool,
}

/// Instant local-DB paint for `/videos/live` or `/videos/live/tag/:tag`.
pub async fn load_local_db_live_streams(
    status: LiveStreamStatusFilter,
    tag: Option<&str>,
) -> Vec<Event> {
    let mut filter = Filter::new().kind(Kind::LiveEvent).limit(GLOBAL_FETCH_LIMIT);
    if let Some(t) = tag {
        filter = filter.custom_tag(SingleLetterTag::LOWERCASE_T, t.to_ascii_lowercase());
    }
    let raw = nostr_client::query_db(filter).await.unwrap_or_default();
    let (deduped, _, _) = merge_live_events(raw, Vec::new(), GLOBAL_FETCH_LIMIT);
    let now = crate::platform::timestamp::now_secs();
    let mut filtered = filter_live_streams_by_status_at(deduped, status, now);
    sort_live_streams(&mut filtered, LiveStreamSortOrder::Recommended, &HashMap::new(), now);
    filtered
}

/// Single coordinated fetch for `/videos/live` (eliminates duplicate global + Livelier REQs
/// between Following and Global sections).
pub async fn load_live_directory_page(
    until: Option<u64>,
    status: LiveStreamStatusFilter,
) -> Result<LiveDirectoryPage, String> {
    crate::stores::video_store::ensure_video_live_reset_hook_registered();
    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    // Capture session generation and peek active pubkey before any `.await` so
    // an account switch or logout while contacts/relays are in flight never
    // overwrites `FOLLOWING_LIVE_STREAMS` / `FOLLOWING_LIVE_LOADED`.
    let session_gen = auth_store::session_generation();
    let pubkey_opt = auth_store::AUTH_STATE.peek().pubkey.clone();
    let followed_opt: Option<(HashSet<String>, Vec<PublicKey>)> =
        if let Some(pubkey_str) = pubkey_opt {
            match nostr_client::fetch_contacts(pubkey_str).await {
                Ok(contacts) if !contacts.is_empty() && auth_store::session_current(session_gen) => {
                    let set = parse_followed_pubkeys(&contacts);
                    let pks: Vec<PublicKey> = contacts
                        .iter()
                        .filter_map(|c| PublicKey::parse(c).ok())
                        .collect();
                    if set.is_empty() || pks.is_empty() {
                        None
                    } else {
                        Some((set, pks))
                    }
                }
                Ok(_) => None,
                Err(e) => {
                    log::warn!("Live discovery: failed to load contacts ({e}); showing global only");
                    None
                }
            }
        } else {
            None
        };

    // Build following arm (authors + #p hosted streams + recent kind-1311 friend chat activity)
    let following_arm = async {
        let Some((_, ref author_pks)) = followed_opt else {
            return (Vec::<Event>::new(), Vec::<Event>::new());
        };
        let mut by_author = Filter::new()
            .kind(Kind::LiveEvent)
            .authors(author_pks.clone())
            .limit(FOLLOWING_FETCH_LIMIT);
        let mut by_p_tag = Filter::new()
            .kind(Kind::LiveEvent)
            .pubkeys(author_pks.clone())
            .limit(FOLLOWING_FETCH_LIMIT);
        if let Some(until_ts) = until {
            by_author = by_author.until(Timestamp::from(until_ts));
            by_p_tag = by_p_tag.until(Timestamp::from(until_ts));
        }
        let mut filters = vec![by_author, by_p_tag];
        if until.is_none() {
            let now = crate::platform::timestamp::now_secs();
            filters.push(
                Filter::new()
                    .kind(Kind::LiveEventMessage)
                    .authors(author_pks.clone())
                    .since(Timestamp::from(now.saturating_sub(FRIEND_CHAT_WINDOW_SECS)))
                    .limit(100),
            );
        }
        let fetched = nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(filters),
            nostr_client::FetchProfile::Std,
        )
        .await
        .unwrap_or_default();

        let mut streams = Vec::new();
        let mut chats = Vec::new();
        for ev in fetched {
            if ev.kind == Kind::LiveEvent {
                streams.push(ev);
            } else if ev.kind == Kind::LiveEventMessage {
                chats.push(ev);
            }
        }
        (streams, chats)
    };

    let global_arm = stream_live_events(until, status, GLOBAL_FETCH_LIMIT, GLOBAL_FETCH_LIMIT);

    let ((following_raw, friend_chats), global_res) = futures::join!(following_arm, global_arm);
    let (global_merged, next_until, hit_limit) = global_res?;

    // Index all raw observed kind-30311 streams into event_cache::ADDRESSABLES & LIVE_NOW_BY_HOST
    let mut all_observed = global_merged.clone();
    all_observed.extend(following_raw.iter().cloned());
    live_store::record_observed_live_streams(&all_observed);

    let now = crate::platform::timestamp::now_secs();

    let session_still_current = auth_store::session_current(session_gen);
    let active_followed = if session_still_current {
        followed_opt.as_ref()
    } else {
        None
    };

    // Build friend-watching map from kind-1311 chat authors + followed participants
    let mut friends_by_coord: HashMap<String, Vec<String>> = HashMap::new();
    if let Some((followed_set, _)) = active_followed {
        for chat in &friend_chats {
            let pk = chat.pubkey.to_hex();
            if !followed_set.contains(&pk) {
                continue;
            }
            if let Some(coord) = chat.tags.iter().find_map(|t| {
                let s = t.as_slice();
                if s.first().map(|v| v.as_str()) == Some("a") {
                    let c = s.get(1)?.trim();
                    if c.starts_with("30311:") {
                        return Some(c.to_string());
                    }
                }
                None
            }) {
                let entry = friends_by_coord.entry(coord).or_default();
                if !entry.contains(&pk) && entry.len() < 8 {
                    entry.push(pk);
                }
            }
        }
        for ev in &all_observed {
            if let Some(parsed) = parse_live_stream(ev) {
                let host = parsed.primary_author_pubkey();
                for p in &parsed.participants {
                    if !p.pubkey.eq_ignore_ascii_case(host) && followed_set.contains(&p.pubkey) {
                        let entry = friends_by_coord.entry(parsed.coordinate.clone()).or_default();
                        if !entry.contains(&p.pubkey) && entry.len() < 8 {
                            entry.push(p.pubkey.clone());
                        }
                    }
                }
            }
        }
    }

    let (has_following_section, following_events) = if let Some((followed_set, _)) = active_followed {
        let global_matching: Vec<Event> = global_merged
            .iter()
            .filter(|ev| {
                stream_matches_following(ev, followed_set)
                    || parse_live_stream(ev)
                        .is_some_and(|p| friends_by_coord.contains_key(&p.coordinate))
            })
            .cloned()
            .collect();
        let (merged_following, _, _) =
            merge_live_events(following_raw, global_matching, FOLLOWING_FETCH_LIMIT);
        let mut filtered = filter_live_streams_by_status_at(merged_following, status, now);
        sort_live_streams(&mut filtered, LiveStreamSortOrder::Recommended, &friends_by_coord, now);
        if until.is_none() && status == LiveStreamStatusFilter::Live {
            live_store::commit_following_live_streams_if_current(session_gen, filtered.clone());
        }
        (true, filtered)
    } else {
        (false, Vec::new())
    };

    let mut global_events = filter_live_streams_by_status_at(global_merged, status, now);
    sort_live_streams(&mut global_events, LiveStreamSortOrder::Recommended, &friends_by_coord, now);

    Ok(LiveDirectoryPage {
        global_events,
        following_events,
        friends_by_coord,
        next_until,
        hit_limit,
        has_following_section,
    })
}

/// Load global live streams (including Livelier specialty bridge relay).
pub async fn load_global_live_streams(
    until: Option<u64>,
    status: LiveStreamStatusFilter,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let (events, next_until, hit_limit) =
        stream_live_events(until, status, GLOBAL_FETCH_LIMIT, GLOBAL_FETCH_LIMIT).await?;
    live_store::record_observed_live_streams(&events);
    let now = crate::platform::timestamp::now_secs();
    let mut filtered = filter_live_streams_by_status_at(events, status, now);
    sort_live_streams(&mut filtered, LiveStreamSortOrder::Recommended, &HashMap::new(), now);
    Ok((filtered, next_until, hit_limit))
}

/// Load one page of live streams tagged `#tag` across BOTH connected READ relays
/// AND the persistent Livelier specialty bridge relay.
pub async fn load_live_streams_by_tag(
    tag: &str,
    until: Option<u64>,
    status: LiveStreamStatusFilter,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let normalized = tag.trim().trim_start_matches('#').to_ascii_lowercase();
    let mut filter = Filter::new()
        .kind(Kind::LiveEvent)
        .custom_tag(SingleLetterTag::LOWERCASE_T, normalized)
        .limit(TAG_FETCH_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }

    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let livelier_opt =
        crate::stores::relay::specialty::ensure_livestream_relays_connected(&client).await;

    let pool_arm = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
    let livelier_arm = async {
        let Some(url_str) = livelier_opt else {
            return Vec::new();
        };
        let Ok(url) = nostr::types::url::RelayUrl::parse(&url_str) else {
            return Vec::new();
        };
        match nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(url, vec![filter])]),
            nostr_client::FetchProfile::Std,
        )
        .await
        {
            Ok(events) => events.into_iter().collect(),
            Err(e) => {
                log::warn!("Livelier tag fetch failed (continuing with pool): {e}");
                Vec::new()
            }
        }
    };

    let (pool_res, livelier_events) = futures::join!(pool_arm, livelier_arm);
    let pool_events = match pool_res {
        Ok(events) => events,
        Err(e) if !livelier_events.is_empty() => {
            log::warn!("Pool tag fetch failed, using Livelier events: {e}");
            Vec::new()
        }
        Err(e) => return Err(format!("Failed to fetch streams: {e}")),
    };

    let (merged, next_until, hit_limit) =
        merge_live_events(pool_events, livelier_events, TAG_FETCH_LIMIT);
    live_store::record_observed_live_streams(&merged);
    let now = crate::platform::timestamp::now_secs();
    let mut filtered = filter_live_streams_by_status_at(merged, status, now);
    sort_live_streams(&mut filtered, LiveStreamSortOrder::Recommended, &HashMap::new(), now);
    Ok((filtered, next_until, hit_limit))
}

/// Filter live stream events by effective NIP-53 status on the sanctioned clock.
pub fn filter_live_streams_by_status(
    events: Vec<Event>,
    status: LiveStreamStatusFilter,
) -> Vec<Event> {
    let now = crate::platform::timestamp::now_secs();
    filter_live_streams_by_status_at(events, status, now)
}

/// Deterministic variant of [`filter_live_streams_by_status`] for tests and batch ranking.
pub fn filter_live_streams_by_status_at(
    events: Vec<Event>,
    status: LiveStreamStatusFilter,
    now_secs: u64,
) -> Vec<Event> {
    events
        .into_iter()
        .filter(|event| {
            let Some(parsed) = parse_live_stream(event) else {
                return false;
            };
            let effective = parsed.effective_status(now_secs);
            match status {
                LiveStreamStatusFilter::All => true,
                LiveStreamStatusFilter::Live => {
                    effective == LiveStatus::Live && parsed.streaming_url.is_some()
                }
                LiveStreamStatusFilter::Upcoming => effective == LiveStatus::Planned,
                LiveStreamStatusFilter::Replays => {
                    effective == LiveStatus::Ended && parsed.has_replay()
                }
            }
        })
        .collect()
}

/// Snapshot-stable multi-factor sorting for live stream grids.
///
/// Snapshots `rank_tier` (including cached HLS liveness) once per event before sorting
/// so background probe updates never violate Rust's total-order sort contract.
pub fn sort_live_streams(
    events: &mut [Event],
    order: LiveStreamSortOrder,
    friends_by_coord: &HashMap<String, Vec<String>>,
    now_secs: u64,
) {
    let mut keyed: Vec<(u8, usize, u64, u64, String)> = Vec::with_capacity(events.len());
    let mut keys_by_id: HashMap<nostr::event::EventId, (u8, usize, u64, u64)> =
        HashMap::with_capacity(events.len());

    for ev in events.iter() {
        let (tier, friends, viewers, ts) = if let Some(parsed) = parse_live_stream(ev) {
            let liveness = parsed
                .streaming_url
                .as_deref()
                .map(live_store::peek_liveness)
                .unwrap_or_default();
            let tier = live_stream_rank_tier(&parsed, liveness, now_secs);
            let friends = friends_by_coord
                .get(&parsed.coordinate)
                .map(|v| v.len())
                .unwrap_or(0);
            let viewers = parsed.current_participants.unwrap_or(0);
            let ts = parsed.starts.unwrap_or(parsed.created_at);
            (tier, friends, viewers, ts)
        } else {
            (0, 0, 0, ev.created_at.as_secs())
        };
        keyed.push((tier, friends, viewers, ts, ev.id.to_hex()));
        keys_by_id.insert(ev.id, (tier, friends, viewers, ts));
    }
    let _ = keyed;

    events.sort_compact_by(|a, b| {
        let (ta, fa, va, tsa) = keys_by_id.get(&a.id).copied().unwrap_or((0, 0, 0, 0));
        let (tb, fb, vb, tsb) = keys_by_id.get(&b.id).copied().unwrap_or((0, 0, 0, 0));
        let ord = match order {
            LiveStreamSortOrder::Recommended => tb
                .cmp(&ta)
                .then_with(|| fb.cmp(&fa))
                .then_with(|| vb.cmp(&va))
                .then_with(|| tsb.cmp(&tsa)),
            LiveStreamSortOrder::MostViewers => tb
                .cmp(&ta)
                .then_with(|| vb.cmp(&va))
                .then_with(|| fb.cmp(&fa))
                .then_with(|| tsb.cmp(&tsa)),
            LiveStreamSortOrder::RecentlyStarted => tb
                .cmp(&ta)
                .then_with(|| tsb.cmp(&tsa))
                .then_with(|| vb.cmp(&va)),
        };
        ord.then_with(|| b.id.cmp(&a.id))
    });
}

pub fn stream_matches_following(event: &Event, followed_pubkeys: &HashSet<String>) -> bool {
    if followed_pubkeys.contains(&event.pubkey.to_string()) {
        return true;
    }

    event.tags.iter().any(|tag| {
        let tag_vec = tag.as_slice();
        tag_vec.first().map(|s| s.as_str()) == Some("p")
            && tag_vec
                .get(1)
                .map(|creator_pk| followed_pubkeys.contains(creator_pk))
                == Some(true)
    })
}

fn parse_followed_pubkeys(contacts: &[String]) -> HashSet<String> {
    contacts
        .iter()
        .filter_map(|contact| PublicKey::parse(contact).ok().map(|pk| pk.to_string()))
        .collect()
}

async fn stream_live_events(
    until: Option<u64>,
    status: LiveStreamStatusFilter,
    limit: usize,
    hit_limit_threshold: usize,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let mut pool_filter = Filter::new().kind(Kind::LiveEvent).limit(limit);
    let mut livelier_filter = Filter::new().kind(Kind::LiveEvent).limit(limit);

    if let Some(until_ts) = until {
        pool_filter = pool_filter.until(Timestamp::from(until_ts));
        livelier_filter = livelier_filter.until(Timestamp::from(until_ts));
    } else if status == LiveStreamStatusFilter::Live {
        // Bound page 1 on the general READ pool to recent hours so ended historical
        // events do not crowd out active broadcasts; keep Livelier unclipped since it
        // is a dedicated livestream bridge relay.
        let now = crate::platform::timestamp::now_secs();
        pool_filter = pool_filter.since(Timestamp::from(now.saturating_sub(POOL_LIVE_WINDOW_SECS)));
    }

    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    // Ensure the persistent GOSSIP-only Livelier bridge relay is in the pool and connecting.
    let livelier_opt =
        crate::stores::relay::specialty::ensure_livestream_relays_connected(&client).await;

    let mut pool_events = Vec::new();
    let pool_arm = nostr_client::stream_events_immediate(
        pool_filter,
        Duration::from_secs(10),
        |event| {
            pool_events.push(event);
        },
    );

    let livelier_arm = async {
        let Some(url_str) = livelier_opt else {
            return Ok(Vec::new());
        };
        let livelier_url = nostr::types::url::RelayUrl::parse(&url_str)
            .map_err(|e| format!("Invalid Livelier relay URL: {e}"))?;
        let livelier_status = client
            .relay(livelier_url.clone())
            .await
            .ok()
            .flatten()
            .map(|r| format!("{:?}", r.status()))
            .unwrap_or_else(|| "NotInPool".to_string());
        log::debug!("Livelier bridge fetch starting; relay status: {livelier_status}");
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(vec![(livelier_url, vec![livelier_filter])]),
            nostr_client::FetchProfile::Std,
        )
        .await
        .map(|events| events.into_iter().collect::<Vec<Event>>())
        .map_err(|e| e.to_string())
    };

    let (pool_result, livelier_result) = futures::join!(pool_arm, livelier_arm);

    let livelier_events = match livelier_result {
        Ok(events) => {
            log::info!("Livelier bridge fetch: {} live events", events.len());
            events
        }
        Err(e) => {
            log::warn!("Livelier bridge fetch failed (continuing with pool events): {e}");
            Vec::new()
        }
    };

    if let Err(e) = pool_result
        && livelier_events.is_empty()
    {
        return Err(format!("Failed to fetch streams: {e}"));
    }

    Ok(merge_live_events(pool_events, livelier_events, hit_limit_threshold))
}

/// Merge pool-streamed and Livelier-bridged 30311 events.
///
/// Dedup stages (in order):
/// 1. By event id — the same event may arrive from both arms.
/// 2. Sort newest-first, snapshot the pagination cursor (`next_until`) from
///    the oldest *pre-dedup* event so coordinate dedup can't move the cursor
///    up and force the next page to refetch overlap.
/// 3. By coordinate — 30311 is addressable and the bridge revises events
///    frequently; keep only the newest revision per pubkey+d-tag.
pub(crate) fn merge_live_events(
    pool_events: Vec<Event>,
    livelier_events: Vec<Event>,
    hit_limit_threshold: usize,
) -> (Vec<Event>, Option<u64>, bool) {
    let mut events = pool_events;
    events.extend(livelier_events);

    let mut seen_ids = HashSet::new();
    events.retain(|event| seen_ids.insert(event.id));
    events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));

    let next_until = events
        .last()
        .map(|event| event.created_at.as_secs().saturating_sub(1));
    let hit_limit = events.len() >= hit_limit_threshold;

    let mut seen_coords = HashSet::new();
    events.retain(|event| seen_coords.insert(event.coordinate()));

    (events, next_until, hit_limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::*;

    fn live_event(keys: &Keys, d_tag: &str, created_at: u64) -> Event {
        EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier(d_tag),
                Tag::custom("status", ["live"]),
                Tag::custom("streaming", ["https://cdn.example.com/live.m3u8"]),
            ])
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn test_merge_dedups_by_coordinate_keeping_newest() {
        let keys = Keys::generate();
        let old = live_event(&keys, "stream-1", 1000);
        let new = live_event(&keys, "stream-1", 2000);
        let other_author = live_event(&Keys::generate(), "stream-1", 1500);

        let (merged, next_until, _) =
            merge_live_events(vec![old.clone(), other_author.clone()], vec![new.clone()], 50);

        assert_eq!(merged.len(), 2);
        assert!(merged.contains(&new));
        assert!(merged.contains(&other_author));
        assert!(!merged.contains(&old));
        assert_eq!(next_until, Some(999));
    }

    #[test]
    fn test_merge_next_until_from_pre_dedup_oldest() {
        let keys = Keys::generate();
        let oldest = live_event(&keys, "stream-1", 500);
        let newest = live_event(&keys, "stream-1", 900);
        let middle = live_event(&Keys::generate(), "stream-2", 700);

        let (merged, next_until, _) =
            merge_live_events(vec![oldest, middle.clone()], vec![newest], 50);

        assert_eq!(merged.len(), 2);
        assert_eq!(next_until, Some(499));
        assert!(merged.contains(&middle));
    }

    #[test]
    fn test_merge_dedups_by_id_across_arms() {
        let keys = Keys::generate();
        let event = live_event(&keys, "stream-1", 1000);
        let unique = live_event(&Keys::generate(), "stream-2", 1100);

        let (merged, _, _) =
            merge_live_events(vec![event.clone(), unique.clone()], vec![event.clone()], 50);

        assert_eq!(merged.len(), 2);
        assert!(merged.contains(&event));
        assert!(merged.contains(&unique));
    }

    #[test]
    fn test_merge_hit_limit_before_coordinate_dedup() {
        let keys = Keys::generate();
        let old = live_event(&keys, "stream-1", 1000);
        let new = live_event(&keys, "stream-1", 2000);
        let unique = live_event(&Keys::generate(), "stream-2", 1500);

        let (merged, _, hit_limit) = merge_live_events(vec![old, unique], vec![new], 3);

        assert_eq!(merged.len(), 2);
        assert!(hit_limit);
    }

    #[test]
    fn test_filter_live_excludes_stale_and_includes_replays() {
        let keys = Keys::generate();
        let now = 20_000u64;
        let fresh_live = live_event(&keys, "fresh", now - 300);
        let stale_live = live_event(&keys, "stale", now - 7200);
        let replay = EventBuilder::new(Kind::LiveEvent, "")
            .tags(vec![
                Tag::identifier("replay"),
                Tag::custom("status", ["ended"]),
                Tag::custom("recording", ["https://cdn.example.com/vod.mp4"]),
            ])
            .custom_created_at(Timestamp::from(now - 5000))
            .finalize(&keys)
            .unwrap();

        let only_live = filter_live_streams_by_status_at(
            vec![fresh_live.clone(), stale_live.clone(), replay.clone()],
            LiveStreamStatusFilter::Live,
            now,
        );
        assert_eq!(only_live.len(), 1);
        assert_eq!(only_live[0].id, fresh_live.id);

        let only_replays = filter_live_streams_by_status_at(
            vec![fresh_live, stale_live, replay.clone()],
            LiveStreamStatusFilter::Replays,
            now,
        );
        assert_eq!(only_replays.len(), 1);
        assert_eq!(only_replays[0].id, replay.id);
    }

    #[test]
    fn test_live_discovery_session_guard_suppresses_stale_following_writes() {
        let vdom = dioxus::prelude::VirtualDom::new(dioxus::prelude::VNode::empty);
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        live_store::reset_account_state();
        let keys = Keys::generate();
        let ev = live_event(&keys, "followed-stream", 20_000);
        let current_gen = auth_store::session_generation();
        let stale_gen = current_gen.wrapping_add(1);

        assert!(!live_store::commit_following_live_streams_if_current(
            stale_gen,
            vec![ev.clone()],
        ));
        assert!(live_store::FOLLOWING_LIVE_STREAMS.peek().is_empty());
        assert!(!*live_store::FOLLOWING_LIVE_LOADED.peek());

        assert!(live_store::commit_following_live_streams_if_current(
            current_gen,
            vec![ev],
        ));
        assert_eq!(live_store::FOLLOWING_LIVE_STREAMS.peek().len(), 1);
        assert!(*live_store::FOLLOWING_LIVE_LOADED.peek());
        live_store::reset_account_state();
    }
}
