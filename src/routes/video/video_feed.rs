use crate::hooks::{FeedPage, Paint};
use crate::stores::feed_cache::FeedCacheKey;
use crate::stores::nostr_client::{self, FollowedAuthors};
use crate::stores::{auth_store, feed_cache};
use crate::utils::video_kinds::{
    dedupe_videos_by_url, get_video_url, horizontal_kinds, is_horizontal_video,
};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, PublicKey, Timestamp};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedType {
    Following,
    Global,
}

impl FeedType {
    pub fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VideoFeedParams {
    pub feed_type: FeedType,
}

#[derive(Clone, Copy)]
pub struct VideoFeedSide {
    pub effective_feed: Signal<FeedType>,
    pub followed: Signal<Option<Vec<PublicKey>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VideoKey {
    Url(String),
    Event(EventId),
}

/// Deduplication identity for horizontal videos in `use_paginated_feed`.
pub fn feed_key(event: &Event) -> VideoKey {
    match get_video_url(event) {
        Some(url) => VideoKey::Url(url),
        None => VideoKey::Event(event.id),
    }
}

/// Exclusive `until` filter bound used by the horizontal video loaders.
pub(crate) fn next_until_filter(until: u64) -> u64 {
    until.saturating_sub(1)
}

/// Convert a horizontal-video loader outcome into a `FeedPage` and fallback flag.
///
/// A later-page Following fallback returns an error instead of silently
/// appending Global videos into a Following list.
pub(crate) fn finalize_video_page(
    until: Option<u64>,
    events: Vec<Event>,
    page_has_more: bool,
    did_fallback: bool,
) -> Result<(FeedPage<Event>, bool), String> {
    if until.is_some() && did_fallback {
        return Err(
            "Could not read the next page of videos from people you follow".to_string(),
        );
    }
    Ok((
        FeedPage::ending_at(events, |e| e.created_at.as_secs(), Some(page_has_more)),
        did_fallback,
    ))
}

/// Load following horizontal videos from followed users.
/// Returns `(events, has_more, did_fallback)`.
async fn load_following_horizontal_videos<F>(
    until: Option<u64>,
    mut on_batch: F,
    followed_out: &mut Option<Vec<PublicKey>>,
) -> Result<(Vec<Event>, bool, bool), String>
where
    F: FnMut(Vec<Event>),
{
    let authors = match nostr_client::fetch_followed_pubkeys().await {
        Ok(FollowedAuthors::Ready(authors)) => {
            *followed_out = Some(authors.clone());
            authors
        }
        Ok(FollowedAuthors::Unauthenticated) => {
            if until.is_some() {
                return Ok((Vec::new(), false, true));
            }
            let (events, has_more) = load_global_horizontal_videos(until, |_| {}).await?;
            return Ok((events, has_more, true));
        }
        Ok(FollowedAuthors::Empty) => {
            log::info!("User doesn't follow anyone, showing global horizontal videos");
            if until.is_some() {
                return Ok((Vec::new(), false, true));
            }
            let (events, has_more) = load_global_horizontal_videos(until, |_| {}).await?;
            return Ok((events, has_more, true));
        }
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            if until.is_some() {
                return Ok((Vec::new(), false, true));
            }
            let (events, has_more) = load_global_horizontal_videos(until, |_| {}).await?;
            return Ok((events, has_more, true));
        }
    };

    let mut filter = Filter::new()
        .kinds(horizontal_kinds())
        .authors(authors)
        .limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let mut events = Vec::new();
    let count = nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        10,
        |batch| {
            events.extend(batch.clone());
            on_batch(batch);
        },
    )
    .await
    .map_err(|e| format!("Failed to stream following horizontal videos: {}", e))?;
    if events.is_empty() {
        log::info!("No horizontal videos from followed users");
        return Ok((Vec::new(), false, false));
    }
    events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    let deduped = dedupe_videos_by_url(events);
    log::info!(
        "Loaded {} horizontal video events from following (after dedup)",
        deduped.len()
    );
    let has_more = count >= 50;
    Ok((deduped, has_more, false))
}

async fn load_global_horizontal_videos<F>(
    until: Option<u64>,
    mut on_batch: F,
) -> Result<(Vec<Event>, bool), String>
where
    F: FnMut(Vec<Event>),
{
    log::info!(
        "Loading global horizontal videos feed (until: {:?})...",
        until
    );
    let mut filter = Filter::new().kinds(horizontal_kinds()).limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(next_until_filter(until_ts)));
    }
    let mut events = Vec::new();
    let count = nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        10,
        |batch| {
            events.extend(batch.clone());
            on_batch(batch);
        },
    )
    .await
    .map_err(|e| format!("Failed to stream global horizontal videos: {}", e))?;
    if events.is_empty() {
        return Err("Failed to load any content".to_string());
    }
    events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    let deduped = dedupe_videos_by_url(events);
    log::info!(
        "Loaded {} global horizontal video events (after dedup)",
        deduped.len()
    );
    let has_more = count >= 50;
    Ok((deduped, has_more))
}

/// Fetch one page of horizontal videos (cache-first + streamed paint on page 1,
/// manual `Load More` paging on later pages).
pub async fn page(
    params: VideoFeedParams,
    until: Option<u64>,
    paint: Paint<Event>,
    mut side: VideoFeedSide,
) -> Result<FeedPage<Event>, String> {
    let first = until.is_none();
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let cache_key = match params.feed_type {
        FeedType::Following => FeedCacheKey::Videos { pubkey: pubkey_str },
        FeedType::Global => FeedCacheKey::VideosGlobal,
    };

    let mut stream_buf: Vec<Event> = Vec::new();
    let mut cached_cursor: Option<u64> = None;

    if first {
        let cached_items = feed_cache::load_cached_feed(&cache_key, 100)
            .await
            .unwrap_or_default();
        if !cached_items.is_empty() {
            log::info!("Loaded {} videos from cache", cached_items.len());
            let cached_events: Vec<Event> = cached_items
                .iter()
                .map(|i| i.event().clone())
                .filter(|event| is_horizontal_video(event.kind.as_u16()))
                .collect();
            cached_cursor = cached_events.iter().map(|e| e.created_at.as_secs()).min();
            stream_buf = cached_events;
            paint.call(stream_buf.clone());
        }
    }

    let mut resolved_followed: Option<Vec<PublicKey>> = None;
    let result = match params.feed_type {
        FeedType::Following => {
            if first {
                load_following_horizontal_videos(
                    None,
                    |batch| {
                        stream_buf.extend(batch);
                        stream_buf.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                        stream_buf = dedupe_videos_by_url(std::mem::take(&mut stream_buf));
                        paint.call(stream_buf.clone());
                    },
                    &mut resolved_followed,
                )
                .await
            } else {
                load_following_horizontal_videos(until, |_| {}, &mut resolved_followed).await
            }
        }
        FeedType::Global => {
            if first {
                load_global_horizontal_videos(None, |batch| {
                    stream_buf.extend(batch);
                    stream_buf.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                    stream_buf = dedupe_videos_by_url(std::mem::take(&mut stream_buf));
                    paint.call(stream_buf.clone());
                })
                .await
                .map(|(e, h)| (e, h, false))
            } else {
                load_global_horizontal_videos(until, |_| {})
                    .await
                    .map(|(e, h)| (e, h, false))
            }
        }
    };

    let (video_events, page_has_more, did_fallback) = match result {
        Ok(fetched) => fetched,
        Err(e) if first && cached_cursor.is_some() => {
            log::warn!("Network error but showing cached videos: {}", e);
            return Ok(FeedPage::keep_painted(cached_cursor, Some(true)));
        }
        Err(e) => return Err(e),
    };

    let (page, did_fallback) =
        finalize_video_page(until, video_events, page_has_more, did_fallback)?;

    paint.if_current(|| {
        if let Some(authors) = resolved_followed {
            side.followed.set(Some(authors));
        } else if params.feed_type == FeedType::Following && did_fallback {
            side.followed.set(None);
        }

        if first {
            let effective = if did_fallback {
                log::info!("No contacts, switched to Global videos feed");
                FeedType::Global
            } else {
                params.feed_type
            };
            side.effective_feed.set(effective);
        }
    });

    if first {
        let cache_key_for_store = if did_fallback {
            FeedCacheKey::VideosGlobal
        } else {
            cache_key
        };
        let feed_items: Vec<FeedItem> = page
            .items
            .iter()
            .map(|e| FeedItem::OriginalPost(e.clone()))
            .collect();
        spawn(async move {
            let _ = feed_cache::store_feed_items(&cache_key_for_store, &feed_items).await;
            let _ = feed_cache::run_eviction_if_needed().await;
        });
    }

    Ok(page)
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

    /// V1: `feed_key` prefers `imeta` URL, falls back to content URL, then `Event(id)`.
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

    /// V2: `finalize_video_page` errors on later-page fallback and succeeds on first-page fallback.
    #[test]
    fn v2_finalize_video_page_fallback_rules() {
        let keys = Keys::generate();
        let ev = make_video(&keys, "https://example.com/a.mp4", None, 200);

        let later_err = finalize_video_page(Some(100), vec![ev.clone()], true, true);
        assert!(later_err.is_err());

        let (first_page, did_fallback) =
            finalize_video_page(None, vec![ev.clone()], true, true).unwrap();
        assert!(did_fallback);
        assert_eq!(first_page.items.len(), 1);
        assert_eq!(first_page.items[0].id, ev.id);
        assert_eq!(first_page.next, Some(200));
        assert_eq!(first_page.more, Some(true));
    }

    /// V3: `next_until_filter` subtracts one second with saturation at zero.
    #[test]
    fn v3_next_until_filter_saturates() {
        assert_eq!(next_until_filter(1_700_000_000), 1_699_999_999);
        assert_eq!(next_until_filter(0), 0);
    }
}
