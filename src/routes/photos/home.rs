use crate::components::{ClientInitializing, PhotoCard, StoriesRail};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::feed_cache::FeedCacheKey;
use crate::stores::{auth_store, feed_cache, nostr_client};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, Timestamp};
use std::time::Duration;
#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedType {
    Following,
    Global,
}
impl FeedType {
    fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}
#[component]
pub fn Photos() -> Element {
    let mut requested_feed = use_signal(|| FeedType::Following);
    let mut effective_feed = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    // Set when the next page could not be read — the following feed's
    // contacts were unreachable — so the list offers to try again.
    let mut pagination_failed = use_signal(|| false);

    // The photos of the chosen feed: what the cache holds as soon as the
    // page opens, then the relays' answer in its place. Where the next page
    // starts, and whether there is one, come from the relays' page itself.
    let current_type = *requested_feed.read();
    let feed = use_paginated_feed(
        current_type,
        // Signed in, the user's own relays are "the relays": wait for them.
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        move |current: FeedType, until: Option<u64>, paint: Paint<Event>| {
            let effective_feed = effective_feed;
            let pagination_failed = pagination_failed;
            async move { photos_page(current, until, paint, effective_feed, pagination_failed).await }
        },
        |photo: &Event| photo.id,
    );
    let refresh = feed.refresh;
    let events = feed.items;
    let loading = feed.loading;
    let loading_more = feed.loading_more;
    let error = feed.error;
    let has_more = feed.has_more;
    let sentinel_id = feed.sentinel_id.clone();
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div { class: "relative",
                        button {
                            class: "text-xl font-bold flex items-center gap-2 hover:bg-accent px-3 py-1 rounded-lg transition",
                            onclick: move |_| {
                                let current = *show_dropdown.read();
                                show_dropdown.set(!current);
                            },
                            "📷 {effective_feed.read().label()}"
                            span { class: "text-sm",
                                if *show_dropdown.read() {
                                    "▲"
                                } else {
                                    "▼"
                                }
                            }
                        }
                        if *show_dropdown.read() {
                            div { class: "absolute top-full left-0 mt-2 bg-card border border-border rounded-lg shadow-lg min-w-[200px] overflow-hidden z-30",
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        requested_feed.set(FeedType::Following);
                                        effective_feed.set(FeedType::Following);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "Following" }
                                        div { class: "text-xs text-muted-foreground",
                                            "Photos from people you follow"
                                        }
                                    }
                                    if *effective_feed.read() == FeedType::Following {
                                        span { "✓" }
                                    }
                                }
                                div { class: "border-t border-border" }
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        requested_feed.set(FeedType::Global);
                                        effective_feed.set(FeedType::Global);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "Global" }
                                        div { class: "text-xs text-muted-foreground",
                                            "Photos from everyone"
                                        }
                                    }
                                    if *effective_feed.read() == FeedType::Global {
                                        span { "✓" }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *loading.read() || *loading_more.read(),
                        onclick: move |_| refresh.call(()),
                        title: "Refresh feed",
                        if *loading.read() || *loading_more.read() {
                            span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        } else {
                            "🔄"
                        }
                    }
                }
            }
            div { class: "p-4",
                StoriesRail {}
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*nostr_client::HAS_SIGNER.read()
                        && !*crate::stores::relay::USER_RELAYS_APPLIED.read())
                    || (*loading.read() && events.read().is_empty())
                {
                    ClientInitializing {}
                } else if let Some(err) = error.read().as_ref() {
                    if !*loading.read() && events.read().is_empty() {
                        div { class: "p-6 text-center",
                            div { class: "max-w-md mx-auto",
                                div { class: "text-4xl mb-2", "⚠️" }
                                p { class: "text-red-600 dark:text-red-400",
                                    "Error loading photos: {err}"
                                }
                            }
                        }
                    }
                } else if events.read().is_empty() {
                    div { class: "p-6 text-center text-gray-500 dark:text-gray-400",
                        div { class: "max-w-md mx-auto space-y-4",
                            div { class: "text-6xl mb-2", "📷" }
                            h3 { class: "text-xl font-semibold text-gray-700 dark:text-gray-300",
                                "No photos yet"
                            }
                            p { class: "text-sm",
                                "Photo posts from the network will appear here. NIP-68 picture events are displayed in an Instagram-style feed."
                            }
                        }
                    }
                } else {
                    div { class: "max-w-[600px] mx-auto",
                        for event in events.read().iter() {
                            PhotoCard { key: "{event.id}", event: event.clone() }
                        }
                    }
                    if *has_more.read() {
                        if *pagination_failed.read() && !*loading.read() && !*loading_more.read() {
                            div { class: "p-4 text-center",
                                button {
                                    class: "text-sm text-muted-foreground hover:text-foreground underline transition",
                                    onclick: move |_| {
                                        pagination_failed.set(false);
                                        refresh.call(());
                                        },
                                    "Couldn't load more — tap to retry"
                                }
                            }
                        }
                        div {
                            id: "{sentinel_id}",
                            class: "p-8 flex justify-center",
                            if *loading.read() || *loading_more.read() {
                                span { class: "flex items-center gap-2 text-muted-foreground",
                                    span { class: "inline-block w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                    "Loading more photos..."
                                }
                            }
                        }
                    } else if !events.read().is_empty() {
                        div { class: "p-8 text-center text-muted-foreground", "You've reached the end" }
                    }
                }
            }
        }
    }
}
/// One page of a feed's photos. The first paints what the cache holds
/// before it asks the relays; when they then fail, what was painted stays,
/// and the feed pages on from it. Nobody followed to show turns the feed
/// Global — on the first page. While paging, a fallback is virtually always
/// a transient contacts-fetch failure (a permanent no-contacts case turned
/// the feed Global at the first page): it is reported, and the list offers
/// to try again.
async fn photos_page(
    current: FeedType,
    until: Option<u64>,
    paint: Paint<Event>,
    mut effective_feed: Signal<FeedType>,
    mut pagination_failed: Signal<bool>,
) -> Result<FeedPage<Event>, String> {
    let first = until.is_none();
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let cache_key = match *effective_feed.peek() {
        FeedType::Following => FeedCacheKey::Photos { pubkey: pubkey_str },
        FeedType::Global => FeedCacheKey::PhotosGlobal,
    };
    let mut cached_cursor = None;
    if first {
        let cached_items = feed_cache::load_cached_feed(&cache_key, 100)
            .await
            .unwrap_or_default();
        if !cached_items.is_empty() {
            log::info!("Loaded {} photos from cache", cached_items.len());
            // Stories live in the rail, never in the grid. The cursor
            // follows the oldest photo kept.
            let mut cached: Vec<Event> = cached_items.iter().map(|item| item.event().clone()).collect();
            crate::utils::stories::without_stories(&mut cached);
            cached_cursor = cached
                .last()
                .map(|event| event.created_at.as_secs().saturating_sub(1));
            paint.call(cached);
        }
    }
    let fetched = match current {
        FeedType::Following => match load_following_photos(until).await {
            Ok((_, true, _, _)) if !first => {
                log::warn!(
                    "Following-photos pagination fell back to global (likely transient contacts failure); preserving feed and offering retry"
                );
                pagination_failed.set(true);
                return Err("Could not read the next page of photos from people you follow".to_string());
            }
            fetched => fetched,
        },
        FeedType::Global => load_global_photos(until).await,
    };
    let (events, fell_back, cursor, reached_end) = match fetched {
        Ok(fetched) => fetched,
        Err(e) if cached_cursor.is_some() => {
            log::warn!("Network error but showing cached photos: {}", e);
            return Ok(FeedPage::keep_painted(cached_cursor, Some(true)));
        }
        Err(e) => return Err(e),
    };
    pagination_failed.set(false);
    if fell_back {
        log::info!("No contacts, switched to Global photos feed");
        effective_feed.set(FeedType::Global);
    } else if first {
        effective_feed.set(current);
    }
    let cache_key = if fell_back { FeedCacheKey::PhotosGlobal } else { cache_key };
    let feed_items: Vec<FeedItem> = events
        .iter()
        .map(|event| FeedItem::OriginalPost(event.clone()))
        .collect();
    spawn(async move {
        let _ = feed_cache::store_feed_items(&cache_key, &feed_items).await;
        let _ = feed_cache::run_eviction_if_needed().await;
    });
    // Cursor and end verdict come from the raw page, not from how many
    // photos survived story exclusion.
    Ok(FeedPage::ending_at(events, |_: &Event| 0, Some(!reached_end)).with_next(cursor))
}

/// Load following photos feed (NIP-68 kind 20 events from followed users).
/// Returns (events, did_fallback, cursor, reached_end): `did_fallback`
/// indicates a fall back to global; `cursor` is the raw page tail minus
/// one (stories excluded from the kept list still advance it);
/// `reached_end` means the raw page was short.
async fn load_following_photos(until: Option<u64>) -> Result<PhotosPage, String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    log::info!(
        "Loading following photos feed for {} (until: {:?})",
        pubkey_str,
        until
    );
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let global = load_global_photos(until).await?;
            return Ok((global.0, true, global.2, global.3));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global photos");
        let global = load_global_photos(until).await?;
        return Ok((global.0, true, global.2, global.3));
    }
    log::info!("User follows {} accounts", contacts.len());
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let global = load_global_photos(until).await?;
        return Ok((global.0, true, global.2, global.3));
    }
    log::info!("Fetching photo events from {} followed accounts", authors.len());
    let author_list = authors;
    let page = load_photo_pages(until, move |until| {
        let mut filter = Filter::new()
            .kind(Kind::Custom(20))
            .authors(author_list.clone())
            .limit(PHOTO_PAGE_LIMIT);
        if let Some(until_ts) = until {
            filter = filter.until(Timestamp::from(until_ts));
        }
        filter
    })
    .await;
    match page {
        Ok((events, cursor, reached_end)) => {
            log::info!("Loaded {} photo events from following", events.len());
            if events.is_empty() {
                log::info!("No photos from followed users");
            }
            Ok((events, false, cursor, reached_end))
        }
        Err(e) => {
            log::error!(
                "Failed to fetch following photos: {}, falling back to global",
                e
            );
            let global = load_global_photos(until).await?;
            Ok((global.0, true, global.2, global.3))
        }
    }
}

async fn load_global_photos(until: Option<u64>) -> Result<PhotosPage, String> {
    log::info!("Loading global photos feed (until: {:?})...", until);
    let (events, cursor, reached_end) = load_photo_pages(until, |until| {
        let mut filter = Filter::new().kind(Kind::Custom(20)).limit(PHOTO_PAGE_LIMIT);
        if let Some(until_ts) = until {
            filter = filter.until(Timestamp::from(until_ts));
        } else {
            let since = Timestamp::now() - Duration::from_secs(86400 * 7);
            filter = filter.since(since);
        }
        filter
    })
    .await?;
    log::info!("Loaded {} global photo events", events.len());
    Ok((events, false, cursor, reached_end))
}

/// One page of a photos feed.
type PhotosPage = (Vec<Event>, bool, Option<u64>, bool);

/// Events requested per page. A relay returning the full page means it may
/// hold more; a short page means it has nothing older.
const PHOTO_PAGE_LIMIT: usize = 50;
/// A full raw page that keeps fewer non-stories than this is story-heavy:
/// the next page is fetched at once so the grid does not look empty.
const PHOTO_SPARSE_KEEP_MIN: usize = 10;
/// Follow-up fetches per load when pages stay story-heavy.
const PHOTO_FOLLOW_UP_ROUNDS: usize = 3;

/// Walk photo pages: the cursor comes from the raw (pre-exclusion) tail so
/// excluded stories never stall paging; only a short raw page ends the
/// feed; a full page that keeps too few triggers the next, at most
/// [`PHOTO_FOLLOW_UP_ROUNDS`] times. Returns (kept events, cursor,
/// reached_end).
async fn load_photo_pages<F>(until: Option<u64>, build: F) -> Result<(Vec<Event>, Option<u64>, bool), String>
where
    F: Fn(Option<u64>) -> Filter,
{
    let mut kept = Vec::new();
    let mut until = until;
    let mut cursor = None;
    let mut reached_end = false;
    for round in 0..=PHOTO_FOLLOW_UP_ROUNDS {
        let page = fetch_photo_page(build(until)).await?;
        let kept_before = kept.len();
        kept.extend(page.events);
        let kept_this = kept.len() - kept_before;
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
        log::info!(
            "Photos: a full page kept only {kept_this} non-stories; fetching the next page"
        );
    }
    Ok((kept, cursor, reached_end))
}

/// One raw page: streamed, deduplicated, newest first, capped at
/// [`PHOTO_PAGE_LIMIT`]; the cursor and end verdict are taken from the raw
/// page before stories are removed.
async fn fetch_photo_page(filter: Filter) -> Result<PhotoPage, String> {
    let mut raw = Vec::new();
    nostr_client::stream_events_immediate(filter, Duration::from_secs(10), |event| {
        raw.push(event);
    })
    .await
    .map_err(|e| format!("Failed to load photos: {}", e))?;
    let mut seen = std::collections::HashSet::new();
    raw.retain(|e| seen.insert(e.id));
    raw.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    raw.truncate(PHOTO_PAGE_LIMIT);
    let cursor = raw
        .last()
        .map(|e| e.created_at.as_secs().saturating_sub(1));
    let reached_end = raw.len() < PHOTO_PAGE_LIMIT;
    crate::utils::stories::without_stories(&mut raw);
    Ok(PhotoPage {
        events: raw,
        cursor,
        reached_end,
    })
}

struct PhotoPage {
    /// Non-story events, newest first.
    events: Vec<Event>,
    /// The raw tail's timestamp minus one.
    cursor: Option<u64>,
    /// The raw page was short.
    reached_end: bool,
}
