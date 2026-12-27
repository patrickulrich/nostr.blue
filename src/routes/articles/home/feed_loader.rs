use nostrblue_protocol::CompactSortExt;
use crate::feeds::cache::{self as feed_cache, FeedCacheKey};
use crate::hooks::{FeedPage, Paint};
use crate::services::aggregation::{
    self, allowed_zap_recipients, fetch_interaction_counts_batch, fetch_local_db_counts,
    prime_zap_recipient_pubkeys, verified_zap_for_coordinate_recipients, InteractionCounts,
};
use crate::stores::relay;
use crate::stores::social::{content_policy, wot_store};
use crate::stores::{auth_store, nostr_client};
use crate::utils::article_meta::{
    calculate_read_time, get_coordinate, get_hashtags, get_identifier, get_published_at,
};
use crate::utils::pagination::is_likely_future;
use crate::utils::recipe::is_recipe_event;
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey, SingleLetterTag, Timestamp};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Page limit for global / topic article REQs (per relay; results are the union
/// across relays plus local DB).
pub const GLOBAL_PAGE_LIMIT: usize = 24;
/// Page limit for the Following articles REQ (higher since author set is bounded).
pub const FOLLOWING_PAGE_LIMIT: usize = 100;
/// Minimum non-recipe, WoT-passing articles desired before walking another page.
const ARTICLE_SPARSE_KEEP_MIN: usize = 10;
/// Maximum follow-up rounds when an open article page is recipe/spam/WoT-sparse.
const ARTICLE_FOLLOW_UP_ROUNDS: usize = 3;

/// Session-persisted 1-tap Web of Trust filter for open `/articles` surfaces
/// (`Global`, `Interests`, `#topic`, and NIP-50 search). Cleared on logout in
/// `stores/account_reset.rs`.
pub static ARTICLES_OPEN_FEED_WOT_ONLY: GlobalSignal<bool> = Signal::global(|| false);

/// Reset session-scoped `/articles` WoT filter state on logout / account switch.
pub fn reset_articles_feed_session() {
    *ARTICLES_OPEN_FEED_WOT_ONLY.write() = false;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ArticlesLens {
    Following,
    Global,
    Interests,
    ReadingList,
}

impl ArticlesLens {
    pub fn label(self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
            Self::Interests => "Interests",
            Self::ReadingList => "Reading List",
        }
    }

    /// True whenever the active `/articles` view is an open discovery / topic /
    /// search surface where the 1-tap `WoT` filter pill and `WotAuthorCue` apply.
    pub fn is_open_surface(self, has_topic: bool, search_active: bool) -> bool {
        if self == Self::ReadingList {
            return false;
        }
        search_active || has_topic || matches!(self, Self::Global | Self::Interests)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ArticleSort {
    #[default]
    Newest,
    MostZapped,
    MostDiscussed,
}

impl ArticleSort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest",
            Self::MostZapped => "Most Zapped",
            Self::MostDiscussed => "Most Discussed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ReadLengthFilter {
    #[default]
    All,
    Quick,
    DeepDive,
}

impl ReadLengthFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Any length",
            Self::Quick => "Quick (≤ 5m)",
            Self::DeepDive => "Deep dive (10m+)",
        }
    }
}

/// Composite query key for `use_paginated_feed` so switching lens, selecting a
/// topic, refreshing NIP-51 interests, or toggling `WoT only` triggers a clean
/// stale-guarded reload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FeedQueryKey {
    pub lens: ArticlesLens,
    pub topic: Option<String>,
    pub interests_key: String,
    pub wot_only: bool,
}

/// Versioned cache key for `/articles` Global so unfiltered and WoT-only caches
/// stay strictly partitioned.
pub fn articles_global_cache_key(wot_only: bool) -> FeedCacheKey {
    if wot_only {
        FeedCacheKey::ArticlesGlobal.with_fingerprint("wot")
    } else {
        FeedCacheKey::ArticlesGlobal
    }
}

struct RawArticlePage {
    events: Vec<Event>,
    cursor: Option<u64>,
    reached_end: bool,
}

fn finalize_open_article_page_with<F>(
    raw: Vec<Event>,
    page_limit: usize,
    apply_wot: bool,
    is_trusted: F,
) -> RawArticlePage
where
    F: Fn(&str) -> bool,
{
    let mut valid_raw: Vec<Event> = raw
        .into_iter()
        .filter(|e| !is_likely_future(e.created_at))
        .collect();
    let mut seen = HashSet::new();
    valid_raw.retain(|e| seen.insert(e.id));
    valid_raw.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));

    // Cursor & end verdict derive from the RAW pre-filter batch so recipes,
    // spam, or sparse WoT pages never stall pagination.
    let cursor = oldest_before(&valid_raw);
    let reached_end = valid_raw.len() < page_limit;

    let events: Vec<Event> = valid_raw
        .into_iter()
        .filter(|ev| {
            if is_recipe_event(ev) {
                return false;
            }
            let pk_hex = ev.pubkey.to_hex();
            let trusted = is_trusted(&pk_hex);
            if apply_wot && !trusted {
                return false;
            }
            content_policy::check_broadcast_spam_readonly(ev, trusted).is_clean()
        })
        .collect();

    RawArticlePage {
        events,
        cursor,
        reached_end,
    }
}

async fn walk_article_pages<F, Fut>(
    initial_until: Option<u64>,
    fetch_one: F,
) -> Result<(Vec<Event>, Option<u64>, bool), String>
where
    F: Fn(Option<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<RawArticlePage, String>>,
{
    let mut kept = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut until = initial_until;
    let mut cursor = None;
    let mut reached_end = false;

    for round in 0..=ARTICLE_FOLLOW_UP_ROUNDS {
        let page = fetch_one(until).await?;
        let before = kept.len();
        for ev in page.events {
            if seen_ids.insert(ev.id) {
                kept.push(ev);
            }
        }
        let added = kept.len() - before;
        cursor = page.cursor;
        reached_end = page.reached_end;
        until = page.cursor;

        if reached_end
            || added >= ARTICLE_SPARSE_KEEP_MIN
            || round == ARTICLE_FOLLOW_UP_ROUNDS
            || until.is_none()
        {
            break;
        }
    }

    Ok((kept, cursor, reached_end))
}

/// Exclusive cursor just before the oldest `created_at` in `events`.
pub fn oldest_before(events: &[Event]) -> Option<u64> {
    events
        .iter()
        .map(|event| event.created_at.as_secs())
        .min()
        .map(|oldest| oldest.saturating_sub(1))
}

/// Dedup key for an article event: canonical NIP-23 address `kind:pubkey:d` or
/// event ID hex fallback for malformed events.
pub fn article_address_key(event: &Event) -> String {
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

/// Merge loaded and optimistic NIP-23 article events into the render list.
///
/// - Filters out NIP-23 food recipes (`nostrcooking` / `zapcooking`), which live at `/recipes`.
/// - Deduplicates by addressable coordinate keeping the newest `created_at` revision.
/// - Sorts descending by `published_at` (falling back to `created_at`) so edits never reorder the feed.
pub fn merge_and_sort_articles(loaded: &[Event], optimistic: &[Event]) -> Vec<Event> {
    let mut address_map: HashMap<String, Event> = HashMap::new();
    for article in loaded.iter().chain(optimistic.iter()) {
        if is_recipe_event(article) {
            continue;
        }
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
    merged.sort_compact_by_key(|b| std::cmp::Reverse(get_published_at(b)));
    merged
}

/// Apply client-side topic verification, reading-length filter, and sort order.
pub fn filter_and_sort_display_articles(
    articles: &[Event],
    topic: Option<&str>,
    length: ReadLengthFilter,
    sort: ArticleSort,
    counts: &HashMap<String, InteractionCounts>,
) -> Vec<Event> {
    let topic_norm = topic
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty());

    let mut filtered: Vec<Event> = articles
        .iter()
        .filter(|ev| {
            if let Some(ref wanted) = topic_norm {
                let has_tag = get_hashtags(ev)
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(wanted));
                if !has_tag {
                    return false;
                }
            }
            match length {
                ReadLengthFilter::All => true,
                ReadLengthFilter::Quick => calculate_read_time(&ev.content) <= 5,
                ReadLengthFilter::DeepDive => calculate_read_time(&ev.content) >= 10,
            }
        })
        .cloned()
        .collect();

    match sort {
        ArticleSort::Newest => {
            filtered.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
        }
        ArticleSort::MostZapped => {
            filtered.sort_compact_by(|a, b| {
                let a_sats = counts
                    .get(&a.id.to_hex())
                    .map(|c| c.zap_amount_sats)
                    .unwrap_or(0);
                let b_sats = counts
                    .get(&b.id.to_hex())
                    .map(|c| c.zap_amount_sats)
                    .unwrap_or(0);
                b_sats
                    .cmp(&a_sats)
                    .then_with(|| get_published_at(b).cmp(&get_published_at(a)))
            });
        }
        ArticleSort::MostDiscussed => {
            filtered.sort_compact_by(|a, b| {
                let a_score = counts
                    .get(&a.id.to_hex())
                    .map(|c| c.replies * 3 + c.likes)
                    .unwrap_or(0);
                let b_score = counts
                    .get(&b.id.to_hex())
                    .map(|c| c.replies * 3 + c.likes)
                    .unwrap_or(0);
                b_score
                    .cmp(&a_score)
                    .then_with(|| get_published_at(b).cmp(&get_published_at(a)))
            });
        }
    }

    filtered
}

/// Extract pinned NIP-51 `10015` user interest tags followed by top frequent hashtags
/// across loaded articles. Returns `(normalized_tag, is_user_interest)`.
pub fn extract_trending_topics(
    articles: &[Event],
    user_interests: &[String],
    max_topics: usize,
) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for raw in user_interests {
        let norm = raw.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty()
            && !norm.starts_with("nostrcooking")
            && !norm.starts_with("zapcooking")
            && seen.insert(norm.clone())
        {
            out.push((norm, true));
            if out.len() >= max_topics {
                return out;
            }
        }
    }

    let mut freq: HashMap<String, usize> = HashMap::new();
    for ev in articles {
        let mut per_article: HashSet<String> = HashSet::new();
        for raw in get_hashtags(ev) {
            let norm = raw.trim().trim_start_matches('#').to_ascii_lowercase();
            if norm.len() >= 2
                && norm.len() <= 32
                && !norm.starts_with("nostrcooking")
                && !norm.starts_with("zapcooking")
                && per_article.insert(norm.clone())
            {
                *freq.entry(norm).or_insert(0) += 1;
            }
        }
    }

    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for (tag, _count) in ranked {
        if out.len() >= max_topics {
            break;
        }
        if seen.insert(tag.clone()) {
            out.push((tag, false));
        }
    }

    out
}

/// Load one page of articles for `query`.
pub async fn articles_page(
    query: FeedQueryKey,
    until: Option<u64>,
    paint: Paint<Event>,
    mut effective_lens: Signal<ArticlesLens>,
    mut followed: Signal<Option<Vec<PublicKey>>>,
    user_interests: Vec<String>,
) -> Result<FeedPage<Event>, String> {
    if query.lens == ArticlesLens::ReadingList {
        return Ok(FeedPage::ending_at(Vec::new(), |_: &Event| 0, Some(false)));
    }

    let first = until.is_none();
    let pubkey_str = auth_store::get_pubkey().unwrap_or_default();
    let apply_wot = query.wot_only && wot_store::is_wot_active();

    // Topic-filtered query bypasses the unfiltered feed cache and asks relays directly.
    if let Some(ref topic) = query.topic {
        if first {
            relay::wait_for_user_relays(Duration::from_secs(10), "articles topic feed").await;
        }
        let (events, next, reached_end) = load_topic_articles(topic, until, apply_wot).await?;
        let has_more = !reached_end && next.is_some();
        return Ok(FeedPage::ending_at(events, |_: &Event| 0, Some(has_more)).with_next(next));
    }

    let cache_key = match query.lens {
        ArticlesLens::Following => Some(FeedCacheKey::Articles { pubkey: pubkey_str }),
        ArticlesLens::Global => Some(articles_global_cache_key(apply_wot)),
        ArticlesLens::Interests | ArticlesLens::ReadingList => None,
    };

    let mut cached_cursor = None;
    if first {
        relay::wait_for_user_relays(Duration::from_secs(10), "articles feed").await;
        if let Some(ref key) = cache_key {
            let cached_items = feed_cache::load_cached_feed(key, 100)
                .await
                .unwrap_or_default();
            if !cached_items.is_empty() {
                let cached: Vec<Event> = cached_items
                    .iter()
                    .map(|item| item.event().clone())
                    .collect();
                cached_cursor = oldest_before(&cached);
                paint.call(cached);
            }
        }
    }

    let mut resolved_followed: Option<Vec<PublicKey>> = None;
    let fetched = match query.lens {
        ArticlesLens::Following => match load_following_articles(until, &mut resolved_followed).await
        {
            Ok((_, _, _, true)) if !first => Ok((Vec::new(), None, true, false)),
            fetched => fetched,
        },
        ArticlesLens::Global => load_global_articles(until, apply_wot)
            .await
            .map(|(events, next, reached_end)| (events, next, reached_end, false)),
        ArticlesLens::Interests => {
            if user_interests.is_empty() {
                Ok((Vec::new(), None, true, false))
            } else {
                load_interests_articles(&user_interests, until, apply_wot)
                    .await
                    .map(|(events, next, reached_end)| (events, next, reached_end, false))
            }
        }
        ArticlesLens::ReadingList => Ok((Vec::new(), None, true, false)),
    };

    let (events, next, reached_end, fell_back) = match fetched {
        Ok(fetched) => fetched,
        Err(e) if cached_cursor.is_some() => {
            log::warn!("Network error but showing cached articles: {}", e);
            return Ok(FeedPage::keep_painted(cached_cursor, Some(true)));
        }
        Err(e) => return Err(e),
    };

    paint.if_current(|| {
        if let Some(authors) = resolved_followed {
            followed.set(Some(authors));
        } else if fell_back {
            followed.set(None);
        }
        if fell_back {
            log::info!("No contacts, switched to Global articles feed");
            effective_lens.set(ArticlesLens::Global);
        } else if first {
            effective_lens.set(query.lens);
        }
    });

    if let Some(key) = if fell_back {
        Some(articles_global_cache_key(false))
    } else {
        cache_key
    } {
        let feed_items: Vec<FeedItem> = events
            .iter()
            .map(|e| FeedItem::original(e.clone()))
            .collect();
        spawn(async move {
            let _ = feed_cache::store_feed_items(&key, &feed_items).await;
        });
    }

    let has_more = !reached_end && next.is_some();
    Ok(FeedPage::ending_at(events, |_: &Event| 0, Some(has_more)).with_next(next))
}

async fn load_global_articles(
    until: Option<u64>,
    apply_wot: bool,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    walk_article_pages(until, move |u| async move {
        let raw = nostr_client::fetch_articles(GLOBAL_PAGE_LIMIT, u).await?;
        Ok(finalize_open_article_page_with(
            raw,
            GLOBAL_PAGE_LIMIT,
            apply_wot,
            wot_store::is_known_or_trusted,
        ))
    })
    .await
}

async fn load_topic_articles(
    topic: &str,
    until: Option<u64>,
    apply_wot: bool,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let norm = topic.trim().trim_start_matches('#').to_ascii_lowercase();
    walk_article_pages(until, move |u| {
        let tag = norm.clone();
        async move {
            let mut filter = Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtag(tag)
                .limit(GLOBAL_PAGE_LIMIT);
            if let Some(until_ts) = u {
                filter = filter.until(Timestamp::from(until_ts));
            }
            let raw = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await?;
            Ok(finalize_open_article_page_with(
                raw,
                GLOBAL_PAGE_LIMIT,
                apply_wot,
                wot_store::is_known_or_trusted,
            ))
        }
    })
    .await
}

async fn load_interests_articles(
    interests: &[String],
    until: Option<u64>,
    apply_wot: bool,
) -> Result<(Vec<Event>, Option<u64>, bool), String> {
    let tags: Vec<String> = interests
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .take(20)
        .collect();
    if tags.is_empty() {
        return Ok((Vec::new(), None, true));
    }
    walk_article_pages(until, move |u| {
        let tags_c = tags.clone();
        async move {
            let mut filter = Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtags(tags_c)
                .limit(FOLLOWING_PAGE_LIMIT);
            if let Some(until_ts) = u {
                filter = filter.until(Timestamp::from(until_ts));
            }
            let raw = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await?;
            Ok(finalize_open_article_page_with(
                raw,
                FOLLOWING_PAGE_LIMIT,
                apply_wot,
                wot_store::is_known_or_trusted,
            ))
        }
    })
    .await
}

async fn load_following_articles(
    until: Option<u64>,
    followed_out: &mut Option<Vec<PublicKey>>,
) -> Result<(Vec<Event>, Option<u64>, bool, bool), String> {
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        let (global, next, reached_end) = load_global_articles(until, false).await?;
        return Ok((global, next, reached_end, true));
    };
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!(
                "Failed to fetch contacts: {}, falling back to global feed",
                e
            );
            let (global, next, reached_end) = load_global_articles(until, false).await?;
            return Ok((global, next, reached_end, true));
        }
    };
    if contacts.is_empty() {
        let (global, next, reached_end) = load_global_articles(until, false).await?;
        return Ok((global, next, reached_end, true));
    }

    let mut seen_authors: HashSet<PublicKey> = HashSet::new();
    let mut authors = Vec::new();
    if let Ok(pk) = PublicKey::parse(&pubkey_str) {
        seen_authors.insert(pk);
        authors.push(pk);
    }
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact)
            && seen_authors.insert(pk)
        {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        let (global, next, reached_end) = load_global_articles(until, false).await?;
        return Ok((global, next, reached_end, true));
    }
    *followed_out = Some(authors.clone());

    let mut filter = Filter::new()
        .kind(Kind::LongFormTextNote)
        .authors(authors)
        .limit(FOLLOWING_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    match nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(mut events) => {
            events.retain(|e| !is_likely_future(e.created_at));
            events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            let next = oldest_before(&events);
            let reached_end = events.is_empty() || next.is_none();
            Ok((events, next, reached_end, false))
        }
        Err(e) => {
            log::error!(
                "Failed to fetch following articles: {}, falling back to global",
                e
            );
            let (global, next, reached_end) = load_global_articles(until, false).await?;
            Ok((global, next, reached_end, true))
        }
    }
}

/// Resolve NIP-51 `30023:<pubkey>:<d>` bookmarked coordinates into deduplicated
/// `Event`s sorted newest-first by `published_at`.
pub async fn fetch_saved_articles_by_coords(coords: &[String]) -> Result<Vec<Event>, String> {
    let mut filters = Vec::new();
    for raw in coords {
        if let Ok(coord) = Coordinate::from_kpi_format(raw)
            && coord.kind == Kind::LongFormTextNote
        {
            filters.push(
                Filter::new()
                    .kind(Kind::LongFormTextNote)
                    .author(coord.public_key)
                    .identifier(coord.identifier)
                    .limit(1),
            );
        }
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch(filters, nostr_client::FetchProfile::Ui).await?;
    Ok(merge_and_sort_articles(&events, &[]))
}

/// Hydrate batched interaction counts (event-ID counts + verified coordinate-tagged NIP-57 zaps)
/// for up to 36 visible articles.
pub async fn fetch_article_counts_for_events(
    events: &[Event],
) -> HashMap<String, InteractionCounts> {
    let slice = &events[..events.len().min(36)];
    if slice.is_empty() {
        return HashMap::new();
    }
    let event_ids: Vec<_> = slice.iter().map(|e| e.id).collect();
    let mut counts = fetch_local_db_counts(&event_ids).await;

    if let Ok(remote) = fetch_interaction_counts_batch(event_ids, Duration::from_secs(5)).await {
        for (id, row) in remote {
            counts
                .entry(id)
                .and_modify(|existing| existing.merge_max(&row))
                .or_insert(row);
        }
    }

    // Also pull verified coordinate-tagged (`#a`) zaps so addressable article edits keep their sats.
    let mut coord_to_event: HashMap<String, &Event> = HashMap::new();
    let mut recipient_pks: Vec<PublicKey> = Vec::new();
    for ev in slice {
        if let Some(coord) = get_coordinate(ev) {
            for pk in allowed_zap_recipients(ev) {
                recipient_pks.push(pk);
            }
            coord_to_event.insert(coord, ev);
        }
    }
    if !coord_to_event.is_empty()
        && let Ok(a_tag) = SingleLetterTag::from_char('a')
    {
        prime_zap_recipient_pubkeys(&recipient_pks).await;
        let filter = Filter::new()
            .kind(Kind::ZapReceipt)
            .custom_tags(a_tag, coord_to_event.keys().cloned())
            .limit(400);
        if let Ok(receipts) = nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await {
            let mut seen_receipts = HashSet::new();
            let mut coord_zaps: HashMap<String, (usize, u64)> = HashMap::new();
            for receipt in &receipts {
                if !seen_receipts.insert(receipt.id) {
                    continue;
                }
                if let Some((verified, coord)) =
                    verified_zap_for_coordinate_recipients(receipt, None, None)
                    && let Some(ev) = coord_to_event.get(&coord)
                {
                    let allowed = allowed_zap_recipients(ev);
                    if verified_zap_for_coordinate_recipients(receipt, Some(&coord), Some(&allowed))
                        .is_some()
                    {
                        let entry = coord_zaps.entry(ev.id.to_hex()).or_insert((0, 0));
                        entry.0 += 1;
                        entry.1 = entry.1.saturating_add(verified.amount_sats());
                    }
                }
            }
            for (eid_hex, (zaps, sats)) in coord_zaps {
                let row = counts.entry(eid_hex).or_default();
                row.zaps = row.zaps.max(zaps);
                row.zap_amount_sats = row.zap_amount_sats.max(sats);
            }
        }
    }

    let _ = aggregation::COUNTS_FIRST_LOAD_BACKFILL;
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;

    fn article(
        keys: &Keys,
        identifier: &str,
        created_at: u64,
        published_at: Option<u64>,
        hashtags: &[&str],
        body: &str,
    ) -> Event {
        let mut tags = vec![nostr::event::Tag::identifier(identifier)];
        if let Some(ts) = published_at {
            tags.push(nostr::event::Tag::custom(
                "published_at",
                vec![ts.to_string()],
            ));
        }
        for h in hashtags {
            tags.push(nostr::event::Tag::hashtag(*h));
        }
        EventBuilder::new(Kind::LongFormTextNote, body)
            .tags(tags)
            .custom_created_at(Timestamp::from(created_at))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn merge_keeps_newest_version_per_address() {
        let keys = Keys::generate();
        let old = article(&keys, "post", 1_000, Some(900), &[], "content");
        let new = article(&keys, "post", 2_000, Some(900), &[], "content");
        let other = article(&Keys::generate(), "other", 1_500, Some(1_400), &[], "content");
        let merged = merge_and_sort_articles(&[new.clone(), other], &[old]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|e| e.id == new.id));
        assert!(!merged.iter().any(|e| e.created_at.as_secs() == 1_000));
    }

    #[test]
    fn merge_sorts_by_published_at_descending() {
        let a = article(&Keys::generate(), "a", 5_000, Some(1_000), &[], "content");
        let b = article(&Keys::generate(), "b", 6_000, Some(3_000), &[], "content");
        let c = article(&Keys::generate(), "c", 4_000, Some(2_000), &[], "content");
        let merged = merge_and_sort_articles(&[a.clone(), b.clone(), c.clone()], &[]);
        assert_eq!(
            merged.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![b.id, c.id, a.id]
        );
    }

    #[test]
    fn merge_edit_does_not_reorder() {
        let keys = Keys::generate();
        let original = article(&keys, "post", 1_000, Some(900), &[], "content");
        let edited = article(&keys, "post", 9_999, Some(900), &[], "content");
        let newer = article(&Keys::generate(), "newer", 2_000, Some(5_000), &[], "content");
        let merged = merge_and_sort_articles(&[original], std::slice::from_ref(&edited));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, edited.id);
        let merged = merge_and_sort_articles(&[edited], &[newer]);
        assert_eq!(merged[0].created_at.as_secs(), 2_000);
    }

    #[test]
    fn merge_falls_back_to_created_at_without_published_at() {
        let a = article(&Keys::generate(), "a", 1_000, None, &[], "content");
        let b = article(&Keys::generate(), "b", 2_000, None, &[], "content");
        let merged = merge_and_sort_articles(&[a.clone(), b.clone()], &[]);
        assert_eq!(merged[0].id, b.id);
        assert_eq!(merged[1].id, a.id);
    }

    #[test]
    fn merge_excludes_nip23_recipes_from_articles() {
        let essay = article(&Keys::generate(), "essay", 1_000, Some(1_000), &["nostr"], "essay");
        let recipe = article(
            &Keys::generate(),
            "pasta",
            2_000,
            Some(2_000),
            &["nostrcooking", "italian"],
            "## Ingredients",
        );
        let merged = merge_and_sort_articles(&[essay.clone(), recipe], &[]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, essay.id);
    }

    #[test]
    fn filter_and_sort_supports_zaps_and_length() {
        let short = article(
            &Keys::generate(),
            "short",
            2_000,
            Some(2_000),
            &["bitcoin"],
            &"word ".repeat(300),
        );
        let deep = article(
            &Keys::generate(),
            "deep",
            1_000,
            Some(1_000),
            &["bitcoin"],
            &"word ".repeat(2_200),
        );
        let mut counts = HashMap::new();
        counts.insert(
            deep.id.to_hex(),
            InteractionCounts {
                zap_amount_sats: 21_000,
                ..Default::default()
            },
        );
        let by_zaps = filter_and_sort_display_articles(
            &[short.clone(), deep.clone()],
            Some("bitcoin"),
            ReadLengthFilter::All,
            ArticleSort::MostZapped,
            &counts,
        );
        assert_eq!(by_zaps[0].id, deep.id);

        let quick_only = filter_and_sort_display_articles(
            &[short.clone(), deep.clone()],
            None,
            ReadLengthFilter::Quick,
            ArticleSort::Newest,
            &counts,
        );
        assert_eq!(quick_only.len(), 1);
        assert_eq!(quick_only[0].id, short.id);
    }

    #[test]
    fn open_surface_and_cache_key_partition_articles_wot() {
        assert!(!ArticlesLens::Following.is_open_surface(false, false));
        assert!(ArticlesLens::Following.is_open_surface(true, false));
        assert!(ArticlesLens::Following.is_open_surface(false, true));
        assert!(ArticlesLens::Global.is_open_surface(false, false));
        assert!(ArticlesLens::Interests.is_open_surface(false, false));
        assert!(!ArticlesLens::ReadingList.is_open_surface(true, true));

        let raw = articles_global_cache_key(false);
        let wot = articles_global_cache_key(true);
        assert_ne!(raw.to_string_key(), wot.to_string_key());
        assert_eq!(wot.to_string_key(), "articles_global:wot");
    }

    #[test]
    fn open_article_page_advances_cursor_from_raw_batch_under_wot() {
        let trusted = Keys::generate();
        let stranger = Keys::generate();
        let trusted_hex = trusted.public_key().to_hex();

        let e_new = article(&trusted, "good", 5_000, Some(5_000), &["nostr"], "good essay");
        let e_old = article(&stranger, "stranger", 2_000, Some(2_000), &["nostr"], "other");
        let page = finalize_open_article_page_with(
            vec![e_new.clone(), e_old],
            GLOBAL_PAGE_LIMIT,
            true,
            |pk| pk == trusted_hex,
        );
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].id, e_new.id);
        assert_eq!(page.cursor, Some(1_999));
    }
}
