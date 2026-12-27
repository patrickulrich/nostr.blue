//! Feed loaders, Up-Next resolvers, and URL helpers for [`super::VideoViewer`],
//! [`super::VertsPlayer`], and [`super::LandscapePlayer`].

use nostrblue_protocol::CompactSortExt;
use crate::stores::social::wot_store;
use crate::stores::video_store::{
    fetch_video_refs_events, is_event_muted_or_blocked_peek, is_video_broken_peek,
    VertsSessionSource,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::pagination::{is_likely_future, safe_cursor_from_timestamps};
use crate::utils::video_kinds::{
    dedupe_video_events, horizontal_kinds, is_horizontal_video, is_vertical_video, vertical_kinds,
};
use nostr_sdk::prelude::{Event, EventId, Filter, PublicKey, SingleLetterTag, Timestamp};
use std::collections::HashSet;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FeedType {
    Following,
    Global,
}

/// One window of the verts feed: the kept events and the raw page's
/// timestamps (before story/WoT/broken exclusion), from which the gap-aware
/// cursor and the "more may exist" verdict are derived.
pub(super) struct VertsWindow {
    pub(super) events: Vec<Event>,
    pub(super) raw_timestamps: Vec<u64>,
}

pub(super) enum VertsLoadResult {
    Ready(VertsWindow),
    Empty(String),
    Error(String),
}

pub(super) const VERTS_WINDOW_LIMIT: usize = 40;
const VERTS_SPARSE_KEEP_MIN: usize = 8;
const VERTS_FOLLOW_UP_ROUNDS: usize = 2;

pub(super) fn format_count(count: usize) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

pub(super) fn parse_video_id_and_feed(video_id: &str) -> (String, FeedType) {
    if let Some((id, query)) = video_id.split_once('?') {
        let feed_type = if query.contains("feed=following") {
            FeedType::Following
        } else {
            FeedType::Global
        };
        (id.to_string(), feed_type)
    } else {
        (video_id.to_string(), FeedType::Global)
    }
}

fn filter_verts_events(mut events: Vec<Event>, apply_wot: bool) -> Vec<Event> {
    crate::utils::stories::without_stories(&mut events);
    events.retain(|ev| {
        if !is_vertical_video(ev.kind.as_u16()) || is_likely_future(ev.created_at) {
            return false;
        }
        if is_video_broken_peek(ev) || is_event_muted_or_blocked_peek(ev) {
            return false;
        }
        let pk_hex = ev.pubkey.to_hex();
        !apply_wot || wot_store::is_known_or_trusted(&pk_hex)
    });
    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    dedupe_video_events(events)
}

async fn fetch_specialty_video_events(filter: Filter, timeout: Duration) -> Vec<Event> {
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let Some(video_url) =
        crate::stores::relay::ensure_video_relay_url(&client, Duration::from_secs(3)).await
    else {
        return Vec::new();
    };
    crate::stores::relay::fetch_events_from_relays(&client, filter, vec![video_url], timeout)
        .await
        .unwrap_or_default()
}

async fn fetch_single_window(
    source: &VertsSessionSource,
    until: Option<u64>,
    wot_only: bool,
) -> VertsLoadResult {
    let is_open = matches!(
        source,
        VertsSessionSource::Discover
            | VertsSessionSource::HubShelf { .. }
            | VertsSessionSource::Relay { .. }
            | VertsSessionSource::Hashtag { .. }
            | VertsSessionSource::Hashtags { .. }
    );
    let apply_wot = is_open && wot_only && wot_store::is_wot_active();

    match source {
        VertsSessionSource::Following => {
            let Some(pubkey_str) = auth_store::get_pubkey() else {
                return VertsLoadResult::Empty(
                    "Sign in to browse vertical videos from people you follow.".to_string(),
                );
            };
            let contacts = match nostr_client::fetch_contacts(pubkey_str).await {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("Verts following contacts failed: {e}");
                    return VertsLoadResult::Error(
                        "Failed to load your follow list for Verts.".to_string(),
                    );
                }
            };
            let authors: Vec<PublicKey> = contacts
                .iter()
                .filter_map(|c| PublicKey::parse(c).ok())
                .collect();
            if authors.is_empty() {
                return VertsLoadResult::Empty(
                    "Follow creators to see their vertical videos here.".to_string(),
                );
            }
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .authors(authors)
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut raw = match pool_res {
                Ok(evs) => evs,
                Err(_) if !spec_evs.is_empty() => Vec::new(),
                Err(e) => return VertsLoadResult::Error(format!("Failed to load Verts: {e}")),
            };
            raw.extend(spec_evs);
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, false);
            if kept.is_empty() && raw_timestamps.is_empty() {
                return VertsLoadResult::Empty(
                    "No vertical videos from people you follow right now.".to_string(),
                );
            }
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::Discover | VertsSessionSource::HubShelf { .. } => {
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let mut raw = Vec::new();
            let res = nostr_client::stream_video_events_from_connected_relays_batched(
                filter,
                Duration::from_secs(10),
                12,
                |batch| raw.extend(batch),
            )
            .await;
            if let Err(e) = res
                && raw.is_empty()
            {
                return VertsLoadResult::Error(format!("Failed to load Verts: {e}"));
            }
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, apply_wot);
            if kept.is_empty() && raw_timestamps.is_empty() {
                return VertsLoadResult::Empty("No vertical videos found right now.".to_string());
            }
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::PeopleList { authors, .. } => {
            let pks: Vec<PublicKey> = authors
                .iter()
                .filter_map(|s| PublicKey::parse(s).ok())
                .collect();
            if pks.is_empty() {
                return VertsLoadResult::Empty("This list has no authors yet.".to_string());
            }
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .authors(pks)
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut raw = pool_res.unwrap_or_default();
            raw.extend(spec_evs);
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, false);
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::VideoList {
            coords, event_ids, ..
        } => {
            if until.is_some() {
                return VertsLoadResult::Empty(String::new());
            }
            let resolved = fetch_video_refs_events(coords, event_ids).await;
            let raw_timestamps: Vec<u64> = resolved.iter().map(|e| e.created_at.as_secs()).collect();
            VertsLoadResult::Ready(VertsWindow {
                events: resolved,
                raw_timestamps,
            })
        }
        VertsSessionSource::Relay { url, .. } => {
            let Some(client) = nostr_client::get_client() else {
                return VertsLoadResult::Error("Client not initialized".to_string());
            };
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            match crate::stores::relay::fetch_events_from_relays(
                &client,
                filter,
                vec![url.clone()],
                Duration::from_secs(8),
            )
            .await
            {
                Ok(raw) => {
                    let raw_timestamps: Vec<u64> =
                        raw.iter().map(|e| e.created_at.as_secs()).collect();
                    let kept = filter_verts_events(raw, apply_wot);
                    VertsLoadResult::Ready(VertsWindow {
                        events: kept,
                        raw_timestamps,
                    })
                }
                Err(e) => VertsLoadResult::Error(format!("Failed to fetch relay videos: {e}")),
            }
        }
        VertsSessionSource::Hashtag { tag } => {
            let norm = tag.trim().trim_start_matches('#').to_ascii_lowercase();
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .custom_tag(SingleLetterTag::LOWERCASE_T, norm)
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut raw = pool_res.unwrap_or_default();
            raw.extend(spec_evs);
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, apply_wot);
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::Hashtags { tags, .. } => {
            let norm_tags: Vec<String> = tags
                .iter()
                .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            if norm_tags.is_empty() {
                return VertsLoadResult::Empty("No matching shorts found.".to_string());
            }
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .hashtags(norm_tags)
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut raw = pool_res.unwrap_or_default();
            raw.extend(spec_evs);
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, apply_wot);
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::Author { pubkey, .. } => {
            let Ok(pk) = PublicKey::parse(pubkey) else {
                return VertsLoadResult::Empty("Invalid author pubkey.".to_string());
            };
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .author(pk)
                .limit(VERTS_WINDOW_LIMIT);
            if let Some(u) = until {
                filter = filter.until(Timestamp::from(u));
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut raw = pool_res.unwrap_or_default();
            raw.extend(spec_evs);
            let raw_timestamps: Vec<u64> = raw.iter().map(|e| e.created_at.as_secs()).collect();
            let kept = filter_verts_events(raw, false);
            VertsLoadResult::Ready(VertsWindow {
                events: kept,
                raw_timestamps,
            })
        }
        VertsSessionSource::SingleVideo { .. } => {
            // SingleVideoSession manages lazy Up-Next via `load_single_video_up_next`.
            VertsLoadResult::Empty(String::new())
        }
    }
}

/// Load a deep window of vertical videos for `source`, auto-walking sparse
/// story-heavy / WoT-filtered pages up to `VERTS_FOLLOW_UP_ROUNDS`.
pub(super) async fn load_verts_window_deep(
    source: &VertsSessionSource,
    until: Option<u64>,
    wot_only: bool,
) -> VertsLoadResult {
    let mut kept_all: Vec<Event> = Vec::new();
    let mut last_raw_timestamps: Vec<u64> = Vec::new();
    let mut cursor_until = until;

    for round in 0..=VERTS_FOLLOW_UP_ROUNDS {
        let res = fetch_single_window(source, cursor_until, wot_only).await;
        if kept_all.is_empty() && !matches!(res, VertsLoadResult::Ready(_)) {
            return res;
        }
        match res {
            VertsLoadResult::Ready(window) => {
                let raw_len = window.raw_timestamps.len();
                let kept_this = window.events.len();
                let next_cursor = safe_cursor_from_timestamps(&window.raw_timestamps);
                kept_all.extend(window.events);
                last_raw_timestamps = window.raw_timestamps;
                let more_may_exist = raw_len >= VERTS_WINDOW_LIMIT && next_cursor.is_some();
                if more_may_exist
                    && kept_this < VERTS_SPARSE_KEEP_MIN
                    && round < VERTS_FOLLOW_UP_ROUNDS
                {
                    cursor_until = next_cursor;
                    continue;
                }
            }
            VertsLoadResult::Empty(_) | VertsLoadResult::Error(_) => {}
        }
        break;
    }

    VertsLoadResult::Ready(VertsWindow {
        events: dedupe_video_events(kept_all),
        raw_timestamps: last_raw_timestamps,
    })
}

/// Lazy Up-Next continuation for Mode C (`SingleVideoSession` / individual short permalink):
/// 1. Author's other vertical videos
/// 2. Primary `#hashtag` match (if anchor carries a `t` tag)
/// 3. Discover shorts fallback
///
/// Always excludes `exclude_ids` so index 0 is never duplicated or reordered.
pub(super) async fn load_single_video_up_next(
    anchor: &Event,
    exclude_ids: &HashSet<EventId>,
    wot_only: bool,
) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::new();
    let mut seen: HashSet<EventId> = exclude_ids.clone();
    seen.insert(anchor.id);

    // 1. Creator's other vertical videos
    let author_filter = Filter::new()
        .kinds(vertical_kinds())
        .author(anchor.pubkey)
        .limit(18);
    let pool_fut = nostr_client::fetch_events_db_merge(author_filter.clone(), Duration::from_secs(6));
    let spec_fut = fetch_specialty_video_events(author_filter, Duration::from_secs(5));
    let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
    let mut author_raw = pool_res.unwrap_or_default();
    author_raw.extend(spec_evs);
    for ev in filter_verts_events(author_raw, false) {
        if seen.insert(ev.id) {
            out.push(ev);
        }
    }

    // 2. Primary hashtag shorts if we still have < 12 Up-Next items
    if out.len() < 12
        && let Some(first_tag) = anchor
            .tags
            .iter()
            .find(|t| t.kind() == "t")
            .and_then(|t| t.content())
            .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    {
        let tag_filter = Filter::new()
            .kinds(vertical_kinds())
            .custom_tag(SingleLetterTag::LOWERCASE_T, first_tag)
            .limit(20);
        let pool_fut =
            nostr_client::fetch_events_db_merge(tag_filter.clone(), Duration::from_secs(6));
        let spec_fut = fetch_specialty_video_events(tag_filter, Duration::from_secs(5));
        let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
        let mut tag_raw = pool_res.unwrap_or_default();
        tag_raw.extend(spec_evs);
        let apply_wot = wot_only && wot_store::is_wot_active();
        for ev in filter_verts_events(tag_raw, apply_wot) {
            if seen.insert(ev.id) {
                out.push(ev);
            }
        }
    }

    // 3. Discover fallback if still sparse
    if out.len() < 10 {
        let discover_filter = Filter::new().kinds(vertical_kinds()).limit(24);
        let mut disc_raw = Vec::new();
        let _ = nostr_client::stream_video_events_from_connected_relays_batched(
            discover_filter,
            Duration::from_secs(6),
            12,
            |batch| disc_raw.extend(batch),
        )
        .await;
        let apply_wot = wot_only && wot_store::is_wot_active();
        for ev in filter_verts_events(disc_raw, apply_wot) {
            if seen.insert(ev.id) {
                out.push(ev);
            }
        }
    }

    out
}

/// Related horizontal videos for `LandscapePlayer`'s Up-Next rail:
/// creator's other videos first, then `#hashtag`-related and recent videos.
pub(super) async fn load_landscape_related_videos(anchor: &Event) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::new();
    let mut seen: HashSet<EventId> = HashSet::from([anchor.id]);

    let author_filter = Filter::new()
        .kinds(horizontal_kinds())
        .author(anchor.pubkey)
        .limit(12);
    let pool_fut = nostr_client::fetch_events_db_merge(author_filter.clone(), Duration::from_secs(6));
    let spec_fut = fetch_specialty_video_events(author_filter, Duration::from_secs(5));
    let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
    let mut raw = pool_res.unwrap_or_default();
    raw.extend(spec_evs);
    raw.retain(|e| is_horizontal_video(e.kind.as_u16()) && !is_video_broken_peek(e));
    raw.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    for ev in dedupe_video_events(raw) {
        if seen.insert(ev.id) {
            out.push(ev);
        }
    }

    if out.len() < 12
        && let Some(first_tag) = anchor
            .tags
            .iter()
            .find(|t| t.kind() == "t")
            .and_then(|t| t.content())
            .map(|s| s.trim().trim_start_matches('#').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    {
        let tag_filter = Filter::new()
            .kinds(horizontal_kinds())
            .custom_tag(SingleLetterTag::LOWERCASE_T, first_tag)
            .limit(16);
        let pool_fut =
            nostr_client::fetch_events_db_merge(tag_filter.clone(), Duration::from_secs(6));
        let spec_fut = fetch_specialty_video_events(tag_filter, Duration::from_secs(5));
        let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
        let mut tag_raw = pool_res.unwrap_or_default();
        tag_raw.extend(spec_evs);
        tag_raw.retain(|e| is_horizontal_video(e.kind.as_u16()) && !is_video_broken_peek(e));
        tag_raw.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
        for ev in dedupe_video_events(tag_raw) {
            if seen.insert(ev.id) {
                out.push(ev);
            }
        }
    }

    if out.len() < 10 {
        let global_filter = Filter::new().kinds(horizontal_kinds()).limit(16);
        let mut g_raw = Vec::new();
        let _ = nostr_client::stream_video_events_from_connected_relays_batched(
            global_filter,
            Duration::from_secs(6),
            8,
            |b| g_raw.extend(b),
        )
        .await;
        g_raw.retain(|e| is_horizontal_video(e.kind.as_u16()) && !is_video_broken_peek(e));
        g_raw.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
        for ev in dedupe_video_events(g_raw) {
            if seen.insert(ev.id) {
                out.push(ev);
            }
        }
    }

    out.truncate(16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_video_id_splits_feed_query() {
        assert_eq!(
            parse_video_id_and_feed("abc123?feed=following"),
            ("abc123".to_string(), FeedType::Following)
        );
        assert_eq!(
            parse_video_id_and_feed("abc123?feed=global"),
            ("abc123".to_string(), FeedType::Global)
        );
        assert_eq!(
            parse_video_id_and_feed("abc123"),
            ("abc123".to_string(), FeedType::Global)
        );
    }

    #[test]
    fn format_count_compacts_large_numbers() {
        assert_eq!(format_count(42), "42");
        assert_eq!(format_count(1_500), "1.5k");
        assert_eq!(format_count(2_500_000), "2.5M");
    }
}
