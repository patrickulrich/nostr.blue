//! Wiki Store
//! Handles NIP-54 Wiki Articles - Kind 30818
//!
//! Wiki articles feature:
//! - AsciiDoc content with wikilinks
//! - Normalized d-tag identifiers
//! - Backlinks and forward links
//! - Merge requests and redirects
#![allow(dead_code)]
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::time::Duration;
type StdResult<T, E> = std::result::Result<T, E>;
use crate::utils::nip54::{
    extract_wikilinks, normalize_wiki_dtag, parse_merge_request, parse_wiki_article,
    parse_wiki_redirect, wiki_articles_filter as build_wiki_filter,
    wiki_backlinks_filter as build_backlinks_filter, wikilinks_to_tags, WikiArticle,
    WikiMergeRequest, WikiRedirect, KIND_MERGE_REQUEST, KIND_WIKI_ARTICLE, KIND_WIKI_REDIRECT,
};
use crate::utils::nkbip06::{
    build_mime_filter_tag, extract_mime_from_event, generate_mime_tags, NostrMimeType,
    CATEGORY_ARTICLE, USE_WIKI,
};
/// Cache sizes
const WIKI_CACHE_SIZE: usize = 200;
const BACKLINKS_CACHE_SIZE: usize = 100;
const REDIRECTS_CACHE_SIZE: usize = 500;
const MAX_REDIRECT_HOPS: usize = 5;
/// Cached wiki page with metadata
#[derive(Clone, Debug)]
pub struct CachedWikiPage {
    pub event: NostrEvent,
    pub article: WikiArticle,
    pub naddr: String,
    pub a_tag: String,
    pub forward_links: Vec<String>,
    pub backward_links: Vec<String>,
    /// NKBIP-06 MIME type information
    pub mime_type: Option<NostrMimeType>,
}
impl PartialEq for CachedWikiPage {
    fn eq(&self, other: &Self) -> bool {
        self.a_tag == other.a_tag && self.event.created_at == other.event.created_at
    }
}
/// Wiki page metadata for list displays
#[derive(Clone, Debug, PartialEq)]
pub struct WikiMetadata {
    pub identifier: String,
    pub title: String,
    pub summary: Option<String>,
    pub author_pubkey: String,
    pub created_at: u64,
    pub naddr: String,
}
/// Wiki engagement stats
#[derive(Clone, Debug, Default)]
pub struct WikiEngagement {
    pub edits: usize,
    pub backlinks: usize,
    pub views: usize,
}
/// Wiki page cache (keyed by a_tag: "30818:pubkey:identifier")
pub static WIKI_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedWikiPage>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(WIKI_CACHE_SIZE).unwrap())));
/// Backlinks cache (keyed by identifier -> list of linking identifiers)
pub static BACKLINKS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Vec<String>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(BACKLINKS_CACHE_SIZE).unwrap()))
});
/// Redirects cache (source -> target identifier, bounded LRU)
pub static REDIRECTS_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, String>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(REDIRECTS_CACHE_SIZE).unwrap()))
    });
/// Recent wiki pages for browse view
pub static RECENT_WIKI_PAGES: GlobalSignal<Vec<WikiMetadata>> = GlobalSignal::new(Vec::new);
/// Loading states
pub static LOADING_WIKI: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_BACKLINKS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Store initialization flag
pub static WIKI_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Get a wiki page from cache by identifier (scans all entries)
pub fn get_cached_wiki_page(identifier: &str) -> Option<CachedWikiPage> {
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, p)| p.article.identifier == identifier)
        .map(|(_, p)| p.clone())
}
/// Get a wiki page by a_tag (direct lookup)
pub fn get_cached_wiki_page_by_a_tag(a_tag: &str) -> Option<CachedWikiPage> {
    WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner()).peek(a_tag).cloned()
}
/// Get a wiki page by npub and identifier
pub fn get_cached_wiki_page_by_npub(npub: &str, identifier: &str) -> Option<CachedWikiPage> {
    let hex = PublicKey::from_bech32(npub).ok()?.to_hex();
    let a_tag = format!("{}:{}:{}", KIND_WIKI_ARTICLE, hex, identifier);
    get_cached_wiki_page_by_a_tag(&a_tag)
}
/// Get a wiki page by naddr (scans all entries)
pub fn get_cached_wiki_page_by_naddr(naddr: &str) -> Option<CachedWikiPage> {
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, p)| p.naddr == naddr)
        .map(|(_, p)| p.clone())
}
/// Get all cached wiki pages for a given identifier (multiple authors)
pub fn get_cached_wiki_pages_by_identifier(identifier: &str) -> Vec<CachedWikiPage> {
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter(|(_, p)| p.article.identifier == identifier)
        .map(|(_, p)| p.clone())
        .collect()
}
/// Cache a wiki page (keyed by a_tag)
pub fn cache_wiki_page(page: CachedWikiPage) {
    let a_tag = page.a_tag.clone();
    WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(a_tag, page);
}
/// Cache multiple wiki pages
pub fn cache_wiki_pages(pages: &[CachedWikiPage]) {
    let mut cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for page in pages {
        cache.put(page.a_tag.clone(), page.clone());
    }
}
/// Get backlinks for an identifier
pub fn get_cached_backlinks(identifier: &str) -> Vec<String> {
    let normalized = normalize_wiki_dtag(identifier);
    BACKLINKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&normalized)
        .cloned()
        .unwrap_or_default()
}
/// Cache backlinks for an identifier
pub fn cache_backlinks(identifier: &str, backlinks: Vec<String>) {
    let normalized = normalize_wiki_dtag(identifier);
    BACKLINKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(normalized, backlinks);
}
/// Get redirect target for an identifier
pub fn get_redirect_target(identifier: &str) -> Option<String> {
    let normalized = normalize_wiki_dtag(identifier);
    REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&normalized)
        .cloned()
}
/// Cache a redirect (ignoring self-redirects)
pub fn cache_redirect(source: &str, target: &str) {
    let source_normalized = normalize_wiki_dtag(source);
    let target_normalized = normalize_wiki_dtag(target);
    if source_normalized == target_normalized {
        return;
    }
    REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(source_normalized, target_normalized);
}

/// Follow cached redirects iteratively with cycle detection and a [`MAX_REDIRECT_HOPS`] cap.
fn resolve_redirect_chain(identifier: &str) -> String {
    let mut current = identifier.to_string();
    let mut visited = HashSet::new();
    visited.insert(normalize_wiki_dtag(&current));
    for _ in 0..MAX_REDIRECT_HOPS {
        let Some(target) = get_redirect_target(&current) else {
            break;
        };
        let normalized_target = normalize_wiki_dtag(&target);
        if !visited.insert(normalized_target) {
            log::warn!(
                "Wiki redirect cycle detected starting from '{}' (revisited '{}')",
                identifier,
                target
            );
            break;
        }
        current = target;
    }
    current
}
/// Get all cached wiki pages
pub fn get_all_cached_wiki_pages() -> Vec<CachedWikiPage> {
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, p)| p.clone()).collect()
}
/// Clear all caches
pub fn clear_cache() {
    WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    BACKLINKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *RECENT_WIKI_PAGES.write() = Vec::new();
    *WIKI_STORE_INITIALIZED.write() = false;
}
/// Parse an event into a CachedWikiPage
pub fn parse_wiki_page_event(event: &NostrEvent) -> Option<CachedWikiPage> {
    let article = parse_wiki_article(event).ok()?;
    let naddr = Coordinate::new(Kind::Custom(KIND_WIKI_ARTICLE), event.pubkey)
        .identifier(&article.identifier)
        .to_bech32()
        .ok()?;
    let a_tag = format!(
        "{}:{}:{}",
        KIND_WIKI_ARTICLE,
        event.pubkey.to_hex(),
        article.identifier,
    );
    let forward_links: Vec<String> = extract_wikilinks(&event.content)
        .iter()
        .map(|link| normalize_wiki_dtag(&link.target))
        .collect();
    let mime_type = extract_mime_from_event(event);
    Some(CachedWikiPage {
        event: event.clone(),
        article,
        naddr,
        a_tag,
        forward_links,
        backward_links: vec![],
        mime_type,
    })
}
/// Extract WikiMetadata from CachedWikiPage
pub fn extract_wiki_metadata(page: &CachedWikiPage) -> WikiMetadata {
    WikiMetadata {
        identifier: page.article.identifier.clone(),
        title: page.article.title.clone(),
        summary: page.article.summary.clone(),
        author_pubkey: page.event.pubkey.to_hex(),
        created_at: page.event.created_at.as_secs(),
        naddr: page.naddr.clone(),
    }
}
/// Build filter for wiki pages
pub fn wiki_pages_filter(limit: usize) -> Filter {
    build_wiki_filter(limit)
}
/// Build filter for wiki pages with pagination
pub fn wiki_pages_filter_paginated(limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}
/// Build filter for wiki pages by author
pub fn wiki_pages_by_author_filter(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .author(pubkey)
        .limit(limit)
}
/// Build filter for a specific wiki page
/// Note: We don't normalize here because the identifier should already be
/// the actual d-tag from the event. Normalizing would break lookups for
/// identifiers containing numbers (e.g., "nkbip-01" would become "nkbip").
pub fn wiki_page_by_identifier_filter(identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .identifier(identifier)
}
/// Build filter for wiki page by author and identifier
pub fn wiki_page_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .author(pubkey)
        .identifier(identifier)
}
/// Build filter for backlinks (pages linking to target)
pub fn wiki_backlinks_filter(identifier: &str, limit: usize) -> Filter {
    build_backlinks_filter(identifier, limit)
}
/// Build filter for wiki redirects
pub fn wiki_redirects_filter(limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_REDIRECT))
        .limit(limit)
}
/// Build filter for a specific redirect
pub fn wiki_redirect_filter(identifier: &str) -> Filter {
    let normalized = normalize_wiki_dtag(identifier);
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_REDIRECT))
        .identifier(&normalized)
}
/// Build filter for merge requests for a wiki page
pub fn wiki_merge_requests_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_MERGE_REQUEST))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build filter for wiki page reactions
pub fn wiki_reactions_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Reaction)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}
/// Build filter for wiki pages by MIME type (NKBIP-06)
///
/// Filters wiki articles by their M tag (Nostr MIME type).
/// Wiki articles have MIME type "article/wiki/replaceable"
pub fn wiki_pages_by_mime_filter(limit: usize) -> Filter {
    let m_tag_value = build_mime_filter_tag(CATEGORY_ARTICLE, USE_WIKI, true);
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .custom_tag(SingleLetterTag::from_char('M').unwrap(), &m_tag_value)
        .limit(limit)
}
/// Build filter for wiki pages by custom MIME category
pub fn wiki_pages_by_mime_category_filter(category: &str, use_case: &str, limit: usize) -> Filter {
    let m_tag_value = build_mime_filter_tag(category, use_case, true);
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .custom_tag(SingleLetterTag::from_char('M').unwrap(), &m_tag_value)
        .limit(limit)
}
/// Fetch wiki pages with pagination
pub async fn fetch_wiki_pages(
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedWikiPage>, String> {
    *LOADING_WIKI.write() = true;
    let filter = wiki_pages_filter_paginated(limit, until);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(15)).await;
    *LOADING_WIKI.write() = false;
    match result {
        Ok(events) => {
            let pages: Vec<CachedWikiPage> =
                events.iter().filter_map(parse_wiki_page_event).collect();
            cache_wiki_pages(&pages);
            let metadata: Vec<WikiMetadata> = pages.iter().map(extract_wiki_metadata).collect();
            *RECENT_WIKI_PAGES.write() = metadata;
            *WIKI_STORE_INITIALIZED.write() = true;
            log::info!("Fetched {} wiki pages", pages.len());
            Ok(pages)
        }
        Err(e) => {
            log::error!("Failed to fetch wiki pages: {}", e);
            Err(e)
        }
    }
}
/// Fetch a wiki page by identifier (returns most recent across all authors)
pub fn fetch_wiki_page_by_identifier(
    identifier: &str,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = StdResult<Option<CachedWikiPage>, String>> + '_>,
> {
    Box::pin(async move {
        let mut current = identifier.to_string();
        let mut visited = HashSet::new();
        visited.insert(normalize_wiki_dtag(&current));
        for _ in 0..MAX_REDIRECT_HOPS {
            let cached = get_cached_wiki_pages_by_identifier(&current);
            if let Some(page) = cached.iter().max_by_key(|p| p.event.created_at) {
                return Ok(Some(page.clone()));
            }
            if let Some(target) = get_redirect_target(&current) {
                let normalized_target = normalize_wiki_dtag(&target);
                if visited.insert(normalized_target) {
                    current = target;
                    continue;
                }
                log::warn!(
                    "Wiki redirect cycle detected while resolving '{}' (revisited '{}')",
                    identifier,
                    target
                );
            }
            break;
        }
        let cached = get_cached_wiki_pages_by_identifier(&current);
        if let Some(page) = cached.iter().max_by_key(|p| p.event.created_at) {
            return Ok(Some(page.clone()));
        }
        let filter = wiki_page_by_identifier_filter(&current);
        let result =
            crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
                .await;
        match result {
            Ok(events) => {
                if let Some(event) = events.iter().max_by_key(|e| e.created_at)
                    && let Some(page) = parse_wiki_page_event(event) {
                        cache_wiki_page(page.clone());
                        return Ok(Some(page));
                    }
                Ok(None)
            }
            Err(e) => {
                log::error!("Failed to fetch wiki page: {}", e);
                Err(e)
            }
        }
    })
}
/// Fetch a wiki page by npub and identifier
pub async fn fetch_wiki_page(npub: &str, identifier: &str) -> StdResult<Option<CachedWikiPage>, String> {
    let pubkey = PublicKey::from_bech32(npub)
        .map_err(|e| format!("Invalid npub: {}", e))?;
    let mut current = identifier.to_string();
    let mut visited = HashSet::new();
    visited.insert(normalize_wiki_dtag(&current));
    for _ in 0..MAX_REDIRECT_HOPS {
        if let Some(page) = get_cached_wiki_page_by_npub(npub, &current) {
            return Ok(Some(page));
        }
        if let Some(target) = get_redirect_target(&current) {
            let normalized_target = normalize_wiki_dtag(&target);
            if visited.insert(normalized_target) {
                current = target;
                continue;
            }
            log::warn!(
                "Wiki redirect cycle detected while resolving '{}' for {} (revisited '{}')",
                identifier,
                npub,
                target
            );
        }
        break;
    }
    if let Some(page) = get_cached_wiki_page_by_npub(npub, &current) {
        return Ok(Some(page));
    }
    let filter = wiki_page_by_coord_filter(pubkey, &current);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            if let Some(event) = events.iter().max_by_key(|e| e.created_at)
                && let Some(page) = parse_wiki_page_event(event) {
                    cache_wiki_page(page.clone());
                    return Ok(Some(page));
                }
            Ok(None)
        }
        Err(e) => {
            log::error!("Failed to fetch wiki page: {}", e);
            Err(e)
        }
    }
}
/// Fetch all wiki pages for a given topic identifier (all authors)
pub async fn fetch_wiki_pages_by_topic(
    identifier: &str,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let filter = wiki_page_by_identifier_filter(identifier);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            let pages: Vec<CachedWikiPage> =
                events.iter().filter_map(parse_wiki_page_event).collect();
            cache_wiki_pages(&pages);
            log::info!("Fetched {} wiki pages for topic '{}'", pages.len(), identifier);
            Ok(pages)
        }
        Err(e) => {
            log::error!("Failed to fetch wiki pages for topic: {}", e);
            Err(e)
        }
    }
}
/// Fetch a wiki page by naddr
pub async fn fetch_wiki_page_by_naddr(naddr: &str) -> StdResult<Option<CachedWikiPage>, String> {
    if let Some(page) = get_cached_wiki_page_by_naddr(naddr) {
        return Ok(Some(page));
    }
    let coord = Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    let identifier = coord.identifier;
    if identifier.is_empty() {
        return Err("No identifier in naddr".to_string());
    }
    let filter = wiki_page_by_coord_filter(coord.public_key, &identifier);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            if let Some(event) = events.first()
                && let Some(page) = parse_wiki_page_event(event) {
                    cache_wiki_page(page.clone());
                    return Ok(Some(page));
                }
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
/// Fetch backlinks for a wiki page
pub async fn fetch_wiki_backlinks(
    identifier: &str,
    limit: usize,
) -> StdResult<Vec<CachedWikiPage>, String> {
    *LOADING_BACKLINKS.write() = true;
    let filter = wiki_backlinks_filter(identifier, limit);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    *LOADING_BACKLINKS.write() = false;
    match result {
        Ok(events) => {
            let pages: Vec<CachedWikiPage> =
                events.iter().filter_map(parse_wiki_page_event).collect();
            let backlink_ids: Vec<String> =
                pages.iter().map(|p| p.article.identifier.clone()).collect();
            cache_backlinks(identifier, backlink_ids);
            cache_wiki_pages(&pages);
            log::info!("Fetched {} backlinks for {}", pages.len(), identifier);
            Ok(pages)
        }
        Err(e) => {
            log::error!("Failed to fetch backlinks: {}", e);
            Err(e)
        }
    }
}
/// Fetch wiki pages by author
pub async fn fetch_wiki_pages_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = wiki_pages_by_author_filter(pubkey, limit);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            let pages: Vec<CachedWikiPage> =
                events.iter().filter_map(parse_wiki_page_event).collect();
            cache_wiki_pages(&pages);
            Ok(pages)
        }
        Err(e) => Err(e),
    }
}
/// Fetch redirects and cache them
pub async fn fetch_wiki_redirects(limit: usize) -> StdResult<Vec<WikiRedirect>, String> {
    let filter = wiki_redirects_filter(limit);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            let redirects: Vec<WikiRedirect> = events
                .iter()
                .filter_map(|e| parse_wiki_redirect(e).ok())
                .collect();
            for redirect in &redirects {
                cache_redirect(&redirect.from, &redirect.to);
            }
            Ok(redirects)
        }
        Err(e) => Err(e),
    }
}
/// Fetch merge requests for a wiki page
pub async fn fetch_wiki_merge_requests(
    a_tag: &str,
    limit: usize,
) -> StdResult<Vec<WikiMergeRequest>, String> {
    let filter = wiki_merge_requests_filter(a_tag, limit);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    match result {
        Ok(events) => {
            let merge_requests: Vec<WikiMergeRequest> = events
                .iter()
                .filter_map(|e| parse_merge_request(e).ok())
                .collect();
            log::info!(
                "Fetched {} merge requests for {}",
                merge_requests.len(),
                a_tag
            );
            Ok(merge_requests)
        }
        Err(e) => {
            log::error!("Failed to fetch merge requests: {}", e);
            Err(e)
        }
    }
}
/// Search wiki pages by title, content, or identifier
pub async fn search_wiki_pages(
    query: &str,
    limit: usize,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let query_lower = query.to_lowercase();
    let query_normalized = normalize_wiki_dtag(query);
    let pages = fetch_wiki_pages(300, None).await?;
    let matching: Vec<CachedWikiPage> = pages
        .into_iter()
        .filter(|p| {
            if p.article.identifier.contains(&query_normalized) {
                return true;
            }
            if p.article.title.to_lowercase().contains(&query_lower) {
                return true;
            }
            if let Some(ref summary) = p.article.summary
                && summary.to_lowercase().contains(&query_lower) {
                    return true;
                }
            if p.event.content.to_lowercase().contains(&query_lower) {
                return true;
            }
            false
        })
        .take(limit)
        .collect();
    log::info!("Search '{}' found {} wiki pages", query, matching.len());
    Ok(matching)
}
/// Publish a new wiki page
pub async fn publish_wiki_page(
    title: &str,
    content: &str,
    identifier: Option<&str>,
    summary: Option<&str>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let d_tag = identifier
        .map(normalize_wiki_dtag)
        .unwrap_or_else(|| normalize_wiki_dtag(title));
    let mut tags: Vec<Tag> = vec![Tag::identifier(&d_tag)];
    for mime_tag in generate_mime_tags(KIND_WIKI_ARTICLE) {
        tags.push(mime_tag);
    }
    let title_from_dtag = d_tag.replace('-', " ");
    if title.to_lowercase() != title_from_dtag {
        tags.push(Tag::custom("title", vec![title]));
    }
    if let Some(s) = summary {
        tags.push(Tag::custom("summary",
            vec![s.to_string()],
        ));
    }
    let wikilinks = extract_wikilinks(content);
    tags.extend(wikilinks_to_tags(&wikilinks));
    let builder = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("wiki".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    Ok(event_id)
}
/// Publish a merge request for a wiki page
pub async fn publish_merge_request(
    target_a_tag: &str,
    target_pubkey_hex: &str,
    source_event_id: &str,
    reason: Option<&str>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    if !*crate::stores::nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let target_pubkey = PublicKey::from_hex(target_pubkey_hex)
        .map_err(|e| format!("Invalid target pubkey: {}", e))?;
    let source_id = EventId::from_hex(source_event_id)
        .map_err(|e| format!("Invalid source event ID: {}", e))?;
    let tags: Vec<Tag> = vec![
        Tag::custom("a", vec![target_a_tag.to_string()]),
        Tag::event(source_id),
        Tag::public_key(target_pubkey),
    ];
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_MERGE_REQUEST), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("wiki".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    Ok(event_id)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_wiki_metadata_title_from_identifier() {
        let identifier = "hello-world";
        let title: String = identifier
            .replace('-', " ")
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    None => String::new(),
                    Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(title, "Hello World");
    }
    #[test]
    fn test_normalize_for_filter() {
        let input = "Hello World!";
        let normalized = normalize_wiki_dtag(input);
        assert_eq!(normalized, "hello-world");
    }

    #[test]
    fn test_redirect_chain_breaks_cycles_and_bounds_hops() {
        // Self-redirect is ignored on insertion.
        cache_redirect("self-loop-test", "self-loop-test");
        assert_eq!(get_redirect_target("self-loop-test"), None);

        // Two-node cycle terminates instead of recursing forever.
        cache_redirect("cycle-a-test", "cycle-b-test");
        cache_redirect("cycle-b-test", "cycle-a-test");
        let resolved_cycle = resolve_redirect_chain("cycle-a-test");
        assert_eq!(resolved_cycle, "cycle-b-test");

        // Long chain stops after MAX_REDIRECT_HOPS (5).
        // Use alphabetic identifiers because NIP-54 `normalize_wiki_dtag` strips digits.
        cache_redirect("hop-a-test", "hop-b-test");
        cache_redirect("hop-b-test", "hop-c-test");
        cache_redirect("hop-c-test", "hop-d-test");
        cache_redirect("hop-d-test", "hop-e-test");
        cache_redirect("hop-e-test", "hop-f-test");
        cache_redirect("hop-f-test", "hop-g-test");
        assert_eq!(resolve_redirect_chain("hop-a-test"), "hop-f-test");
    }
}
