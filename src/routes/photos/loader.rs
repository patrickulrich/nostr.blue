//! Photo feed loaders for `/photos`:
//! - `Following`: includes `me` + contacts, chunked `<= 80` authors, outbox-routed
//!   via `plan_and_connect_outbox_relays` + `fetch_events_quorum_targeted` with
//!   connected-relay fallback, merged with private Close Friends photos.
//! - `CloseFriends`: purely local unwrapped Close Friends private moments.
//! - `PeopleList`: NIP-51 `kind 30000` Circle (decrypted via `list_encryption`).
//! - `AroundMe`: coarse `#g` geohash query.
//! - `Discover`: cursor-clean global NIP-68 pagination (no 7-day `.since()` trap).
//! - `Relay`: explicit favorite relay query.
//! - `Hashtag`: `#t` tag query.
//!
//! Every raw event passes through `PhotoPost::parse_public` at ingest time so
//! stories, Close Friends leaks, non-images, and broken URLs never reach the UI,
//! while pagination cursors always advance from the pre-filtered raw page tail.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::{Event, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::types::{RelayUrl, Timestamp};
use nostrblue_protocol::nip68::{PhotoPost, KIND_PICTURE};

use crate::feeds::cache::{self as feed_cache, FeedCacheKey};
use crate::hooks::{FeedPage, Paint, UserList};
use crate::stores::social::{content_policy, wot_store};
use crate::stores::{auth_store, close_friends_store, nostr_client, relay};
use crate::utils::list_encryption::get_all_list_members;
use crate::utils::FeedItem;

/// Session-persisted 1-tap Web of Trust filter for open `/photos` feeds
/// (`Discover`, `AroundMe`, `Hashtag`, `Relay`). Cleared on logout in
/// `stores/account_reset.rs`.
pub static PHOTOS_OPEN_FEED_WOT_ONLY: GlobalSignal<bool> = Signal::global(|| false);

/// Reset session-scoped `/photos` WoT filter state on logout / account switch.
pub fn reset_photos_feed_session() {
    *PHOTOS_OPEN_FEED_WOT_ONLY.write() = false;
}

/// Page size requested per relay round.
pub const PHOTO_PAGE_LIMIT: usize = 50;
/// Chunk size for author lists to respect relay filter limits.
const AUTHORS_PER_CHUNK: usize = 80;
/// Minimum non-story photos desired before auto-walking to the next page.
const PHOTO_SPARSE_KEEP_MIN: usize = 10;
/// Max follow-up rounds when a page is story-heavy.
const PHOTO_FOLLOW_UP_ROUNDS: usize = 3;

/// Active circle / discovery source for `/photos`.
#[derive(Clone, Debug, PartialEq)]
pub enum PhotosFeedSource {
    Following,
    CloseFriends,
    PeopleList(Box<UserList>),
    AroundMe { geohash: String, label: String },
    Discover,
    Relay(String),
    Hashtag(String),
}

impl PhotosFeedSource {
    pub fn label(&self) -> String {
        match self {
            Self::Following => "Following".to_string(),
            Self::CloseFriends => "Close Friends".to_string(),
            Self::PeopleList(list) => list.name.clone(),
            Self::AroundMe { label, .. } => format!("Around {label}"),
            Self::Discover => "Discover".to_string(),
            Self::Relay(url) => url
                .trim_start_matches("wss://")
                .trim_start_matches("ws://")
                .trim_end_matches('/')
                .to_string(),
            Self::Hashtag(tag) => format!("#{tag}"),
        }
    }

    pub fn is_filtered(&self) -> bool {
        matches!(
            self,
            Self::PeopleList(_)
                | Self::AroundMe { .. }
                | Self::Relay(_)
                | Self::Hashtag(_)
        )
    }

    /// True for open discovery / hashtag / location / relay photo streams where
    /// the 1-tap `WoT` filter pill and quiet `WotAuthorCue` apply.
    pub fn is_open_feed(&self) -> bool {
        matches!(
            self,
            Self::Discover | Self::AroundMe { .. } | Self::Hashtag(_) | Self::Relay(_)
        )
    }
}

struct RawPhotoPage {
    posts: Vec<Arc<PhotoPost>>,
    raw_events: Vec<Event>,
    cursor: Option<u64>,
    reached_end: bool,
}

fn build_author_filters(
    authors: &[PublicKey],
    until: Option<u64>,
    limit: usize,
) -> Vec<Filter> {
    authors
        .chunks(AUTHORS_PER_CHUNK)
        .filter(|c| !c.is_empty())
        .map(|chunk| {
            let mut f = Filter::new()
                .kind(Kind::Custom(KIND_PICTURE))
                .authors(chunk.to_vec())
                .limit(limit);
            if let Some(u) = until {
                f = f.until(Timestamp::from(u));
            }
            f
        })
        .collect()
}

/// Outbox-planned quorum fetch for an author list, merging local DB results and
/// falling back cleanly to connected READ relays on cold start when the outbox
/// coverage table is still empty.
async fn fetch_for_authors(
    authors: &[PublicKey],
    until: Option<u64>,
) -> Result<RawPhotoPage, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    // 1. Local DB read (instant cache hits across all chunks)
    let base_filters = build_author_filters(authors, until, PHOTO_PAGE_LIMIT);
    let mut raw: Vec<Event> = Vec::new();
    for f in &base_filters {
        if let Ok(db_evs) = client.database().query(f.clone()).await {
            raw.extend(db_evs);
        }
    }

    // 2. Outbox-planned relay routing (never clobbers Home's global plan)
    let plan = relay::coverage::plan_and_connect_outbox_relays(&client, authors, false).await;
    let net_events = if !plan.relay_authors.is_empty() {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = plan
            .relay_authors
            .into_iter()
            .filter_map(|(url, assigned)| {
                let filters = build_author_filters(&assigned, until, PHOTO_PAGE_LIMIT);
                (!filters.is_empty()).then_some((url, filters))
            })
            .collect();
        nostr_client::fetch_events_quorum_targeted(
            &client,
            targets,
            Duration::from_secs(9),
            PHOTO_PAGE_LIMIT * 4,
            Duration::from_millis(600),
        )
        .await
        .unwrap_or_default()
    } else {
        // Cold-start fallback: query connected READ relays directly so we never
        // stall waiting on empty gossip tables.
        let mut combined = Vec::new();
        for f in base_filters {
            if let Ok(evs) =
                nostr_client::fetch_events_db_merge_from_connected(f, Duration::from_secs(9)).await
            {
                combined.extend(evs);
            }
        }
        combined
    };
    raw.extend(net_events);

    Ok(finalize_raw_page(raw, false, false))
}

async fn fetch_for_filter(filter: Filter, wot_only: bool) -> Result<RawPhotoPage, String> {
    let raw = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to load photos: {e}"))?;
    Ok(finalize_raw_page(raw, true, wot_only))
}

async fn fetch_from_specific_relay(
    relay_url: &str,
    filter: Filter,
    wot_only: bool,
) -> Result<RawPhotoPage, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let parsed = RelayUrl::parse(relay_url).map_err(|e| format!("Invalid relay URL: {e}"))?;
    let _ = relay::pool::add_relay(&client, relay_url).await;
    let raw = nostr_client::fetch_events_quorum_targeted(
        &client,
        vec![(parsed, vec![filter])],
        Duration::from_secs(9),
        PHOTO_PAGE_LIMIT * 2,
        Duration::from_millis(400),
    )
    .await
    .map_err(|e| format!("Relay fetch failed: {e}"))?;
    Ok(finalize_raw_page(raw, true, wot_only))
}

fn finalize_raw_page(raw: Vec<Event>, open_feed: bool, wot_only: bool) -> RawPhotoPage {
    let apply_wot = open_feed && wot_only && wot_store::is_wot_active();
    finalize_raw_page_with(raw, open_feed, apply_wot, wot_store::is_known_or_trusted)
}

fn finalize_raw_page_with<F>(
    mut raw: Vec<Event>,
    open_feed: bool,
    apply_wot: bool,
    is_trusted: F,
) -> RawPhotoPage
where
    F: Fn(&str) -> bool,
{
    let mut seen = HashSet::new();
    raw.retain(|e| seen.insert(e.id));
    raw.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    raw.truncate(PHOTO_PAGE_LIMIT);

    // Cursor & end verdict come from the RAW pre-exclusion page tail so
    // story-heavy, spam-heavy, or WoT-sparse batches never stall pagination.
    let cursor = raw
        .last()
        .map(|e| e.created_at.as_secs().saturating_sub(1));
    let reached_end = raw.len() < PHOTO_PAGE_LIMIT;

    let mut posts = Vec::new();
    let mut kept_raw = Vec::new();
    for ev in raw {
        if open_feed {
            let author_hex = ev.pubkey.to_hex();
            let trusted = is_trusted(&author_hex);
            if apply_wot && !trusted {
                continue;
            }
            if !content_policy::check_broadcast_spam_readonly(&ev, trusted).is_clean() {
                continue;
            }
        }
        if let Some(post) = PhotoPost::parse_public(&ev) {
            posts.push(Arc::new(post));
            kept_raw.push(ev);
        }
    }

    RawPhotoPage {
        posts,
        raw_events: kept_raw,
        cursor,
        reached_end,
    }
}

async fn walk_sparse_pages<F, Fut>(
    initial_until: Option<u64>,
    fetch_one: F,
) -> Result<(Vec<Arc<PhotoPost>>, Vec<Event>, Option<u64>, bool), String>
where
    F: Fn(Option<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<RawPhotoPage, String>>,
{
    let mut posts = Vec::new();
    let mut raw_events = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut until = initial_until;
    let mut cursor = None;
    let mut reached_end = false;

    for round in 0..=PHOTO_FOLLOW_UP_ROUNDS {
        let page = fetch_one(until).await?;
        let kept_before = posts.len();
        for (p, ev) in page.posts.into_iter().zip(page.raw_events) {
            if seen_ids.insert(p.id.clone()) {
                posts.push(p);
                raw_events.push(ev);
            }
        }
        let kept_this = posts.len() - kept_before;
        cursor = page.cursor;
        reached_end = page.reached_end;
        until = page.cursor;

        if reached_end
            || kept_this >= PHOTO_SPARSE_KEEP_MIN
            || round == PHOTO_FOLLOW_UP_ROUNDS
            || until.is_none()
        {
            break;
        }
    }

    Ok((posts, raw_events, cursor, reached_end))
}

fn merge_private_photos(
    mut public: Vec<Arc<PhotoPost>>,
    until: Option<u64>,
) -> Vec<Arc<PhotoPost>> {
    let private_posts = close_friends_store::snapshot_private_photos();
    if private_posts.is_empty() {
        return public;
    }
    let oldest_public = public.last().map(|p| p.created_at).unwrap_or(0);
    let mut seen: HashSet<String> = public.iter().map(|p| p.id.clone()).collect();
    for p in private_posts {
        let within_upper = until.is_none_or(|u| p.created_at <= u);
        let within_lower = until.is_none() || p.created_at >= oldest_public;
        if within_upper && within_lower && seen.insert(p.id.clone()) {
            public.push(Arc::new(p));
        }
    }
    public.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    public
}

/// Unified paginated loader for `/photos`.
pub async fn load_photos_page(
    source: PhotosFeedSource,
    wot_only: bool,
    until: Option<u64>,
    paint: Paint<Arc<PhotoPost>>,
    mut effective_source: Signal<PhotosFeedSource>,
    mut followed_authors: Signal<Option<Vec<PublicKey>>>,
) -> Result<FeedPage<Arc<PhotoPost>>, String> {
    let first = until.is_none();
    let effective_wot = source.is_open_feed() && wot_only && wot_store::is_wot_active();

    // 1. Close Friends mode: instant local E2E-decrypted feed
    if matches!(source, PhotosFeedSource::CloseFriends) {
        let _ = close_friends_store::list::ensure_close_friends_loaded().await;
        let all: Vec<Arc<PhotoPost>> = close_friends_store::snapshot_private_photos()
            .into_iter()
            .map(Arc::new)
            .collect();
        paint.if_current(|| {
            effective_source.set(PhotosFeedSource::CloseFriends);
            followed_authors.set(None);
        });
        return Ok(FeedPage::ending_at(all, |_: &Arc<PhotoPost>| 0, Some(false)));
    }

    // 2. Cache paint for Following & Discover on page 1 (keyed by `source` + WoT fingerprint!)
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let cache_key = match &source {
        PhotosFeedSource::Following if !pubkey_str.is_empty() => {
            Some(FeedCacheKey::Photos { pubkey: pubkey_str.clone() })
        }
        PhotosFeedSource::Discover => {
            Some(photos_discover_cache_key(effective_wot, Some(pubkey_str.as_str())))
        }
        _ => None,
    };

    let mut cached_cursor: Option<u64> = None;
    if first
        && let Some(ref key) = cache_key
    {
        let cached_items = feed_cache::load_cached_feed(key, 100)
            .await
            .unwrap_or_default();
        if !cached_items.is_empty() {
            let mut cached_posts: Vec<Arc<PhotoPost>> = cached_items
                .iter()
                .filter_map(|item| PhotoPost::parse_public(item.event()))
                .map(Arc::new)
                .collect();
            if matches!(source, PhotosFeedSource::Following) {
                cached_posts = merge_private_photos(cached_posts, None);
            }
            if !cached_posts.is_empty() {
                cached_cursor = cached_posts
                    .last()
                    .map(|p| p.created_at.saturating_sub(1));
                paint.call(cached_posts);
            }
        }
    }

    // 3. Execute network fetch per source
    match source.clone() {
        PhotosFeedSource::Following => {
            let Some(me_hex) = auth_store::get_pubkey() else {
                // Signed-out guest falls back cleanly to Discover on page 1.
                return load_discover_page(
                    until,
                    paint,
                    effective_source,
                    followed_authors,
                    true,
                    false,
                )
                .await;
            };
            let contacts_res = nostr_client::fetch_contacts(me_hex.clone()).await;
            let mut authors: Vec<PublicKey> = Vec::new();
            if let Ok(me_pk) = PublicKey::parse(&me_hex) {
                authors.push(me_pk);
            }
            let contacts_ok = match contacts_res {
                Ok(list) => {
                    for c in list {
                        if let Ok(pk) = PublicKey::parse(&c)
                            && !authors.contains(&pk)
                        {
                            authors.push(pk);
                        }
                    }
                    true
                }
                Err(e) => {
                    log::warn!("Photos: contacts fetch failed: {e}");
                    false
                }
            };

            if !contacts_ok && !first {
                return Err(
                    "Could not read the next page of photos from people you follow".to_string(),
                );
            }
            if authors.len() <= 1 && !contacts_ok && first {
                return load_discover_page(
                    until,
                    paint,
                    effective_source,
                    followed_authors,
                    true,
                    false,
                )
                .await;
            }

            let authors_ref = authors.clone();
            let fetched = walk_sparse_pages(until, move |u| {
                let list = authors_ref.clone();
                async move { fetch_for_authors(&list, u).await }
            })
            .await;

            match fetched {
                Ok((posts, raw_events, cursor, reached_end)) => {
                    // If user follows nobody else and has zero photos on page 1, keep Showing Discover fallback if also no private photos
                    let merged = merge_private_photos(posts, until);
                    if first && merged.is_empty() && authors.len() <= 1 {
                        return load_discover_page(
                            until,
                            paint,
                            effective_source,
                            followed_authors,
                            true,
                            false,
                        )
                        .await;
                    }
                    paint.if_current(|| {
                        followed_authors.set(Some(authors));
                        effective_source.set(PhotosFeedSource::Following);
                    });
                    if let Some(key) = cache_key
                        && !raw_events.is_empty()
                    {
                        let feed_items: Vec<FeedItem> = raw_events
                            .into_iter()
                            .map(FeedItem::original)
                            .collect();
                        spawn(async move {
                            let _ = feed_cache::store_feed_items(&key, &feed_items).await;
                        });
                    }
                    Ok(
                        FeedPage::ending_at(merged, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
                            .with_next(cursor),
                    )
                }
                Err(e) if cached_cursor.is_some() => {
                    log::warn!("Photos: network error, keeping cached items: {e}");
                    Ok(FeedPage::keep_painted(cached_cursor, Some(true)))
                }
                Err(e) => Err(e),
            }
        }

        PhotosFeedSource::PeopleList(list) => {
            let members = get_all_list_members(&list.event)
                .await
                .map_err(|e| format!("Failed to read circle members: {e}"))?;
            if members.is_empty() {
                paint.if_current(|| {
                    effective_source.set(PhotosFeedSource::PeopleList(list));
                    followed_authors.set(None);
                });
                return Ok(FeedPage::ending_at(
                    Vec::new(),
                    |_: &Arc<PhotoPost>| 0,
                    Some(false),
                ));
            }
            let members_clone = members.clone();
            let (posts, _raw, cursor, reached_end) = walk_sparse_pages(until, move |u| {
                let m = members_clone.clone();
                async move { fetch_for_authors(&m, u).await }
            })
            .await?;
            paint.if_current(|| {
                effective_source.set(PhotosFeedSource::PeopleList(list));
                followed_authors.set(Some(members));
            });
            Ok(
                FeedPage::ending_at(posts, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
                    .with_next(cursor),
            )
        }

        PhotosFeedSource::AroundMe { geohash, label } => {
            let gh_filter = geohash.clone();
            let (posts, _raw, cursor, reached_end) = walk_sparse_pages(until, move |u| {
                let gh = gh_filter.clone();
                async move {
                    let mut f = Filter::new()
                        .kind(Kind::Custom(KIND_PICTURE))
                        .custom_tag(SingleLetterTag::LOWERCASE_G, gh)
                        .limit(PHOTO_PAGE_LIMIT);
                    if let Some(ts) = u {
                        f = f.until(Timestamp::from(ts));
                    }
                    fetch_for_filter(f, effective_wot).await
                }
            })
            .await?;
            paint.if_current(|| {
                effective_source.set(PhotosFeedSource::AroundMe { geohash, label });
                followed_authors.set(None);
            });
            Ok(
                FeedPage::ending_at(posts, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
                    .with_next(cursor),
            )
        }

        PhotosFeedSource::Hashtag(tag) => {
            let clean = tag.trim().trim_start_matches('#').to_ascii_lowercase();
            let tag_filter = clean.clone();
            let (posts, _raw, cursor, reached_end) = walk_sparse_pages(until, move |u| {
                let t = tag_filter.clone();
                async move {
                    let mut f = Filter::new()
                        .kind(Kind::Custom(KIND_PICTURE))
                        .hashtag(t)
                        .limit(PHOTO_PAGE_LIMIT);
                    if let Some(ts) = u {
                        f = f.until(Timestamp::from(ts));
                    }
                    fetch_for_filter(f, effective_wot).await
                }
            })
            .await?;
            paint.if_current(|| {
                effective_source.set(PhotosFeedSource::Hashtag(clean));
                followed_authors.set(None);
            });
            Ok(
                FeedPage::ending_at(posts, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
                    .with_next(cursor),
            )
        }

        PhotosFeedSource::Relay(relay_url) => {
            let r_url = relay_url.clone();
            let (posts, _raw, cursor, reached_end) = walk_sparse_pages(until, move |u| {
                let r = r_url.clone();
                async move {
                    let mut f = Filter::new()
                        .kind(Kind::Custom(KIND_PICTURE))
                        .limit(PHOTO_PAGE_LIMIT);
                    if let Some(ts) = u {
                        f = f.until(Timestamp::from(ts));
                    }
                    fetch_from_specific_relay(&r, f, effective_wot).await
                }
            })
            .await?;
            paint.if_current(|| {
                effective_source.set(PhotosFeedSource::Relay(relay_url));
                followed_authors.set(None);
            });
            Ok(
                FeedPage::ending_at(posts, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
                    .with_next(cursor),
            )
        }

        PhotosFeedSource::Discover => {
            load_discover_page(
                until,
                paint,
                effective_source,
                followed_authors,
                false,
                effective_wot,
            )
            .await
        }
        PhotosFeedSource::CloseFriends => unreachable!(),
    }
}

/// Versioned cache key for `/photos` Discover so unfiltered and per-viewer
/// WoT-only feeds never overwrite or leak each other's warm cache index.
pub fn photos_discover_cache_key(wot_only: bool, viewer_pubkey: Option<&str>) -> FeedCacheKey {
    if wot_only {
        let viewer = viewer_pubkey
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("anon");
        FeedCacheKey::PhotosGlobal.with_fingerprint(format!("wot:{viewer}"))
    } else {
        FeedCacheKey::PhotosGlobal
    }
}

/// Cursor-clean Discover / Global NIP-68 pagination (no 7-day `.since()` cutoff!).
async fn load_discover_page(
    until: Option<u64>,
    paint: Paint<Arc<PhotoPost>>,
    mut effective_source: Signal<PhotosFeedSource>,
    mut followed_authors: Signal<Option<Vec<PublicKey>>>,
    was_fallback: bool,
    wot_only: bool,
) -> Result<FeedPage<Arc<PhotoPost>>, String> {
    let (posts, raw_events, cursor, reached_end) = walk_sparse_pages(until, move |u| async move {
        let mut f = Filter::new()
            .kind(Kind::Custom(KIND_PICTURE))
            .limit(PHOTO_PAGE_LIMIT);
        if let Some(ts) = u {
            f = f.until(Timestamp::from(ts));
        }
        fetch_for_filter(f, wot_only).await
    })
    .await?;

    paint.if_current(|| {
        if was_fallback {
            followed_authors.set(None);
        }
        effective_source.set(PhotosFeedSource::Discover);
    });

    if !raw_events.is_empty() {
        let feed_items: Vec<FeedItem> = raw_events.into_iter().map(FeedItem::original).collect();
        let viewer = auth_store::get_pubkey();
        let store_key = photos_discover_cache_key(wot_only, viewer.as_deref());
        spawn(async move {
            let _ = feed_cache::store_feed_items(&store_key, &feed_items).await;
        });
    }

    Ok(
        FeedPage::ending_at(posts, |_: &Arc<PhotoPost>| 0, Some(!reached_end))
            .with_next(cursor),
    )
}

/// Keep a small helper to look up local timezone offset in seconds (pure local
/// clock — never uses `std::time` or `Utc::now`).
pub fn local_tz_offset_secs() -> i32 {
    #[cfg(target_arch = "wasm32")]
    {
        // `getTimezoneOffset()` returns minutes WEST of UTC (positive = behind UTC).
        let mins_west = js_sys::Date::new_0().get_timezone_offset();
        (-(mins_west * 60.0).round()) as i32
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        chrono::Local::now().offset().local_minus_utc()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    fn make_photo_event(keys: &Keys, ts: u64) -> Event {
        EventBuilder::new(Kind::Custom(KIND_PICTURE), "nice shot")
            .custom_created_at(Timestamp::from(ts))
            .tag(Tag::custom(
                "imeta",
                vec![
                    "url https://cdn.example.com/photo.jpg".to_string(),
                    "m image/jpeg".to_string(),
                ],
            ))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn open_feed_classification_matches_personal_vs_discovery() {
        assert!(!PhotosFeedSource::Following.is_open_feed());
        assert!(!PhotosFeedSource::CloseFriends.is_open_feed());
        assert!(PhotosFeedSource::Discover.is_open_feed());
        assert!(PhotosFeedSource::Hashtag("photography".into()).is_open_feed());
        assert!(PhotosFeedSource::Relay("wss://relay.example.com".into()).is_open_feed());
        assert!(PhotosFeedSource::AroundMe {
            geohash: "u4pr".into(),
            label: "City".into(),
        }
        .is_open_feed());
    }

    #[test]
    fn discover_cache_key_partitions_wot_vs_unfiltered_and_by_viewer() {
        let raw = photos_discover_cache_key(false, Some("pk_a"));
        let wot_a = photos_discover_cache_key(true, Some("pk_a"));
        let wot_b = photos_discover_cache_key(true, Some("pk_b"));
        let wot_anon = photos_discover_cache_key(true, None);
        assert_ne!(raw.to_string_key(), wot_a.to_string_key());
        assert_ne!(wot_a.to_string_key(), wot_b.to_string_key());
        assert_eq!(wot_a.to_string_key(), "photos_global:wot:pk_a");
        assert_eq!(wot_anon.to_string_key(), "photos_global:wot:anon");
        assert_eq!(
            photos_discover_cache_key(false, Some("pk_a")),
            photos_discover_cache_key(false, Some("pk_b"))
        );
    }

    #[test]
    fn finalize_raw_page_advances_cursor_from_raw_tail_when_wot_filters_all() {
        let trusted_keys = Keys::generate();
        let stranger_keys = Keys::generate();
        let trusted_hex = trusted_keys.public_key().to_hex();

        let e_new = make_photo_event(&trusted_keys, 2_000);
        let e_old = make_photo_event(&stranger_keys, 1_000);
        let page = finalize_raw_page_with(vec![e_new.clone(), e_old], true, true, |pk| {
            pk == trusted_hex
        });
        assert_eq!(page.posts.len(), 1);
        assert_eq!(page.posts[0].id, e_new.id.to_hex());
        // Cursor must advance past the RAW oldest event (1_000 - 1 = 999), not the trusted item (2_000).
        assert_eq!(page.cursor, Some(999));
    }
}
