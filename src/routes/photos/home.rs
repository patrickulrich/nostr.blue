use crate::components::{ClientInitializing, PhotoCard, StoriesRail};
use crate::hooks::use_infinite_scroll_with_generation;
use crate::stores::feed_cache::FeedCacheKey;
use crate::stores::{auth_store, feed_cache, nostr_client};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, Timestamp};
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;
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
    let mut events = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut refresh_trigger = use_signal(|| 0);
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let request_id = use_stale_guard();
    let mut last_loaded_trigger = use_signal(|| (0u32, FeedType::Following));
    let feed_reset_generation = use_stale_guard();
    let mut pagination_error = use_signal(|| false);
    use_effect(move || {
        let refresh = *refresh_trigger.read();
        let current_feed_type = *feed_type.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        // Signer + relay readiness gate (canonical pattern, ref
        // routes/dms.rs): must run BEFORE the last_loaded_trigger dedup-set
        // below so this deferred re-run still counts as a fresh load.
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if has_signer && !user_relays_applied {
            return;
        }
        let (last_refresh, last_feed) = *last_loaded_trigger.peek();
        let has_data = !events.peek().is_empty();
        let feed_type_changed = current_feed_type != last_feed;
        let refresh_changed = refresh != last_refresh;
        if has_data && !feed_type_changed && !refresh_changed {
            log::debug!(
                "Skipping photos feed re-load: data already present, no intentional change"
            );
            return;
        }
        last_loaded_trigger.set((refresh, current_feed_type));
        let current_id = request_id.bump();
        loading.set(true);
        if feed_type_changed {
            events.set(Vec::new());
            // Unmounts the sentinel: re-attach the infinite-scroll observer to
            // the node that mounts once the new feed's data arrives.
            feed_reset_generation.bump();
        }
        error.set(None);
        pagination_error.set(false);
        oldest_timestamp.set(None);
        has_more.set(true);
        spawn(async move {
            if request_id.current() != current_id {
                log::debug!("Discarding stale photos feed request {}", current_id);
                return;
            }
            let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
            let cache_key = match current_feed_type {
                FeedType::Following => FeedCacheKey::Photos { pubkey: pubkey_str },
                FeedType::Global => FeedCacheKey::PhotosGlobal,
            };
            let cached_items = feed_cache::load_cached_feed(&cache_key, 100)
                .await
                .unwrap_or_default();
            if request_id.current() != current_id {
                log::debug!("Discarding stale photos request after cache load");
                return;
            }
            if !cached_items.is_empty() {
                log::info!("Loaded {} photos from cache", cached_items.len());
                // Stories live in the rail, never in the grid. The cursor
                // follows the oldest photo kept.
                let mut cached_events: Vec<Event> =
                    cached_items.iter().map(|i| i.event().clone()).collect();
                crate::utils::stories::without_stories(&mut cached_events);
                if let Some(oldest_event) = cached_events.last() {
                    oldest_timestamp.set(Some(oldest_event.created_at.as_secs().saturating_sub(1)));
                }
                events.set(cached_events);
            }
            if request_id.current() != current_id {
                log::debug!("Discarding stale photos request before network");
                return;
            }
            let result = match current_feed_type {
                FeedType::Following => load_following_photos(None).await,
                FeedType::Global => load_global_photos(None).await,
            };
            if request_id.current() != current_id {
                log::debug!("Discarding stale photos request after network");
                return;
            }
            match result {
                Ok((photo_events, did_fallback, cursor, reached_end)) => {
                    let effective_cache_key = if did_fallback {
                        log::info!("No contacts, switched to Global photos feed");
                        feed_type.set(FeedType::Global);
                        FeedCacheKey::PhotosGlobal
                    } else {
                        cache_key.clone()
                    };
                    let feed_items: Vec<FeedItem> = photo_events
                        .iter()
                        .map(|e| FeedItem::OriginalPost(e.clone()))
                        .collect();
                    let cache_key_for_store = effective_cache_key;
                    spawn(async move {
                        let _ =
                            feed_cache::store_feed_items(&cache_key_for_store, &feed_items).await;
                        let _ = feed_cache::run_eviction_if_needed().await;
                    });
                    // Cursor and end verdict come from the raw page, not
                    // from how many photos survived story exclusion.
                    oldest_timestamp.set(cursor);
                    has_more.set(!reached_end);
                    events.set(photo_events);
                    loading.set(false);
                }
                Err(e) => {
                    if cached_items.is_empty() {
                        error.set(Some(e));
                    } else {
                        log::warn!("Network error but showing cached photos: {}", e);
                    }
                    loading.set(false);
                }
            }
        });
    });
    let load_more = move || {
        if *loading.read() || !*has_more.read() {
            return;
        }
        // Cached events can paint before user relays are applied — don't
        // paginate against DEFAULT relays in that window (the load effect's
        // gate re-fires the full network load once ready).
        if *nostr_client::HAS_SIGNER.peek() && !*crate::stores::relay::USER_RELAYS_APPLIED.peek()
        {
            return;
        }
        let until = match *oldest_timestamp.read() {
            Some(ts) => ts,
            None => return,
        };
        let current_feed_type = *feed_type.read();
        loading.set(true);
        spawn(async move {
            let result = match current_feed_type {
                FeedType::Following => match load_following_photos(Some(until)).await {
                    Ok((events, did_fallback, cursor, reached_end)) => {
                        if did_fallback {
                            // A fallback during pagination is virtually always a
                            // transient contacts-fetch failure (a permanent
                            // no-contacts case switches the feed to Global at
                            // initial load). Treat it as an error rather than an
                            // empty page so `has_more` isn't killed and the user
                            // can retry.
                            log::warn!(
                                "Following-photos pagination fell back to global (likely transient contacts failure); preserving feed and offering retry"
                            );
                            pagination_error.set(true);
                            loading.set(false);
                            return;
                        }
                        Ok((events, cursor, reached_end))
                    }
                    Err(e) => Err(e),
                },
                FeedType::Global => load_global_photos(Some(until))
                    .await
                    .map(|(events, _, cursor, reached_end)| (events, cursor, reached_end)),
            };
            match result {
                Ok((new_events, cursor, reached_end)) => {
                    // Only a short raw page ends the feed; a page whose photos
                    // were all stories still advanced the cursor.
                    oldest_timestamp.set(cursor);
                    has_more.set(!reached_end);
                    let current = events.read().clone();
                    let existing_ids: std::collections::HashSet<_> =
                        current.iter().map(|e| e.id).collect();
                    let unique_events: Vec<_> = new_events
                        .iter()
                        .filter(|e| !existing_ids.contains(&e.id))
                        .cloned()
                        .collect();
                    if !unique_events.is_empty() {
                        let mut updated = current;
                        updated.extend(unique_events);
                        events.set(updated);
                    }
                    pagination_error.set(false);
                    loading.set(false);
                }
                Err(e) => {
                    log::error!("Failed to load more photos: {}", e);
                    loading.set(false);
                }
            }
        });
    };
    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading, feed_reset_generation);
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
                            "📷 {feed_type.read().label()}"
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
                                        feed_type.set(FeedType::Following);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "Following" }
                                        div { class: "text-xs text-muted-foreground",
                                            "Photos from people you follow"
                                        }
                                    }
                                    if *feed_type.read() == FeedType::Following {
                                        span { "✓" }
                                    }
                                }
                                div { class: "border-t border-border" }
                                button {
                                    class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                    onclick: move |_| {
                                        feed_type.set(FeedType::Global);
                                        show_dropdown.set(false);
                                    },
                                    div {
                                        div { class: "font-medium", "Global" }
                                        div { class: "text-xs text-muted-foreground",
                                            "Photos from everyone"
                                        }
                                    }
                                    if *feed_type.read() == FeedType::Global {
                                        span { "✓" }
                                    }
                                }
                            }
                        }
                    }
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition disabled:opacity-50",
                        disabled: *loading.read(),
                        onclick: move |_| {
                            let current = *refresh_trigger.read();
                            refresh_trigger.set(current + 1);
                        },
                        title: "Refresh feed",
                        if *loading.read() {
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
                        if *pagination_error.read() && !*loading.read() {
                            div { class: "p-4 text-center",
                                button {
                                    class: "text-sm text-muted-foreground hover:text-foreground underline transition",
                                    onclick: move |_| {
                                        pagination_error.set(false);
                                        let current = *refresh_trigger.read();
                                        refresh_trigger.set(current + 1);
                                    },
                                    "Couldn't load more — tap to retry"
                                }
                            }
                        }
                        div {
                            id: "{sentinel_id}",
                            class: "p-8 flex justify-center",
                            if *loading.read() {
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
