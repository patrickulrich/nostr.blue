//! Coordinated multi-source video & shorts feed loaders for `/videos`.
//!
//! Supports `Following`, `Discover`, NIP-51 `PeopleList`, NIP-51 Kind 30005
//! `VideoList`, Favorite `Relay`, and `#Hashtag` sources with:
//! - Pre-filter pagination cursors (sparse/WoT-filtered pages advance cleanly)
//! - Fingerprint-partitioned feed caching (`VideosGlobal` `"wot"` vs `"all"`)
//! - `BROKEN_VIDEO_REGISTRY` + muted/blocked filtering
//! - Dual-arm outbox + GOSSIP-only `urls::VIDEO` specialty relay fan-out

use crate::feeds::cache::{self as feed_cache, FeedCacheKey};
use crate::hooks::{FeedPage, Paint};
use crate::stores::social::wot_store;
use crate::stores::video_store::is_video_broken_peek;
use crate::stores::nostr_client::{self, FollowedAuthors};
use crate::stores::auth_store;
use crate::utils::video_kinds::{
    dedupe_video_events, get_video_url, horizontal_kinds, is_horizontal_video, is_vertical_video,
    vertical_kinds,
};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, PublicKey, SingleLetterTag, Timestamp};
use std::collections::HashSet;
use std::time::Duration;

const VIDEO_PAGE_LIMIT: usize = 50;
const SHORTS_SHELF_LIMIT: usize = 36;

/// Legacy 2-way feed type retained for existing callers/tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedType {
    Following,
    Global,
}

impl FeedType {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Discover",
        }
    }
}

/// Active discovery source on `/videos`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoHubSource {
    Following,
    Discover,
    PeopleList {
        id: String,
        name: String,
        authors: Vec<String>,
    },
    VideoList {
        naddr: String,
        title: String,
        coords: Vec<String>,
        event_ids: Vec<String>,
    },
    Relay {
        url: String,
        label: String,
    },
    Hashtag(String),
}

impl VideoHubSource {
    pub fn label(&self) -> String {
        match self {
            Self::Following => "Following".to_string(),
            Self::Discover => "Discover".to_string(),
            Self::PeopleList { name, .. } => name.clone(),
            Self::VideoList { title, .. } => title.clone(),
            Self::Relay { label, .. } => label.clone(),
            Self::Hashtag(tag) => format!("#{tag}"),
        }
    }

    pub fn is_open_feed(&self) -> bool {
        matches!(self, Self::Discover | Self::Relay { .. } | Self::Hashtag(_))
    }

    pub fn as_feed_type(&self) -> FeedType {
        match self {
            Self::Following => FeedType::Following,
            _ => FeedType::Global,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VideoFeedParams {
    pub source: VideoHubSource,
    pub wot_only: bool,
}

#[derive(Clone, Copy)]
pub struct VideoFeedSide {
    pub effective_source: Signal<VideoHubSource>,
    pub followed: Signal<Option<Vec<PublicKey>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VideoKey {
    Coordinate(String),
    Url(String),
    Event(EventId),
}

/// Deduplication identity for horizontal videos in `use_paginated_feed`.
pub fn feed_key(event: &Event) -> VideoKey {
    if let Some(c) = event.coordinate() {
        return VideoKey::Coordinate(format!(
            "{}:{}:{}",
            c.kind.as_u16(),
            c.public_key.to_hex(),
            c.identifier
        ));
    }
    match get_video_url(event) {
        Some(url) => VideoKey::Url(url),
        None => VideoKey::Event(event.id),
    }
}

/// Exclusive `until` filter bound used by the video loaders.
pub(crate) fn next_until_filter(until: u64) -> u64 {
    until.saturating_sub(1)
}

/// Convert a horizontal-video loader outcome into a `FeedPage` and fallback flag.
///
/// A later-page Following fallback returns an error instead of silently
/// appending Discover videos into a Following list.
pub(crate) fn finalize_video_page(
    until: Option<u64>,
    events: Vec<Event>,
    raw_cursor: Option<u64>,
    page_has_more: bool,
    did_fallback: bool,
) -> Result<(FeedPage<Event>, bool), String> {
    if until.is_some() && did_fallback {
        return Err(
            "Could not read the next page of videos from people you follow".to_string(),
        );
    }
    let page = FeedPage::ending_at(events, |e| e.created_at.as_secs(), Some(page_has_more));
    let page = if let Some(cursor) = raw_cursor {
        page.with_next(Some(cursor))
    } else {
        page
    };
    Ok((page, did_fallback))
}

fn filter_video_events(
    mut events: Vec<Event>,
    want_vertical: bool,
    apply_wot: bool,
) -> Vec<Event> {
    crate::utils::stories::without_stories(&mut events);
    events.retain(|ev| {
        let kind_ok = if want_vertical {
            is_vertical_video(ev.kind.as_u16())
        } else {
            is_horizontal_video(ev.kind.as_u16())
        };
        if !kind_ok {
            return false;
        }
        if is_video_broken_peek(ev)
            || crate::stores::video_store::is_event_muted_or_blocked_peek(ev)
        {
            return false;
        }
        let pk_hex = ev.pubkey.to_hex();
        !apply_wot || wot_store::is_known_or_trusted(&pk_hex)
    });
    events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    dedupe_video_events(events)
}

async fn fetch_from_video_specialty_relay(filter: Filter, timeout: Duration) -> Vec<Event> {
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

async fn load_following_horizontal_videos<F>(
    until: Option<u64>,
    apply_wot: bool,
    mut on_batch: F,
    followed_out: &mut Option<Vec<PublicKey>>,
) -> Result<(Vec<Event>, Option<u64>, bool, bool), String>
where
    F: FnMut(Vec<Event>),
{
    let authors = match nostr_client::fetch_followed_pubkeys().await {
        Ok(FollowedAuthors::Ready(authors)) => {
            *followed_out = Some(authors.clone());
            authors
        }
        Ok(FollowedAuthors::Unauthenticated)
        | Ok(FollowedAuthors::Empty)
        | Err(_) => {
            if until.is_some() {
                return Ok((Vec::new(), None, false, true));
            }
            let (events, raw_cursor, has_more) =
                load_discover_horizontal_videos(until, apply_wot, |_| {}).await?;
            return Ok((events, raw_cursor, has_more, true));
        }
    };

    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .authors(authors)
        .limit(VIDEO_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }

    let pool_fut = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
    let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
    let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);

    let mut raw = match pool_res {
        Ok(evs) => evs,
        Err(_) if !spec_evs.is_empty() => Vec::new(),
        Err(e) => return Err(format!("Failed to fetch following videos: {e}")),
    };
    raw.extend(spec_evs);
    let raw_count = raw.len();
    let raw_cursor = raw.iter().map(|e| e.created_at.as_secs()).min();
    let filtered = filter_video_events(raw, false, false);
    if !filtered.is_empty() {
        on_batch(filtered.clone());
    }
    Ok((filtered, raw_cursor, raw_count >= VIDEO_PAGE_LIMIT, false))
}

async fn load_discover_horizontal_videos<F>(
    until: Option<u64>,
    apply_wot: bool,
    mut on_batch: F,
) -> Result<(Vec<Event>, Option<u64>, bool), String>
where
    F: FnMut(Vec<Event>),
{
    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .limit(VIDEO_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let mut raw = Vec::new();
    let count = nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        10,
        |batch| {
            raw.extend(batch.clone());
            let filtered = filter_video_events(batch, false, apply_wot);
            if !filtered.is_empty() {
                on_batch(filtered);
            }
        },
    )
    .await
    .map_err(|e| format!("Failed to stream discover videos: {e}"))?;
    let raw_cursor = raw.iter().map(|e| e.created_at.as_secs()).min();
    let filtered = filter_video_events(raw, false, apply_wot);
    Ok((filtered, raw_cursor, count >= VIDEO_PAGE_LIMIT))
}

async fn load_authors_horizontal_videos(
    author_hexes: &[String],
    until: Option<u64>,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let pks: Vec<PublicKey> = author_hexes
        .iter()
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    if pks.is_empty() {
        return Ok((Vec::new(), None, false));
    }
    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .authors(pks)
        .limit(VIDEO_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let pool_fut = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
    let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
    let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
    let mut raw = pool_res.unwrap_or_default();
    raw.extend(spec_evs);
    let raw_count = raw.len();
    let raw_cursor = raw.iter().map(|e| e.created_at.as_secs()).min();
    let filtered = filter_video_events(raw, false, false);
    Ok((filtered, raw_cursor, raw_count >= VIDEO_PAGE_LIMIT))
}

async fn load_relay_horizontal_videos(
    relay_url: &str,
    until: Option<u64>,
    apply_wot: bool,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .limit(VIDEO_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let raw = crate::stores::relay::fetch_events_from_relays(
        &client,
        filter,
        vec![relay_url.to_string()],
        Duration::from_secs(8),
    )
    .await
    .map_err(|e| format!("Failed to fetch from relay: {e}"))?;
    let raw_count = raw.len();
    let raw_cursor = raw.iter().map(|e| e.created_at.as_secs()).min();
    let filtered = filter_video_events(raw, false, apply_wot);
    Ok((filtered, raw_cursor, raw_count >= VIDEO_PAGE_LIMIT))
}

async fn load_hashtag_horizontal_videos(
    tag: &str,
    until: Option<u64>,
    apply_wot: bool,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let normalized = tag.trim().trim_start_matches('#').to_ascii_lowercase();
    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .custom_tag(SingleLetterTag::LOWERCASE_T, normalized)
        .limit(VIDEO_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let pool_fut = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
    let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
    let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
    let mut raw = pool_res.unwrap_or_default();
    raw.extend(spec_evs);
    let raw_count = raw.len();
    let raw_cursor = raw.iter().map(|e| e.created_at.as_secs()).min();
    let filtered = filter_video_events(raw, false, apply_wot);
    Ok((filtered, raw_cursor, raw_count >= VIDEO_PAGE_LIMIT))
}

/// Fetch one page of horizontal videos for `VideoHubSource`.
pub async fn page(
    params: VideoFeedParams,
    until: Option<u64>,
    paint: Paint<Event>,
    mut side: VideoFeedSide,
) -> Result<FeedPage<Event>, String> {
    let first = until.is_none();
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let apply_wot = params.source.is_open_feed() && params.wot_only && wot_store::is_wot_active();
    let wot_fp = if apply_wot { "wot" } else { "all" };

    let cache_key: Option<FeedCacheKey> = match &params.source {
        VideoHubSource::Following => Some(FeedCacheKey::Videos { pubkey: pubkey_str }),
        VideoHubSource::Discover => Some(FeedCacheKey::VideosGlobal.with_fingerprint(wot_fp)),
        _ => None,
    };

    let mut stream_buf: Vec<Event> = Vec::new();
    let mut cached_cursor: Option<u64> = None;

    if first
        && let Some(ref key) = cache_key
    {
        let cached_items = feed_cache::load_cached_feed(key, 100)
            .await
            .unwrap_or_default();
        if !cached_items.is_empty() {
            let cached_events = filter_video_events(
                cached_items.iter().map(|i| i.event().clone()).collect(),
                false,
                apply_wot,
            );
            cached_cursor = cached_events.iter().map(|e| e.created_at.as_secs()).min();
            stream_buf = cached_events;
            if !stream_buf.is_empty() {
                paint.call(stream_buf.clone());
            }
        }
    }

    let mut resolved_followed: Option<Vec<PublicKey>> = None;
    let outcome: Result<(Vec<Event>, Option<u64>, bool, bool), String> = match &params.source {
        VideoHubSource::Following => {
            if first {
                load_following_horizontal_videos(
                    None,
                    params.wot_only && wot_store::is_wot_active(),
                    |batch| {
                        stream_buf.extend(batch);
                        stream_buf.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                        stream_buf = dedupe_video_events(std::mem::take(&mut stream_buf));
                        paint.call(stream_buf.clone());
                    },
                    &mut resolved_followed,
                )
                .await
            } else {
                load_following_horizontal_videos(until, false, |_| {}, &mut resolved_followed).await
            }
        }
        VideoHubSource::Discover => {
            if first {
                load_discover_horizontal_videos(None, apply_wot, |batch| {
                    stream_buf.extend(batch);
                    stream_buf.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                    stream_buf = dedupe_video_events(std::mem::take(&mut stream_buf));
                    paint.call(stream_buf.clone());
                })
                .await
                .map(|(e, c, h)| (e, c, h, false))
            } else {
                load_discover_horizontal_videos(until, apply_wot, |_| {})
                    .await
                    .map(|(e, c, h)| (e, c, h, false))
            }
        }
        VideoHubSource::PeopleList { authors, .. } => load_authors_horizontal_videos(authors, until)
            .await
            .map(|(e, c, h)| (e, c, h, false)),
        VideoHubSource::VideoList {
            coords,
            event_ids,
            ..
        } => {
            if !first {
                Ok((Vec::new(), None, false, false))
            } else {
                let all = crate::stores::video_store::fetch_video_refs_events(coords, event_ids).await;
                let horizontal = filter_video_events(all, false, false);
                Ok((horizontal, None, false, false))
            }
        }
        VideoHubSource::Relay { url, .. } => load_relay_horizontal_videos(url, until, apply_wot)
            .await
            .map(|(e, c, h)| (e, c, h, false)),
        VideoHubSource::Hashtag(tag) => load_hashtag_horizontal_videos(tag, until, apply_wot)
            .await
            .map(|(e, c, h)| (e, c, h, false)),
    };

    let (video_events, raw_cursor, page_has_more, did_fallback) = match outcome {
        Ok(fetched) => fetched,
        Err(e) if first && cached_cursor.is_some() => {
            log::warn!("Network error but showing cached videos: {e}");
            return Ok(FeedPage::keep_painted(cached_cursor, Some(true)));
        }
        Err(e) => return Err(e),
    };

    let (page, did_fallback) =
        finalize_video_page(until, video_events, raw_cursor, page_has_more, did_fallback)?;

    paint.if_current(|| {
        if let Some(authors) = resolved_followed {
            side.followed.set(Some(authors));
        } else if matches!(params.source, VideoHubSource::Following) && did_fallback {
            side.followed.set(None);
        }
        if first {
            let effective = if did_fallback {
                VideoHubSource::Discover
            } else {
                params.source.clone()
            };
            side.effective_source.set(effective);
        }
    });

    if first {
        let store_key = if did_fallback {
            Some(FeedCacheKey::VideosGlobal.with_fingerprint(wot_fp))
        } else {
            cache_key
        };
        if let Some(key) = store_key {
            let feed_items: Vec<FeedItem> = page
                .items
                .iter()
                .map(|e| FeedItem::original(e.clone()))
                .collect();
            spawn(async move {
                let _ = feed_cache::store_feed_items(&key, &feed_items).await;
            });
        }
    }

    Ok(page)
}

/// Load Shorts / Verts (`22 | 34236`) matching the hub's active source,
/// fanning out across connected READ / outbox relays AND the GOSSIP-only
/// `urls::VIDEO` specialty relay in parallel.
pub async fn load_shorts_for_source(
    source: &VideoHubSource,
    known_followed: Option<Vec<PublicKey>>,
    wot_only: bool,
) -> Result<Vec<Event>, String> {
    let apply_wot = source.is_open_feed() && wot_only && wot_store::is_wot_active();
    let raw = match source {
        VideoHubSource::Following => {
            let authors = match known_followed {
                Some(a) if !a.is_empty() => a,
                _ => match nostr_client::fetch_followed_pubkeys().await {
                    Ok(FollowedAuthors::Ready(a)) => a,
                    _ => Vec::new(),
                },
            };
            let filter = if authors.is_empty() {
                Filter::new().kinds(vertical_kinds()).limit(SHORTS_SHELF_LIMIT)
            } else {
                Filter::new()
                    .kinds(vertical_kinds())
                    .authors(authors)
                    .limit(SHORTS_SHELF_LIMIT)
            };
            let pool_fut = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut merged = pool_res.unwrap_or_default();
            merged.extend(spec_evs);
            merged
        }
        VideoHubSource::Discover => {
            let filter = Filter::new().kinds(vertical_kinds()).limit(SHORTS_SHELF_LIMIT);
            let mut collected = Vec::new();
            let _ = nostr_client::stream_video_events_from_connected_relays_batched(
                filter,
                Duration::from_secs(10),
                12,
                |batch| collected.extend(batch),
            )
            .await;
            collected
        }
        VideoHubSource::PeopleList { authors, .. } => {
            let pks: Vec<PublicKey> = authors
                .iter()
                .filter_map(|s| PublicKey::parse(s).ok())
                .collect();
            if pks.is_empty() {
                Vec::new()
            } else {
                let filter = Filter::new()
                    .kinds(vertical_kinds())
                    .authors(pks)
                    .limit(SHORTS_SHELF_LIMIT);
                let pool_fut =
                    nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
                let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
                let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
                let mut merged = pool_res.unwrap_or_default();
                merged.extend(spec_evs);
                merged
            }
        }
        VideoHubSource::VideoList {
            coords,
            event_ids,
            ..
        } => crate::stores::video_store::fetch_video_refs_events(coords, event_ids).await,
        VideoHubSource::Relay { url, .. } => {
            if let Some(client) = nostr_client::get_client() {
                let filter = Filter::new().kinds(vertical_kinds()).limit(SHORTS_SHELF_LIMIT);
                crate::stores::relay::fetch_events_from_relays(
                    &client,
                    filter,
                    vec![url.clone()],
                    Duration::from_secs(8),
                )
                .await
                .unwrap_or_default()
            } else {
                Vec::new()
            }
        }
        VideoHubSource::Hashtag(tag) => {
            let normalized = tag.trim().trim_start_matches('#').to_ascii_lowercase();
            let filter = Filter::new()
                .kinds(vertical_kinds())
                .custom_tag(SingleLetterTag::LOWERCASE_T, normalized)
                .limit(SHORTS_SHELF_LIMIT);
            let pool_fut =
                nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10));
            let spec_fut = fetch_from_video_specialty_relay(filter, Duration::from_secs(6));
            let (pool_res, spec_evs) = futures::join!(pool_fut, spec_fut);
            let mut merged = pool_res.unwrap_or_default();
            merged.extend(spec_evs);
            merged
        }
    };

    Ok(filter_video_events(raw, true, apply_wot))
}

/// Extract the top recurring `#t` hashtags across loaded video/short events
/// for the dynamic topic rail in `VideoHubHeader`.
pub fn extract_top_hashtags(events: &[Event], max_tags: usize) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for ev in events {
        let mut seen_in_ev = HashSet::new();
        for tag in ev.tags.iter() {
            if tag.kind() == "t"
                && let Some(val) = tag.content()
            {
                let norm = val.trim().trim_start_matches('#').to_ascii_lowercase();
                if norm.len() >= 2
                    && norm.len() <= 24
                    && norm.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    && seen_in_ev.insert(norm.clone())
                {
                    *counts.entry(norm).or_insert(0) += 1;
                }
            }
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(max_tags).map(|(t, _)| t).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::video_kinds::VIDEO_HORIZONTAL;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Kind, Tag};

    fn make_video(keys: &Keys, content: &str, imeta_url: Option<&str>, created_at: u64) -> Event {
        let mut builder = EventBuilder::new(Kind::Custom(VIDEO_HORIZONTAL), content)
            .custom_created_at(Timestamp::from(created_at));
        if let Some(url) = imeta_url {
            builder = builder.tag(Tag::custom("imeta", [format!("url {url}")]));
        }
        builder.finalize(keys).unwrap()
    }

    #[test]
    fn v1_feed_key_priority() {
        let keys = Keys::generate();
        let with_imeta = make_video(
            &keys,
            "https://content.example/v.mp4",
            Some("https://imeta.example/v.mp4"),
            100,
        );
        assert_eq!(
            feed_key(&with_imeta),
            VideoKey::Url("https://imeta.example/v.mp4".to_string())
        );

        let with_content_url = make_video(&keys, "https://content.example/only.mp4", None, 100);
        assert_eq!(
            feed_key(&with_content_url),
            VideoKey::Url("https://content.example/only.mp4".to_string())
        );

        let without_url = make_video(&keys, "just a description", None, 100);
        assert_eq!(feed_key(&without_url), VideoKey::Event(without_url.id));
    }

    #[test]
    fn v2_finalize_video_page_fallback_rules() {
        let keys = Keys::generate();
        let ev = make_video(&keys, "https://example.com/a.mp4", None, 200);

        let later_err = finalize_video_page(Some(100), vec![ev.clone()], Some(150), true, true);
        assert!(later_err.is_err());

        let (first_page, did_fallback) =
            finalize_video_page(None, vec![ev.clone()], Some(180), true, true).unwrap();
        assert!(did_fallback);
        assert_eq!(first_page.items.len(), 1);
        assert_eq!(first_page.items[0].id, ev.id);
        assert_eq!(first_page.next, Some(180));
        assert_eq!(first_page.more, Some(true));
    }

    #[test]
    fn v3_next_until_filter_saturates() {
        assert_eq!(next_until_filter(1_700_000_000), 1_699_999_999);
        assert_eq!(next_until_filter(0), 0);
    }
}
