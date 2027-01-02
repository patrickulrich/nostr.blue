//! Feed loaders, Up-Next resolvers, and URL helpers for [`super::VideoViewer`],
//! [`super::VertsPlayer`], and [`super::LandscapePlayer`].

use nostrblue_protocol::CompactSortExt;
use crate::stores::social::wot_store;
use crate::stores::video_store::{
    fetch_video_refs_events, is_event_muted_or_blocked_peek, is_video_broken_peek,
    video_identity_key, VertsFeedItem, VertsSessionSource,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::pagination::{is_likely_future, safe_cursor_from_timestamps};
use crate::utils::video_kinds::{
    dedupe_video_events, horizontal_kinds, is_horizontal_video, is_vertical_video, vertical_kinds,
};
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, SingleLetterTag, Timestamp};
use std::collections::{HashMap, HashSet};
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
    pub(super) items: Vec<VertsFeedItem>,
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

fn dedupe_verts_items(mut items: Vec<VertsFeedItem>) -> Vec<VertsFeedItem> {
    items.sort_compact_by_key(|it| std::cmp::Reverse(it.sort_timestamp()));
    let mut seen_keys: HashSet<String> = HashSet::with_capacity(items.len());
    let mut seen_ids: HashSet<EventId> = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let key = video_identity_key(&item.event);
        if seen_ids.insert(item.event.id) && seen_keys.insert(key) {
            out.push(item);
        }
    }
    out
}

fn events_to_items(events: Vec<Event>) -> Vec<VertsFeedItem> {
    events.into_iter().map(VertsFeedItem::original).collect()
}

/// Extract referenced video event IDs and coordinates from NIP-18 `kind 16` generic reposts.
async fn resolve_following_video_reposts(repost_events: Vec<Event>) -> Vec<VertsFeedItem> {
    if repost_events.is_empty() {
        return Vec::new();
    }
    let mut coords: Vec<String> = Vec::new();
    let mut event_ids: Vec<String> = Vec::new();
    let mut by_target_key: HashMap<String, (PublicKey, u64)> = HashMap::new();
    let mut inline_items: Vec<VertsFeedItem> = Vec::new();

    for rp in repost_events {
        if rp.kind != Kind::GenericRepost || is_likely_future(rp.created_at) {
            continue;
        }
        let rp_ts = rp.created_at.as_secs();
        // Fast path: NIP-18 allows embedding the full JSON target event in `content`.
        if !rp.content.trim().is_empty()
            && let Ok(embedded) = serde_json::from_str::<Event>(&rp.content)
            && embedded.verify().is_ok()
            && is_vertical_video(embedded.kind.as_u16())
            && !crate::utils::stories::is_story_event(&embedded)
            && !is_video_broken_peek(&embedded)
            && !is_event_muted_or_blocked_peek(&embedded)
        {
            inline_items.push(VertsFeedItem::repost(embedded, rp.pubkey, rp_ts));
            continue;
        }
        let mut target_coord: Option<String> = None;
        let mut target_id: Option<String> = None;
        for tag in rp.tags.iter() {
            match tag.kind() {
                "a" if target_coord.is_none() => {
                    if let Some(c) = tag.content().map(str::trim)
                        && (c.starts_with("34236:") || c.starts_with("22:"))
                    {
                        target_coord = Some(c.to_string());
                    }
                }
                "e" if target_id.is_none() => {
                    if let Some(id) = tag.content().map(str::trim)
                        && id.len() == 64
                    {
                        target_id = Some(id.to_ascii_lowercase());
                    }
                }
                _ => {}
            }
        }
        if let Some(coord) = target_coord {
            by_target_key
                .entry(coord.clone())
                .and_modify(|e| {
                    if rp_ts > e.1 {
                        *e = (rp.pubkey, rp_ts);
                    }
                })
                .or_insert((rp.pubkey, rp_ts));
            if !coords.contains(&coord) {
                coords.push(coord);
            }
        } else if let Some(eid) = target_id {
            by_target_key
                .entry(eid.clone())
                .and_modify(|e| {
                    if rp_ts > e.1 {
                        *e = (rp.pubkey, rp_ts);
                    }
                })
                .or_insert((rp.pubkey, rp_ts));
            if !event_ids.contains(&eid) {
                event_ids.push(eid);
            }
        }
    }

    if !coords.is_empty() || !event_ids.is_empty() {
        let resolved = fetch_video_refs_events(&coords, &event_ids).await;
        for ev in filter_verts_events(resolved, false) {
            let ident = video_identity_key(&ev);
            let id_hex = ev.id.to_hex();
            if let Some(&(reposter, rp_ts)) =
                by_target_key.get(&ident).or_else(|| by_target_key.get(&id_hex))
            {
                inline_items.push(VertsFeedItem::repost(ev, reposter, rp_ts));
            }
        }
    }
    inline_items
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
            let mut direct_filter = Filter::new()
                .kinds(vertical_kinds())
                .authors(authors.clone())
                .limit(VERTS_WINDOW_LIMIT);
            let mut repost_filter_22 = Filter::new()
                .kind(Kind::GenericRepost)
                .authors(authors.clone())
                .custom_tag(SingleLetterTag::LOWERCASE_K, "22")
                .limit(VERTS_WINDOW_LIMIT / 2);
            let mut repost_filter_34236 = Filter::new()
                .kind(Kind::GenericRepost)
                .authors(authors)
                .custom_tag(SingleLetterTag::LOWERCASE_K, "34236")
                .limit(VERTS_WINDOW_LIMIT / 2);
            if let Some(u) = until {
                let ts = Timestamp::from(u);
                direct_filter = direct_filter.until(ts);
                repost_filter_22 = repost_filter_22.until(ts);
                repost_filter_34236 = repost_filter_34236.until(ts);
            }
            let pool_fut =
                nostr_client::fetch_events_db_merge(direct_filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_specialty_video_events(direct_filter, Duration::from_secs(6));
            let repost_pool_fut = nostr_client::fetch(
                vec![repost_filter_22.clone(), repost_filter_34236.clone()],
                nostr_client::FetchProfile::Ui,
            );
            let repost_spec_22_fut =
                fetch_specialty_video_events(repost_filter_22, Duration::from_secs(5));
            let repost_spec_34236_fut =
                fetch_specialty_video_events(repost_filter_34236, Duration::from_secs(5));

            let (pool_res, spec_evs, rp_pool_res, rp_spec_22, rp_spec_34236) = futures::join!(
                pool_fut,
                spec_fut,
                repost_pool_fut,
                repost_spec_22_fut,
                repost_spec_34236_fut
            );

            let mut raw = match pool_res {
                Ok(evs) => evs,
                Err(_) if !spec_evs.is_empty() => Vec::new(),
                Err(e) => return VertsLoadResult::Error(format!("Failed to load Verts: {e}")),
            };
            raw.extend(spec_evs);

            let mut raw_reposts = rp_pool_res.unwrap_or_default();
            raw_reposts.extend(rp_spec_22);
            raw_reposts.extend(rp_spec_34236);

            // Include timestamps from BOTH direct videos and repost wrappers so
            // pagination cursors advance smoothly without skipping older reposts.
            let mut raw_timestamps: Vec<u64> =
                raw.iter().map(|e| e.created_at.as_secs()).collect();
            raw_timestamps.extend(raw_reposts.iter().map(|e| e.created_at.as_secs()));

            let mut merged_items = events_to_items(filter_verts_events(raw, false));
            merged_items.extend(resolve_following_video_reposts(raw_reposts).await);
            let kept = dedupe_verts_items(merged_items);

            if kept.is_empty() && raw_timestamps.is_empty() {
                return VertsLoadResult::Empty(
                    "No vertical videos from people you follow right now.".to_string(),
                );
            }
            VertsLoadResult::Ready(VertsWindow {
                items: kept,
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
                items: events_to_items(kept),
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
                items: events_to_items(kept),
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
                items: events_to_items(resolved),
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
                        items: events_to_items(kept),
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
                items: events_to_items(kept),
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
                items: events_to_items(kept),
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
                items: events_to_items(kept),
                raw_timestamps,
            })
        }
        VertsSessionSource::AudioRef { event_id, .. } => {
            let Ok(eid) = EventId::from_hex(event_id) else {
                return VertsLoadResult::Empty("Invalid audio reference.".to_string());
            };
            let mut filter = Filter::new()
                .kinds(vertical_kinds())
                .event(eid)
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
                items: events_to_items(kept),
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
    let mut kept_all: Vec<VertsFeedItem> = Vec::new();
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
                let kept_this = window.items.len();
                let next_cursor = safe_cursor_from_timestamps(&window.raw_timestamps);
                kept_all.extend(window.items);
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
        items: dedupe_verts_items(kept_all),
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
