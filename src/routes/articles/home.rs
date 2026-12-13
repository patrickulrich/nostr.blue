use crate::components::{ArticleCard, ArticleCardSkeleton, ClientInitializing, LoadMoreNotice};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::feed_cache::FeedCacheKey;
use crate::stores::relay::{self, USER_RELAYS_APPLIED};
use crate::stores::{auth_store, feed_cache, nostr_client};
use crate::utils::article_meta::{get_identifier, get_published_at};
use crate::utils::pagination::is_likely_future;
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, Timestamp};
use std::collections::{HashMap, HashSet};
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
pub fn Articles() -> Element {
    let mut requested_feed = use_signal(|| FeedType::Following);
    let mut effective_feed = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let mut optimistic_articles = use_signal(Vec::<Event>::new);

    // The articles of the chosen feed: what the cache holds as soon as the
    // page opens, then the relays' answer in its place. The next page starts
    // just before the oldest article of this one; an empty page ends the feed.
    let current_type = *requested_feed.read();
    let feed = use_paginated_feed(
        current_type,
        // Signed in, the user's own relays are "the relays": wait for them.
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        move |current: FeedType, until: Option<u64>, paint: Paint<Event>| {
            let effective_feed = effective_feed;
            async move { articles_page(current, until, paint, effective_feed).await }
        },
        |article: &Event| article.id,
    );
    let refresh = feed.refresh;
    let retry_load_more = feed.retry_load_more;
    let articles = feed.items;
    let loading = feed.loading;
    let loading_more = feed.loading_more;
    let ready = feed.ready;
    let settled = feed.settled;
    let error = feed.error;
    let load_more_error = feed.load_more_error;
    let has_more = feed.has_more;
    let sentinel_id = feed.sentinel_id.clone();

    use_effect(move || {
        let queued = feed_cache::OPTIMISTIC_FEED_INSERTS.read().clone();
        if queued.is_empty() {
            return;
        }
        // Take only kind 30023 originals; leave notes for the home feed's drain.
        let drained = feed_cache::drain_optimistic_feed_items_matching(|item| {
            matches!(item, FeedItem::OriginalPost(e) if e.kind == Kind::LongFormTextNote)
        });
        if drained.is_empty() {
            return;
        }
        let events: Vec<Event> = drained
            .into_iter()
            .filter_map(|item| match item {
                FeedItem::OriginalPost(e) => Some(e),
                _ => None,
            })
            .collect();
        log::info!(
            "Drained {} optimistic articles into the articles feed",
            events.len()
        );
        optimistic_articles.write().extend(events);
    });
    // Single dedup/ordering point for the feed. Always runs (even without
    // optimistic items) so paginated appends and cross-page edits of already
    // shown articles can't produce duplicates or append-order lists. A memo
    // survives `articles.set()` replacing the loaded list.
    let article_list = use_memo(move || {
        let loaded = articles.read();
        let optimistic = optimistic_articles.read();
        merge_and_sort_articles(&loaded, &optimistic)
    });
    let is_loading = *loading.read();
    let error_msg = error.read();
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
                            "📚 {effective_feed.read().label()}"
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
                                            "Articles from people you follow"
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
                                            "Articles from across the network"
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
                        class: "text-sm px-3 py-1 rounded-lg hover:bg-accent transition",
                        onclick: move |_| {
                            refresh.call(());
                        },
                        "↻ Refresh"
                    }
                }
            }
            if let Some(err) = error_msg.as_ref() {
                div { class: "p-4 bg-destructive/10 border border-destructive text-destructive",
                    p { "Failed to load articles: {err}" }
                    button {
                        class: "mt-2 px-3 py-1 bg-destructive text-destructive-foreground rounded-lg",
                        onclick: move |_| {
                            refresh.call(());
                        },
                        "Try Again"
                    }
                }
            }
            div { class: "p-4",
                if !*ready.read()
                    || ((is_loading || (!*settled.read() && error_msg.is_none()))
                        && article_list.is_empty())
                {
                    ClientInitializing {}
                } else if article_list.is_empty() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "📚" }
                        h3 { class: "text-xl font-semibold mb-2", "No Articles Found" }
                        p { class: "text-muted-foreground text-sm mb-4",
                            "Check back later for long-form content from the Nostr network."
                        }
                        button {
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90",
                            onclick: move |_| {
                                refresh.call(());
                            },
                            "Refresh"
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for article in article_list.iter() {
                            ArticleCard { key: "{article.id}", event: article.clone() }
                        }
                    }
                    if *has_more.read() {
                        if load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| retry_load_more.call(()),
                            }
                        }
                        div {
                            id: "{sentinel_id}",
                            class: "h-20 flex items-center justify-center",
                            if *loading_more.read() {
                                div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4 w-full",
                                    for _ in 0..3 {
                                        ArticleCardSkeleton {}
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "text-center py-8 text-muted-foreground text-sm",
                            "You've reached the end"
                        }
                    }
                }
            }
        }
    }
}
/// Just before the oldest of `events` — an exclusive floor, so the page that
/// holds it is not asked for again.
fn oldest_before(events: &[Event]) -> Option<u64> {
    events
        .iter()
        .map(|event| event.created_at.as_secs())
        .min()
        .map(|oldest| oldest.saturating_sub(1))
}

/// One page of a feed's articles. The first paints what the cache holds
/// before it asks the relays; when they then fail, what was painted stays,
/// and the feed pages on from it. Nobody followed to show turns the feed
/// Global — on the first page; while paging, the feed keeps its type and
/// ends here instead.
async fn articles_page(
    current: FeedType,
    until: Option<u64>,
    paint: Paint<Event>,
    mut effective_feed: Signal<FeedType>,
) -> Result<FeedPage<Event>, String> {
    let first = until.is_none();
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let cache_key = match *effective_feed.peek() {
        FeedType::Following => FeedCacheKey::Articles { pubkey: pubkey_str },
        FeedType::Global => FeedCacheKey::ArticlesGlobal,
    };
    let mut cached_cursor = None;
    if first {
        // No-op when logged out or already applied.
        relay::wait_for_user_relays(Duration::from_secs(10), "articles feed").await;
        let cached_items = feed_cache::load_cached_feed(&cache_key, 100)
            .await
            .unwrap_or_default();
        if !cached_items.is_empty() {
            log::info!("Loaded {} articles from cache", cached_items.len());
            let cached: Vec<Event> = cached_items.iter().map(|item| item.event().clone()).collect();
            cached_cursor = oldest_before(&cached);
            paint.call(cached);
        }
    }
    let fetched = match current {
        FeedType::Following => match load_following_articles(until).await {
            Ok((_, true)) if !first => Ok((Vec::new(), false)),
            fetched => fetched,
        },
        FeedType::Global => load_articles(until).await.map(|events| (events, false)),
    };
    let (events, fell_back) = match fetched {
        Ok(fetched) => fetched,
        Err(e) if cached_cursor.is_some() => {
            log::warn!("Network error but showing cached articles: {}", e);
            return Ok(FeedPage::keep_painted(cached_cursor, Some(true)));
        }
        Err(e) => return Err(e),
    };
    paint.if_current(|| {
        if fell_back {
            log::info!("No contacts, switched to Global articles feed");
            effective_feed.set(FeedType::Global);
        } else if first {
            effective_feed.set(current);
        }
    });
    let cache_key = if fell_back { FeedCacheKey::ArticlesGlobal } else { cache_key };
    let feed_items: Vec<FeedItem> = events
        .iter()
        .map(|e| FeedItem::OriginalPost(e.clone()))
        .collect();
    spawn(async move {
        let _ = feed_cache::store_feed_items(&cache_key, &feed_items).await;
        let _ = feed_cache::run_eviction_if_needed().await;
    });
    // Progress-based: a sparse (sub-limit) page still walks back one window
    // on the next scroll; only a truly empty page ends the feed. Pages are
    // the union across relays, so "fewer than the limit" says nothing
    // about depth.
    let next = oldest_before(&events);
    Ok(FeedPage::ending_at(events, |_: &Event| 0, Some(true)).with_next(next))
}

/// Dedup key for an article event: address (kind:pubkey:identifier) for
/// addressable events, event id as fallback for malformed ones.
fn article_address_key(event: &Event) -> String {
    match get_identifier(event) {
        Some(identifier) => format!(
            "{}:{}:{}",
            event.kind.as_u16(),
            event.pubkey.to_hex(),
            identifier,
        ),
        None => event.id.to_hex(),
    }
}
/// Merge loaded and optimistic article events into the render list.
///
/// Dedup by address (NIP-23: clients "should take care to hide old versions
/// of the same article"), keeping the newest `created_at` version — all
/// versions of one article carry the same `published_at` tag, so the newest
/// version preserves the original publication date. Sort descending by
/// `published_at` (falling back to `created_at`), the exact date the card
/// displays, so edits never reorder the feed.
fn merge_and_sort_articles(loaded: &[Event], optimistic: &[Event]) -> Vec<Event> {
    let mut address_map: HashMap<String, Event> = HashMap::new();
    for article in loaded.iter().chain(optimistic.iter()) {
        let key = article_address_key(article);
        address_map
            .entry(key)
            .and_modify(|existing| {
                if article.created_at > existing.created_at {
                    *existing = article.clone();
                }
            })
            .or_insert_with(|| article.clone());
    }
    let mut merged: Vec<Event> = address_map.into_values().collect();
    merged.sort_by_key(|b| std::cmp::Reverse(get_published_at(b)));
    merged
}
/// Page limit for the global articles REQ (per relay; results are the union
/// across relays plus the local DB, so pages may exceed this).
const GLOBAL_PAGE_LIMIT: usize = 20;
/// Page limit for the following articles REQ. Higher than global: the
/// author set is bounded and per-author article counts are sparse.
const FOLLOWING_PAGE_LIMIT: usize = 100;
/// Load one raw page of global articles (future-filtered, newest first).
///
/// Raw window semantics: no address dedup, no truncation — either would drop
/// events from the middle of the window and corrupt the caller's pagination
/// cursor. Dedup/ordering live in `merge_and_sort_articles`.
async fn load_articles(until: Option<u64>) -> Result<Vec<Event>, String> {
    let mut events = nostr_client::fetch_articles(GLOBAL_PAGE_LIMIT, until).await?;
    events.retain(|e| !is_likely_future(e.created_at));
    Ok(events)
}
/// Load articles from followed users (plus self).
/// Returns (articles, did_fallback) where did_fallback indicates if we fell back to global.
/// Raw window semantics — see [`load_articles`].
async fn load_following_articles(until: Option<u64>) -> Result<(Vec<Event>, bool), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    log::info!(
        "Loading following articles for {} (until: {:?})",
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
            let global = load_articles(until).await?;
            return Ok((global, true));
        }
    };
    if contacts.is_empty() {
        log::info!("User doesn't follow anyone, showing global articles");
        let global = load_articles(until).await?;
        return Ok((global, true));
    }
    log::info!("User follows {} accounts", contacts.len());
    // Include self so the user's own articles appear in their Following feed
    // (the contact list never contains one's own pubkey).
    let mut seen_authors: HashSet<PublicKey> = HashSet::new();
    let mut authors = Vec::new();
    if let Ok(pk) = PublicKey::parse(&pubkey_str) {
        seen_authors.insert(pk);
        authors.push(pk);
    }
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            if seen_authors.insert(pk) {
                authors.push(pk);
            }
        }
    }
    if authors.is_empty() {
        log::warn!("No valid contact pubkeys, falling back to global feed");
        let global = load_articles(until).await?;
        return Ok((global, true));
    }
    let mut filter = Filter::new()
        .kind(Kind::LongFormTextNote)
        .authors(authors)
        .limit(FOLLOWING_PAGE_LIMIT);
    if let Some(until_ts) = until {
        // Since-floored pagination window (mirrors the kind-1 feed's
        // `pagination_since_floor`): an `until`-only filter returns
        // unbounded-old pages from both the DB and relays.
        filter = filter
            .until(Timestamp::from(until_ts))
            .since(Timestamp::from(
                until_ts.saturating_sub(nostr_client::ARTICLES_PAGINATION_WINDOW_SECS),
            ));
    }
    log::info!(
        "Fetching articles from {} followed accounts",
        filter.authors.as_ref().map(|a| a.len()).unwrap_or(0)
    );
    // Gossip-bypassing fetch: the author-scoped filter through the gossip
    // path cold-starts with a NIP-65 negentropy sync for every author and
    // yields ~zero events on web (see fetch_events_db_merge_from_connected).
    match nostr_client::fetch_events_db_merge_from_connected(filter, Duration::from_secs(10))
        .await
    {
        Ok(mut events) => {
            events.retain(|e| !is_likely_future(e.created_at));
            events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Loaded {} raw articles from following feed", events.len());
            Ok((events, false))
        }
        Err(e) => {
            log::error!(
                "Failed to fetch following articles: {}, falling back to global",
                e
            );
            let global = load_articles(until).await?;
            Ok((global, true))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;

    fn article(keys: &Keys, identifier: &str, created_at: u64, published_at: Option<u64>) -> Event {
        let mut tags = vec![nostr::event::Tag::identifier(identifier)];
        if let Some(ts) = published_at {
            tags.push(nostr::event::Tag::custom(
                "published_at",
                vec![ts.to_string()],
            ));
        }
        EventBuilder::new(Kind::LongFormTextNote, "content")
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn merge_keeps_newest_version_per_address() {
        let keys = Keys::generate();
        let old = article(&keys, "post", 1_000, Some(900));
        let new = article(&keys, "post", 2_000, Some(900));
        let other = article(&Keys::generate(), "other", 1_500, Some(1_400));
        // Old version arrives after the new one (e.g. from another relay).
        let merged = merge_and_sort_articles(&[new.clone(), other], &[old]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|e| e.id == new.id));
        assert!(!merged.iter().any(|e| e.created_at.as_secs() == 1_000));
    }

    #[test]
    fn merge_sorts_by_published_at_descending() {
        let a = article(&Keys::generate(), "a", 5_000, Some(1_000));
        let b = article(&Keys::generate(), "b", 6_000, Some(3_000));
        let c = article(&Keys::generate(), "c", 4_000, Some(2_000));
        // Unsorted input, created_at order differs from published_at order.
        let merged = merge_and_sort_articles(&[a.clone(), b.clone(), c.clone()], &[]);
        assert_eq!(
            merged.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![b.id, c.id, a.id]
        );
    }

    #[test]
    fn merge_edit_does_not_reorder() {
        let keys = Keys::generate();
        let original = article(&keys, "post", 1_000, Some(900));
        let edited = article(&keys, "post", 9_999, Some(900));
        let newer = article(&Keys::generate(), "newer", 2_000, Some(5_000));
        let merged = merge_and_sort_articles(&[original], std::slice::from_ref(&edited));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, edited.id);
        // The edited article still sorts by its original published_at.
        let merged = merge_and_sort_articles(&[edited], &[newer]);
        assert_eq!(merged[0].created_at.as_secs(), 2_000);
    }

    #[test]
    fn merge_falls_back_to_created_at_without_published_at() {
        let a = article(&Keys::generate(), "a", 1_000, None);
        let b = article(&Keys::generate(), "b", 2_000, None);
        let merged = merge_and_sort_articles(&[a.clone(), b.clone()], &[]);
        assert_eq!(merged[0].id, b.id);
        assert_eq!(merged[1].id, a.id);
    }
}
